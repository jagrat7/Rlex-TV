//! The engine with a real session, and what it takes from a transfer.

use std::path::Path;

use super::*;

fn file(path: &str, len: u64) -> P2pFile {
    P2pFile::from_path(PathBuf::from(path), len, false)
}

#[test]
fn picks_only_valid_video_files() {
    let files = vec![
        file("Show/S01E01.mkv", 900),
        file("Show/S01E02.mkv", 1000),
        file("Show/extras.iso", 5000),
        file("Show/readme.nfo", 1),
    ];
    assert_eq!(pick_file(&files, Some(0), None), Ok(0));
    assert_eq!(pick_file(&files, Some(9), Some("s01e01.mkv")), Ok(0));
    assert_eq!(pick_file(&files, None, None), Ok(1));
    assert_eq!(pick_file(&[], None, None), Err(Rejected::NoVideo));
}

#[test]
fn an_explicit_non_video_or_unsafe_path_is_rejected_without_fallback() {
    let files = vec![file("Show/S01E01.mkv", 900), file("Show/setup.exe", 5000)];
    assert_eq!(pick_file(&files, Some(1), None), Err(Rejected::UnsafePath));
    assert_eq!(
        pick_file(
            &[file("../S01E01.mkv", 900), file("good.mkv", 1)],
            Some(0),
            None
        ),
        Err(Rejected::UnsafePath)
    );
}

#[test]
fn symlink_entries_reject_the_transfer() {
    let mut files = vec![file("Show/S01E01.mkv", 900)];
    files[0].symlink = true;
    assert_eq!(pick_file(&files, None, None), Err(Rejected::Symlink));
}

const CLIP: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/test/clip.mkv");

/// Pieces so small that an episode's start doesn't come with another's.
const SMALL: Option<u32> = Some(16384);

/// Shares `folder` from this computer alone. Without `complete`, its peer knows
/// what's in the transfer but has none of it.
async fn seed(folder: &Path, complete: bool, piece_length: Option<u32>) -> (Arc<Session>, Vec<u8>) {
    use librqbit::spawn_utils::BlockingSpawner;
    use librqbit::{CreateTorrentOptions, ListenerOptions, create_torrent};
    let made = create_torrent(
        folder,
        CreateTorrentOptions {
            piece_length,
            ..Default::default()
        },
        &BlockingSpawner::new(2),
    )
    .await
    .unwrap();
    let bytes = made.as_bytes().unwrap();
    let seeder = Session::new_with_opts(
        folder.into(),
        SessionOptions {
            dht: None,
            disable_trackers: true,
            disable_local_service_discovery: true,
            listen: Some(ListenerOptions {
                listen_addr: (Ipv4Addr::LOCALHOST, 0).into(),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let from = if complete {
        folder.to_path_buf()
    } else {
        folder.with_extension("missing")
    };
    let options = AddTorrentOptions {
        overwrite: true,
        output_folder: Some(from.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let shared = seeder
        .add_torrent(AddTorrent::from_bytes(bytes.clone()), Some(options))
        .await
        .unwrap()
        .into_handle()
        .unwrap();
    if complete {
        shared.wait_until_completed().await.unwrap();
    } else {
        shared.wait_until_initialized().await.unwrap();
    }
    (seeder, bytes.to_vec())
}

/// Shares `folder`, answering the listing a magnet link would have brought.
async fn share(folder: &Path, engine: &Engine) -> (Arc<Session>, ListOnlyResponse) {
    let (seeder, bytes) = seed(folder, true, None).await;
    let mut listed = start::list(&engine.session, AddTorrent::from_bytes(bytes))
        .await
        .unwrap();
    listed.seen_peers = vec![seeder.listen_addr().unwrap()];
    (seeder, listed)
}

/// A tracker that knows of `peers`, answering its address.
pub(super) async fn tracker(peers: &[SocketAddr]) -> String {
    let mut answer = format!("d8:intervali3600e5:peers{}:", peers.len() * 6).into_bytes();
    for peer in peers {
        let SocketAddr::V4(peer) = peer else {
            panic!("shared over IPv4");
        };
        answer.extend(peer.ip().octets());
        answer.extend(peer.port().to_be_bytes());
    }
    answer.push(b'e');
    let app = axum::Router::new().fallback(move || std::future::ready(answer.clone()));
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{address}/announce")
}

fn hash_of(metadata: &[u8]) -> String {
    let metadata = librqbit::torrent_from_bytes(metadata).unwrap();
    metadata.info_hash.as_string()
}

fn pack(folder: &Path) -> Vec<u8> {
    let clip = std::fs::read(CLIP).unwrap();
    std::fs::create_dir(folder).unwrap();
    for name in ["1.mkv", "2.mkv", "3.mkv"] {
        std::fs::write(folder.join(name), &clip).unwrap();
    }
    clip
}

async fn until(what: &str, done: impl Fn() -> bool) {
    let wait = async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), wait)
        .await
        .unwrap_or_else(|_| panic!("waiting for {what}"));
}

async fn fetched(url: &str) -> Vec<u8> {
    let answer = reqwest::get(url).await.unwrap();
    answer.bytes().await.unwrap().to_vec()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_is_kept_and_goes_on_after_a_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let (downloads, session) = (tmp.path().join("downloads"), tmp.path().join("session"));
    let start = || Engine::start_in(downloads.clone(), session.clone(), false);
    let clip = std::fs::read(CLIP).unwrap();
    let show = tmp.path().join("Show");
    std::fs::create_dir(&show).unwrap();
    for name in ["1.mkv", "2.mkv", "setup.exe"] {
        std::fs::write(show.join(name), &clip).unwrap();
    }

    let work = async {
        let engine = start().await.unwrap();
        let (seeder, listed) = share(&show, &engine).await;
        let hash = listed.info_hash.as_string();
        engine
            .add_listed(listed, None, Some("1.mkv"), &[])
            .await
            .unwrap();
        let url = engine
            .stream(&hash, None, Some("1.mkv"), &[])
            .await
            .unwrap();
        assert_eq!(fetched(&url).await, clip);
        assert_eq!(std::fs::read(downloads.join("Show/1.mkv")).unwrap(), clip);
        for other in ["2.mkv", "setup.exe"] {
            assert!(!downloads.join("Show").join(other).exists(), "{other}");
        }
        // The next episode, some of which came with the first.
        let url = engine
            .stream(&hash, None, Some("2.mkv"), &[])
            .await
            .unwrap();
        assert_eq!(fetched(&url).await, clip);
        assert_eq!(std::fs::read(downloads.join("Show/2.mkv")).unwrap(), clip);
        engine.session.stop().await;
        seeder.stop().await;
        drop(engine);

        // Nobody shares it any more, so it has to be what's already there.
        let engine = start().await.unwrap();
        let url = engine
            .stream(&hash, None, Some("1.mkv"), &[])
            .await
            .unwrap();
        assert_eq!(fetched(&url).await, clip);

        let listed = engine.transfers();
        assert_eq!(listed.len(), 1);
        engine.remove(listed[0].id, true).await.unwrap();
        assert!(!downloads.join("Show").exists());
        assert!(!session.join(format!("fragments/{hash}-2.part")).exists());
    };
    tokio::time::timeout(Duration::from_secs(30), work)
        .await
        .expect("it all happens on this computer");
}

#[test]
fn packed_subtitles_fit_in_memory_together() {
    const MAX: u64 = crate::subtitles::MAX_BYTES as u64;
    let mut files = vec![file("film.mkv", 1), file("film.huge.ass", MAX + 1)];
    files.extend((0..10).map(|n| file(&format!("film.{n}.ass"), MAX)));
    let wanted = super::subtitles::with_video(&files, 0);
    assert_eq!(wanted, [2, 3, 4, 5]);
    // One too many doesn't keep out a smaller one after it.
    files[5].len = 1000;
    files.push(file("film.en.srt", 1000));
    let wanted = super::subtitles::with_video(&files, 0);
    assert_eq!(wanted, [2, 3, 4, 5, 12]);
}

#[tokio::test(flavor = "multi_thread")]
async fn packed_subtitles_come_along_and_nothing_else_does() {
    let tmp = tempfile::tempdir().unwrap();
    let (downloads, session) = (tmp.path().join("downloads"), tmp.path().join("session"));
    let film = tmp.path().join("Film");
    std::fs::create_dir_all(film.join("Subs")).unwrap();
    let srt = "1\r\n00:00:01,000 --> 00:00:02,000\r\nHi\r\n";
    let program = [b"MZ\x90\0".as_slice(), &[7; 40_000]].concat();
    std::fs::copy(CLIP, film.join("Film.mkv")).unwrap();
    for (name, bytes) in [
        ("Film.eng.srt", srt.as_bytes()),
        ("Subs/3_French.srt", srt.as_bytes()),
        ("Subs/4_German.srt", &program),
        (
            "Subs/5_Dutch.srt",
            b"<html><script>alert(1)</script></html>",
        ),
        ("setup.exe", &program),
        ("readme.txt", b"Visit us"),
        ("info.nfo", b"Visit us"),
        ("Subs/more.zip", b"PK\x03\x04"),
    ] {
        std::fs::write(film.join(name), bytes).unwrap();
    }
    let (seeder, metadata) = seed(&film, true, SMALL).await;
    let hash = hash_of(&metadata);
    let trackers = [tracker(&[seeder.listen_addr().unwrap()]).await];
    let engine = Engine::start_in(downloads.clone(), session, false)
        .await
        .unwrap();
    let show = downloads.join("Film");
    // Somebody's own, there before.
    std::fs::create_dir_all(show.join("Subs")).unwrap();
    std::fs::write(show.join("Subs/3_French.srt"), b"mine").unwrap();
    std::fs::write(show.join("notes.srt"), b"mine too").unwrap();

    engine.stream(&hash, None, None, &trackers).await.unwrap();
    let found = engine.subtitles(&hash, None, None).await.unwrap();
    let langs = |offers: &[crate::subtitles::Offer]| {
        let mut langs: Vec<_> = offers.iter().map(|o| o.lang.clone().unwrap()).collect();
        langs.sort();
        langs
    };
    assert_eq!(langs(&found), ["en", "fr"]);
    let read = |name: &str| std::fs::read_to_string(show.join(name)).unwrap();
    assert_eq!(read("Film.eng.srt"), srt.replace("\r\n", "\n").trim_end());
    assert_eq!(read("Subs/3_French.srt"), "mine");
    for never in [
        "Subs/4_German.srt",
        "Subs/5_Dutch.srt",
        "setup.exe",
        "readme.txt",
        "info.nfo",
        "Subs/more.zip",
    ] {
        assert!(!show.join(never).exists(), "{never}");
    }
    until("the transfer to finish without the bad ones", || {
        engine.transfers()[0].finished
    })
    .await;
    assert_eq!(
        langs(&engine.subtitles(&hash, None, None).await.unwrap()),
        ["en", "fr"]
    );

    // Removing the download takes what Rlex saved, and nothing of the user's.
    engine.remove(engine.transfers()[0].id, true).await.unwrap();
    assert!(!show.join("Film.mkv").exists() && !show.join("Film.eng.srt").exists());
    assert_eq!(read("Subs/3_French.srt"), "mine");
    assert_eq!(read("notes.srt"), "mine too");

    let root = tmp.path().join("cache");
    let cache = cache::Cache::new(root.clone(), cache::GB);
    let (_, playback) = cache.stream(&hash, None, None, &trackers).await.unwrap();
    assert_eq!(langs(&playback.subtitles().await), ["en", "fr"]);
    let entry = std::fs::read_dir(&root)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    for file in std::fs::read_dir(entry).unwrap() {
        let name = file.unwrap().file_name().into_string().unwrap();
        assert!(!name.ends_with(".srt"), "{name}");
    }
}

const NOBODY: &str = "0123456789abcdef0123456789abcdef01234567";

// Regression: v0.0.16, where a magnet link nobody shares was looked up for ever.
#[tokio::test]
async fn a_stream_nobody_shares_gives_up() {
    let tmp = tempfile::tempdir().unwrap();
    let engine = Engine::start_in(tmp.path().join("d"), tmp.path().join("s"), false)
        .await
        .unwrap();
    let cache = cache::Cache::new(tmp.path().join("cache"), cache::GB);
    let trackers = [tracker(&[]).await];
    tokio::time::pause();
    let far = Duration::from_secs(600);
    let began = tokio::time::Instant::now();

    let direct = tokio::time::timeout(far, engine.stream(NOBODY, None, None, &trackers));
    let err = direct.await.expect("the engine gives up").unwrap_err();
    assert_eq!(err.to_string(), start::NO_PEERS);
    let cached = tokio::time::timeout(far, cache.stream(NOBODY, None, None, &trackers));
    let err = cached.await.expect("the cache gives up").err().unwrap();
    assert_eq!(err.to_string(), start::NO_PEERS);

    assert!(began.elapsed() < 3 * start::FIND_PEERS);
    assert!(engine.transfers().is_empty());
    assert!(!is_hash_rejected(NOBODY), "it can be tried again");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_magnet_link_plays_with_and_without_the_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let (downloads, session) = (tmp.path().join("downloads"), tmp.path().join("session"));
    let show = tmp.path().join("Show");
    let clip = pack(&show);
    let (seeder, metadata) = seed(&show, true, SMALL).await;
    let hash = hash_of(&metadata);
    let trackers = [tracker(&[seeder.listen_addr().unwrap()]).await];

    let engine = Engine::start_in(downloads.clone(), session, false)
        .await
        .unwrap();
    let url = engine
        .stream(&hash, None, Some("2.mkv"), &trackers)
        .await
        .unwrap();
    assert_eq!(engine.transfers().len(), 1, "it's in Downloads");
    assert_eq!(fetched(&url).await, clip);

    let cache = cache::Cache::new(tmp.path().join("cache"), cache::GB);
    let play = || cache.clone().stream(&hash, None, Some("2.mkv"), &trackers);
    let (url, playback) = play().await.unwrap();
    assert_eq!(fetched(&url).await, clip);
    // Playing it again straight away waits for the last player to let go.
    drop(playback);
    let (url, _playback) = play().await.unwrap();
    assert_eq!(fetched(&url).await, clip);
}

#[tokio::test(flavor = "multi_thread")]
async fn giving_up_on_a_stream_leaves_nothing_behind() {
    let tmp = tempfile::tempdir().unwrap();
    let (downloads, session) = (tmp.path().join("downloads"), tmp.path().join("session"));
    let show = tmp.path().join("Show");
    let clip = pack(&show);
    let (empty, metadata) = seed(&show, false, SMALL).await;
    let hash = hash_of(&metadata);
    let stuck = [tracker(&[empty.listen_addr().unwrap()]).await];
    let engine = Engine::start_in(downloads.clone(), session.clone(), false)
        .await
        .unwrap();

    let start = |name: &'static str| {
        let (engine, hash, stuck) = (engine.clone(), hash.clone(), stuck.clone());
        tokio::spawn(async move { engine.stream(&hash, None, Some(name), &stuck).await })
    };
    let given_up = start("1.mkv");
    until("the transfer to show in Downloads", || {
        !engine.transfers().is_empty()
    })
    .await;
    given_up.abort();
    until("the transfer to go", || engine.transfers().is_empty()).await;
    until("its files to go", || !downloads.join("Show").exists()).await;
    until("it to be forgotten", || {
        !session.join(format!("{hash}.torrent")).exists()
    })
    .await;

    // Asked for again, it starts afresh, from someone who has it.
    let (seeder, _) = seed(&show, true, SMALL).await;
    let found = [tracker(&[seeder.listen_addr().unwrap()]).await];
    let url = engine
        .stream(&hash, None, Some("1.mkv"), &found)
        .await
        .unwrap();
    assert_eq!(fetched(&url).await, clip);

    // Giving up on another episode keeps the one that's there.
    seeder.stop().await;
    let selected = || selected(&engine.find(&hash).unwrap());
    let before = selected();
    let given_up = start("3.mkv");
    until("the episode to be selected", || selected() != before).await;
    given_up.abort();
    until("the episode to go", || selected() == before).await;
    assert_eq!(std::fs::read(downloads.join("Show/1.mkv")).unwrap(), clip);
    assert_eq!(engine.transfers().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn giving_up_on_a_cached_stream_frees_it() {
    let tmp = tempfile::tempdir().unwrap();
    let show = tmp.path().join("Show");
    let clip = pack(&show);
    let (empty, metadata) = seed(&show, false, SMALL).await;
    let hash = hash_of(&metadata);
    let cache = cache::Cache::new(tmp.path().join("cache"), cache::GB);
    let stuck = [tracker(&[empty.listen_addr().unwrap()]).await];

    let given_up = tokio::spawn({
        let (cache, hash) = (cache.clone(), hash.clone());
        async move {
            let started = cache.stream(&hash, None, Some("1.mkv"), &stuck).await;
            started.map(|_| ())
        }
    });
    let cached = tmp.path().join("cache");
    let held = || std::fs::read_dir(&cached).is_ok_and(|mut dir| dir.next().is_some());
    until("the stream to be cached", held).await;
    given_up.abort();

    let (seeder, _) = seed(&show, true, SMALL).await;
    let found = [tracker(&[seeder.listen_addr().unwrap()]).await];
    let (url, playback) = cache
        .clone()
        .stream(&hash, None, Some("1.mkv"), &found)
        .await
        .unwrap();
    assert_eq!(fetched(&url).await, clip);
    drop(playback);

    let given_up = tokio::spawn({
        let (cache, hash) = (cache.clone(), hash.clone());
        let stuck = [tracker(&[empty.listen_addr().unwrap()]).await];
        async move {
            let started = cache.stream(&hash, None, Some("3.mkv"), &stuck).await;
            started.map(|_| ())
        }
    });
    let entries = || std::fs::read_dir(&cached).unwrap().count();
    until("the other episode to be cached", || entries() == 2).await;
    given_up.abort();
    until("the other episode to go", || entries() == 1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transfer_saved_without_its_metadata_doesnt_hold_up_the_engine() {
    let tmp = tempfile::tempdir().unwrap();
    let (downloads, session) = (tmp.path().join("downloads"), tmp.path().join("session"));
    let start = || Engine::start_in(downloads.clone(), session.clone(), false);
    let show = tmp.path().join("Show");
    pack(&show);
    let (seeder, metadata) = seed(&show, true, SMALL).await;
    let hash = hash_of(&metadata);
    let trackers = [tracker(&[seeder.listen_addr().unwrap()]).await];
    let play = |engine: Arc<Engine>| {
        let (hash, trackers) = (hash.clone(), trackers.clone());
        async move { engine.stream(&hash, None, Some("1.mkv"), &trackers).await }
    };

    let engine = start().await.unwrap();
    play(engine.clone()).await.unwrap();
    engine.session.stop().await;
    drop(engine);
    let engine = start().await.unwrap();
    assert_eq!(engine.transfers().len(), 1, "one with its metadata resumes");
    engine.session.stop().await;
    drop(engine);

    seeder.stop().await;
    std::fs::remove_file(session.join(format!("{hash}.torrent"))).unwrap();
    let engine = tokio::time::timeout(Duration::from_secs(20), start())
        .await
        .expect("the engine doesn't wait for peers")
        .unwrap();
    assert!(engine.transfers().is_empty());
    assert!(downloads.join("Show/1.mkv").exists(), "what's there stays");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_from_before_the_rename_moves_and_resumes() {
    let tmp = tempfile::tempdir().unwrap();
    let (data, downloads) = (tmp.path().join("data"), tmp.path().join("downloads"));
    let (old, new) = (data.join("torrents"), data.join("p2p"));
    let show = tmp.path().join("Show");
    let clip = pack(&show);
    let (seeder, metadata) = seed(&show, true, SMALL).await;
    let hash = hash_of(&metadata);
    let trackers = [tracker(&[seeder.listen_addr().unwrap()]).await];
    let engine = Engine::start_in(downloads.clone(), old.clone(), false)
        .await
        .unwrap();
    let url = engine
        .stream(&hash, None, Some("1.mkv"), &trackers)
        .await
        .unwrap();
    assert_eq!(fetched(&url).await, clip);
    engine.session.stop().await;
    seeder.stop().await;
    let left = Arc::downgrade(&engine.session);
    drop(engine);
    until("the session to go", || left.strong_count() == 0).await;

    assert!(has_transfers_in(&session_dir(&data)), "before it moves");
    // Windows can't move it until its last files have closed, just after that.
    until("it to move", || migrated_session_dir(&data) == new).await;
    assert!(!old.exists());
    assert!(has_transfers_in(&session_dir(&data)), "after it moved");
    assert_eq!(
        migrated_session_dir(&data),
        new,
        "there's nothing left to do"
    );

    let engine = Engine::start_in(downloads, new, false).await.unwrap();
    assert_eq!(engine.transfers().len(), 1);
    // Nobody shares it any more, so it has to be what's already there.
    let url = engine
        .stream(&hash, None, Some("1.mkv"), &[])
        .await
        .unwrap();
    assert_eq!(fetched(&url).await, clip);
}

#[test]
fn a_new_session_is_never_replaced_by_an_old_one() {
    let tmp = tempfile::tempdir().unwrap();
    let (old, new) = (tmp.path().join("torrents"), tmp.path().join("p2p"));
    assert_eq!(migrated_session_dir(tmp.path()), new, "a first launch");
    assert!(!has_transfers_in(&new));
    for dir in [&old, &new] {
        std::fs::create_dir(dir).unwrap();
        std::fs::write(dir.join("whose"), dir.to_str().unwrap()).unwrap();
    }
    assert_eq!(migrated_session_dir(tmp.path()), new);
    for dir in [&old, &new] {
        let whose = std::fs::read_to_string(dir.join("whose")).unwrap();
        assert_eq!(whose, dir.to_str().unwrap());
    }
}

#[cfg(unix)]
#[test]
fn a_session_that_cant_be_moved_is_used_where_it_is() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let old = tmp.path().join("torrents");
    std::fs::create_dir(&old).unwrap();
    let saved = r#"{"torrents":{"0":{}}}"#;
    std::fs::write(old.join("session.json"), saved).unwrap();
    // A dead link is in the way: nothing exists there, but a folder can't replace it.
    symlink(tmp.path().join("gone"), tmp.path().join("p2p")).unwrap();
    assert_eq!(migrated_session_dir(tmp.path()), old);
    assert!(has_transfers_in(&session_dir(tmp.path())));
}

/// Streams Big Buck Bunny (Blender Foundation, CC BY 3.0)
/// through the engine: `cargo test -p rlex-core -- --ignored live_stream`.
mod live_tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "joins a public P2P swarm"]
    async fn live_stream() {
        let dir = std::env::temp_dir().join(format!("rlex-live-{}", std::process::id()));
        let engine = Engine::start_in(dir.join("downloads"), dir.join("session"), true)
            .await
            .unwrap();
        // As from a source that lists no trackers.
        let url = tokio::time::timeout(
            Duration::from_secs(120),
            engine.stream("dd8255ecdc7ca55fb0bbf81323d87062db1f6d1c", None, None, &[]),
        )
        .await
        .expect("metadata within 2 minutes")
        .unwrap();
        assert!(url.ends_with("/Big%20Buck%20Bunny.mp4"), "{url}");

        let response = tokio::time::timeout(
            Duration::from_secs(120),
            reqwest::Client::new()
                .get(&url)
                .header("Range", "bytes=0-65535")
                .send(),
        )
        .await
        .expect("first bytes within 2 minutes")
        .unwrap();
        assert_eq!(response.status(), 206);
        let bytes = response.bytes().await.unwrap();
        assert_eq!(bytes.len(), 65536);
        assert_eq!(&bytes[4..8], b"ftyp", "an MP4 starts with an ftyp box");

        let listed = engine.transfers();
        assert_eq!(listed.len(), 1);
        engine.remove(listed[0].id, true).await.unwrap();
        std::fs::remove_dir_all(dir).ok();
    }
}

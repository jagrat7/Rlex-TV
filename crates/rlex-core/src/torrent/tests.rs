//! The engine with a real session, and what it takes from a torrent.

use std::path::Path;

use super::*;

fn file(path: &str, len: u64) -> TorrentFile {
    TorrentFile {
        path: PathBuf::from(path),
        len,
        symlink: false,
    }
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
fn symlink_entries_reject_the_torrent() {
    let mut files = vec![file("Show/S01E01.mkv", 900)];
    files[0].symlink = true;
    assert_eq!(pick_file(&files, None, None), Err(Rejected::Symlink));
}

const CLIP: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/test/clip.mkv");

/// Shares `folder` from this computer alone, answering the listing a magnet
/// link would have brought.
async fn share(folder: &Path, engine: &Engine) -> (Arc<Session>, ListOnlyResponse) {
    use librqbit::spawn_utils::BlockingSpawner;
    use librqbit::{CreateTorrentOptions, ListenerOptions, create_torrent};
    let made = create_torrent(
        folder,
        CreateTorrentOptions::default(),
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
    let options = AddTorrentOptions {
        overwrite: true,
        output_folder: Some(folder.to_string_lossy().into_owned()),
        ..Default::default()
    };
    seeder
        .add_torrent(AddTorrent::from_bytes(bytes.clone()), Some(options))
        .await
        .unwrap()
        .into_handle()
        .unwrap()
        .wait_until_completed()
        .await
        .unwrap();
    let options = AddTorrentOptions {
        list_only: true,
        ..Default::default()
    };
    let listed = engine
        .session
        .add_torrent(AddTorrent::from_bytes(bytes), Some(options))
        .await
        .unwrap();
    let AddTorrentResponse::ListOnly(mut listed) = listed else {
        panic!("only listed");
    };
    listed.seen_peers = vec![seeder.listen_addr().unwrap()];
    (seeder, listed)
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

        let listed = engine.torrents();
        assert_eq!(listed.len(), 1);
        engine.remove(listed[0].id, true).await.unwrap();
        assert!(!downloads.join("Show").exists());
        assert!(!session.join(format!("fragments/{hash}-2.part")).exists());
    };
    tokio::time::timeout(Duration::from_secs(30), work)
        .await
        .expect("it all happens on this computer");
}

/// Streams Big Buck Bunny (Blender Foundation, CC BY 3.0; the WebTorrent
/// sample torrent) through the engine: `cargo test -p rlex-core -- --ignored live_stream`.
mod live_tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "joins a public BitTorrent swarm"]
    async fn live_stream() {
        let dir = std::env::temp_dir().join(format!("rlex-live-{}", std::process::id()));
        let engine = Engine::start_in(dir.join("downloads"), dir.join("session"), true)
            .await
            .unwrap();
        let trackers = [
            "udp://tracker.opentrackr.org:1337/announce".to_string(),
            "wss://tracker.webtorrent.dev".to_string(),
        ];
        let url = tokio::time::timeout(
            Duration::from_secs(120),
            engine.stream(
                "dd8255ecdc7ca55fb0bbf81323d87062db1f6d1c",
                None,
                None,
                &trackers,
            ),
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

        let listed = engine.torrents();
        assert_eq!(listed.len(), 1);
        engine.remove(listed[0].id, true).await.unwrap();
        std::fs::remove_dir_all(dir).ok();
    }
}

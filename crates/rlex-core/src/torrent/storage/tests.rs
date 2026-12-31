use super::*;

#[test]
fn folder_names_are_safe_on_windows_too() {
    assert_eq!(safe_component("Show: A/B\\C"), "Show- A-B-C");
    assert_eq!(safe_component("CON"), "_CON");
    assert_eq!(safe_component("com¹.1080p"), "_com¹.1080p");
    assert_eq!(safe_component("name...  "), "name");
    assert_eq!(safe_component(" \u{202e} "), "-");
}

const HASH: &str = "0123456789abcdef0123456789abcdef01234567";

/// A torrent of `paths`, with the first selected, on disk under `dir`.
struct Torrent {
    factory: VideoOnly,
    storage: Storage,
}

fn open(dir: &Path, paths: &[&str]) -> Torrent {
    let downloads = dir.join("downloads");
    fs::create_dir_all(&downloads).unwrap();
    let layouts = Layouts::load(downloads.clone(), &dir.join("session"));
    let files: Vec<TorrentFile> = paths
        .iter()
        .map(|path| TorrentFile {
            path: path.into(),
            len: 10,
            symlink: false,
        })
        .collect();
    let layout = layouts.plan(HASH, Some("show"), &files, 0);
    let entries: OpenEntries = files
        .iter()
        .enumerate()
        .map(|(index, file)| {
            Arc::new(Mutex::new(OpenEntry {
                root: downloads.clone(),
                relative: Path::new(&layout.sub_folder).join(&file.path),
                fragment: layouts.fragment(HASH, index),
                valid: file.valid_video(),
                real_file: None,
                fragment_file: None,
            }))
        })
        .collect();
    let factory = VideoOnly::new(layouts.clone());
    let mut controls = factory.controls.lock().unwrap();
    controls.insert(HASH.into(), entries.clone());
    drop(controls);
    Torrent {
        factory,
        storage: Storage {
            open: RwLock::new(true),
            output: PathBuf::from(&layout.sub_folder),
            entries: Arc::new(entries),
            layout,
            layouts,
        },
    }
}

fn read(torrent: &Torrent, index: usize) -> Vec<u8> {
    let mut bytes = [0; 4];
    torrent.storage.pread_exact(index, 0, &mut bytes).unwrap();
    bytes.into()
}

#[test]
fn somebody_elses_file_is_neither_written_nor_removed() {
    let tmp = tempfile::tempdir().unwrap();
    let torrent = open(tmp.path(), &["film.mkv"]);
    // It turns up after the torrent was planned.
    let real = tmp.path().join("downloads/film.mkv");
    fs::write(&real, b"mine").unwrap();
    torrent.storage.pwrite_all(0, 0, b"data").unwrap();
    assert_eq!(read(&torrent, 0), b"data");
    torrent
        .storage
        .remove_file(0, Path::new("film.mkv"))
        .unwrap();
    assert_eq!(fs::read(&real).unwrap(), b"mine");
}

#[test]
fn its_own_file_is_still_its_own_after_a_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().join("downloads/film.mkv");
    open(tmp.path(), &["film.mkv"])
        .storage
        .pwrite_all(0, 0, b"half")
        .unwrap();
    assert_eq!(fs::read(&real).unwrap(), b"half");

    let torrent = open(tmp.path(), &["film.mkv"]);
    assert_eq!(read(&torrent, 0), b"half");
    torrent.storage.pwrite_all(0, 4, b"done").unwrap();
    assert_eq!(fs::read(&real).unwrap(), b"halfdone");
    torrent
        .storage
        .remove_file(0, Path::new("film.mkv"))
        .unwrap();
    assert!(!real.exists());

    // Once it's removed, a file with that name is somebody else's.
    torrent.factory.forget(HASH);
    fs::write(&real, b"mine").unwrap();
    let torrent = open(tmp.path(), &["film.mkv"]);
    torrent.storage.pwrite_all(0, 0, b"data").unwrap();
    assert_eq!(fs::read(&real).unwrap(), b"mine");
}

#[test]
fn choosing_a_file_later_keeps_what_was_already_fetched_of_it() {
    let tmp = tempfile::tempdir().unwrap();
    let torrent = open(tmp.path(), &["1.mkv", "2.mkv", "setup.exe"]);
    torrent.storage.pwrite_all(1, 0, b"edge").unwrap();
    torrent.storage.pwrite_all(2, 0, b"MZ..").unwrap();
    let show = tmp.path().join("downloads/show");
    assert!(!show.join("2.mkv").exists());
    torrent.factory.select(HASH, 1).unwrap();
    assert_eq!(fs::read(show.join("2.mkv")).unwrap(), b"edge");
    assert_eq!(read(&torrent, 1), b"edge");
    assert!(!torrent.storage.layouts.fragment(HASH, 1).exists());
    // Never what isn't a video, even when asked.
    torrent.factory.select(HASH, 2).unwrap();
    assert_eq!(read(&torrent, 2), b"MZ..");
    assert!(!show.join("setup.exe").exists());
}

#[test]
fn a_sparse_copy_is_the_same_file() {
    let tmp = tempfile::tempdir().unwrap();
    let mut bytes = vec![0; 3 << 20];
    bytes[5] = 1;
    bytes[(2 << 20) + 9] = 2;
    fs::write(tmp.path().join("from"), &bytes).unwrap();
    let to = tmp.path().join("to");
    copy_sparse(&tmp.path().join("from"), File::create_new(&to).unwrap()).unwrap();
    assert_eq!(fs::read(to).unwrap(), bytes);
}

#[test]
fn only_empty_folders_inside_the_torrents_own_are_removed() {
    let tmp = tempfile::tempdir().unwrap();
    let torrent = open(tmp.path(), &["a/1.mkv", "a/2.mkv"]);
    let downloads = tmp.path().join("downloads");
    fs::create_dir_all(downloads.join("show/a")).unwrap();
    fs::create_dir_all(downloads.join("mine")).unwrap();
    let outside = downloads.join("mine");
    for bad in [Path::new("../mine"), &outside, Path::new("a/../../mine")] {
        assert!(torrent.storage.remove_directory_if_empty(bad).is_err());
    }
    assert!(outside.exists());
    for own in ["a", ""] {
        torrent
            .storage
            .remove_directory_if_empty(Path::new(own))
            .unwrap();
    }
    assert!(!downloads.join("show").exists());

    // One file has no folder of its own, and the download folder stays.
    let tmp = tempfile::tempdir().unwrap();
    let torrent = open(tmp.path(), &["film.mkv"]);
    torrent
        .storage
        .remove_directory_if_empty(Path::new(""))
        .unwrap();
    assert!(tmp.path().join("downloads").exists());
}

#[cfg(unix)]
#[test]
fn a_link_in_the_way_is_never_followed() {
    let tmp = tempfile::tempdir().unwrap();
    let torrent = open(tmp.path(), &["a/1.mkv", "a/2.mkv"]);
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(tmp.path().join("downloads/show")).unwrap();
    std::os::unix::fs::symlink(&outside, tmp.path().join("downloads/show/a")).unwrap();
    assert!(torrent.storage.pwrite_all(0, 0, b"data").is_err());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
fn colliding_plans_get_a_hash_suffix() {
    let tmp = tempfile::tempdir().unwrap();
    let session = tmp.path().join("session");
    let layouts = Layouts::load(tmp.path().join("downloads"), &session);
    let files = vec![TorrentFile {
        path: PathBuf::from("film.mkv"),
        len: 10,
        symlink: false,
    }];
    fs::create_dir_all(tmp.path().join("downloads")).unwrap();
    fs::write(tmp.path().join("downloads/film.mkv"), b"mine").unwrap();
    let entry = layouts.plan(
        "0123456789abcdef0123456789abcdef01234567",
        Some("film"),
        &files,
        0,
    );
    assert_eq!(entry.sub_folder, "film (01234567)");
}

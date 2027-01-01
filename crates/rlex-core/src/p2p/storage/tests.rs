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

/// A transfer of `paths`, with the first selected, on disk under `dir`.
struct Transfer {
    factory: VideoOnly,
    storage: Storage,
}

fn open(dir: &Path, paths: &[&str]) -> Transfer {
    let downloads = dir.join("downloads");
    fs::create_dir_all(&downloads).unwrap();
    let layouts = Layouts::load(downloads.clone(), &dir.join("session"));
    let files: Vec<P2pFile> = paths
        .iter()
        .map(|path| P2pFile::from_path(path.into(), 10, false))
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
                subtitle: file.valid_subtitle(),
                real_file: None,
                fragment_file: None,
            }))
        })
        .collect();
    let factory = VideoOnly::new(layouts.clone());
    let mut controls = factory.controls.lock().unwrap();
    controls.insert(HASH.into(), entries.clone());
    drop(controls);
    Transfer {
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

fn read(transfer: &Transfer, index: usize) -> Vec<u8> {
    let mut bytes = [0; 4];
    transfer.storage.pread_exact(index, 0, &mut bytes).unwrap();
    bytes.into()
}

#[test]
fn somebody_elses_file_is_neither_written_nor_removed() {
    let tmp = tempfile::tempdir().unwrap();
    let transfer = open(tmp.path(), &["film.mkv"]);
    // It turns up after the transfer was planned.
    let real = tmp.path().join("downloads/film.mkv");
    fs::write(&real, b"mine").unwrap();
    transfer.storage.pwrite_all(0, 0, b"data").unwrap();
    assert_eq!(read(&transfer, 0), b"data");
    transfer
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

    let transfer = open(tmp.path(), &["film.mkv"]);
    assert_eq!(read(&transfer, 0), b"half");
    transfer.storage.pwrite_all(0, 4, b"done").unwrap();
    assert_eq!(fs::read(&real).unwrap(), b"halfdone");
    transfer
        .storage
        .remove_file(0, Path::new("film.mkv"))
        .unwrap();
    assert!(!real.exists());

    // Once it's removed, a file with that name is somebody else's.
    transfer.factory.forget(HASH);
    fs::write(&real, b"mine").unwrap();
    let transfer = open(tmp.path(), &["film.mkv"]);
    transfer.storage.pwrite_all(0, 0, b"data").unwrap();
    assert_eq!(fs::read(&real).unwrap(), b"mine");
}

#[test]
fn choosing_a_file_later_keeps_what_was_already_fetched_of_it() {
    let tmp = tempfile::tempdir().unwrap();
    let transfer = open(tmp.path(), &["1.mkv", "2.mkv", "setup.exe"]);
    transfer.storage.pwrite_all(1, 0, b"edge").unwrap();
    transfer.storage.pwrite_all(2, 0, b"MZ..").unwrap();
    let show = tmp.path().join("downloads/show");
    assert!(!show.join("2.mkv").exists());
    transfer.factory.select(HASH, 1).unwrap();
    assert_eq!(fs::read(show.join("2.mkv")).unwrap(), b"edge");
    assert_eq!(read(&transfer, 1), b"edge");
    assert!(!transfer.storage.layouts.fragment(HASH, 1).exists());
    // Never what isn't a video, even when asked.
    transfer.factory.select(HASH, 2).unwrap();
    assert_eq!(read(&transfer, 2), b"MZ..");
    assert!(!show.join("setup.exe").exists());
}

#[test]
fn subtitles_are_published_as_text_and_never_over_somebody_elses() {
    let text = SubtitleText::read(b"1\n00:00:01,000 --> 00:00:02,000\nHi\n").unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let paths = [
        "film.mkv",
        "film.srt",
        "Subs/en.srt",
        "setup.exe",
        "readme.txt",
    ];
    let transfer = open(tmp.path(), &paths);
    let show = tmp.path().join("downloads/show");
    fs::create_dir_all(&show).unwrap();
    fs::write(show.join("film.srt"), b"mine").unwrap();
    // What a peer sends never gets their names, even when they're chosen.
    for index in 1..paths.len() {
        transfer.factory.select(HASH, index).unwrap();
        transfer.storage.pwrite_all(index, 0, b"MZ..").unwrap();
    }
    assert!(!show.join("Subs").exists());

    for (index, allowed) in [(0, false), (1, true), (2, true), (3, false), (4, false)] {
        let published = transfer.factory.publish(HASH, index, &text);
        assert_eq!(published.is_ok(), allowed, "{}", paths[index]);
    }
    assert_eq!(fs::read(show.join("film.srt")).unwrap(), b"mine");
    assert_eq!(
        fs::read_to_string(show.join("Subs/en.srt")).unwrap(),
        text.as_str()
    );
    assert_eq!(
        read(&transfer, 2),
        b"MZ..",
        "what's shared on is the original"
    );
    for never in ["setup.exe", "readme.txt"] {
        assert!(!show.join(never).exists(), "{never}");
    }

    for (index, path) in paths.iter().enumerate() {
        transfer
            .storage
            .remove_file(index, Path::new(path))
            .unwrap();
    }
    assert!(!show.join("Subs/en.srt").exists());
    assert_eq!(fs::read(show.join("film.srt")).unwrap(), b"mine");
}

#[cfg(unix)]
#[test]
fn subtitles_are_never_published_through_a_link() {
    let text = SubtitleText::read(b"1\n00:00:01,000 --> 00:00:02,000\nHi\n").unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let transfer = open(tmp.path(), &["film.mkv", "Subs/en.srt"]);
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(tmp.path().join("downloads/show")).unwrap();
    std::os::unix::fs::symlink(&outside, tmp.path().join("downloads/show/Subs")).unwrap();
    assert!(transfer.factory.publish(HASH, 1, &text).is_err());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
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
fn only_empty_folders_inside_the_transfers_own_are_removed() {
    let tmp = tempfile::tempdir().unwrap();
    let transfer = open(tmp.path(), &["a/1.mkv", "a/2.mkv"]);
    let downloads = tmp.path().join("downloads");
    fs::create_dir_all(downloads.join("show/a")).unwrap();
    fs::create_dir_all(downloads.join("mine")).unwrap();
    let outside = downloads.join("mine");
    for bad in [Path::new("../mine"), &outside, Path::new("a/../../mine")] {
        assert!(transfer.storage.remove_directory_if_empty(bad).is_err());
    }
    assert!(outside.exists());
    for own in ["a", ""] {
        transfer
            .storage
            .remove_directory_if_empty(Path::new(own))
            .unwrap();
    }
    assert!(!downloads.join("show").exists());

    // One file has no folder of its own, and the download folder stays.
    let tmp = tempfile::tempdir().unwrap();
    let transfer = open(tmp.path(), &["film.mkv"]);
    transfer
        .storage
        .remove_directory_if_empty(Path::new(""))
        .unwrap();
    assert!(tmp.path().join("downloads").exists());
}

#[cfg(unix)]
#[test]
fn a_link_in_the_way_is_never_followed() {
    let tmp = tempfile::tempdir().unwrap();
    let transfer = open(tmp.path(), &["a/1.mkv", "a/2.mkv"]);
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(tmp.path().join("downloads/show")).unwrap();
    std::os::unix::fs::symlink(&outside, tmp.path().join("downloads/show/a")).unwrap();
    assert!(transfer.storage.pwrite_all(0, 0, b"data").is_err());
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
fn colliding_plans_get_a_hash_suffix() {
    let tmp = tempfile::tempdir().unwrap();
    let session = tmp.path().join("session");
    let layouts = Layouts::load(tmp.path().join("downloads"), &session);
    let files = vec![P2pFile::from_path(PathBuf::from("film.mkv"), 10, false)];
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

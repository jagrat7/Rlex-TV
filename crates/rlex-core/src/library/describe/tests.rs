//! Whole folders as people keep them, scanned from the disk.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use crate::library::{Library, scan};

/// A library folder called `name`, with these files in it.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str, files: &[&str]) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let unique = format!("rlex-layout-{}-{n}", std::process::id());
        let root = std::env::temp_dir().join(unique).join(name);
        for file in files {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"x").unwrap();
        }
        Self(root)
    }

    /// Every file's title and video, by path.
    fn scan(&self) -> BTreeMap<String, String> {
        let files = scan(std::slice::from_ref(&self.0), &Library::default());
        let name = |path: &Path| {
            let path = path.strip_prefix(&self.0).unwrap();
            path.to_str().unwrap().replace('\\', "/")
        };
        files
            .iter()
            .map(|f| (name(&f.path), f.video_id().replacen("local:", "", 1)))
            .collect()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        std::fs::remove_dir_all(self.0.parent().unwrap()).ok();
    }
}

fn check(root: &str, files: &[(&str, &str)]) {
    let folder = Folder::new(
        root,
        &files.iter().map(|(file, _)| *file).collect::<Vec<_>>(),
    );
    let wanted: BTreeMap<String, String> = files
        .iter()
        .map(|(file, id)| (file.to_string(), id.to_string()))
        .collect();
    assert_eq!(folder.scan(), wanted);
}

/// Each of these files was a title of its own, or another show's episode.
#[test]
fn a_show_is_one_title_however_its_files_are_named() {
    check(
        "Anime",
        &[
            ("Frieren/Season 1/01.mkv", "series:frieren:1:1"),
            (
                "Frieren/Season 02 (2026) [1080p]/01.mkv",
                "series:frieren:2:1",
            ),
            ("Frieren/Season 3 - Part 2/13.mkv", "series:frieren:3:13"),
            (
                "Frieren/Season 4 + OVA/Frieren E05.mkv",
                "series:frieren:4:5",
            ),
            ("Frieren/Season 5/Disc 1/01.mkv", "series:frieren:5:1"),
            ("Frieren/Extras/OAD 01.mkv", "series:frieren:0:oad01"),
            ("Frieren/Extras/Making of.mkv", "series:frieren:0:makingof"),
            ("Frieren/Bonus Features/Tour.mkv", "series:frieren:0:tour"),
            ("Frieren/OVA/Frieren - 01.mkv", "series:frieren:0:extra1"),
            ("Frieren/NC/Frieren - NCOP1.mkv", "series:frieren:0:ncop1"),
        ],
    );
    // Numbers alone, and numbers after the title.
    check(
        "Anime",
        &[
            ("Bleach/01 - A Shinigami Is Born.mkv", "series:bleach:1:1"),
            ("Bleach/02 - Wolves.mkv", "series:bleach:1:2"),
            ("Mob/01.mkv", "series:mob:1:1"),
            ("Mob/10.mkv", "series:mob:1:10"),
            ("Dragon Ball/Episode 1.mkv", "series:dragonball:1:1"),
            ("Jujutsu/Jujutsu 09 [1080p].mkv", "series:jujutsu:1:9"),
            ("Jujutsu/Jujutsu 10 [1080p].mkv", "series:jujutsu:1:10"),
            (
                "Jujutsu/Jujutsu - 08.5 [1080p].mkv",
                "series:jujutsu:0:e085",
            ),
            ("Jujutsu/Jujutsu Ep 11.mkv", "series:jujutsu:1:11"),
            ("Jujutsu/Jujutsu - E12.mkv", "series:jujutsu:1:12"),
        ],
    );
}

#[test]
fn a_shows_romaji_and_english_names_are_one_title() {
    check(
        "Anime",
        &[
            (
                "Demon Slayer/Kimetsu no Yaiba - 01.mkv",
                "series:demonslayer:1:1",
            ),
            (
                "[Sub] Kimetsu no Yaiba - 02 [1080p].mkv",
                "series:demonslayer:1:2",
            ),
            ("Kimetsu no Yaiba S02E01.mkv", "series:demonslayer:2:1"),
        ],
    );
    // A folder of one episode each says nothing of what else they're called.
    check(
        "Videos",
        &[
            ("Watched/One Piece - 1122.mkv", "series:onepiece:1:1122"),
            ("Watched/Frieren - 03.mkv", "series:frieren:1:3"),
            ("Frieren - 04.mkv", "series:frieren:1:4"),
        ],
    );
}

#[test]
fn a_library_folder_can_be_the_show_itself() {
    check(
        "Frieren",
        &[
            ("Season 1/01.mkv", "series:frieren:1:1"),
            ("Season 2/Frieren - 02.mkv", "series:frieren:2:2"),
        ],
    );
}

#[test]
fn numbers_in_film_names_are_not_episodes() {
    check(
        "Videos",
        &[
            ("12 Monkeys/12 Monkeys.mkv", "movie:12monkeys"),
            ("42/42.mkv", "movie:42"),
            ("Best/300.mkv", "movie:300"),
            ("Best/21.mkv", "movie:21"),
            ("Rocky/Rocky 2.mkv", "movie:rocky2"),
            ("Rocky/Rocky 3.mkv", "movie:rocky3"),
            ("Star Wars Episode 4.mkv", "movie:starwarsepisode4"),
            (
                "Star.Wars.Episode.01.The.Phantom.Menace.1999.mkv",
                "movie:starwarsepisode01thephantommenace:1999",
            ),
        ],
    );
    check(
        "Movies",
        &[
            ("MCU/01 - Iron Man.mkv", "movie:01ironman"),
            ("MCU/02 - Thor.mkv", "movie:02thor"),
            ("Rocky/Rocky 02.mkv", "movie:rocky02"),
        ],
    );
}

/// One such name kept the whole library from being saved.
#[cfg(target_os = "linux")]
#[test]
fn a_file_name_that_isnt_text_doesnt_stop_the_library_being_saved() {
    use std::os::unix::ffi::OsStrExt as _;
    let folder = Folder::new("Anime", &["Frieren - 01.mkv"]);
    let odd = std::ffi::OsStr::from_bytes(b"Fr\xfferen - 02.mkv");
    std::fs::write(folder.0.join(odd), b"x").unwrap();
    let library = Library {
        files: scan(std::slice::from_ref(&folder.0), &Library::default()),
        ..Default::default()
    };
    assert_eq!(library.files.len(), 2);
    let saved = serde_json::to_vec(&library).unwrap();
    let loaded: Library = serde_json::from_slice(&saved).unwrap();
    assert_eq!(loaded.files.len(), 1);
}

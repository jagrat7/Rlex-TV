//! Manual library-match rules, stored apart from the shareable library file.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::matching::{normalize, own_name};
use super::{LocalFile, Match, Place, is_video};

pub const MATCHES_FILE: &str = "matches.json";

/// One user's explicit decision for a file, or files below a folder.
/// `to: None` means "leave these unmatched".
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MatchRule {
    /// A folder, or the one file it's for.
    pub folder: PathBuf,
    /// The normalized file-derived title.
    pub name: String,
    pub to: Option<Match>,
    /// The season the files go in, when it isn't the one their names say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<u32>,
    /// Chosen for some of a title's files. It says nothing about others of the
    /// same name.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub part: bool,
    /// Unix seconds.
    pub at: u64,
}

impl MatchRule {
    pub fn new(folder: PathBuf, own_name: &str, to: Option<Match>) -> Self {
        Self {
            folder,
            name: normalize(own_name),
            to,
            season: None,
            part: false,
            at: crate::store::now(),
        }
    }

    pub fn applies_to(&self, file: &LocalFile) -> bool {
        // A file is the one it was even if its name is read another way now.
        is_same(&file.path, &self.folder)
            || (self.name == normalize(own_name(file)) && is_inside(&file.path, &self.folder))
    }

    /// Whether this one leaves nothing for `other` to decide. A rule for a
    /// folder inside this one would otherwise go on winning.
    pub(crate) fn replaces(&self, other: &MatchRule) -> bool {
        // One file has one name, however it was read.
        (is_video(&self.folder) && is_same(&other.folder, &self.folder))
            || (other.name == self.name && is_inside(&other.folder, &self.folder))
    }

    /// Makes `file` what this says it is.
    fn decide(&self, file: &mut LocalFile) {
        let id = |m: &Option<Match>| m.as_ref().map(|m| m.id.clone());
        let place = Place {
            by_hand: self.to.is_some(),
            season: self.season.filter(|_| self.to.is_some()),
            ..Default::default()
        };
        // Its episode in the catalog still holds if nothing else changed.
        let same = id(&file.matched) == id(&self.to) && file.place.season == place.season;
        let episode = file.place.episode.filter(|_| same);
        file.matched.clone_from(&self.to);
        file.place = Place { episode, ..place };
    }
}

/// Applies manual rules over automatic matches. The longest folder prefix
/// wins; ties inside one folder use the newest rule.
pub fn apply_rules(files: &mut [LocalFile], rules: &[MatchRule]) {
    if rules.is_empty() {
        return;
    }
    for file in files {
        if let Some(rule) = rule_for(file, rules) {
            rule.decide(file);
        }
    }
}

/// The rule that decides `file`, if any does.
pub(crate) fn rule_for<'a>(file: &LocalFile, rules: &'a [MatchRule]) -> Option<&'a MatchRule> {
    rules
        .iter()
        .filter(|rule| rule.applies_to(file))
        .max_by_key(|rule| (rule.folder.components().count(), rule.at))
}

fn is_inside(path: &Path, folder: &Path) -> bool {
    path.starts_with(folder)
        || (cfg!(windows) && inside_on_windows(&path.to_string_lossy(), &folder.to_string_lossy()))
}

fn is_same(one: &Path, other: &Path) -> bool {
    if !cfg!(windows) {
        return one == other;
    }
    // Asked of every file and rule, and nearly always no.
    let (Some(a), Some(b)) = (one.file_name(), other.file_name()) else {
        return one == other;
    };
    let (a, b) = (a.to_string_lossy(), b.to_string_lossy());
    let lower = |s: &'_ str| s.chars().flat_map(char::to_lowercase).collect::<String>();
    (a == b || lower(&a) == lower(&b)) && is_inside(one, other) && is_inside(other, one)
}

/// Whether Windows finds `path` inside `folder`. It ignores case, takes either
/// slash, and has a longer way to write the same path (`\\?\D:\TV`). The folder
/// picker, the settings and an older scan needn't have used the same one.
fn inside_on_windows(path: &str, folder: &str) -> bool {
    let parts = |path: &str| -> Vec<String> {
        let path = path.replace('/', "\\").to_lowercase();
        let path = match path.strip_prefix(r"\\?\unc\") {
            Some(share) => share,
            None => path.strip_prefix(r"\\?\").unwrap_or(&path),
        };
        let parts = path
            .split('\\')
            .filter(|part| !part.is_empty() && *part != ".");
        parts.map(String::from).collect()
    };
    parts(path).starts_with(&parts(folder))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{Library, Parsed, Quality};

    fn file(path: &str, title: &str) -> LocalFile {
        LocalFile {
            path: path.into(),
            size: 0,
            modified: 0,
            parsed: Parsed {
                title: title.into(),
                ..Default::default()
            },
            quality: Quality::default(),
            cluster: String::new(),
            matched: None,
            place: Place::default(),
            remote: None,
        }
    }

    fn named_match(id: &str, name: &str) -> Option<Match> {
        Some(Match {
            id: id.into(),
            kind: "series".into(),
            name: name.into(),
            poster: None,
            background: None,
            year: None,
        })
    }

    #[test]
    fn the_longest_newest_rule_wins() {
        let mut files = [file("/tv/Show/Spinoff/Spinoff - 01.mkv", "Spinoff")];
        let outer = MatchRule {
            at: 1,
            ..MatchRule::new("/tv".into(), "Spinoff", None)
        };
        let wrong = MatchRule {
            at: 3,
            ..MatchRule::new("/tv/Show".into(), "Spinoff", None)
        };
        let right = MatchRule {
            at: 2,
            ..MatchRule::new(
                "/tv/Show/Spinoff".into(),
                "Spinoff",
                named_match("tt1", "Right"),
            )
        };
        apply_rules(&mut files, &[outer, wrong, right]);
        assert_eq!(files[0].matched.as_ref().unwrap().name, "Right");
    }

    #[test]
    fn scans_apply_rules_to_new_episodes_in_the_folder() {
        let root = std::env::temp_dir().join(format!("rlex-rules-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("Spinoff - 01.mkv"), b"x").unwrap();
        let rule = MatchRule::new(root.clone(), "Spinoff", named_match("tt9", "Spinoff"));
        let previous = Library {
            rules: vec![rule],
            ..Default::default()
        };
        let files = crate::library::scan(std::slice::from_ref(&root), &previous);
        assert_eq!(files[0].matched.as_ref().unwrap().id, "tt9");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn windows_paths_are_the_same_however_they_are_written() {
        let file = r"D:\TV\Show\Season 1\Show - 01.mkv";
        for folder in [
            r"D:\TV\Show",
            r"d:\tv\SHOW\",
            "D:/TV/Show",
            r"\\?\D:\TV\Show",
            r"D:\",
        ] {
            assert!(inside_on_windows(file, folder), "{folder}");
        }
        for folder in [r"D:\TV\Sho", r"E:\TV\Show", r"D:\TV\Show\Season 10"] {
            assert!(!inside_on_windows(file, folder), "{folder}");
        }
        let share = r"\\nas\media\Show\Show - 01.mkv";
        assert!(inside_on_windows(share, r"\\NAS\Media"));
        assert!(inside_on_windows(share, r"\\?\UNC\nas\media\show"));
        assert!(!inside_on_windows(share, r"\\nas\other"));
    }

    /// The same, asked the way the app does.
    #[cfg(windows)]
    #[test]
    fn a_rule_holds_when_windows_writes_the_folder_another_way() {
        let mut files = [file(r"D:\TV\Show\Show - 01.mkv", "Show")];
        let rule = MatchRule::new(
            r"\\?\d:\tv/show".into(),
            "Show",
            named_match("tt1", "Right"),
        );
        let newer = MatchRule::new(r"D:\TV".into(), "Show", None);
        assert!(newer.replaces(&rule));
        apply_rules(&mut files, &[rule]);
        assert_eq!(files[0].meta_id(), "tt1");
    }

    /// v0.0.16's own file.
    #[test]
    fn reads_rules_saved_before_seasons() {
        let saved = r#"[{"folder": "/tv/Show", "name": "show", "to": null, "at": 5}]"#;
        let rules: Vec<MatchRule> = serde_json::from_str(saved).unwrap();
        let known = MatchRule {
            at: 5,
            ..MatchRule::new("/tv/Show".into(), "Show", None)
        };
        assert_eq!(rules, [known]);
    }
}

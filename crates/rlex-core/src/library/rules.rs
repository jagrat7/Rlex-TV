//! Manual library-match rules, stored apart from the shareable library file.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::matching::{normalize, own_name};
use super::{Library, LocalFile, Match};

pub const MATCHES_FILE: &str = "matches.json";

/// One user's explicit decision for files below a folder. `to: None` means
/// "leave these unmatched". `name` is the normalized file-derived title.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MatchRule {
    pub folder: PathBuf,
    pub name: String,
    pub to: Option<Match>,
    /// Unix seconds.
    pub at: u64,
}

impl MatchRule {
    pub fn new(folder: PathBuf, own_name: &str, to: Option<Match>) -> Self {
        Self {
            folder,
            name: normalized_name(own_name),
            to,
            at: crate::store::now(),
        }
    }

    pub fn applies_to(&self, file: &LocalFile) -> bool {
        self.name == normalize(own_name(file)) && file.path.starts_with(&self.folder)
    }
}

pub fn normalized_name(name: &str) -> String {
    normalize(name)
}

/// Applies manual rules over automatic matches. The longest folder prefix
/// wins; ties inside one folder use the newest rule.
pub fn apply_rules(library: &mut Library, rules: &[MatchRule]) {
    if rules.is_empty() {
        return;
    }
    for file in &mut library.files {
        let rule = rules
            .iter()
            .filter(|rule| rule.applies_to(file))
            .max_by_key(|rule| (rule.folder.components().count(), rule.at));
        if let Some(rule) = rule {
            file.matched = rule.to.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{Parsed, Quality};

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
        let mut library = Library {
            files: vec![file("/tv/Show/Spinoff/Spinoff - 01.mkv", "Spinoff")],
            ..Default::default()
        };
        let outer = MatchRule {
            folder: "/tv".into(),
            name: normalize("Spinoff"),
            to: None,
            at: 1,
        };
        let wrong = MatchRule {
            folder: "/tv/Show".into(),
            name: normalize("Spinoff"),
            to: None,
            at: 3,
        };
        let right = MatchRule {
            folder: "/tv/Show/Spinoff".into(),
            name: normalize("Spinoff"),
            to: named_match("tt1", "Right"),
            at: 2,
        };
        apply_rules(&mut library, &[outer, wrong, right]);
        assert_eq!(library.files[0].matched.as_ref().unwrap().name, "Right");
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
}

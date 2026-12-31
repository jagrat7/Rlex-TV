//! Manual library-match operations on [`Core`], kept separate so the backend
//! state module stays small enough to review.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};

use anyhow::anyhow;

use crate::library::{LocalFile, MATCHES_FILE, Match, MatchRule, MatchSuggestion};
use crate::state::Core;
use crate::store;
use crate::watch::PlayItem;

impl Core {
    // Manual library matches

    /// Rules that match this computer's files of a title with `to`, or keep
    /// them unmatched. Each covers its folder, for episodes still to come, as
    /// long as that takes in no other title's files.
    pub fn new_match_rules(&self, meta_id: &str, to: Option<&Match>) -> Vec<MatchRule> {
        let (mine, others): (Vec<&LocalFile>, Vec<&LocalFile>) = self
            .library
            .files
            .iter()
            .partition(|file| file.meta_id() == meta_id);
        let mut by_name: BTreeMap<String, Vec<&LocalFile>> = BTreeMap::new();
        for file in mine {
            let name = file.parsed.own_name().to_string();
            by_name.entry(name).or_default().push(file);
        }
        let mut rules = Vec::new();
        for (name, files) in by_name {
            let rule = |folder: PathBuf| MatchRule::new(folder, &name, to.cloned());
            let only_these = |rule: &MatchRule| !others.iter().any(|file| rule.applies_to(file));
            let whole = show_folder(&files).map(rule).filter(only_these);
            if let Some(whole) = whole {
                rules.push(whole);
                continue;
            }
            let folders: HashSet<&Path> = files.iter().filter_map(|f| f.path.parent()).collect();
            for folder in folders {
                let of_folder = rule(folder.to_path_buf());
                if only_these(&of_folder) {
                    rules.push(of_folder);
                    continue;
                }
                // Another title of the same name is in there too.
                let files = files.iter().filter(|f| f.path.parent() == Some(folder));
                rules.extend(files.map(|file| rule(file.path.clone())));
            }
        }
        rules
    }

    /// Adds rules, in place of any for the same folder and name, and moves
    /// watch history to the corrected video ids. Nothing changes unless the
    /// rules are on disk first.
    pub fn apply_match_rules(&mut self, new: Vec<MatchRule>) -> anyhow::Result<()> {
        let mut rules = self.library.rules.clone();
        rules.retain(|known| {
            !new.iter()
                .any(|rule| known.folder == rule.folder && known.name == rule.name)
        });
        rules.extend(new.iter().cloned());
        save_match_rules(&rules)?;
        let before = self.progress_snapshot(|file| new.iter().any(|rule| rule.applies_to(file)));
        self.library.rules = rules;
        self.finish_match_rule_change(before);
        Ok(())
    }

    /// Removes the rules that decide a title's files, which become unmatched
    /// until the next lookup. `false` when there are none. Nothing changes
    /// unless that's on disk first.
    pub fn clear_match_rules(&mut self, meta_id: &str) -> anyhow::Result<bool> {
        let removed = self.rules_for_title(meta_id);
        if removed.is_empty() {
            return Ok(false);
        }
        let mut rules = self.library.rules.clone();
        rules.retain(|rule| !removed.contains(rule));
        save_match_rules(&rules)?;
        let governed = |file: &LocalFile| removed.iter().any(|rule| rule.applies_to(file));
        let before = self.progress_snapshot(governed);
        self.library.rules = rules;
        self.library.forget_misses(governed);
        for file in self.library.files.iter_mut().filter(|file| governed(file)) {
            file.matched = None;
        }
        self.finish_match_rule_change(before);
        Ok(true)
    }

    /// The rules that cover this computer's files of a title.
    pub fn rules_for_title(&self, meta_id: &str) -> Vec<MatchRule> {
        let files: Vec<&LocalFile> = self
            .library
            .files
            .iter()
            .filter(|file| file.meta_id() == meta_id)
            .collect();
        let covers = |rule: &&MatchRule| files.iter().any(|file| rule.applies_to(file));
        self.library.rules.iter().filter(covers).cloned().collect()
    }

    /// Match candidates for a manual fix. They are suggestions only; nothing
    /// is applied here. `kind` is the likelier one, and goes first.
    pub fn suggest_matches(
        &self,
        query: &str,
        kind: Option<&str>,
    ) -> impl Future<Output = anyhow::Result<Vec<MatchSuggestion>>> + Send + 'static {
        let client = self.client.clone();
        let query = query.to_string();
        let kind = kind.map(str::to_string);
        async move { crate::library::suggest_matches(&client, &query, kind.as_deref()).await }
    }

    /// Old video ids for files a rule change touches, keyed by their index in
    /// the immutable file list.
    fn progress_snapshot(&self, affected: impl Fn(&LocalFile) -> bool) -> HashMap<usize, String> {
        self.library
            .files
            .iter()
            .enumerate()
            .filter(|(_, file)| affected(file))
            .map(|(index, file)| (index, file.video_id()))
            .collect()
    }

    fn finish_match_rule_change(&mut self, before: HashMap<usize, String>) {
        crate::library::apply_rules(&mut self.library.files, &self.library.rules);
        let still_used: HashSet<String> = self
            .library
            .files
            .iter()
            .chain(&self.library.shared)
            .map(LocalFile::video_id)
            .collect();
        let moves = before
            .into_iter()
            .filter_map(|(index, old)| {
                let file = self.library.files.get(index)?;
                let item = play_item(file);
                (item.video_id != old).then_some((old, item))
            })
            .collect::<Vec<_>>();
        if self.watch.move_progress(moves, &still_used) {
            self.save_watch();
        }
        self.save_library();
    }
}

fn save_match_rules(rules: &[MatchRule]) -> anyhow::Result<()> {
    store::save(MATCHES_FILE, &rules)
        .map_err(|err| anyhow!("Couldn't save library match rules: {err:#}"))
}

/// The folder all of `files` are in, above any that only name a season.
fn show_folder(files: &[&LocalFile]) -> Option<PathBuf> {
    let mut folder = files.first()?.path.parent()?;
    while !files.iter().all(|file| file.path.starts_with(folder)) {
        folder = folder.parent()?;
    }
    while crate::library::is_season_folder(folder) {
        folder = folder.parent()?;
    }
    // A whole drive isn't a title's folder.
    folder.file_name()?;
    Some(folder.to_path_buf())
}

fn play_item(file: &LocalFile) -> PlayItem {
    PlayItem {
        meta_id: file.meta_id(),
        kind: file
            .matched
            .as_ref()
            .map_or_else(|| file.parsed.kind().to_string(), |m| m.kind.clone()),
        name: file
            .matched
            .as_ref()
            .map_or_else(|| file.parsed.title.clone(), |m| m.name.clone()),
        poster: file.matched.as_ref().and_then(|m| m.poster.clone()),
        video_id: file.video_id(),
        episode_label: file.episode_label(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{Library, Quality};

    fn file(path: &str) -> LocalFile {
        let name = Path::new(path).file_stem().unwrap().to_str().unwrap();
        let parsed = crate::library::parse_name(name);
        LocalFile {
            path: path.into(),
            size: 1,
            modified: 0,
            quality: Quality::default(),
            cluster: format!("series:{}", parsed.title.to_lowercase()),
            parsed,
            matched: None,
            remote: None,
        }
    }

    fn core(paths: &[&str]) -> Core {
        let mut core = Core::empty();
        core.library = Library {
            files: paths.iter().map(|path| file(path)).collect(),
            ..Default::default()
        };
        core
    }

    fn right() -> Match {
        Match {
            id: "tt2".into(),
            kind: "series".into(),
            name: "The Right Spinoff".into(),
            poster: None,
            background: None,
            year: None,
        }
    }

    fn folders(rules: &[MatchRule]) -> Vec<&str> {
        let mut folders: Vec<_> = rules.iter().map(|r| r.folder.to_str().unwrap()).collect();
        folders.sort_unstable();
        folders
    }

    #[test]
    fn manual_rules_apply_move_progress_and_clear() {
        let mut core = core(&["/tv/Wrong/Spinoff - 01.mkv"]);
        let old = play_item(&core.library.files[0]);
        assert!(old.video_id.starts_with("local:"));
        core.watch.record(&old, 120.0, 1000.0);

        let rules = core.new_match_rules(&old.meta_id, Some(&right()));
        assert_eq!(folders(&rules), ["/tv/Wrong"]);
        core.apply_match_rules(rules).unwrap();
        assert_eq!(core.library.files[0].meta_id(), "tt2");
        assert!(core.watch.get("tt2:1:1").is_some());
        assert!(core.watch.get(&old.video_id).is_none());
        assert_eq!(core.rules_for_title("tt2").len(), 1);

        assert!(core.clear_match_rules("tt2").unwrap());
        assert!(core.library.files[0].matched.is_none());
        assert!(core.watch.get("tt2:1:1").is_none());
        assert!(core.watch.get(&old.video_id).is_some());
        assert!(core.library.rules.is_empty());
        assert!(!core.clear_match_rules("tt2").unwrap());
    }

    #[test]
    fn a_rule_covers_the_show_and_no_other_title() {
        // Both seasons, so a third one too.
        let shows = core(&[
            "/tv/Show/Season 1/Show S01E01.mkv",
            "/tv/Show/Season 2/Show S02E01.mkv",
            "/tv/Other/Other S01E01.mkv",
        ]);
        let rules = shows.new_match_rules("local:series:show", None);
        assert_eq!(folders(&rules), ["/tv/Show"]);
        let one = core(&["/tv/Show/Season 1/Show S01E01.mkv"]);
        let rules = one.new_match_rules("local:series:show", None);
        assert_eq!(folders(&rules), ["/tv/Show"]);

        // Two shows of one name, one of them in two places.
        let mut same = core(&[
            "/tv/A/Who S01E01.mkv",
            "/tv/B/Who S02E01.mkv",
            "/tv/C/Who S01E01.mkv",
            "/tv/B/Who S05E01.mkv",
        ]);
        for later in [2, 3] {
            same.library.files[later].cluster = "series:who:2005".into();
        }
        let rules = same.new_match_rules("local:series:who", Some(&right()));
        assert_eq!(folders(&rules), ["/tv/A", "/tv/B/Who S02E01.mkv"]);
        same.apply_match_rules(rules).unwrap();
        let ids: Vec<_> = same.library.files.iter().map(LocalFile::meta_id).collect();
        let later = "local:series:who:2005";
        assert_eq!(ids, ["tt2", "tt2", later, later]);
    }

    /// A path that isn't UTF-8 can't be written to `matches.json`.
    #[cfg(target_os = "linux")]
    #[test]
    fn rules_that_cant_be_saved_change_nothing() {
        use std::os::unix::ffi::OsStrExt as _;
        let mut core = core(&["/tv/Spinoff - 01.mkv"]);
        let old = play_item(&core.library.files[0]);
        core.watch.record(&old, 120.0, 1000.0);
        let unsaveable = MatchRule::new(
            std::ffi::OsStr::from_bytes(b"/tv/\xff").into(),
            "Spinoff",
            Some(right()),
        );
        let mut rules = core.new_match_rules(&old.meta_id, Some(&right()));
        rules.push(unsaveable.clone());
        assert!(core.apply_match_rules(rules).is_err());
        assert!(core.library.rules.is_empty());
        assert!(core.library.files[0].matched.is_none());
        assert!(core.watch.get(&old.video_id).is_some());

        // The same for taking one away while another can't be written.
        let rule = MatchRule::new("/tv".into(), "Spinoff", Some(right()));
        core.library.rules = vec![rule, unsaveable];
        core.library.files[0].matched = Some(right());
        assert!(core.clear_match_rules("tt2").is_err());
        assert_eq!(core.library.rules.len(), 2);
        assert_eq!(core.library.files[0].meta_id(), "tt2");
    }
}

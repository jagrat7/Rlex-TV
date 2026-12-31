//! Manual library-match operations on [`Core`], kept separate so the backend
//! state module stays small enough to review.

use std::collections::{HashMap, HashSet};
use std::future::Future;

use anyhow::anyhow;

use crate::library::{
    MATCHES_FILE, LocalFile, MatchRule, MatchSuggestion, normalized_name,
};
use crate::state::Core;
use crate::store;
use crate::watch::PlayItem;

impl Core {
    // Manual library matches

    /// Applies or replaces one folder/name rule, moves any matching watch
    /// history to the corrected video ids, and saves both files.
    pub fn apply_match_rule(&mut self, rule: MatchRule) -> anyhow::Result<()> {
        let before = self.progress_snapshot(|file| rule.applies_to(file));
        self.library
            .rules
            .retain(|known| !(known.folder == rule.folder && known.name == rule.name));
        self.library.rules.push(rule);
        self.finish_match_rule_change(before);
        self.save_match_rules()
    }

    /// Removes matching folder/name rules. Files they governed become
    /// unmatched unless another rule still covers them. Returns whether one
    /// was removed.
    pub fn clear_match_rule(&mut self, folder: &std::path::Path, name: &str) -> anyhow::Result<bool> {
        let name = normalized_name(name);
        let removed: Vec<MatchRule> = self
            .library
            .rules
            .iter()
            .filter(|rule| rule.folder == folder && rule.name == name)
            .cloned()
            .collect();
        if removed.is_empty() {
            return Ok(false);
        }
        let before = self.progress_snapshot(|file| {
            removed.iter().any(|rule| rule.applies_to(file))
        });
        self.library
            .rules
            .retain(|rule| !(rule.folder == folder && rule.name == name));
        let rules = self.library.rules.clone();
        for file in &mut self.library.files {
            if removed.iter().any(|rule| rule.applies_to(file))
                && !rules.iter().any(|rule| rule.applies_to(file))
            {
                file.matched = None;
            }
        }
        // The manual answer may previously have hidden an automatic miss.
        self.library.misses.clear();
        self.finish_match_rule_change(before);
        self.save_match_rules()?;
        Ok(true)
    }

    /// Rules affecting the files currently grouped under a title.
    pub fn rules_for_title(&self, meta_id: &str) -> Vec<MatchRule> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for file in self
            .library
            .files
            .iter()
            .chain(&self.library.shared)
            .filter(|file| file.meta_id() == meta_id)
        {
            for rule in &self.library.rules {
                if rule.applies_to(file)
                    && seen.insert((rule.folder.clone(), rule.name.clone(), rule.at))
                {
                    out.push(rule.clone());
                }
            }
        }
        out
    }

    /// Match candidates for a manual fix. They are suggestions only; nothing
    /// is applied here.
    pub fn suggest_matches(
        &self,
        query: &str,
        kind: Option<&str>,
    ) -> impl Future<Output = anyhow::Result<Vec<MatchSuggestion>>> + Send + 'static {
        let client = self.client.clone();
        let query = query.to_string();
        let kind = kind.map(str::to_string);
        async move {
            crate::library::suggest_matches(&client, &query, kind.as_deref()).await
        }
    }

    fn save_match_rules(&self) -> anyhow::Result<()> {
        store::save(MATCHES_FILE, &self.library.rules)
            .map_err(|err| anyhow!("Couldn't save library match rules: {err:#}"))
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
        let rules = self.library.rules.clone();
        crate::library::apply_rules(&mut self.library, &rules);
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
    use crate::library::{Library, Match, Parsed, Quality};
    use crate::watch::PlayItem;

    fn spinoff_file() -> LocalFile {
        LocalFile {
            path: "/tv/Wrong/Spinoff - 01.mkv".into(),
            size: 1,
            modified: 0,
            parsed: Parsed {
                title: "Spinoff".into(),
                episode: Some(1),
                ..Default::default()
            },
            quality: Quality::default(),
            cluster: "series:spinoff".into(),
            matched: None,
            remote: None,
        }
    }

    #[test]
    fn manual_rules_apply_move_progress_and_clear() {
        let mut core = Core::empty();
        let file = spinoff_file();
        let old_item = PlayItem {
            meta_id: file.meta_id(),
            kind: "series".into(),
            name: "Spinoff".into(),
            poster: None,
            video_id: file.video_id(),
            episode_label: file.episode_label(),
        };
        assert!(old_item.video_id.starts_with("local:"));
        core.watch.record(&old_item, 120.0, 1000.0);
        core.library = Library {
            files: vec![file],
            ..Default::default()
        };

        let correct = Match {
            id: "tt2".into(),
            kind: "series".into(),
            name: "The Right Spinoff".into(),
            poster: None,
            background: None,
            year: None,
        };
        core.apply_match_rule(MatchRule::new(
            "/tv/Wrong".into(),
            "Spinoff",
            Some(correct),
        ))
        .unwrap();
        assert_eq!(core.library.files[0].meta_id(), "tt2");
        assert!(core.watch.get("tt2:1:1").is_some());
        assert!(core.watch.get(&old_item.video_id).is_none());
        assert_eq!(core.rules_for_title("tt2").len(), 1);

        assert!(
            core.clear_match_rule(std::path::Path::new("/tv/Wrong"), "Spinoff")
                .unwrap()
        );
        assert!(core.library.files[0].matched.is_none());
        assert!(core.watch.get("tt2:1:1").is_none());
        assert!(core.watch.get(&old_item.video_id).is_some());
        assert!(core.library.rules.is_empty());
    }
}

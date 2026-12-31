//! Manual library-match operations on [`Core`], kept separate so the backend
//! state module stays small enough to review.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};

use anyhow::bail;

use crate::addons::Meta;
use crate::library::{
    Catalog, Library, LocalFile, MATCHES_FILE, Match, MatchRule, MatchSuggestion, Place, normalize,
    rule_for,
};
use crate::state::Core;
use crate::store;
use crate::watch::PlayItem;

impl Core {
    // Manual library matches

    /// Rules that match these files on this computer with `to`, in `season` when
    /// one is given, or keep them unmatched. Each covers its folder, for episodes
    /// still to come, as long as that takes in no other file there is.
    pub fn new_match_rules(
        &self,
        files: &HashSet<PathBuf>,
        to: Option<&Match>,
        season: Option<u32>,
    ) -> Vec<MatchRule> {
        let (mine, others): (Vec<&LocalFile>, Vec<&LocalFile>) = self
            .library
            .files
            .iter()
            .partition(|file| files.contains(&file.path));
        let key = |file: &LocalFile| normalize(file.parsed.own_name());
        let mut by_name: BTreeMap<String, Vec<&LocalFile>> = BTreeMap::new();
        for file in mine {
            by_name.entry(key(file)).or_default().push(file);
        }
        let mut rules = Vec::new();
        for (name, files) in by_name {
            let part = others.iter().any(|other| {
                key(other) == name && files.iter().any(|f| f.cluster == other.cluster)
            });
            let rule = |folder: PathBuf| MatchRule {
                season,
                part,
                ..MatchRule::new(folder, &name, to.cloned())
            };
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

    /// Adds rules, in place of any they leave nothing to decide, and moves
    /// watch history to the corrected video ids. Nothing changes unless the
    /// rules are on disk first.
    pub fn apply_match_rules(&mut self, new: Vec<MatchRule>) -> anyhow::Result<()> {
        let mut rules = self.library.rules.clone();
        rules.retain(|known| !new.iter().any(|rule| rule.replaces(known)));
        rules.extend(new.iter().cloned());
        save_match_rules(&rules)?;
        let before = self.progress_snapshot(|file| new.iter().any(|rule| rule.applies_to(file)));
        self.library.rules = rules;
        self.finish_match_change(before);
        Ok(())
    }

    /// Takes what an automatic lookup of `files` came to, in place of the
    /// user's own choice. Files it couldn't look up are left unmatched if the
    /// user had chosen for them, and as they were if not. Nothing changes unless
    /// the choices are gone from the disk first.
    pub fn use_automatic_match(
        &mut self,
        files: &HashSet<PathBuf>,
        found: &Library,
    ) -> anyhow::Result<()> {
        let mine = |file: &LocalFile| files.contains(&file.path);
        let known = &self.library.rules;
        let covers = |rule: &&MatchRule| {
            let mut of_mine = self.library.files.iter().filter(|file| mine(file));
            of_mine.any(|file| rule.applies_to(file))
        };
        let removed: Vec<MatchRule> = known.iter().filter(covers).cloned().collect();
        let mut rules: Vec<MatchRule> = known
            .iter()
            .filter(|rule| !removed.contains(rule))
            .cloned()
            .collect();
        // What they say about files that aren't meant to change still holds.
        let others = self.library.files.iter().filter(|file| !mine(file));
        rules.extend(others.filter_map(|file| {
            let decided = rule_for(file, known).filter(|rule| removed.contains(rule))?;
            Some(MatchRule {
                folder: file.path.clone(),
                part: true,
                ..decided.clone()
            })
        }));
        if !removed.is_empty() {
            save_match_rules(&rules)?;
        }
        let before = self.progress_snapshot(mine);
        self.library.rules = rules;
        self.library.forget_misses(mine);
        for file in self.library.files.iter_mut().filter(|file| mine(file)) {
            if file.place.by_hand || removed.iter().any(|rule| rule.applies_to(file)) {
                file.matched = None;
                file.place = Place::default();
            }
        }
        self.library.take_matches(found);
        self.finish_match_change(before);
        Ok(())
    }

    /// The rules that cover any of these files.
    pub fn rules_for(&self, files: &HashSet<PathBuf>) -> Vec<MatchRule> {
        let covered = |rule: &&MatchRule| {
            let mut library = self.library.files.iter();
            library.any(|file| files.contains(&file.path) && rule.applies_to(file))
        };
        self.library.rules.iter().filter(covered).cloned().collect()
    }

    /// Finds the episodes of a show's files in its catalog, `meta`, where they're
    /// numbered another way: on from the season before, or from the first.
    pub fn line_up(&mut self, meta: &Meta) {
        if meta.kind != "series" || meta.videos.is_empty() {
            return;
        }
        let of_show = |file: &LocalFile| file.matched.as_ref().is_some_and(|m| m.id == meta.id);
        let before = self.progress_snapshot(of_show);
        if before.is_empty() {
            return;
        }
        let catalog = Catalog::new(meta);
        let files = self.library.files.iter_mut().filter(|file| of_show(file));
        let changed = files.fold(false, |changed, file| file.line_up(&catalog) | changed);
        if changed {
            self.finish_match_change(before);
        }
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

    /// Old video ids for files a change touches, keyed by their index in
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

    fn finish_match_change(&mut self, before: HashMap<usize, String>) {
        crate::library::apply_rules(&mut self.library.files, &self.library.rules);
        if self.scanning {
            let files = &self.library.files;
            self.decided
                .extend(before.keys().map(|&index| files[index].path.clone()));
        }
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
    if let Some(rule) = rules.iter().find(|rule| rule.folder.to_str().is_none()) {
        bail!(
            "“{}” has characters that can't be saved. Rename it, then try again.",
            rule.folder.display()
        );
    }
    store::save(MATCHES_FILE, &rules)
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
        kind: file.kind().to_string(),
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
mod tests;

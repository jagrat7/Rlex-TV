//! Manual library matches and watch progress migration.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::{LibraryService, WatchService};
use crate::addons::Meta;
use crate::library::{Catalog, Library, LocalFile, Match, MatchRule, Place, normalize, rule_for};
use crate::watch::PlayItem;

impl LibraryService {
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
    /// watch history to the corrected video ids. Rules, library files and watch
    /// history commit together in one SQLite transaction; nothing changes on error.
    pub fn apply_match_rules(
        &mut self,
        history: &mut WatchService,
        new: Vec<MatchRule>,
    ) -> anyhow::Result<()> {
        self.ensure_rules_loaded()?;
        let mut next_rules = self.library.rules.clone();
        next_rules.retain(|known| !new.iter().any(|rule| rule.replaces(known)));
        next_rules.extend(new.iter().cloned());
        let before = self.progress_snapshot(|file| new.iter().any(|rule| rule.applies_to(file)));
        let (indices, mut files) = self.stage_files(&before);
        crate::library::apply_rules(&mut files, &next_rules);
        self.commit_staged_change(
            history,
            before,
            indices.into_iter().zip(files).collect(),
            Some(next_rules),
            None,
        )
    }

    /// Takes what an automatic lookup of `files` came to, in place of the
    /// user's own choice. Files it couldn't look up are left unmatched if the
    /// user had chosen for them, and as they were if not. Rules, library files,
    /// misses and watch history commit together in one SQLite transaction.
    pub fn use_automatic_match(
        &mut self,
        history: &mut WatchService,
        files: &HashSet<PathBuf>,
        found: &Library,
    ) -> anyhow::Result<()> {
        self.ensure_rules_loaded()?;
        let mine = |file: &LocalFile| files.contains(&file.path);
        let known = &self.library.rules;
        let covers = |rule: &&MatchRule| {
            let mut of_mine = self.library.files.iter().filter(|file| mine(file));
            of_mine.any(|file| rule.applies_to(file))
        };
        let removed: Vec<MatchRule> = known.iter().filter(covers).cloned().collect();
        let mut next_rules: Vec<MatchRule> = known
            .iter()
            .filter(|rule| !removed.contains(rule))
            .cloned()
            .collect();
        // What they say about files that aren't meant to change still holds.
        let others = self.library.files.iter().filter(|file| !mine(file));
        next_rules.extend(others.filter_map(|file| {
            let decided = rule_for(file, known).filter(|rule| removed.contains(rule))?;
            Some(MatchRule {
                folder: file.path.clone(),
                part: true,
                ..decided.clone()
            })
        }));
        let found_paths: HashSet<&Path> = found.files.iter().map(|f| f.path.as_path()).collect();
        let before =
            self.progress_snapshot(|file| mine(file) || found_paths.contains(file.path.as_path()));
        let (indices, staged_files) = self.stage_files(&before);
        let mut staged = Library {
            files: staged_files,
            misses: self.library.misses.clone(),
            ..Default::default()
        };
        staged.forget_misses(mine);
        for file in staged.files.iter_mut().filter(|file| mine(file)) {
            if file.place.by_hand || removed.iter().any(|rule| rule.applies_to(file)) {
                file.matched = None;
                file.place = Place::default();
            }
        }
        staged.take_matches(found);
        crate::library::apply_rules(&mut staged.files, &next_rules);
        let next_rules = (!removed.is_empty()).then_some(next_rules);
        self.commit_staged_change(
            history,
            before,
            indices.into_iter().zip(staged.files).collect(),
            next_rules,
            Some(staged.misses),
        )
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
    pub fn line_up(&mut self, history: &mut WatchService, meta: &Meta) {
        if meta.kind != "series" || meta.videos.is_empty() {
            return;
        }
        let of_show = |file: &LocalFile| file.matched.as_ref().is_some_and(|m| m.id == meta.id);
        let catalog = Catalog::new(meta);
        for file in &mut self.library.shared {
            if of_show(file) {
                file.align_shared(&catalog);
            }
        }
        self.catalogs.insert(meta.id.clone(), catalog);
        let before = self.progress_snapshot(of_show);
        if before.is_empty() {
            return;
        }
        let catalog = &self.catalogs[&meta.id];
        let (indices, mut files) = self.stage_files(&before);
        let changed = files
            .iter_mut()
            .fold(false, |changed, file| file.line_up(catalog) | changed);
        if !changed {
            return;
        }
        crate::library::apply_rules(&mut files, &self.library.rules);
        if let Err(err) = self.commit_staged_change(
            history,
            before,
            indices.into_iter().zip(files).collect(),
            None,
            None,
        ) {
            log::error!("saving episode alignment: {err:#}");
        }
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

    fn stage_files(&self, before: &HashMap<usize, String>) -> (Vec<usize>, Vec<LocalFile>) {
        let mut indices: Vec<usize> = before.keys().copied().collect();
        indices.sort_unstable();
        let files = indices
            .iter()
            .map(|&index| self.library.files[index].clone())
            .collect();
        (indices, files)
    }

    fn commit_staged_change(
        &mut self,
        history: &mut WatchService,
        before: HashMap<usize, String>,
        staged: Vec<(usize, LocalFile)>,
        next_rules: Option<Vec<MatchRule>>,
        next_misses: Option<HashSet<String>>,
    ) -> anyhow::Result<()> {
        let staged_by_idx: HashMap<usize, &LocalFile> =
            staged.iter().map(|(index, file)| (*index, file)).collect();
        let still_used: HashSet<String> = self
            .library
            .files
            .iter()
            .enumerate()
            .map(|(index, file)| {
                staged_by_idx
                    .get(&index)
                    .copied()
                    .unwrap_or(file)
                    .video_id()
            })
            .chain(self.library.shared.iter().map(LocalFile::video_id))
            .collect();
        let moves = staged
            .iter()
            .filter_map(|(index, file)| {
                let old = before.get(index)?;
                let item = play_item(file);
                (item.video_id != *old).then_some((old.clone(), item))
            })
            .collect::<Vec<_>>();
        let watch_delta = history.watch.plan_move_progress(moves, &still_used);
        let combined_watch = history.combine_pending_delta(&watch_delta);
        self.store.commit_match_change(
            next_rules.as_deref(),
            &staged,
            &self.library.files,
            !self.db_files_synced,
            next_misses.as_ref(),
            &combined_watch,
        )?;
        self.db_files_synced = true;
        if let Some(rules) = next_rules {
            self.library.rules = rules;
        }
        if let Some(misses) = next_misses {
            self.library.misses = misses;
        }
        for (index, file) in staged {
            if self.scanning {
                self.decided.insert(file.path.clone());
            }
            self.library.files[index] = file;
        }
        history.watch.apply_delta(watch_delta);
        history.clear_pending_delta();
        Ok(())
    }

    fn ensure_rules_loaded(&mut self) -> anyhow::Result<()> {
        if self.rules_loaded {
            return Ok(());
        }
        let mut existing = self.store.load_match_rules()?;
        for rule in &self.library.rules {
            existing.retain(|known| !rule.replaces(known));
            existing.push(rule.clone());
        }
        self.library.rules = existing;
        self.rules_loaded = true;
        Ok(())
    }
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

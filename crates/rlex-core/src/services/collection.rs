use super::WatchService;
use crate::library::{Catalog, Library, LibraryTitle, LocalFile};
use crate::store::Store;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

mod matching;

pub struct LibraryService {
    store: Store,
    library: Library,
    // Metadata can arrive before a peer responds, and outlive its next refresh.
    catalogs: HashMap<String, Catalog>,
    scanning: bool,
    queued_rescan: Option<bool>,
    decided: HashSet<PathBuf>,
    db_files_synced: bool,
    rules_loaded: bool,
}

impl LibraryService {
    pub fn load(store: &Store) -> Self {
        let (library, rules_loaded) = store.load_library();
        Self {
            store: store.clone(),
            library,
            catalogs: HashMap::new(),
            scanning: false,
            queued_rescan: None,
            decided: HashSet::new(),
            db_files_synced: true,
            rules_loaded,
        }
    }

    pub fn library(&self) -> &Library {
        &self.library
    }

    pub fn scanning(&self) -> bool {
        self.scanning
    }

    /// Ends the active scan and returns `Some(retry_unmatched)` if another
    /// rescan was requested while it ran.
    pub fn end_scan(&mut self) -> Option<bool> {
        self.scanning = false;
        self.decided.clear();
        self.queued_rescan.take()
    }

    pub fn scan(
        &mut self,
        folders: &[PathBuf],
        retry_unmatched: bool,
    ) -> Option<impl Future<Output = Result<Library, tokio::task::JoinError>> + Send + 'static>
    {
        let previous = self.begin_scan(retry_unmatched)?;
        let folders = folders.to_owned();
        // Walking the folders blocks, so it runs on Tokio's blocking pool.
        let scan = async move {
            tokio::task::spawn_blocking(move || {
                let files = crate::library::scan(&folders, &previous);
                Library { files, ..previous }
            })
            .await
        };
        Some(scan)
    }

    /// What a rescan starts from, marking one as running; `None` while one
    /// already is, queueing a follow-up scan instead. `retry_unmatched` asks
    /// Cinemeta again about files it didn't know before.
    pub fn begin_scan(&mut self, retry_unmatched: bool) -> Option<Library> {
        if self.scanning {
            self.queued_rescan = Some(self.queued_rescan.unwrap_or(false) || retry_unmatched);
            return None;
        }
        self.scanning = true;
        self.queued_rescan = None;
        self.decided.clear();
        let mut previous = self.library.clone();
        if retry_unmatched {
            previous.misses.clear();
        }
        Some(previous)
    }

    pub fn library_title(&self, meta_id: &str) -> Option<LibraryTitle> {
        self.library.title(meta_id)
    }

    /// Local files of a title, or of one of its episodes; copies of a video
    /// best first.
    pub fn local_files(&self, meta_id: &str, video_id: Option<&str>) -> Vec<LocalFile> {
        self.library.files_for(meta_id, video_id)
    }

    /// Takes the result of a scan. Other computers' files stay as they are, and
    /// so does what the user decided while it ran.
    pub fn set_library(&mut self, history: &mut WatchService, mut library: Library) {
        library.keep_decisions(&self.library, &self.decided);
        let delta = library.plan_carry_progress(&self.library, &history.watch);
        history.apply_and_persist_delta(delta);
        let shared = std::mem::take(&mut self.library.shared);
        self.library = Library { shared, ..library };
        self.db_files_synced = false;
    }

    /// A resume from Home may be the first time we need this show's catalog.
    pub fn needs_shared_alignment(&self, id: &str) -> bool {
        !self.catalogs.contains_key(id)
            && self.library.shared.iter().any(|f| {
                f.matched.as_ref().is_some_and(|m| m.id == id)
                    && f.place.episode.is_none()
                    && f.parsed.episode.is_some()
            })
    }

    /// Replaces what one computer shares.
    pub fn set_shared(&mut self, token: &str, mut files: Vec<LocalFile>) {
        for file in &mut files {
            if let Some(m) = &file.matched
                && let Some(catalog) = self.catalogs.get(&m.id)
            {
                file.align_shared(catalog);
            }
        }
        let shared = &mut self.library.shared;
        shared.retain(|f| f.remote.as_ref().is_some_and(|r| r.token != token));
        shared.extend(files);
    }

    pub fn finish_scan(
        &mut self,
        history: &mut WatchService,
        mut library: Library,
    ) -> Option<bool> {
        library.keep_decisions(&self.library, &self.decided);
        let delta = library.plan_carry_progress(&self.library, &history.watch);
        let combined = history.combine_pending_delta(&delta);
        match self.store.save_library_scan(&library, &combined) {
            Ok(()) => {
                history.watch.apply_delta(delta);
                history.clear_pending_delta();
                self.db_files_synced = true;
            }
            Err(err) => {
                log::error!("saving the library: {err:#}");
                history.watch.apply_delta(delta.clone());
                history.defer_delta(delta);
                self.db_files_synced = false;
            }
        }
        let shared = std::mem::take(&mut self.library.shared);
        self.library = Library { shared, ..library };
        self.end_scan()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::Match;
    use tempfile::TempDir;

    fn movie_match(id: &str, name: &str) -> Match {
        Match {
            id: id.into(),
            kind: "movie".into(),
            name: name.into(),
            poster: None,
            background: None,
            year: Some("2010".into()),
        }
    }

    #[test]
    fn failed_scan_can_be_restarted_without_stale_decisions() {
        let mut service = LibraryService::load(&Store::temporary());
        assert!(service.begin_scan(false).is_some());
        service.decided.insert("film.mkv".into());
        assert!(service.begin_scan(true).is_none());
        assert_eq!(service.decided.len(), 1);
        assert_eq!(service.end_scan(), Some(true));
        assert!(service.begin_scan(false).is_some());
        assert!(service.decided.is_empty());
    }

    #[test]
    fn queued_rescan_coalesces_retry_unmatched_and_runs_once_after_finish() {
        let store = Store::temporary();
        let mut service = LibraryService::load(&store);
        let mut history = WatchService::load(&store);
        service.library.misses.insert("movie:unknown".into());

        let first = service.begin_scan(false).unwrap();
        assert!(service.begin_scan(false).is_none());
        assert!(service.begin_scan(true).is_none());
        assert!(service.begin_scan(false).is_none());

        let queued = service.finish_scan(&mut history, first);
        assert_eq!(queued, Some(true));
        assert!(!service.scanning());

        let second = service.begin_scan(queued.unwrap()).unwrap();
        assert!(second.misses.is_empty());
        assert_eq!(service.finish_scan(&mut history, second), None);
        assert!(!service.scanning());
    }

    #[test]
    fn failed_scan_runs_queued_rescan_once_without_looping() {
        let mut service = LibraryService::load(&Store::temporary());

        assert!(service.begin_scan(false).is_some());
        assert!(service.begin_scan(false).is_none());
        assert!(service.begin_scan(true).is_none());

        assert_eq!(service.end_scan(), Some(true));
        assert!(!service.scanning());

        assert!(service.begin_scan(true).is_some());
        assert_eq!(service.end_scan(), None);
        assert!(!service.scanning());
    }

    #[test]
    fn fix_match_decisions_survive_first_scan_and_queued_followup_scan() {
        let dir = TempDir::new().unwrap();
        let folder_a = dir.path().join("a");
        let folder_b = dir.path().join("b");
        std::fs::create_dir(&folder_a).unwrap();
        std::fs::create_dir(&folder_b).unwrap();
        let file_a = folder_a.join("Harbour Lights (2010).mkv");
        let file_b = folder_b.join("Signal Tower (2014).mkv");
        std::fs::write(&file_a, b"").unwrap();
        std::fs::write(&file_b, b"").unwrap();

        let store = Store::temporary();
        let mut service = LibraryService::load(&store);
        let mut history = WatchService::load(&store);

        let initial_prev = service.begin_scan(false).unwrap();
        let initial = Library {
            files: crate::library::scan(std::slice::from_ref(&folder_a), &initial_prev),
            ..initial_prev
        };
        assert_eq!(service.finish_scan(&mut history, initial), None);

        let first_prev = service.begin_scan(false).unwrap();
        let first_scanned = Library {
            files: crate::library::scan(std::slice::from_ref(&folder_a), &first_prev),
            ..first_prev
        };
        let rules_a = service.new_match_rules(
            &HashSet::from([file_a.clone()]),
            Some(&movie_match("tt1111111", "Harbour Lights Fixed")),
            None,
        );
        service.apply_match_rules(&mut history, rules_a).unwrap();
        assert!(service.begin_scan(false).is_none());

        service.set_library(&mut history, first_scanned.clone());
        let queued = service.finish_scan(&mut history, first_scanned);
        assert_eq!(queued, Some(false));

        let second_prev = service.begin_scan(queued.unwrap()).unwrap();
        let second_scanned = Library {
            files: crate::library::scan(&[folder_a, folder_b], &second_prev),
            ..second_prev
        };
        service.set_library(&mut history, second_scanned.clone());
        let rules_b = service.new_match_rules(
            &HashSet::from([file_b.clone()]),
            Some(&movie_match("tt2222222", "Signal Tower Fixed")),
            None,
        );
        service.apply_match_rules(&mut history, rules_b).unwrap();
        assert_eq!(service.finish_scan(&mut history, second_scanned), None);

        let reloaded = LibraryService::load(&store);
        for check in [&service, &reloaded] {
            let mut ids: Vec<_> = check
                .library()
                .titles()
                .into_iter()
                .map(|t| (t.meta_id, t.name))
                .collect();
            ids.sort();
            assert_eq!(
                ids,
                vec![
                    ("tt1111111".into(), "Harbour Lights Fixed".into()),
                    ("tt2222222".into(), "Signal Tower Fixed".into()),
                ]
            );
        }
    }
}

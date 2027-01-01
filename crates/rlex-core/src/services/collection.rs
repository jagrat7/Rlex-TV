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

    pub fn end_scan(&mut self) {
        self.scanning = false;
        self.decided.clear();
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
    /// already is. `retry_unmatched` asks Cinemeta again about files it
    /// didn't know before.
    pub fn begin_scan(&mut self, retry_unmatched: bool) -> Option<Library> {
        if self.scanning {
            return None;
        }
        self.scanning = true;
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

    pub fn finish_scan(&mut self, history: &mut WatchService, mut library: Library) {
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
        self.end_scan();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_scan_can_be_restarted_without_stale_decisions() {
        let mut service = LibraryService::load(&Store::temporary());
        assert!(service.begin_scan(false).is_some());
        service.decided.insert("film.mkv".into());
        assert!(service.begin_scan(true).is_none());
        assert_eq!(service.decided.len(), 1);
        service.end_scan();
        assert!(service.begin_scan(false).is_some());
        assert!(service.decided.is_empty());
    }
}

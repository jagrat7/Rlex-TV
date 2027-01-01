use crate::store::Store;
use crate::tracks::{Track, TrackChoices, TrackKind};
use crate::watch::{PlayItem, WatchDelta, WatchState};

pub struct WatchService {
    store: Store,
    pub(super) watch: WatchState,
    tracks: TrackChoices,
    pending_watch_delta: WatchDelta,
}

impl WatchService {
    pub fn load(store: &Store) -> Self {
        Self {
            store: store.clone(),
            watch: store.load_watch(),
            tracks: store.load_tracks(),
            pending_watch_delta: WatchDelta::default(),
        }
    }

    pub fn watch(&self) -> &WatchState {
        &self.watch
    }

    pub fn tracks(&self) -> &TrackChoices {
        &self.tracks
    }

    pub fn started(&mut self, item: &PlayItem) {
        self.watch.started(item);
        self.save_watch_entry(&item.video_id);
    }

    pub fn record(&mut self, item: &PlayItem, position: f64, duration: f64) {
        self.watch.record(item, position, duration);
        self.save_watch_entry(&item.video_id);
    }

    fn save_watch_entry(&mut self, video_id: &str) {
        let Some(entry) = self.watch.get(video_id).cloned() else {
            return;
        };
        if self.pending_watch_delta.is_empty() {
            if let Err(err) = self.store.upsert_watch_entry(&entry) {
                log::error!("saving watch history: {err:#}");
                self.pending_watch_delta.merge(WatchDelta {
                    upserted: vec![entry],
                    deleted: Vec::new(),
                });
            }
            return;
        }
        let mut combined = self.pending_watch_delta.clone();
        combined.merge(WatchDelta {
            upserted: vec![entry],
            deleted: Vec::new(),
        });
        match self.store.apply_watch_delta(&combined) {
            Ok(()) => self.pending_watch_delta = WatchDelta::default(),
            Err(err) => {
                log::error!("saving watch history: {err:#}");
                self.pending_watch_delta = combined;
            }
        }
    }

    pub(super) fn combine_pending_delta(&self, next: &WatchDelta) -> WatchDelta {
        let mut combined = self.pending_watch_delta.clone();
        combined.merge(next.clone());
        combined
    }

    pub(super) fn clear_pending_delta(&mut self) {
        self.pending_watch_delta = WatchDelta::default();
    }

    pub(super) fn defer_delta(&mut self, delta: WatchDelta) {
        self.pending_watch_delta.merge(delta);
    }

    pub(super) fn apply_and_persist_delta(&mut self, delta: WatchDelta) {
        let combined = self.combine_pending_delta(&delta);
        self.watch.apply_delta(delta);
        if combined.is_empty() {
            return;
        }
        match self.store.apply_watch_delta(&combined) {
            Ok(()) => self.clear_pending_delta(),
            Err(err) => {
                log::error!("saving watch history: {err:#}");
                self.pending_watch_delta = combined;
            }
        }
    }

    pub fn choose(&mut self, tracks: &[Track], kind: TrackKind, id: Option<i64>) {
        self.tracks.choose(tracks, kind, id);
        if let Err(err) = self.store.upsert_track_choice(kind, &self.tracks) {
            log::error!("saving the chosen audio and subtitles: {err:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_and_subtitle_choice_stay_in_their_profile() {
        let store = Store::temporary();
        let mut history = WatchService::load(&store);
        let item = PlayItem {
            meta_id: "tt1".into(),
            video_id: "tt1".into(),
            kind: "movie".into(),
            name: "Film".into(),
            poster: None,
            episode_label: None,
        };
        history.record(&item, 120., 1000.);
        history.choose(&[], TrackKind::Sub, None);
        let saved = WatchService::load(&store);
        assert_eq!(saved.watch.resume_position("tt1"), Some(120.));
        assert!(saved.tracks.subtitles.is_some());
        let other = WatchService::load(&Store::temporary());
        assert!(other.watch.get("tt1").is_none());
        assert!(other.tracks.subtitles.is_none());
    }
}

use crate::store::Store;
use crate::tracks::{Track, TrackChoices, TrackKind};
use crate::watch::PlayItem;
use crate::watch::WatchState;

pub struct WatchService {
    store: Store,
    pub(super) watch: WatchState,
    tracks: TrackChoices,
}

impl WatchService {
    pub fn load(store: &Store) -> Self {
        Self {
            store: store.clone(),
            watch: store.load(WatchState::FILE),
            tracks: store.load(TrackChoices::FILE),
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
        self.save_watch();
    }

    pub fn record(&mut self, item: &PlayItem, position: f64, duration: f64) {
        self.watch.record(item, position, duration);
        self.save_watch();
    }

    pub(super) fn save_watch(&self) {
        if let Err(err) = self.store.save(WatchState::FILE, &self.watch) {
            log::error!("saving watch history: {err:#}");
        }
    }

    pub fn choose(&mut self, tracks: &[Track], kind: TrackKind, id: Option<i64>) {
        self.tracks.choose(tracks, kind, id);
        if let Err(err) = self.store.save(TrackChoices::FILE, &self.tracks) {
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

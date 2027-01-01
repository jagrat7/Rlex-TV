//! Episode-ratings orchestration on the catalog.

use futures::FutureExt as _;
use futures::future::BoxFuture;

use super::{CatalogService, PreferencesService};
use crate::addons::Meta;
use crate::episode_ratings::EpisodeRatings;
use crate::store;

pub type EpisodeRatingsRequest = BoxFuture<'static, anyhow::Result<Option<EpisodeRatings>>>;

impl CatalogService {
    /// Fresh cached episode scores for a series, if it has any.
    pub fn episode_ratings(&self, meta_id: &str) -> Option<&EpisodeRatings> {
        self.episode_ratings
            .cache
            .entries
            .get(meta_id)
            .filter(|entry| entry.is_fresh(store::now()))
            .map(|entry| &entry.ratings)
    }

    /// The background fetch that refreshes a series' episode scores. `None`
    /// for movies, series without episodes, fresh cache entries, and fetches
    /// already running.
    pub fn episode_ratings_request(
        &mut self,
        prefs: &PreferencesService,
        meta: &Meta,
    ) -> Option<EpisodeRatingsRequest> {
        if meta.kind != "series" || meta.videos.is_empty() {
            return None;
        }
        if self.episode_ratings(meta.id.as_str()).is_some()
            || !self.episode_ratings.in_flight.insert(meta.id.clone())
        {
            return None;
        }
        // Never the built-in key: season endpoints are one request per season.
        let key = prefs.own_omdb_key();
        let meta = meta.clone();
        Some(async move { crate::episode_ratings::fetch(&meta, key.as_deref()).await }.boxed())
    }

    /// Applies a finished episode-ratings fetch.
    pub fn episode_ratings_fetched(
        &mut self,
        meta_id: &str,
        result: anyhow::Result<Option<EpisodeRatings>>,
    ) {
        self.episode_ratings.in_flight.remove(meta_id);
        match result {
            Ok(Some(ratings)) if !ratings.scores.is_empty() => {
                self.episode_ratings.cache.insert(meta_id, ratings);
                if let Some(entry) = self.episode_ratings.cache.entries.get(meta_id)
                    && let Err(err) = self.store.upsert_episode_ratings(meta_id, entry)
                {
                    log::error!("saving episode ratings: {err:#}");
                }
            }
            Ok(_) => {}
            Err(err) => log::warn!("episode ratings for {meta_id}: {err:#}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_only_series_with_episodes_once() {
        let mut catalog = CatalogService::load(&store::Store::temporary());

        let prefs = PreferencesService::load(&catalog.store);
        let movie: Meta = serde_json::from_value(serde_json::json!({
            "id": "tt1", "type": "movie", "name": "Movie"
        }))
        .unwrap();
        assert!(catalog.episode_ratings_request(&prefs, &movie).is_none());

        let series: Meta = serde_json::from_value(serde_json::json!({
            "id": "tt2", "type": "series", "name": "Show",
            "videos": [{"id": "tt2:1:1", "season": 1, "episode": 1}]
        }))
        .unwrap();
        assert!(catalog.episode_ratings_request(&prefs, &series).is_some());
        assert!(catalog.episode_ratings_request(&prefs, &series).is_none());
        catalog.episode_ratings_fetched("tt2", Ok(None));
        assert!(catalog.episode_ratings_request(&prefs, &series).is_some());
    }

    #[test]
    fn fetched_scores_are_cached() {
        let store = store::Store::temporary();
        let mut catalog = CatalogService::load(&store);
        let ratings = EpisodeRatings {
            source: "TVmaze".into(),
            scores: [("tt2:1:1".to_string(), 8.5)].into_iter().collect(),
        };
        catalog.episode_ratings_fetched("tt2", Ok(Some(ratings)));
        assert_eq!(
            CatalogService::load(&store)
                .episode_ratings("tt2")
                .unwrap()
                .scores["tt2:1:1"],
            8.5
        );
    }
}

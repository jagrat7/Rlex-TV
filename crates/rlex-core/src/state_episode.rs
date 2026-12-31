//! Episode-ratings orchestration on [`Core`].

use futures::FutureExt as _;
use futures::future::BoxFuture;

use crate::addons::Meta;
use crate::episode_ratings::EpisodeRatings;
use crate::state::Core;
use crate::store;

pub type EpisodeRatingsRequest = BoxFuture<'static, anyhow::Result<Option<EpisodeRatings>>>;

impl Core {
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
    pub fn episode_ratings_request(&mut self, meta: &Meta) -> Option<EpisodeRatingsRequest> {
        if meta.kind != "series" || meta.videos.is_empty() {
            return None;
        }
        if self.episode_ratings(meta.id.as_str()).is_some()
            || !self.episode_ratings.in_flight.insert(meta.id.clone())
        {
            return None;
        }
        // Never the built-in key: season endpoints are one request per season.
        let key = self.own_omdb_key();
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
                self.episode_ratings.cache.save();
            }
            Ok(_) => {}
            Err(err) => log::warn!("episode ratings for {meta_id}: {err:#}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Core;

    #[test]
    fn requests_only_series_with_episodes_once() {
        let mut core = Core::empty();
        let movie: Meta = serde_json::from_value(serde_json::json!({
            "id": "tt1", "type": "movie", "name": "Movie"
        }))
        .unwrap();
        assert!(core.episode_ratings_request(&movie).is_none());

        let series: Meta = serde_json::from_value(serde_json::json!({
            "id": "tt2", "type": "series", "name": "Show",
            "videos": [{"id": "tt2:1:1", "season": 1, "episode": 1}]
        }))
        .unwrap();
        assert!(core.episode_ratings_request(&series).is_some());
        assert!(core.episode_ratings_request(&series).is_none());
        core.episode_ratings_fetched("tt2", Ok(None));
        assert!(core.episode_ratings_request(&series).is_some());
    }

    #[test]
    fn fetched_scores_are_cached() {
        let mut core = Core::empty();
        let ratings = EpisodeRatings {
            source: "TVmaze".into(),
            scores: [("tt2:1:1".to_string(), 8.5)].into_iter().collect(),
        };
        core.episode_ratings_fetched("tt2", Ok(Some(ratings)));
        assert_eq!(core.episode_ratings("tt2").unwrap().scores["tt2:1:1"], 8.5);
    }
}

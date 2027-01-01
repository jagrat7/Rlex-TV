use super::PreferencesService;
use crate::addons::{self, Addon, CINEMETA_URL, Meta, Stream};
use crate::episode_ratings::EpisodeRatingsState;
use crate::library::{Library, MatchSuggestion};
use crate::ratings::{Fetched, OmdbError, Ratings, RatingsCache, Sources};
use crate::store::{self, Store};
use anyhow::anyhow;
use futures::FutureExt as _;
use futures::future::{BoxFuture, join_all};
use std::collections::HashSet;
use std::future::Future;

mod episodes;
mod subtitles;
pub use episodes::EpisodeRatingsRequest;

/// A catalog an addon offers, shown as a row of posters.
#[derive(Clone, Debug, PartialEq)]
pub struct CatalogRef {
    pub title: String,
    pub base_url: String,
    pub kind: String,
    pub id: String,
}

#[derive(Clone, Debug)]
pub struct CatalogRow {
    pub title: String,
    pub items: Vec<Meta>,
}

/// A playable stream and the name of the source that offered it.
#[derive(Clone, Debug)]
pub struct FoundStream {
    pub source: String,
    pub stream: Stream,
}

#[derive(Clone, Debug, Default)]
pub struct StreamResults {
    /// Deduplicated, in source order, each source's own order kept.
    pub streams: Vec<FoundStream>,
    /// Sources that failed, and why.
    pub failures: Vec<(String, String)>,
    /// How many sources were asked. Zero means none is installed for this type.
    pub asked: usize,
}

impl StreamResults {
    pub fn playable(&self) -> impl Iterator<Item = &FoundStream> {
        self.streams.iter().filter(|f| f.stream.is_playable())
    }
}

pub struct CatalogService {
    store: Store,
    client: addons::Client,
    subtitles: crate::subtitles::online::Client,
    ratings: RatingsState,
    episode_ratings: EpisodeRatingsState,
}

impl CatalogService {
    pub fn load(store: &Store) -> Self {
        Self {
            store: store.clone(),
            client: addons::Client::new(),
            subtitles: Default::default(),
            ratings: RatingsState::new(store),
            episode_ratings: EpisodeRatingsState::load(store),
        }
    }

    /// Fetches an addon's manifest, to validate it before it's added.
    pub fn fetch_addon(
        &self,
        addons: &[Addon],
        url: &str,
    ) -> anyhow::Result<impl Future<Output = anyhow::Result<Addon>> + Send + 'static> {
        let base_url = addons::normalize_url(url)?;
        if addons.iter().any(|a| a.base_url == base_url) {
            return Err(anyhow!("That source is already added"));
        }
        let client = self.client.clone();
        Ok(async move {
            let manifest = client.manifest(&base_url).await?;
            Ok(Addon { base_url, manifest })
        })
    }

    // Browsing

    /// Rows for the home page: Cinemeta's lists, then any catalog an installed
    /// addon offers without needing a search term.
    pub fn home_catalogs(&self, addons: &[Addon]) -> Vec<CatalogRef> {
        let cinemeta = [
            ("movie", "top", "Popular movies"),
            ("series", "top", "Popular series"),
            ("movie", "imdbRating", "Top rated movies"),
            ("series", "imdbRating", "Top rated series"),
        ]
        .map(|(kind, id, title)| CatalogRef {
            title: title.to_string(),
            base_url: CINEMETA_URL.to_string(),
            kind: kind.to_string(),
            id: id.to_string(),
        });
        let from_addons = addons.iter().flat_map(|addon| {
            addon
                .manifest
                .catalogs
                .iter()
                .filter(|c| !c.needs_extra())
                .map(|c| CatalogRef {
                    title: format!("{} · {}", c.name.as_deref().unwrap_or(&c.id), addon.name()),
                    base_url: addon.base_url.clone(),
                    kind: c.kind.clone(),
                    id: c.id.clone(),
                })
        });
        cinemeta.into_iter().chain(from_addons).collect()
    }

    pub fn catalog(
        &self,
        catalog: &CatalogRef,
    ) -> impl Future<Output = anyhow::Result<Vec<Meta>>> + Send + 'static {
        let client = self.client.clone();
        let catalog = catalog.clone();
        async move {
            client
                .catalog(&catalog.base_url, &catalog.kind, &catalog.id, &[])
                .await
        }
    }

    /// Cinemeta's popular titles of one kind in one genre, for "More like
    /// this".
    pub fn genre(
        &self,
        kind: &str,
        genre: &str,
    ) -> impl Future<Output = anyhow::Result<Vec<Meta>>> + Send + 'static {
        let client = self.client.clone();
        let (kind, genre) = (kind.to_string(), genre.to_string());
        async move {
            client
                .catalog(CINEMETA_URL, &kind, "top", &[("genre", &genre)])
                .await
        }
    }

    /// Searches Cinemeta's movies and series, and any addon catalog that takes
    /// a search term. Rows that come back empty are left out.
    pub fn search(
        &self,
        addons: &[Addon],
        query: &str,
    ) -> impl Future<Output = anyhow::Result<Vec<CatalogRow>>> + Send + 'static {
        let query = query.trim().to_string();
        let mut targets = vec![
            (
                "Movies".to_string(),
                CINEMETA_URL.to_string(),
                "movie".to_string(),
                "top".to_string(),
            ),
            (
                "Series".to_string(),
                CINEMETA_URL.to_string(),
                "series".to_string(),
                "top".to_string(),
            ),
        ];
        for addon in addons {
            for catalog in addon
                .manifest
                .catalogs
                .iter()
                .filter(|c| c.supports_extra("search"))
            {
                targets.push((
                    format!(
                        "{} · {}",
                        catalog.name.as_deref().unwrap_or(&catalog.id),
                        addon.name()
                    ),
                    addon.base_url.clone(),
                    catalog.kind.clone(),
                    catalog.id.clone(),
                ));
            }
        }
        let client = self.client.clone();
        async move {
            if query.is_empty() {
                return Ok(Vec::new());
            }
            let extra = [("search", query.as_str())];
            let results = join_all(
                targets
                    .iter()
                    .map(|(_, base, kind, id)| client.catalog(base, kind, id, &extra)),
            )
            .await;
            let mut rows = Vec::new();
            let mut first_error = None;
            for ((title, ..), result) in targets.into_iter().zip(results) {
                match result {
                    Ok(items) if !items.is_empty() => rows.push(CatalogRow { title, items }),
                    Ok(_) => {}
                    Err(err) => {
                        log::warn!("search in {title}: {err:#}");
                        first_error.get_or_insert(err);
                    }
                }
            }
            match first_error {
                Some(err) if rows.is_empty() => Err(err),
                _ => Ok(rows),
            }
        }
    }

    /// Full metadata, with episodes for a series. Cinemeta answers IMDb ids;
    /// other ids go to the installed addons that claim them.
    pub fn meta(
        &self,
        addons: &[Addon],
        kind: &str,
        id: &str,
    ) -> impl Future<Output = anyhow::Result<Meta>> + Send + 'static {
        let mut providers: Vec<String> = Vec::new();
        if id.starts_with("tt") {
            providers.push(CINEMETA_URL.to_string());
        }
        providers.extend(
            addons
                .iter()
                .filter(|a| a.provides("meta", kind, id))
                .map(|a| a.base_url.clone()),
        );
        let client = self.client.clone();
        let (kind, id) = (kind.to_string(), id.to_string());
        async move {
            let mut last_error = anyhow!("no source has details for {id}");
            for base in providers {
                match client.meta(&base, &kind, &id).await {
                    Ok(meta) => return Ok(meta),
                    Err(err) => last_error = err,
                }
            }
            Err(last_error)
        }
    }

    /// Asks every installed source for streams of a video.
    pub fn streams(
        &self,
        addons: &[Addon],
        kind: &str,
        video_id: &str,
    ) -> impl Future<Output = anyhow::Result<StreamResults>> + Send + 'static {
        let sources: Vec<Addon> = addons
            .iter()
            .filter(|a| a.provides("stream", kind, video_id))
            .cloned()
            .collect();
        let client = self.client.clone();
        let (kind, video_id) = (kind.to_string(), video_id.to_string());
        async move {
            let results = join_all(
                sources
                    .iter()
                    .map(|addon| client.streams(&addon.base_url, &kind, &video_id)),
            )
            .await;
            let mut out = StreamResults {
                asked: sources.len(),
                ..Default::default()
            };
            let mut seen = HashSet::new();
            for (addon, result) in sources.iter().zip(results) {
                match result {
                    Ok(streams) => {
                        for stream in streams {
                            let rejected = stream
                                .info_hash
                                .as_deref()
                                .is_some_and(crate::p2p::is_hash_rejected);
                            if !rejected && seen.insert(stream.dedupe_key()) {
                                out.streams.push(FoundStream {
                                    source: addon.name().to_string(),
                                    stream,
                                });
                            }
                        }
                    }
                    Err(err) => out
                        .failures
                        .push((addon.name().to_string(), format!("{err:#}"))),
                }
            }
            Ok(out)
        }
    }

    /// Match a scan or a manual retry using the same catalog client.
    pub fn match_files(
        &self,
        mut library: Library,
    ) -> impl Future<Output = Library> + Send + 'static {
        let client = self.client.clone();
        async move {
            crate::library::match_files(&client, &mut library).await;
            library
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
}
// Ratings

/// Review scores: the disk cache, fetches in flight, and any problem with
/// the OMDb key.
struct RatingsState {
    cache: RatingsCache,
    sources: Sources,
    in_flight: HashSet<String>,
    /// The OMDb key itself failed (invalid, or out of quota). Only Wikidata
    /// is asked until the key changes or the problem expires, so a bad key
    /// doesn't burn requests.
    key_error: Option<KeyError>,
}

struct KeyError {
    message: String,
    /// Unix seconds when the key is tried again. A shared built-in key gets
    /// its daily quota back, so a failure isn't forever.
    retry_at: u64,
}

impl KeyError {
    fn active(&self) -> bool {
        store::now() < self.retry_at
    }
}

impl RatingsState {
    fn new(store: &Store) -> Self {
        Self {
            cache: RatingsCache::load(store),
            sources: Sources::new(),
            in_flight: HashSet::new(),
            key_error: None,
        }
    }
}

/// A ratings fetch to run: the key it uses, and the request.
pub type RatingsRequest = (Option<String>, BoxFuture<'static, anyhow::Result<Fetched>>);

impl CatalogService {
    /// Cached scores for an IMDb id, possibly older than a week.
    pub fn ratings(&self, imdb_id: &str) -> Option<Ratings> {
        self.ratings.cache.get(imdb_id).map(|e| e.ratings.clone())
    }

    /// The request that refreshes a title's scores: Wikidata first, then
    /// OMDb for what it lacks. `None` when the cache is fresh, the id isn't
    /// an IMDb id, or a fetch for it is already running.
    ///
    /// Ask only for the title on screen, never for catalog rows: the free
    /// OMDb key allows 1000 requests a day.
    pub fn ratings_request(
        &mut self,
        prefs: &PreferencesService,
        imdb_id: &str,
    ) -> Option<RatingsRequest> {
        if !crate::ratings::is_imdb_id(imdb_id) {
            return None;
        }
        if self
            .ratings
            .cache
            .get(imdb_id)
            .is_some_and(|e| e.is_fresh(store::now()))
        {
            return None;
        }
        if !self.ratings.in_flight.insert(imdb_id.to_string()) {
            return None;
        }
        let key = self.usable_omdb_key(prefs);
        let sources = self.ratings.sources.clone();
        let id = imdb_id.to_string();
        let request = {
            let key = key.clone();
            async move { sources.fetch(key.as_deref(), &id).await }.boxed()
        };
        Some((key, request))
    }

    pub fn ratings_fetched(
        &mut self,
        prefs: &PreferencesService,
        imdb_id: &str,
        key: Option<String>,
        result: anyhow::Result<Fetched>,
    ) {
        self.ratings.in_flight.remove(imdb_id);
        let same_key = self.usable_omdb_key(prefs) == key;
        // A key exists but was held back because it had failed.
        let held_back = key.is_none() && prefs.omdb_key().is_some();
        let (ratings, omdb_error) = match result {
            Ok(Fetched {
                ratings,
                omdb_error,
            }) => (Some(ratings), omdb_error),
            Err(err) => (None, Some(err)),
        };
        // Whatever went wrong with OMDb, keep what Wikidata had until it answers.
        let mut retry_soon = omdb_error.is_some();
        if let Some(err) = &omdb_error {
            let key_problem = err
                .downcast_ref::<OmdbError>()
                .is_some_and(OmdbError::is_key_error);
            if key_problem && same_key {
                let message = format!("{err:#}");
                log::warn!("ratings: {message}");
                self.ratings.key_error = Some(KeyError {
                    message,
                    retry_at: store::now() + crate::ratings::RETRY_SECS,
                });
            }
        }
        // Scores fetched for an older key may lack what the new one adds;
        // the next view fetches again.
        let Some(ratings) = ratings.filter(|_| same_key) else {
            return;
        };
        // Without a key that is only resting, OMDb may add more soon.
        retry_soon |= !ratings.has_critics() && held_back;
        if retry_soon {
            self.ratings.cache.insert_briefly(imdb_id, ratings);
        } else {
            self.ratings.cache.insert(imdb_id, ratings);
        }
        if let Some(entry) = self.ratings.cache.get(imdb_id)
            && let Err(err) = self.store.upsert_rating(imdb_id, entry)
        {
            log::error!("saving ratings: {err:#}");
        }
    }

    /// Saves the user's own OMDb key (`None` or blank removes it, going back
    /// to the built-in key), forgets any problem the old key had, and drops
    /// cached titles the new key might fill in.
    pub fn set_omdb_key(
        &mut self,
        prefs: &mut PreferencesService,
        key: Option<String>,
    ) -> anyhow::Result<()> {
        let key = key.map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
        prefs.set_omdb_key(key)?;
        self.ratings.key_error = None;
        self.ratings.in_flight.clear();
        self.ratings.cache.drop_incomplete();
        // A new key can promote a Cinemeta fallback to OMDb on the next view.
        self.episode_ratings.cache.entries.clear();
        self.episode_ratings.in_flight.clear();
        if let Err(err) = self.store.invalidate_ratings_for_key_change() {
            log::error!("invalidating ratings caches: {err:#}");
        }
        Ok(())
    }

    /// Why the OMDb key isn't working, if it isn't.
    pub fn ratings_error(&self) -> Option<&str> {
        let error = self.ratings.key_error.as_ref().filter(|e| e.active())?;
        Some(error.message.as_str())
    }

    /// One OMDb request with `key` (blank: the key in use), caching nothing.
    pub fn omdb_test(
        &self,
        prefs: &PreferencesService,
        key: &str,
    ) -> anyhow::Result<(
        String,
        impl Future<Output = anyhow::Result<Ratings>> + Send + 'static,
    )> {
        let key = match key.trim() {
            "" => prefs.omdb_key(),
            typed => Some(typed.to_string()),
        }
        .ok_or_else(|| anyhow!("Enter a key first"))?;
        let sources = self.ratings.sources.clone();
        let request = {
            let key = key.clone();
            async move { sources.test_omdb(&key).await }
        };
        Ok((key, request))
    }

    /// A test of `key` passed: if it's the key in use, its error is over.
    pub fn omdb_key_works(&mut self, prefs: &PreferencesService, key: &str) {
        if prefs.omdb_key().as_deref() == Some(key) {
            self.ratings.key_error = None;
        }
    }

    /// The configured key, unless it failed within the last hour.
    fn usable_omdb_key(&self, prefs: &PreferencesService) -> Option<String> {
        let resting = self
            .ratings
            .key_error
            .as_ref()
            .is_some_and(KeyError::active);
        prefs.omdb_key().filter(|_| !resting)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::episode_ratings::EpisodeRatings;

    #[test]
    fn changing_key_persists_and_invalidates_both_caches() {
        let store = Store::temporary();
        let mut prefs = PreferencesService::load(&store);
        let mut catalog = CatalogService::load(&store);
        catalog.ratings.cache.insert("tt1", Ratings::default());
        catalog.ratings.cache.save(&store);
        catalog.episode_ratings_fetched(
            "tt1",
            Ok(Some(EpisodeRatings {
                source: "Cinemeta".into(),
                scores: [("tt1:1:1".into(), 7.)].into_iter().collect(),
            })),
        );
        let mut catalog = CatalogService::load(&store);
        assert!(catalog.ratings("tt1").is_some());
        assert!(catalog.episode_ratings("tt1").is_some());
        catalog
            .set_omdb_key(&mut prefs, Some(" custom ".into()))
            .unwrap();
        let catalog = CatalogService::load(&store);
        assert!(catalog.ratings("tt1").is_none());
        assert!(catalog.episode_ratings("tt1").is_none());
        assert_eq!(
            PreferencesService::load(&store).own_omdb_key().as_deref(),
            Some("custom")
        );
    }
}

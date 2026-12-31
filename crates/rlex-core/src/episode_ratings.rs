//! Per-episode ratings for a series, aligned onto Cinemeta's video ids.
//!
//! A title uses one source at a time. Mixing sources would mix different
//! scales and coverage, so a source is used only when at least half of its
//! aired episodes can be aligned confidently with Cinemeta's episode list.

use std::collections::{HashMap, HashSet};

use anyhow::bail;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::addons::Meta;
use crate::ratings::{TTL_SECS, is_imdb_id};
use crate::store;

/// Episode scores from one consistent source, keyed by Cinemeta `video.id`
/// (`tt0903747:1:1`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EpisodeRatings {
    pub source: String,
    pub scores: HashMap<String, f32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CachedEpisodeRatings {
    pub fetched_at: u64,
    pub ratings: EpisodeRatings,
}

impl CachedEpisodeRatings {
    pub fn is_fresh(&self, now: u64) -> bool {
        now.saturating_sub(self.fetched_at) < TTL_SECS
    }
}

/// `episode_ratings.json`: episode scores by series IMDb id.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EpisodeRatingsCache {
    pub entries: HashMap<String, CachedEpisodeRatings>,
}

impl EpisodeRatingsCache {
    pub const FILE: &str = "episode_ratings.json";

    pub fn load() -> Self {
        let mut cache: Self = store::load(Self::FILE);
        let now = store::now();
        cache.entries.retain(|_, entry| entry.is_fresh(now));
        cache
    }

    pub fn save(&self) {
        if let Err(err) = store::save(Self::FILE, self) {
            log::error!("saving episode ratings: {err:#}");
        }
    }

    pub fn insert(&mut self, meta_id: &str, ratings: EpisodeRatings) {
        self.entries.insert(
            meta_id.to_string(),
            CachedEpisodeRatings {
                fetched_at: store::now(),
                ratings,
            },
        );
    }
}

/// In-flight/cache state owned by `Core`.
pub struct EpisodeRatingsState {
    pub(crate) cache: EpisodeRatingsCache,
    pub(crate) in_flight: HashSet<String>,
}

impl EpisodeRatingsState {
    pub fn new() -> Self {
        Self {
            cache: EpisodeRatingsCache::load(),
            in_flight: HashSet::new(),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn empty() -> Self {
        Self {
            cache: EpisodeRatingsCache::default(),
            in_flight: HashSet::new(),
        }
    }
}

impl Default for EpisodeRatingsState {
    fn default() -> Self {
        Self::new()
    }
}

/// One episode as an outside source numbers and dates it.
#[derive(Clone, Debug)]
struct SourceEpisode {
    season: Option<u32>,
    number: Option<u32>,
    airdate: Option<i32>,
    rating: Option<f32>,
}

/// Fetches the best consistent episode-ratings source for `meta`. OMDb is
/// used only with the user's own key; the built-in key is never burned on a
/// loop of season requests.
pub async fn fetch(
    meta: &Meta,
    own_omdb_key: Option<&str>,
) -> anyhow::Result<Option<EpisodeRatings>> {
    let mut first_error = None;

    match fetch_tvmaze(meta).await {
        Ok(Some(ratings)) => return Ok(Some(ratings)),
        Ok(None) => {}
        Err(err) => {
            log::warn!("episode ratings: TVmaze: {err:#}");
            first_error.get_or_insert(err);
        }
    }

    if let Some(key) = own_omdb_key {
        match fetch_omdb(meta, key).await {
            Ok(Some(ratings)) => return Ok(Some(ratings)),
            Ok(None) => {}
            Err(err) => {
                log::warn!("episode ratings: OMDb: {err:#}");
                first_error.get_or_insert(err);
            }
        }
    }

    if let Some(ratings) = cinemeta(meta) {
        return Ok(Some(ratings));
    }
    match first_error {
        Some(err) => Err(err),
        None => Ok(None),
    }
}

async fn fetch_tvmaze(meta: &Meta) -> anyhow::Result<Option<EpisodeRatings>> {
    let tvmaze = crate::tvmaze::shared();
    let show = if is_imdb_id(&meta.id) {
        tvmaze.lookup_by_imdb(&meta.id).await?
    } else {
        None
    };
    let show = match show {
        Some(show) => Some(show),
        None => find_tvmaze_show(&tvmaze, meta).await?,
    };
    let Some(show) = show else {
        return Ok(None);
    };
    let episodes = tvmaze
        .show_episodes(show.id)
        .await?
        .into_iter()
        .map(|episode| SourceEpisode {
            season: episode.season,
            number: episode.number,
            airdate: episode.airdate.as_deref().and_then(parse_date),
            rating: episode.rating.average.filter(|rating| *rating > 0.0),
        })
        .collect::<Vec<_>>();
    Ok(align(meta, &episodes).map(|scores| EpisodeRatings {
        source: "TVmaze".into(),
        scores,
    }))
}

async fn find_tvmaze_show(
    tvmaze: &crate::tvmaze::Client,
    meta: &Meta,
) -> anyhow::Result<Option<crate::tvmaze::Show>> {
    let wanted = normalize(&meta.name);
    let year = meta_year(meta);
    let results = tvmaze.search_shows(&meta.name).await?;
    let mut matches = results.into_iter().filter(|show| {
        normalize(&show.name) == wanted
            && match (year, show.year()) {
                (Some(wanted), Some(got)) => wanted.abs_diff(got) <= 1,
                _ => true,
            }
    });
    let first = matches.next();
    if first.is_some() && matches.next().is_none() {
        Ok(first)
    } else {
        Ok(None)
    }
}

const OMDB: &str = "https://www.omdbapi.com/";

async fn fetch_omdb(meta: &Meta, key: &str) -> anyhow::Result<Option<EpisodeRatings>> {
    if !is_imdb_id(&meta.id) {
        return Ok(None);
    }
    let http = crate::ratings::http_client();
    let mut episodes = Vec::new();
    for season in meta.seasons().into_iter().filter(|season| *season > 0) {
        let url = format!(
            "{OMDB}?i={}&Season={season}&apikey={}",
            urlencoding::encode(&meta.id),
            urlencoding::encode(key)
        );
        let response = http.get(url).send().await?;
        let body: Value = response.error_for_status()?.json().await?;
        if body.get("Response").and_then(Value::as_str) == Some("False") {
            let error = body
                .get("Error")
                .and_then(Value::as_str)
                .unwrap_or("unknown OMDb error");
            bail!("{error}");
        }
        for episode in body
            .get("Episodes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let rating = episode
                .get("imdbRating")
                .and_then(Value::as_str)
                .and_then(|rating| rating.parse::<f32>().ok())
                .filter(|rating| *rating > 0.0);
            episodes.push(SourceEpisode {
                season: Some(season),
                number: episode
                    .get("Episode")
                    .and_then(Value::as_str)
                    .and_then(|number| number.parse().ok()),
                airdate: episode
                    .get("Released")
                    .and_then(Value::as_str)
                    .and_then(parse_date),
                rating,
            });
        }
    }
    Ok(align(meta, &episodes).map(|scores| EpisodeRatings {
        source: "OMDb".into(),
        scores,
    }))
}

/// Cinemeta's own non-zero episode ratings, used only when neither fuller
/// source produced a trustworthy alignment.
fn cinemeta(meta: &Meta) -> Option<EpisodeRatings> {
    let scores: HashMap<String, f32> = meta
        .videos
        .iter()
        .filter_map(|video| Some((video.id.clone(), video.rating_value()?)))
        .collect();
    (!scores.is_empty()).then(|| EpisodeRatings {
        source: "Cinemeta".into(),
        scores,
    })
}

/// Aligns source episodes onto Cinemeta videos. Air dates win (±1 day); a
/// season/number pair is used only when that season has the same episode
/// count in both lists. Below 50% alignment the whole source is rejected.
fn align(meta: &Meta, episodes: &[SourceEpisode]) -> Option<HashMap<String, f32>> {
    let today = (store::now() / 86_400) as i32;
    let candidates: Vec<usize> = episodes
        .iter()
        .enumerate()
        .filter(|(_, episode)| episode.airdate.is_none_or(|date| date <= today))
        .map(|(index, _)| index)
        .collect();
    if candidates.is_empty() {
        return None;
    }

    let cinemeta_dates: Vec<Option<i32>> = meta
        .videos
        .iter()
        .map(|video| video.released.as_deref().and_then(parse_date))
        .collect();
    let mut used_videos = HashSet::new();
    let mut aligned = vec![false; episodes.len()];
    let mut scores = HashMap::new();

    // One-to-one airdate matches first, exact dates before neighbours.
    for &episode_index in &candidates {
        let episode = &episodes[episode_index];
        let Some(airdate) = episode.airdate else {
            continue;
        };
        let best = meta
            .videos
            .iter()
            .enumerate()
            .filter(|(video_index, _)| !used_videos.contains(video_index))
            .filter_map(|(video_index, video)| {
                let distance = (cinemeta_dates[video_index]? - airdate).abs();
                (distance <= 1).then_some((distance, video_index, video))
            })
            .min_by_key(|(distance, video_index, _)| (*distance, *video_index));
        if let Some((_, video_index, video)) = best {
            used_videos.insert(video_index);
            aligned[episode_index] = true;
            if let Some(rating) = episode.rating {
                scores.insert(video.id.clone(), rating);
            }
        }
    }

    let source_counts = season_counts(
        episodes
            .iter()
            .filter_map(|episode| Some((episode.season?, episode.number?))),
    );
    let cinemeta_counts = season_counts(
        meta.videos
            .iter()
            .filter_map(|video| Some((video.season?, video.episode_number()?))),
    );
    for &episode_index in &candidates {
        if aligned[episode_index] {
            continue;
        }
        let episode = &episodes[episode_index];
        let (Some(season), Some(number)) = (episode.season, episode.number) else {
            continue;
        };
        if source_counts.get(&season) != cinemeta_counts.get(&season) {
            continue;
        }
        if let Some((video_index, video)) = meta
            .videos
            .iter()
            .enumerate()
            .filter(|(video_index, _)| !used_videos.contains(video_index))
            .find(|(_, video)| {
                video.season == Some(season) && video.episode_number() == Some(number)
            })
        {
            used_videos.insert(video_index);
            aligned[episode_index] = true;
            if let Some(rating) = episode.rating {
                scores.insert(video.id.clone(), rating);
            }
        }
    }

    let aligned_count = candidates.iter().filter(|index| aligned[**index]).count();
    (aligned_count * 2 >= candidates.len() && !scores.is_empty()).then_some(scores)
}

fn season_counts(pairs: impl IntoIterator<Item = (u32, u32)>) -> HashMap<u32, usize> {
    let mut counts = HashMap::new();
    for (season, _) in pairs {
        *counts.entry(season).or_insert(0) += 1;
    }
    counts
}

fn meta_year(meta: &Meta) -> Option<u16> {
    meta.year_label()
        .and_then(|year| year.get(..4))
        .and_then(|year| year.parse().ok())
}

fn normalize(title: &str) -> String {
    title
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Days since the Unix epoch for a `YYYY-MM-DD` date prefix.
fn parse_date(text: &str) -> Option<i32> {
    let (year, rest) = text.get(..4)?.parse::<i32>().ok().zip(text.get(5..))?;
    let month = rest.get(..2)?.parse::<i32>().ok()?;
    let day = rest.get(3..5)?.parse::<i32>().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some(days_from_civil(year, month, day))
}

/// Howard Hinnant's civil-to-days conversion, small enough to avoid a date
/// dependency just for ±1-day episode alignment.
fn days_from_civil(year: i32, month: i32, day: i32) -> i32 {
    let year = year - i32::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn meta(dates: &[&str]) -> Meta {
        let videos = dates
            .iter()
            .enumerate()
            .map(|(index, date)| {
                json!({
                    "id": format!("tt1:1:{}", index + 1),
                    "season": 1,
                    "episode": index + 1,
                    "released": date,
                })
            })
            .collect::<Vec<_>>();
        serde_json::from_value(json!({
            "id": "tt1", "type": "series", "name": "Show", "videos": videos
        }))
        .unwrap()
    }

    fn source(season: u32, number: u32, airdate: Option<&str>, rating: f32) -> SourceEpisode {
        SourceEpisode {
            season: Some(season),
            number: Some(number),
            airdate: airdate.and_then(parse_date),
            rating: Some(rating),
        }
    }

    #[test]
    fn airdate_alignment_accepts_a_one_day_difference() {
        let meta = meta(&["2020-01-02", "2020-01-09", "2020-01-16"]);
        let episodes = vec![
            source(1, 1, Some("2020-01-01"), 8.1),
            source(1, 2, Some("2020-01-09"), 8.2),
            source(1, 3, Some("2020-01-16"), 8.3),
        ];
        let scores = align(&meta, &episodes).unwrap();
        assert_eq!(scores.len(), 3);
        assert_eq!(scores["tt1:1:1"], 8.1);
    }


    #[test]
    fn airdate_alignment_wins_over_episode_numbers() {
        let meta = meta(&["2020-01-02", "2020-01-09"]);
        let episodes = vec![
            source(1, 99, Some("2020-01-02"), 8.1),
            source(1, 98, Some("2020-01-09"), 8.2),
        ];
        let scores = align(&meta, &episodes).unwrap();
        assert_eq!(scores["tt1:1:1"], 8.1);
        assert_eq!(scores["tt1:1:2"], 8.2);
    }

    #[test]
    fn season_numbers_are_used_only_when_counts_match() {
        let meta = meta(&["2020-01-02", "2020-01-09"]);
        let episodes = vec![source(1, 1, None, 8.1), source(1, 2, None, 8.2)];
        assert!(align(&meta, &episodes).is_some());
        let short_source = vec![source(1, 1, None, 8.1)];
        assert!(align(&meta, &short_source).is_none());
    }

    #[test]
    fn less_than_half_aligned_discards_the_source() {
        let meta = meta(&["2020-01-02", "2020-01-09", "2020-01-16"]);
        let episodes = vec![
            source(1, 1, Some("2020-01-02"), 8.1),
            source(1, 2, Some("2021-01-09"), 8.2),
            source(1, 3, Some("2021-01-16"), 8.3),
            source(1, 4, Some("2021-01-23"), 8.4),
        ];
        assert!(align(&meta, &episodes).is_none());
    }

    #[test]
    fn parses_epoch_days_for_date_neighbours() {
        assert_eq!(parse_date("1970-01-01"), Some(0));
        assert_eq!(parse_date("1970-01-02T00:00:00Z"), Some(1));
        assert_eq!(parse_date("2020-02-29"), Some(18_321));
    }


    #[test]
    fn cache_entries_expire_after_a_week() {
        let entry = CachedEpisodeRatings {
            fetched_at: 1_000,
            ratings: EpisodeRatings::default(),
        };
        assert!(entry.is_fresh(1_000 + TTL_SECS - 1));
        assert!(!entry.is_fresh(1_000 + TTL_SECS));
    }

    #[test]
    fn cinemeta_zero_ratings_are_missing() {
        let meta: Meta = serde_json::from_value(json!({
            "id": "tt1", "type": "series", "name": "Show",
            "videos": [
                {"id": "tt1:1:1", "season": 1, "episode": 1, "imdbRating": "0"},
                {"id": "tt1:1:2", "season": 1, "episode": 2, "imdbRating": "8.4"},
            ]
        }))
        .unwrap();
        let ratings = cinemeta(&meta).unwrap();
        assert_eq!(ratings.scores.len(), 1);
        assert_eq!(ratings.scores["tt1:1:2"], 8.4);
    }
}

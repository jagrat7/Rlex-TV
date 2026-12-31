//! Per-episode ratings for a series, aligned onto Cinemeta's video ids.
//!
//! A title uses one source at a time. Mixing sources would mix different
//! scales and coverage, so a source is used only when at least half of its
//! aired episodes can be aligned confidently with Cinemeta's episode list.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::bail;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::addons::{Meta, Video};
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

impl EpisodeRatings {
    /// `None` when nobody has rated it.
    pub fn get(&self, video_id: &str) -> Option<f32> {
        self.scores.get(video_id).copied().filter(|&s| s > 0.0)
    }

    /// Whether enough is rated to be worth a view of its own: at least half
    /// of the aired episodes, specials aside.
    pub fn covers(&self, meta: &Meta) -> bool {
        let today = today();
        let (mut aired, mut rated) = (0, 0);
        for video in &meta.videos {
            let day = video.released.as_deref().and_then(parse_date);
            if video.season.unwrap_or(0) == 0 || day.is_some_and(|day| day > today) {
                continue;
            }
            aired += 1;
            rated += usize::from(self.get(&video.id).is_some());
        }
        aired > 0 && rated * 2 >= aired
    }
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

impl SourceEpisode {
    fn is_special(&self) -> bool {
        self.number.is_none() || self.season == Some(0)
    }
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

fn today() -> i32 {
    i32::try_from(store::now() / 86_400).unwrap_or(i32::MAX)
}

/// Pairs the source's aired episodes with Cinemeta's videos, and drops the
/// whole source unless at least half of them have one. Episodes to come say
/// nothing about how well the two agree, so they don't count.
///
/// A season and number are the same episode when they aired within a day. The
/// two number long-running shows differently, so the rest pair by air date: a
/// day's episodes go together when both have as many. What's left pairs by
/// number, in seasons with as many episodes in both.
fn align(meta: &Meta, episodes: &[SourceEpisode]) -> Option<HashMap<String, f32>> {
    let today = today();
    let number_of = |video: &Video| Some((video.season?, video.episode_number()?));
    let videos: Vec<(&Video, Option<i32>)> = meta
        .videos
        .iter()
        .map(|video| (video, video.released.as_deref().and_then(parse_date)))
        .collect();
    let mut aired: Vec<(&SourceEpisode, i32)> = episodes
        .iter()
        .filter_map(|episode| Some((episode, episode.airdate?)))
        .filter(|(_, date)| *date <= today)
        .collect();
    aired.sort_by_key(|(episode, date)| (*date, episode.season, episode.number));

    // The video each aired episode is, and the videos that are taken.
    let mut pairs: Vec<Option<usize>> = vec![None; aired.len()];
    let mut taken = vec![false; videos.len()];
    let by_number = |pairs: &mut Vec<Option<usize>>,
                     taken: &mut Vec<bool>,
                     fits: &dyn Fn(&SourceEpisode, i32, Option<i32>) -> bool| {
        for (pair, (episode, date)) in pairs.iter_mut().zip(&aired) {
            let key = episode.season.zip(episode.number);
            if pair.is_some() || key.is_none() {
                continue;
            }
            let same = (0..videos.len()).find(|&v| {
                let (video, released) = videos[v];
                !taken[v] && number_of(video) == key && fits(episode, *date, released)
            });
            if let Some(v) = same {
                *pair = Some(v);
                taken[v] = true;
            }
        }
    };
    by_number(&mut pairs, &mut taken, &|_, date, released| {
        released.is_some_and(|released| (released - date).abs() <= 1)
    });

    // The same day first; then the source's local date a day behind, or ahead.
    for offset in [0, -1, 1] {
        let mut days: BTreeMap<(bool, i32), Vec<usize>> = BTreeMap::new();
        for (v, (video, released)) in videos.iter().enumerate() {
            if let Some(released) = released.filter(|_| !taken[v]) {
                let special = video.season == Some(0);
                days.entry((special, released)).or_default().push(v);
            }
        }
        for ((special, released), mut group) in days {
            let there: Vec<usize> = (0..aired.len())
                .filter(|&e| {
                    pairs[e].is_none()
                        && aired[e].0.is_special() == special
                        && aired[e].1 == released + offset
                })
                .collect();
            if there.len() != group.len() {
                continue;
            }
            group.sort_by_key(|&v| number_of(videos[v].0));
            for (e, v) in there.into_iter().zip(group) {
                pairs[e] = Some(v);
                taken[v] = true;
            }
        }
    }

    let source_seasons = season_counts(episodes.iter().filter_map(|e| e.season.zip(e.number)));
    let video_seasons = season_counts(meta.videos.iter().filter_map(number_of));
    by_number(&mut pairs, &mut taken, &|episode, _, _| {
        episode
            .season
            .is_some_and(|s| source_seasons.get(&s) == video_seasons.get(&s))
    });

    // Specials are listed too differently to judge a source by.
    let judged = |e: &usize| !aired[*e].0.is_special();
    let all = (0..aired.len()).filter(judged).count();
    let paired = (0..aired.len())
        .filter(judged)
        .filter(|&e| pairs[e].is_some())
        .count();
    let scores: HashMap<String, f32> = pairs
        .iter()
        .zip(&aired)
        .filter_map(|(pair, (episode, _))| Some((videos[(*pair)?].0.id.clone(), episode.rating?)))
        .collect();
    (paired * 2 >= all && !scores.is_empty()).then_some(scores)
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
        // Without dates of its own, there's nothing else to go by.
        let meta = meta(&["", ""]);
        let first = source(1, 1, Some("2020-01-02"), 8.1);
        let both = [first.clone(), source(1, 2, Some("2020-01-09"), 8.2)];
        assert!(align(&meta, &both).is_some());
        assert!(align(&meta, &[first]).is_none());
    }

    #[test]
    fn episodes_to_come_dont_count_against_a_source() {
        let meta = meta(&["2020-01-02", "2020-01-09"]);
        let mut episodes = vec![
            source(1, 1, Some("2020-01-02"), 8.1),
            source(1, 2, Some("2020-01-09"), 8.2),
        ];
        // Next season: with dates to come, and without any.
        episodes.extend((1..=6).map(|n| source(2, n, Some("2999-01-01"), 9.9)));
        episodes.extend((7..=9).map(|n| source(2, n, None, 9.9)));
        let scores = align(&meta, &episodes).unwrap();
        assert_eq!(scores.len(), 2);
        // Aired ones that aren't in the list still do.
        episodes.extend((1..=3).map(|n| source(3, n, Some("2021-01-01"), 9.9)));
        assert!(align(&meta, &episodes).is_none());
    }

    #[test]
    fn a_days_episodes_pair_in_order_and_only_when_both_have_as_many() {
        let shown: Meta = serde_json::from_value(json!({
            "id": "tt1", "type": "series", "name": "Show",
            "videos": [
                {"id": "special", "season": 0, "episode": 1, "released": "2001-03-07"},
                {"id": "a", "season": 2, "episode": 1, "released": "2001-03-07T14:15:00.000Z"},
                // Two at once, a day after the source's date.
                {"id": "c", "season": 2, "episode": 4, "released": "2001-03-22T01:00:00.000Z"},
                {"id": "b", "season": 2, "episode": 3, "released": "2001-03-22T01:00:00.000Z"},
                // Two that day here, one there: no telling which.
                {"id": "d", "season": 2, "episode": 5, "released": "2001-04-04"},
                {"id": "e", "season": 2, "episode": 6, "released": "2001-04-04"},
            ]
        }))
        .unwrap();
        let special = SourceEpisode {
            number: None,
            ..source(2001, 0, Some("2001-03-07"), 1.0)
        };
        let scores = align(
            &shown,
            &[
                source(2001, 40, Some("2001-03-07"), 7.1),
                source(2001, 43, Some("2001-03-21"), 7.4),
                source(2001, 42, Some("2001-03-21"), 7.3),
                source(2001, 44, Some("2001-04-04"), 7.5),
                special,
            ],
        )
        .unwrap();
        let mut scores: Vec<_> = scores.iter().map(|(id, s)| (id.as_str(), *s)).collect();
        scores.sort_by_key(|(id, _)| *id);
        assert_eq!(
            scores,
            [("a", 7.1), ("b", 7.3), ("c", 7.4), ("special", 1.0)]
        );
    }

    #[test]
    fn a_whole_season_on_one_day_pairs_by_number() {
        // Out of order, as a list can be.
        let shown: Meta = serde_json::from_value(json!({
            "id": "tt1", "type": "series", "name": "Show",
            "videos": [
                {"id": "two", "season": 1, "episode": 2, "released": "2020-01-02"},
                {"id": "three", "season": 1, "episode": 3, "released": "2020-01-02"},
                {"id": "one", "season": 1, "episode": 1, "released": "2020-01-02"},
            ]
        }))
        .unwrap();
        let all: Vec<_> = (1..=3u8)
            .map(|n| source(1, n.into(), Some("2020-01-02"), n.into()))
            .collect();
        let scores = align(&shown, &all).unwrap();
        assert_eq!(
            (scores["one"], scores["two"], scores["three"]),
            (1.0, 2.0, 3.0)
        );
    }

    #[test]
    fn half_of_the_aired_episodes_must_be_rated() {
        let meta: Meta = serde_json::from_value(json!({
            "id": "tt1", "type": "series", "name": "Show",
            "videos": [
                {"id": "a", "season": 1, "episode": 1, "released": "2008-01-01"},
                {"id": "b", "season": 1, "episode": 2, "released": "2008-01-08"},
                {"id": "c", "season": 1, "episode": 3, "released": "2008-01-15"},
                {"id": "later", "season": 2, "episode": 1, "released": "2999-01-01"},
                {"id": "extra", "season": 0, "episode": 1, "released": "2008-01-01"},
            ]
        }))
        .unwrap();
        let with = |rated: &[(&str, f32)]| EpisodeRatings {
            source: "TVmaze".into(),
            scores: rated.iter().map(|&(k, v)| (k.to_string(), v)).collect(),
        };
        assert!(!with(&[("a", 8.0), ("b", 0.0), ("extra", 9.0)]).covers(&meta));
        assert!(with(&[("a", 8.0), ("b", 7.0)]).covers(&meta));
        assert_eq!(with(&[("a", 0.0)]).get("a"), None);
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

//! Release-name and folder parsing: what a file's path says it is.

use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::matching::normalize;
use super::quality::parse_quality;
use super::{Parsed, Quality};

static SXXEYY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bs(\d{1,2})[ ._-]?e(\d{1,5})").unwrap());
static NXNN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(\d{1,2})x(\d{2,3})\b").unwrap());
static SEASON_EPISODE_WORDS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bseason\s*(\d{1,2})\s*,?\s*episode\s*(\d{1,3})\b").unwrap());
static SEASON_ONLY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:season|series|s)\s*(\d{1,2})\b|\b(\d{1,2})(?:st|nd|rd|th) season\b")
        .unwrap()
});
/// `Show - 01`, as anime releases number episodes.
static DASH_EPISODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s-\s(\d{1,5})(?:v\d)?(?:\s|$)").unwrap());
/// Anime opening, ending, and other extras are season-zero episodes.
static SPECIAL_EPISODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:ncop|nced|op|ed|ova|oad|special|sp)\s*[-_. ]?\s*(\d{1,3})(?:[a-z])?\b")
        .unwrap()
});
static SPECIAL_MARKER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(?:^| - )(?:ncop|nced|op|ed|ova|oad|special|sp)$").unwrap());
static YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(19\d{2}|20\d{2})\b").unwrap());
static JUNK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        // Only words that don't turn up in real titles ("web", "limited"…).
        r"(?i)\b(2160p|1080p|1080i|720p|576p|480p|4k|uhd|hdr|hdr10|dovi|bluray|blu-ray|bdrip|brrip|",
        r"webrip|web-dl|webdl|hdtv|dvdrip|remux|x264|x265|h264|h265|hevc|avc|",
        r"xvid|aac|ac3|eac3|dts|ddp|dd5|atmos|10bit|8bit|repack|unrated|remastered|",
        r"imax|amzn|dsnp|hmax|atvp)\b"
    ))
    .unwrap()
});
static BRACKETS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[[^\]]*\]|\{[^}]*\}").unwrap());
/// `E03`, `Ep 3`, `Episode 03`. One digit after the whole word is more likely
/// a film's (`Star Wars Episode 4`), unless the name starts with it.
static EPISODE_MARK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^episode\s*(\d{1,4})\b|",
        r"(?:^|[\s-])(?:e(\d{2,4})|eps?\s?(\d{1,4})|episode\s*(\d{2,4}))(?:v\d)?(?:[\s-]|$)"
    ))
    .unwrap()
});
/// A recap numbered between two episodes: `Show - 08.5`.
static HALF_EPISODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\s_]-[\s_](\d{1,4})\.5(?:[\s_\[(]|$)").unwrap());
static SEASON_FOLDER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^(?:(?:season|series|s)\s*(\d{1,2})|(\d{1,2})(?:st|nd|rd|th) season)\b(.*)$|",
        r"^(specials?)$"
    ))
    .unwrap()
});
/// What may follow the number in a season folder's name: `Season 1 + OVA`,
/// `Season 02 (2017)`, `Season 3 - Part 2`. Anything else is a title.
static AFTER_SEASON: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:$|[-+&]|(?:19|20)\d{2}\b|(?:part|cour|complete|bd|dvd|web)\b)").unwrap()
});
/// `Season 1-3`, `S01+S02`: no one season.
static MORE_SEASONS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)[-+&~,]\s*(?:season|s)?\s*\d").unwrap());
static LEADING_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(?:e|ep|episode)?\s*(\d{1,3})\b").unwrap());
/// A name that's only a number, or a number and then a title: `01`,
/// `01 - Title`, `01. Title`. `12 Monkeys` isn't one.
static NUMBERED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\d{1,4})(?:v\d)?(?:$|[\s_]+-[\s_]+|\.[\s_]+)").unwrap());
static TRAILING_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(.*\S)\s+(\d{2,4})(?:v\d)?$").unwrap());

pub(super) fn name_of(path: Option<&Path>) -> String {
    path.and_then(Path::file_name)
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Folder and file names that say nothing about the title.
pub(super) fn is_generic(title: &str) -> bool {
    const GENERIC: &[&str] = &[
        "",
        "tv",
        "tvshows",
        "shows",
        "series",
        "television",
        "movies",
        "movie",
        "films",
        "film",
        "videos",
        "video",
        "media",
        "downloads",
        "download",
        "anime",
        "torrents",
        "plex",
        "library",
        "complete",
    ];
    GENERIC.contains(&normalize(title).as_str())
}

pub(super) fn season_of_folder(name: &str) -> Option<u32> {
    let name = clean(name);
    let caps = SEASON_FOLDER.captures(&name)?;
    if caps.get(4).is_some() {
        return Some(0);
    }
    let rest = caps.get(3).map_or("", |rest| rest.as_str().trim());
    let tagged = || JUNK.find(rest).is_some_and(|junk| junk.start() == 0);
    if MORE_SEASONS.is_match(rest) || !(AFTER_SEASON.is_match(rest) || tagged()) {
        return None;
    }
    caps.get(1).or(caps.get(2))?.as_str().parse().ok()
}

/// The number a file in a season's folder starts with: `03 - Title`.
pub(super) fn leading_number(stem: &str) -> Option<u32> {
    LEADING_NUMBER.captures(&clean(stem))?[1].parse().ok()
}

/// A number written as episodes are: `05` is, the 2 of `Rocky 2` isn't.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Numbered {
    /// The title before it; empty when the number comes first.
    pub base: String,
    pub number: u32,
    pub padded: bool,
}

/// What a name without an episode marker would be if its number were one.
/// Only its neighbours can tell; see [`super::describe::Evidence`].
pub(super) fn numbered(stem: &str) -> Option<Numbered> {
    let parsed = parse_name(stem);
    if parsed.episode.is_some() || parsed.extra.is_some() || parsed.year.is_some() {
        return None;
    }
    let make = |base: &str, digits: &str| {
        Some(Numbered {
            base: base.trim_end_matches(['-', ' ']).to_string(),
            number: digits.parse().ok()?,
            padded: digits.starts_with('0'),
        })
    };
    if let Some(caps) = NUMBERED.captures(BRACKETS.replace_all(stem, " ").trim()) {
        return make("", &caps[1]);
    }
    let caps = TRAILING_NUMBER.captures(&parsed.title)?;
    make(&caps[1], &caps[2])
}

/// Brackets dropped, separators turned into spaces.
fn clean(name: &str) -> String {
    let without_brackets = BRACKETS.replace_all(name, " ");
    let spaced: String = without_brackets
        .chars()
        .map(|c| {
            if matches!(c, '.' | '_' | '(' | ')') {
                ' '
            } else {
                c
            }
        })
        .collect();
    spaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Where `E03`, `Ep 3` or `Episode 03` is, and its number.
fn marked_episode(s: &str) -> Option<(usize, u32)> {
    let caps = EPISODE_MARK.captures(s)?;
    // A film's, when it goes on to say its year.
    let worded = caps.get(1).is_some() || caps.get(4).is_some();
    if worded && YEAR.is_match(s) {
        return None;
    }
    let number = (1..=4).find_map(|i| caps.get(i))?;
    Some((caps.get(0)?.start(), number.as_str().parse().ok()?))
}

/// Parses a release-style name: `Show.Name.S01E02.1080p.WEB-DL`,
/// `Movie Name (2010) [1080p]`, `[Group] Show - 03`.
pub fn parse_name(name: &str) -> Parsed {
    split_name(name).0
}

/// The name's title part, parsed, and the quality its release tags give.
/// Tags are only read after the title, so `Charlotte's Web` isn't a WEB release.
pub(super) fn split_name(name: &str) -> (Parsed, Quality) {
    let s = clean(name);
    let mut cut = s.len();
    let mut season = None;
    let mut episode = None;
    let mut extra = None;

    let episode_match = [&*SXXEYY, &*NXNN, &*SEASON_EPISODE_WORDS]
        .into_iter()
        .filter_map(|re| re.captures(&s))
        .min_by_key(|caps| caps.get(0).map_or(usize::MAX, |m| m.start()));
    if let Some(caps) = episode_match {
        season = caps[1].parse().ok();
        episode = caps[2].parse().ok();
        cut = cut.min(caps.get(0).unwrap().start());
    } else if let Some(caps) = SPECIAL_EPISODE.captures(&s) {
        season = Some(0);
        episode = caps[1].parse().ok();
        extra = Some(caps[0].to_string());
        cut = caps.get(0).unwrap().start();
    } else if let Some(marker) = SPECIAL_MARKER.find(&s) {
        season = Some(0);
        extra = Some(marker.as_str().trim_start_matches(" - ").to_string());
        cut = marker.start();
    } else if let Some(caps) = HALF_EPISODE.captures(name) {
        season = Some(0);
        extra = Some(format!("E{}.5", &caps[1]));
        cut = s.find(&format!(" - {} 5", &caps[1])).unwrap_or(cut);
    } else if let Some((at, number)) = marked_episode(&s) {
        episode = Some(number);
        cut = at;
    } else if let Some(caps) = DASH_EPISODE.captures(&s) {
        // A movie's release year is often separated by a dash too.
        if !YEAR.is_match(&caps[1]) {
            episode = caps[1].parse().ok();
            cut = caps.get(0).unwrap().start();
        }
    }

    if let Some(caps) = SEASON_ONLY.captures(&s[..cut]) {
        season = season.or_else(|| caps.get(1).or(caps.get(2))?.as_str().parse().ok());
        cut = caps.get(0).unwrap().start();
    }

    if let Some(junk) = JUNK.find(&s) {
        // A name that starts with a junk word is still a name.
        if junk.start() > 0 {
            cut = cut.min(junk.start());
        }
    }

    // The year is the last one before the cut, unless it starts the title (`1917`).
    let year_match = YEAR.find_iter(&s[..cut]).filter(|m| m.start() > 0).last();
    let year = year_match.and_then(|m| m.as_str().parse().ok());
    if let Some(m) = year_match {
        cut = cut.min(m.start());
    }

    let title = s[..cut]
        .trim_matches(|c: char| c.is_whitespace() || c == '-')
        .to_string();
    let tags: Vec<&str> = BRACKETS.find_iter(name).map(|m| m.as_str()).collect();
    let quality = parse_quality(&format!("{} {}", &s[cut..], tags.join(" ")));
    let parsed = Parsed {
        title,
        year,
        season,
        episode,
        extra,
        alt_title: None,
        folder_hint: None,
        shared_arc: None,
    };
    (parsed, quality)
}

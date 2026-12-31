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
static SEASON_FOLDER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(?:season|series|s)\s*(\d{1,2})$|^(specials)$").unwrap());
static LEADING_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:e|ep|episode)?\s*(\d{1,3})\b").unwrap());

/// Parses a file in its folder context. Episodes in `Show/Season 1/` take
/// the show's name from its folder, as Plex does; `Movie (2010)/movie.mkv`
/// takes the movie's from its folder.
#[cfg(test)]
pub(super) fn parse_path(path: &Path) -> Parsed {
    parse_in_folder(path, true)
}

pub(super) fn parse_in_folder(path: &Path, use_alias: bool) -> Parsed {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let parent_name = name_of(path.parent());
    let grandparent_name = name_of(path.parent().and_then(Path::parent));
    let mut parsed = parse_name(&stem);

    if let Some(season) = season_of_folder(&parent_name) {
        if parsed.episode.is_none() {
            // `Season 1/03 - Title.mkv`
            let cleaned = clean(&stem);
            let Some(caps) = LEADING_NUMBER.captures(cleaned.trim()) else {
                return parsed;
            };
            parsed.episode = caps[1].parse().ok();
            parsed.title.clear();
            parsed.year = None;
        }
        parsed.season = parsed.season.or(Some(season));
        let show = parse_name(&grandparent_name);
        if !is_generic(&show.title) {
            let file_title = std::mem::replace(&mut parsed.title, show.title);
            parsed.year = show.year.or(parsed.year);
            parsed.alt_title = Some(file_title)
                .filter(|t| !is_generic(t) && normalize(t) != normalize(&parsed.title));
        }
        return parsed;
    }

    if parsed.episode.is_some() {
        // `Show/S01E02.mkv`. A meaningful parent is also authoritative for
        // releases that use a romaji title while the folder uses English (or
        // the reverse), such as `Demon Slayer/Kimetsu no Yaiba - 01.mkv`.
        let show = parse_name(&parent_name);
        if !is_generic(&show.title) {
            if parsed.title.is_empty() {
                parsed.title = show.title;
                parsed.year = parsed.year.or(show.year);
            } else if normalize(&parsed.title) == normalize(&show.title) {
                parsed.season = parsed.season.or(show.season);
                parsed.year = parsed.year.or(show.year);
            } else if use_alias && parsed.season.is_none() {
                let file_title = std::mem::replace(&mut parsed.title, show.title);
                parsed.year = parsed.year.or(show.year);
                parsed.alt_title = Some(file_title);
                parsed.season = show.season;
            }
        }
        return parsed;
    }

    let folder = parse_name(&parent_name);
    if parsed.year.is_none() && folder.year.is_some() && folder.episode.is_none() {
        let alt_title = Some(parsed.title)
            .filter(|t| !is_generic(t) && normalize(t) != normalize(&folder.title));
        return Parsed {
            alt_title,
            ..folder
        };
    }
    parsed
}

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
    let caps = SEASON_FOLDER.captures(name.trim())?;
    if caps.get(2).is_some() {
        return Some(0);
    }
    caps[1].parse().ok()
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

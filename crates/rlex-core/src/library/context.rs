//! Folder context: what the folders between a file and the library root say.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

use super::parse::{is_generic, name_of, season_of_folder, split_name};
use super::{Parsed, Quality};

/// Extras folders seen before a show folder is found.
const EXTRAS: &[&str] = &[
    "extras",
    "extra",
    "ova",
    "ovas",
    "oad",
    "oads",
    "bonus",
    "bonus features",
    "special features",
    "featurettes",
    "behind the scenes",
    "deleted scenes",
    "interviews",
    "trailers",
    "sp",
    "sps",
    "creditless",
];

/// One disc of a release: `Disc 1`, `CD2`. It says nothing about the title.
static DISC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(?:disc|disk|dvd|cd|bd)[ ._-]*\d{1,2}$").unwrap());

/// The most folders looked at above a file, however deep the library goes.
const MOST_FOLDERS: usize = 16;

/// What the path's ancestors say. `folder` is the first show folder found;
/// the other fields never look above it.
#[derive(Clone, Debug, Default)]
pub(super) struct Context {
    pub season: Option<u32>,
    /// Only true when a show folder sits above the extras folder, so a series
    /// actually named *Extras* keeps its ordinary episodes.
    pub extras: bool,
    pub show: Option<Parsed>,
    pub quality: Quality,
    pub folder: Option<PathBuf>,
    /// A skipped generic ancestor names a series/movie library root.
    pub series_hint: bool,
    pub movie_hint: bool,
}

/// Walks up from the file, stopping before `root` and at the first non-generic
/// show folder. Season, disc and extras folders are skipped;
/// quality gaps are filled nearest-first through the show folder.
pub(super) fn context(path: &Path, root: &Path) -> Context {
    let mut found = Context::default();
    let root_name = super::matching::normalize(&name_of(Some(root)));
    found.series_hint = matches!(
        root_name.as_str(),
        "tv" | "tvshows" | "shows" | "series" | "television" | "anime"
    );
    found.movie_hint = matches!(root_name.as_str(), "movies" | "movie" | "films" | "film");
    let mut extras = false;
    // The nearest extras-like folder may itself be the show's name ("Extras"
    // is a real series). Keep it as a fallback while looking for a show above.
    let mut candidate = None::<(PathBuf, Parsed, Quality)>;
    let mut at = path.parent();
    for _ in 0..MOST_FOLDERS {
        let Some(folder) = at else { break };
        if folder == root {
            break;
        }
        let name = name_of(Some(folder));
        let (parsed, quality) = split_name(&name);
        found.quality = found.quality.or(quality);

        let normalized = super::matching::normalize(&name);
        if matches!(
            normalized.as_str(),
            "tv" | "tvshows" | "shows" | "series" | "television" | "anime"
        ) {
            found.series_hint = true;
        }
        if matches!(normalized.as_str(), "movies" | "movie" | "films" | "film") {
            found.movie_hint = true;
        }

        if let Some(season) = season_of_folder(&name) {
            found.season = found.season.or(Some(season));
        } else if EXTRAS.contains(&normalized.as_str()) {
            if candidate.is_none() {
                candidate = Some((folder.to_path_buf(), parsed, found.quality.clone()));
            }
            extras = true;
        } else if !is_generic(&parsed.title) && !DISC.is_match(name.trim()) {
            found.extras = extras;
            found.folder = Some(folder.to_path_buf());
            found.show = Some(parsed);
            return found;
        }
        at = folder.parent();
    }
    if let Some((folder, show, quality)) = candidate {
        found.quality = quality;
        found.folder = Some(folder);
        found.show = Some(show);
        found.extras = false;
    }
    found
}

/// Whether a show folder carries release evidence beyond merely being a
/// folder: a season/year, quality tag, or square/curly-bracket release tag.
pub(super) fn folder_has_release_evidence(name: &str, parsed: &Parsed, quality: &Quality) -> bool {
    parsed.season.is_some()
        || parsed.year.is_some()
        || quality.resolution > 0
        || quality.source.is_some()
        || quality.codec.is_some()
        || quality.hdr
        || (name.contains('[') && name.contains(']'))
        || (name.contains('{') && name.contains('}'))
}

/// The title part of the file's own name, before any arc or episode suffix.
/// This is what disagreement between files in one release folder is judged by.
pub(super) fn own_base_title(path: &Path) -> String {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let parsed = super::parse_name(&stem);
    let base = parsed.title.split(" - ").next().unwrap_or(&parsed.title);
    super::matching::normalize(base)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::Source;

    #[test]
    fn reads_the_nearest_show_folder_through_extras() {
        let root = Path::new("/library/Shows");
        let path = root.join(
            "That Time I Got Reincarnated as a Slime/[Judas] That Time I Got Reincarnated as a Slime (Season 1 + OADs) [BD 1080p][HEVC x265 10bit]/Extras/OAD 01.mkv",
        );
        let context = context(&path, root);
        assert!(context.extras);
        assert_eq!(
            context.show.as_ref().map(|show| show.title.as_str()),
            Some("That Time I Got Reincarnated as a Slime")
        );
        assert_eq!(context.quality.resolution, 1080);
        assert_eq!(context.quality.source, Some(Source::BluRay));
        assert_eq!(context.quality.codec, Some(crate::library::Codec::Hevc));
    }

    #[test]
    fn finds_the_show_above_any_number_of_folders_that_say_nothing() {
        let root = Path::new("/library/Shows");
        let path =
            root.join("Some Show (2012) [1080p]/Complete/Disc 2/Season 3/Extras/SP/OVA/01.mkv");
        let context = context(&path, root);
        assert!(context.extras);
        assert_eq!(context.season, Some(3));
        assert_eq!(context.quality.resolution, 1080);
        let show = context.show.unwrap();
        assert_eq!((show.title.as_str(), show.year), ("Some Show", Some(2012)));
        // Nothing above the root counts, even when it's all there is.
        let path = root.join("Season 1/Extras/Disc 1/01.mkv");
        let context = super::context(&path, root);
        assert_eq!(
            context.show.map(|show| show.title).as_deref(),
            Some("Extras")
        );
    }

    #[test]
    fn an_extras_folder_without_a_show_is_not_extras() {
        let root = Path::new("/library/Shows");
        let path = root.join("Extras/Season 1/Extras.S01E01.mkv");
        let context = context(&path, root);
        assert!(!context.extras);
        assert_eq!(
            context.show.as_ref().map(|show| show.title.as_str()),
            Some("Extras")
        );
    }
}

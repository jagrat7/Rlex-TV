//! What a file is, from its name and the folders it's in.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::Parsed;
use super::context::{Context, context};
use super::matching::normalize;
use super::parse::{is_generic, leading_number, name_of, numbered, parse_name};

/// What the files around one say about it that it can't say itself.
#[derive(Default)]
pub(super) struct Evidence {
    /// Folders, and the title before the number, whose bare numbers are
    /// episodes: `Show/01.mkv`, `Show 05.mkv`.
    episodes: HashSet<(PathBuf, String)>,
    /// Folders of several unrelated shows, which name none of them.
    mixed: HashSet<PathBuf>,
}

impl Evidence {
    /// A bare number is an episode's when it, or one beside it, is padded as
    /// they are (`05`), or when there are three or more. Films in a folder
    /// (`Rocky 2`, `300`) are neither.
    pub fn from_names<'a>(paths: impl Iterator<Item = &'a Path>) -> Self {
        let mut found: HashMap<(PathBuf, String), (HashSet<u32>, bool)> = HashMap::new();
        for path in paths {
            let (Some(folder), Some(name)) = (path.parent(), numbered(&stem(path))) else {
                continue;
            };
            let key = (folder.to_path_buf(), normalize(&name.base));
            let (numbers, padded) = found.entry(key).or_default();
            numbers.insert(name.number);
            *padded |= name.padded;
        }
        let episodes = found
            .into_iter()
            .filter(|((_, base), (numbers, padded))| {
                *padded || (base.is_empty() && numbers.len() > 2)
            })
            .map(|(key, _)| key)
            .collect();
        Self {
            episodes,
            ..Default::default()
        }
    }

    pub fn set_mixed(&mut self, folders: HashSet<PathBuf>) {
        self.mixed = folders;
    }

    /// The title and number of a file whose bare number is an episode's.
    fn episode(&self, path: &Path) -> Option<(String, u32)> {
        let name = numbered(&stem(path))?;
        let key = (path.parent()?.to_path_buf(), normalize(&name.base));
        self.episodes
            .contains(&key)
            .then_some((name.base, name.number))
    }
}

pub(super) struct Description {
    pub parsed: Parsed,
    pub context: Context,
    /// The title in the file's own name, before any arc's; empty when it has
    /// none. Whether a folder holds one show is judged by it.
    pub own_base: String,
}

/// Reads a file in the folders between it and the library's `root`. Episodes
/// in `Show/Season 1/` take the show's name from its folder, as Plex does;
/// `Movie (2010)/movie.mkv` takes the movie's from its folder.
pub(super) fn describe(path: &Path, root: &Path, evidence: &Evidence) -> Description {
    let stem = stem(path);
    let context = context(path, root);
    let mut parsed = parse_name(&stem);
    if parsed.episode.is_none() && parsed.extra.is_none() {
        number_from_folder(&mut parsed, &stem, path, &context, evidence);
    }

    let known = |show: &Parsed| !is_generic(&show.title);
    let show = context.show.clone().filter(known);
    // A library folder can be a show's own.
    let any_show = show
        .clone()
        .or_else(|| Some(parse_name(&name_of(Some(root)))).filter(known));

    // `Extras/Making of.mkv` and `Specials/Mini Anime.mkv` name themselves,
    // not the show they belong to.
    let unnumbered = parsed.episode.is_none() && parsed.extra.is_none() && parsed.year.is_none();
    if unnumbered && (context.extras || (context.season.is_some() && show.is_some())) {
        parsed.extra = Some(stem);
        if is_series(&context) {
            parsed.season = Some(if context.extras {
                0
            } else {
                context.season.unwrap_or(0)
            });
            if let Some(show) = any_show {
                parsed.title = show.title;
                parsed.year = show.year;
            }
        }
        return Description {
            parsed,
            context,
            own_base: String::new(),
        };
    }

    let own_title = parsed.title.split(" - ").next().unwrap_or(&parsed.title);
    let own_base = normalize(own_title);
    if parsed.episode.is_none() && parsed.extra.is_none() {
        let folder = parse_name(&name_of(path.parent()));
        let film = parsed.year.is_none() && parsed.season.is_none();
        if film && folder.year.is_some() && folder.episode.is_none() {
            let alt_title = Some(parsed.title)
                .filter(|t| !is_generic(t) && normalize(t) != normalize(&folder.title));
            parsed = Parsed {
                alt_title,
                ..folder
            };
        }
    } else if is_generic(&parsed.title) {
        parsed.title.clear();
        if let Some(show) = any_show {
            parsed.title = show.title;
            parsed.year = parsed.year.or(show.year);
            parsed.season = parsed.season.or(context.season);
            if !context.extras {
                parsed.season = parsed.season.or(show.season);
            }
        }
    } else if let Some(show) = show {
        if normalize(&parsed.title) == normalize(&show.title) {
            parsed.year = parsed.year.or(show.year);
            if context.season.is_none() && !context.extras {
                parsed.season = parsed.season.or(show.season);
            }
        } else if context.season.is_some() && !context.extras {
            // The folders name the show and the season.
            take_name(&mut parsed, show.title);
            parsed.year = show.year.or(parsed.year);
        } else if parsed.season.is_none()
            && path.parent().is_some_and(|p| !evidence.mixed.contains(p))
        {
            // Releases that use a romaji title while the folder uses English
            // (or the reverse), such as `Demon Slayer/Kimetsu no Yaiba - 01.mkv`.
            take_name(&mut parsed, show.title);
            parsed.year = parsed.year.or(show.year);
            if !context.extras {
                parsed.season = show.season;
            }
        }
    }
    if let Some(episode) = parsed.episode
        && context.extras
        && parsed.season.is_none()
    {
        // Not that number of the season its folder is about.
        parsed.season = Some(0);
        parsed.extra = Some(format!("Extra {episode}"));
    }
    parsed.season = parsed.season.or(context.season);
    Description {
        parsed,
        context,
        own_base,
    }
}

/// The episode number of a name without a marker, when its folder or the
/// files beside it show that's what it is.
fn number_from_folder(
    parsed: &mut Parsed,
    stem: &str,
    path: &Path,
    context: &Context,
    evidence: &Evidence,
) {
    if context.season.is_some() && !context.extras {
        // `Season 1/03 - Title.mkv`
        if let Some(number) = leading_number(stem) {
            parsed.episode = Some(number);
            parsed.title.clear();
            parsed.year = None;
            return;
        }
    }
    if context.movie_hint {
        return;
    }
    if let Some((base, number)) = evidence.episode(path) {
        // `42/42.mkv` is a film in its own folder.
        let show = context.show.as_ref().map(|show| normalize(&show.title));
        if show != Some(normalize(stem)) {
            parsed.episode = Some(number);
            parsed.title = base;
        }
    }
}

/// Calls a file by its folder's name, keeping its own as the other one.
fn take_name(parsed: &mut Parsed, title: String) {
    let own = std::mem::replace(&mut parsed.title, title);
    parsed.alt_title =
        Some(own).filter(|t| !is_generic(t) && normalize(t) != normalize(&parsed.title));
}

/// Whether extras are a show's rather than a film's.
fn is_series(context: &Context) -> bool {
    context.series_hint
        || context.season.is_some()
        || context.show.as_ref().is_some_and(|s| s.season.is_some())
        || !context.movie_hint
}

/// [`describe`] with nothing known of the library or the files beside it.
#[cfg(test)]
pub(super) fn parse_path(path: &Path) -> Parsed {
    describe(path, Path::new("/"), &Evidence::default()).parsed
}

/// The quality of a file at such a path.
#[cfg(test)]
pub(super) fn quality_of_path(path: &Path) -> super::Quality {
    let own = super::parse::split_name(&stem(path)).1;
    own.or(context(path, Path::new("/")).quality)
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;

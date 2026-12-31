//! Grouping files by title, and matching the groups to Cinemeta.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::addons::{self, CINEMETA_URL, Meta};

use super::rules::rule_for;
use super::{Library, LocalFile, Match, Place};

/// Groups files that are the same title by name, across folders and naming
/// styles, so each group is looked up once and listed as one title.
///
/// Files group by kind and normalized title. Years split a group only when
/// they disagree by more than one (Doctor Who 1963 and 2005); a file that
/// names no year joins its title's largest group.
pub fn triage(files: &mut [LocalFile]) {
    let mut groups = Groups::new();
    for (i, file) in files.iter_mut().enumerate() {
        let title = normalize(&file.parsed.title);
        if title.is_empty() {
            // Nothing to go on: a group of one.
            file.cluster = format!("file:{}", file.path.display());
            continue;
        }
        groups
            .entry((file.parsed.kind(), title))
            .or_default()
            .push(i);
    }

    for ((kind, title), members) in join_aliases(files, groups) {
        let mut years: Vec<u16> = members
            .iter()
            .filter_map(|&i| files[i].parsed.year)
            .collect();
        years.sort_unstable();
        years.dedup();
        // Runs of years at most one apart, as (first, last).
        let mut eras: Vec<(u16, u16)> = Vec::new();
        for year in years {
            match eras.last_mut() {
                Some((_, last)) if year - *last <= 1 => *last = year,
                _ => eras.push((year, year)),
            }
        }
        let era_of = |year: u16| {
            eras.iter()
                .position(|&(first, last)| (first..=last).contains(&year))
        };
        let mut sizes = vec![0usize; eras.len()];
        for &i in &members {
            if let Some(era) = files[i].parsed.year.and_then(era_of) {
                sizes[era] += 1;
            }
        }
        let largest = (0..eras.len()).max_by_key(|&e| (sizes[e], Reverse(e)));
        for &i in &members {
            let era = files[i].parsed.year.and_then(era_of).or(largest);
            files[i].cluster = match era {
                Some(era) => format!("{kind}:{title}:{}", eras[era].0),
                None => format!("{kind}:{title}"),
            };
        }
    }
}

type Groups = HashMap<(&'static str, String), Vec<usize>>;

/// Adds the group of a show's one name to that of its other. Files called
/// *Kimetsu no Yaiba* in a folder called *Demon Slayer* say that the ones
/// elsewhere, in no such folder, are *Demon Slayer* too.
///
/// Only when that's the only name in the folder, and the name is in no other
/// show's: `Watched/` with one episode of each show isn't another name of any.
fn join_aliases(files: &mut [LocalFile], mut groups: Groups) -> Groups {
    // Normalized names: those in each show's folder, and the shows each is in.
    let mut names_in: HashMap<String, HashSet<String>> = HashMap::new();
    let mut shows_of: HashMap<String, HashMap<String, String>> = HashMap::new();
    for file in files.iter().filter(|f| f.parsed.kind() == "series") {
        let Some(own) = &file.parsed.alt_title else {
            continue;
        };
        let own = normalize(own.split(" - ").next().unwrap_or(own));
        let show = normalize(&file.parsed.title);
        if own.is_empty() || show.is_empty() || own == show {
            continue;
        }
        let names = names_in.entry(show.clone()).or_default();
        names.insert(own.clone());
        let title = file.parsed.title.clone();
        shows_of
            .entry(own)
            .or_default()
            .entry(show)
            .or_insert(title);
    }
    for (own, shows) in shows_of {
        // A name that is itself a folder's could make a chain of them.
        let Some((show, title)) = only(shows.into_iter())
            .filter(|(show, _)| names_in[show].len() == 1 && !names_in.contains_key(&own))
        else {
            continue;
        };
        let Some(strays) = groups.remove(&("series", own)) else {
            continue;
        };
        for &i in &strays {
            let parsed = &mut files[i].parsed;
            let own = std::mem::replace(&mut parsed.title, title.clone());
            parsed.alt_title = Some(own);
        }
        groups.entry(("series", show)).or_default().extend(strays);
    }
    groups
}

/// The normalized file-derived title a resolution is for. When folder parsing
/// moved the file's own title into `alt_title`, that original title is the own
/// name; the folder title is only a separate hint.
pub(super) fn own_name(file: &LocalFile) -> &str {
    file.parsed.own_name()
}

/// Resolution is per cluster *and* own name. A spin-off file placed in the
/// main show's folder can share the folder cluster without inheriting its match.
fn resolution_key(cluster: &str, own_name: &str) -> String {
    format!("{cluster}\u{1f}{}", normalize(own_name))
}

fn key_for(file: &LocalFile) -> String {
    resolution_key(&file.cluster, own_name(file))
}

/// Name variants that are still the file's own evidence: its full title and,
/// for anime arc titles, the base before an arc's ` - ` separator.
fn own_names(file: &LocalFile) -> Vec<String> {
    let own = own_name(file);
    let mut names = vec![own.to_string()];
    if let Some((base, _)) = own.split_once(" - ")
        && !base.is_empty()
        && normalize(base) != normalize(own)
    {
        names.push(base.to_string());
    }
    if names.iter().all(|name| normalize(name).is_empty()) && !file.parsed.title.is_empty() {
        names.push(file.parsed.title.clone());
    }
    names
}

impl Library {
    /// Whether a file was looked up, and nothing goes by its name.
    pub fn knows_no_match(&self, file: &LocalFile) -> bool {
        self.misses.contains(&key_for(file))
    }

    /// Takes the answers `other` has for files that are here too, leaving those
    /// it couldn't look up as they are.
    pub fn take_matches(&mut self, other: &Library) {
        for file in &mut self.files {
            let Some(answer) = other.files.iter().find(|f| f.path == file.path) else {
                continue;
            };
            if answer.matched.is_some() {
                file.matched.clone_from(&answer.matched);
                file.place.clone_from(&answer.place);
                self.misses.remove(&key_for(file));
            } else if other.knows_no_match(answer) {
                file.matched = None;
                file.place = Place::default();
                self.misses.insert(key_for(file));
            }
        }
    }

    /// Takes from `current` what changed since the scan this came from began:
    /// the manual rules, the matches of the `decided` files, and which episode
    /// of the catalog a file is.
    pub(crate) fn keep_decisions(&mut self, current: &Library, decided: &HashSet<PathBuf>) {
        self.rules.clone_from(&current.rules);
        let now: HashMap<&Path, &LocalFile> = current
            .files
            .iter()
            .map(|file| (file.path.as_path(), file))
            .collect();
        for file in &mut self.files {
            let Some(now) = now.get(file.path.as_path()) else {
                continue;
            };
            if decided.contains(&file.path) {
                file.matched.clone_from(&now.matched);
                file.place.clone_from(&now.place);
                let key = key_for(file);
                if current.knows_no_match(now) {
                    self.misses.insert(key);
                } else {
                    self.misses.remove(&key);
                }
            } else if file.matched == now.matched && file.parsed == now.parsed {
                file.place.episode = now.place.episode;
            }
        }
        super::apply_rules(&mut self.files, &self.rules);
    }

    /// Lets the next scan look these files up again.
    pub(crate) fn forget_misses(&mut self, of: impl Fn(&LocalFile) -> bool) {
        for file in self.files.iter().filter(|file| of(file)) {
            self.misses.remove(&key_for(file));
        }
    }
}

/// Whether `own` is `other` with more words to it, as *Naruto Shippuden* is to
/// *Naruto*: a title of its own, not another name for the same one.
pub(super) fn names_more_than(own: &str, other: &str) -> bool {
    let words = |title: &str| -> Vec<String> {
        title
            .split_whitespace()
            .map(normalize)
            .filter(|word| !word.is_empty())
            .collect()
    };
    let (own, other) = (words(own), words(other));
    !other.is_empty()
        && own.len() > other.len()
        && own.windows(other.len()).any(|part| part == other)
}

/// Whether the folder's `title` can stand for `own`: the same, or the same
/// with more to it (*The Office US* for *The Office*).
pub(super) fn is_in_full(title: &str, own: &str) -> bool {
    normalize(own) == normalize(title) || names_more_than(title, own)
}

/// The year that goes with [`own_name`]. The folder's is another show's, when
/// it's named after one.
fn own_year(file: &LocalFile) -> Option<u16> {
    match &file.parsed.alt_title {
        Some(own) if !is_in_full(&file.parsed.title, own) => {
            super::parse_name(&file.path.file_stem()?.to_string_lossy()).year
        }
        _ => file.parsed.year,
    }
}

#[derive(Clone)]
struct Lookup {
    kind: &'static str,
    year: Option<u16>,
    names: Vec<String>,
    absolute: Option<u32>,
    folder_hint: Option<String>,
}

enum Resolution {
    /// A title, and [`Place::whole_name`].
    Matched(Match, Option<bool>),
    Miss,
    Failed,
}

/// Network access needed by resolution, abstracted so unit tests use the
/// same priority logic with realistic fixtures rather than live services.
trait LookupSource {
    async fn cinemeta_search(&self, kind: &str, query: &str) -> anyhow::Result<Vec<Meta>>;
    async fn cinemeta_meta(&self, kind: &str, id: &str) -> anyhow::Result<Meta>;
    async fn tvmaze_search(&self, query: &str) -> anyhow::Result<Vec<crate::tvmaze::Show>>;
    async fn tvmaze_akas(&self, show_id: u64) -> anyhow::Result<Vec<String>>;
}

struct LiveLookup<'a> {
    client: &'a addons::Client,
    tvmaze: crate::tvmaze::Client,
}

impl LookupSource for LiveLookup<'_> {
    async fn cinemeta_search(&self, kind: &str, query: &str) -> anyhow::Result<Vec<Meta>> {
        self.client
            .catalog(CINEMETA_URL, kind, "top", &[("search", query)])
            .await
    }

    async fn cinemeta_meta(&self, kind: &str, id: &str) -> anyhow::Result<Meta> {
        self.client.meta(CINEMETA_URL, kind, id).await
    }

    async fn tvmaze_search(&self, query: &str) -> anyhow::Result<Vec<crate::tvmaze::Show>> {
        self.tvmaze.search_shows(query).await
    }

    async fn tvmaze_akas(&self, show_id: u64) -> anyhow::Result<Vec<String>> {
        self.tvmaze.show_akas(show_id).await
    }
}

/// Looks up unmatched `(cluster, own name)` pairs. A pair that already has a
/// match passes it only to files with the same own name. Returns how many
/// files were newly matched.
pub async fn match_files(client: &addons::Client, library: &mut Library) -> usize {
    library.upgrade_matcher();
    super::apply_rules(&mut library.files, &library.rules);
    let mut found: HashMap<String, (Match, Option<bool>)> = HashMap::new();
    for file in &library.files {
        // Files elsewhere take after ones the user matched, but not when those
        // were picked out from among others of the name.
        let part = || rule_for(file, &library.rules).is_some_and(|rule| rule.part);
        if let Some(m) = &file.matched
            && !part()
        {
            let answer = || (m.clone(), file.place.whole_name);
            found.entry(key_for(file)).or_insert_with(answer);
        }
    }

    let mut wanted: HashMap<String, Lookup> = HashMap::new();
    for file in &library.files {
        let key = key_for(file);
        if file.matched.is_some()
            || found.contains_key(&key)
            || library.misses.contains(&key)
            // Left unmatched on purpose.
            || rule_for(file, &library.rules).is_some()
            || file.cluster.starts_with("file:")
        {
            continue;
        }
        let lookup = wanted.entry(key).or_insert_with(|| Lookup {
            kind: file.parsed.kind(),
            year: None,
            names: Vec::new(),
            absolute: None,
            folder_hint: file.parsed.folder_hint.clone(),
        });
        lookup.year = lookup.year.or(own_year(file));
        lookup.folder_hint = lookup
            .folder_hint
            .take()
            .or_else(|| file.parsed.folder_hint.clone());
        if file.parsed.season.is_none() {
            lookup.absolute = lookup.absolute.max(file.parsed.episode);
        }
        for title in own_names(file) {
            let key = normalize(&title);
            if !key.is_empty() && !lookup.names.iter().any(|t| normalize(t) == key) {
                lookup.names.push(title);
            }
        }
    }

    let source = LiveLookup {
        client,
        tvmaze: crate::tvmaze::shared(),
    };
    for (key, lookup) in wanted {
        match resolve(&source, &lookup).await {
            Resolution::Matched(m, whole_name) => {
                found.insert(key, (m, whole_name));
            }
            Resolution::Miss => {
                library.misses.insert(key);
            }
            Resolution::Failed => {}
        }
    }

    let mut matched = 0;
    for file in library.files.iter_mut().filter(|f| f.matched.is_none()) {
        if let Some((m, whole_name)) = found.get(&key_for(file)) {
            file.matched = Some(m.clone());
            file.place.whole_name = *whole_name;
            matched += 1;
        }
    }
    super::apply_rules(&mut library.files, &library.rules);
    matched
}

/// What one of a file's names turned out to be.
enum Named {
    Match(Match),
    /// A title in its own right that Cinemeta doesn't list, or lists more than
    /// once, by the name it's known by.
    Known(String),
    Unknown,
    Failed,
}

async fn resolve(source: &impl LookupSource, lookup: &Lookup) -> Resolution {
    // Its full name first, then the part before an arc's. The folder is only
    // asked once everything else has answered: a lookup that failed might have
    // named another title.
    let mut known = None;
    for (i, name) in lookup.names.iter().enumerate() {
        match resolve_name(source, lookup, name).await {
            Named::Match(m) => return Resolution::Matched(m, Some(i == 0)),
            Named::Known(title) => {
                known = Some(title);
                break;
            }
            Named::Unknown => {}
            Named::Failed => return Resolution::Failed,
        }
    }
    if lookup.names.is_empty() {
        return Resolution::Failed;
    }
    let Some(hint) = &lookup.folder_hint else {
        return Resolution::Miss;
    };
    // A spin-off in another show's folder isn't that show.
    if known.is_some_and(|title| normalize(&title) != normalize(hint)) {
        return Resolution::Miss;
    }
    match source.cinemeta_search(lookup.kind, hint).await {
        Ok(results) => exact_cinemeta_match(&results, hint, lookup)
            .map_or(Resolution::Miss, |meta| {
                Resolution::Matched(meta.into(), None)
            }),
        Err(err) => {
            log::warn!("couldn't look up folder hint “{hint}”: {err:#}");
            Resolution::Failed
        }
    }
}

async fn resolve_name(source: &impl LookupSource, lookup: &Lookup, own: &str) -> Named {
    let results = match source.cinemeta_search(lookup.kind, own).await {
        Ok(results) => results,
        Err(err) => {
            log::warn!("couldn't look up “{own}”: {err:#}");
            return Named::Failed;
        }
    };
    // The file's own name exactly equals a Cinemeta result's whole name.
    if let Some(meta) = exact_cinemeta_match(&results, own, lookup) {
        return Named::Match(meta.into());
    }
    // TVmaze knows the romaji/alternative name exactly (or as an AKA).
    // It catalogs series, so movies don't spend a request there.
    if lookup.kind == "series" {
        match tvmaze_resolution(source, lookup, own).await {
            Ok(Named::Unknown) => {}
            Ok(named) => return named,
            Err(err) => {
                log::warn!("couldn't look up “{own}” on TVmaze: {err:#}");
                return Named::Failed;
            }
        }
    }
    // Exactly one Cinemeta result's before-colon title is the own name. Only
    // when nobody has a title called just that: `X` isn't `X: The Sequel`.
    let wanted = normalize(own);
    if results.iter().any(|meta| normalize(&meta.name) == wanted) {
        return Named::Known(own.to_string());
    }
    if let Some(meta) = before_colon_match(&results, own, lookup.year) {
        return Named::Match(meta.into());
    }
    // Any other result with this for either side of its colon means the name
    // belongs to something other than the folder's show.
    let same = |meta: &&Meta| meta.name.split(':').any(|part| normalize(part) == wanted);
    match results.iter().find(same) {
        Some(meta) => Named::Known(meta.name.clone()),
        None => Named::Unknown,
    }
}

async fn tvmaze_resolution(
    source: &impl LookupSource,
    lookup: &Lookup,
    own: &str,
) -> anyhow::Result<Named> {
    let show = match find_tvmaze_show(source, own, lookup.year).await? {
        Found::One(show) => show,
        Found::Several => return Ok(Named::Known(own.to_string())),
        Found::None => return Ok(Named::Unknown),
    };
    if let Some(imdb) = show.imdb_id() {
        let meta = source.cinemeta_meta(lookup.kind, imdb).await?;
        if meta.id == imdb {
            return Ok(Named::Match((&meta).into()));
        }
    }
    // No IMDb id: use TVmaze's English name only when Cinemeta confirms it,
    // never merely by search position. TVmaze's is the whole name, so one with
    // more after a colon has to have started in the same year too.
    let results = source.cinemeta_search(lookup.kind, &show.name).await?;
    let year = lookup.year.or(show.year());
    let confirmed = exact_cinemeta_match(&results, &show.name, lookup).or_else(|| {
        before_colon_match(&results, &show.name, year)
            .filter(|meta| year.is_some() && meta_year(meta).is_some())
    });
    Ok(match confirmed {
        Some(meta) => Named::Match(meta.into()),
        None => Named::Known(show.name),
    })
}

enum Found {
    One(crate::tvmaze::Show),
    /// More than one goes by the name.
    Several,
    None,
}

/// Finds the one TVmaze show whose name or AKA exactly equals the file's own
/// name. At most the first three search results get an AKA lookup.
async fn find_tvmaze_show(
    source: &impl LookupSource,
    own: &str,
    year: Option<u16>,
) -> anyhow::Result<Found> {
    let results = source.tvmaze_search(own).await?;
    let wanted = normalize(own);
    let mut seen = HashSet::new();
    let shows: Vec<_> = results.iter().filter(|show| seen.insert(show.id)).collect();
    let mut named: Vec<_> = shows
        .iter()
        .filter(|show| normalize(&show.name) == wanted)
        .copied()
        .collect();
    if named.is_empty() {
        for show in shows.into_iter().take(3) {
            let akas = source.tvmaze_akas(show.id).await?;
            if akas.iter().any(|aka| normalize(aka) == wanted) {
                named.push(show);
            }
        }
    }
    let fits: Vec<_> = named
        .iter()
        .filter(|show| year_fits(year, show.year()))
        .collect();
    Ok(match (named.is_empty(), fits.as_slice()) {
        (true, _) => Found::None,
        (_, [show]) => Found::One((**show).clone()),
        _ => Found::Several,
    })
}

fn meta_year(meta: &Meta) -> Option<u16> {
    meta.year_label()
        .and_then(|year| year.get(..4))
        .and_then(|year| year.parse().ok())
}

fn year_fits(wanted: Option<u16>, got: Option<u16>) -> bool {
    match (wanted, got) {
        (Some(wanted), Some(got)) => wanted.abs_diff(got) <= 1,
        _ => true,
    }
}

fn exact_cinemeta_match<'a>(
    results: &'a [Meta],
    wanted: &str,
    lookup: &Lookup,
) -> Option<&'a Meta> {
    let wanted = normalize(wanted);
    let named = || {
        results
            .iter()
            .filter(|meta| normalize(&meta.name) == wanted)
    };
    // Cinemeta also lists stubs with no year. They only count when they're all
    // there is.
    let dated: Vec<(&Meta, u16)> = named().filter_map(|m| Some((m, meta_year(m)?))).collect();
    if dated.is_empty() {
        return only(named());
    }
    let Some(year) = lookup.year else {
        // A four-digit absolute episode is strong evidence for the long-running
        // original when a recent adaptation has the exact same name.
        return if lookup.absolute.is_some_and(|n| n >= 1000) {
            dated
                .into_iter()
                .min_by_key(|(_, year)| *year)
                .map(|(m, _)| m)
        } else {
            only(dated.into_iter().map(|(m, _)| m))
        };
    };
    let within = |years| {
        let near = dated
            .iter()
            .filter(move |(_, got)| year.abs_diff(*got) <= years);
        near.map(|(m, _)| *m)
    };
    // The very year goes before one a year off.
    if within(0).next().is_some() {
        only(within(0))
    } else {
        only(within(1))
    }
}

/// The one there is; `None` when there are more, or none.
fn only<T>(mut found: impl Iterator<Item = T>) -> Option<T> {
    found.next().filter(|_| found.next().is_none())
}

fn before_colon(name: &str) -> Option<&str> {
    name.split_once(':').map(|(before, _)| before.trim())
}

fn before_colon_match<'a>(
    results: &'a [Meta],
    wanted: &str,
    year: Option<u16>,
) -> Option<&'a Meta> {
    let wanted = normalize(wanted);
    let matches = results.iter().filter(|meta| {
        before_colon(&meta.name).is_some_and(|before| normalize(before) == wanted)
            && year_fits(year, meta_year(meta))
    });
    only(matches)
}

impl From<&Meta> for Match {
    fn from(meta: &Meta) -> Self {
        Self {
            id: meta.id.clone(),
            kind: meta.kind.clone(),
            name: meta.name.clone(),
            poster: meta.poster.clone(),
            background: meta.background.clone(),
            year: meta.year_label().map(str::to_string),
        }
    }
}

/// Lowercase letters and digits only, for comparing titles.
pub(crate) fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests;

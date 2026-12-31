//! Grouping files by title, and matching the groups to Cinemeta.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use crate::addons::{self, CINEMETA_URL, Meta};

use super::{Library, LocalFile, Match};
#[cfg(test)]
use super::Parsed;

/// Groups files that are the same title by name, across folders and naming
/// styles, so each group is looked up once and listed as one title.
///
/// Files group by kind and normalized title. Years split a group only when
/// they disagree by more than one (Doctor Who 1963 and 2005); a file that
/// names no year joins its title's largest group.
pub fn triage(files: &mut [LocalFile]) {
    let mut groups: HashMap<(&'static str, String), Vec<usize>> = HashMap::new();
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

    for ((kind, title), members) in groups {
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

#[derive(Clone)]
struct Lookup {
    kind: &'static str,
    year: Option<u16>,
    names: Vec<String>,
    absolute: Option<u32>,
    folder_hint: Option<String>,
}

enum Resolution {
    Matched(Match),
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
    let rules = library.rules.clone();
    crate::library::apply_rules(library, &rules);
    let mut found: HashMap<String, Match> = HashMap::new();
    for file in &library.files {
        if let Some(m) = &file.matched {
            found.entry(key_for(file)).or_insert_with(|| m.clone());
        }
    }

    let mut wanted: HashMap<String, Lookup> = HashMap::new();
    for file in &library.files {
        let key = key_for(file);
        if file.matched.is_some()
            || found.contains_key(&key)
            || library.misses.contains(&key)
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
        lookup.year = lookup.year.or(file.parsed.year);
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
            Resolution::Matched(m) => {
                found.insert(key, m);
            }
            Resolution::Miss => {
                library.misses.insert(key);
            }
            Resolution::Failed => {}
        }
    }

    let mut matched = 0;
    for file in library.files.iter_mut().filter(|f| f.matched.is_none()) {
        if let Some(m) = found.get(&key_for(file)) {
            file.matched = Some(m.clone());
            matched += 1;
        }
    }
    let rules = library.rules.clone();
    crate::library::apply_rules(library, &rules);
    matched
}

async fn resolve(source: &impl LookupSource, lookup: &Lookup) -> Resolution {
    let mut failed = false;
    for name in &lookup.names {
        match resolve_one(source, lookup, name).await {
            Resolution::Matched(m) => return Resolution::Matched(m),
            Resolution::Failed => failed = true,
            Resolution::Miss => {}
        }
    }
    if lookup.names.is_empty() || failed {
        Resolution::Failed
    } else {
        Resolution::Miss
    }
}

async fn resolve_one(source: &impl LookupSource, lookup: &Lookup, own: &str) -> Resolution {
    let mut failed = false;
    let own = own.to_string();
    let kind = lookup.kind;

    let cinemeta = source.cinemeta_search(kind, &own).await;
    let results = match cinemeta {
        Ok(results) => Some(results),
        Err(err) => {
            log::warn!("couldn't look up “{own}”: {err:#}");
            failed = true;
            None
        }
    };

    // 2. The file's own name exactly equals a Cinemeta result's whole name.
    if let Some(results) = &results
        && let Some(meta) = exact_cinemeta_match(results, &own, lookup.year)
    {
        return Resolution::Matched(meta.into());
    }

    // 3. TVmaze knows the romaji/alternative name exactly (or as an AKA).
    // It catalogs series, so movies don't spend a request there.
    if kind == "series" {
        match tvmaze_resolution(source, lookup, &own).await {
            Ok(Some(m)) => return Resolution::Matched(m),
            Ok(None) => {}
            Err(err) => {
                log::warn!("couldn't look up “{own}” on TVmaze: {err:#}");
                failed = true;
            }
        }
    }

    // 4. Exactly one Cinemeta result's before-colon title is the own name.
    if let Some(results) = &results
        && let Some(meta) = before_colon_match(results, &own, lookup.year)
    {
        return Resolution::Matched(meta.into());
    }

    // 5. A release-evidence folder title exactly names one Cinemeta result.
    if let Some(hint) = &lookup.folder_hint {
        match source.cinemeta_search(kind, hint).await {
            Ok(results) => {
                if let Some(meta) = exact_cinemeta_match(&results, hint, lookup.year) {
                    return Resolution::Matched(meta.into());
                }
            }
            Err(err) => {
                log::warn!("couldn't look up folder hint “{hint}”: {err:#}");
                failed = true;
            }
        }
    }

    if failed {
        Resolution::Failed
    } else {
        Resolution::Miss
    }
}

async fn tvmaze_resolution(
    source: &impl LookupSource,
    lookup: &Lookup,
    own: &str,
) -> anyhow::Result<Option<Match>> {
    let Some(show) = find_tvmaze_show(source, own, lookup.year).await? else {
        return Ok(None);
    };
    if let Some(imdb) = show.imdb_id() {
        match source.cinemeta_meta(lookup.kind, imdb).await {
            Ok(meta) if meta.id == imdb => return Ok(Some((&meta).into())),
            Ok(_) => {}
            Err(err) => return Err(err),
        }
    }
    // No IMDb id: use TVmaze's English name only when Cinemeta confirms it
    // as a full or before-colon title, never merely by search position.
    let results = source.cinemeta_search(lookup.kind, &show.name).await?;
    Ok(confirmed_cinemeta_match(&results, &show.name, lookup.year)
        .map(|meta| meta.into()))
}

/// Finds the one TVmaze show whose name or AKA exactly equals the file's own
/// name. At most the first three search results get an AKA lookup.
async fn find_tvmaze_show(
    source: &impl LookupSource,
    own: &str,
    year: Option<u16>,
) -> anyhow::Result<Option<crate::tvmaze::Show>> {
    let results = source.tvmaze_search(own).await?;
    let wanted = normalize(own);
    if let Some(show) = unique_show(
        results
            .iter()
            .filter(|show| normalize(&show.name) == wanted && show_year_fits(year, show.year())),
    ) {
        return Ok(Some(show));
    }

    let mut candidates = Vec::new();
    let mut seen = HashSet::new();
    for show in results.iter().filter(|show| seen.insert(show.id)).take(3) {
        let akas = source.tvmaze_akas(show.id).await?;
        if akas.iter().any(|aka| normalize(aka) == wanted) && show_year_fits(year, show.year()) {
            candidates.push(show.clone());
        }
    }
    Ok(unique_show(candidates.iter()))
}

fn unique_show<'a>(shows: impl Iterator<Item = &'a crate::tvmaze::Show>) -> Option<crate::tvmaze::Show> {
    let mut shows = shows;
    let first = shows.next()?;
    if shows.next().is_none() {
        Some(first.clone())
    } else {
        None
    }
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

fn show_year_fits(wanted: Option<u16>, got: Option<u16>) -> bool {
    year_fits(wanted, got)
}

fn exact_cinemeta_match<'a>(results: &'a [Meta], wanted: &str, year: Option<u16>) -> Option<&'a Meta> {
    let wanted = normalize(wanted);
    let mut matches = results
        .iter()
        .filter(|meta| normalize(&meta.name) == wanted && year_fits(year, meta_year(meta)));
    let first = matches.next()?;
    if matches.next().is_none() { Some(first) } else { None }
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
    let mut matches = results.iter().filter(|meta| {
        before_colon(&meta.name).is_some_and(|before| normalize(before) == wanted)
            && year_fits(year, meta_year(meta))
    });
    let first = matches.next()?;
    if matches.next().is_none() { Some(first) } else { None }
}

/// Full-name confirmation preferred; exactly one before-colon confirmation is
/// the fallback. The part after a colon is never enough.
fn confirmed_cinemeta_match<'a>(
    results: &'a [Meta],
    wanted: &str,
    year: Option<u16>,
) -> Option<&'a Meta> {
    exact_cinemeta_match(results, wanted, year)
        .or_else(|| before_colon_match(results, wanted, year))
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

/// Picks the search result that is plainly the same title, or none.
#[cfg(test)]
pub(super) fn best_match<'a>(parsed: &Parsed, results: &'a [Meta]) -> Option<&'a Meta> {
    let wanted = normalize(&parsed.title);
    let year_of = |meta: &Meta| -> Option<u16> {
        meta.year_label()
            .and_then(|y| y.get(..4))
            .and_then(|y| y.parse().ok())
    };
    let year_fits = |meta: &Meta| match (parsed.year, year_of(meta)) {
        (Some(want), Some(got)) => want.abs_diff(got) <= 1,
        _ => true,
    };
    let same_name = |meta: &Meta| normalize(&meta.name) == wanted;
    // One name inside the other, and not much longer: "Agents of SHIELD" is
    // "Marvel's Agents of S.H.I.E.L.D.", "Home Video" isn't "The McKinney
    // Family Home Video".
    let similar_name = |meta: &Meta| {
        let name = normalize(&meta.name);
        let (short, long) = if name.len() < wanted.len() {
            (&name, &wanted)
        } else {
            (&wanted, &name)
        };
        if !short.is_empty() {
            let longer_name = if name.len() >= wanted.len() { &name } else { &wanted };
            if let Some((before, after)) = longer_name.split_once(':') {
                let before = normalize(before);
                let after = normalize(after);
                // Colon subtitles are sequels/spin-offs in either direction:
                // neither the prefix nor the suffix is evidence on its own.
                if before == *short || after == *short {
                    return false;
                }
            }
        }
        !short.is_empty() && long.contains(short.as_str()) && short.len() * 5 >= long.len() * 3
    };

    // A four-digit absolute episode is strong evidence for the long-running
    // original when a recent adaptation has the exact same name.
    if parsed.episode.is_some_and(|n| n >= 1000)
        && parsed.year.is_none()
        && let Some(original) = results
            .iter()
            .filter(|m| same_name(m) && year_of(m).is_some())
            .min_by_key(|m| year_of(m))
    {
        return Some(original);
    }
    // "Demon Slayer: Kimetsu no Yaiba" needs both halves of the name.
    // A shared English prefix alone could also match an unrelated spin-off.
    let bilingual = |meta: &Meta| {
        let Some((main, subtitle)) = meta.name.split_once(':') else {
            return false;
        };
        let Some(alias) = &parsed.alt_title else {
            return false;
        };
        let base = alias.split(" - ").next().unwrap_or(alias);
        normalize(main) == wanted && !base.is_empty() && normalize(subtitle) == normalize(base)
    };
    results
        .iter()
        .find(|m| bilingual(m) && year_fits(m))
        .or_else(|| results.iter().find(|m| same_name(m) && year_fits(m)))
        .or_else(|| {
            results
                .iter()
                .take(3)
                .find(|m| similar_name(m) && year_fits(m) && parsed.year.is_some())
        })
}

/// Lowercase letters and digits only, for comparing titles.
pub(super) fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod resolution_tests {
    use super::*;
    use crate::tvmaze::{Externals, Show};

    #[derive(Default)]
    struct Fixture {
        searches: HashMap<String, Vec<Meta>>,
        metas: HashMap<String, Meta>,
        shows: HashMap<String, Vec<Show>>,
        akas: HashMap<u64, Vec<String>>,
    }

    impl LookupSource for Fixture {
        async fn cinemeta_search(&self, kind: &str, query: &str) -> anyhow::Result<Vec<Meta>> {
            Ok(self
                .searches
                .get(&format!("{kind}\n{query}"))
                .cloned()
                .unwrap_or_default())
        }

        async fn cinemeta_meta(&self, _kind: &str, id: &str) -> anyhow::Result<Meta> {
            self.metas
                .get(id)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("unknown id"))
        }

        async fn tvmaze_search(&self, query: &str) -> anyhow::Result<Vec<Show>> {
            Ok(self.shows.get(query).cloned().unwrap_or_default())
        }

        async fn tvmaze_akas(&self, show_id: u64) -> anyhow::Result<Vec<String>> {
            Ok(self.akas.get(&show_id).cloned().unwrap_or_default())
        }
    }

    fn meta(id: &str, name: &str, year: &str) -> Meta {
        serde_json::from_value(serde_json::json!({
            "id": id, "type": "series", "name": name, "releaseInfo": year
        }))
        .unwrap()
    }

    fn show(id: u64, name: &str, imdb: &str, year: u16) -> Show {
        Show {
            id,
            name: name.into(),
            externals: Externals {
                imdb: Some(imdb.into()),
            },
            premiered: Some(format!("{year}-01-01")),
        }
    }

    fn lookup(name: &str) -> Lookup {
        Lookup {
            kind: "series",
            year: None,
            names: vec![name.into()],
            absolute: None,
            folder_hint: None,
        }
    }

    #[tokio::test]
    async fn realistic_anime_aliases_resolve_to_the_right_imdb_ids() {
        let cases = [
            (
                "Tensei Shitara Slime Datta Ken",
                "That Time I Got Reincarnated as a Slime",
                "tt9054364",
                2018,
            ),
            ("Tensura Nikki", "The Slime Diaries", "tt14408130", 2021),
            (
                "Tate no Yuusha no Nariagari",
                "The Rising of the Shield Hero",
                "tt9529546",
                2019,
            ),
            (
                "Tensei Shitara Slime Datta Ken: Coleus no Yume",
                "That Time I Got Reincarnated as a Slime: Coleus' Dream",
                "tt29716957",
                2023,
            ),
            ("Kimetsu no Yaiba", "Demon Slayer: Kimetsu no Yaiba", "tt9335498", 2019),
        ];
        let mut fixture = Fixture::default();
        for (show_id, (own, english, imdb, year)) in cases.iter().enumerate() {
            let show_id = show_id as u64 + 1;
            fixture.shows.insert(
                (*own).into(),
                vec![show(show_id, english, imdb, *year)],
            );
            fixture.akas.insert(show_id, vec![(*own).into()]);
            fixture.metas.insert((*imdb).into(), meta(imdb, english, &year.to_string()));
        }
        // A misleading spin-off sorts first in Cinemeta for the main show's
        // romaji query. It must not be trusted merely because it came first.
        fixture.searches.insert(
            "series\nTensei Shitara Slime Datta Ken".into(),
            vec![meta(
                "tt14408130",
                "The Slime Diaries: That Time I Got Reincarnated as a Slime",
                "2021",
            )],
        );

        for (own, _, imdb, _) in cases {
            match resolve(&fixture, &lookup(own)).await {
                Resolution::Matched(found) => assert_eq!(found.id, imdb, "{own}"),
                _ => panic!("{own} did not resolve"),
            }
        }
    }

    #[tokio::test]
    async fn the_part_after_a_colon_is_never_a_match() {
        let mut fixture = Fixture::default();
        fixture.searches.insert(
            "series\nThat Time I Got Reincarnated as a Slime".into(),
            vec![meta(
                "tt14408130",
                "The Slime Diaries: That Time I Got Reincarnated as a Slime",
                "2021",
            )],
        );
        assert!(matches!(
            resolve(&fixture, &lookup("That Time I Got Reincarnated as a Slime")).await,
            Resolution::Miss
        ));
    }

    #[tokio::test]
    async fn exactly_one_before_colon_match_is_accepted() {
        let mut fixture = Fixture::default();
        fixture.searches.insert(
            "series\nDemon Slayer".into(),
            vec![
                meta("tt1", "Demon Slayer: Pillar Training", "2024"),
                meta("tt9335498", "Demon Slayer: Kimetsu no Yaiba", "2019"),
            ],
        );
        assert!(matches!(
            resolve(&fixture, &lookup("Demon Slayer")).await,
            Resolution::Miss
        ));

        fixture.searches.insert(
            "series\nDemon Slayer".into(),
            vec![meta("tt9335498", "Demon Slayer: Kimetsu no Yaiba", "2019")],
        );
        match resolve(&fixture, &lookup("Demon Slayer")).await {
            Resolution::Matched(found) => assert_eq!(found.id, "tt9335498"),
            _ => panic!("one before-colon match did not resolve"),
        }
    }
}

//! Grouping files by title, and matching the groups to Cinemeta.

use std::cmp::Reverse;
use std::collections::HashMap;

use crate::addons::{self, CINEMETA_URL, Meta};

use super::{Library, LocalFile, Match, Parsed};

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

/// Looks up unmatched clusters on Cinemeta, one query per cluster, using the
/// best clues among its files. A cluster that already has a match passes it
/// on to new files in it. Returns how many files were newly matched.
pub async fn match_files(client: &addons::Client, library: &mut Library) -> usize {
    let mut found: HashMap<String, Match> = HashMap::new();
    for file in &library.files {
        if let Some(m) = &file.matched {
            found
                .entry(file.cluster.clone())
                .or_insert_with(|| m.clone());
        }
    }

    struct Lookup {
        kind: &'static str,
        year: Option<u16>,
        titles: Vec<String>,
        absolute: Option<u32>,
    }
    let mut wanted: HashMap<String, Lookup> = HashMap::new();
    for file in &library.files {
        let cluster = &file.cluster;
        if file.matched.is_some()
            || found.contains_key(cluster)
            || library.misses.contains(cluster)
            || cluster.starts_with("file:")
        {
            continue;
        }
        let lookup = wanted.entry(cluster.clone()).or_insert_with(|| Lookup {
            kind: file.parsed.kind(),
            year: None,
            titles: Vec::new(),
            absolute: None,
        });
        lookup.year = lookup.year.or(file.parsed.year);
        if file.parsed.season.is_none() {
            lookup.absolute = lookup.absolute.max(file.parsed.episode);
        }
        for title in std::iter::once(&file.parsed.title).chain(&file.parsed.alt_title) {
            let key = normalize(title);
            if !key.is_empty() && !lookup.titles.iter().any(|t| normalize(t) == key) {
                lookup.titles.push(title.clone());
            }
        }
    }

    for (cluster, lookup) in wanted {
        let mut failed = false;
        for title in &lookup.titles {
            let results = client
                .catalog(
                    CINEMETA_URL,
                    lookup.kind,
                    "top",
                    &[("search", title.as_str())],
                )
                .await;
            let results = match results {
                Ok(results) => results,
                Err(err) => {
                    log::warn!("couldn't look up “{title}”: {err:#}");
                    failed = true;
                    continue;
                }
            };
            let wanted = Parsed {
                title: title.clone(),
                year: lookup.year,
                episode: lookup.absolute,
                alt_title: lookup.titles.get(1).cloned(),
                ..Default::default()
            };
            if let Some(meta) = best_match(&wanted, &results) {
                found.insert(
                    cluster.clone(),
                    Match {
                        id: meta.id.clone(),
                        kind: meta.kind.clone(),
                        name: meta.name.clone(),
                        poster: meta.poster.clone(),
                        background: meta.background.clone(),
                        year: meta.year_label().map(str::to_string),
                    },
                );
                break;
            }
        }
        // Network trouble isn't a miss: try again on the next scan.
        if !found.contains_key(&cluster) && !failed {
            library.misses.insert(cluster);
        }
    }

    let mut matched = 0;
    for file in library.files.iter_mut().filter(|f| f.matched.is_none()) {
        if let Some(m) = found.get(&file.cluster) {
            file.matched = Some(m.clone());
            matched += 1;
        }
    }
    matched
}

/// Picks the search result that is plainly the same title, or none.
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

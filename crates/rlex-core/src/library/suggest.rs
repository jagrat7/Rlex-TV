//! Manual-match suggestions: candidates only, never applied automatically.

use std::collections::HashSet;
use std::time::Duration;

use tokio::time::timeout;

use crate::addons::{self, CINEMETA_URL, Meta};

use super::Match;
use super::matching::normalize;

#[derive(Clone, Debug, PartialEq)]
pub struct MatchSuggestion {
    pub matched: Match,
    /// Why a non-obvious candidate is offered, especially an alternate title.
    pub reason: Option<String>,
}

/// The most titles offered for one search.
const MOST: usize = 8;

/// How long the other names get. A library scan asks TVmaze at the same time,
/// and it only answers so many questions a second.
const TVMAZE_WAIT: Duration = Duration::from_secs(8);

/// Combines Cinemeta search with TVmaze alternate-title evidence. This only
/// suggests; applying is always a separate user decision. They take turns,
/// those of the likelier `kind` first, so neither crowds the other out.
pub async fn suggest_matches(
    client: &addons::Client,
    query: &str,
    kind: Option<&str>,
) -> anyhow::Result<Vec<MatchSuggestion>> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let search = async |kind| {
        let extra = [("search", query)];
        let found = client.catalog(CINEMETA_URL, kind, "top", &extra).await?;
        anyhow::Ok(found.iter().map(plain).collect::<Vec<_>>())
    };
    // TVmaze covers series and often has the romaji name as an AKA. It's
    // extra: Cinemeta's answers stand without it.
    let (movies, series, akas) = futures::join!(search("movie"), search("series"), async {
        let mut akas = Vec::new();
        match timeout(TVMAZE_WAIT, tvmaze_suggestions(client, query, &mut akas)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => log::warn!("match suggestions from TVmaze: {err:#}"),
            Err(_) => log::warn!("match suggestions from TVmaze: too slow"),
        }
        akas
    });
    let mut failed = None;
    let [movies, series] = [movies, series].map(|found| {
        found.unwrap_or_else(|err| {
            log::warn!("match suggestions from Cinemeta: {err:#}");
            failed = Some(err);
            Vec::new()
        })
    });
    let suggestions = take_turns(if kind == Some("movie") {
        [movies, akas, series]
    } else {
        [akas, series, movies]
    });
    match failed {
        Some(err) if suggestions.is_empty() => Err(err),
        _ => Ok(suggestions),
    }
}

fn plain(meta: &Meta) -> MatchSuggestion {
    MatchSuggestion {
        matched: meta.into(),
        reason: None,
    }
}

/// The first of each list, then the second of each. A title in more than one
/// is offered once, with the reason any of them gives.
fn take_turns(lists: [Vec<MatchSuggestion>; 3]) -> Vec<MatchSuggestion> {
    let mut out: Vec<MatchSuggestion> = Vec::new();
    let longest = lists.iter().map(Vec::len).max().unwrap_or(0);
    for found in (0..longest).flat_map(|i| lists.iter().filter_map(move |list| list.get(i))) {
        match out.iter_mut().find(|s| s.matched.id == found.matched.id) {
            Some(known) => known.reason = known.reason.take().or_else(|| found.reason.clone()),
            None => out.push(found.clone()),
        }
    }
    out.truncate(MOST);
    out
}

async fn tvmaze_suggestions(
    client: &addons::Client,
    query: &str,
    out: &mut Vec<MatchSuggestion>,
) -> anyhow::Result<()> {
    let tvmaze = crate::tvmaze::shared();
    let shows = tvmaze.search_shows(query).await?;
    let wanted = normalize(query);
    let mut ids = HashSet::new();
    for show in shows.iter().filter(|show| ids.insert(show.id)).take(3) {
        let direct = normalize(&show.name) == wanted;
        let alternate = if direct {
            false
        } else {
            tvmaze
                .show_akas(show.id)
                .await?
                .iter()
                .any(|aka| normalize(aka) == wanted)
        };
        if !direct && !alternate {
            continue;
        }
        let Some(imdb) = show.imdb_id() else {
            continue;
        };
        let Ok(meta) = client.meta(CINEMETA_URL, "series", imdb).await else {
            continue;
        };
        let reason = alternate.then(|| format!("Also known as “{query}” (TVmaze)"));
        out.push(MatchSuggestion {
            matched: (&meta).into(),
            reason,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(ids: impl IntoIterator<Item = u32>, reason: Option<&str>) -> Vec<MatchSuggestion> {
        let one = |id| {
            let meta: Meta = serde_json::from_value(serde_json::json!({
                "id": format!("tt{id}"), "type": "series", "name": format!("Show {id}")
            }))
            .unwrap();
            MatchSuggestion {
                reason: reason.map(String::from),
                ..plain(&meta)
            }
        };
        ids.into_iter().map(one).collect()
    }

    #[test]
    fn sources_take_turns_and_a_title_shows_once_with_its_reason() {
        let suggestions = take_turns([
            found([3], Some("another name")),
            found(1..=9, None),
            found(20..=29, None),
        ]);
        let ids: Vec<_> = suggestions.iter().map(|s| s.matched.id.as_str()).collect();
        assert_eq!(
            ids,
            ["tt3", "tt1", "tt20", "tt2", "tt21", "tt22", "tt4", "tt23"]
        );
        // Also when the one with the reason comes second.
        let suggestions = take_turns([found([3], None), found([3], Some("why")), Vec::new()]);
        assert_eq!(suggestions.len(), 1);
        assert_eq!(suggestions[0].reason.as_deref(), Some("why"));
    }
}

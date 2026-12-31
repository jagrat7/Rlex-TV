//! Manual-match suggestions: candidates only, never applied automatically.

use std::collections::HashSet;

use crate::addons::{self, CINEMETA_URL, Meta};

use super::Match;
use super::matching::normalize;

#[derive(Clone, Debug, PartialEq)]
pub struct MatchSuggestion {
    pub matched: Match,
    /// Why a non-obvious candidate is offered, especially an alternate title.
    pub reason: Option<String>,
}

/// Combines Cinemeta search with TVmaze alternate-title evidence. At most
/// eight distinct ids are returned. This only suggests; applying is always a
/// separate user decision.
pub async fn suggest_matches(
    client: &addons::Client,
    query: &str,
    kind: Option<&str>,
) -> anyhow::Result<Vec<MatchSuggestion>> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let kinds: Vec<&str> = match kind {
        Some(kind) => vec![kind],
        None => vec!["movie", "series"],
    };
    let mut suggestions = Vec::new();
    let mut seen = HashSet::new();
    let mut first_error = None;

    for kind in &kinds {
        match client
            .catalog(CINEMETA_URL, kind, "top", &[("search", query)])
            .await
        {
            Ok(results) => {
                for meta in results {
                    push(&mut suggestions, &mut seen, &meta, None);
                }
            }
            Err(err) => {
                log::warn!("match suggestions from Cinemeta: {err:#}");
                first_error.get_or_insert(err);
            }
        }
    }

    // TVmaze covers series and often has the romaji name as an AKA. Confirm
    // its IMDb id on Cinemeta before offering it.
    if kind.is_none_or(|kind| kind == "series") {
        match tvmaze_suggestions(client, query).await {
            Ok(found) => {
                for suggestion in found {
                    push_match(&mut suggestions, &mut seen, suggestion.matched, suggestion.reason);
                }
            }
            Err(err) => log::warn!("match suggestions from TVmaze: {err:#}"),
        }
    }

    suggestions.truncate(8);
    if suggestions.is_empty()
        && let Some(err) = first_error
    {
        return Err(err);
    }
    Ok(suggestions)
}

async fn tvmaze_suggestions(
    client: &addons::Client,
    query: &str,
) -> anyhow::Result<Vec<MatchSuggestion>> {
    let tvmaze = crate::tvmaze::shared();
    let shows = tvmaze.search_shows(query).await?;
    let wanted = normalize(query);
    let mut out = Vec::new();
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
        let reason = alternate.then(|| {
            format!("TVmaze lists “{query}” as another name for “{}”", show.name)
        });
        out.push(MatchSuggestion {
            matched: (&meta).into(),
            reason,
        });
    }
    Ok(out)
}

fn push(
    suggestions: &mut Vec<MatchSuggestion>,
    seen: &mut HashSet<String>,
    meta: &Meta,
    reason: Option<String>,
) {
    push_match(suggestions, seen, meta.into(), reason);
}

fn push_match(
    suggestions: &mut Vec<MatchSuggestion>,
    seen: &mut HashSet<String>,
    matched: Match,
    reason: Option<String>,
) {
    if suggestions.len() < 8 && seen.insert(matched.id.clone()) {
        suggestions.push(MatchSuggestion { matched, reason });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggestions_are_deduplicated_and_limited() {
        let mut suggestions = Vec::new();
        let mut seen = HashSet::new();
        for i in 0..10 {
            let meta: Meta = serde_json::from_value(serde_json::json!({
                "id": format!("tt{i}"), "type": "series", "name": format!("Show {i}")
            }))
            .unwrap();
            push(&mut suggestions, &mut seen, &meta, None);
            push(&mut suggestions, &mut seen, &meta, None);
        }
        assert_eq!(suggestions.len(), 8);
        assert_eq!(suggestions[0].matched.id, "tt0");
    }
}

//! Shared TVmaze client.
//!
//! TVmaze is free and keyless, but it rate-limits callers. Every user of the
//! API goes through this one client so cast, library matching and episode
//! ratings share both the throttle and the meaning of an answer: 404 is no
//! such show, while 429 or a network failure is a failed lookup and must not
//! be remembered as a miss.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::bail;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::Mutex;
use tokio::time::Instant;

const API: &str = "https://api.tvmaze.com";
const EVERY: Duration = Duration::from_millis(500);

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    next_slot: Arc<Mutex<Instant>>,
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}


/// The process-wide client, so separate features share one rate limiter.
pub fn shared() -> Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT.get_or_init(Client::new).clone()
}

impl Client {
    pub fn new() -> Self {
        Self {
            http: crate::ratings::http_client(),
            next_slot: Arc::new(Mutex::new(Instant::now())),
        }
    }

    async fn get<T: for<'de> Deserialize<'de>>(&self, path: &str) -> anyhow::Result<Option<T>> {
        let wait = {
            let mut slot = self.next_slot.lock().await;
            let now = Instant::now();
            let at = (*slot).max(now);
            *slot = at + EVERY;
            at - now
        };
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        let response = self.http.get(format!("{API}{path}")).send().await?;
        let status = response.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            bail!("TVmaze rate-limited this computer");
        }
        if !status.is_success() {
            bail!("TVmaze answered {status}");
        }
        Ok(Some(response.json().await?))
    }

    /// The show with this IMDb id, if TVmaze knows it.
    pub async fn lookup_by_imdb(&self, imdb_id: &str) -> anyhow::Result<Option<Show>> {
        self.get(&format!("/lookup/shows?imdb={imdb_id}")).await
    }

    /// Shows matching a free-text search, best first according to TVmaze.
    pub async fn search_shows(&self, query: &str) -> anyhow::Result<Vec<Show>> {
        let results: Option<Vec<SearchResult>> = self
            .get(&format!("/search/shows?q={}", urlencoding::encode(query)))
            .await?;
        Ok(results
            .unwrap_or_default()
            .into_iter()
            .map(|result| result.show)
            .collect())
    }

    /// Alternative titles for a show, in TVmaze's order.
    pub async fn show_akas(&self, show_id: u64) -> anyhow::Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Aka {
            name: String,
        }
        let akas: Option<Vec<Aka>> = self.get(&format!("/shows/{show_id}/akas")).await?;
        Ok(akas
            .unwrap_or_default()
            .into_iter()
            .map(|aka| aka.name)
            .collect())
    }

    /// Raw cast entries: the shape is already validated leniently by the cast
    /// parser, which joins multiple characters for one person.
    pub async fn show_cast(&self, show_id: u64) -> anyhow::Result<Option<Value>> {
        self.get(&format!("/shows/{show_id}/cast")).await
    }

    /// Every episode TVmaze lists, including specials with no episode number.
    pub async fn show_episodes(&self, show_id: u64) -> anyhow::Result<Vec<Episode>> {
        Ok(self
            .get(&format!("/shows/{show_id}/episodes"))
            .await?
            .unwrap_or_default())
    }
}

#[derive(Deserialize)]
struct SearchResult {
    show: Show,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Show {
    pub id: u64,
    pub name: String,
    #[serde(default)]
    pub externals: Externals,
    /// `YYYY-MM-DD`.
    pub premiered: Option<String>,
}

impl Show {
    pub fn imdb_id(&self) -> Option<&str> {
        self.externals.imdb.as_deref()
    }

    pub fn year(&self) -> Option<u16> {
        self.premiered
            .as_deref()?
            .get(..4)?
            .parse()
            .ok()
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Externals {
    pub imdb: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Episode {
    pub season: Option<u32>,
    pub number: Option<u32>,
    pub name: Option<String>,
    /// `YYYY-MM-DD`; empty for unaired episodes.
    pub airdate: Option<String>,
    #[serde(default)]
    pub rating: Rating,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Rating {
    pub average: Option<f32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_show_and_episode_shapes() {
        let show: Show = serde_json::from_value(serde_json::json!({
            "id": 82, "name": "Game of Thrones", "premiered": "2011-04-17",
            "externals": {"imdb": "tt0944947"}
        }))
        .unwrap();
        assert_eq!(show.imdb_id(), Some("tt0944947"));
        assert_eq!(show.year(), Some(2011));

        let episode: Episode = serde_json::from_value(serde_json::json!({
            "season": 1, "number": 2, "name": "The Kingsroad",
            "airdate": "2011-04-24", "rating": {"average": 8.7}
        }))
        .unwrap();
        assert_eq!(episode.number, Some(2));
        assert_eq!(episode.rating.average, Some(8.7));
    }
}

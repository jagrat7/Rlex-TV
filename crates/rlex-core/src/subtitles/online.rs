//! Finding subtitles online and fetching them.
//!
//! Stremio's own OpenSubtitles addon is always asked and needs no key, then the
//! user's sources that have subtitles, then SubDL and OpenSubtitles themselves
//! with the user's keys.
//!
//! Addresses that come out of a listing are a stranger's. They're only followed
//! over HTTPS, except back to the source that gave them, which the user trusts.

use std::collections::HashSet;
use std::time::Duration;

use anyhow::{Context as _, bail, ensure};
use futures::FutureExt as _;
use futures::future::{BoxFuture, join_all};
use reqwest::{RequestBuilder, redirect};
use serde_json::{Value, json};
use url::Url;

use super::{MAX_BYTES, Offer, Origin, SubtitleText, archive, ranked};
use crate::addons::{segment, text_of};
use crate::tracks::language_code;

/// Stremio's public OpenSubtitles addon. It answers for IMDb ids, and its files
/// are already in UTF-8.
const STREMIO: &str = "https://opensubtitles-v3.strem.io";
const MAX_LISTING: usize = 8 << 20;
const USER_AGENT: &str = concat!("Rlex v", env!("CARGO_PKG_VERSION"));

/// What to look for.
#[derive(Clone, Debug)]
pub struct Search {
    /// `movie` or `series`.
    pub kind: String,
    /// `tt123`, or `tt123:1:2` for an episode.
    pub video_id: String,
    /// The playing file's name, to prefer subtitles made for it.
    pub release: String,
    /// The language to list first, as [`crate::tracks::language`] names it.
    pub language: String,
}

impl Search {
    /// The IMDb id, with the season and number of an episode.
    fn imdb(&self) -> Option<(&str, Option<(u32, u32)>)> {
        let mut parts = self.video_id.split(':');
        let id = parts.next()?;
        let digits = id.strip_prefix("tt")?;
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        match (parts.next(), parts.next()) {
            (None, _) => Some((id, None)),
            (Some(season), Some(episode)) => {
                Some((id, Some((season.parse().ok()?, episode.parse().ok()?))))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Default)]
pub struct Keys {
    pub subdl: Option<String>,
    pub opensubtitles: Option<String>,
}

/// Where each service is, which tests change.
#[derive(Clone)]
struct Places {
    stremio: String,
    subdl: String,
    subdl_files: String,
    opensubtitles: String,
}

#[derive(Clone)]
pub struct Client {
    /// Goes wherever a listing leads, over HTTPS.
    open: reqwest::Client,
    /// Carries the user's keys, so it stays on the site it asked.
    keyed: reqwest::Client,
    places: Places,
}

impl Default for Client {
    fn default() -> Self {
        Self::at(Places {
            stremio: STREMIO.into(),
            subdl: "https://api.subdl.com/api/v1".into(),
            subdl_files: "https://dl.subdl.com".into(),
            opensubtitles: "https://api.opensubtitles.com/api/v1".into(),
        })
    }
}

impl Client {
    fn at(places: Places) -> Self {
        let client = |may_leave: bool| {
            let policy = redirect::Policy::custom(move |to| {
                let from = to.previous().first();
                let home = from.is_some_and(|from| from.origin() == to.url().origin());
                let allowed = home || (may_leave && to.url().scheme() == "https");
                if allowed && to.previous().len() <= 5 {
                    to.follow()
                } else {
                    to.error("it leads somewhere else")
                }
            });
            reqwest::Client::builder()
                .user_agent(USER_AGENT)
                .timeout(Duration::from_secs(20))
                .redirect(policy)
                .referer(false)
                .build()
                .expect("failed to build the HTTP client")
        };
        Self {
            open: client(true),
            keyed: client(false),
            places,
        }
    }

    /// Every subtitle file there is for a video, best first. `sources` are the
    /// user's that have subtitles for it. An error means nobody answered.
    pub async fn find(
        &self,
        search: &Search,
        sources: Vec<String>,
        keys: &Keys,
    ) -> anyhow::Result<Vec<Offer>> {
        let imdb = search.imdb();
        let mut asked: Vec<BoxFuture<'_, anyhow::Result<Vec<Offer>>>> = Vec::new();
        let builtin = imdb.map(|_| self.places.stremio.clone());
        for base in builtin.into_iter().chain(sources) {
            asked.push(self.addon(base, search).boxed());
        }
        if let Some((id, episode)) = imdb {
            // All languages come a page at a time, so the user's is asked for too.
            for lang in [language_code(&search.language), None] {
                if let Some(key) = &keys.opensubtitles {
                    asked.push(self.opensubtitles(key, id, episode, lang).boxed());
                }
                if let Some(key) = &keys.subdl {
                    asked.push(self.subdl(key, id, episode, lang).boxed());
                }
            }
        }
        let (mut offers, mut answered, mut failure) = (Vec::new(), asked.is_empty(), None);
        for answer in join_all(asked).await {
            match answer {
                Ok(found) => {
                    answered = true;
                    offers.extend(found);
                }
                Err(err) => {
                    log::warn!("looking for subtitles: {err:#}");
                    failure = Some(err);
                }
            }
        }
        if let Some(err) = failure.filter(|_| !answered) {
            return Err(err);
        }
        let mut seen = HashSet::new();
        offers.retain(|offer| {
            seen.insert(match &offer.origin {
                Origin::Release(_) => return true,
                Origin::Web { url, .. } => url.clone(),
                Origin::SubDl { path, .. } => path.clone(),
                Origin::OpenSubtitles { file } => file.to_string(),
            })
        });
        Ok(ranked(offers, &search.language, &search.release))
    }

    /// Downloads one, and checks it's subtitles.
    pub async fn fetch(&self, offer: &Offer, keys: &Keys) -> anyhow::Result<SubtitleText> {
        let bytes = match &offer.origin {
            Origin::Release(text) => return Ok(text.clone()),
            Origin::Web { url, source } => self.file(url, source).await?,
            Origin::SubDl { path, episode } => {
                let base = Url::parse(&self.places.subdl_files)?;
                let url = base.join(path)?;
                ensure!(
                    url.origin() == base.origin(),
                    "SubDL's file is somewhere else"
                );
                let zip = read(self.keyed.get(url), MAX_BYTES)
                    .await
                    .context("SubDL")?;
                let episode = *episode;
                // Unpacking takes the processor a moment.
                let unpack = move || archive::subtitle(&zip, episode);
                return tokio::task::spawn_blocking(unpack).await?;
            }
            Origin::OpenSubtitles { file } => {
                let key = keys.opensubtitles.as_deref();
                let key = key.context("There's no OpenSubtitles key in Settings")?;
                let base = &self.places.opensubtitles;
                let request = self
                    .keyed
                    .post(format!("{base}/download"))
                    .header("Api-Key", key)
                    .json(&json!({"file_id": file, "sub_format": "srt"}));
                let answer = read_json(request).await.context("OpenSubtitles")?;
                let link = answer["link"]
                    .as_str()
                    .context("OpenSubtitles gave no file")?;
                self.file(link, base).await?
            }
        };
        Ok(SubtitleText::read(&bytes)?)
    }

    /// A file a listing from `source` points to.
    async fn file(&self, url: &str, source: &str) -> anyhow::Result<Vec<u8>> {
        let url = Url::parse(url).context("The subtitle's address is broken")?;
        let home = Url::parse(source).is_ok_and(|source| source.origin() == url.origin());
        ensure!(
            url.scheme() == "https" || (home && url.scheme() == "http"),
            "The subtitle isn't at a secure address"
        );
        read(self.open.get(url), MAX_BYTES).await
    }

    async fn addon(&self, base: String, search: &Search) -> anyhow::Result<Vec<Offer>> {
        let (kind, id) = (segment(&search.kind), segment(&search.video_id));
        let url = format!("{base}/subtitles/{kind}/{id}.json");
        let answer = read_json(self.open.get(url)).await?;
        let listed = answer["subtitles"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        Ok(listed
            .iter()
            .filter_map(|item| from_addon(item, &base))
            .collect())
    }

    async fn subdl(
        &self,
        key: &str,
        id: &str,
        episode: Option<(u32, u32)>,
        lang: Option<&str>,
    ) -> anyhow::Result<Vec<Offer>> {
        let mut query = vec![
            ("api_key", key.to_string()),
            ("imdb_id", id.to_string()),
            (
                "type",
                if episode.is_some() { "tv" } else { "movie" }.into(),
            ),
            ("subs_per_page", "30".into()),
        ];
        if let Some((season, episode)) = episode {
            query.push(("season_number", season.to_string()));
            query.push(("episode_number", episode.to_string()));
        }
        query.extend(lang.map(|lang| ("languages", lang.to_uppercase())));
        let url = Url::parse_with_params(&format!("{}/subtitles", self.places.subdl), query)?;
        // For a title it doesn't know, it's an answer without any.
        let answer = read_json(self.keyed.get(url)).await.context("SubDL")?;
        let listed = answer["subtitles"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        Ok(listed
            .iter()
            .filter_map(|item| from_subdl(item, episode))
            .collect())
    }

    async fn opensubtitles(
        &self,
        key: &str,
        id: &str,
        episode: Option<(u32, u32)>,
        lang: Option<&str>,
    ) -> anyhow::Result<Vec<Offer>> {
        let number = id.trim_start_matches("tt").trim_start_matches('0');
        let mut query = match episode {
            Some((season, episode)) => vec![
                ("episode_number", episode.to_string()),
                ("parent_imdb_id", number.to_string()),
                ("season_number", season.to_string()),
            ],
            None => vec![("imdb_id", number.to_string())],
        };
        // Its codes for these two always say which kind.
        let lang = lang.map(|lang| match lang {
            "pt" => "pt-br,pt-pt",
            "zh" => "zh-cn,zh-tw",
            lang => lang,
        });
        query.extend(lang.map(|lang| ("languages", lang.to_string())));
        // Out of alphabetical order, it answers with a redirect.
        query.sort();
        let base = &self.places.opensubtitles;
        let url = Url::parse_with_params(&format!("{base}/subtitles"), query)?;
        let request = self.keyed.get(url).header("Api-Key", key);
        let answer = read_json(request).await.context("OpenSubtitles")?;
        let listed = answer["data"].as_array().map_or(&[][..], Vec::as_slice);
        Ok(listed.iter().filter_map(from_opensubtitles).collect())
    }
}

fn from_addon(item: &Value, source: &str) -> Option<Offer> {
    let url = text_of(item, &["url"])?;
    let name = text_of(
        item,
        &[
            "subtitleFileName",
            "SubFileName",
            "movieReleaseName",
            "release",
            "title",
            "name",
            "filename",
        ],
    );
    Some(Offer {
        lang: Some(code(&text_of(item, &["lang"])?)),
        name: name.map(|name| tidy(&name)),
        for_deaf: false,
        origin: Origin::Web {
            url,
            source: source.into(),
        },
    })
}

fn from_subdl(item: &Value, wanted: Option<(u32, u32)>) -> Option<Offer> {
    if let Some((_, wanted)) = wanted {
        let number = |key: &str| item[key].as_u64().filter(|n| *n > 0);
        let fits = match (number("episode_from"), number("episode_end")) {
            (Some(from), Some(end)) if from != end => (from..=end).contains(&wanted.into()),
            // No number is a whole season.
            _ => number("episode").is_none_or(|number| number == u64::from(wanted)),
        };
        if !fits {
            return None;
        }
    }
    Some(Offer {
        lang: Some(code(&text_of(item, &["language"])?)),
        name: text_of(item, &["release_name", "name"]).map(|name| tidy(&name)),
        for_deaf: item["hi"] == true,
        origin: Origin::SubDl {
            path: text_of(item, &["url"])?,
            episode: wanted,
        },
    })
}

fn from_opensubtitles(item: &Value) -> Option<Offer> {
    let about = &item["attributes"];
    let file = about["files"].as_array()?.first()?;
    let name = text_of(about, &["release"]).or_else(|| text_of(file, &["file_name"]));
    let mut name = name.map(|name| tidy(&name));
    if about["foreign_parts_only"] == true {
        let parts = ["Forced".to_string()].into_iter().chain(name);
        name = Some(parts.collect::<Vec<_>>().join(" · "));
    }
    Some(Offer {
        lang: Some(code(&text_of(about, &["language"])?)),
        name,
        for_deaf: about["hearing_impaired"] == true,
        origin: Origin::OpenSubtitles {
            file: file["file_id"].as_u64()?,
        },
    })
}

/// A language's code as mpv and the track menu know it, from those these
/// services have of their own.
fn code(theirs: &str) -> String {
    match theirs.to_lowercase().as_str() {
        "pob" | "pb" | "br_pt" | "pt-br" => "pt-BR".into(),
        "zht" | "zh_bg" | "zh-tw" => "zh-TW".into(),
        "zhe" | "ze" => "zh".into(),
        "spl" | "spn" | "ea" => "es-419".into(),
        "scc" => "sr".into(),
        "me" => "cnr".into(),
        other => other.into(),
    }
}

/// A release's name, on one line and without the file's extension.
fn tidy(name: &str) -> String {
    let name = crate::library::plain(name, 120);
    let (stem, ext) = name.rsplit_once('.').unwrap_or((&name, ""));
    if super::EXTENSIONS.contains(&ext.to_lowercase().as_str()) {
        stem.to_string()
    } else {
        name
    }
}

async fn read_json(request: RequestBuilder) -> anyhow::Result<Value> {
    let bytes = read(request, MAX_LISTING).await?;
    serde_json::from_slice(&bytes).context("The list of subtitles can't be read")
}

/// An answer's body, if it's no longer than `limit`. Errors leave out the
/// address, which can have a key in it.
async fn read(request: RequestBuilder, limit: usize) -> anyhow::Result<Vec<u8>> {
    let mut response = request.send().await.map_err(reqwest::Error::without_url)?;
    let status = response.status();
    match status.as_u16() {
        200..=299 => {}
        401 | 403 => bail!("Access was refused ({status})"),
        406 | 429 => bail!("No more downloads for now ({status})"),
        _ => bail!("The server answered {status}"),
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        ensure!(body.len() + chunk.len() <= limit, "The file is too large");
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests;

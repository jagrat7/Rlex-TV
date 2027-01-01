//! Which of a title's videos a file is: its season and episode, and the
//! Stremio id they make.

use serde::{Deserialize, Serialize};

use crate::addons::Meta;

use super::LocalFile;
use super::matching::normalize;

/// Where a file goes among its matched title's episodes, beyond what its own
/// name says.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Place {
    /// Whether the user chose the title.
    pub by_hand: bool,
    /// The season the user put it in.
    pub season: Option<u32>,
    /// The season and episode the title's catalog has it as, when the file is
    /// numbered another way (25 for season 2's first).
    pub episode: Option<(u32, u32)>,
    /// Whether the title was matched by the file's whole name, or only by the
    /// part before an arc's. `None` when neither was what matched it.
    pub whole_name: Option<bool>,
}

impl LocalFile {
    pub fn season(&self) -> Option<u32> {
        match self.place.episode {
            Some((season, _)) => Some(season),
            None => self.place.season.or(self.parsed.season),
        }
    }

    pub fn episode(&self) -> Option<u32> {
        match self.place.episode {
            Some((_, episode)) => Some(episode),
            None => self.parsed.episode,
        }
    }

    /// What kind of extra this is, when it isn't one of the title's own videos.
    /// `OVA 1` is one of them once the user says which film it is, or which
    /// season it's in. An opening without credits never is.
    pub fn extra(&self) -> Option<&str> {
        let extra = self.parsed.extra.as_deref()?;
        let chosen = match self.kind() {
            "movie" => self.place.by_hand,
            _ => self.place.season.is_some() && self.parsed.episode.is_some(),
        };
        (!chosen || is_creditless(extra)).then_some(extra)
    }

    /// The Stremio video id: `tt123` for a movie, `tt123:1:2` for an episode.
    /// Copies of the same video share it.
    pub fn video_id(&self) -> String {
        let title = self.meta_id();
        if let Some(extra) = self.extra() {
            return format!("{title}:0:{}", normalize(extra));
        }
        let matched = self.matched.as_ref().map(|m| m.kind.as_str());
        if matched == Some("movie") {
            return title;
        }
        // An arc title gives no reliable catalog season. Keep its episode
        // separate from season one and from other arcs starting at E1.
        if let (Some(episode), Some(arc)) = (self.episode(), self.arc()) {
            return format!("{title}:arc:{arc}:{episode}");
        }
        match (self.season(), self.episode()) {
            (season, Some(episode)) => format!("{title}:{}:{episode}", season.unwrap_or(1)),
            // Only its own name tells it from the show's other files.
            (season, None) if self.place.by_hand || (matched.is_some() && season.is_none()) => {
                format!("{title}:file:{}", normalize(&self.file_name()))
            }
            (Some(season), None) => format!("{title}:season:{season}"),
            (None, None) => title,
        }
    }

    /// `S1 E2`, for episodes.
    pub fn episode_label(&self) -> Option<String> {
        if let Some(extra) = self.extra() {
            return Some(extra.to_string());
        }
        let episode = self.episode()?;
        Some(match self.season() {
            Some(season) => format!("S{season} E{episode}"),
            None => format!("E{episode}"),
        })
    }

    /// The story arc an episode is numbered in, when no season is known.
    pub(super) fn arc(&self) -> Option<String> {
        if self.season().is_some() || self.parsed.episode.is_none() {
            return None;
        }
        if let Some(key) = &self.parsed.shared_arc {
            return Some(key.clone());
        }
        let own = match self.place.whole_name {
            // `Kaguya-sama - Love is War` is the show's name, not an arc of it.
            Some(true) => return None,
            Some(false) => self.parsed.own_name(),
            None => self.parsed.alt_title.as_ref()?,
        };
        let (_, arc) = own.split_once(" - ")?;
        let key: String = arc
            .chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .take(128)
            .collect();
        (!key.is_empty()).then_some(key)
    }

    /// Keep a placement already resolved by the owner, even if our catalog
    /// is incomplete. Only infer missing placements in the in-memory copy.
    pub(crate) fn align_shared(&mut self, catalog: &Catalog) {
        if self.place.episode.is_none() {
            self.line_up(catalog);
        }
    }

    /// Finds this file's episode in its title's `catalog`; `true` when that
    /// changed what it is.
    pub(crate) fn line_up(&mut self, catalog: &Catalog) -> bool {
        let before = self.place.episode.take();
        let own_episode = self.extra().is_none() && self.arc().is_none();
        if let (true, Some(episode)) = (own_episode, self.parsed.episode) {
            self.place.episode = catalog.find(self.season(), episode);
        }
        self.place.episode != before
    }
}

fn is_creditless(extra: &str) -> bool {
    let kind: String = extra.chars().take_while(|c| c.is_alphabetic()).collect();
    matches!(
        kind.to_lowercase().as_str(),
        "nc" | "ncop" | "nced" | "op" | "ed"
    )
}

/// How many episodes each season of a show has, from its first.
pub(crate) struct Catalog {
    seasons: Vec<(u32, Vec<u32>)>,
}

impl Catalog {
    pub fn new(meta: &Meta) -> Self {
        let numbers = |season| {
            let episodes = meta.episodes(season).into_iter();
            let mut numbers: Vec<u32> = episodes.filter_map(|v| v.episode_number()).collect();
            numbers.dedup();
            numbers
        };
        let seasons = meta.seasons().into_iter();
        Self {
            seasons: seasons.map(|season| (season, numbers(season))).collect(),
        }
    }

    fn has(&self, season: u32, episode: u32) -> bool {
        self.seasons
            .iter()
            .any(|(n, episodes)| *n == season && episodes.contains(&episode))
    }

    /// The season and episode of a file numbered from the show's first
    /// episode, on through its seasons. `None` when it's numbered as the
    /// catalog is, or isn't in it.
    fn find(&self, season: Option<u32>, episode: u32) -> Option<(u32, u32)> {
        if season == Some(0) || self.has(season.unwrap_or(1), episode) {
            return None;
        }
        let mut before = 0;
        for (n, episodes) in self.seasons.iter().filter(|(n, _)| *n > 0) {
            let number = episode.checked_sub(before)?;
            if season.is_none_or(|season| season == *n) && self.has(*n, number) {
                return Some((*n, number));
            }
            before += episodes.len() as u32;
        }
        None
    }
}

#[cfg(test)]
mod tests;

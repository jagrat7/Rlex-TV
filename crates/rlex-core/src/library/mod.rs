//! The local library: video files in the user's folders, named the way
//! release groups and Plex users name them, matched to Cinemeta titles.

mod context;
mod matching;
mod parse;
mod quality;
mod rules;
mod scan;
mod suggest;
#[cfg(test)]
mod tests;

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::sharing::Remote;

use matching::normalize;
pub use matching::{match_files, triage};
pub use parse::parse_name;
pub use rules::{MATCHES_FILE, MatchRule, apply_rules};
pub use scan::scan;
pub use suggest::{MatchSuggestion, suggest_matches};

pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mkv", "mp4", "m4v", "avi", "mov", "webm", "wmv", "ts", "m2ts", "mpg", "mpeg", "flv", "ogv",
];

/// What a file name says about its contents.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Parsed {
    pub title: String,
    pub year: Option<u16>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    /// Distinguishes NCOP, NCED and lettered variants with the same number.
    pub extra: Option<String>,
    /// The other name the file's context gives it (the file name when the
    /// title came from the show folder, or the other way round). Looked up
    /// when `title` finds nothing.
    pub alt_title: Option<String>,
    /// A trustworthy show-folder title with release evidence, used only as a
    /// fallback match clue.
    #[serde(default)]
    pub folder_hint: Option<String>,
    /// Derived on receipt before dropping the peer's alternate title.
    #[serde(skip)]
    pub(crate) shared_arc: Option<String>,
}

impl Parsed {
    /// The file-derived title before any show-folder replacement.
    pub fn own_name(&self) -> &str {
        self.alt_title.as_deref().unwrap_or(&self.title)
    }

    fn arc_key(&self) -> Option<String> {
        if self.season.is_some() || self.episode.is_none() {
            return None;
        }
        if let Some(key) = &self.shared_arc {
            return Some(key.clone());
        }
        let (_, arc) = self.alt_title.as_ref()?.split_once(" - ")?;
        let key: String = arc
            .chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .take(128)
            .collect();
        (!key.is_empty()).then_some(key)
    }

    pub fn kind(&self) -> &'static str {
        if self.season.is_some() || self.episode.is_some() {
            "series"
        } else {
            "movie"
        }
    }
}

/// How good a copy is, as far as its name says.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Quality {
    /// Vertical resolution: 2160, 1080, 720…; 0 when the name doesn't say.
    pub resolution: u16,
    pub source: Option<Source>,
    pub codec: Option<Codec>,
    pub hdr: bool,
}

/// Where a release came from, worst to best.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Source {
    Dvd,
    Hdtv,
    WebRip,
    WebDl,
    BluRay,
    Remux,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Codec {
    Xvid,
    H264,
    Hevc,
    Av1,
}

impl Quality {
    /// `1080p · BluRay · HEVC · HDR`; empty when the name says nothing.
    pub fn label(&self) -> String {
        let resolution = match self.resolution {
            0 => None,
            2160 => Some("4K".to_string()),
            r => Some(format!("{r}p")),
        };
        let source = self.source.map(|s| match s {
            Source::Dvd => "DVD",
            Source::Hdtv => "HDTV",
            Source::WebRip => "WEBRip",
            Source::WebDl => "WEB-DL",
            Source::BluRay => "BluRay",
            Source::Remux => "Remux",
        });
        let codec = self.codec.map(|c| match c {
            Codec::Xvid => "XviD",
            Codec::H264 => "H.264",
            Codec::Hevc => "HEVC",
            Codec::Av1 => "AV1",
        });
        let hdr = self.hdr.then_some("HDR");
        resolution
            .into_iter()
            .chain(
                [source, codec, hdr]
                    .into_iter()
                    .flatten()
                    .map(str::to_string),
            )
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// Fields this one lacks, taken from `other`.
    fn or(self, other: Quality) -> Quality {
        Quality {
            resolution: if self.resolution > 0 {
                self.resolution
            } else {
                other.resolution
            },
            source: self.source.or(other.source),
            codec: self.codec.or(other.codec),
            hdr: self.hdr || other.hdr,
        }
    }
}

/// The Cinemeta title a file belongs to.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Match {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub poster: Option<String>,
    pub background: Option<String>,
    pub year: Option<String>,
}

impl Match {
    /// Whether the id and kind look like Cinemeta's. They go into addresses.
    fn is_on_cinemeta(&self) -> bool {
        let digits = self.id.strip_prefix("tt").unwrap_or_default();
        (1..=12).contains(&digits.len())
            && digits.bytes().all(|b| b.is_ascii_digit())
            && matches!(self.kind.as_str(), "movie" | "series")
    }
}

/// Text from another computer without what could disguise it: control
/// characters, and those that turn the reading direction around.
pub fn plain(text: &str, most: usize) -> String {
    text.chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(most)
        .collect()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LocalFile {
    pub path: PathBuf,
    pub size: u64,
    /// Unix seconds.
    pub modified: u64,
    pub parsed: Parsed,
    #[serde(default)]
    pub quality: Quality,
    /// The files that are the same title by name share a cluster; see [`triage`].
    #[serde(default)]
    pub cluster: String,
    pub matched: Option<Match>,
    /// The other computer it's on, when it isn't on this one.
    #[serde(skip)]
    pub remote: Option<Arc<Remote>>,
}

impl LocalFile {
    /// `tt123` when matched, else `local:<cluster>`.
    pub fn meta_id(&self) -> String {
        match &self.matched {
            Some(m) => m.id.clone(),
            None if self.cluster.is_empty() => format!("local:file:{}", self.path.display()),
            None => format!("local:{}", self.cluster),
        }
    }

    /// The Stremio video id: `tt123` for a movie, `tt123:1:2` for an episode.
    /// Copies of the same video share it.
    pub fn video_id(&self) -> String {
        if let Some(extra) = &self.parsed.extra {
            return format!("{}:0:{}", self.meta_id(), normalize(extra));
        }
        // An arc title gives no reliable catalog season. Keep its episode
        // separate from season one and from other arcs starting at E1.
        if let (Some(episode), Some(arc)) = (self.parsed.episode, self.parsed.arc_key()) {
            return format!("{}:arc:{arc}:{episode}", self.meta_id());
        }
        match self.parsed.episode {
            Some(episode) => format!(
                "{}:{}:{episode}",
                self.meta_id(),
                self.parsed.season.unwrap_or(1)
            ),
            None => match self.parsed.season {
                Some(season) => format!("{}:season:{season}", self.meta_id()),
                None => self.meta_id(),
            },
        }
    }

    pub fn file_name(&self) -> String {
        self.folder_and_name().1
    }

    /// Another computer's path may use Windows' separators on Linux, or the
    /// other way round.
    pub fn folder_and_name(&self) -> (String, String) {
        let path = self.path.to_string_lossy();
        let split = match &self.remote {
            Some(_) => path.rfind(['/', '\\']),
            None => path.rfind(std::path::is_separator),
        };
        match split {
            Some(at) => (path[..at].to_string(), path[at + 1..].to_string()),
            None => (String::new(), path.into_owned()),
        }
    }

    /// What the player opens: the path, or the address of a file on another
    /// computer.
    pub fn target(&self) -> String {
        let path = self.path.to_string_lossy();
        match &self.remote {
            Some(r) => format!(
                "http://{}/file?path={}",
                r.address,
                urlencoding::encode(&path)
            ),
            None => path.into_owned(),
        }
    }

    /// `S1 E2`, for episodes.
    pub fn episode_label(&self) -> Option<String> {
        if let Some(extra) = &self.parsed.extra {
            return Some(extra.clone());
        }
        let episode = self.parsed.episode?;
        Some(match self.parsed.season {
            Some(season) => format!("S{season} E{episode}"),
            None => format!("E{episode}"),
        })
    }

    /// What another computer said about a file, less what it has no business
    /// saying: `None` unless it's a video, and artwork comes from where
    /// Cinemeta keeps it, never from an address that computer gives.
    pub fn distrusted(mut self) -> Option<Self> {
        let path = self.path.to_str()?;
        if !is_video(&self.path) || path.len() > 4096 || path != plain(path, usize::MAX) {
            return None;
        }
        // A date to come would keep it on top of what's new.
        self.modified = self.modified.min(crate::store::now());
        self.cluster = plain(&self.cluster, 200);
        self.parsed.title = plain(&self.parsed.title, 200);
        self.parsed.shared_arc = self.parsed.arc_key();
        self.parsed.alt_title = None;
        self.parsed.extra = self.parsed.extra.map(|label| plain(&label, 32));
        self.matched = self.matched.filter(Match::is_on_cinemeta).map(|m| {
            let art = |kind| Some(format!("https://images.metahub.space/{kind}/{}/img", m.id));
            Match {
                name: plain(&m.name, 200),
                poster: art("poster/small"),
                background: art("background/medium"),
                year: m.year.as_deref().map(|year| plain(year, 12)),
                id: m.id,
                kind: m.kind,
            }
        });
        Some(self)
    }

    /// Orders copies of the same video: resolution, then source, then this
    /// computer's own, then size.
    fn rank(&self) -> (u16, Option<Source>, bool, u64) {
        (
            self.quality.resolution,
            self.quality.source,
            self.remote.is_none(),
            self.size,
        )
    }
}

/// Sorts copies of a video best first.
fn best_first(files: &mut [LocalFile]) {
    files.sort_by_key(|f| Reverse(f.rank()));
}

/// A title in the library with all the files that belong to it, from
/// however many folders.
#[derive(Clone, Debug)]
pub struct LibraryTitle {
    /// The matched id, or `local:<cluster>`.
    pub meta_id: String,
    pub kind: String,
    pub name: String,
    pub poster: Option<String>,
    pub year: Option<String>,
    /// In episode order; copies of one video best first.
    pub files: Vec<LocalFile>,
    /// Newest file's modification time.
    pub added: u64,
}

/// One movie or episode on disk, with every copy of it.
#[derive(Clone, Debug)]
pub struct LocalVideo {
    pub video_id: String,
    pub season: Option<u32>,
    /// Best first. The rest are other sources for the same video.
    pub versions: Vec<LocalFile>,
}

impl LibraryTitle {
    /// The title's movie or episodes, in order, each with its copies.
    pub fn videos(&self) -> Vec<LocalVideo> {
        let mut videos: Vec<LocalVideo> = Vec::new();
        for file in &self.files {
            let video_id = file.video_id();
            match videos.iter_mut().find(|v| v.video_id == video_id) {
                Some(video) => video.versions.push(file.clone()),
                None => videos.push(LocalVideo {
                    video_id,
                    season: file.parsed.season,
                    versions: vec![file.clone()],
                }),
            }
        }
        videos
    }
}

pub const MATCHER_VERSION: u32 = 2;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Library {
    pub files: Vec<LocalFile>,
    /// Files on the user's other computers, listed with this one's.
    #[serde(skip)]
    pub shared: Vec<LocalFile>,
    /// Resolution keys Cinemeta had no answer for, so rescans don't keep asking.
    pub misses: HashSet<String>,
    /// Automatic-matcher behavior version. Missing in old files means 0.
    #[serde(default)]
    pub matcher: u32,
    /// Manual rules are kept in matches.json, never in the library file served
    /// raw to LAN peers. They ride along in memory so scans can apply them.
    #[serde(skip)]
    pub rules: Vec<MatchRule>,
}

impl Default for Library {
    fn default() -> Self {
        Self {
            files: Vec::new(),
            shared: Vec::new(),
            misses: HashSet::new(),
            matcher: MATCHER_VERSION,
            rules: Vec::new(),
        }
    }
}

impl Library {
    pub const FILE: &str = "library.json";

    /// Old automatic answers were made by cluster alone. Drop them once so a
    /// spin-off doesn't inherit the main show's match; manual rules are kept.
    pub fn upgrade_matcher(&mut self) {
        if self.matcher < MATCHER_VERSION {
            self.misses.clear();
            for file in &mut self.files {
                file.matched = None;
            }
            self.matcher = MATCHER_VERSION;
        }
    }

    /// A formerly unmatched video can gain a new local key during scanning,
    /// then an IMDb key during lookup. Move its progress only when all surviving
    /// copies agree on the destination and that destination has no history.
    pub fn carry_progress(&self, previous: &Library, watch: &mut crate::watch::WatchState) -> bool {
        if watch.entries.is_empty() {
            return false;
        }
        let old: HashMap<_, _> = previous
            .files
            .iter()
            .filter(|f| f.matched.is_none())
            .map(|f| ((&f.path, f.size), f.video_id()))
            .collect();
        let mut moves: HashMap<&str, Option<&LocalFile>> = HashMap::new();
        for file in &self.files {
            let Some(id) = old.get(&(&file.path, file.size)) else {
                continue;
            };
            if watch.get(id).is_none() {
                continue;
            }
            moves
                .entry(id)
                .and_modify(|dest| {
                    if dest.is_some_and(|f| f.video_id() != file.video_id()) {
                        *dest = None;
                    }
                })
                .or_insert(Some(file));
        }
        let mut changed = false;
        for (id, dest) in moves {
            let Some(file) = dest else { continue };
            let next = file.video_id();
            if watch.get(&next).is_some() {
                continue;
            }
            let Some(mut entry) = watch.entries.remove(id) else {
                continue;
            };
            entry.meta_id = file.meta_id();
            entry.video_id = next.clone();
            entry.kind = file.parsed.kind().into();
            entry.episode_label = file.episode_label();
            entry.name = file
                .matched
                .as_ref()
                .map_or(&file.parsed.title, |m| &m.name)
                .clone();
            entry.poster = file.matched.as_ref().and_then(|m| m.poster.clone());
            watch.entries.insert(next, entry);
            changed = true;
        }
        changed
    }

    /// Titles sorted by name. Files group by their match, so a show spread
    /// over several folders and naming styles is one title; unmatched files
    /// group by cluster.
    pub fn titles(&self) -> Vec<LibraryTitle> {
        let mut titles: HashMap<String, LibraryTitle> = HashMap::new();
        for file in self.files.iter().chain(&self.shared) {
            let title = titles
                .entry(file.meta_id())
                .or_insert_with(|| LibraryTitle {
                    meta_id: file.meta_id(),
                    kind: file
                        .matched
                        .as_ref()
                        .map_or(file.parsed.kind().to_string(), |m| m.kind.clone()),
                    name: file.matched.as_ref().map_or_else(
                        || {
                            Some(file.parsed.title.clone())
                                .filter(|t| !t.is_empty())
                                .unwrap_or_else(|| file.file_name())
                        },
                        |m| m.name.clone(),
                    ),
                    poster: file.matched.as_ref().and_then(|m| m.poster.clone()),
                    year: file.matched.as_ref().and_then(|m| m.year.clone()),
                    files: Vec::new(),
                    added: 0,
                });
            if title.year.is_none() {
                title.year = file.parsed.year.map(|y| y.to_string());
            }
            title.added = title.added.max(file.modified);
            title.files.push(file.clone());
        }
        let mut titles: Vec<LibraryTitle> = titles.into_values().collect();
        for title in &mut titles {
            best_first(&mut title.files);
            // Stable, so copies stay best first within each episode.
            title
                .files
                .sort_by_key(|f| (f.parsed.season.unwrap_or(1), f.parsed.episode));
        }
        titles.sort_by_key(|t| t.name.to_lowercase());
        titles
    }

    pub fn title(&self, meta_id: &str) -> Option<LibraryTitle> {
        self.titles().into_iter().find(|t| t.meta_id == meta_id)
    }

    pub fn recently_added(&self, limit: usize) -> Vec<LibraryTitle> {
        let mut titles = self.titles();
        titles.sort_by_key(|t| Reverse(t.added));
        titles.truncate(limit);
        titles
    }

    /// Files for a title, or for one of its videos when `video_id` is given;
    /// copies of a video best first.
    pub fn files_for(&self, meta_id: &str, video_id: Option<&str>) -> Vec<LocalFile> {
        let mut files: Vec<LocalFile> = self
            .files
            .iter()
            .chain(&self.shared)
            .filter(|f| match video_id {
                Some(video_id) => f.video_id() == video_id,
                None => f.meta_id() == meta_id && f.parsed.extra.is_none(),
            })
            .cloned()
            .collect();
        best_first(&mut files);
        files
    }
}

/// Whether a folder's name only says which season is in it.
pub(crate) fn is_season_folder(folder: &Path) -> bool {
    parse::season_of_folder(&parse::name_of(Some(folder))).is_some()
}

pub fn is_video(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| VIDEO_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

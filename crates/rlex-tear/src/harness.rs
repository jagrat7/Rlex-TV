//! Headless Rlex desktop harness driving the real Rune UI, real `rlex-core`
//! services, and a real throwaway SQLite WAL (`rlex.db`) profile per trial.

use std::path::{Path, PathBuf};

use rlex_core::addons::Meta;
use rlex_core::library::{Library, Match, scan};
use rlex_core::store::Store;
use rlex_desktop::app::{Action, App, DetailTarget, Page, headless_runtime, play};
use rlex_desktop::detail::Info;
use rlex_desktop::detail::match_dialog::{MatchChoice, MatchDialog};
use rune::{Key, KeyEvent, Mods, Runtime};
use serde::{Deserialize, Serialize};
use tear_host::Failure;
use tempfile::TempDir;

use crate::snapshot::{RlexSnapshot, capture_snapshot};

pub const DURATION_SECS: f64 = 1000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum MediaFile {
    Film,
    Show,
}

impl MediaFile {
    pub const ALL: [Self; 2] = [Self::Film, Self::Show];

    pub fn rel_path(self) -> &'static str {
        match self {
            Self::Film => "Dune (2021).mkv",
            Self::Show => "Dark/Dark S01E01.mkv",
        }
    }

    pub fn path_in(self, media_dir: &Path) -> PathBuf {
        match self {
            Self::Film => media_dir.join("Dune (2021).mkv"),
            Self::Show => media_dir.join("Dark").join("Dark S01E01.mkv"),
        }
    }

    pub fn match_choice(self, target: MatchTarget) -> MatchChoice {
        match (self, target) {
            (_, MatchTarget::Unmatched) => MatchChoice::Unmatched,
            (Self::Film, MatchTarget::Primary) => MatchChoice::Title(
                Match {
                    id: "tt1160419".into(),
                    kind: "movie".into(),
                    name: "Dune".into(),
                    poster: None,
                    background: None,
                    year: Some("2021".into()),
                },
                None,
            ),
            (Self::Film, MatchTarget::Alternate) => MatchChoice::Title(
                Match {
                    id: "tt0087182".into(),
                    kind: "movie".into(),
                    name: "Dune (1984)".into(),
                    poster: None,
                    background: None,
                    year: Some("1984".into()),
                },
                None,
            ),
            (Self::Show, MatchTarget::Primary) => MatchChoice::Title(
                Match {
                    id: "tt5753856".into(),
                    kind: "series".into(),
                    name: "Dark".into(),
                    poster: None,
                    background: None,
                    year: Some("2017".into()),
                },
                None,
            ),
            (Self::Show, MatchTarget::Alternate) => MatchChoice::Title(
                Match {
                    id: "tt4159076".into(),
                    kind: "series".into(),
                    name: "Dark Matter".into(),
                    poster: None,
                    background: None,
                    year: Some("2015".into()),
                },
                None,
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MatchTarget {
    Primary,
    Alternate,
    Unmatched,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum QuickPlayKind {
    Movies,
    Shows,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RlexAction {
    WatchProgress {
        file: MediaFile,
        position_secs: u32,
    },
    FixMatch {
        file: MediaFile,
        target: MatchTarget,
    },
    ToggleQuickPlay {
        kind: QuickPlayKind,
    },
    Restart,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionReply {
    pub action: RlexAction,
    pub active_video_id: Option<String>,
    pub active_meta_id: Option<String>,
    pub position_secs: Option<u64>,
    pub watched: Option<bool>,
    pub quick_play_movies: bool,
    pub quick_play_shows: bool,
}

/// Offline catalog metadata corresponding to the deterministic match candidates,
/// so matched detail sheets render real Play/Resume buttons without network I/O.
pub fn fixture_meta(meta_id: &str) -> Option<Meta> {
    let value = match meta_id {
        "tt1160419" => serde_json::json!({
            "id": "tt1160419",
            "type": "movie",
            "name": "Dune",
            "releaseInfo": "2021"
        }),
        "tt0087182" => serde_json::json!({
            "id": "tt0087182",
            "type": "movie",
            "name": "Dune (1984)",
            "releaseInfo": "1984"
        }),
        "tt5753856" => serde_json::json!({
            "id": "tt5753856",
            "type": "series",
            "name": "Dark",
            "releaseInfo": "2017",
            "videos": [
                {"id": "tt5753856:1:1", "season": 1, "episode": 1, "title": "Secrets"}
            ]
        }),
        "tt4159076" => serde_json::json!({
            "id": "tt4159076",
            "type": "series",
            "name": "Dark Matter",
            "releaseInfo": "2015",
            "videos": [
                {"id": "tt4159076:1:1", "season": 1, "episode": 1, "title": "Episode One"}
            ]
        }),
        _ => return None,
    };
    serde_json::from_value(value).ok()
}

pub struct RlexHarness {
    profile_dir: PathBuf,
    media_dir: PathBuf,
    rt: Option<Runtime<App>>,
    last_snapshot: RlexSnapshot,
    pre_restart_snapshot: Option<RlexSnapshot>,
    _root: TempDir,
}

impl RlexHarness {
    pub fn open() -> Result<Self, Failure> {
        let root = tempfile::tempdir()
            .map_err(|err| Failure::assert("tempdir", format!("create temp trial dir: {err}")))?;
        let profile_dir = root.path().join("profile");
        let media_dir = root.path().join("media");
        std::fs::create_dir_all(&profile_dir)
            .map_err(|err| Failure::assert("profile-dir", format!("create profile dir: {err}")))?;
        for file in MediaFile::ALL {
            let path = file.path_in(&media_dir);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|err| {
                    Failure::assert("media-dir", format!("create media dir: {err}"))
                })?;
            }
            std::fs::write(&path, b"stub-video-bytes")
                .map_err(|err| Failure::assert("media-file", format!("write stub file: {err}")))?;
        }

        let mut rt = headless_runtime(Store::new(profile_dir.clone()));
        rt.state
            .prefs
            .add_folder(media_dir.clone())
            .map_err(|err| Failure::assert("add-folder", format!("add library folder: {err:#}")))?;
        let scanned_files = scan(std::slice::from_ref(&media_dir), &Library::default());
        let scanned = Library {
            files: scanned_files,
            ..Library::default()
        };
        let state = &mut rt.state;
        state.collection.finish_scan(&mut state.history, scanned);
        settle(&mut rt);

        let last_snapshot = capture_snapshot(&mut rt, &profile_dir, &media_dir);
        Ok(Self {
            _root: root,
            profile_dir,
            media_dir,
            rt: Some(rt),
            last_snapshot,
            pre_restart_snapshot: None,
        })
    }

    pub fn snapshot(&self) -> &RlexSnapshot {
        &self.last_snapshot
    }

    pub fn pre_restart_snapshot(&self) -> Option<&RlexSnapshot> {
        self.pre_restart_snapshot.as_ref()
    }

    pub fn apply(&mut self, action: RlexAction) -> Result<ActionReply, Failure> {
        self.pre_restart_snapshot = None;
        let reply = match action {
            RlexAction::WatchProgress {
                file,
                position_secs,
            } => self.watch_progress(file, position_secs)?,
            RlexAction::FixMatch { file, target } => self.fix_match(file, target)?,
            RlexAction::ToggleQuickPlay { kind } => self.toggle_quick_play(kind)?,
            RlexAction::Restart => self.restart()?,
        };
        let rt = self
            .rt
            .as_mut()
            .ok_or_else(|| Failure::assert("runtime-live", "runtime missing after action"))?;
        self.last_snapshot = capture_snapshot(rt, &self.profile_dir, &self.media_dir);
        Ok(reply)
    }

    fn watch_progress(
        &mut self,
        file: MediaFile,
        position_secs: u32,
    ) -> Result<ActionReply, Failure> {
        let abs_path = file.path_in(&self.media_dir);
        let rt = self.rt_mut()?;
        let (item, meta_id, video_id) = {
            let library = rt.state.collection.library();
            let local_file = library
                .files
                .iter()
                .find(|f| f.path == abs_path)
                .ok_or_else(|| {
                    Failure::assert(
                        "file-present",
                        format!("file {} missing from library", file.rel_path()),
                    )
                })?;
            let meta_id = local_file.meta_id();
            let title = library.title(&meta_id).ok_or_else(|| {
                Failure::assert("title-present", format!("title {meta_id} missing"))
            })?;
            let target = DetailTarget::from_title(&title);
            let local_video = title
                .videos()
                .into_iter()
                .find(|v| v.versions.iter().any(|f| f.path == abs_path))
                .ok_or_else(|| {
                    Failure::assert("video-present", format!("video for {meta_id} missing"))
                })?;
            let item = play::local_item(&target, &local_video);
            let video_id = item.video_id.clone();
            (item, meta_id, video_id)
        };

        rt.update(move |s, _| {
            s.history
                .record(&item, f64::from(position_secs), DURATION_SECS);
        });
        settle(rt);

        let entry = rt.state.history.watch().get(&video_id).cloned();
        Ok(ActionReply {
            action: RlexAction::WatchProgress {
                file,
                position_secs,
            },
            active_video_id: Some(video_id),
            active_meta_id: Some(meta_id),
            position_secs: entry.as_ref().map(|e| e.position.round() as u64),
            watched: entry.as_ref().map(|e| e.watched),
            quick_play_movies: rt.state.prefs.settings().quick_play_movies,
            quick_play_shows: rt.state.prefs.settings().quick_play_shows,
        })
    }

    fn fix_match(&mut self, file: MediaFile, target: MatchTarget) -> Result<ActionReply, Failure> {
        let abs_path = file.path_in(&self.media_dir);
        let rt = self.rt_mut()?;
        rt.update(|s, tx| s.act(Action::Go(Page::Library), tx));
        settle(rt);

        let current_title = rt
            .state
            .collection
            .library()
            .files
            .iter()
            .find(|f| f.path == abs_path)
            .and_then(|f| rt.state.collection.library_title(&f.meta_id()))
            .ok_or_else(|| {
                Failure::assert(
                    "library-title-before-fix",
                    format!("missing library title for {}", file.rel_path()),
                )
            })?;

        let detail_target = DetailTarget::from_title(&current_title);
        let meta = fixture_meta(&current_title.meta_id);
        let is_matched = !detail_target.is_local();
        let is_series = detail_target.kind == "series";
        rt.update(move |s, tx| {
            s.act(Action::Open(detail_target), tx);
            if let (Some(d), Some(meta)) = (s.nav.details.last_mut(), meta) {
                if meta.kind == "series" {
                    d.season = Some(1);
                }
                d.info = Info::Ready(Box::new(meta));
            }
        });
        settle(rt);

        // Matched titles reveal "Fix match" under "Sources" (movies) or "On disk" (series).
        if is_matched {
            press(rt, if is_series { "on-disk" } else { "sources" });
        }
        press(rt, "match");

        let sheet_id = rt
            .state
            .nav
            .details
            .last()
            .ok_or_else(|| Failure::assert("sheet-open", "detail sheet closed unexpectedly"))?
            .id;
        let dialog_open = rt
            .state
            .nav
            .details
            .last()
            .is_some_and(|d| matches!(d.match_dialog, MatchDialog::Open(_)));
        if !dialog_open {
            return Err(Failure::assert(
                "match-dialog-open",
                "clicking the Fix/Find match button did not open MatchDialog",
            ));
        }

        let choice = file.match_choice(target);
        rt.update(move |s, _| s.apply_local_match(sheet_id, choice));
        settle(rt);

        // Dismiss the detail sheet through the real Escape shortcut.
        key(rt, Key::Escape);

        let updated_file = rt
            .state
            .collection
            .library()
            .files
            .iter()
            .find(|f| f.path == abs_path)
            .cloned()
            .ok_or_else(|| {
                Failure::assert(
                    "file-after-fix",
                    format!("file {} disappeared after Fix Match", file.rel_path()),
                )
            })?;
        let video_id = updated_file.video_id();
        let meta_id = updated_file.meta_id();
        let entry = rt.state.history.watch().get(&video_id).cloned();

        Ok(ActionReply {
            action: RlexAction::FixMatch { file, target },
            active_video_id: Some(video_id),
            active_meta_id: Some(meta_id),
            position_secs: entry.as_ref().map(|e| e.position.round() as u64),
            watched: entry.as_ref().map(|e| e.watched),
            quick_play_movies: rt.state.prefs.settings().quick_play_movies,
            quick_play_shows: rt.state.prefs.settings().quick_play_shows,
        })
    }

    fn toggle_quick_play(&mut self, kind: QuickPlayKind) -> Result<ActionReply, Failure> {
        let rt = self.rt_mut()?;
        rt.update(|s, tx| s.act(Action::Go(Page::Settings), tx));
        settle(rt);
        press(rt, "settings-tab-Playback");
        let switch_key = match kind {
            QuickPlayKind::Movies => "Movies/switch",
            QuickPlayKind::Shows => "TV shows/switch",
        };
        press(rt, switch_key);

        Ok(ActionReply {
            action: RlexAction::ToggleQuickPlay { kind },
            active_video_id: None,
            active_meta_id: None,
            position_secs: None,
            watched: None,
            quick_play_movies: rt.state.prefs.settings().quick_play_movies,
            quick_play_shows: rt.state.prefs.settings().quick_play_shows,
        })
    }

    fn restart(&mut self) -> Result<ActionReply, Failure> {
        self.pre_restart_snapshot = Some(self.last_snapshot.clone());
        // Drop the entire Runtime<App>, services, and SQLite connection before rebooting.
        self.rt = None;
        let mut rt = headless_runtime(Store::new(self.profile_dir.clone()));
        settle(&mut rt);
        let reply = ActionReply {
            action: RlexAction::Restart,
            active_video_id: None,
            active_meta_id: None,
            position_secs: None,
            watched: None,
            quick_play_movies: rt.state.prefs.settings().quick_play_movies,
            quick_play_shows: rt.state.prefs.settings().quick_play_shows,
        };
        self.rt = Some(rt);
        Ok(reply)
    }

    fn rt_mut(&mut self) -> Result<&mut Runtime<App>, Failure> {
        self.rt
            .as_mut()
            .ok_or_else(|| Failure::assert("runtime-missing", "desktop runtime is not booted"))
    }
}

pub fn settle(rt: &mut Runtime<App>) {
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

pub fn press(rt: &mut Runtime<App>, key_path: &str) {
    if let Some((x, y)) = rt.find(key_path) {
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(rt);
    }
}

pub fn key(rt: &mut Runtime<App>, k: Key) {
    rt.key(KeyEvent {
        key: k,
        mods: Mods::default(),
    });
    settle(rt);
}

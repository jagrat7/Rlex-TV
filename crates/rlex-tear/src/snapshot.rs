//! Deterministic snapshots read from the rendered Rune UI, in-memory services,
//! and persisted SQLite WAL (`rlex.db`) + `settings.json` on disk.

use std::collections::BTreeMap;
use std::path::Path;

use rlex_core::store::{Settings, Store};
use rlex_desktop::app::{Action, App, DetailTarget, Page};
use rlex_desktop::detail::Info;
use rune::Runtime;
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;

use crate::harness::{MediaFile, fixture_meta, press, settle};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WatchSummary {
    pub video_id: String,
    pub meta_id: String,
    pub name: String,
    pub position_secs: u64,
    pub duration_secs: u64,
    pub watched: bool,
    pub resumable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LibraryFileSummary {
    pub rel_path: String,
    pub meta_id: String,
    pub video_id: String,
    pub name: String,
    pub matched_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DetailResumeSummary {
    pub file: MediaFile,
    pub meta_id: String,
    pub play_button: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct QuickPlaySummary {
    pub movies: bool,
    pub shows: bool,
}

/// Persisted snapshot read directly from `rlex.db` and `settings.json` on disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DiskSnapshot {
    pub db_exists: bool,
    pub library_files: Vec<LibraryFileSummary>,
    pub watch_entries: Vec<WatchSummary>,
    pub continue_watching_names: Vec<String>,
    pub quick_play: QuickPlaySummary,
}

/// Rendered Rune UI snapshot extracted from the live `Runtime<App>` element tree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct UiSnapshot {
    pub library_card_names: Vec<String>,
    pub continue_watching_names: Vec<String>,
    pub quick_play_switches: QuickPlaySummary,
    pub detail_play_buttons: Vec<DetailResumeSummary>,
}

/// Full cross-layer snapshot exposed by `Host::observe` and checked in `Test::check`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RlexSnapshot {
    pub ui: UiSnapshot,
    pub mem_library_names: Vec<String>,
    pub mem_library_files: Vec<LibraryFileSummary>,
    pub mem_watch_entries: Vec<WatchSummary>,
    pub mem_continue_watching_names: Vec<String>,
    pub mem_quick_play: QuickPlaySummary,
    pub disk: DiskSnapshot,
}

pub fn capture_snapshot(
    rt: &mut Runtime<App>,
    profile_dir: &Path,
    media_dir: &Path,
) -> RlexSnapshot {
    let mem_library_files =
        summarize_library_files(rt.state.collection.library().files.as_slice(), media_dir);
    let mut mem_library_names: Vec<String> = rt
        .state
        .collection
        .library()
        .titles()
        .into_iter()
        .map(|t| t.name)
        .collect();
    mem_library_names.sort();

    let mut mem_watch_entries: Vec<WatchSummary> = rt
        .state
        .history
        .watch()
        .entries
        .values()
        .map(summarize_watch)
        .collect();
    mem_watch_entries.sort_by(|a, b| a.video_id.cmp(&b.video_id));

    let mut mem_continue_watching_names: Vec<String> = rt
        .state
        .history
        .watch()
        .continue_watching()
        .into_iter()
        .map(|e| e.name)
        .collect();
    mem_continue_watching_names.sort();

    let mem_quick_play = QuickPlaySummary {
        movies: rt.state.prefs.settings().quick_play_movies,
        shows: rt.state.prefs.settings().quick_play_shows,
    };

    let ui = capture_ui_snapshot(rt, media_dir);
    let disk = capture_disk_snapshot(profile_dir, media_dir);

    RlexSnapshot {
        ui,
        mem_library_names,
        mem_library_files,
        mem_watch_entries,
        mem_continue_watching_names,
        mem_quick_play,
        disk,
    }
}

fn capture_ui_snapshot(rt: &mut Runtime<App>, media_dir: &Path) -> UiSnapshot {
    // 1. Home page: read Continue watching shelf cards from the rendered Rune tree.
    rt.update(|s, tx| s.act(Action::Go(Page::Home), tx));
    settle(rt);
    let mut continue_watching_names = collect_card_labels(rt, "home-continue/scroll/#0/");
    continue_watching_names.sort();

    // 2. My Library page: read every rendered title card from the virtual grid.
    rt.update(|s, tx| s.act(Action::Go(Page::Library), tx));
    settle(rt);
    let mut library_card_names = collect_library_card_labels(rt);
    library_card_names.sort();

    // 3. Detail sheets: open each physical file's current title and inspect its hero Play/Resume label.
    let mut detail_play_buttons = Vec::new();
    for file in MediaFile::ALL {
        let abs_path = file.path_in(media_dir);
        let maybe_title = rt
            .state
            .collection
            .library()
            .files
            .iter()
            .find(|f| f.path == abs_path)
            .and_then(|f| rt.state.collection.library_title(&f.meta_id()));
        if let Some(title) = maybe_title {
            let meta_id = title.meta_id.clone();
            let target = DetailTarget::from_title(&title);
            let meta = fixture_meta(&meta_id);
            rt.update(move |s, tx| {
                s.act(Action::Open(target), tx);
                if let (Some(d), Some(meta)) = (s.nav.details.last_mut(), meta) {
                    if meta.kind == "series" {
                        d.season = Some(1);
                    }
                    d.info = Info::Ready(Box::new(meta));
                }
            });
            settle(rt);
            let play_button = find_detail_play_label(rt).unwrap_or_default();
            rt.update(|s, _| s.nav.details.clear());
            settle(rt);
            detail_play_buttons.push(DetailResumeSummary {
                file,
                meta_id,
                play_button,
            });
        }
    }

    // 4. Settings -> Playback: read the real Switch checked states from the Rune element tree.
    rt.update(|s, tx| s.act(Action::Go(Page::Settings), tx));
    settle(rt);
    press(rt, "settings-tab-Playback");
    let tree = rt.accessibility_json();
    let quick_play_switches = QuickPlaySummary {
        movies: switch_checked(&tree, "Movies").unwrap_or(false),
        shows: switch_checked(&tree, "TV shows").unwrap_or(false),
    };

    // Leave the runtime resting on Home.
    rt.update(|s, tx| s.act(Action::Go(Page::Home), tx));
    settle(rt);

    UiSnapshot {
        library_card_names,
        continue_watching_names,
        quick_play_switches,
        detail_play_buttons,
    }
}

fn collect_card_labels(rt: &Runtime<App>, prefix: &str) -> Vec<String> {
    let mut names = Vec::new();
    for el in rt.elements() {
        if !el.exiting
            && el.role == "button"
            && let Some(rest) = el.path.split(prefix).nth(1)
            && !rest.contains('/')
            && let Some(label) = &el.label
        {
            names.push(label.clone());
        }
    }
    names
}

fn collect_library_card_labels(rt: &Runtime<App>) -> Vec<String> {
    let mut names = Vec::new();
    for el in rt.elements() {
        if !el.exiting
            && el.role == "button"
            && el.path.contains("library-lines/")
            && el
                .key
                .as_deref()
                .is_some_and(|k| k.chars().all(|c| c.is_ascii_digit()))
            && let Some(label) = &el.label
        {
            names.push(label.clone());
        }
    }
    names
}

fn find_detail_play_label(rt: &Runtime<App>) -> Option<String> {
    let elements = rt.elements();
    let play_prefix = elements
        .iter()
        .find(|el| {
            !el.exiting && el.key.as_deref() == Some("play") && el.path.contains("/actions/play")
        })?
        .path
        .clone();
    elements
        .iter()
        .find(|el| !el.exiting && el.path.starts_with(&play_prefix) && el.text.is_some())
        .and_then(|el| el.text.clone())
}

fn switch_checked(tree: &serde_json::Value, name: &str) -> Option<bool> {
    let node = find_a11y_switch(tree, name)?;
    let states = node.get("states")?.as_array()?;
    Some(states.iter().any(|s| s.as_str() == Some("checked")))
}

fn find_a11y_switch<'a>(node: &'a serde_json::Value, name: &str) -> Option<&'a serde_json::Value> {
    if node.get("role").and_then(|v| v.as_str()) == Some("switch")
        && node.get("name").and_then(|v| v.as_str()) == Some(name)
    {
        return Some(node);
    }
    node.get("children")?
        .as_array()?
        .iter()
        .find_map(|child| find_a11y_switch(child, name))
}

fn capture_disk_snapshot(profile_dir: &Path, media_dir: &Path) -> DiskSnapshot {
    let db_path = profile_dir.join(Store::DB_FILE);
    let db_exists = db_path.is_file();

    let mut library_files = Vec::new();
    let mut watch_entries = Vec::new();
    let mut continue_watching_names = Vec::new();

    if db_exists
        && let Ok(conn) = Connection::open_with_flags(
            &db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
    {
        if let Ok(mut stmt) = conn.prepare(
            "SELECT path, cluster, matched_id, matched_kind, matched_name, parsed_json, place_json
             FROM library_files
             ORDER BY path ASC",
        ) && let Ok(rows) = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
            ))
        }) {
            for row in rows.flatten() {
                let (
                    path_str,
                    cluster,
                    matched_id,
                    matched_kind,
                    matched_name,
                    parsed_json,
                    place_json,
                ) = row;
                let parsed: rlex_core::library::Parsed =
                    serde_json::from_str(&parsed_json).unwrap_or_default();
                let place: rlex_core::library::Place =
                    serde_json::from_str(&place_json).unwrap_or_default();
                let matched = match (matched_id.clone(), matched_kind, matched_name.clone()) {
                    (Some(id), Some(kind), Some(name)) => Some(rlex_core::library::Match {
                        id,
                        kind,
                        name,
                        poster: None,
                        background: None,
                        year: None,
                    }),
                    _ => None,
                };
                let local = rlex_core::library::LocalFile {
                    path: std::path::PathBuf::from(&path_str),
                    size: 0,
                    modified: 0,
                    parsed,
                    quality: Default::default(),
                    cluster,
                    matched,
                    place,
                    remote: None,
                };
                let meta_id = local.meta_id();
                let video_id = local.video_id();
                let name = matched_name.unwrap_or_else(|| local.parsed.title.clone());
                let rel_path = relative_key(Path::new(&path_str), media_dir);
                library_files.push(LibraryFileSummary {
                    rel_path,
                    meta_id,
                    video_id,
                    name,
                    matched_id,
                });
            }
        }

        if let Ok(mut stmt) = conn.prepare(
            "SELECT video_id, meta_id, name, position, duration, watched, updated
             FROM watch_entries
             ORDER BY video_id ASC",
        ) && let Ok(rows) = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, f64>(3)?,
                row.get::<_, f64>(4)?,
                row.get::<_, i64>(5)? != 0,
                row.get::<_, i64>(6)?,
            ))
        }) {
            let mut latest_by_meta: BTreeMap<String, (i64, bool, String)> = BTreeMap::new();
            for row in rows.flatten() {
                let (video_id, meta_id, name, position, duration, watched, updated) = row;
                let resumable =
                    !watched && position > 30.0 && (duration <= 0.0 || position < duration - 30.0);
                watch_entries.push(WatchSummary {
                    video_id,
                    meta_id: meta_id.clone(),
                    name: name.clone(),
                    position_secs: position.round().max(0.0) as u64,
                    duration_secs: duration.round().max(0.0) as u64,
                    watched,
                    resumable,
                });
                let replace = latest_by_meta
                    .get(&meta_id)
                    .is_none_or(|(seen, _, _)| updated > *seen);
                if replace {
                    latest_by_meta.insert(meta_id, (updated, watched, name));
                }
            }
            for (_, watched, name) in latest_by_meta.into_values() {
                if !watched {
                    continue_watching_names.push(name);
                }
            }
            continue_watching_names.sort();
        }
    }

    library_files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    watch_entries.sort_by(|a, b| a.video_id.cmp(&b.video_id));

    let settings_path = profile_dir.join("settings.json");
    let settings: Settings = std::fs::read(&settings_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let quick_play = QuickPlaySummary {
        movies: settings.quick_play_movies,
        shows: settings.quick_play_shows,
    };

    DiskSnapshot {
        db_exists,
        library_files,
        watch_entries,
        continue_watching_names,
        quick_play,
    }
}

fn summarize_library_files(
    files: &[rlex_core::library::LocalFile],
    media_dir: &Path,
) -> Vec<LibraryFileSummary> {
    let mut out: Vec<LibraryFileSummary> = files
        .iter()
        .map(|f| LibraryFileSummary {
            rel_path: relative_key(&f.path, media_dir),
            meta_id: f.meta_id(),
            video_id: f.video_id(),
            name: f
                .matched
                .as_ref()
                .map_or_else(|| f.parsed.title.clone(), |m| m.name.clone()),
            matched_id: f.matched.as_ref().map(|m| m.id.clone()),
        })
        .collect();
    out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    out
}

fn summarize_watch(entry: &rlex_core::watch::WatchEntry) -> WatchSummary {
    WatchSummary {
        video_id: entry.video_id.clone(),
        meta_id: entry.meta_id.clone(),
        name: entry.name.clone(),
        position_secs: entry.position.round().max(0.0) as u64,
        duration_secs: entry.duration.round().max(0.0) as u64,
        watched: entry.watched,
        resumable: entry.resume_position().is_some(),
    }
}

fn relative_key(path: &Path, media_dir: &Path) -> String {
    let rel = path.strip_prefix(media_dir).unwrap_or(path);
    rel.to_string_lossy().replace('\\', "/")
}

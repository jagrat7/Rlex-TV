//! An end-to-end model test of Rlex, run by `scripts/test-tear.sh`. A person
//! with an empty profile flips settings, adds and removes a library folder and a
//! Stremio source, and reopens Rlex, in any order. After every step, what the
//! screen shows and what the profile holds on disk must be what they chose.
//!
//! Rlex gets only clicks, typing and keys, and is read only through what a person
//! or a screen reader gets from the window, `settings.json` and `rlex.db`. The
//! folder picker and the source's server, which aren't Rlex, are played here.

#![forbid(unsafe_code)]

use std::fs;
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use axum::{Json, Router, routing::get};
use rlex_desktop::app::{App, without_window};
use rune::accesskit::{Role, Toggled};
use rune::{Key, KeyEvent, Mods, Runtime};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{
    Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Test, TestInfo, World, expect_eq,
    serve_tests,
};
use tempfile::TempDir;

const FILMS: [(&str, &str); 2] = [
    ("Harbour Lights", "Harbour Lights (2010).mkv"),
    ("Signal Tower", "Signal Tower (2014).mkv"),
];
const SOURCE: &str = "Pier Films";
const SOURCE_TITLE: &str = "Night Ferry";
const FRAME: f64 = 1.0 / 60.0;
const PATIENCE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum Act {
    ToggleQuickPlayMovies,
    ToggleOnlineSubtitles,
    AddFolder(usize),
    RemoveFolder(usize),
    AddThenRemoveFolder(usize),
    AddSource,
    RemoveSource,
    Reopen,
}

/// What a person has set up in Rlex.
#[derive(Clone, Debug, PartialEq, Serialize)]
struct Setup {
    quick_play_movies: bool,
    online_subtitles: bool,
    folders: [bool; 2],
    films: [bool; 2],
    source: bool,
}

impl Setup {
    const FIRST_LAUNCH: Self = Self {
        quick_play_movies: false,
        online_subtitles: true,
        folders: [false, false],
        films: [false, false],
        source: false,
    };

    fn choose(&mut self, act: Act) {
        match act {
            Act::ToggleQuickPlayMovies => self.quick_play_movies ^= true,
            Act::ToggleOnlineSubtitles => self.online_subtitles ^= true,
            Act::AddFolder(i) => (self.folders[i], self.films[i]) = (true, true),
            Act::RemoveFolder(i) => (self.folders[i], self.films[i]) = (false, false),
            Act::AddThenRemoveFolder(i) => (self.folders[i], self.films[i]) = (false, false),
            Act::AddSource => self.source = true,
            Act::RemoveSource => self.source = false,
            Act::Reopen => {}
        }
    }
}

#[derive(Clone, Debug, Serialize)]
struct Seen {
    screen: Setup,
    /// Whether Home offers the source's title.
    source_on_home: bool,
    disk: Setup,
}

impl Seen {
    fn is(&self, chosen: &Setup) -> bool {
        self.screen == *chosen && self.source_on_home == chosen.source && self.disk == *chosen
    }
}

/// The throwaway files of one trial.
struct Disk {
    _home: TempDir,
    folders: [PathBuf; 2],
    profile: PathBuf,
}

impl Disk {
    fn new() -> std::io::Result<Self> {
        let home = TempDir::new()?;
        let folders = [home.path().join("films-a"), home.path().join("films-b")];
        for (folder, (_, file)) in folders.iter().zip(FILMS) {
            fs::create_dir(folder)?;
            fs::write(folder.join(file), b"")?;
        }
        Ok(Self {
            folders,
            profile: home.path().join("profile"),
            _home: home,
        })
    }
}

struct Session {
    window: Runtime<App>,
    disk: Disk,
    source: SocketAddr,
    chosen: Setup,
    seen: Seen,
}

impl Session {
    fn open(source: SocketAddr) -> Result<Self, Failure> {
        let disk = Disk::new().map_err(|e| outside("temp-files", e))?;
        let mut window = without_window(disk.profile.clone());
        let chosen = Setup::FIRST_LAUNCH;
        let seen = look(&mut window, &disk, &chosen)?;
        Ok(Self {
            window,
            disk,
            source,
            chosen,
            seen,
        })
    }

    fn act(&mut self, act: Act) -> Result<(), Failure> {
        let window = &mut self.window;
        match act {
            Act::ToggleQuickPlayMovies => {
                open_settings(window, "Playback")?;
                click(window, "switch", "Movies")?;
            }
            Act::ToggleOnlineSubtitles => {
                open_settings(window, "Playback")?;
                click(window, "switch", "Find subtitles online")?;
            }
            Act::AddFolder(i) => {
                open_settings(window, "Library")?;
                click(window, "button", "Add folder")?;
                window
                    .resolve_file_dialog(Some(self.disk.folders[i].clone()))
                    .map_err(|e| outside("folder-picker-opens", e))?;
            }
            Act::RemoveFolder(i) => {
                open_settings(window, "Library")?;
                click_remove_folder(window, &self.disk.folders[i])?;
            }
            Act::AddThenRemoveFolder(i) => {
                open_settings(window, "Library")?;
                click(window, "button", "Add folder")?;
                window
                    .resolve_file_dialog(Some(self.disk.folders[i].clone()))
                    .map_err(|e| outside("folder-picker-opens", e))?;
                click(window, "button", "Remove this folder")?;
            }
            Act::AddSource => {
                open_settings(window, "Sources")?;
                click(window, "textbox", "Source address")?;
                for typed in format!("http://{}/manifest.json", self.source).chars() {
                    press(window, Key::Text(typed.to_string()));
                }
                press(window, Key::Enter);
            }
            Act::RemoveSource => {
                open_settings(window, "Sources")?;
                click(window, "button", "Remove")?;
            }
            Act::Reopen => {
                window.request_close();
                *window = without_window(self.disk.profile.clone());
            }
        }
        self.chosen.choose(act);
        self.seen = look(window, &self.disk, &self.chosen)?;
        Ok(())
    }
}

/// Looks through Rlex's pages and its files until they are as `chosen` with no
/// scan running, or patience runs out. Returns what was there last.
fn look(window: &mut Runtime<App>, disk: &Disk, chosen: &Setup) -> Result<Seen, Failure> {
    let started = Instant::now();
    loop {
        let (screen, source_on_home, scanning) = read_screen(window, &disk.folders)?;
        let seen = Seen {
            screen,
            source_on_home,
            disk: read_disk(disk)?,
        };
        if (seen.is(chosen) && !scanning) || started.elapsed() > PATIENCE {
            return Ok(seen);
        }
    }
}

fn read_screen(
    window: &mut Runtime<App>,
    paths: &[PathBuf; 2],
) -> Result<(Setup, bool, bool), Failure> {
    open_settings(window, "Playback")?;
    let quick_play_movies = switched_on(window, "Movies")?;
    let online_subtitles = switched_on(window, "Find subtitles online")?;
    open_settings(window, "Library")?;
    let folders = [
        shows_text(window, &paths[0].to_string_lossy()),
        shows_text(window, &paths[1].to_string_lossy()),
    ];
    open_settings(window, "Sources")?;
    let source = shows_text(window, SOURCE);
    command(window, '2');
    let films = [offers(window, FILMS[0].0), offers(window, FILMS[1].0)];
    let scanning = shows_text(window, "Scanning folders…");
    command(window, '1');
    let source_on_home = offers(window, SOURCE_TITLE);
    let setup = Setup {
        quick_play_movies,
        online_subtitles,
        folders,
        films,
        source,
    };
    Ok((setup, source_on_home, scanning))
}

fn read_disk(
    Disk {
        folders, profile, ..
    }: &Disk,
) -> Result<Setup, Failure> {
    let settings: Value = match fs::read(profile.join("settings.json")) {
        Ok(saved) => serde_json::from_slice(&saved).map_err(|e| outside("settings-json", e))?,
        Err(e) if e.kind() == ErrorKind::NotFound => Value::Null,
        Err(e) => return Err(outside("settings-json", e)),
    };
    let on = |name: &str| settings[name].as_bool().unwrap_or(false);
    let lists = |name: &str, found: &dyn Fn(&Value) -> bool| {
        settings[name]
            .as_array()
            .is_some_and(|list| list.iter().any(found))
    };
    let db = profile.join("rlex.db");
    Ok(Setup {
        quick_play_movies: on("quick_play_movies"),
        online_subtitles: !on("no_online_subtitles"),
        folders: [
            lists("library_folders", &|f| {
                f.as_str().map(Path::new) == Some(folders[0].as_path())
            }),
            lists("library_folders", &|f| {
                f.as_str().map(Path::new) == Some(folders[1].as_path())
            }),
        ],
        films: [
            library_holds(&db, &folders[0].join(FILMS[0].1)).map_err(|e| outside("rlex-db", e))?,
            library_holds(&db, &folders[1].join(FILMS[1].1)).map_err(|e| outside("rlex-db", e))?,
        ],
        source: lists("addons", &|addon| addon["manifest"]["name"] == SOURCE),
    })
}

fn library_holds(db: &Path, file: &Path) -> rusqlite::Result<bool> {
    if !db.exists() {
        return Ok(false);
    }
    Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?.query_row(
        "SELECT EXISTS (SELECT 1 FROM library_files WHERE path = ?1)",
        [file.to_string_lossy()],
        |row| row.get(0),
    )
}

fn outside(name: &str, error: impl std::fmt::Display) -> Failure {
    Failure::assert(name, error.to_string())
}

fn open_settings(window: &mut Runtime<App>, tab: &str) -> Result<(), Failure> {
    command(window, ',');
    click(window, "tab", tab)
}

fn click(window: &mut Runtime<App>, role: &str, name: &str) -> Result<(), Failure> {
    window
        .try_click_by_role(role, name)
        .map_err(|e| Failure::assert("can-click", e.to_string()))
}

fn click_remove_folder(window: &mut Runtime<App>, folder: &Path) -> Result<(), Failure> {
    window.settle_all();
    window.frame(FRAME);
    let buttons = window.find_all_by_role("button", "Remove this folder");
    if buttons.len() == 1 {
        return click(window, "button", "Remove this folder");
    }
    let label = folder.to_string_lossy();
    let row = window
        .elements()
        .into_iter()
        .find(|e| {
            !e.exiting && e.rect[2] > 0.0 && e.rect[3] > 0.0 && e.text.as_deref() == Some(&label)
        })
        .ok_or_else(|| Failure::assert("folder-shows", format!("no folder row for {label}")))?;
    let row_y = row.rect[1] + row.rect[3] / 2.0;
    let button = buttons
        .into_iter()
        .find(|e| {
            !e.exiting
                && e.rect[2] > 0.0
                && e.rect[3] > 0.0
                && row_y >= e.rect[1]
                && row_y <= e.rect[1] + e.rect[3]
        })
        .ok_or_else(|| {
            Failure::assert(
                "can-click",
                format!("no remove button on folder row for {label}"),
            )
        })?;
    let [x, y, w, h] = button.rect;
    window.pointer_move(x + w / 2.0, y + h / 2.0);
    window.pointer_down(x + w / 2.0, y + h / 2.0);
    window.pointer_up(x + w / 2.0, y + h / 2.0);
    window.frame(FRAME);
    Ok(())
}

fn command(window: &mut Runtime<App>, key: char) {
    let mods = Mods {
        cmd: true,
        ctrl: !cfg!(target_os = "macos"),
        ..Mods::default()
    };
    window.key(KeyEvent {
        key: Key::Command(key),
        mods,
    });
    window.frame(FRAME);
}

fn press(window: &mut Runtime<App>, key: Key) {
    window.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    window.frame(FRAME);
}

fn switched_on(window: &Runtime<App>, name: &str) -> Result<bool, Failure> {
    window
        .accessibility_tree()
        .nodes
        .iter()
        .find(|(_, node)| node.role() == Role::Switch && node.label() == Some(name))
        .and_then(|(_, node)| node.toggled())
        .map(|toggled| toggled == Toggled::True)
        .ok_or_else(|| Failure::assert("switch-shows", format!("no “{name}” switch on screen")))
}

fn shows_text(window: &Runtime<App>, text: &str) -> bool {
    window
        .elements()
        .iter()
        .any(|e| !e.exiting && e.text.as_deref() == Some(text))
}

fn offers(window: &Runtime<App>, title: &str) -> bool {
    !window.find_all_by_role("button", title).is_empty()
}

/// Serves a Stremio source with one catalog of one film, on loopback.
fn serve_source() -> std::io::Result<SocketAddr> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    listener.set_nonblocking(true)?;
    let address = listener.local_addr()?;
    let manifest = json!({
        "id": "test.pier", "name": SOURCE, "version": "1.0.0",
        "resources": ["catalog"], "types": ["movie"],
        "catalogs": [{"type": "movie", "id": "ferries", "name": "Ferries"}],
    });
    let catalog = json!({"metas": [{"id": "pier:1", "type": "movie", "name": SOURCE_TITLE}]});
    let routes = Router::new()
        .route("/manifest.json", get(async || Json(manifest)))
        .route("/catalog/movie/ferries.json", get(async || Json(catalog)));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    std::thread::spawn(move || {
        runtime.block_on(async {
            let listener = tokio::net::TcpListener::from_std(listener)?;
            axum::serve(listener, routes).await
        })
    });
    Ok(address)
}

struct Rlex {
    source: SocketAddr,
}

impl Host for Rlex {
    type App = Session;
    type Action = Act;
    type Reply = ();
    type Snap = Seen;

    fn open(&self, _: &HostCtx) -> Result<Session, Failure> {
        Session::open(self.source)
    }

    fn act(&self, session: &mut Session, act: Act, _: &HostCtx) -> Result<(), Failure> {
        session.act(act)
    }

    fn observe(&self, session: &Session, _: &HostCtx) -> Option<Seen> {
        Some(session.seen.clone())
    }
}

struct SetupSticks {
    source: SocketAddr,
}

impl Test for SetupSticks {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "setup-sticks".into(),
            description: Some(
                "Settings, a library folder and a source stay as chosen, on screen and on disk, \
                 through reopening Rlex"
                    .into(),
            ),
            max_steps: Some(10),
            bug: None,
            services: None,
            hosts: vec!["rlex".into()],
            concurrency: None,
            allow_pending: None,
            processes: None,
            cover: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(
            "rlex",
            Rlex {
                source: self.source,
            },
        )
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let chosen = &w.app::<Session>("rlex").chosen;
        let folder = |i| {
            if chosen.folders[i] {
                Act::RemoveFolder(i)
            } else {
                Act::AddFolder(i)
            }
        };
        let source = if chosen.source {
            Act::RemoveSource
        } else {
            Act::AddSource
        };
        let mut out = vec![
            Choice::exact(Act::ToggleQuickPlayMovies),
            Choice::exact(Act::ToggleOnlineSubtitles),
            Choice::exact(folder(0)).weight(2),
            Choice::exact(folder(1)),
            Choice::exact(source).weight(2),
            Choice::exact(Act::Reopen).weight(2),
        ];
        if !chosen.folders[0] && !chosen.folders[1] {
            out.push(Choice::exact(Act::AddThenRemoveFolder(0)).weight(2));
        }
        out
    }

    fn act(&self, w: &mut World<'_, ()>, act: Act) -> Result<(), Failure> {
        w.send("rlex", act);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let Session { chosen, seen, .. } = w.app::<Session>("rlex");
        expect_eq!("screen-shows-what-was-chosen", seen.screen, chosen);
        expect_eq!(
            "home-has-the-sources-titles",
            seen.source_on_home,
            chosen.source
        );
        expect_eq!("disk-holds-what-was-chosen", seen.disk, chosen);
        Ok(())
    }
}

fn main() {
    if std::env::var_os("RLEX_TEST_OFFLINE").is_none() {
        eprintln!("run scripts/test-tear.sh: it keeps Rlex off the internet");
        std::process::exit(2);
    }
    let served = serve_source().and_then(|source| {
        let tests: Vec<Box<dyn ErasedTest>> = vec![Box::new(SetupSticks { source })];
        serve_tests(tests)
    });
    if let Err(err) = served {
        eprintln!("tear host: {err}");
        std::process::exit(1);
    }
}

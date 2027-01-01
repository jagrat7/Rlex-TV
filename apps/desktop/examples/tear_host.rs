//! Pass 1 end-to-end Tear model test host driving the real headless Rlex
//! desktop `App`, `rlex-core` services, and SQLite `rlex.db`.

#![forbid(unsafe_code)]

use std::fs;
use std::path::Path;

use rlex_core::library::{Library, Match, scan};
use rlex_core::services::{LibraryService, WatchService};
use rlex_core::store::Store;
use rlex_desktop::app::detail::match_dialog::MatchChoice;
use rlex_desktop::app::{Action, App, Bg, DetailTarget, Page, on_key, play, poll, view};
use rune::{Env, Runtime};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tear_host::{
    Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq, serve_tests,
};
use tempfile::TempDir;

const DURATION_SECS: f64 = 600.0;
const MEDIA_FILE: &str = "Home Video (2010).mkv";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RlexAction {
    AdvanceProgress { seconds: u32 },
    ApplyFixMatch,
    ClearFixMatch,
    Restart,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct RlexSnapshot {
    pub video_id: String,
    pub matched_id: Option<String>,
    pub library_titles: Vec<String>,
    pub continue_watching: Vec<String>,
    pub position: Option<f64>,
    pub watched: Option<bool>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ModelState {
    pub expected_position: Option<f64>,
}

pub struct RlexInstance {
    profile: TempDir,
    rt: Runtime<App>,
    rendered_library: Vec<String>,
    rendered_continue_watching: Vec<String>,
}

impl RlexInstance {
    fn open_fresh() -> Result<Self, Failure> {
        let profile = TempDir::new()
            .map_err(|e| Failure::assert("temp-profile", format!("create temp dir: {e}")))?;
        let media_dir = profile.path().join("media");
        fs::create_dir_all(&media_dir)
            .map_err(|e| Failure::assert("seed-media", format!("create media dir: {e}")))?;
        fs::write(media_dir.join(MEDIA_FILE), b"")
            .map_err(|e| Failure::assert("seed-media", format!("create media file: {e}")))?;

        let mut rt = boot_runtime(profile.path());
        rt.update(|s, _| {
            let previous = s.collection.begin_scan(false).unwrap_or_default();
            let files = scan(std::slice::from_ref(&media_dir), &previous);
            let scanned = Library { files, ..previous };
            s.collection.finish_scan(&mut s.history, scanned);
        });
        settle(&mut rt);

        let mut inst = Self {
            profile,
            rt,
            rendered_library: Vec::new(),
            rendered_continue_watching: Vec::new(),
        };
        inst.capture_views();
        Ok(inst)
    }

    fn restart(&mut self) {
        self.rt = boot_runtime(self.profile.path());
        self.capture_views();
    }

    fn advance_progress(&mut self, seconds: u32) -> Result<(), Failure> {
        let title = self
            .rt
            .state
            .collection
            .library()
            .titles()
            .into_iter()
            .next()
            .ok_or_else(|| Failure::assert("seeded-title", "seeded local title missing"))?;
        let target = DetailTarget::from_title(&title);
        let item = play::play_item(&target, None);
        self.rt.update(move |s, _| {
            s.history.record(&item, f64::from(seconds), DURATION_SECS);
        });
        self.capture_views();
        Ok(())
    }

    fn fix_match(&mut self, choice: MatchChoice) -> Result<(), Failure> {
        let title = self
            .rt
            .state
            .collection
            .library()
            .titles()
            .into_iter()
            .next()
            .ok_or_else(|| Failure::assert("seeded-title", "seeded local title missing"))?;
        let target = DetailTarget::from_title(&title);
        self.rt.update(move |s, tx| {
            s.act(Action::Open(target), tx);
            if let Some(id) = s.nav.details.last().map(|d| d.id) {
                s.open_match_dialog(id, None);
                s.apply_local_match(id, choice);
                s.act(Action::Back, tx);
            }
        });
        self.capture_views();
        Ok(())
    }

    fn capture_views(&mut self) {
        self.rt.update(|s, tx| s.act(Action::Go(Page::Library), tx));
        settle(&mut self.rt);
        self.rendered_library = card_titles(&self.rt, "library-lines/line-");

        self.rt.update(|s, tx| s.act(Action::Go(Page::Home), tx));
        settle(&mut self.rt);
        self.rendered_continue_watching = card_titles(&self.rt, "home-continue/scroll/");
    }

    fn snapshot(&self) -> RlexSnapshot {
        let file = self.rt.state.collection.library().files.first();
        let video_id = file.map(|f| f.video_id()).unwrap_or_default();
        let matched_id = file.and_then(|f| f.matched.as_ref().map(|m| m.id.clone()));
        let entry = self.rt.state.history.watch().get(&video_id);
        RlexSnapshot {
            video_id,
            matched_id,
            library_titles: self.rendered_library.clone(),
            continue_watching: self.rendered_continue_watching.clone(),
            position: entry.map(|e| e.position),
            watched: entry.map(|e| e.watched),
        }
    }
}

fn boot_runtime(profile: &Path) -> Runtime<App> {
    let store = Store::new(profile.to_path_buf());
    let app = App::with(store, Bg::detached());
    let mut rt = Runtime::new(app, view, (1280.0, 800.0), Env::new(true, 1.0));
    rt.on_key = Some(on_key);
    rt.poll = Some(poll);
    rt.frame(0.0);
    rt
}

fn settle(rt: &mut Runtime<App>) {
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
}

fn card_titles(rt: &Runtime<App>, prefix: &str) -> Vec<String> {
    rt.elements()
        .into_iter()
        .filter(|e| {
            e.path.contains(prefix)
                && e.role == "button"
                && e.key
                    .as_deref()
                    .is_some_and(|k| !k.is_empty() && k.chars().all(|c| c.is_ascii_digit()))
        })
        .filter_map(|e| e.label)
        .collect()
}

fn matched_film() -> Match {
    Match {
        id: "tt7".into(),
        kind: "movie".into(),
        name: "Matched Film".into(),
        year: Some("2010".into()),
        poster: None,
        background: None,
    }
}

pub struct RlexHost;

impl Host for RlexHost {
    type App = RlexInstance;
    type Action = RlexAction;
    type Reply = RlexSnapshot;
    type Snap = RlexSnapshot;

    fn open(&self, _ctx: &HostCtx) -> Result<RlexInstance, Failure> {
        RlexInstance::open_fresh()
    }

    fn act(
        &self,
        app: &mut RlexInstance,
        action: RlexAction,
        _ctx: &HostCtx,
    ) -> Result<RlexSnapshot, Failure> {
        match action {
            RlexAction::AdvanceProgress { seconds } => app.advance_progress(seconds)?,
            RlexAction::ApplyFixMatch => {
                app.fix_match(MatchChoice::Title(matched_film(), None))?;
            }
            RlexAction::ClearFixMatch => app.fix_match(MatchChoice::Unmatched)?,
            RlexAction::Restart => app.restart(),
        }
        Ok(app.snapshot())
    }

    fn observe(&self, app: &RlexInstance, _ctx: &HostCtx) -> Option<RlexSnapshot> {
        Some(app.snapshot())
    }
}

pub struct RlexPass1Test;

impl Test for RlexPass1Test {
    type State = ModelState;
    type Action = RlexAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "rlex-local-progress-fix-match".to_owned(),
            description: Some(
                "Local watch progress, Fix Match rules, and restarts against real SQLite rlex.db"
                    .to_owned(),
            ),
            max_steps: Some(10),
            bug: None,
            services: None,
            hosts: vec!["rlex".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
            cover: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("rlex", RlexHost)
    }

    fn state(&self) -> ModelState {
        ModelState::default()
    }

    fn choices(&self, w: &World<'_, ModelState>) -> Vec<Choice<RlexAction>> {
        let app = w.app::<RlexInstance>("rlex");
        let current = w.state.expected_position.unwrap_or(0.0) as u32;
        let next = (current + 120).min(DURATION_SECS as u32);
        let matched = app
            .rt
            .state
            .collection
            .library()
            .files
            .first()
            .is_some_and(|f| f.matched.is_some());

        let mut choices = vec![
            Choice::exact(RlexAction::AdvanceProgress { seconds: next }).weight(2),
            Choice::exact(RlexAction::Restart).weight(2),
        ];
        if matched {
            choices.push(Choice::exact(RlexAction::ClearFixMatch).weight(2));
        } else {
            choices.push(Choice::exact(RlexAction::ApplyFixMatch).weight(2));
        }
        choices
    }

    fn act(&self, w: &mut World<'_, ModelState>, action: RlexAction) -> Result<(), Failure> {
        if let RlexAction::AdvanceProgress { seconds } = action {
            w.state.expected_position = Some(f64::from(seconds));
        }
        w.send("rlex", action);
        Ok(())
    }

    fn reply(
        &self,
        _w: &mut World<'_, ModelState>,
        _sent: &Sent,
        _reply: Value,
    ) -> Result<(), Failure> {
        Ok(())
    }

    fn check(&self, w: &World<'_, ModelState>) -> Result<(), Failure> {
        let app = w.app::<RlexInstance>("rlex");
        let db_store = Store::new(app.profile.path().to_path_buf()).read_only();
        let db_lib = LibraryService::load(&db_store);
        let db_watch = WatchService::load(&db_store);

        // Invariant 1: rendered UI (My Library & Continue Watching) matches persisted rlex.db.
        let db_library: Vec<String> = db_lib
            .library()
            .titles()
            .into_iter()
            .map(|t| t.name)
            .collect();
        let db_continue: Vec<String> = db_watch
            .watch()
            .continue_watching()
            .into_iter()
            .map(|e| e.name)
            .collect();
        expect_eq!("ui-library-matches-db", app.rendered_library, db_library);
        expect_eq!(
            "ui-continue-matches-db",
            app.rendered_continue_watching,
            db_continue
        );

        // Invariant 2: watch progress is preserved across Fix Match and restarts, and stays in bounds.
        let db_file = db_lib.library().files.first().ok_or_else(|| {
            Failure::assert("db-file-present", "seeded file missing from rlex.db")
        })?;
        let video_id = db_file.video_id();
        let live_video_id = app
            .rt
            .state
            .collection
            .library()
            .files
            .first()
            .map(|f| f.video_id())
            .unwrap_or_default();
        expect_eq!("live-video-id-matches-db", live_video_id, video_id);

        let db_entry = db_watch.watch().get(&video_id);
        let live_entry = app.rt.state.history.watch().get(&video_id);
        for (where_name, entry) in [("db", db_entry), ("live", live_entry)] {
            if let Some(entry) = entry {
                let valid = entry.position.is_finite()
                    && entry.duration.is_finite()
                    && entry.duration > 0.0
                    && (0.0..=entry.duration).contains(&entry.position);
                if !valid {
                    return Err(Failure::assert(
                        "watch-progress-bounds",
                        format!(
                            "{where_name} watch progress out of bounds: {}/{}",
                            entry.position, entry.duration
                        ),
                    ));
                }
            }
        }

        if let Some(expected_pos) = w.state.expected_position {
            let db_entry = db_entry.ok_or_else(|| {
                Failure::assert(
                    "watch-progress-preserved-db",
                    format!("watch progress lost in rlex.db for {video_id}"),
                )
            })?;
            let live_entry = live_entry.ok_or_else(|| {
                Failure::assert(
                    "watch-progress-preserved-live",
                    format!("watch progress lost in App for {video_id}"),
                )
            })?;
            expect_eq!("watch-position-db", db_entry.position, expected_pos);
            expect_eq!("watch-position-live", live_entry.position, expected_pos);
            expect_eq!(
                "watch-watched-matches-db",
                live_entry.watched,
                db_entry.watched
            );
        }

        Ok(())
    }
}

fn main() {
    let tests: Vec<Box<dyn tear_host::ErasedTest>> = vec![Box::new(RlexPass1Test)];
    if let Err(err) = serve_tests(tests) {
        eprintln!("rlex tear host error: {err}");
        std::process::exit(1);
    }
}

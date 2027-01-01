//! End-to-end Tear model test host for Rlex.
//!
//! Drives the real Rlex desktop `App` inside headless `rune::Runtime<App>`
//! backed by real `rlex-core` services and a real throwaway SQLite WAL
//! (`rlex.db`) + `settings.json` profile per trial.

#![forbid(unsafe_code)]

mod harness;
mod snapshot;

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::Value;
use tear_host::{
    Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq, serve_tests,
};

use harness::{ActionReply, MatchTarget, MediaFile, QuickPlayKind, RlexAction, RlexHarness};
use snapshot::RlexSnapshot;

/// Minimal per-file watch progress facts observed from previous actions so we
/// can check that recorded progress survives Fix Match moves and app restarts
/// without re-implementing Rlex's matching or storage logic.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
struct RecordedProgress {
    position_secs: u64,
    watched: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
struct E2eState {
    watched_files: BTreeMap<MediaFile, RecordedProgress>,
    restarted: bool,
    last_action: Option<RlexAction>,
}

struct RlexHost;

impl Host for RlexHost {
    type App = RlexHarness;
    type Action = RlexAction;
    type Reply = ActionReply;
    type Snap = RlexSnapshot;

    fn open(&self, _ctx: &HostCtx) -> Result<RlexHarness, Failure> {
        RlexHarness::open()
    }

    fn act(
        &self,
        app: &mut RlexHarness,
        action: RlexAction,
        _ctx: &HostCtx,
    ) -> Result<ActionReply, Failure> {
        app.apply(action)
    }

    fn observe(&self, app: &RlexHarness, _ctx: &HostCtx) -> Option<RlexSnapshot> {
        Some(app.snapshot().clone())
    }
}

struct RlexE2eTest;

impl Test for RlexE2eTest {
    type State = E2eState;
    type Action = RlexAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "rlex-e2e".to_owned(),
            description: Some(
                "End-to-end Rlex desktop App + Rune UI + rlex-core services + SQLite WAL persistence"
                    .to_owned(),
            ),
            max_steps: Some(12),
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

    fn state(&self) -> E2eState {
        E2eState::default()
    }

    fn choices(&self, _w: &World<'_, E2eState>) -> Vec<Choice<RlexAction>> {
        let mut out = Vec::new();
        for file in MediaFile::ALL {
            for position_secs in [120, 450, 950] {
                out.push(
                    Choice::exact(RlexAction::WatchProgress {
                        file,
                        position_secs,
                    })
                    .weight(2),
                );
            }
            for target in [
                MatchTarget::Primary,
                MatchTarget::Alternate,
                MatchTarget::Unmatched,
            ] {
                out.push(Choice::exact(RlexAction::FixMatch { file, target }).weight(2));
            }
        }
        out.push(Choice::exact(RlexAction::ToggleQuickPlay {
            kind: QuickPlayKind::Movies,
        }));
        out.push(Choice::exact(RlexAction::ToggleQuickPlay {
            kind: QuickPlayKind::Shows,
        }));
        out.push(Choice::exact(RlexAction::Restart).weight(3));
        out
    }

    fn act(&self, w: &mut World<'_, E2eState>, action: RlexAction) -> Result<(), Failure> {
        w.state.last_action = Some(action);
        w.send("rlex", action);
        Ok(())
    }

    fn reply(
        &self,
        w: &mut World<'_, E2eState>,
        _sent: &Sent,
        reply: Value,
    ) -> Result<(), Failure> {
        let reply: ActionReply = serde_json::from_value(reply)
            .map_err(|err| Failure::assert("reply-decode", format!("invalid host reply: {err}")))?;
        match reply.action {
            RlexAction::WatchProgress {
                file,
                position_secs,
            } => {
                let recorded_pos = reply.position_secs.ok_or_else(|| {
                    Failure::assert(
                        "watch-reply-position",
                        "missing position after WatchProgress",
                    )
                })?;
                let recorded_watched = reply.watched.ok_or_else(|| {
                    Failure::assert("watch-reply-watched", "missing watched after WatchProgress")
                })?;
                expect_eq!(
                    "watch-reply-position",
                    recorded_pos,
                    u64::from(position_secs)
                );
                w.state.watched_files.insert(
                    file,
                    RecordedProgress {
                        position_secs: recorded_pos,
                        watched: recorded_watched,
                    },
                );
            }
            RlexAction::Restart => {
                w.state.restarted = true;
            }
            RlexAction::FixMatch { .. } | RlexAction::ToggleQuickPlay { .. } => {}
        }
        Ok(())
    }

    fn check(&self, w: &World<'_, E2eState>) -> Result<(), Failure> {
        let harness = w.app::<RlexHarness>("rlex");
        let snap = harness.snapshot();

        if let Some(action) = w.state.last_action {
            match action {
                RlexAction::WatchProgress { .. } => w.collect("watch-progress"),
                RlexAction::FixMatch {
                    target: MatchTarget::Unmatched,
                    ..
                } => w.collect("fix-match-unmatched"),
                RlexAction::FixMatch { .. } => w.collect("fix-match-title"),
                RlexAction::ToggleQuickPlay { .. } => w.collect("toggle-quick-play"),
                RlexAction::Restart => w.collect("restart"),
            }
        }

        // Invariant 1: Rendered Rune UI <-> in-memory services <-> persisted SQLite & settings.json.
        if !snap.disk.db_exists {
            return Err(Failure::assert(
                "sqlite-db-exists",
                "rlex.db does not exist on disk",
            ));
        }
        expect_eq!(
            "ui-library-matches-memory",
            &snap.ui.library_card_names,
            &snap.mem_library_names
        );
        expect_eq!(
            "memory-library-matches-sqlite",
            &snap.mem_library_files,
            &snap.disk.library_files
        );
        expect_eq!(
            "ui-continue-watching-matches-memory",
            &snap.ui.continue_watching_names,
            &snap.mem_continue_watching_names
        );
        expect_eq!(
            "ui-continue-watching-matches-sqlite",
            &snap.ui.continue_watching_names,
            &snap.disk.continue_watching_names
        );
        expect_eq!(
            "memory-watch-matches-sqlite",
            &snap.mem_watch_entries,
            &snap.disk.watch_entries
        );
        expect_eq!(
            "ui-quick-play-matches-memory",
            &snap.ui.quick_play_switches,
            &snap.mem_quick_play
        );
        expect_eq!(
            "memory-quick-play-matches-disk",
            &snap.mem_quick_play,
            &snap.disk.quick_play
        );

        // Invariant 2: Watch progress integrity across Fix Match moves and restarts.
        let live_video_ids: BTreeSet<&str> = snap
            .disk
            .library_files
            .iter()
            .map(|f| f.video_id.as_str())
            .collect();
        for entry in &snap.disk.watch_entries {
            if entry.duration_secs > 0 && entry.position_secs > entry.duration_secs {
                return Err(Failure::assert(
                    "watch-position-bounds",
                    format!(
                        "watch entry {} position {} exceeds duration {}",
                        entry.video_id, entry.position_secs, entry.duration_secs
                    ),
                ));
            }
            if !live_video_ids.contains(entry.video_id.as_str()) {
                return Err(Failure::assert(
                    "no-orphaned-watch-entries",
                    format!(
                        "orphaned SQLite watch entry {} has no matching live library file",
                        entry.video_id
                    ),
                ));
            }
        }
        expect_eq!(
            "watch-entry-count-matches-watched-files",
            snap.disk.watch_entries.len(),
            w.state.watched_files.len()
        );
        for (file, expected) in &w.state.watched_files {
            let file_summary = snap
                .disk
                .library_files
                .iter()
                .find(|f| f.rel_path == file.rel_path())
                .ok_or_else(|| {
                    Failure::assert(
                        "watched-file-exists",
                        format!("watched file {} missing from SQLite", file.rel_path()),
                    )
                })?;
            let watch_entry = snap
                .disk
                .watch_entries
                .iter()
                .find(|e| e.video_id == file_summary.video_id)
                .ok_or_else(|| {
                    Failure::assert(
                        "watch-progress-preserved",
                        format!(
                            "watch progress lost for {} (expected at video_id {})",
                            file.rel_path(),
                            file_summary.video_id
                        ),
                    )
                })?;
            expect_eq!(
                "watch-position-preserved",
                watch_entry.position_secs,
                expected.position_secs
            );
            expect_eq!(
                "watch-watched-flag-preserved",
                watch_entry.watched,
                expected.watched
            );

            // Matched detail sheet's rendered hero Play/Resume button must agree with resumability.
            if file_summary.matched_id.is_some()
                && let Some(detail) = snap.ui.detail_play_buttons.iter().find(|d| d.file == *file)
            {
                let shows_resume = detail.play_button.starts_with("Resume");
                expect_eq!(
                    "detail-resume-button-matches-progress",
                    shows_resume,
                    watch_entry.resumable
                );
            }
        }

        // Invariant 3: Exact library file set and lossless round-trip across Restart.
        let expected_rel_paths: Vec<String> = MediaFile::ALL
            .iter()
            .map(|f| f.rel_path().to_owned())
            .collect();
        let actual_rel_paths: Vec<String> = snap
            .disk
            .library_files
            .iter()
            .map(|f| f.rel_path.clone())
            .collect();
        let mut sorted_expected = expected_rel_paths;
        sorted_expected.sort();
        expect_eq!(
            "no-phantom-library-files",
            actual_rel_paths,
            sorted_expected
        );

        if let Some(before_restart) = harness.pre_restart_snapshot() {
            expect_eq!("restart-preserves-state", snap, before_restart);
        }

        Ok(())
    }
}

fn main() {
    let tests: Vec<Box<dyn tear_host::ErasedTest>> = vec![Box::new(RlexE2eTest)];
    if let Err(err) = serve_tests(tests) {
        eprintln!("rlex-tear host error: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_round_trips_watch_fix_match_settings_and_restart() {
        let mut app = RlexHost.open(&HostCtx::default()).unwrap();
        let ctx = HostCtx::default();

        RlexHost
            .act(
                &mut app,
                RlexAction::WatchProgress {
                    file: MediaFile::Film,
                    position_secs: 450,
                },
                &ctx,
            )
            .unwrap();
        RlexHost
            .act(
                &mut app,
                RlexAction::FixMatch {
                    file: MediaFile::Film,
                    target: MatchTarget::Primary,
                },
                &ctx,
            )
            .unwrap();
        RlexHost
            .act(
                &mut app,
                RlexAction::ToggleQuickPlay {
                    kind: QuickPlayKind::Movies,
                },
                &ctx,
            )
            .unwrap();
        let before_restart = app.snapshot().clone();
        RlexHost.act(&mut app, RlexAction::Restart, &ctx).unwrap();
        let after_restart = app.snapshot().clone();

        assert_eq!(after_restart, before_restart);
        assert!(after_restart.mem_quick_play.movies);
        assert!(after_restart.ui.quick_play_switches.movies);
        assert!(!after_restart.ui.quick_play_switches.shows);
        assert!(
            after_restart
                .disk
                .watch_entries
                .iter()
                .any(|e| e.video_id == "tt1160419" && e.position_secs == 450)
        );
        assert!(
            after_restart
                .ui
                .continue_watching_names
                .contains(&"Dune".to_owned())
        );
    }
}

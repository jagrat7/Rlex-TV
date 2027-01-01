//! Downloads: where files are saved, the stream cache and the P2P engine's
//! transfers. While this tab shows, `poll` reads the engine's numbers once a
//! second, and the view runs only when they changed.

use std::time::Duration;

use rune::{Color, El, Tx, col, el, row, text};

use crate::app::format::{fmt_bytes, fmt_speed};
use crate::app::settings::SettingsTab;
use crate::app::theme::{float_shadow, t, ty};
use crate::app::toast::finding_peers;
use crate::app::widgets::{
    Button, Size, Tone, Variant, busy, error_text, muted, panel, progress, section, tag,
};
use crate::app::{App, Page, icons};
use rlex_core::p2p::TransferInfo;
use rlex_core::services::EngineStatus;

#[derive(Default)]
pub struct Downloads {
    list: Vec<TransferInfo>,
    /// When to read the engine again, on the poll clock.
    next: f64,
    /// A download waiting on "delete it?".
    pub(crate) confirm: Option<(usize, String)>,
}

impl App {
    /// While the Downloads tab shows, reads the engine's numbers once a second;
    /// `true` when they changed.
    pub fn refresh_downloads(&mut self, clock: f64, tx: &mut Tx) -> bool {
        if !self.downloads_showing() {
            self.downloads.next = 0.0;
            return false;
        }
        let wait = self.downloads.next - clock;
        if wait > 0.0 {
            tx.wake_after(Duration::from_secs_f64(wait));
            return false;
        }
        self.downloads.next = clock + 1.0;
        tx.wake_after(Duration::from_secs(1));
        let list = self.p2p.transfers();
        let changed = list != self.downloads.list;
        self.downloads.list = list;
        changed
    }

    pub(crate) fn downloads_showing(&self) -> bool {
        self.nav.page == Page::Settings
            && self.settings.tab == SettingsTab::Downloads
            && self.nav.details.is_empty()
    }

    fn transfer_command(&mut self, id: usize, command: Command) {
        let engine = match self.p2p.ready_engine() {
            Ok(engine) => engine,
            // The only way this fails, said without the core's wording.
            Err(_) => return self.toast_error("The P2P engine isn't running"),
        };
        let work = async move {
            match command {
                Command::Pause => engine.pause(id).await,
                Command::Resume => engine.resume(id).await,
                Command::Remove { delete_files } => engine.remove(id, delete_files).await,
            }
        };
        self.bg.run(work, |s, done, _| {
            if let Err(err) = done {
                s.toast_error(format!("{err:#}"));
            }
            // Show the change now rather than within the second.
            s.downloads.next = 0.0;
        });
    }
}

#[derive(Clone, Copy)]
enum Command {
    Pause,
    Resume,
    Remove { delete_files: bool },
}

pub fn settings(s: &App) -> El {
    let folder = s.prefs.settings().download_dir();
    let folder = panel()
        .padding(16.0)
        .gap(4.0)
        .child(text("Download folder").font(ty::LABEL).color(t().text))
        .child(muted(
            "With the stream cache off, P2P streams are saved here.",
        ))
        .child(
            text(folder.to_string_lossy().into_owned())
                .font(ty::MONO)
                .color(t().text)
                .selectable(true)
                .wrap(),
        );
    section(
        "Downloads",
        col()
            .w_full()
            .gap(24.0)
            .child(folder)
            .child(crate::app::cache::settings(s))
            .child(section("Transfers", transfers(s))),
    )
}

fn transfers(s: &App) -> El {
    let status = match s.p2p.status() {
        EngineStatus::Starting(_) => Some(busy("Starting the P2P engine…")),
        EngineStatus::Failed(err) => {
            Some(error_text(format!("The P2P engine isn't running: {err}")))
        }
        EngineStatus::Off | EngineStatus::Ready(_) => None,
    };
    // The engine starts when needed, so "off" also means nothing downloading.
    let idle = matches!(s.p2p.status(), EngineStatus::Ready(_) | EngineStatus::Off);
    let connecting = s.starting.as_ref().and_then(|s| s.connecting.as_deref());
    let content = col()
        .key("downloads")
        .w_full()
        .gap(12.0)
        .children(status)
        .children(connecting.map(finding_peers));
    if s.downloads.list.is_empty() && idle && connecting.is_none() {
        content.child(
            row()
                .gap(8.0)
                .center_y()
                .child(rune::icon(&icons::DOWNLOAD, 16.0).color(t().muted))
                .child(muted("Nothing downloading")),
        )
    } else {
        content.child(
            col()
                .w_full()
                .gap(12.0)
                .children(s.downloads.list.iter().map(transfer_card)),
        )
    }
}

fn transfer_card(transfer: &TransferInfo) -> El {
    let th = t();
    let state = match (&transfer.error, transfer.paused, transfer.finished) {
        (Some(_), ..) => tag("Error", Tone::Danger),
        (None, true, _) => tag("Paused", Tone::Neutral),
        (None, false, true) => tag("Finished", Tone::Success),
        (None, false, false) => tag(transfer.state.clone(), Tone::Info),
    };
    let stats = [
        format!(
            "{} of {}",
            fmt_bytes(transfer.downloaded_bytes),
            fmt_bytes(transfer.total_bytes)
        ),
        format!("↓ {}", fmt_speed(transfer.down_speed)),
        format!("↑ {}", fmt_speed(transfer.up_speed)),
        format!("{} peers", transfer.peers),
    ];
    let (id, paused, name) = (transfer.id, transfer.paused, transfer.name.clone());
    panel()
        .key(format!("p2p-{id}"))
        .padding(18.0)
        .gap(12.0)
        .child(
            row()
                .gap(12.0)
                .center_y()
                .child(
                    text(transfer.name.clone())
                        .font(ty::LABEL)
                        .color(th.text)
                        .truncate()
                        .grow(1.0)
                        .shrink(),
                )
                .child(state),
        )
        .child(progress(
            transfer.progress,
            6.0,
            th.raised2,
            if transfer.finished {
                th.success
            } else {
                th.accent
            },
        ))
        .child(
            row()
                .gap(16.0)
                .flex_wrap()
                .center_y()
                .justify_between()
                .child(
                    row()
                        .gap(18.0)
                        .flex_wrap()
                        .children(stats.map(|s| text(s).font(ty::CAPTION).color(th.muted))),
                )
                .child(
                    row()
                        .gap(8.0)
                        .child(
                            Button::new(if paused { "Resume" } else { "Pause" })
                                .with_icon(if paused { &icons::PLAY } else { &icons::PAUSE })
                                .size(Size::Small)
                                .on_press(move |s: &mut App, _| {
                                    s.transfer_command(
                                        id,
                                        if paused {
                                            Command::Resume
                                        } else {
                                            Command::Pause
                                        },
                                    )
                                })
                                .build(),
                        )
                        .child(
                            Button::new("Remove")
                                .with_icon(&icons::TRASH)
                                .variant(Variant::Ghost)
                                .size(Size::Small)
                                .on_press(move |s: &mut App, _| {
                                    s.downloads.confirm = Some((id, name.clone()))
                                })
                                .build(),
                        ),
                ),
        )
        .children(transfer.error.clone().map(error_text))
}

/// "Remove this download?", while one waits on the answer.
pub fn confirm_dialog(s: &App) -> Option<El> {
    let (id, name) = s.downloads.confirm.clone()?;
    let th = t();
    let delete = move |s: &mut App, _: &mut Tx| {
        s.downloads.confirm = None;
        s.transfer_command(id, Command::Remove { delete_files: true });
    };
    let dialog = col()
        .key("confirm-remove")
        .w(460.0)
        .padding(24.0)
        .gap(12.0)
        .radius(14.0)
        .fill(th.raised)
        .border(1.0, th.line)
        .box_shadow(float_shadow())
        .role("alertdialog")
        .label("Remove this download?")
        .modal(true, |s: &mut App| s.downloads.confirm = None)
        .transition(rune::Transition::scale(0.96).combined(rune::Transition::opacity()))
        .child(
            text("Remove this download?")
                .font(ty::HEADING)
                .color(th.text),
        )
        .child(
            text(format!(
                "“{name}” and its downloaded files will be permanently deleted."
            ))
            .font(ty::BODY)
            .color(th.muted)
            .wrap(),
        )
        .child(
            row()
                .gap(8.0)
                .pt(12.0)
                .justify_end()
                .child(
                    Button::new("Cancel")
                        .variant(Variant::Ghost)
                        .on_press(|s: &mut App, _| s.downloads.confirm = None)
                        .build(),
                )
                .child(
                    Button::new("Delete download")
                        .variant(Variant::Danger)
                        .on_press(delete)
                        .build(),
                ),
        );
    Some(
        el().key("confirm-layer")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .center()
            .fill(Color::BLACK.alpha(0.55))
            .transition(rune::Transition::opacity())
            .child(dialog),
    )
}

#[cfg(test)]
fn fixture() -> TransferInfo {
    TransferInfo {
        id: 7,
        name: "A long title ".repeat(12),
        state: "live".into(),
        error: None,
        progress: 0.5,
        downloaded_bytes: 5_000_000_000,
        total_bytes: 10_000_000_000,
        down_speed: 32.0,
        up_speed: 3.0,
        peers: 124,
        finished: false,
        paused: false,
    }
}

#[test]
fn transfers_are_read_only_while_their_tab_shows() {
    use crate::tests::{press, runtime, settle};

    let mut rt = runtime();
    rt.state.downloads.list.push(fixture());
    rt.update(|s, tx| s.act(crate::app::Action::Go(Page::Settings), tx));
    settle(&mut rt);
    assert_eq!(rt.state.downloads.list.len(), 1);
    // The idle engine has none, so reading it empties the list.
    press(&mut rt, "settings-tab-Downloads");
    assert!(rt.state.downloads.list.is_empty());
}

#[test]
fn transfer_actions_fit_settings_and_removal_can_be_cancelled() {
    use crate::tests::{press, runtime, settle};

    // Leave polling off so the idle engine doesn't replace this fixture.
    let mut rt = runtime();
    rt.poll = None;
    rt.set_viewport((960.0, 600.0), 1.0);
    rt.update(|app, tx| {
        app.nav.page = Page::Settings;
        app.settings.tab = SettingsTab::Downloads;
        app.downloads.list.push(fixture());
        tx.scroll_key_to("Transfers", crate::app::topbar::BAR_H);
    });
    settle(&mut rt);
    assert!(rt.find("Pause").is_some());
    rt.update(|s, _| s.downloads.list[0].paused = true);
    settle(&mut rt);
    assert!(rt.find("Resume").is_some());
    press(&mut rt, "Remove");
    assert_eq!(rt.state.downloads.confirm.as_ref().unwrap().0, 7);
    assert!(rt.find("Keep files").is_none());
    assert!(rt.find("Delete download").is_some());
    press(&mut rt, "Cancel");
    assert!(rt.state.downloads.confirm.is_none());
}

//! The user's other computers: sharing this library with them, and watching
//! from theirs. One that shares shows up on the others by name; pressing
//! Connect there asks the user here to allow it. Follow live changes on
//! connected peers and retry older or unavailable peers once a minute.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use rune::{Color, El, TextEdit, Tx, col, el, icon, row, text};
use rune_kit::TextInput;
use tokio::sync::oneshot;

use crate::app::settings::{SettingsTab, panel_row, switch};
use crate::app::theme::{float_shadow, t, ty};
use crate::app::widgets::{
    Button, Size, Variant, busy, error_text, muted, ruled, section, setting_row,
};
use crate::app::{App, Page, icons};

use rlex_core::server::{Ask, Event};
use rlex_core::sharing::{self, Computer, Device, Nearby};

const REFRESH_SECS: f64 = 60.0;
/// How often to look for computers that share, while their tab shows.
const LOOK_SECS: f64 = 5.0;

#[derive(Default)]
pub struct Computers {
    share_error: Option<String>,
    /// Computers waiting for the user to allow them, the longest first.
    asks: Vec<Ask>,
    /// Computers on this network that share, once looked for.
    nearby: Option<Vec<Nearby>>,
    /// When to look for them again, on the poll clock.
    look: f64,
    asking: Option<Asking>,
    address: TextEdit,
    code: TextEdit,
    connecting: bool,
    connect_error: Option<String>,
    /// By token: how many videos a computer shares, or why it can't be reached.
    found: HashMap<String, Result<usize, String>>,
    /// When to ask them again, on the poll clock; `None` before the first time.
    next: Option<f64>,
    loading: HashSet<String>,
    watching: HashMap<String, oneshot::Sender<()>>,
}

/// Waiting to be allowed by another computer.
struct Asking {
    computer: Nearby,
    number: u16,
    /// Dropped to give up.
    _keep: oneshot::Sender<()>,
}

impl App {
    /// Starts the server, or starts it again so it forgets a removed device.
    pub fn start_sharing(&mut self) {
        self.stop_sharing();
        let bg = self.bg.clone();
        let tell = move |event| bg.update(move |s, _| s.hear(event));
        if let Err(err) = self.sharing.start(tell) {
            self.computers.share_error = Some(format!("{err:#}"));
        }
    }

    fn hear(&mut self, event: Event) {
        match event {
            Event::LetIn(device) => self.let_in(device),
            Event::Asked(ask) => self.computers.asks.push(ask),
            Event::AskOver(id) => self.computers.asks.retain(|ask| ask.id != id),
        }
    }

    fn answer(&mut self, ask: u64, allow: bool) {
        self.computers.asks.retain(|a| a.id != ask);
        if let Some(active) = self.sharing.serving() {
            active.server.answer(ask, allow);
        }
    }

    fn let_in(&mut self, device: Device) {
        self.toast_success(format!("{} can now watch from here", device.name));
        if let Err(err) = self.sharing.allow_device(device) {
            self.toast_error(format!("{err:#}"));
        }
    }

    fn set_sharing(&mut self, on: bool) {
        if let Err(err) = self.sharing.set_enabled(on) {
            return self.toast_error(format!("{err:#}"));
        }
        if on {
            self.start_sharing();
        } else {
            self.stop_sharing();
        }
    }

    fn stop_sharing(&mut self) {
        self.sharing.stop();
        self.computers.asks.clear();
        self.computers.share_error = None;
    }

    fn remove_device(&mut self, token: &str) {
        if let Err(err) = self.sharing.remove_device(token) {
            self.toast_error(format!("{err:#}"));
        }
        if self.sharing.config().on {
            self.start_sharing();
        }
    }

    fn connect(&mut self) {
        if self.computers.connecting {
            return;
        }
        self.computers.connecting = true;
        self.computers.connect_error = None;
        let (address, code) = (
            self.computers.address.text.clone(),
            self.computers.code.text.clone(),
        );
        let work = async move { sharing::pair(&address, &code).await };
        self.bg.run(work, |s, paired, _| {
            s.computers.connecting = false;
            if s.connected(paired) {
                s.computers.address.clear();
                s.computers.code.clear();
            }
        });
    }

    /// Asks `computer` to let this one in, and waits for its user.
    fn ask(&mut self, computer: Nearby) {
        let number = rand::random_range(1000..10000);
        let (keep, given_up) = oneshot::channel::<()>();
        self.computers.connect_error = None;
        self.computers.asking = Some(Asking {
            computer: computer.clone(),
            number,
            _keep: keep,
        });
        let work = async move {
            tokio::select! {
                paired = sharing::ask(&computer, number) => Some(paired),
                _ = given_up => None,
            }
        };
        self.bg.run(work, |s, paired, _| {
            if let Some(paired) = paired {
                s.computers.asking = None;
                s.connected(paired);
            }
        });
    }

    /// Adds the computer that let this one in, or says why none did.
    fn connected(&mut self, paired: anyhow::Result<Computer>) -> bool {
        let added = paired.and_then(|computer| {
            let previous = self
                .prefs
                .settings()
                .computers
                .iter()
                .find(|c| c.addresses.first() == computer.addresses.first())
                .map(|c| c.token.clone());
            self.prefs.add_computer(computer.clone())?;
            if let Some(old) = previous {
                self.forget_library(&old);
            }
            Ok(computer)
        });
        match added {
            Ok(computer) => {
                self.toast_success(format!("Connected to {}", computer.name));
                self.load_computer(computer);
                true
            }
            Err(err) => {
                self.computers.connect_error = Some(format!("{err:#}"));
                false
            }
        }
    }

    /// Looks for computers that share, every few seconds while their tab shows.
    pub fn look_for_computers(&mut self, clock: f64, tx: &mut Tx) {
        let showing =
            self.nav.page == Page::Settings && self.settings.tab == SettingsTab::Computers;
        if !self.started || !showing || self.player.is_some() {
            return;
        }
        if clock >= self.computers.look {
            self.computers.look = clock + LOOK_SECS;
            self.bg.run(sharing::nearby(), |s, nearby, _| {
                s.computers.nearby = Some(nearby);
            });
        }
        tx.wake_after(Duration::from_secs_f64(self.computers.look - clock));
    }

    fn load_computer(&mut self, computer: Computer) {
        let token = computer.token.clone();
        if self.computers.watching.contains_key(&token)
            || !self.computers.loading.insert(token.clone())
        {
            return;
        }
        let work = async move { sharing::list(&computer).await };
        self.bg.run(work, move |s, files, _| {
            s.computers.loading.remove(&token);
            // Removed while it was answering.
            if !s
                .prefs
                .settings()
                .computers
                .iter()
                .any(|c| c.token == token)
            {
                return;
            }
            let (files, found) = match files {
                Ok(sharing::Listing { files, changes }) => {
                    if let Some(changes) = changes {
                        s.watch_computer(token.clone(), changes);
                    }
                    let count = files.len();
                    (files, Ok(count))
                }
                Err(err) => (Vec::new(), Err(format!("{err:#}"))),
            };
            s.take_shared(&token, files);
            s.computers.found.insert(token, found);
        });
    }

    fn watch_computer(&mut self, token: String, changes: sharing::Changes) {
        let (cancel, cancelled) = oneshot::channel();
        self.computers.watching.insert(token.clone(), cancel);
        let bg = self.bg.clone();
        // This subscription lives beyond an individual frame or headless render.
        rlex_core::runtime::get().spawn(async move {
            tokio::select! {
                _ = cancelled => return,
                _ = changes.wait() => {}
            }
            bg.update(move |s, _| {
                s.computers.watching.remove(&token);
                if let Some(peer) = s
                    .prefs
                    .settings()
                    .computers
                    .iter()
                    .find(|c| c.token == token)
                {
                    s.load_computer(peer.clone());
                }
            });
        });
    }

    /// Keep older peers current and retry unavailable ones while browsing.
    pub fn refresh_computers(&mut self, clock: f64, tx: &mut Tx) {
        if !self.started || self.prefs.settings().computers.is_empty() || self.player.is_some() {
            return;
        }
        let mut next = self.computers.next.unwrap_or(clock);
        if clock >= next {
            next = clock + REFRESH_SECS;
            self.computers.next = Some(next);
            for computer in self.prefs.settings().computers.clone() {
                self.load_computer(computer);
            }
        }
        tx.wake_after(Duration::from_secs_f64(next - clock));
    }

    fn remove_computer(&mut self, token: &str) {
        if let Err(err) = self.prefs.remove_computer(token) {
            return self.toast_error(format!("{err:#}"));
        }
        self.forget_library(token);
    }

    fn forget_library(&mut self, token: &str) {
        self.computers.watching.remove(token);
        self.computers.found.remove(token);
        self.take_shared(token, Vec::new());
    }
}

pub fn settings(s: &App) -> El {
    let c = &s.computers;
    let sharing = &s.sharing.config();
    let computers = &s.prefs.settings().computers;
    let devices = sharing.devices.iter().enumerate().map(|(i, device)| {
        let token = device.token.clone();
        computer_row(
            i + 1,
            &device.name,
            text("Can watch from here").font(ty::SMALL).color(t().muted),
            move |s| s.remove_device(&token),
        )
    });
    let theirs = computers.iter().enumerate().map(|(i, computer)| {
        let status = match c.found.get(&computer.token) {
            None => busy("Connecting…"),
            Some(Ok(1)) => text("Connected, 1 video")
                .font(ty::SMALL)
                .color(t().success),
            Some(Ok(n)) => text(format!("Connected, {n} videos"))
                .font(ty::SMALL)
                .color(t().success),
            Some(Err(err)) => error_text(err.clone()),
        };
        let token = computer.token.clone();
        computer_row(i, &computer.name, status, move |s| {
            s.remove_computer(&token)
        })
    });
    section(
        "Other computers",
        col()
            .w_full()
            .gap(14.0)
            .child(muted(
                "Watch what's on another computer with Rlex, or let it watch what's here.",
            ))
            .child(ruled(std::iter::once(share_row(s)).chain(devices)))
            .children(c.share_error.clone().map(error_text))
            .child(
                text("Watch from another computer")
                    .font(ty::SUBHEAD)
                    .color(t().text)
                    .mt(10.0),
            )
            .child(nearby(
                c,
                computers,
                s.sharing.serving().map(|active| active.server.id()),
            ))
            .children(c.connect_error.clone().map(error_text))
            .child(muted("Not listed, or away from home? Enter what it shows."))
            .child(connect_form(c))
            .children((!computers.is_empty()).then(|| ruled(theirs))),
    )
}

/// The computers found on this network, to connect to.
fn nearby(c: &Computers, connected: &[Computer], own: Option<u64>) -> El {
    if let Some(asking) = &c.asking {
        let name = &asking.computer.name;
        return ruled([panel_row(0)
            .child(icon(&icons::MONITOR, 18.0).color(t().muted))
            .child(
                col()
                    .gap(4.0)
                    .grow(1.0)
                    .shrink()
                    .child(
                        text(format!("Press Allow on {name}"))
                            .font(ty::LABEL)
                            .color(t().text),
                    )
                    .child(busy(format!("It shows the number {}", asking.number))),
            )
            .child(
                Button::new("Cancel")
                    .variant(Variant::Ghost)
                    .size(Size::Small)
                    .on_press(|s: &mut App, _| s.computers.asking = None)
                    .build(),
            )]);
    }
    let Some(found) = &c.nearby else {
        return busy("Looking for computers that share…");
    };

    let mut others = found
        .iter()
        .filter(|n| Some(n.id) != own)
        .filter(|n| !connected.iter().any(|c| c.addresses.contains(&n.address)))
        .peekable();
    if others.peek().is_none() {
        return muted(
            "Nothing else is sharing on this network. On the computer with the videos, turn on Share this library in Settings → Computers.",
        );
    }
    ruled(others.enumerate().map(|(i, computer)| {
        let ask = computer.clone();
        panel_row(i)
            .child(icon(&icons::MONITOR, 18.0).color(t().muted))
            .child(
                text(computer.name.clone())
                    .font(ty::LABEL)
                    .color(t().text)
                    .truncate()
                    .grow(1.0)
                    .shrink(),
            )
            .child(
                Button::new("Connect")
                    .help(format!("Connect to {}", computer.name))
                    .size(Size::Small)
                    .on_press(move |s: &mut App, _| s.ask(ask.clone()))
                    .build(),
            )
    }))
}

/// "Let this computer watch from here?", while one waits on the answer.
pub fn ask_dialog(s: &App) -> Option<El> {
    let ask = s.computers.asks.first()?;
    let id = ask.id;
    let th = t();
    let title = format!("Let {} watch from here?", ask.name);
    let dialog = col()
        .key(format!("ask-{id}"))
        .w(460.0)
        .padding(24.0)
        .gap(12.0)
        .radius(14.0)
        .fill(th.raised)
        .border(1.0, th.line)
        .box_shadow(float_shadow())
        .role("alertdialog")
        .label(title.clone())
        .modal(true, move |s: &mut App| s.answer(id, false))
        .transition(rune::Transition::scale(0.96).combined(rune::Transition::opacity()))
        .child(text(title).font(ty::HEADING).color(th.text).wrap())
        .child(
            text("It will see your library and play the videos in it. Allow it only if it shows this number too:")
                .font(ty::BODY)
                .color(th.muted)
                .wrap(),
        )
        .child(text(ask.number.to_string()).font(ty::HEADING).color(th.text))
        .child(
            row()
                .gap(8.0)
                .pt(12.0)
                .justify_end()
                .child(
                    Button::new("Don't allow")
                        .variant(Variant::Ghost)
                        .on_press(move |s: &mut App, _| s.answer(id, false))
                        .build(),
                )
                .child(
                    Button::new("Allow")
                        .variant(Variant::Accent)
                        .on_press(move |s: &mut App, _| s.answer(id, true))
                        .build(),
                ),
        );
    Some(
        el().key("ask-layer")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .center()
            .fill(Color::BLACK.alpha(0.55))
            .transition(rune::Transition::opacity())
            .child(dialog),
    )
}

fn share_row(s: &App) -> El {
    let on = s.sharing.config().on;
    let port = s.sharing.config().port;
    let what = match s.sharing.serving() {
        Some(serving) => col()
            .gap(8.0)
            .child(muted(
                "On the other computer, open Settings → Computers, find this one and press Connect. If it isn't listed there, enter:",
            ))
            .child(muted(if cfg!(windows) {
                "If Windows asks about Rlex, choose Allow. Otherwise it keeps other computers out.".to_string()
            } else {
                format!("If they can't find or reach it, let port {port} through this computer's firewall.")
            }))
            .child(
                row()
                    .gap(28.0)
                    .flex_wrap()
                    .child(shown("Address", with_port(&serving.address, port)))
                    .children(
                        serving
                            .tailscale
                            .as_ref()
                            .map(|a| shown("Or over Tailscale", with_port(a, port))),
                    )
                    .child(shown("Code", with_dash(&serving.server.code()))),
            ),
        None => muted("Other computers can't see this library."),
    };
    let toggle = switch("Share this library", on, move |s| s.set_sharing(!on));
    setting_row("Share this library", Some(what), toggle)
}

fn with_dash(code: &str) -> String {
    match code.split_at_checked(4) {
        Some((start, end)) => format!("{start}-{end}"),
        None => code.to_string(),
    }
}

fn with_port(address: &str, port: u16) -> String {
    if port == sharing::PORT {
        address.to_string()
    } else {
        format!("{address}:{port}")
    }
}

/// A value to read off this screen and type into another.
fn shown(label: &'static str, value: String) -> El {
    col()
        .key(label)
        .gap(2.0)
        .child(text(label).font(ty::CAPTION).color(t().muted))
        .child(text(value).font(ty::MONO).color(t().text).selectable(true))
}

fn connect_form(c: &Computers) -> El {
    let th = t();
    row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            TextInput::new(&c.address)
                .placeholder("Address, like 192.168.0.5")
                .label("Its address")
                .width(None)
                .height(34.0)
                .disabled(c.connecting)
                .on_edit(|s: &mut App| &mut s.computers.address)
                .on_change(|s: &mut App, _| s.computers.connect_error = None)
                .on_submit(|s: &mut App, _| s.connect())
                .build(&th.kit)
                .grow(1.0),
        )
        .child(
            TextInput::new(&c.code)
                .placeholder("Code")
                .label("Its code")
                .width(Some(150.0))
                .height(34.0)
                .disabled(c.connecting)
                .on_edit(|s: &mut App| &mut s.computers.code)
                .on_change(|s: &mut App, _| s.computers.connect_error = None)
                .on_submit(|s: &mut App, _| s.connect())
                .build(&th.kit),
        )
        .child(
            Button::new("Connect")
                .variant(Variant::Accent)
                .busy(c.connecting)
                .on_press(|s: &mut App, _| s.connect())
                .build(),
        )
}

fn computer_row(i: usize, name: &str, status: El, remove: impl Fn(&mut App) + 'static) -> El {
    panel_row(i)
        .child(icon(&icons::MONITOR, 18.0).color(t().muted))
        .child(
            col()
                .gap(4.0)
                .grow(1.0)
                .shrink()
                .child(
                    text(name.to_string())
                        .font(ty::LABEL)
                        .color(t().text)
                        .truncate(),
                )
                .child(status),
        )
        .child(
            Button::icon(&icons::TRASH, format!("Remove {name}"))
                .variant(Variant::Ghost)
                .size(Size::Small)
                .on_press(move |s: &mut App, _| remove(s))
                .build(),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::runtime;

    #[test]
    fn fallback_refresh_runs_on_home_without_restarting_when_navigating() {
        let mut rt = runtime();
        rt.update(|s, tx| {
            s.started = true;
            s.prefs
                .add_computer(Computer {
                    name: "den".into(),
                    addresses: vec!["192.0.2.1".into()],
                    token: "token".into(),
                })
                .unwrap();
            s.nav.page = Page::Home;
            s.refresh_computers(1.0, tx);
            assert_eq!(s.computers.next, Some(61.0));
            s.refresh_computers(60.0, tx);
            assert_eq!(s.computers.next, Some(61.0));
            s.refresh_computers(100.0, tx);
            assert_eq!(s.computers.next, Some(160.0));

            s.nav.page = Page::Library;
            s.refresh_computers(100.0, tx);
            assert_eq!(s.computers.next, Some(160.0));

            s.nav.page = Page::Settings;
            s.settings.tab = SettingsTab::Library;
            s.refresh_computers(200.0, tx);
            assert_eq!(s.computers.next, Some(260.0));
            s.settings.tab = SettingsTab::Computers;
            s.refresh_computers(200.0, tx);
            assert_eq!(s.computers.next, Some(260.0));
        });
    }
}

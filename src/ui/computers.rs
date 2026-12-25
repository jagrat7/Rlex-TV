//! The user's other computers: sharing this library with them, and watching
//! from theirs. Their files join the library's own once a minute, and leave
//! it while their computer can't be reached.

use std::collections::HashMap;
use std::time::Duration;

use rune::{El, TextEdit, Tx, col, icon, row, text};
use rune_kit::TextInput;

use super::settings::panel_row;
use super::theme::{t, ty};
use super::widgets::{Button, Size, Variant, busy, error_text, muted, ruled, section};
use super::{App, icons};
use crate::sharing::{self, Computer, Device, Event, Server};

const REFRESH_SECS: f64 = 60.0;

#[derive(Default)]
pub struct Computers {
    server: Option<Server>,
    /// Which server events belong to: a stopped one still reports its end.
    run: u64,
    invite: Option<Invite>,
    share_error: Option<String>,
    address: TextEdit,
    code: TextEdit,
    connecting: bool,
    connect_error: Option<String>,
    /// By token: how many videos a computer shares, or why it can't be reached.
    found: HashMap<String, Result<usize, String>>,
    /// When to ask them again, on the poll clock.
    next: f64,
}

/// Where others find this computer, and the code that lets the next one in.
struct Invite {
    address: String,
    tailscale: Option<String>,
    code: String,
}

impl App {
    /// Starts `rlex-share`, or starts it again so it forgets a removed device.
    pub fn start_sharing(&mut self) {
        let c = &mut self.computers;
        c.server = None;
        c.invite = None;
        c.share_error = None;
        c.run += 1;
        let (run, bg) = (c.run, self.bg.clone());
        let heard = move |event| bg.update(move |s, _| s.sharing_heard(run, event));
        // The server reads both files.
        self.save_sharing();
        self.core.save_library();
        match Server::start(self.core.sharing.port, heard) {
            Ok(server) => self.computers.server = Some(server),
            Err(err) => self.computers.share_error = Some(format!("{err:#}")),
        }
    }

    fn sharing_heard(&mut self, run: u64, event: Event) {
        if run != self.computers.run {
            return;
        }
        match event {
            Event::Listening { addresses, code } => {
                let code = with_dash(&code);
                let address = sharing::home_address(&addresses).unwrap_or_default();
                let tailscale =
                    sharing::tailscale_address(&addresses).filter(|other| *other != address);
                self.computers.invite = Some(Invite {
                    address,
                    tailscale,
                    code,
                });
            }
            Event::Paired { name, token, code } => {
                if let Some(invite) = &mut self.computers.invite {
                    invite.code = with_dash(&code);
                }
                self.toast_success(format!("{name} can now watch from here"));
                self.core.sharing.devices.push(Device { name, token });
                self.save_sharing();
            }
            Event::Stopped(why) => {
                self.computers.server = None;
                self.computers.invite = None;
                self.computers.share_error = Some(format!("Sharing stopped. {why}"));
            }
        }
    }

    fn set_sharing(&mut self, on: bool) {
        self.core.sharing.on = on;
        if on {
            return self.start_sharing();
        }
        self.save_sharing();
        let run = self.computers.run + 1;
        self.computers.server = None;
        self.computers.invite = None;
        self.computers.share_error = None;
        self.computers.run = run;
    }

    fn save_sharing(&mut self) {
        if let Err(err) = self.core.save_sharing() {
            self.toast_error(format!("{err:#}"));
        }
    }

    fn remove_device(&mut self, token: &str) {
        self.core.sharing.devices.retain(|d| d.token != token);
        if self.core.sharing.on {
            self.start_sharing();
        } else {
            self.save_sharing();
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
            let added = paired.and_then(|computer| {
                s.core.add_computer(computer.clone())?;
                Ok(computer)
            });
            match added {
                Ok(computer) => {
                    s.computers.address.clear();
                    s.computers.code.clear();
                    s.toast_success(format!("Connected to {}", computer.name));
                    s.load_computer(computer);
                }
                Err(err) => s.computers.connect_error = Some(format!("{err:#}")),
            }
        });
    }

    fn load_computer(&mut self, computer: Computer) {
        let token = computer.token.clone();
        let work = async move { sharing::files(&computer).await };
        self.bg.run(work, move |s, files, _| {
            // Removed while it was answering.
            if !s.core.settings.computers.iter().any(|c| c.token == token) {
                return;
            }
            let (files, found) = match files {
                Ok(files) => {
                    let count = files.len();
                    (files, Ok(count))
                }
                Err(err) => (Vec::new(), Err(format!("{err:#}"))),
            };
            s.core.set_shared(&token, files);
            s.computers.found.insert(token, found);
        });
    }

    /// Asks the other computers what they share, once a minute.
    pub fn refresh_computers(&mut self, clock: f64, tx: &mut Tx) {
        if !self.started || self.core.settings.computers.is_empty() {
            return;
        }
        if clock >= self.computers.next {
            self.computers.next = clock + REFRESH_SECS;
            for computer in self.core.settings.computers.clone() {
                self.load_computer(computer);
            }
        }
        tx.wake_after(Duration::from_secs_f64(self.computers.next - clock));
    }

    fn remove_computer(&mut self, token: &str) {
        self.computers.found.remove(token);
        if let Err(err) = self.core.remove_computer(token) {
            self.toast_error(format!("{err:#}"));
        }
    }
}

pub fn settings(s: &App) -> El {
    let c = &s.computers;
    let sharing = &s.core.sharing;
    let computers = &s.core.settings.computers;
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
            .child(connect_form(c))
            .children(c.connect_error.clone().map(error_text))
            .children((!computers.is_empty()).then(|| ruled(theirs))),
    )
}

fn share_row(s: &App) -> El {
    let th = t();
    let on = s.core.sharing.on;
    let port = s.core.sharing.port;
    let what = match &s.computers.invite {
        Some(invite) => col()
            .gap(8.0)
            .child(muted(
                "On the other computer, go to Settings, then Other computers, and enter:",
            ))
            .child(
                row()
                    .gap(28.0)
                    .child(shown("Address", with_port(&invite.address, port)))
                    .children(
                        invite
                            .tailscale
                            .as_ref()
                            .map(|a| shown("Or over Tailscale", with_port(a, port))),
                    )
                    .child(shown("Code", invite.code.clone())),
            ),
        None if s.computers.server.is_some() => busy("Starting…"),
        None => muted("Other computers can't see this library."),
    };
    panel_row(0)
        .child(icon(&icons::MONITOR, 18.0).color(th.muted))
        .child(
            col()
                .gap(4.0)
                .grow(1.0)
                .shrink()
                .child(text("Share this library").font(ty::LABEL).color(th.text))
                .child(what),
        )
        .child(
            Button::new(if on { "Stop sharing" } else { "Start sharing" })
                .variant(if on {
                    Variant::Outline
                } else {
                    Variant::Accent
                })
                .size(Size::Small)
                .on_press(move |s: &mut App, _| s.set_sharing(!on))
                .build(),
        )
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

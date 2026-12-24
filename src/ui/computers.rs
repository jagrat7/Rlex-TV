//! The user's other computers: sharing this library with them.

use rune::{El, col, icon, row, text};

use super::settings::panel_row;
use super::theme::{t, ty};
use super::widgets::{Button, Size, Variant, busy, error_text, muted, ruled, section};
use super::{App, icons};
use crate::sharing::{self, Device, Event, Server};

#[derive(Default)]
pub struct Computers {
    server: Option<Server>,
    /// Which server events belong to: a stopped one still reports its end.
    run: u64,
    invite: Option<Invite>,
    share_error: Option<String>,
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
}

pub fn settings(s: &App) -> El {
    let c = &s.computers;
    let sharing = &s.core.sharing;
    let devices = sharing.devices.iter().enumerate().map(|(i, device)| {
        let token = device.token.clone();
        computer_row(
            i + 1,
            &device.name,
            text("Can watch from here").font(ty::SMALL).color(t().muted),
            move |s| s.remove_device(&token),
        )
    });
    section(
        "Other computers",
        col()
            .w_full()
            .gap(14.0)
            .child(muted("Let another computer with Rlex watch what's here."))
            .child(ruled(std::iter::once(share_row(s)).chain(devices)))
            .children(c.share_error.clone().map(error_text)),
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

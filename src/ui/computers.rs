//! The user's other computers: sharing this library with them.

use rune::{El, col, icon, row, text};

use super::settings::panel_row;
use super::theme::{t, ty};
use super::widgets::{Button, Size, Variant, error_text, muted, ruled, section};
use super::{App, icons};
use crate::library::Library;
use crate::server::{self, Server};
use crate::sharing::{self, Device};
use crate::store;

#[derive(Default)]
pub struct Computers {
    serving: Option<Serving>,
    share_error: Option<String>,
}

struct Serving {
    server: Server,
    /// Where others find this computer.
    address: String,
    tailscale: Option<String>,
}

impl App {
    /// Starts the server, or starts it again so it forgets a removed device.
    pub fn start_sharing(&mut self) {
        self.stop_sharing();
        let bg = self.bg.clone();
        let paired = move |device| bg.update(move |s, _| s.let_in(device));
        let sharing = &self.core.sharing;
        let server = Server::start(
            sharing.port,
            sharing.name.clone(),
            sharing.devices.clone(),
            store::data_dir().join(Library::FILE),
            paired,
        );
        match server {
            Ok(server) => {
                let addresses = server::addresses();
                let address = sharing::home_address(&addresses).unwrap_or_default();
                self.computers.serving = Some(Serving {
                    server,
                    tailscale: sharing::tailscale_address(&addresses).filter(|a| *a != address),
                    address,
                });
            }
            Err(err) => self.computers.share_error = Some(format!("{err:#}")),
        }
    }

    fn let_in(&mut self, device: Device) {
        self.toast_success(format!("{} can now watch from here", device.name));
        self.core.sharing.devices.push(device);
        self.save_sharing();
    }

    fn set_sharing(&mut self, on: bool) {
        self.core.sharing.on = on;
        self.save_sharing();
        if on {
            self.start_sharing();
        } else {
            self.stop_sharing();
        }
    }

    fn stop_sharing(&mut self) {
        self.computers.serving = None;
        self.computers.share_error = None;
    }

    fn save_sharing(&mut self) {
        if let Err(err) = self.core.save_sharing() {
            self.toast_error(format!("{err:#}"));
        }
    }

    fn remove_device(&mut self, token: &str) {
        self.core.sharing.devices.retain(|d| d.token != token);
        self.save_sharing();
        if self.core.sharing.on {
            self.start_sharing();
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
    let what = match &s.computers.serving {
        Some(serving) => col()
            .gap(8.0)
            .child(muted(
                "On the other computer, go to Settings, then Other computers, and enter:",
            ))
            .child(
                row()
                    .gap(28.0)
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

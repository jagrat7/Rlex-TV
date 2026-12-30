//! Rlex: a lean media center. Your folders, like Plex; Stremio addons and
//! torrent streaming, like Stremio; played right here.

// Without this, Windows opens a console beside the window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod addons;
mod awake;
mod cast;
mod instance;
mod library;
mod picture;
mod player;
mod ratings;
mod runtime;
mod server;
mod sharing;
mod state;
mod store;
mod torrent;
mod tracks;
mod ui;
mod watch;
#[cfg(windows)]
mod window_icon;

use instance::Claim;

fn main() {
    #[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--decode")) {
        player::worker();
    }
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(
        "info,librqbit=warn,librqbit_dht=warn,tracing=warn,zbus=warn,wgpu_hal=warn,naga=warn",
    ))
    .init();
    // Before anything reads the data folder. A headless render never writes to it.
    let instance = if rune::is_headless() {
        None
    } else {
        match instance::claim(&store::data_dir(), &activation_token()) {
            Ok(Claim::Ours(instance)) => Some(instance),
            Ok(Claim::Taken { answered: true }) => {
                log::info!("Rlex is already open; its window is coming to the front");
                return;
            }
            Ok(Claim::Taken { answered: false }) => {
                log::error!("Rlex is already open, but isn't answering");
                return;
            }
            Err(err) => {
                log::warn!("can't tell whether Rlex is already open: {err:#}");
                None
            }
        }
    };
    // Wayland compositors find the icon through the desktop entry with this id.
    rune::set_app_id("rlex");
    rune::prewarm_gpu();
    ui::run(instance);
}

/// What lets a window take the focus on Wayland (or X11), from whatever launched this.
fn activation_token() -> String {
    ["XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID"]
        .into_iter()
        .find_map(|name| std::env::var(name).ok())
        .unwrap_or_default()
}

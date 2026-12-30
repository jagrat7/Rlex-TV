//! Where Rlex keeps its files, and the small JSON documents it saves there.

use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::addons::Addon;
use crate::sharing::Computer;

/// User preferences: library folders, other computers, installed sources, the
/// download folder and the OMDb key.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub library_folders: Vec<PathBuf>,
    /// Computers whose libraries show up in this one.
    pub computers: Vec<Computer>,
    /// Stremio addons the user added. Rlex ships with none.
    pub addons: Vec<Addon>,
    pub download_dir: Option<PathBuf>,
    pub stream_cache: bool,
    pub cache_gb: Option<u64>,
    /// The user's own OMDb key, for Rotten Tomatoes and Metacritic scores.
    #[serde(default)]
    pub omdb_api_key: Option<String>,
    #[serde(default)]
    pub quick_play_movies: bool,
    #[serde(default)]
    pub quick_play_shows: bool,
}

impl Settings {
    pub fn download_dir(&self) -> PathBuf {
        self.download_dir.clone().unwrap_or_else(|| {
            dirs::download_dir()
                .or_else(dirs::home_dir)
                .unwrap_or_else(|| PathBuf::from("."))
                .join("Rlex")
        })
    }
}

pub fn data_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rlex")
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// Reads `name` from the data folder, or returns the default when it doesn't
/// exist yet. An unreadable file is moved aside rather than overwritten later.
pub fn load<T: DeserializeOwned + Default>(name: &str) -> T {
    let path = data_dir().join(name);
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|err| {
            let backup = path.with_extension(format!("broken-{}", now()));
            log::warn!(
                "{} is unreadable ({err}); keeping it as {}",
                path.display(),
                backup.display()
            );
            let _ = std::fs::rename(&path, &backup);
            T::default()
        }),
        Err(err) if err.kind() == ErrorKind::NotFound => T::default(),
        Err(err) => {
            log::warn!("can't read {}: {err}", path.display());
            T::default()
        }
    }
}

static READ_ONLY: AtomicBool = AtomicBool::new(false);

/// Stops [`save`] from writing anything, for headless renders: a preview reads
/// the real library and history but must never change them.
pub fn set_read_only() {
    READ_ONLY.store(true, Ordering::Relaxed);
}

/// Writes `value` to `name` in the data folder, replacing it atomically.
pub fn save<T: Serialize>(name: &str, value: &T) -> anyhow::Result<()> {
    if cfg!(test) || READ_ONLY.load(Ordering::Relaxed) {
        return Ok(());
    }
    let dir = data_dir();
    std::fs::create_dir_all(&dir)?;
    let tmp = dir.join(format!("{name}.tmp"));
    write_private(&tmp, &serde_json::to_vec_pretty(value)?)?;
    std::fs::rename(&tmp, dir.join(name))?;
    Ok(())
}

/// Only the user may read these files: some hold keys to other computers.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(bytes)
}

//! Where Rlex keeps its files, and the small JSON documents it saves there.

use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context as _;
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

/// A single profile. Clones keep the same root and write policy.
#[derive(Clone)]
pub struct Store {
    root: PathBuf,
    read_only: bool,
    #[cfg(any(test, feature = "test-support"))]
    _scratch: Option<std::sync::Arc<tempfile::TempDir>>,
}

impl Store {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            read_only: false,
            #[cfg(any(test, feature = "test-support"))]
            _scratch: None,
        }
    }

    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn temporary() -> Self {
        let dir = tempfile::tempdir().unwrap();
        Self {
            root: dir.path().to_owned(),
            read_only: false,
            _scratch: Some(dir.into()),
        }
    }

    pub(crate) fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Reads `name` from the data folder, or returns the default when it doesn't
    /// exist yet. An unreadable file is moved aside rather than overwritten later.
    pub(crate) fn load<T: DeserializeOwned + Default>(&self, name: &str) -> T {
        let path = self.root.join(name);
        match patiently(is_busy, || std::fs::read(&path)) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|err| {
                if self.read_only {
                    log::warn!("{} is unreadable ({err})", path.display());
                    return T::default();
                }
                let backup = path.with_extension(format!("broken-{}", now()));
                log::warn!(
                    "{} is unreadable ({err}); keeping it as {}",
                    path.display(),
                    backup.display()
                );
                std::fs::rename(&path, &backup).ok();
                T::default()
            }),
            Err(err) if err.kind() == ErrorKind::NotFound => T::default(),
            Err(err) => {
                log::warn!("can't read {}: {err}", path.display());
                T::default()
            }
        }
    }

    /// Writes `value` to `name` in the data folder, replacing it atomically.
    pub(crate) fn save<T: Serialize>(&self, name: &str, value: &T) -> anyhow::Result<()> {
        // Before the check, so what can't be written fails read-only too.
        let bytes = serde_json::to_vec_pretty(value)?;
        if self.read_only {
            return Ok(());
        }
        let dir = &self.root;
        std::fs::create_dir_all(dir)?;
        replace(&dir.join(name), &bytes).with_context(|| format!("can't write {name}"))
    }
}

/// Puts `bytes` where `path` is, all at once.
fn replace(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_added_extension("tmp");
    patiently(is_busy, || write_private(&tmp, bytes))?;
    rename(&tmp, path)
}

/// Renames a file or folder, waiting a moment for whatever has it open.
pub(crate) fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    patiently(is_busy, || std::fs::rename(from, to))
}

/// How long to wait before each new try, in milliseconds: a third of a second
/// in all, as the UI waits for it.
const TRY_AGAIN: [u64; 5] = [10, 20, 40, 80, 150];

/// Tries again while something else has the file open. On Windows a virus
/// scanner, the search indexer or a sync client opens a file the moment it's
/// written, and until it lets go nobody can replace it.
fn patiently<T>(
    busy: impl Fn(&std::io::Error) -> bool,
    mut attempt: impl FnMut() -> std::io::Result<T>,
) -> std::io::Result<T> {
    for wait in TRY_AGAIN {
        match attempt() {
            Err(err) if busy(&err) => std::thread::sleep(Duration::from_millis(wait)),
            result => return result,
        }
    }
    attempt()
}

/// Whether a file can't be used only because something else is using it.
fn is_busy(err: &std::io::Error) -> bool {
    // Access denied, a sharing violation, a lock violation, and a section of
    // the file mapped into memory.
    cfg!(windows) && matches!(err.raw_os_error(), Some(5 | 32 | 33 | 1224))
}

/// Only the user may read these files: some hold keys to other computers.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_a_file_something_else_has_open() {
        let busy = |err: &std::io::Error| err.kind() == ErrorKind::PermissionDenied;
        let mut left = 3;
        let saved = patiently(busy, || match left {
            0 => Ok("saved"),
            _ => {
                left -= 1;
                Err(ErrorKind::PermissionDenied.into())
            }
        });
        assert_eq!(saved.unwrap(), "saved");

        // Not forever, and not at all for anything else.
        let mut tries = 0;
        let mut fail = |kind: ErrorKind| {
            tries = 0;
            let result: std::io::Result<()> = patiently(busy, || {
                tries += 1;
                Err(kind.into())
            });
            (result.unwrap_err().kind(), tries)
        };
        assert_eq!(
            fail(ErrorKind::PermissionDenied),
            (ErrorKind::PermissionDenied, TRY_AGAIN.len() + 1)
        );
        assert_eq!(fail(ErrorKind::NotFound), (ErrorKind::NotFound, 1));
    }

    #[test]
    fn replaces_what_was_saved_before() {
        let dir = std::env::temp_dir().join(format!("rlex-store-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("matches.json");
        replace(&path, b"one").unwrap();

        // As a virus scanner would, for a moment, sharing it with nobody.
        #[cfg(windows)]
        let scanner = {
            use std::os::windows::fs::OpenOptionsExt as _;
            let mut options = std::fs::OpenOptions::new();
            let open = options.read(true).share_mode(0).open(&path).unwrap();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(80));
                drop(open);
            })
        };
        replace(&path, b"two").unwrap();
        #[cfg(windows)]
        scanner.join().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).ok();
    }
}

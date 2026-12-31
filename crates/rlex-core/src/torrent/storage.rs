//! Filesystem storage that materializes only selected, safe video files.
//!
//! librqbit's storage callback does not expose the torrent's selected files,
//! and its `output_folder` is crate-private. Rlex therefore plans the same
//! output folder itself before adding a torrent and remembers it in the
//! session folder. Restored torrents use that plan; a legacy torrent without
//! one falls back to treating every valid video as selected, but never uses a
//! non-video or unsafe torrent path on disk.
//!
//! Bytes belonging to unselected or non-video files are still needed to hash
//! boundary pieces. They go into sparse per-file fragments under the data
//! directory instead of being materialized under torrent-supplied names.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use anyhow::{Context as _, Result, ensure};
use librqbit::storage::{BoxStorageFactory, StorageFactory, StorageFactoryExt, TorrentStorage};
use librqbit::{ManagedTorrentShared, TorrentMetadata};
use serde::{Deserialize, Serialize};

use super::TorrentFile;

#[derive(Serialize, Deserialize)]
struct StoredLayout {
    sub_folder: String,
    selected: HashSet<usize>,
}

pub(super) struct LayoutEntry {
    pub sub_folder: String,
    pub selected: RwLock<HashSet<usize>>,
}

/// Torrent output-folder and selection plans, shared with storage instances.
pub(super) struct Layouts {
    root: PathBuf,
    fragments: PathBuf,
    file: PathBuf,
    entries: Mutex<HashMap<String, Arc<LayoutEntry>>>,
}

impl Layouts {
    pub fn load(root: PathBuf, session_dir: &Path) -> Arc<Self> {
        let file = session_dir.join("output-folders.json");
        let stored: HashMap<String, StoredLayout> = fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let entries = stored
            .into_iter()
            .map(|(hash, stored)| {
                (
                    hash,
                    Arc::new(LayoutEntry {
                        sub_folder: if stored.sub_folder.is_empty() {
                            String::new()
                        } else {
                            safe_component(&stored.sub_folder)
                        },
                        selected: RwLock::new(stored.selected),
                    }),
                )
            })
            .collect();
        Arc::new(Self {
            root,
            fragments: session_dir.join("fragments"),
            file,
            entries: Mutex::new(entries),
        })
    }


    pub fn get(&self, hash: &str) -> Option<Arc<LayoutEntry>> {
        self.entries.lock().unwrap().get(hash).cloned()
    }

    pub fn output(&self, entry: &LayoutEntry) -> PathBuf {
        self.output_for(&entry.sub_folder)
    }

    fn output_for(&self, sub_folder: &str) -> PathBuf {
        if sub_folder.is_empty() {
            self.root.clone()
        } else {
            self.root.join(sub_folder)
        }
    }

    /// Plans where a new torrent goes. A pre-existing selected video is never
    /// overwritten: that torrent gets a hash-qualified folder instead.
    pub fn plan(
        &self,
        hash: &str,
        torrent_name: Option<&str>,
        files: &[TorrentFile],
        index: usize,
    ) -> Arc<LayoutEntry> {
        if let Some(entry) = self.entries.lock().unwrap().get(hash) {
            return entry.clone();
        }
        let folder = folder_name(torrent_name, files);
        let normal_sub = if files.len() < 2 { String::new() } else { folder.clone() };
        let target = files.get(index).map(|file| {
            self.output_for(&normal_sub).join(&file.path)
        });
        let collides = target.is_some_and(|path| path.symlink_metadata().is_ok());
        let sub_folder = if collides {
            let short = hash.get(..8).unwrap_or(hash);
            format!("{folder} ({short})")
        } else {
            normal_sub
        };
        let entry = Arc::new(LayoutEntry {
            sub_folder,
            selected: RwLock::new(HashSet::from([index])),
        });
        self.entries
            .lock()
            .unwrap()
            .insert(hash.to_string(), entry.clone());
        self.save();
        entry
    }

    /// The layout used when librqbit opens storage. New torrents already have
    /// one from [`Self::plan`]; legacy torrents get a conservative inference.
    fn entry_for(
        &self,
        hash: &str,
        torrent_name: Option<&str>,
        files: &[TorrentFile],
    ) -> Arc<LayoutEntry> {
        if let Some(entry) = self.entries.lock().unwrap().get(hash) {
            return entry.clone();
        }
        let folder = folder_name(torrent_name, files);
        let sub_folder = if files.len() < 2 { String::new() } else { folder };
        let selected = files
            .iter()
            .enumerate()
            .filter(|(_, file)| file.valid_video())
            .map(|(index, _)| index)
            .collect();
        let entry = Arc::new(LayoutEntry {
            sub_folder,
            selected: RwLock::new(selected),
        });
        self.entries
            .lock()
            .unwrap()
            .insert(hash.to_string(), entry.clone());
        self.save();
        entry
    }

    pub fn set_selected(&self, hash: &str, selected: HashSet<usize>) {
        let entry = self.entries.lock().unwrap().get(hash).cloned();
        if let Some(entry) = entry {
            *entry.selected.write().unwrap() = selected;
            self.save();
        }
    }

    pub fn fragment(&self, hash: &str, index: usize) -> PathBuf {
        self.fragments.join(format!("{hash}-{index}.part"))
    }

    fn save(&self) {
        let stored: HashMap<String, StoredLayout> = self
            .entries
            .lock()
            .unwrap()
            .iter()
            .map(|(hash, entry)| {
                (
                    hash.clone(),
                    StoredLayout {
                        sub_folder: entry.sub_folder.clone(),
                        selected: entry.selected.read().unwrap().clone(),
                    },
                )
            })
            .collect();
        let result = (|| -> Result<()> {
            let dir = self.file.parent().context("layout file has no parent")?;
            fs::create_dir_all(dir)?;
            let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
            tmp.write_all(&serde_json::to_vec(&stored)?)?;
            tmp.persist(&self.file)?;
            Ok(())
        })();
        if let Err(err) = result {
            log::warn!("couldn't save torrent output folders: {err:#}");
        }
    }
}

/// One filesystem-safe component for a torrent output folder.
fn safe_component(name: &str) -> String {
    let mut clean: String = name
        .chars()
        .map(|c| {
            if c.is_control()
                || matches!(
                    c,
                    ':' | '\\'
                        | '/'
                        | '\u{200e}'
                        | '\u{200f}'
                        | '\u{202a}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}'
                )
            {
                '-'
            } else {
                c
            }
        })
        .collect();
    clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    clean = clean.trim_end_matches(['.', ' ']).to_string();
    if clean.is_empty() {
        clean = "torrent".into();
    }
    let base = clean.split('.').next().unwrap_or(&clean).to_ascii_uppercase();
    if matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (base.len() == 4
            && (base.starts_with("COM") || base.starts_with("LPT"))
            && base.as_bytes()[3].is_ascii_digit()
            && base.as_bytes()[3] != b'0')
    {
        clean.insert(0, '_');
    }
    clean
}

fn folder_name(torrent_name: Option<&str>, files: &[TorrentFile]) -> String {
    let fallback = files
        .iter()
        .max_by_key(|file| file.len)
        .and_then(|file| file.path.file_stem())
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "torrent".into());
    safe_component(torrent_name.unwrap_or(&fallback))
}

type OpenEntries = Vec<Arc<Mutex<OpenEntry>>>;

#[derive(Clone)]
pub(super) struct VideoOnly {
    layouts: Arc<Layouts>,
    controls: Arc<Mutex<HashMap<String, OpenEntries>>>,
}

impl VideoOnly {
    pub fn new(layouts: Arc<Layouts>) -> Self {
        Self {
            layouts,
            controls: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Closes and removes one torrent file and its boundary fragment. This is
    /// used after first-byte verification rejects a file in an existing
    /// torrent; deleting through the open entries matters on Windows.
    pub fn remove_file(&self, hash: &str, index: usize) -> Result<()> {
        let entry = self
            .controls
            .lock()
            .unwrap()
            .get(hash)
            .and_then(|entries| entries.get(index).cloned())
            .context("file is not open in torrent storage")?;
        remove_entry(&entry)
    }
}

impl StorageFactory for VideoOnly {
    type Storage = Storage;

    fn create(&self, shared: &ManagedTorrentShared, metadata: &TorrentMetadata) -> Result<Storage> {
        let hash = shared.info_hash.as_string();
        let files = metadata
            .file_infos
            .iter()
            .map(|info| TorrentFile {
                path: info.relative_filename.clone(),
                len: info.len,
                symlink: info.attrs.symlink,
            })
            .collect::<Vec<_>>();
        let torrent_name = metadata.info.name().as_deref().map(str::to_string);
        let layout = self
            .layouts
            .entry_for(&hash, torrent_name.as_deref(), &files);
        let output = self.layouts.output(&layout);
        let entries = files
            .iter()
            .enumerate()
            .map(|(index, file)| {
                Arc::new(Mutex::new(OpenEntry {
                    real: output.join(&file.path),
                    fragment: self.layouts.fragment(&hash, index),
                    valid: file.valid_video(),
                    touched_real: false,
                    real_file: None,
                    fragment_file: None,
                }))
            })
            .collect::<Vec<_>>();
        self.controls
            .lock()
            .unwrap()
            .insert(hash.clone(), entries.clone());
        Ok(Storage {
            open: RwLock::new(true),
            output,
            entries: Arc::new(entries),
            layout,
        })
    }

    fn clone_box(&self) -> BoxStorageFactory {
        self.clone().boxed()
    }
}

struct OpenEntry {
    real: PathBuf,
    fragment: PathBuf,
    valid: bool,
    touched_real: bool,
    real_file: Option<File>,
    fragment_file: Option<File>,
}

#[derive(Clone, Copy)]
enum Target {
    Real,
    Fragment,
}

impl OpenEntry {
    fn path(&self, target: Target) -> &Path {
        match target {
            Target::Real => &self.real,
            Target::Fragment => &self.fragment,
        }
    }

    fn handle(&mut self, target: Target, create: bool) -> Result<&mut File> {
        let path = self.path(target).to_path_buf();
        let slot = match target {
            Target::Real => &mut self.real_file,
            Target::Fragment => &mut self.fragment_file,
        };
        if slot.is_none() {
            if create && let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            let file = File::options()
                .read(true)
                .write(true)
                .create(create)
                .truncate(false)
                .open(&path)
                .with_context(|| format!("couldn't open {}", path.display()))?;
            if create && matches!(target, Target::Real) {
                self.touched_real = true;
            }
            *slot = Some(file);
        } else if create && matches!(target, Target::Real) {
            self.touched_real = true;
        }
        Ok(slot.as_mut().unwrap())
    }
}

fn remove_entry(entry: &Arc<Mutex<OpenEntry>>) -> Result<()> {
    let (real, fragment, touched) = {
        let mut open = entry.lock().unwrap();
        open.real_file = None;
        open.fragment_file = None;
        (open.real.clone(), open.fragment.clone(), open.touched_real)
    };
    if touched && real.symlink_metadata().is_ok() {
        fs::remove_file(&real).with_context(|| format!("couldn't remove {}", real.display()))?;
    }
    if fragment.symlink_metadata().is_ok() {
        fs::remove_file(&fragment)
            .with_context(|| format!("couldn't remove {}", fragment.display()))?;
    }
    Ok(())
}

pub(super) struct Storage {
    open: RwLock<bool>,
    output: PathBuf,
    entries: Arc<Vec<Arc<Mutex<OpenEntry>>>>,
    layout: Arc<LayoutEntry>,
}

impl Storage {
    fn target(&self, index: usize) -> Result<Target> {
        let entry = self.entries.get(index).context("invalid torrent file")?;
        let open = entry.lock().unwrap();
        // A path that existed before this torrent touched it is someone's
        // file, not partial torrent data. Keep using the fragment rather than
        // overwriting it, even when the file is selected later.
        let real_is_safe = open.touched_real || !open.real.symlink_metadata().is_ok();
        Ok(if open.valid && real_is_safe && self.layout.selected.read().unwrap().contains(&index) {
            Target::Real
        } else {
            Target::Fragment
        })
    }

    fn with_file<R>(
        &self,
        index: usize,
        create: bool,
        use_file: impl FnOnce(&mut File) -> Result<R>,
    ) -> Result<R> {
        ensure!(*self.open.read().unwrap(), "storage closed");
        let target = self.target(index)?;
        let entry = self.entries.get(index).context("invalid torrent file")?;
        let mut open = entry.lock().unwrap();
        let file = open.handle(target, create)?;
        use_file(file)
    }
}

impl TorrentStorage for Storage {
    fn init(&mut self, _: &ManagedTorrentShared, _: &TorrentMetadata) -> Result<()> {
        fs::create_dir_all(&self.output)?;
        let selected = self.layout.selected.read().unwrap().clone();
        for (index, entry) in self.entries.iter().enumerate() {
            let valid = entry.lock().unwrap().valid;
            if selected.contains(&index) && valid {
                self.with_file(index, true, |_| Ok(()))?;
            }
        }
        Ok(())
    }

    fn pread_exact(&self, index: usize, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.with_file(index, false, |file| {
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(buf)?;
            Ok(())
        })
    }

    fn pwrite_all(&self, index: usize, offset: u64, buf: &[u8]) -> Result<()> {
        self.with_file(index, true, |file| {
            file.seek(SeekFrom::Start(offset))?;
            file.write_all(buf)?;
            Ok(())
        })
    }

    fn remove_file(&self, index: usize, _: &Path) -> Result<()> {
        let entry = self.entries.get(index).context("invalid torrent file")?;
        remove_entry(entry)
    }

    fn remove_directory_if_empty(&self, path: &Path) -> Result<()> {
        let path = self.output.join(path);
        if path.is_dir() && fs::read_dir(&path)?.next().is_none() {
            fs::remove_dir(path)?;
        }
        Ok(())
    }

    fn ensure_file_length(&self, index: usize, length: u64) -> Result<()> {
        self.with_file(index, true, |file| {
            file.set_len(length)?;
            Ok(())
        })
    }

    fn take(&self) -> Result<Box<dyn TorrentStorage>> {
        let mut open = self.open.write().unwrap();
        ensure!(*open, "storage already transferred");
        *open = false;
        Ok(Box::new(Self {
            open: RwLock::new(true),
            output: self.output.clone(),
            entries: self.entries.clone(),
            layout: self.layout.clone(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_names_are_safe_on_windows_too() {
        assert_eq!(safe_component("Show: A/B\\C"), "Show- A-B-C");
        assert_eq!(safe_component("CON"), "_CON");
        assert_eq!(safe_component("name...  "), "name");
        assert_eq!(safe_component(" \u{202e} "), "-");
    }

    #[test]
    fn an_existing_unrelated_file_is_never_touched() {
        let tmp = tempfile::tempdir().unwrap();
        let output = tmp.path().join("downloads");
        fs::create_dir_all(&output).unwrap();
        let real = output.join("film.mkv");
        fs::write(&real, b"mine").unwrap();
        let entry = Arc::new(LayoutEntry {
            sub_folder: String::new(),
            selected: RwLock::new(HashSet::from([0])),
        });
        let open_entry = Arc::new(Mutex::new(OpenEntry {
            real: real.clone(),
            fragment: tmp.path().join("fragment.part"),
            valid: true,
            touched_real: false,
            real_file: None,
            fragment_file: None,
        }));
        let storage = Storage {
            open: RwLock::new(true),
            output,
            entries: Arc::new(vec![open_entry]),
            layout: entry,
        };
        storage.pwrite_all(0, 0, b"torrent").unwrap();
        assert_eq!(fs::read(&real).unwrap(), b"mine");
        assert_eq!(fs::read(tmp.path().join("fragment.part")).unwrap(), b"torrent");
    }

    #[test]
    fn colliding_plans_get_a_hash_suffix() {
        let tmp = tempfile::tempdir().unwrap();
        let session = tmp.path().join("session");
        let layouts = Layouts::load(tmp.path().join("downloads"), &session);
        let files = vec![TorrentFile {
            path: PathBuf::from("film.mkv"),
            len: 10,
            symlink: false,
        }];
        fs::create_dir_all(tmp.path().join("downloads")).unwrap();
        fs::write(tmp.path().join("downloads/film.mkv"), b"mine").unwrap();
        let entry = layouts.plan(
            "0123456789abcdef0123456789abcdef01234567",
            Some("film"),
            &files,
            0,
        );
        assert_eq!(entry.sub_folder, "film (01234567)");
    }
}

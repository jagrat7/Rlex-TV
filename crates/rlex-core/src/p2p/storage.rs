//! Filesystem storage that materializes only selected, safe video files, and the
//! text of subtitle files that came with them.
//!
//! librqbit's storage callback does not expose the transfer's selected files,
//! and its `output_folder` is crate-private. Rlex therefore plans the same
//! output folder itself before adding a transfer and remembers it in the
//! session folder, with the files it made there. Restored transfers use that
//! plan; a legacy transfer without one falls back to treating every valid video
//! as selected and as its own, but never uses a non-video or unsafe transfer
//! path on disk.
//!
//! A file Rlex didn't make is somebody's: it's never written to or removed.
//!
//! Bytes belonging to unselected or non-video files are still needed to hash
//! boundary pieces. They go into sparse per-file fragments under the data
//! directory instead of being materialized under peer-supplied names. So do a
//! subtitle file's: [`VideoOnly::publish`] writes out its text once it's checked.

use std::any::TypeId;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{ErrorKind, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use anyhow::{Context as _, Result, ensure};
use librqbit::storage::filesystem::FilesystemStorageFactory;
use librqbit::storage::{BoxStorageFactory, StorageFactory, TorrentStorage};
use librqbit::{ManagedTorrentShared, TorrentMetadata};
use serde::{Deserialize, Serialize};

use super::P2pFile;
use super::contain::{resolve, resolve_with_parents};
use crate::media_verify;
use crate::subtitles::SubtitleText;

#[derive(Serialize, Deserialize)]
struct StoredLayout {
    sub_folder: String,
    selected: HashSet<usize>,
    #[serde(default)]
    ours: HashSet<usize>,
}

pub(super) struct LayoutEntry {
    pub sub_folder: String,
    pub selected: RwLock<HashSet<usize>>,
    /// The files this transfer made, which are its to write to and remove.
    ours: RwLock<HashSet<usize>>,
}

impl LayoutEntry {
    fn is_ours(&self, index: usize) -> bool {
        self.ours.read().unwrap().contains(&index)
    }
}

/// P2P output-folder and selection plans, shared with storage instances.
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
                        ours: RwLock::new(stored.ours),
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

    /// Plans where a new transfer goes. When its video's place is taken, or is
    /// somewhere a link leads, it gets a hash-qualified folder instead.
    pub fn plan(
        &self,
        hash: &str,
        transfer_name: Option<&str>,
        files: &[P2pFile],
        index: usize,
    ) -> Arc<LayoutEntry> {
        if let Some(entry) = self.get(hash) {
            // Left by a time it couldn't be added, maybe for another file.
            *entry.selected.write().unwrap() = HashSet::from([index]);
            self.save();
            return entry;
        }
        let folder = folder_name(transfer_name, files);
        let normal_sub = if files.len() < 2 {
            String::new()
        } else {
            folder.clone()
        };
        let collides = files.get(index).is_some_and(|file| {
            resolve(&self.root, &Path::new(&normal_sub).join(&file.path))
                .map_or(true, |path| path.symlink_metadata().is_ok())
        });
        let sub_folder = if collides {
            let short = hash.get(..8).unwrap_or(hash);
            format!("{folder} ({short})")
        } else {
            normal_sub
        };
        let entry = Arc::new(LayoutEntry {
            sub_folder,
            selected: RwLock::new(HashSet::from([index])),
            ours: RwLock::default(),
        });
        self.entries
            .lock()
            .unwrap()
            .insert(hash.to_string(), entry.clone());
        self.save();
        entry
    }

    /// The layout used when librqbit opens storage. New transfers already have
    /// one from [`Self::plan`]; legacy transfers get a conservative inference.
    fn entry_for(
        &self,
        hash: &str,
        transfer_name: Option<&str>,
        files: &[P2pFile],
    ) -> Arc<LayoutEntry> {
        if let Some(entry) = self.entries.lock().unwrap().get(hash) {
            return entry.clone();
        }
        let folder = folder_name(transfer_name, files);
        let sub_folder = if files.len() < 2 {
            String::new()
        } else {
            folder
        };
        let selected: HashSet<usize> = files
            .iter()
            .enumerate()
            .filter(|(_, file)| file.valid_video())
            .map(|(index, _)| index)
            .collect();
        let entry = Arc::new(LayoutEntry {
            sub_folder,
            ours: RwLock::new(selected.clone()),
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

    /// Forgets a removed transfer, so adding it again plans it afresh.
    fn forget(&self, hash: &str) {
        self.entries.lock().unwrap().remove(hash);
        self.save();
    }

    fn mark(&self, entry: &LayoutEntry, index: usize, ours: bool) {
        let mut files = entry.ours.write().unwrap();
        let changed = if ours {
            files.insert(index)
        } else {
            files.remove(&index)
        };
        drop(files);
        if changed {
            self.save();
        }
    }

    fn fragment(&self, hash: &str, index: usize) -> PathBuf {
        self.fragments.join(format!("{hash}-{index}.part"))
    }

    fn save(&self) {
        // Held until it's written, so an older list never replaces a newer one.
        let entries = self.entries.lock().unwrap();
        let stored: HashMap<String, StoredLayout> = entries
            .iter()
            .map(|(hash, entry)| {
                (
                    hash.clone(),
                    StoredLayout {
                        sub_folder: entry.sub_folder.clone(),
                        selected: entry.selected.read().unwrap().clone(),
                        ours: entry.ours.read().unwrap().clone(),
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
            log::warn!("couldn't save P2P output folders: {err:#}");
        }
    }
}

/// One filesystem-safe component for a transfer output folder.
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
        clean = "p2p".into();
    }
    if media_verify::is_windows_device(&clean) {
        clean.insert(0, '_');
    }
    clean
}

fn folder_name(transfer_name: Option<&str>, files: &[P2pFile]) -> String {
    let fallback = files
        .iter()
        .max_by_key(|file| file.len)
        .and_then(|file| file.path.file_stem())
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "p2p".into());
    safe_component(transfer_name.unwrap_or(&fallback))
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

    fn entry(&self, hash: &str, index: usize) -> Result<(Arc<LayoutEntry>, Arc<Mutex<OpenEntry>>)> {
        let layout = self.layouts.get(hash);
        let controls = self.controls.lock().unwrap();
        let open = controls.get(hash).and_then(|entries| entries.get(index));
        layout
            .zip(open.cloned())
            .context("file is not open in P2P storage")
    }

    /// Closes and removes one transfer file and its boundary fragment. This is
    /// used after first-byte verification rejects a file in an existing
    /// transfer; deleting through the open entries matters on Windows.
    pub fn remove_file(&self, hash: &str, index: usize) -> Result<()> {
        let (layout, open) = self.entry(hash, index)?;
        open.lock().unwrap().remove(index, &layout, &self.layouts)
    }

    /// Puts a subtitle file's checked `text` under the name it has in the transfer,
    /// next to the video. A file that's there already stays as it is.
    pub fn publish(&self, hash: &str, index: usize, text: &SubtitleText) -> Result<()> {
        let (layout, open) = self.entry(hash, index)?;
        // Held, so it isn't written while the transfer is being removed.
        let open = open.lock().unwrap();
        ensure!(open.subtitle, "not a subtitle file");
        // The transfer can have gone since.
        ensure!(self.layouts.get(hash).is_some(), "no such P2P transfer");
        let path = resolve_with_parents(&open.root, &open.relative)?;
        let mut file = match File::create_new(&path) {
            Err(err) if err.kind() == ErrorKind::AlreadyExists => return Ok(()),
            file => file.with_context(|| format!("couldn't create {}", path.display()))?,
        };
        self.layouts.mark(&layout, index, true);
        if let Err(err) = file.write_all(text.as_str().as_bytes()) {
            drop(file);
            fs::remove_file(&path).ok();
            self.layouts.mark(&layout, index, false);
            return Err(err).with_context(|| format!("couldn't write {}", path.display()));
        }
        Ok(())
    }

    /// Makes one more file a selected one. Boundary pieces may already have put
    /// part of it in its fragment, and the engine won't fetch those again, so
    /// that part moves into place first. Nothing reads or writes in between.
    pub fn select(&self, hash: &str, index: usize) -> Result<()> {
        let (layout, open) = self.entry(hash, index)?;
        let mut open = open.lock().unwrap();
        if open.valid && open.fragment.symlink_metadata().is_ok() {
            open.fragment_file = None;
            let real = resolve_with_parents(&open.root, &open.relative)?;
            if move_into(&open.fragment, &real)? {
                self.layouts.mark(&layout, index, true);
            }
        }
        layout.selected.write().unwrap().insert(index);
        drop(open);
        self.layouts.save();
        Ok(())
    }

    pub fn forget(&self, hash: &str) {
        self.controls.lock().unwrap().remove(hash);
        self.layouts.forget(hash);
    }
}

/// Moves a sparse file to `to`, unless something is already there.
fn move_into(from: &Path, to: &Path) -> Result<bool> {
    // Unlike renaming, this can't replace what's there.
    match fs::hard_link(from, to) {
        Ok(()) => {}
        Err(err) if err.kind() == ErrorKind::AlreadyExists => return Ok(false),
        // Another drive, or one without hard links.
        Err(_) => {
            let into = match File::create_new(to) {
                Ok(into) => into,
                Err(err) if err.kind() == ErrorKind::AlreadyExists => return Ok(false),
                Err(err) => {
                    return Err(err).with_context(|| format!("couldn't create {}", to.display()));
                }
            };
            if let Err(err) = copy_sparse(from, into) {
                fs::remove_file(to).ok();
                return Err(err).with_context(|| format!("couldn't fill {}", to.display()));
            }
        }
    }
    fs::remove_file(from).ok();
    Ok(true)
}

/// Copies what isn't zeros, leaving holes for the rest.
fn copy_sparse(from: &Path, mut into: File) -> std::io::Result<()> {
    let mut from = File::open(from)?;
    let mut chunk = vec![0; 1 << 20];
    let mut at = 0u64;
    loop {
        let n = from.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        if chunk[..n].iter().any(|b| *b != 0) {
            into.seek(SeekFrom::Start(at))?;
            into.write_all(&chunk[..n])?;
        }
        at += n as u64;
    }
    into.set_len(at)
}

impl StorageFactory for VideoOnly {
    type Storage = Box<dyn TorrentStorage>;

    fn create(
        &self,
        shared: &ManagedTorrentShared,
        metadata: &TorrentMetadata,
    ) -> Result<Self::Storage> {
        let hash = shared.info_hash.as_string();
        let files = metadata
            .file_infos
            .iter()
            .map(|info| {
                P2pFile::from_path(info.relative_filename.clone(), info.len, info.attrs.symlink)
            })
            .collect::<Vec<_>>();
        let transfer_name = metadata.info.name().as_deref().map(str::to_string);
        let layout = self
            .layouts
            .entry_for(&hash, transfer_name.as_deref(), &files);
        let output = PathBuf::from(&layout.sub_folder);
        let entries = files
            .iter()
            .enumerate()
            .map(|(index, file)| {
                Arc::new(Mutex::new(OpenEntry {
                    root: self.layouts.root.clone(),
                    relative: output.join(&file.path),
                    fragment: self.layouts.fragment(&hash, index),
                    valid: file.valid_video(),
                    subtitle: file.valid_subtitle(),
                    real_file: None,
                    fragment_file: None,
                }))
            })
            .collect::<Vec<_>>();
        self.controls
            .lock()
            .unwrap()
            .insert(hash.clone(), entries.clone());
        Ok(Box::new(Storage {
            open: RwLock::new(true),
            output,
            entries: Arc::new(entries),
            layout,
            layouts: self.layouts.clone(),
        }))
    }

    /// The engine only remembers transfers kept in its own plain-file storage,
    /// since it opens them with the session's default the next time. That is
    /// this one, and what it needs to know is in [`Layouts`].
    fn is_type_id(&self, id: TypeId) -> bool {
        id == TypeId::of::<FilesystemStorageFactory>() || id == TypeId::of::<Self>()
    }

    fn clone_box(&self) -> BoxStorageFactory {
        Box::new(self.clone())
    }
}

struct OpenEntry {
    root: PathBuf,
    /// Where it goes under `root`.
    relative: PathBuf,
    fragment: PathBuf,
    valid: bool,
    /// Whether it may be published as text, which never makes it `valid`.
    subtitle: bool,
    real_file: Option<File>,
    fragment_file: Option<File>,
}

fn existing() -> fs::OpenOptions {
    let mut options = File::options();
    options.read(true).write(true);
    options
}

impl OpenEntry {
    /// The video under its own name; `None` when that's somebody else's file,
    /// which then stays as it is.
    fn real(
        &mut self,
        index: usize,
        create: bool,
        layout: &LayoutEntry,
        layouts: &Layouts,
    ) -> Result<Option<&mut File>> {
        if self.real_file.is_none() {
            let path = resolve(&self.root, &self.relative)?;
            if !layout.is_ours(index) && path.symlink_metadata().is_ok() {
                return Ok(None);
            }
            let opened = match existing().open(&path) {
                Err(err) if err.kind() == ErrorKind::NotFound && create => {
                    let path = resolve_with_parents(&self.root, &self.relative)?;
                    // Fails if something got there first.
                    match existing().create_new(true).open(&path) {
                        Ok(file) => {
                            layouts.mark(layout, index, true);
                            Ok(file)
                        }
                        Err(err) if err.kind() == ErrorKind::AlreadyExists => return Ok(None),
                        Err(err) => Err(err),
                    }
                }
                opened => opened,
            };
            self.real_file =
                Some(opened.with_context(|| format!("couldn't open {}", path.display()))?);
        }
        Ok(self.real_file.as_mut())
    }

    fn fragment(&mut self, create: bool) -> Result<&mut File> {
        if self.fragment_file.is_none() {
            if create && let Some(parent) = self.fragment.parent() {
                fs::create_dir_all(parent)?;
            }
            let file = existing()
                .create(create)
                .truncate(false)
                .open(&self.fragment)
                .with_context(|| format!("couldn't open {}", self.fragment.display()))?;
            self.fragment_file = Some(file);
        }
        Ok(self.fragment_file.as_mut().expect("opened above"))
    }

    fn remove(&mut self, index: usize, layout: &LayoutEntry, layouts: &Layouts) -> Result<()> {
        self.real_file = None;
        self.fragment_file = None;
        let remove = |path: &Path| match fs::remove_file(path) {
            Err(err) if err.kind() != ErrorKind::NotFound => {
                Err(err).with_context(|| format!("couldn't remove {}", path.display()))
            }
            _ => Ok(()),
        };
        if layout.is_ours(index) {
            remove(&resolve(&self.root, &self.relative)?)?;
            layouts.mark(layout, index, false);
        }
        remove(&self.fragment)
    }
}

pub(super) struct Storage {
    open: RwLock<bool>,
    /// The transfer's own folder under the download folder, if it has one.
    output: PathBuf,
    entries: Arc<Vec<Arc<Mutex<OpenEntry>>>>,
    layout: Arc<LayoutEntry>,
    layouts: Arc<Layouts>,
}

impl Storage {
    fn with_file<R>(
        &self,
        index: usize,
        create: bool,
        use_file: impl FnOnce(&mut File) -> Result<R>,
    ) -> Result<R> {
        ensure!(*self.open.read().unwrap(), "storage closed");
        let entry = self.entries.get(index).context("invalid P2P file")?;
        let mut open = entry.lock().unwrap();
        if open.valid
            && self.layout.selected.read().unwrap().contains(&index)
            && let Some(file) = open.real(index, create, &self.layout, &self.layouts)?
        {
            return use_file(file);
        }
        use_file(open.fragment(create)?)
    }
}

impl TorrentStorage for Storage {
    fn init(&mut self, _: &ManagedTorrentShared, _: &TorrentMetadata) -> Result<()> {
        fs::create_dir_all(resolve(&self.layouts.root, &self.output)?)?;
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
        let entry = self.entries.get(index).context("invalid P2P file")?;
        let mut open = entry.lock().unwrap();
        open.remove(index, &self.layout, &self.layouts)
    }

    fn remove_directory_if_empty(&self, path: &Path) -> Result<()> {
        // On its own first: `path` can't climb out into the download folder.
        resolve(&self.layouts.root.join(&self.output), path)?;
        let path = resolve(&self.layouts.root, &self.output.join(path))?;
        // The download folder itself is the user's.
        if path == self.layouts.root {
            return Ok(());
        }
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
            layouts: self.layouts.clone(),
        }))
    }
}

#[cfg(test)]
mod tests;

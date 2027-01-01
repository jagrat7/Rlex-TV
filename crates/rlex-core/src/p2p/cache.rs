//! Each selected P2P file owns its metadata and numbered pieces. The engine
//! rechecks them on open, so a crash or partial eviction cannot leave stale
//! fast-resume bits. No download path or peer-supplied filename is used.
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use librqbit::storage::{BoxStorageFactory, StorageFactory, StorageFactoryExt, TorrentStorage};
use librqbit::{ManagedTorrentShared, TorrentMetadata};

use super::start::{self, within};
use crate::subtitles::Offer;

pub const GB: u64 = 1_000_000_000;
const RELEASE: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Item {
    pub key: String,
    pub name: String,
    pub bytes: u64,
    pub pinned: bool,
    pub active: bool,
}

pub struct Cache {
    root: PathBuf,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    active: HashSet<String>,
    limit: u64,
}

/// What the engine needs to open an entry again; its age is the last play's.
const DESCRIPTOR: &str = "source.p2p";
/// Its name up to v0.0.17.
const OLD_DESCRIPTOR: &str = "source.torrent";

/// Where the entry in `dir` has its descriptor, giving an old one its new name.
/// One that can't be renamed is used as it is.
fn descriptor(dir: &Path) -> PathBuf {
    let (new, old) = (dir.join(DESCRIPTOR), dir.join(OLD_DESCRIPTOR));
    if !new.exists() && old.exists() && fs::rename(&old, &new).is_err() {
        return old;
    }
    new
}

fn valid_key(key: &str) -> bool {
    key.split_once('-').is_some_and(|(hash, file)| {
        hash.len() == 40
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
            && file.parse::<usize>().is_ok()
    })
}

impl Cache {
    pub fn new(root: PathBuf, limit: u64) -> Arc<Self> {
        Arc::new(Self {
            root,
            state: Mutex::new(State {
                limit,
                ..Default::default()
            }),
        })
    }

    pub fn set_limit(&self, limit: u64) {
        self.state.lock().unwrap().limit = limit;
    }

    pub(super) fn metadata(&self, hash: &str) -> Option<Vec<u8>> {
        let _state = self.state.lock().unwrap();
        fs::read_dir(&self.root).ok()?.flatten().find_map(|entry| {
            let key = entry.file_name().into_string().ok()?;
            if !valid_key(&key) || !key.starts_with(hash) || !entry.file_type().ok()?.is_dir() {
                return None;
            }
            let bytes = fs::read(descriptor(&entry.path())).ok()?;
            (librqbit::torrent_from_bytes(&bytes)
                .ok()?
                .info_hash
                .as_string()
                == hash)
                .then_some(bytes)
        })
    }

    pub(super) fn acquire(
        self: &Arc<Self>,
        key: String,
        name: &str,
        metadata: &[u8],
    ) -> Result<Lease> {
        ensure!(valid_key(&key), "Invalid cache key");
        let mut state = self.state.lock().unwrap();
        ensure!(!state.active.contains(&key), "This stream is already open");
        fs::create_dir_all(&self.root)?;
        ensure!(self.root.symlink_metadata()?.is_dir(), "Invalid cache root");
        let dir = self.root.join(&key);
        let fresh = !descriptor(&dir).try_exists()?;
        fs::create_dir_all(&dir)?;
        ensure!(dir.symlink_metadata()?.is_dir(), "Invalid cache directory");
        // Replacing the descriptor also records the last play across restarts.
        for (file, bytes) in [("name", name.as_bytes()), (DESCRIPTOR, metadata)] {
            let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
            tmp.write_all(bytes)?;
            tmp.persist(dir.join(file))?;
        }
        state.active.insert(key.clone());
        Ok(Lease {
            cache: self.clone(),
            key,
            fresh,
        })
    }

    /// Waits for the last play of the same file to let go of it, which takes a
    /// moment after it's closed or given up on.
    async fn released(&self, key: &str) -> Result<()> {
        let busy = || self.state.lock().unwrap().active.contains(key);
        within(RELEASE, "This stream is already open", async {
            while busy() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Ok(())
        })
        .await
    }

    pub fn pin(&self, key: &str, pinned: bool) -> Result<()> {
        let _state = self.state.lock().unwrap();
        let dir = self.root.join(key);
        ensure!(
            valid_key(key) && dir.symlink_metadata()?.is_dir(),
            "Stream no longer cached"
        );
        let marker = dir.join("pinned");
        if pinned {
            File::create_new(marker)?;
        } else {
            fs::remove_file(marker)?;
        }
        Ok(())
    }

    /// Also runs at launch, after an interrupted playback. Only remove our own
    /// numbered pieces, never recursively delete a directory.
    pub fn trim(&self) -> Result<Vec<Item>> {
        let state = self.state.lock().unwrap();
        if !self.root.try_exists()? {
            return Ok(vec![]);
        }
        ensure!(self.root.symlink_metadata()?.is_dir(), "Invalid cache root");
        let mut entries = vec![];
        let mut total = 0u64;
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let key = entry.file_name().to_string_lossy().into_owned();
            if !valid_key(&key) || !entry.file_type()?.is_dir() {
                continue;
            }
            let dir = entry.path();
            let descriptor = descriptor(&dir);
            if !descriptor.try_exists()? {
                continue;
            }
            let played = descriptor.metadata()?.modified()?;
            let mut item = Item {
                pinned: dir.join("pinned").try_exists()?,
                active: state.active.contains(&key),
                name: fs::read_to_string(dir.join("name")).unwrap_or_else(|_| key.clone()),
                key,
                bytes: 0,
            };
            let mut pieces = vec![];
            for file in fs::read_dir(&dir)? {
                let file = file?;
                if !file.file_type()?.is_file() || !is_piece(&file.path()) {
                    continue;
                }
                let meta = file.metadata()?;
                item.bytes += meta.len();
                pieces.push((meta.modified()?, file.path(), meta.len()));
            }
            if !item.pinned {
                total += item.bytes;
            }
            entries.push((played, item, pieces));
        }
        entries.sort_by_key(|(played, _, _)| *played);
        let mut items = vec![];
        for (_, mut item, mut pieces) in entries {
            if !item.pinned && !item.active {
                if total > state.limit {
                    pieces.sort_unstable();
                    for (_, path, bytes) in pieces {
                        if total <= state.limit {
                            break;
                        }
                        fs::remove_file(path)?;
                        item.bytes -= bytes;
                        total -= bytes;
                    }
                }
                if item.bytes == 0 {
                    let dir = self.root.join(&item.key);
                    fs::remove_file(descriptor(&dir))?;
                    fs::remove_file(dir.join("name")).ok();
                    fs::remove_file(dir.join("verified")).ok();
                    fs::remove_dir(dir).ok();
                    continue;
                }
            }
            items.push(item);
        }
        items.reverse();
        Ok(items)
    }
}

fn is_piece(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "piece")
        && path
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.parse::<u32>().is_ok())
}

pub(super) struct Lease {
    cache: Arc<Cache>,
    key: String,
    /// Nothing of it was cached before.
    fresh: bool,
}

impl Lease {
    pub(super) fn factory(&self) -> BoxStorageFactory {
        Pieces(self.cache.root.join(&self.key)).boxed()
    }

    fn dir(&self) -> PathBuf {
        self.cache.root.join(&self.key)
    }

    /// Whether this very file was found to be a video. It stays so once its
    /// first piece is evicted, since the hash in the key fixes what's in it.
    fn verified(&self) -> bool {
        fs::read(self.dir().join("verified")).is_ok_and(|key| key == self.key.as_bytes())
    }

    fn mark_verified(&self) -> Result<()> {
        let mut tmp = tempfile::NamedTempFile::new_in(self.dir())?;
        tmp.write_all(self.key.as_bytes())?;
        tmp.persist(self.dir().join("verified"))?;
        Ok(())
    }

    /// Removes only cache-owned files after failed verification. User files
    /// that somehow ended up in the directory are still not touched.
    fn discard_unverified(&self) {
        let dir = self.dir();
        if let Ok(files) = fs::read_dir(&dir) {
            for file in files.flatten() {
                let path = file.path();
                let owned = is_piece(&path)
                    || matches!(
                        path.file_name().and_then(|name| name.to_str()),
                        Some(DESCRIPTOR | "name" | "verified" | "pinned")
                    );
                if owned {
                    fs::remove_file(&path).ok();
                }
            }
        }
        fs::remove_dir(dir).ok();
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.cache.state.lock().unwrap().active.remove(&self.key);
        if let Err(err) = self.cache.trim() {
            log::warn!("Couldn't trim stream cache: {err:#}");
        }
    }
}

#[derive(Clone)]
struct Pieces(PathBuf);

impl StorageFactory for Pieces {
    type Storage = Storage;
    fn clone_box(&self) -> BoxStorageFactory {
        self.clone().boxed()
    }
    fn create(&self, _: &ManagedTorrentShared, metadata: &TorrentMetadata) -> Result<Storage> {
        let mut present = std::collections::BTreeSet::new();
        for file in fs::read_dir(&self.0)? {
            let file = file?;
            let path = file.path();
            if is_piece(&path) {
                ensure!(file.file_type()?.is_file(), "Invalid cache piece");
                if let Some(index) = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .and_then(|s| s.parse::<u32>().ok())
                {
                    present.insert(index);
                }
            }
        }
        Ok(Storage {
            open: RwLock::new(true),
            dir: self.0.clone(),
            // Don't scan empty episodes preceding the selected file in a pack.
            files: metadata
                .file_infos
                .iter()
                .map(|f| {
                    let last = present.range(f.piece_range.clone()).next_back().copied();
                    (f.offset_in_torrent, last.map(u64::from))
                })
                .collect(),
            length: metadata.info.lengths().default_piece_length() as u64,
        })
    }
}

struct Storage {
    open: RwLock<bool>,
    dir: PathBuf,
    files: Arc<[(u64, Option<u64>)]>,
    length: u64,
}

impl Storage {
    fn position(&self, file: usize, offset: u64) -> Result<(u64, u64, PathBuf)> {
        let absolute = self.files.get(file).context("Invalid P2P file")?.0 + offset;
        let piece = absolute / self.length;
        Ok((
            piece,
            absolute % self.length,
            self.dir.join(format!("{piece}.piece")),
        ))
    }
}

impl TorrentStorage for Storage {
    fn init(&mut self, _: &ManagedTorrentShared, _: &TorrentMetadata) -> Result<()> {
        Ok(())
    }
    fn ensure_file_length(&self, _: usize, _: u64) -> Result<()> {
        Ok(())
    }
    fn remove_directory_if_empty(&self, _: &Path) -> Result<()> {
        Ok(())
    }
    fn remove_file(&self, _: usize, _: &Path) -> Result<()> {
        Ok(())
    }
    fn take(&self) -> Result<Box<dyn TorrentStorage>> {
        let mut open = self.open.write().unwrap();
        ensure!(*open, "Storage already transferred");
        *open = false;
        Ok(Box::new(Self {
            open: RwLock::new(true),
            dir: self.dir.clone(),
            files: self.files.clone(),
            length: self.length,
        }))
    }
    fn pread_exact(&self, file: usize, offset: u64, mut buf: &mut [u8]) -> Result<()> {
        let open = self.open.read().unwrap();
        ensure!(*open, "Storage closed");
        let (piece, pos, path) = self.position(file, offset)?;
        ensure!(pos + buf.len() as u64 <= self.length, "Read spans pieces");
        // librqbit stops checking a file at the first I/O error. Emulate
        // sparse holes up to the last retained piece so later data is reused.
        match File::open(path) {
            Ok(mut f) => {
                f.seek(SeekFrom::Start(pos))?;
                while !buf.is_empty() {
                    let n = f.read(buf)?;
                    if n == 0 {
                        break;
                    }
                    buf = &mut buf[n..];
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    && Some(piece) <= self.files[file].1 => {}
            Err(e) => return Err(e.into()),
        }
        buf.fill(0);
        Ok(())
    }

    fn pwrite_all(&self, file: usize, offset: u64, buf: &[u8]) -> Result<()> {
        let open = self.open.read().unwrap();
        ensure!(*open, "Storage closed");
        let (_, pos, path) = self.position(file, offset)?;
        ensure!(pos + buf.len() as u64 <= self.length, "Write spans pieces");
        let mut f = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)?;
        f.seek(SeekFrom::Start(pos))?;
        f.write_all(buf)?;
        Ok(())
    }
}

// A session scoped to the player keeps cached streams out of the persistent
// Downloads session (including when the same hash exists in both).
pub struct Playback {
    session: Arc<librqbit::Session>,
    server: Option<tokio::task::JoinHandle<()>>,
    maintenance: Option<tokio::task::JoinHandle<()>>,
    lease: Option<Lease>,
    /// What's playing: its transfer, the files in it, and which one it is.
    playing: Option<(Arc<librqbit::ManagedTorrent>, Vec<super::P2pFile>, usize)>,
}

impl Playback {
    /// The subtitles that came with the video. Only mpv gets them: the cache has
    /// them in its numbered pieces, as it does the video.
    pub fn subtitles(&self) -> impl Future<Output = Vec<Offer>> + Send + 'static {
        let playing = self.playing.clone();
        async move {
            let Some((handle, files, video)) = playing else {
                return Vec::new();
            };
            let wanted = super::subtitles::with_video(&files, video);
            let found = super::subtitles::read(&handle, &files, video, &wanted).await;
            found.into_iter().map(|(.., offer)| offer).collect()
        }
    }

    pub fn pin_state(&self) -> Option<(String, bool)> {
        let lease = self.lease.as_ref()?;
        let marker = lease.cache.root.join(&lease.key).join("pinned");
        Some((lease.key.clone(), marker.exists()))
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        if let Some(server) = self.server.take() {
            server.abort();
        }
        if let Some(task) = self.maintenance.take() {
            task.abort();
        }
        let session = self.session.clone();
        let lease = self.lease.take();
        crate::runtime::get().spawn(async move {
            session.stop().await;
            tokio::task::spawn_blocking(move || {
                if let Some(lease) = lease.filter(|lease| lease.fresh && !lease.verified()) {
                    lease.discard_unverified();
                }
            })
            .await
            .ok();
        });
    }
}

impl Cache {
    pub async fn stream(
        self: Arc<Self>,
        hash: &str,
        file: Option<usize>,
        filename: Option<&str>,
        trackers: &[String],
    ) -> Result<(String, Playback)> {
        let hash = hash.to_ascii_lowercase();
        super::unless_rejected(&hash, self.checked_stream(&hash, file, filename, trackers)).await
    }

    async fn checked_stream(
        self: Arc<Self>,
        hash: &str,
        file: Option<usize>,
        filename: Option<&str>,
        trackers: &[String],
    ) -> Result<(String, Playback)> {
        use librqbit::{AddTorrent, AddTorrentOptions, DhtSessionConfig, Session, SessionOptions};

        let session = Session::new_with_opts(
            self.root.clone(),
            SessionOptions {
                dht: (!cfg!(test)).then_some(DhtSessionConfig {
                    persistence: None,
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        let session = within(start::OPEN, start::ENGINE_STUCK, session).await?;
        let mut playback = Playback {
            session: session.clone(),
            server: None,
            maintenance: None,
            lease: None,
            playing: None,
        };
        let source = match self.metadata(hash) {
            Some(bytes) => AddTorrent::from_bytes(bytes),
            None => {
                let public = if cfg!(test) {
                    &[]
                } else {
                    start::PUBLIC_TRACKERS
                };
                AddTorrent::from_url(start::magnet(hash, trackers, public))
            }
        };
        let list = start::list(&session, source).await?;
        let files = list
            .info
            .iter_file_details()
            .map(|f| {
                super::P2pFile::from_components(
                    f.filename.to_pathbuf(),
                    f.filename.iter_components(),
                    f.len,
                    f.attrs().symlink,
                )
            })
            .collect::<Vec<_>>();
        let index = super::pick_file(&files, file, filename)?;
        let name = files[index].path.to_string_lossy();
        let key = format!("{}-{index}", list.info_hash.as_string());
        self.released(&key).await?;
        let lease = self.acquire(key, &name, &list.torrent_bytes)?;
        let factory = lease.factory();
        playback.lease = Some(lease);
        let mut wanted = super::subtitles::with_video(&files, index);
        wanted.push(index);
        let opened = async {
            let options = AddTorrentOptions {
                only_files: Some(wanted),
                storage_factory: Some(factory),
                overwrite: true,
                initial_peers: Some(list.seen_peers),
                trackers: Some(trackers.to_vec()),
                ..Default::default()
            };
            let handle = session
                .add_torrent(AddTorrent::from_bytes(list.torrent_bytes), Some(options))
                .await?
                .into_handle()
                .context("Couldn't open the cached P2P video")?;
            handle.wait_until_initialized().await?;
            Ok(handle)
        };
        let handle = within(start::OPEN, start::STILL_CHECKING, opened).await?;
        if !playback.lease.as_ref().is_some_and(Lease::verified) {
            let verified = super::verify_head(&handle, index, &files[index]).await;
            if let Err(err) = verified {
                if let Some(lease) = playback.lease.take() {
                    lease.discard_unverified();
                    drop(lease);
                }
                return Err(err);
            }
            if let Some(lease) = &playback.lease {
                lease.mark_verified()?;
            }
        }
        let (port, server) = super::Engine::serve(&session)?;
        playback.server = Some(server);
        // Retire older inactive entries as the current stream grows.
        playback.maintenance = Some(tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(10)).await;
                let cache = self.clone();
                if let Ok(Err(err)) = tokio::task::spawn_blocking(move || cache.trim()).await {
                    log::warn!("Couldn't trim stream cache: {err:#}");
                }
            }
        }));
        let leaf = files[index]
            .path
            .file_name()
            .context("Missing P2P filename")?
            .to_string_lossy();
        playback.playing = Some((handle.clone(), files.clone(), index));
        Ok((
            format!(
                "http://127.0.0.1:{port}/torrents/{}/stream/{index}/{}",
                handle.id(),
                urlencoding::encode(&leaf)
            ),
            playback,
        ))
    }
}

#[cfg(test)]
mod tests;

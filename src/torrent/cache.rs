//! Each selected torrent file owns its metadata and numbered pieces. The engine
//! rechecks them on open, so a crash or partial eviction cannot leave stale
//! fast-resume bits. No download path or torrent-supplied filename is used.
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, ensure};
use librqbit::storage::{BoxStorageFactory, StorageFactory, StorageFactoryExt, TorrentStorage};
use librqbit::{ManagedTorrentShared, TorrentMetadata};

pub const GB: u64 = 1_000_000_000;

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
            let bytes = fs::read(entry.path().join("source.torrent")).ok()?;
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
        let dir = self.root.join(&key);
        fs::create_dir_all(&dir)?;
        ensure!(dir.symlink_metadata()?.is_dir(), "Invalid cache directory");
        // Replacing the descriptor also records the last play across restarts.
        for (file, bytes) in [("name", name.as_bytes()), ("source.torrent", metadata)] {
            let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
            tmp.write_all(bytes)?;
            tmp.persist(dir.join(file))?;
        }
        state.active.insert(key.clone());
        Ok(Lease {
            cache: self.clone(),
            key,
        })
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
        let mut entries = vec![];
        let mut total = 0u64;
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let key = entry.file_name().to_string_lossy().into_owned();
            if !valid_key(&key) || !entry.file_type()?.is_dir() {
                continue;
            }
            let dir = entry.path();
            let descriptor = dir.join("source.torrent");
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
                    fs::remove_file(dir.join("source.torrent"))?;
                    let _ = fs::remove_file(dir.join("name"));
                    let _ = fs::remove_dir(dir);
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
}

impl Lease {
    pub(super) fn factory(&self) -> BoxStorageFactory {
        Pieces(self.cache.root.join(&self.key)).boxed()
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
        let mut last = None;
        for file in fs::read_dir(&self.0)? {
            let path = file?.path();
            if is_piece(&path) {
                last = last.max(
                    path.file_stem()
                        .and_then(|s| s.to_str())
                        .and_then(|s| s.parse::<u64>().ok()),
                );
            }
        }
        Ok(Storage {
            dir: self.0.clone(),
            offsets: metadata
                .file_infos
                .iter()
                .map(|f| f.offset_in_torrent)
                .collect(),
            length: metadata.info.lengths().default_piece_length() as u64,
            last,
        })
    }
}

#[derive(Clone)]
struct Storage {
    dir: PathBuf,
    offsets: Arc<[u64]>,
    length: u64,
    last: Option<u64>,
}

impl Storage {
    fn position(&self, file: usize, offset: u64) -> Result<(u64, u64, PathBuf)> {
        let absolute = self.offsets.get(file).context("Invalid torrent file")? + offset;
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
        Ok(Box::new(self.clone()))
    }
    fn pread_exact(&self, file: usize, offset: u64, mut buf: &mut [u8]) -> Result<()> {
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
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && Some(piece) <= self.last => {}
            Err(e) => return Err(e.into()),
        }
        buf.fill(0);
        Ok(())
    }

    fn pwrite_all(&self, file: usize, offset: u64, buf: &[u8]) -> Result<()> {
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

// A session scoped to the player keeps cached torrents out of the persistent
// Downloads session (including when the same hash exists in both).
pub struct Playback {
    session: Arc<librqbit::Session>,
    server: Option<tokio::task::JoinHandle<()>>,
    lease: Option<Lease>,
}

impl Drop for Playback {
    fn drop(&mut self) {
        if let Some(server) = self.server.take() {
            server.abort();
        }
        let session = self.session.clone();
        let lease = self.lease.take();
        crate::runtime::get().spawn(async move {
            session.stop().await;
            drop(lease);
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
        use librqbit::{
            AddTorrent, AddTorrentOptions, AddTorrentResponse, DhtSessionConfig, Session,
            SessionOptions,
        };

        let hash = hash.to_ascii_lowercase();
        let session = Session::new_with_opts(
            self.root.clone(),
            SessionOptions {
                dht: Some(DhtSessionConfig {
                    persistence: None,
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await?;
        let mut playback = Playback {
            session: session.clone(),
            server: None,
            lease: None,
        };
        let source = match self.metadata(&hash) {
            Some(bytes) => AddTorrent::from_bytes(bytes),
            None => AddTorrent::from_url(super::magnet(&hash, trackers)),
        };
        let AddTorrentResponse::ListOnly(list) = session
            .add_torrent(
                source,
                Some(AddTorrentOptions {
                    list_only: true,
                    ..Default::default()
                }),
            )
            .await?
        else {
            anyhow::bail!("Couldn't list torrent files")
        };
        let files = list
            .info
            .iter_file_details()
            .map(|f| (f.filename.to_pathbuf(), f.len))
            .collect::<Vec<_>>();
        let index = super::pick_file(&files, file, filename).context("The torrent has no files")?;
        let name = files[index].0.to_string_lossy();
        let key = format!("{}-{index}", list.info_hash.as_string());
        let lease = self.acquire(key, &name, &list.torrent_bytes)?;
        let factory = lease.factory();
        playback.lease = Some(lease);
        let handle = session
            .add_torrent(
                AddTorrent::from_bytes(list.torrent_bytes),
                Some(AddTorrentOptions {
                    only_files: Some(vec![index]),
                    storage_factory: Some(factory),
                    overwrite: true,
                    initial_peers: Some(list.seen_peers),
                    trackers: Some(trackers.to_vec()),
                    ..Default::default()
                }),
            )
            .await?
            .into_handle()
            .context("Couldn't open cached torrent")?;
        handle.wait_until_initialized().await?;
        let (port, server) = super::Engine::serve(&session)?;
        playback.server = Some(server);
        let leaf = files[index]
            .0
            .file_name()
            .context("Missing torrent filename")?
            .to_string_lossy();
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

//! Each selected torrent file owns its metadata and numbered pieces. The engine
//! rechecks them on open, so a crash or partial eviction cannot leave stale
//! fast-resume bits. No download path or torrent-supplied filename is used.
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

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
        fs::create_dir_all(&self.root)?;
        ensure!(self.root.symlink_metadata()?.is_dir(), "Invalid cache root");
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
}

impl Lease {
    pub(super) fn factory(&self) -> BoxStorageFactory {
        Pieces(self.cache.root.join(&self.key)).boxed()
    }

    fn dir(&self) -> PathBuf {
        self.cache.root.join(&self.key)
    }

    fn verified(&self) -> bool {
        self.dir().join("verified").is_file()
    }

    fn mark_verified(&self) -> Result<()> {
        fs::write(self.dir().join("verified"), b"")?;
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
                        Some("source.torrent" | "name" | "verified" | "pinned")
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
        let absolute = self.files.get(file).context("Invalid torrent file")?.0 + offset;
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

// A session scoped to the player keeps cached torrents out of the persistent
// Downloads session (including when the same hash exists in both).
pub struct Playback {
    session: Arc<librqbit::Session>,
    server: Option<tokio::task::JoinHandle<()>>,
    maintenance: Option<tokio::task::JoinHandle<()>>,
    lease: Option<Lease>,
}

impl Playback {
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
            tokio::task::spawn_blocking(move || drop(lease)).await.ok();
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
        if super::is_hash_rejected(&hash) {
            anyhow::bail!("This torrent was rejected as unsafe earlier in this session")
        }
        let session = Session::new_with_opts(
            self.root.clone(),
            SessionOptions {
                dht: (!cfg!(test)).then_some(DhtSessionConfig {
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
            maintenance: None,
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
            .map(|f| super::TorrentFile {
                path: f.filename.to_pathbuf(),
                len: f.len,
                symlink: f.attrs().symlink,
            })
            .collect::<Vec<_>>();
        let index = super::pick_file(&files, file, filename)?;
        let name = files[index].path.to_string_lossy();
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
        if !playback.lease.as_ref().is_some_and(Lease::verified) {
            let verified = super::verify_head(&handle, index, &files[index].path).await;
            if let Err(err) = verified {
                if err.downcast_ref::<crate::media_verify::Rejected>().is_some() {
                    super::reject_hash(&hash);
                }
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
                tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                let cache = self.clone();
                if let Ok(Err(err)) = tokio::task::spawn_blocking(move || cache.trim()).await {
                    log::warn!("Couldn't trim stream cache: {err:#}");
                }
            }
        }));
        let leaf = files[index]
            .path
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    fn key(file: usize) -> String {
        format!("{:040x}-{file}", 42)
    }

    fn stamp(path: &Path, seconds: u64) -> Result<()> {
        File::options()
            .write(true)
            .open(path)?
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))?;
        Ok(())
    }

    fn entry(cache: &Arc<Cache>, file: usize, sizes: &[usize]) -> Result<Lease> {
        let lease = cache.acquire(key(file), "episode", b"metadata")?;
        let dir = cache.root.join(&lease.key);
        for (i, &size) in sizes.iter().enumerate() {
            let path = dir.join(format!("{i}.piece"));
            fs::write(&path, vec![1; size])?;
            stamp(&path, i as u64 + 1)?;
        }
        stamp(&dir.join("source.torrent"), file as u64 + 1)?;
        Ok(lease)
    }

    #[test]
    fn oversized_stream_keeps_newest_pieces_after_playback() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let cache = Cache::new(tmp.path().join("cache"), 8);
        let active = entry(&cache, 0, &[4, 4, 4, 4])?;
        assert_eq!(cache.trim()?[0].bytes, 16);
        drop(active);
        assert_eq!(cache.trim()?[0].bytes, 8);
        let dir = cache.root.join(key(0));
        assert!(!dir.join("1.piece").exists());
        assert!(dir.join("2.piece").exists() && dir.join("3.piece").exists());
        Ok(())
    }

    #[test]
    fn restart_pins_resize_and_unpin_preserve_unrelated_files() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("cache");
        let download = tmp.path().join("download.mp4");
        fs::write(&download, b"explicit")?;
        let cache = Cache::new(root.clone(), 20);
        drop(entry(&cache, 0, &[8])?);
        drop(entry(&cache, 1, &[8])?);
        cache.pin(&key(0), true)?;
        drop(cache);
        let local = root.join(key(0)).join("local.mkv");
        fs::write(&local, b"local")?;
        let cache = Cache::new(root.clone(), 8);
        let items = cache.trim()?;
        assert_eq!(items.len(), 2);
        assert!(items[1].pinned);
        cache.pin(&key(0), false)?;
        assert_eq!(cache.trim()?[0].key, key(1));
        assert!(!root.join(key(0)).join("0.piece").exists());
        cache.set_limit(4);
        assert!(cache.trim()?.is_empty());
        assert_eq!(fs::read(local)?, b"local");
        assert_eq!(fs::read(download)?, b"explicit");
        assert!(cache.pin("../downloads", true).is_err());
        Ok(())
    }

    #[test]
    fn replay_promotes_the_older_episode() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let cache = Cache::new(tmp.path().to_owned(), 16);
        drop(entry(&cache, 0, &[8])?);
        drop(entry(&cache, 1, &[8])?);
        drop(cache.acquire(key(0), "replay", b"metadata")?);
        cache.set_limit(8);
        let items = cache.trim()?;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].key, key(0));
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn offline_restart_serves_retained_piece_after_a_hole() -> Result<()> {
        use librqbit::{CreateTorrentOptions, create_torrent, spawn_utils::BlockingSpawner};
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("cache");
        let source = tmp.path().join("episode.mkv");
        const N: usize = 16384;
        fs::write(&source, [vec![1; N], vec![2; N]].concat())?;
        let torrent = create_torrent(
            &source,
            CreateTorrentOptions {
                piece_length: Some(N as u32),
                ..Default::default()
            },
            &BlockingSpawner::new(2),
        )
        .await?;
        let hash = torrent.info_hash().as_string();
        let key = format!("{hash}-0");
        let cache = Cache::new(root.clone(), N as u64);
        let lease = cache.acquire(key.clone(), "episode.mkv", &torrent.as_bytes()?)?;
        let storage = Storage {
            dir: root.join(&key),
            open: RwLock::new(true),
            files: Arc::from([(0, None)]),
            length: N as u64,
        };
        storage.pwrite_all(0, 0, &vec![1; N])?;
        stamp(&storage.dir.join("0.piece"), 1)?;
        storage.pwrite_all(0, N as u64, &vec![2; N])?;
        drop(lease);
        drop(cache);
        fs::remove_file(source)?;
        assert!(!storage.dir.join("0.piece").exists());
        fs::write(root.join(&key).join("verified"), b"")?;
        let cache = Cache::new(root, N as u64);
        let (url, _playback) = tokio::time::timeout(
            Duration::from_secs(5),
            cache.stream(&hash, Some(0), None, &[]),
        )
        .await??;
        let response = reqwest::Client::new()
            .get(url)
            .header("Range", "bytes=16384-32767")
            .timeout(Duration::from_secs(5))
            .send()
            .await?;
        assert_eq!(response.status(), 206);
        assert_eq!(&response.bytes().await?[..], &vec![2; N]);
        Ok(())
    }

    #[tear_pbt::test(runs = 60)]
    fn prop_rolling_cache_preserves_pins_bounds_unpinned_and_keeps_decoys() {
        use std::collections::HashMap;
        use tear_pbt::prelude::*;

        #[derive(Clone, Debug)]
        enum Op {
            Write {
                slot: usize,
                pieces: Vec<usize>,
                pin_live: bool,
            },
            Pin {
                slot: usize,
                pinned: bool,
            },
            SetLimit(u64),
            Trim,
        }

        let op = gens::frequency([
            (
                3,
                gens::tuple((
                    gens::usize_range(0..=2),
                    gens::vec(gens::usize_range(1..=5), 1..=3),
                    gens::bool(),
                ))
                .map(|(slot, pieces, pin_live)| Op::Write {
                    slot,
                    pieces,
                    pin_live,
                }),
            ),
            (
                3,
                gens::tuple((gens::usize_range(0..=2), gens::bool()))
                    .map(|(slot, pinned)| Op::Pin { slot, pinned }),
            ),
            (2, gens::u64_range(0..=20).map(Op::SetLimit)),
            (1, gens::constant(Op::Trim)),
        ]);

        property(
            (gens::u64_range(4..=20), gens::vec(op, 2..=12)),
            |cx, (initial_limit, ops)| {
                let tmp = tempfile::tempdir().unwrap();
                let root = tmp.path().join("cache");
                fs::create_dir_all(&root).unwrap();
                let decoy_root = root.join("unrelated.mkv");
                fs::write(&decoy_root, b"keep-me").unwrap();

                let cache = Cache::new(root.clone(), initial_limit);
                let mut limit = initial_limit;
                let mut tick = 1u64;
                let mut pinned_bytes: HashMap<String, u64> = HashMap::new();

                for step in ops {
                    match step {
                        Op::Write {
                            slot,
                            pieces,
                            pin_live,
                        } => {
                            let k = key(slot);
                            let lease = cache.acquire(k.clone(), "ep", b"meta").unwrap();
                            let dir = root.join(&k);
                            let decoy = dir.join("keep.txt");
                            fs::write(&decoy, b"stay").unwrap();
                            for (i, size) in pieces.iter().enumerate() {
                                let path = dir.join(format!("{i}.piece"));
                                fs::write(&path, vec![7u8; *size]).unwrap();
                                tick += 1;
                                stamp(&path, tick).unwrap();
                            }
                            tick += 1;
                            stamp(&dir.join("source.torrent"), tick).unwrap();
                            if pin_live && !pinned_bytes.contains_key(&k) {
                                cache.pin(&k, true).unwrap();
                                cx.collect("pinned");
                            }
                            let during = cache.trim().unwrap();
                            let active = during.iter().find(|it| it.key == k && it.active);
                            prop_assert!(active.is_some(), "active lease {k} must not be evicted");
                            let active = active.unwrap();
                            if active.pinned {
                                pinned_bytes.insert(k.clone(), active.bytes);
                            }
                            drop(lease);
                        }
                        Op::Pin { slot, pinned } => {
                            let k = key(slot);
                            let before = cache.trim().unwrap();
                            if let Some(item) = before.iter().find(|it| it.key == k)
                                && item.pinned != pinned
                            {
                                cache.pin(&k, pinned).unwrap();
                                if pinned {
                                    pinned_bytes.insert(k, item.bytes);
                                    cx.collect("pinned");
                                } else {
                                    pinned_bytes.remove(&k);
                                    cx.collect("unpinned");
                                }
                            }
                        }
                        Op::SetLimit(new_limit) => {
                            limit = new_limit;
                            cache.set_limit(new_limit);
                        }
                        Op::Trim => {}
                    }

                    let items = cache.trim().unwrap();
                    let unpinned_total: u64 = items
                        .iter()
                        .filter(|it| !it.pinned)
                        .map(|it| it.bytes)
                        .sum();
                    prop_assert!(
                        unpinned_total <= limit,
                        "unpinned bytes {unpinned_total} exceeded limit {limit}"
                    );
                    for (k, expected) in &pinned_bytes {
                        let found = items.iter().find(|it| &it.key == k);
                        prop_assert!(found.is_some(), "pinned item {k} was evicted");
                        let found = found.unwrap();
                        prop_assert!(found.pinned);
                        prop_assert_eq!(found.bytes, *expected);
                    }
                    prop_assert_eq!(fs::read(&decoy_root).unwrap(), b"keep-me");
                    for slot in 0..=2 {
                        let decoy = root.join(key(slot)).join("keep.txt");
                        if decoy.parent().unwrap().exists() {
                            prop_assert_eq!(fs::read(&decoy).unwrap(), b"stay");
                        }
                    }
                }
            },
        )
        .cover("pinned", 25.0)
        .cover("unpinned", 5.0)
        .check();
    }
}

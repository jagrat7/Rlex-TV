//! The in-process BitTorrent engine (librqbit) and its local streaming server.
//!
//! A torrent stream is served over HTTP on localhost, so the system's video
//! player can open it like any URL. librqbit fetches the pieces the player
//! reads first, so playback starts long before the download finishes.

pub mod cache;
mod storage;

use std::collections::HashSet;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
#[cfg(test)]
use std::time::Duration;

use anyhow::{Context as _, anyhow, bail};
use librqbit::api::TorrentIdOrHash;
use librqbit::http_api::{HttpApi, HttpApiOptions};
use librqbit::storage::StorageFactoryExt as _;
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, Api, ManagedTorrent, Session,
    SessionOptions, SessionPersistenceConfig, TorrentStatsState,
};
use librqbit_dualstack_sockets::{BindOpts, TcpListener};
use tokio::io::AsyncReadExt as _;

use crate::media_verify::{self, Rejected};
use crate::store;

use storage::{Layouts, VideoOnly};

/// Info-hashes rejected during this process. Quick Play and later manual
/// attempts both consult the same in-memory session set.
static REJECTED_HASHES: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

pub fn is_hash_rejected(hash: &str) -> bool {
    REJECTED_HASHES
        .lock()
        .unwrap()
        .contains(&hash.to_ascii_lowercase())
}

pub fn reject_hash(hash: &str) {
    REJECTED_HASHES
        .lock()
        .unwrap()
        .insert(hash.to_ascii_lowercase());
}

#[derive(Clone, Debug)]
pub(super) struct TorrentFile {
    pub path: PathBuf,
    pub len: u64,
    pub symlink: bool,
}

impl TorrentFile {
    pub fn valid_video(&self) -> bool {
        !self.symlink && media_verify::validate_torrent_path(&self.path).is_ok()
    }
}

pub struct Engine {
    session: Arc<Session>,
    port: u16,
    layouts: Arc<Layouts>,
    storage: VideoOnly,
}

/// A torrent's state, for the downloads page.
#[derive(Clone, Debug, PartialEq)]
pub struct TorrentInfo {
    pub id: usize,
    pub name: String,
    /// `initializing`, `live`, `paused` or `error`.
    pub state: String,
    pub error: Option<String>,
    /// 0.0–1.0 of the selected files.
    pub progress: f32,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    /// MiB/s.
    pub down_speed: f64,
    pub up_speed: f64,
    pub peers: u32,
    pub finished: bool,
    pub paused: bool,
}

impl Engine {
    /// Starts the session (resuming torrents from last time) and the local
    /// streaming server. Must run on the Tokio runtime.
    pub async fn start(download_dir: PathBuf) -> anyhow::Result<Arc<Self>> {
        Self::start_in(download_dir, session_dir()).await
    }

    async fn start_in(download_dir: PathBuf, session_dir: PathBuf) -> anyhow::Result<Arc<Self>> {
        std::fs::create_dir_all(&download_dir)
            .with_context(|| format!("can't create {}", download_dir.display()))?;
        let layouts = Layouts::load(download_dir.clone(), &session_dir);
        let storage = VideoOnly::new(layouts.clone());
        let session = Session::new_with_opts(
            download_dir,
            SessionOptions {
                fastresume: true,
                persistence: Some(SessionPersistenceConfig::Json {
                    folder: Some(session_dir),
                }),
                default_storage_factory: Some(storage.clone().boxed()),
                ..Default::default()
            },
        )
        .await
        .context("couldn't start the P2P engine")?;

        let (port, _) = Self::serve(&session)?;
        Ok(Arc::new(Self {
            session,
            port,
            layouts,
            storage,
        }))
    }

    pub(super) fn serve(session: &Arc<Session>) -> anyhow::Result<(u16, tokio::task::JoinHandle<()>)> {
        let listener = TcpListener::bind_tcp(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            BindOpts {
                request_dualstack: false,
                ..Default::default()
            },
        )?;
        let port = listener.bind_addr().port();
        // Read-only: other local programs can read streams, but not add or delete torrents.
        let server = HttpApi::new(
            Api::new(session.clone(), None, None),
            Some(HttpApiOptions {
                read_only: true,
                ..Default::default()
            }),
        )
        .make_http_api_and_run(listener, None);
        let task = tokio::spawn(async move {
            if let Err(err) = server.await {
                log::error!("torrent streaming server stopped: {err:#}");
            }
        });
        log::info!("torrent streams served on 127.0.0.1:{port}");

        Ok((port, task))
    }

    /// Adds the torrent if needed, makes sure the wanted file is downloading,
    /// verifies its first bytes as a video container, and returns a URL a
    /// player can stream it from.
    pub async fn stream(
        &self,
        info_hash: &str,
        file_idx: Option<usize>,
        file_name: Option<&str>,
        trackers: &[String],
    ) -> anyhow::Result<String> {
        let info_hash = info_hash.to_lowercase();
        if is_hash_rejected(&info_hash) {
            bail!("This torrent was rejected as unsafe earlier in this session");
        }
        let (handle, added) = match self.find(&info_hash) {
            Some(handle) => (handle, false),
            None => (self.add(&info_hash, file_idx, file_name, trackers).await?, true),
        };
        handle.wait_until_initialized().await?;

        let files = handle.with_metadata(|m| {
            m.file_infos
                .iter()
                .map(|f| TorrentFile {
                    path: f.relative_filename.clone(),
                    len: f.len,
                    symlink: f.attrs.symlink,
                })
                .collect::<Vec<_>>()
        })?;
        let index = pick_file(&files, file_idx, file_name)?;
        self.select(&handle, &files, index).await?;
        if handle.is_paused() {
            self.session.unpause(&handle).await?;
        }

        if let Err(err) = verify_head(&handle, index, &files[index].path).await {
            if err.downcast_ref::<Rejected>().is_some() {
                reject_hash(&info_hash);
            }
            self.cleanup_failed_file(&handle, index, added).await;
            return Err(err);
        }

        let file_name = files[index]
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("file-{index}"));
        Ok(format!(
            "http://127.0.0.1:{}/torrents/{}/stream/{index}/{}",
            self.port,
            handle.id(),
            urlencoding::encode(&file_name)
        ))
    }

    /// Selects one more file. `only_files == None` is treated as no selection,
    /// never as every file: a legacy torrent must not start downloading its
    /// whole contents merely because one stream was requested.
    async fn select(
        &self,
        handle: &Arc<ManagedTorrent>,
        files: &[TorrentFile],
        index: usize,
    ) -> anyhow::Result<()> {
        let mut selected: HashSet<usize> = handle
            .only_files()
            .map(|only| only.into_iter().collect())
            .unwrap_or_default();
        if !selected.insert(index) {
            return Ok(());
        }
        self.migrate_fragment(handle, files, index);
        self.session.update_only_files(handle, &selected).await?;
        self.layouts
            .set_selected(handle.info_hash().as_string().as_str(), selected);
        Ok(())
    }

    /// Boundary pieces may already have part of a newly selected video in its
    /// fragment. Move that sparse file into place when the real name is free.
    fn migrate_fragment(&self, handle: &Arc<ManagedTorrent>, files: &[TorrentFile], index: usize) {
        let hash = handle.info_hash().as_string();
        let Some(entry) = self.layouts.get(&hash) else { return };
        let real = self.layouts.output(&entry).join(&files[index].path);
        let fragment = self.layouts.fragment(&hash, index);
        if !fragment.symlink_metadata().is_ok() || real.symlink_metadata().is_ok() {
            return;
        }
        let result = (|| -> anyhow::Result<()> {
            if let Some(parent) = real.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::rename(&fragment, &real)?;
            Ok(())
        })();
        if let Err(err) = result {
            log::warn!("couldn't move torrent fragment into place: {err:#}");
        }
    }

    async fn cleanup_failed_file(
        &self,
        handle: &Arc<ManagedTorrent>,
        index: usize,
        added: bool,
    ) {
        let hash = handle.info_hash().as_string();
        if added {
            if let Err(err) = self.session.delete(TorrentIdOrHash::Id(handle.id()), true).await {
                log::warn!("couldn't delete rejected torrent: {err:#}");
            }
            return;
        }
        let mut selected: HashSet<usize> = handle
            .only_files()
            .map(|only| only.into_iter().collect())
            .unwrap_or_default();
        selected.remove(&index);
        if let Err(err) = self.session.update_only_files(handle, &selected).await {
            log::warn!("couldn't deselect rejected torrent file: {err:#}");
        }
        self.layouts.set_selected(&hash, selected);
        if let Err(err) = self.storage.remove_file(&hash, index) {
            log::warn!("couldn't delete rejected torrent file: {err:#}");
        }
    }

    fn find(&self, info_hash: &str) -> Option<Arc<ManagedTorrent>> {
        self.session.with_torrents(|torrents| {
            torrents
                .map(|(_, handle)| handle)
                .find(|handle| handle.info_hash().as_string() == info_hash)
                .cloned()
        })
    }

    /// Lists first even when the source supplied a file index. Paths and
    /// attributes are validated before any download state or file is created;
    /// the second add reuses the bytes and peers the listing already found.
    async fn add(
        &self,
        info_hash: &str,
        file_idx: Option<usize>,
        file_name: Option<&str>,
        trackers: &[String],
    ) -> anyhow::Result<Arc<ManagedTorrent>> {
        let magnet = magnet(info_hash, trackers);
        let listed = self
            .session
            .add_torrent(
                AddTorrent::from_url(magnet),
                Some(AddTorrentOptions {
                    list_only: true,
                    ..Default::default()
                }),
            )
            .await?;
        let AddTorrentResponse::ListOnly(listed) = listed else {
            bail!("the engine didn't list the torrent's files");
        };
        let files: Vec<TorrentFile> = listed
            .info
            .iter_file_details()
            .map(|f| TorrentFile {
                path: f.filename.to_pathbuf(),
                len: f.len,
                symlink: f.attrs().symlink,
            })
            .collect();
        let index = pick_file(&files, file_idx, file_name)?;
        let hash = listed.info_hash.as_string();
        let torrent_name = listed.info.name().map(|name| name.into_owned());
        let layout = self.layouts.plan(&hash, torrent_name.as_deref(), &files, index);

        let response = self
            .session
            .add_torrent(
                AddTorrent::from_bytes(listed.torrent_bytes),
                Some(AddTorrentOptions {
                    only_files: Some(vec![index]),
                    overwrite: true,
                    sub_folder: Some(layout.sub_folder.clone()),
                    initial_peers: Some(listed.seen_peers),
                    trackers: Some(trackers.to_vec()),
                    ..Default::default()
                }),
            )
            .await?;
        response
            .into_handle()
            .context("the engine didn't start the P2P transfer")
    }

    pub fn torrents(&self) -> Vec<TorrentInfo> {
        let mut list: Vec<TorrentInfo> = self.session.with_torrents(|torrents| {
            torrents
                .map(|(id, handle)| {
                    let stats = handle.stats();
                    let live = stats.live.as_ref();
                    TorrentInfo {
                        id,
                        name: handle
                            .name()
                            .unwrap_or_else(|| handle.info_hash().as_string()),
                        state: stats.state.to_string(),
                        error: stats.error.clone(),
                        progress: if stats.total_bytes > 0 {
                            stats.progress_bytes as f32 / stats.total_bytes as f32
                        } else {
                            0.0
                        },
                        downloaded_bytes: stats.progress_bytes,
                        total_bytes: stats.total_bytes,
                        down_speed: live.map_or(0.0, |l| l.download_speed.mbps),
                        up_speed: live.map_or(0.0, |l| l.upload_speed.mbps),
                        peers: live.map_or(0, |l| l.snapshot.peer_stats.live),
                        finished: stats.finished,
                        paused: matches!(stats.state, TorrentStatsState::Paused),
                    }
                })
                .collect()
        });
        list.sort_by_key(|t| std::cmp::Reverse(t.id));
        list
    }

    pub async fn pause(&self, id: usize) -> anyhow::Result<()> {
        let handle = self.handle(id)?;
        self.session.pause(&handle).await
    }

    pub async fn resume(&self, id: usize) -> anyhow::Result<()> {
        let handle = self.handle(id)?;
        self.session.unpause(&handle).await
    }

    pub async fn remove(&self, id: usize, delete_files: bool) -> anyhow::Result<()> {
        self.session
            .delete(TorrentIdOrHash::Id(id), delete_files)
            .await
    }

    fn handle(&self, id: usize) -> anyhow::Result<Arc<ManagedTorrent>> {
        self.session
            .get(TorrentIdOrHash::Id(id))
            .context("no such P2P transfer")
    }
}

/// Reads and verifies up to the first 4096 bytes. Waiting longer than 45
/// seconds means the swarm is not supplying piece zero right now.
async fn verify_head(
    handle: &Arc<ManagedTorrent>,
    index: usize,
    path: &std::path::Path,
) -> anyhow::Result<()> {
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase);
    let read = async {
        let mut stream = handle.clone().stream(index).await?;
        let mut head = vec![0; media_verify::INSPECT_LEN];
        let mut filled = 0;
        while filled < head.len() {
            let n = stream.read(&mut head[filled..]).await?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        head.truncate(filled);
        anyhow::Ok(head)
    };
    let head = tokio::time::timeout(std::time::Duration::from_secs(45), read)
        .await
        .map_err(|_| anyhow!("No one is sharing this right now"))??;
    media_verify::container(&head, ext.as_deref())?;
    Ok(())
}

fn magnet(info_hash: &str, trackers: &[String]) -> String {
    let mut magnet = format!("magnet:?xt=urn:btih:{info_hash}");
    for tracker in trackers {
        magnet.push_str("&tr=");
        magnet.push_str(&urlencoding::encode(tracker));
    }

    magnet
}

fn session_dir() -> PathBuf {
    store::data_dir().join("torrents")
}

/// Whether the last session left torrents to resume, so the engine should
/// start with the app rather than on the first torrent played.
pub fn has_saved_torrents() -> bool {
    std::fs::read(session_dir().join("session.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|session| Some(!session.get("torrents")?.as_object()?.is_empty()))
        .unwrap_or(false)
}

/// `file_idx` only when it names a valid video, else a valid file called
/// `file_name`, else the largest valid video. An explicit bad video path is a
/// rejection, never a cue to fall back to another file.
pub(super) fn pick_file(
    files: &[TorrentFile],
    file_idx: Option<usize>,
    file_name: Option<&str>,
) -> Result<usize, Rejected> {
    if files.iter().any(|file| file.symlink) {
        return Err(Rejected::Symlink);
    }
    if let Some(index) = file_idx.filter(|&i| i < files.len()) {
        return media_verify::validate_torrent_path(&files[index].path).map(|()| index);
    }
    if let Some(wanted) = file_name {
        let wanted = wanted.to_lowercase();
        let named = files.iter().position(|file| {
            file.valid_video()
                && file
                    .path
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().to_lowercase() == wanted)
        });
        if let Some(named) = named {
            return Ok(named);
        }
    }
    files
        .iter()
        .enumerate()
        .filter(|(_, file)| file.valid_video())
        .max_by_key(|(_, file)| file.len)
        .map(|(index, _)| index)
        .ok_or(Rejected::NoVideo)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, len: u64) -> TorrentFile {
        TorrentFile {
            path: PathBuf::from(path),
            len,
            symlink: false,
        }
    }

    #[test]
    fn picks_only_valid_video_files() {
        let files = vec![
            file("Show/S01E01.mkv", 900),
            file("Show/S01E02.mkv", 1000),
            file("Show/extras.iso", 5000),
            file("Show/readme.nfo", 1),
        ];
        assert_eq!(pick_file(&files, Some(0), None), Ok(0));
        assert_eq!(pick_file(&files, Some(9), Some("s01e01.mkv")), Ok(0));
        assert_eq!(pick_file(&files, None, None), Ok(1));
        assert_eq!(pick_file(&[], None, None), Err(Rejected::NoVideo));
    }

    #[test]
    fn an_explicit_non_video_or_unsafe_path_is_rejected_without_fallback() {
        let files = vec![file("Show/S01E01.mkv", 900), file("Show/setup.exe", 5000)];
        assert_eq!(pick_file(&files, Some(1), None), Err(Rejected::UnsafePath));
        assert_eq!(
            pick_file(&[file("../S01E01.mkv", 900), file("good.mkv", 1)], Some(0), None),
            Err(Rejected::UnsafePath)
        );
    }

    #[test]
    fn symlink_entries_reject_the_torrent() {
        let mut files = vec![file("Show/S01E01.mkv", 900)];
        files[0].symlink = true;
        assert_eq!(pick_file(&files, None, None), Err(Rejected::Symlink));
    }
}

/// Streams Big Buck Bunny (Blender Foundation, CC BY 3.0; the WebTorrent
/// sample torrent) through the engine: `cargo test -p rlex-core -- --ignored live_stream`.
#[cfg(test)]
mod live_tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "joins a public BitTorrent swarm"]
    async fn live_stream() {
        let dir = std::env::temp_dir().join(format!("rlex-live-{}", std::process::id()));
        let engine = Engine::start_in(dir.join("downloads"), dir.join("session"))
            .await
            .unwrap();
        let trackers = [
            "udp://tracker.opentrackr.org:1337/announce".to_string(),
            "wss://tracker.webtorrent.dev".to_string(),
        ];
        let url = tokio::time::timeout(
            Duration::from_secs(120),
            engine.stream(
                "dd8255ecdc7ca55fb0bbf81323d87062db1f6d1c",
                None,
                None,
                &trackers,
            ),
        )
        .await
        .expect("metadata within 2 minutes")
        .unwrap();
        assert!(url.ends_with("/Big%20Buck%20Bunny.mp4"), "{url}");

        let response = tokio::time::timeout(
            Duration::from_secs(120),
            reqwest::Client::new()
                .get(&url)
                .header("Range", "bytes=0-65535")
                .send(),
        )
        .await
        .expect("first bytes within 2 minutes")
        .unwrap();
        assert_eq!(response.status(), 206);
        let bytes = response.bytes().await.unwrap();
        assert_eq!(bytes.len(), 65536);
        assert_eq!(&bytes[4..8], b"ftyp", "an MP4 starts with an ftyp box");

        let listed = engine.torrents();
        assert_eq!(listed.len(), 1);
        engine.remove(listed[0].id, true).await.unwrap();
        std::fs::remove_dir_all(dir).ok();
    }
}

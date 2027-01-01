//! The in-process P2P engine (librqbit) and its local streaming server.
//!
//! A P2P stream is served over HTTP on localhost, so the system's video
//! player can open it like any URL. librqbit fetches the pieces the player
//! reads first, so playback starts long before the download finishes.

pub mod cache;
mod contain;
mod start;
mod storage;
mod subtitles;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
#[cfg(test)]
use std::time::Duration;

use anyhow::{Context as _, anyhow, bail};
use librqbit::api::TorrentIdOrHash;
use librqbit::http_api::{HttpApi, HttpApiOptions};
use librqbit::{
    AddTorrent, AddTorrentOptions, Api, DhtSessionConfig, ListOnlyResponse, ManagedTorrent,
    Session, SessionOptions, SessionPersistenceConfig, TorrentStatsState,
};
use librqbit_dualstack_sockets::{BindOpts, TcpListener};
use tokio::io::AsyncReadExt as _;

use crate::media_verify::{self, Rejected};
use crate::store;

use start::{Undo, Unverified, within};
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

/// Runs `work` unless the hash was rejected before, and rejects it for the rest
/// of the session if it turns out not to hold a safe video.
async fn unless_rejected<T>(
    hash: &str,
    work: impl Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    if is_hash_rejected(hash) {
        bail!("This P2P stream turned out not to be a safe video earlier");
    }
    let result = work.await;
    if let Err(err) = &result
        && err.downcast_ref::<Rejected>().is_some()
    {
        reject_hash(hash);
    }
    result
}

#[derive(Clone, Debug)]
pub(super) struct P2pFile {
    pub path: PathBuf,
    pub len: u64,
    pub symlink: bool,
    pub unsafe_components: bool,
    /// The same, for a subtitle file's name.
    unsafe_subtitle: bool,
}

impl P2pFile {
    pub fn from_path(path: PathBuf, len: u64, symlink: bool) -> Self {
        Self {
            path,
            len,
            symlink,
            unsafe_components: false,
            unsafe_subtitle: false,
        }
    }

    pub fn from_components<I, S>(path: PathBuf, parts: I, len: u64, symlink: bool) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let parts: Vec<S> = parts.into_iter().collect();
        Self {
            path,
            len,
            symlink,
            unsafe_subtitle: media_verify::validate_p2p_subtitle_components(&parts).is_err(),
            unsafe_components: media_verify::validate_p2p_components(&parts).is_err(),
        }
    }

    pub fn valid_video(&self) -> bool {
        !self.symlink
            && !self.unsafe_components
            && media_verify::validate_p2p_path(&self.path).is_ok()
    }

    /// Whether it's named and sized as a subtitle file. What's in it is checked
    /// once it's here.
    pub fn valid_subtitle(&self) -> bool {
        !self.symlink
            && !self.unsafe_subtitle
            && (1..=crate::subtitles::MAX_BYTES as u64).contains(&self.len)
            && media_verify::validate_p2p_subtitle_path(&self.path).is_ok()
    }
}

pub struct Engine {
    session: Arc<Session>,
    port: u16,
    layouts: Arc<Layouts>,
    storage: VideoOnly,
    trackers: &'static [&'static str],
    /// Held by the one stream that's starting.
    starts: Arc<tokio::sync::Mutex<()>>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Engine {
    /// The server holds the session, which keeps its files open until it goes.
    fn drop(&mut self) {
        self.server.abort();
    }
}

/// A transfer's state, for the downloads page.
#[derive(Clone, Debug, PartialEq)]
pub struct TransferInfo {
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
    /// Starts the session (resuming transfers from last time) and the local
    /// streaming server. Must run on the Tokio runtime.
    pub(crate) async fn start(download_dir: PathBuf, root: PathBuf) -> anyhow::Result<Arc<Self>> {
        Self::start_in(download_dir, migrated_session_dir(&root), true).await
    }

    /// `online` finds peers; without it, only those a transfer or its own
    /// trackers come with.
    async fn start_in(
        download_dir: PathBuf,
        session_dir: PathBuf,
        online: bool,
    ) -> anyhow::Result<Arc<Self>> {
        std::fs::create_dir_all(&download_dir)
            .with_context(|| format!("can't create {}", download_dir.display()))?;
        let layouts = Layouts::load(download_dir.clone(), &session_dir);
        let storage = VideoOnly::new(layouts.clone());
        if let Err(err) = start::forget_unresolved(&session_dir) {
            log::warn!("couldn't check the saved P2P transfers: {err:#}");
        }
        let session = Session::new_with_opts(
            download_dir,
            SessionOptions {
                fastresume: true,
                persistence: Some(SessionPersistenceConfig::Json {
                    folder: Some(session_dir),
                }),
                default_storage_factory: Some(Box::new(storage.clone())),
                dht: online.then(DhtSessionConfig::default),
                disable_local_service_discovery: !online,
                ..Default::default()
            },
        );
        let session = within(start::OPEN, start::ENGINE_STUCK, session)
            .await
            .context("couldn't start the P2P engine")?;

        let (port, server) = Self::serve(&session)?;
        Ok(Arc::new(Self {
            session,
            port,
            layouts,
            storage,
            trackers: if online { start::PUBLIC_TRACKERS } else { &[] },
            starts: Arc::default(),
            server,
        }))
    }

    pub(super) fn serve(
        session: &Arc<Session>,
    ) -> anyhow::Result<(u16, tokio::task::JoinHandle<()>)> {
        let listener = TcpListener::bind_tcp(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            BindOpts {
                request_dualstack: false,
                ..Default::default()
            },
        )?;
        let port = listener.bind_addr().port();
        // Read-only: other local programs can read streams, but not add or delete transfers.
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
                log::error!("P2P streaming server stopped: {err:#}");
            }
        });
        log::info!("P2P streams served on 127.0.0.1:{port}");

        Ok((port, task))
    }

    /// Adds the transfer if needed, makes sure the wanted file is downloading,
    /// verifies its first bytes as a video container, and returns a URL a
    /// player can stream it from. A new transfer or file goes again if any of
    /// that fails, or if this is dropped before it's done.
    pub async fn stream(
        self: &Arc<Self>,
        info_hash: &str,
        file_idx: Option<usize>,
        file_name: Option<&str>,
        trackers: &[String],
    ) -> anyhow::Result<String> {
        let info_hash = info_hash.to_lowercase();
        unless_rejected(
            &info_hash,
            self.checked_stream(&info_hash, file_idx, file_name, trackers),
        )
        .await
    }

    async fn checked_stream(
        self: &Arc<Self>,
        info_hash: &str,
        file_idx: Option<usize>,
        file_name: Option<&str>,
        trackers: &[String],
    ) -> anyhow::Result<String> {
        let mut start = Unverified::new(self, info_hash).await;
        let handle = match self.find(info_hash) {
            Some(handle) => handle,
            None => {
                let magnet = start::magnet(info_hash, trackers, self.trackers);
                let listed = start::list(&self.session, AddTorrent::from_url(magnet)).await?;
                start.undo = Undo::Transfer;
                let added = self.add_listed(listed, file_idx, file_name, trackers);
                within(start::OPEN, start::STILL_CHECKING, added).await?
            }
        };
        within(
            start::OPEN,
            start::STILL_CHECKING,
            handle.wait_until_initialized(),
        )
        .await?;

        let files = files_of(&handle)?;
        let index = pick_file(&files, file_idx, file_name)?;
        if !selected(&handle).contains(&index) {
            // A transfer from before selections were saved may have it already.
            if handle.only_files().is_some() && matches!(start.undo, Undo::Nothing) {
                start.undo = Undo::File(index);
            }
            self.select(&handle, index).await?;
        }
        if handle.is_paused() {
            self.session.unpause(&handle).await?;
        }

        if let Err(err) = verify_head(&handle, index, &files[index]).await {
            if err.is::<Rejected>() && matches!(start.undo, Undo::Nothing) {
                start.undo = Undo::File(index);
            }
            return Err(err);
        }
        start.keep();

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
    /// never as every file: a legacy transfer must not start downloading its
    /// whole contents merely because one stream was requested.
    async fn select(&self, handle: &Arc<ManagedTorrent>, index: usize) -> anyhow::Result<()> {
        let mut files = selected(handle);
        files.insert(index);
        self.storage
            .select(handle.info_hash().as_string().as_str(), index)?;
        self.session.update_only_files(handle, &files).await
    }

    async fn undo(&self, hash: &str, undo: Undo) -> anyhow::Result<()> {
        let Some(handle) = self.find(hash) else {
            self.storage.forget(hash);
            return Ok(());
        };
        match undo {
            Undo::Nothing => Ok(()),
            Undo::Transfer => self.remove(handle.id(), true).await,
            Undo::File(index) => {
                let mut files = selected(&handle);
                files.remove(&index);
                let deselected = self.session.update_only_files(&handle, &files).await;
                self.layouts.set_selected(hash, files);
                self.storage.remove_file(hash, index).and(deselected)
            }
        }
    }

    fn find(&self, info_hash: &str) -> Option<Arc<ManagedTorrent>> {
        self.session.with_torrents(|transfers| {
            transfers
                .map(|(_, handle)| handle)
                .find(|handle| handle.info_hash().as_string() == info_hash)
                .cloned()
        })
    }

    /// Listed first even when the source supplied a file index, so paths and
    /// attributes are validated before any download state or file is created.
    /// This add reuses the bytes and peers the listing already found.
    async fn add_listed(
        &self,
        listed: ListOnlyResponse,
        file_idx: Option<usize>,
        file_name: Option<&str>,
        trackers: &[String],
    ) -> anyhow::Result<Arc<ManagedTorrent>> {
        let files: Vec<P2pFile> = listed
            .info
            .iter_file_details()
            .map(|f| {
                P2pFile::from_components(
                    f.filename.to_pathbuf(),
                    f.filename.iter_components(),
                    f.len,
                    f.attrs().symlink,
                )
            })
            .collect();
        let index = pick_file(&files, file_idx, file_name)?;
        let hash = listed.info_hash.as_string();
        let transfer_name = listed.info.name().map(|name| name.into_owned());
        let layout = self
            .layouts
            .plan(&hash, transfer_name.as_deref(), &files, index);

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
            .await;
        if response.is_err() {
            self.storage.forget(&hash);
        }
        response?
            .into_handle()
            .context("the engine didn't start the P2P transfer")
    }

    pub fn transfers(&self) -> Vec<TransferInfo> {
        let mut list: Vec<TransferInfo> = self.session.with_torrents(|transfers| {
            transfers
                .map(|(id, handle)| {
                    let stats = handle.stats();
                    let live = stats.live.as_ref();
                    TransferInfo {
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
        let hash = self.handle(id)?.info_hash().as_string();
        let removed = self
            .session
            .delete(TorrentIdOrHash::Id(id), delete_files)
            .await;
        self.storage.forget(&hash);
        removed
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
    file: &P2pFile,
) -> anyhow::Result<()> {
    let ext = file
        .path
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
    // Short of the file's own length, there's no telling what it is.
    let expected = file.len.min(media_verify::INSPECT_LEN as u64);
    if (head.len() as u64) < expected {
        bail!("The start of this video couldn't be read");
    }
    media_verify::container(&head, ext.as_deref())?;
    Ok(())
}

fn files_of(handle: &ManagedTorrent) -> anyhow::Result<Vec<P2pFile>> {
    handle.with_metadata(|m| {
        m.file_infos
            .iter()
            .map(|f| P2pFile::from_path(f.relative_filename.clone(), f.len, f.attrs.symlink))
            .collect()
    })
}

fn selected(handle: &ManagedTorrent) -> HashSet<usize> {
    handle.only_files().into_iter().flatten().collect()
}

/// Where the session is under `data_dir`: `p2p`, unless there's only the
/// `torrents` that versions up to v0.0.17 kept it in.
fn session_dir(data_dir: &Path) -> PathBuf {
    let (new, old) = (data_dir.join("p2p"), data_dir.join("torrents"));
    if !new.exists() && old.exists() {
        old
    } else {
        new
    }
}

/// Moves a session from `torrents` to `p2p` first. If it can't be moved, it's
/// used where it is, and the next start tries again.
fn migrated_session_dir(data_dir: &Path) -> PathBuf {
    let (dir, new) = (session_dir(data_dir), data_dir.join("p2p"));
    if dir == new {
        return new;
    }
    match store::rename(&dir, &new) {
        Ok(()) => new,
        Err(err) => {
            log::warn!(
                "couldn't move {} to {}: {err}",
                dir.display(),
                new.display()
            );
            dir
        }
    }
}

/// Whether the last session left transfers to resume, so the engine should
/// start with the app rather than on the first P2P stream played.
pub(crate) fn has_saved_transfers(root: &Path) -> bool {
    has_transfers_in(&session_dir(root))
}

fn has_transfers_in(session_dir: &Path) -> bool {
    std::fs::read(session_dir.join("session.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|session| Some(!session.get("torrents")?.as_object()?.is_empty()))
        .unwrap_or(false)
}

/// `file_idx` only when it names a valid video, else a valid file called
/// `file_name`, else the largest valid video. An explicit bad video path is a
/// rejection, never a cue to fall back to another file.
pub(super) fn pick_file(
    files: &[P2pFile],
    file_idx: Option<usize>,
    file_name: Option<&str>,
) -> Result<usize, Rejected> {
    if files.iter().any(|file| file.symlink) {
        return Err(Rejected::Symlink);
    }
    if let Some(index) = file_idx.filter(|&i| i < files.len()) {
        if files[index].unsafe_components {
            return Err(Rejected::UnsafePath);
        }
        return media_verify::validate_p2p_path(&files[index].path).map(|()| index);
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

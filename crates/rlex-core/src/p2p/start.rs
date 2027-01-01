//! Starting a P2P stream: how long each step may take, and undoing a start
//! that failed or was given up on.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, anyhow, bail};
use librqbit::{AddTorrent, AddTorrentOptions, AddTorrentResponse, ListOnlyResponse, Session};
use tokio::sync::OwnedMutexGuard;

use super::Engine;

pub(super) const FIND_PEERS: Duration = Duration::from_secs(30);
/// Includes checking what an earlier session left on disk.
pub(super) const OPEN: Duration = Duration::from_secs(60);

pub(super) const NO_PEERS: &str = "Timed out finding peers for this P2P stream";
pub(super) const STILL_CHECKING: &str =
    "Rlex is still checking what's already downloaded. Try again in a moment";
pub(super) const ENGINE_STUCK: &str = "The P2P engine took too long to start";

/// Asked along with a source's own trackers. Many sources list none, or only
/// dead ones, and DHT alone is slow from a cold start and blocked on some
/// networks. The last two answer over HTTPS, where UDP is blocked too.
pub(super) const PUBLIC_TRACKERS: &[&str] = &[
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://open.demonii.com:1337/announce",
    "udp://open.stealth.si:80/announce",
    "udp://tracker.torrent.eu.org:451/announce",
    "udp://explodie.org:6969/announce",
    "http://tracker.opentrackr.org:1337/announce",
    "https://tracker.zhuqiy.com:443/announce",
    "https://tracker.pmman.tech:443/announce",
];

pub(super) async fn within<T>(
    limit: Duration,
    late: &'static str,
    work: impl Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    tokio::time::timeout(limit, work)
        .await
        .map_err(|_| anyhow!(late))?
}

pub(super) fn magnet(info_hash: &str, trackers: &[String], public: &[&str]) -> String {
    let mut magnet = format!("magnet:?xt=urn:btih:{info_hash}");
    for tracker in trackers
        .iter()
        .map(String::as_str)
        .chain(public.iter().copied())
    {
        magnet.push_str("&tr=");
        magnet.push_str(&urlencoding::encode(tracker));
    }
    magnet
}

/// A P2P source's files, without adding it. A magnet link's come from its peers,
/// and librqbit looks for those until it's stopped.
pub(super) async fn list(
    session: &Arc<Session>,
    source: AddTorrent<'_>,
) -> anyhow::Result<ListOnlyResponse> {
    let options = AddTorrentOptions {
        list_only: true,
        ..Default::default()
    };
    let listed = within(
        FIND_PEERS,
        NO_PEERS,
        session.add_torrent(source, Some(options)),
    );
    match listed.await? {
        AddTorrentResponse::ListOnly(listed) => Ok(listed),
        _ => bail!("the engine didn't list the P2P source's files"),
    }
}

/// Forgets transfers saved without their `.torrent` file. librqbit would look
/// for peers that have it before the engine starts, and wait for as long as
/// there are none. What they downloaded stays.
pub(super) fn forget_unresolved(session_dir: &Path) -> anyhow::Result<()> {
    let file = session_dir.join("session.json");
    if !file.try_exists()? {
        return Ok(());
    }
    let mut session: serde_json::Value = serde_json::from_slice(&std::fs::read(&file)?)?;
    let transfers = session
        .get_mut("torrents")
        .and_then(|transfers| transfers.as_object_mut())
        .context("no transfers in session.json")?;
    let before = transfers.len();
    transfers.retain(|_, transfer| {
        transfer["info_hash"].as_str().is_some_and(|hash| {
            session_dir
                .join(format!("{hash}.torrent"))
                .metadata()
                .is_ok_and(|saved| saved.len() > 0)
        })
    });
    if transfers.len() < before {
        log::warn!(
            "forgot {} P2P transfers saved without their metadata",
            before - transfers.len()
        );
        let mut tmp = tempfile::NamedTempFile::new_in(session_dir)?;
        serde_json::to_writer(&mut tmp, &session)?;
        tmp.persist(file)?;
    }
    Ok(())
}

pub(super) enum Undo {
    Nothing,
    /// This start added the transfer.
    Transfer,
    /// This start added one more file to a transfer the user already had.
    File(usize),
}

/// A stream not yet known to be playable. Dropping it undoes what it began,
/// unless [`Self::keep`] was called.
pub(super) struct Unverified {
    engine: Arc<Engine>,
    hash: String,
    pub undo: Undo,
    /// Held until it's undone, so the next start finds nothing half removed.
    turn: Option<OwnedMutexGuard<()>>,
}

impl Unverified {
    pub async fn new(engine: &Arc<Engine>, hash: &str) -> Self {
        Self {
            engine: engine.clone(),
            hash: hash.to_string(),
            undo: Undo::Nothing,
            turn: Some(engine.starts.clone().lock_owned().await),
        }
    }

    pub fn keep(mut self) {
        self.undo = Undo::Nothing;
    }
}

impl Drop for Unverified {
    fn drop(&mut self) {
        let undo = std::mem::replace(&mut self.undo, Undo::Nothing);
        if matches!(undo, Undo::Nothing) {
            return;
        }
        let (engine, hash) = (self.engine.clone(), std::mem::take(&mut self.hash));
        let turn = self.turn.take();
        crate::runtime::get().spawn(async move {
            if let Err(err) = engine.undo(&hash, undo).await {
                log::warn!("couldn't clean up an unfinished P2P stream: {err:#}");
            }
            drop(turn);
        });
    }
}

//! Shares this computer's library with the user's others, over HTTP:
//!
//! - `POST /ask?name=NAME&number=NUMBER` answers with a token once the user here allows it.
//!   `NUMBER` shows on both screens, so they know who's asking.
//! - `POST /pair?code=CODE&name=NAME` trades the code for a token. Each code works once.
//! - `GET /library` is the library file list as JSON (never manual match rules).
//! - `GET /library/changes?since=REV` waits for a new library revision.
//! - `GET /file?path=PATH` is a video, or part of one: only those listed in `rlex.db`.
//!
//! All but `/ask` and `/pair` need `Authorization: Bearer TOKEN`.
//!
//! It also answers [`WHO`], broadcast over UDP by computers looking for one that shares.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use axum::extract::{Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use network_interface::{NetworkInterface, NetworkInterfaceConfig as _};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq as _;
use tokio::runtime::{Builder, Runtime};
use tokio::sync::oneshot;
use tower_http::services::ServeFile;

use crate::library::LocalFile;
use crate::sharing::Device;

/// A wrong code holds off the next try this long, for everyone: 40-bit codes
/// can't be guessed.
const WRONG_CODE: Duration = Duration::from_secs(1);
/// How long the user has to allow a computer that asks.
pub const ANSWER_WITHIN: Duration = Duration::from_secs(120);
/// Computers waiting to be allowed at once, so nobody can bury the user in them.
const MOST_ASKS: usize = 3;
/// What a computer looking for others broadcasts, and the UDP port it goes to. The
/// port is the same everywhere: the one that shares says which it uses.
pub const WHO: &[u8] = b"rlex: who shares?";
pub const WHO_PORT: u16 = 7575;
/// Read from the disk at a time.
const CHUNK: usize = 1024 * 1024;

/// Shares until this is dropped, which also ends what's playing from here.
pub struct Server {
    /// Its own, since dropping one ends every connection on it.
    runtime: Option<Runtime>,
    shared: Arc<Shared>,
    id: u64,
    port: u16,
}

struct Shared {
    name: String,
    db_path: PathBuf,
    changes: tokio::sync::watch::Receiver<u64>,
    reader: Mutex<Option<DbReader>>,
    guests: Mutex<Guests>,
    asks: Mutex<HashMap<u64, oneshot::Sender<bool>>>,
    tell: Box<dyn Fn(Event) + Send + Sync>,
}

struct DbReader {
    identity: FileIdentity,
    conn: rusqlite::Connection,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(not(unix))]
    created: Option<std::time::SystemTime>,
}

#[derive(Serialize)]
struct SharedLibrary {
    files: Vec<LocalFile>,
}

/// What the interface hears of, on another thread.
pub enum Event {
    LetIn(Device),
    Asked(Ask),
    /// The ask with this id was answered, given up on, or left too long.
    AskOver(u64),
}

/// A computer waiting for the user to allow it.
#[derive(Clone)]
pub struct Ask {
    pub id: u64,
    pub name: String,
    pub number: u16,
}

/// The answer to [`WHO`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Here {
    /// Another each time sharing starts: the same one from two addresses is
    /// one computer.
    pub id: u64,
    pub name: String,
    pub port: u16,
}

struct Guests {
    devices: Vec<Device>,
    code: String,
    next_try: Instant,
}

/// What a computer that got the code right is told.
#[derive(Serialize, Deserialize)]
pub struct Paired {
    pub name: String,
    pub token: String,
    pub addresses: Vec<String>,
}

impl Server {
    /// Serve committed snapshots and follow writes to this profile.
    pub fn start(
        port: u16,
        name: String,
        devices: Vec<Device>,
        store: &crate::store::Store,
        tell: impl Fn(Event) + Send + Sync + 'static,
    ) -> anyhow::Result<Self> {
        let shared = Arc::new(Shared {
            name,
            db_path: store.db_path(),
            changes: store.library_changes.subscribe(),
            reader: Mutex::default(),
            guests: Mutex::new(Guests {
                devices,
                code: new_code(),
                next_try: Instant::now(),
            }),
            asks: Mutex::default(),
            tell: Box::new(tell),
        });
        let runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("rlex-share")
            .enable_all()
            .build()?;
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)))
            .with_context(|| format!("Can't share on port {port}"))?;
        let port = listener.local_addr()?.port();
        let app = Router::new()
            .route("/ask", post(ask))
            .route("/pair", post(pair))
            .route("/library", get(library_file))
            .route("/library/changes", get(library_changes))
            .route("/file", get(video))
            .with_state(shared.clone());
        runtime.spawn(async move { axum::serve(listener, app).await });
        let id = rand::random();
        let here = Here {
            id,
            name: shared.name.clone(),
            port,
        };
        runtime.spawn(async move {
            if let Err(err) = answer_who(here).await {
                log::warn!("others can connect by address, but not find this computer: {err}");
            }
        });
        Ok(Self {
            runtime: Some(runtime),
            shared,
            id,
            port,
        })
    }

    /// Its [`Here::id`].
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The port it is listening on (useful when started with port 0).
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The user's answer to an [`Ask`].
    pub fn answer(&self, ask: u64, allow: bool) {
        let answer = self.shared.asks.lock().unwrap().remove(&ask);
        if let Some(answer) = answer {
            answer.send(allow).ok();
        }
    }

    /// The code that lets the next computer in.
    pub fn code(&self) -> String {
        self.shared.guests.lock().unwrap().code.clone()
    }
}

impl Drop for Server {
    /// Waits for the port to be free, so sharing can start again on it.
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_timeout(Duration::from_secs(1));
        }
    }
}

#[derive(Deserialize)]
struct Knock {
    code: String,
    #[serde(default)]
    name: String,
}

async fn pair(State(s): State<Arc<Shared>>, Query(knock): Query<Knock>) -> Response {
    {
        let mut guests = s.guests.lock().unwrap();
        let now = Instant::now();
        if now < guests.next_try {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        }
        if !same(&knock.code, &guests.code) {
            guests.next_try = now + WRONG_CODE;
            return StatusCode::FORBIDDEN.into_response();
        }
        guests.code = new_code();
    }
    s.let_in(knock.name)
}

#[derive(Deserialize)]
struct Asking {
    #[serde(default)]
    name: String,
    number: u16,
}

async fn ask(State(s): State<Arc<Shared>>, Query(asking): Query<Asking>) -> Response {
    let name: String = asking
        .name
        .chars()
        .filter(|c| !c.is_control())
        .take(40)
        .collect();
    let (answer, answered) = oneshot::channel();
    let id = rand::random();
    {
        let mut asks = s.asks.lock().unwrap();
        if asks.len() >= MOST_ASKS {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        }
        asks.insert(id, answer);
    }
    // Dropped too when the other computer hangs up.
    let _over = AskOver { id, shared: &s };
    (s.tell)(Event::Asked(Ask {
        id,
        name: name.clone(),
        number: asking.number,
    }));
    match tokio::time::timeout(ANSWER_WITHIN, answered).await {
        Ok(Ok(true)) => s.let_in(name),
        Ok(_) => StatusCode::FORBIDDEN.into_response(),
        Err(_) => StatusCode::REQUEST_TIMEOUT.into_response(),
    }
}

struct AskOver<'a> {
    id: u64,
    shared: &'a Shared,
}

impl Drop for AskOver<'_> {
    fn drop(&mut self) {
        self.shared.asks.lock().unwrap().remove(&self.id);
        (self.shared.tell)(Event::AskOver(self.id));
    }
}

async fn answer_who(here: Here) -> std::io::Result<()> {
    let socket = tokio::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, WHO_PORT)).await?;
    let here = serde_json::to_vec(&here)?;
    let mut heard = [0; WHO.len() + 1];
    loop {
        // Windows reports an answer that couldn't be delivered as an error here.
        match socket.recv_from(&mut heard).await {
            Ok((n, from)) if &heard[..n] == WHO => {
                socket.send_to(&here, from).await.ok();
            }
            Ok(_) => {}
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

pub(crate) const REVISION: &str = "x-rlex-revision";
pub(crate) const WAIT: Duration = Duration::from_secs(45);

#[derive(Deserialize)]
struct Since {
    since: u64,
}

async fn library_changes(
    State(s): State<Arc<Shared>>,
    Query(query): Query<Since>,
    headers: HeaderMap,
) -> StatusCode {
    if !s.lets_in(&headers) {
        return StatusCode::UNAUTHORIZED;
    }
    let mut changes = s.changes.clone();
    if *changes.borrow_and_update() != query.since {
        return StatusCode::OK;
    }
    match tokio::time::timeout(WAIT, changes.changed()).await {
        Ok(Ok(())) => StatusCode::OK,
        Ok(Err(_)) => StatusCode::SERVICE_UNAVAILABLE,
        Err(_) => StatusCode::NO_CONTENT,
    }
}

async fn library_file(State(s): State<Arc<Shared>>, request: Request) -> Response {
    if !s.lets_in(request.headers()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    // Read first so a commit during serialization can only cause an extra refresh.
    let revision = s.changes.borrow().to_string();
    let shared = s.clone();
    match tokio::task::spawn_blocking(move || shared.shared_library_json()).await {
        Ok(Some(body)) => (
            StatusCode::OK,
            [("content-type", "application/json"), (REVISION, &revision)],
            body,
        )
            .into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Deserialize)]
struct Wanted {
    path: PathBuf,
}

async fn video(
    State(s): State<Arc<Shared>>,
    Query(wanted): Query<Wanted>,
    request: Request,
) -> Response {
    if !s.lets_in(request.headers()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if !s.lists(&wanted.path).await {
        return StatusCode::NOT_FOUND.into_response();
    }
    send(ServeFile::new(&wanted.path), request).await
}

/// The whole file, or the part `request` asks for.
async fn send(file: ServeFile, request: Request) -> Response {
    match file.with_buf_chunk_size(CHUNK).try_call(request).await {
        Ok(answer) => answer.into_response(),
        Err(err) => {
            log::warn!("sharing a file: {err}");
            StatusCode::NOT_FOUND.into_response()
        }
    }
}

impl Shared {
    /// Gives a computer its token.
    fn let_in(&self, name: String) -> Response {
        let token = rand::random::<[u8; 32]>().map(|b| format!("{b:02x}"));
        let device = Device {
            name,
            token: token.concat(),
        };
        self.guests.lock().unwrap().devices.push(device.clone());
        let paired = Paired {
            name: self.name.clone(),
            token: device.token.clone(),
            addresses: addresses(),
        };
        (self.tell)(Event::LetIn(device));
        Json(paired).into_response()
    }

    /// Whether `rlex.db` lists `video`, queried directly via its primary-key
    /// index on a read-only WAL connection.
    async fn lists(self: &Arc<Self>, video: &Path) -> bool {
        let shared = self.clone();
        let path = video.to_path_buf();
        tokio::task::spawn_blocking(move || {
            shared
                .with_reader(|conn| crate::store::library::db_lists_video(conn, &path))
                .unwrap_or(false)
        })
        .await
        .unwrap_or(false)
    }

    fn shared_library_json(&self) -> Option<Vec<u8>> {
        let files = self.with_reader(crate::store::library::read_library_files)?;
        serde_json::to_vec(&SharedLibrary { files }).ok()
    }

    fn with_reader<T>(
        &self,
        f: impl FnOnce(&rusqlite::Connection) -> anyhow::Result<T>,
    ) -> Option<T> {
        let Some(identity) = file_identity(&self.db_path) else {
            *self.reader.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return None;
        };
        let mut guard = self.reader.lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_none_or(|r| r.identity != identity) {
            *guard = match crate::store::db::open_ro_live(&self.db_path) {
                Ok(Some(conn)) => Some(DbReader { identity, conn }),
                Ok(None) => None,
                Err(err) => {
                    log::warn!("sharing: can't open {}: {err:#}", self.db_path.display());
                    None
                }
            };
        }
        let conn = &guard.as_ref()?.conn;
        match f(conn) {
            Ok(value) => Some(value),
            Err(err) => {
                log::warn!("sharing: query failed: {err:#}");
                *guard = None;
                None
            }
        }
    }

    fn lets_in(&self, headers: &HeaderMap) -> bool {
        let token = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok()?.strip_prefix("Bearer "));
        let guests = self.guests.lock().unwrap();
        token.is_some_and(|token| guests.devices.iter().any(|d| same(token, &d.token)))
    }
}

/// Takes as long however much of `a` is right.
fn same(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

fn file_identity(path: &Path) -> Option<FileIdentity> {
    let meta = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        Some(FileIdentity {
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }
    #[cfg(not(unix))]
    {
        Some(FileIdentity {
            created: meta.created().ok(),
        })
    }
}

/// Eight characters that can't be mistaken for one another when read aloud or
/// typed.
fn new_code() -> String {
    let letters = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let random: [u8; 8] = rand::random();
    random
        .map(|b| letters[usize::from(b) % letters.len()] as char)
        .iter()
        .collect()
}

/// Where other computers can try this one, the likeliest first.
pub fn addresses() -> Vec<String> {
    likeliest_first(
        &NetworkInterface::show().unwrap_or_default(),
        used_address(),
    )
}

/// The address this computer reaches the internet from. Finding it sends nothing.
fn used_address() -> Option<IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    Some(socket.local_addr().ok()?.ip())
}

/// The home network first, on the interface in use if there are several. Then
/// what only some computers can reach: Tailscale, a VPN (which often is the
/// one in use), and a virtual machine's network.
fn likeliest_first(interfaces: &[NetworkInterface], used: Option<IpAddr>) -> Vec<String> {
    let mut found: Vec<_> = interfaces
        .iter()
        .flat_map(|interface| interface.addr.iter().map(move |a| (interface, a.ip())))
        .filter_map(|(interface, ip)| {
            let IpAddr::V4(v4) = ip else { return None };
            let order = (!on_a_real_network(interface), Some(ip) != used, rank(v4)?);
            Some((order, ip.to_string()))
        })
        .collect();
    found.sort_by_key(|(order, _)| *order);
    found.into_iter().map(|(_, ip)| ip).collect()
}

/// Whether other devices are on this interface's network. A VPN's has no
/// hardware address, and virtual machines' go by their names, or by the
/// hardware addresses VirtualBox and VMware give the computer they run on.
fn on_a_real_network(interface: &NetworkInterface) -> bool {
    const VIRTUAL: [&str; 9] = [
        "docker", "br-", "veth", "virbr", "vmnet", "vboxnet", "podman", "lxcbr", "lxdbr",
    ];
    let name = interface.name.to_ascii_lowercase();
    let mac = interface.mac_addr.as_deref().unwrap_or_default();
    let mac = mac.to_ascii_lowercase();
    mac.contains(|c| matches!(c, '1'..='9' | 'a'..='f'))
        && !VIRTUAL.iter().any(|virt| name.starts_with(virt))
        && !["0a:00:27", "00:50:56:c0:00"]
            .iter()
            .any(|virt| mac.starts_with(virt))
}

/// How likely a home computer has this address; `None` for the internet's and
/// this computer's own.
pub fn rank(ip: Ipv4Addr) -> Option<u8> {
    match ip.octets() {
        [192, 168, ..] => Some(0),
        [10, ..] => Some(1),
        [100, 64..128, ..] => Some(2),
        [172, 16..32, ..] => Some(3),
        _ => None,
    }
}

#[cfg(test)]
mod tests;

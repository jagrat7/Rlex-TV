//! Shares this computer's library with the user's others, over HTTP:
//!
//! - `POST /ask?name=NAME&number=NUMBER` answers with a token once the user here allows it.
//!   `NUMBER` shows on both screens, so they know who's asking.
//! - `POST /pair?code=CODE&name=NAME` trades the code for a token. Each code works once.
//! - `GET /library` is `library.json`.
//! - `GET /file?path=PATH` is a video, or part of one: only those in `library.json`.
//!
//! All but `/ask` and `/pair` need `Authorization: Bearer TOKEN`.
//!
//! It also answers [`WHO`], broadcast over UDP by computers looking for one that shares.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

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

use crate::library::Library;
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
    library: PathBuf,
    listed: Mutex<Listed>,
    guests: Mutex<Guests>,
    asks: Mutex<HashMap<u64, oneshot::Sender<bool>>>,
    tell: Box<dyn Fn(Event) + Send + Sync>,
}

/// The videos in `library.json`. A player asks for many parts of one, and
/// reading the whole file for each would hold them all up.
#[derive(Default)]
struct Listed {
    /// When the file they're from was written, and its length.
    from: Option<(SystemTime, u64)>,
    videos: HashSet<PathBuf>,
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
    /// `library` is the file to share.
    pub fn start(
        port: u16,
        name: String,
        devices: Vec<Device>,
        library: PathBuf,
        tell: impl Fn(Event) + Send + Sync + 'static,
    ) -> anyhow::Result<Self> {
        let shared = Arc::new(Shared {
            name,
            library,
            listed: Mutex::default(),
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

async fn library_file(State(s): State<Arc<Shared>>, request: Request) -> Response {
    if !s.lets_in(request.headers()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    send(ServeFile::new(&s.library), request).await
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

    /// Whether `library.json` has `video` in it, reading it again only once it
    /// has changed.
    async fn lists(&self, video: &Path) -> bool {
        // Looked at first, so a change while it's read shows the next time.
        let from = tokio::fs::metadata(&self.library)
            .await
            .and_then(|file| Ok((file.modified()?, file.len())))
            .ok();
        {
            let listed = self.listed.lock().unwrap();
            if from.is_some() && listed.from == from {
                return listed.videos.contains(video);
            }
        }
        let library = tokio::fs::read(&self.library).await.unwrap_or_default();
        let library: Library = serde_json::from_slice(&library).unwrap_or_default();
        let videos: HashSet<PathBuf> = library.files.into_iter().map(|file| file.path).collect();
        let listed = videos.contains(video);
        *self.listed.lock().unwrap() = Listed { from, videos };
        listed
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
mod tests {
    use super::*;
    use std::sync::mpsc;

    use reqwest::RequestBuilder;

    /// A shared folder with one listed video of 1,000 bytes, and a secret.
    struct Shared {
        dir: PathBuf,
        port: u16,
        server: Option<Server>,
        told: mpsc::Receiver<Event>,
    }

    impl Shared {
        fn start(devices: Vec<Device>) -> Self {
            let dir = std::env::temp_dir().join(format!("rlex-server-{:x}", rand::random::<u64>()));
            std::fs::create_dir(&dir).unwrap();
            let video: Vec<u8> = (0..1000).map(|i| (i % 251) as u8).collect();
            std::fs::write(dir.join("a b&é.mkv"), video).unwrap();
            std::fs::write(dir.join("secret.txt"), "secret").unwrap();
            let file = serde_json::json!({
                "path": dir.join("a b&é.mkv"), "size": 1000, "modified": 0,
                "parsed": crate::library::parse_name("a b"),
            });
            let library = serde_json::json!({ "files": [file] });
            std::fs::write(dir.join("library.json"), library.to_string()).unwrap();
            let (tell, told) = mpsc::channel();
            let server = Server::start(
                0,
                "Den".into(),
                devices,
                dir.join("library.json"),
                move |event| drop(tell.send(event)),
            )
            .unwrap();
            let port = server.port();
            Self {
                dir,
                port,
                server: Some(server),
                told,
            }
        }

        fn code(&self) -> String {
            self.server.as_ref().unwrap().code()
        }

        fn url(&self, rest: &str) -> String {
            format!("http://127.0.0.1:{}{rest}", self.port)
        }

        fn file(&self, name: &str) -> RequestBuilder {
            let path = self.dir.join(name);
            let path = urlencoding::encode(path.to_str().unwrap()).into_owned();
            http().get(self.url(&format!("/file?path={path}")))
        }

        async fn pair(&self, code: &str) -> reqwest::Response {
            let url = self.url(&format!("/pair?code={code}&name=Couch"));
            http().post(url).send().await.unwrap()
        }
    }

    impl Drop for Shared {
        fn drop(&mut self) {
            self.server.take();
            std::fs::remove_dir_all(&self.dir).ok();
        }
    }

    fn http() -> reqwest::Client {
        reqwest::Client::builder().no_proxy().build().unwrap()
    }

    async fn status(request: RequestBuilder) -> u16 {
        request.send().await.unwrap().status().as_u16()
    }

    fn on_tokio(test: impl Future<Output = ()>) {
        Runtime::new().unwrap().block_on(test);
    }

    fn interface(name: &str, mac: &str, ip: [u8; 4]) -> NetworkInterface {
        let mut interface =
            NetworkInterface::new_afinet(name, ip.into(), None, None, 1, name == "lo");
        interface.mac_addr = Some(mac.to_string()).filter(|mac| !mac.is_empty());
        interface
    }

    #[test]
    fn the_home_network_comes_before_vpns_and_virtual_machines() {
        let interfaces = [
            interface("lo", "00:00:00:00:00:00", [127, 0, 0, 1]),
            interface("NordLynx", "", [10, 5, 0, 2]),
            interface("Tailscale", "", [100, 99, 240, 110]),
            interface("vEthernet (WSL)", "00:15:5D:1A:2B:3C", [172, 28, 0, 1]),
            interface("Ethernet 2", "0A:00:27:00:00:0E", [192, 168, 56, 1]),
            interface("Wi-Fi", "9C:B6:D0:11:22:33", [192, 168, 0, 5]),
            interface("Ethernet", "D8:9E:F3:44:55:66", [10, 0, 0, 7]),
        ];
        let first = |used: [u8; 4]| {
            let addresses = likeliest_first(&interfaces, Some(used.into()));
            assert_eq!(
                addresses.len(),
                6,
                "all but this computer's own: {addresses:?}"
            );
            addresses[0].clone()
        };
        assert_eq!(first([10, 5, 0, 2]), "192.168.0.5", "with the VPN on");
        assert_eq!(first([192, 168, 0, 5]), "192.168.0.5", "over Wi-Fi");
        assert_eq!(first([10, 0, 0, 7]), "10.0.0.7", "over a cable");
        assert_eq!(
            likeliest_first(&interfaces[1..2], None),
            ["10.5.0.2"],
            "when there's nothing else"
        );
    }

    #[test]
    fn a_code_lets_one_computer_in() {
        let s = Shared::start(Vec::new());
        on_tokio(async {
            let code = s.code();
            let paired: Paired = s.pair(&code).await.json().await.unwrap();
            assert_eq!(paired.name, "Den");
            let Event::LetIn(told) = s.told.recv().unwrap() else {
                panic!("it was let in");
            };
            assert_eq!(
                (told.name, told.token),
                ("Couch".into(), paired.token.clone())
            );
            assert_eq!(
                status(s.file("a b&é.mkv").bearer_auth(&paired.token)).await,
                200
            );

            assert_eq!(s.pair(&code).await.status(), 403, "a used code");
            assert_eq!(
                s.pair(&s.code()).await.status(),
                429,
                "too soon after a wrong one"
            );
            assert!(s.told.try_recv().is_err());
        });
    }

    #[test]
    fn a_computer_that_asks_gets_in_only_when_allowed() {
        let s = Shared::start(Vec::new());
        let asked = || match s.told.recv_timeout(Duration::from_secs(5)) {
            Ok(Event::Asked(ask)) => ask,
            _ => panic!("the user hears who asks"),
        };
        let over = |id| {
            let event = s.told.recv_timeout(Duration::from_secs(5));
            assert!(matches!(event, Ok(Event::AskOver(over)) if over == id));
        };
        let ask = || {
            let url = s.url("/ask?name=Couch&number=4821");
            tokio::spawn(http().post(url).send())
        };
        let runtime = Runtime::new().unwrap();
        let _on_tokio = runtime.enter();

        let refused = ask();
        let first = asked();
        assert_eq!((first.name.as_str(), first.number), ("Couch", 4821));
        s.server.as_ref().unwrap().answer(first.id, false);
        assert_eq!(runtime.block_on(refused).unwrap().unwrap().status(), 403);
        over(first.id);

        let gave_up = ask();
        let second = asked();
        gave_up.abort();
        over(second.id);

        let allowed = ask();
        let third = asked();
        s.server.as_ref().unwrap().answer(third.id, true);
        runtime.block_on(async {
            let paired: Paired = allowed.await.unwrap().unwrap().json().await.unwrap();
            let file = s.file("a b&é.mkv").bearer_auth(paired.token);
            assert_eq!(status(file).await, 200);
        });
    }

    #[test]
    fn only_a_few_can_ask_at_once() {
        let s = Shared::start(Vec::new());
        let runtime = Runtime::new().unwrap();
        let _on_tokio = runtime.enter();
        let url = s.url("/ask?name=Couch&number=1");
        let waiting: Vec<_> = (0..MOST_ASKS)
            .map(|_| tokio::spawn(http().post(&url).send()))
            .collect();
        for _ in &waiting {
            s.told.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        assert_eq!(runtime.block_on(status(http().post(&url))), 429);
    }

    #[test]
    fn only_listed_videos_and_only_to_known_computers() {
        let device = Device {
            name: "Couch".into(),
            token: "key".into(),
        };
        let s = Shared::start(vec![device]);
        on_tokio(async {
            for request in [http().get(s.url("/library")), s.file("a b&é.mkv")] {
                let again = || request.try_clone().unwrap();
                assert_eq!(status(again()).await, 401);
                assert_eq!(status(again().bearer_auth("ke")).await, 401);
                assert_eq!(status(again().bearer_auth("")).await, 401);
                assert_eq!(status(again().bearer_auth("key")).await, 200);
            }
            for unlisted in ["secret.txt", "library.json", "../secret.txt", "gone.mkv"] {
                assert_eq!(
                    status(s.file(unlisted).bearer_auth("key")).await,
                    404,
                    "{unlisted}"
                );
            }
        });
    }

    #[test]
    fn a_changed_library_changes_what_is_shared() {
        let device = Device {
            name: "Couch".into(),
            token: "key".into(),
        };
        let s = Shared::start(vec![device]);
        std::fs::write(s.dir.join("new.mkv"), "new").unwrap();
        let list = |name: &str| {
            let file = serde_json::json!({
                "path": s.dir.join(name), "size": 1, "modified": 0,
                "parsed": crate::library::parse_name(name),
            });
            let library = serde_json::json!({ "files": [file] });
            std::fs::write(s.dir.join("library.json"), library.to_string()).unwrap();
        };
        on_tokio(async {
            let answers = async || {
                let ask = |name| status(s.file(name).bearer_auth("key"));
                (ask("a b&é.mkv").await, ask("new.mkv").await)
            };
            assert_eq!(answers().await, (200, 404));
            assert_eq!(answers().await, (200, 404));
            list("new.mkv");
            assert_eq!(answers().await, (404, 200));
            std::fs::remove_file(s.dir.join("library.json")).unwrap();
            assert_eq!(answers().await, (404, 404));
        });
    }

    #[test]
    fn sends_the_part_asked_for() {
        let device = Device {
            name: "Couch".into(),
            token: "key".into(),
        };
        let s = Shared::start(vec![device]);
        let all = std::fs::read(s.dir.join("a b&é.mkv")).unwrap();
        on_tokio(async {
            let ask = |range: &str| {
                let request = s.file("a b&é.mkv").bearer_auth("key");
                request.header("Range", range).send()
            };
            for (range, part) in [
                ("bytes=0-", &all[..]),
                ("bytes=990-", &all[990..]),
                ("bytes=10-19", &all[10..20]),
                ("bytes=-5", &all[995..]),
            ] {
                let answer = ask(range).await.unwrap();
                assert_eq!(answer.status(), 206, "{range}");
                assert_eq!(answer.bytes().await.unwrap(), part, "{range}");
            }
            assert_eq!(ask("bytes=1000-").await.unwrap().status(), 416);
        });
    }

    #[test]
    fn stopping_ends_downloads_and_frees_the_port() {
        let device = Device {
            name: "Couch".into(),
            token: "key".into(),
        };
        let mut s = Shared::start(vec![device]);
        // More than the network holds on to, so the rest is still to come.
        let big = std::fs::File::create(s.dir.join("a b&é.mkv")).unwrap();
        big.set_len(1 << 30).unwrap();
        let runtime = Runtime::new().unwrap();
        let request = s.file("a b&é.mkv").bearer_auth("key").send();
        let answer = runtime.block_on(request).unwrap();
        assert_eq!(answer.status(), 200);
        s.server.take();
        std::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, s.port)).unwrap();
        assert!(runtime.block_on(answer.bytes()).is_err());
    }
}

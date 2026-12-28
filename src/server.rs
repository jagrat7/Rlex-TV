//! Shares this computer's library with the user's others, over HTTP:
//!
//! - `POST /pair?code=CODE&name=NAME` trades the code for a token. Each code works once.
//! - `GET /library` is `library.json`.
//! - `GET /file?path=PATH` is a video, or part of one: only those in `library.json`.
//!
//! All but `/pair` need `Authorization: Bearer TOKEN`.

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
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
use tower_http::services::ServeFile;

use crate::library::Library;
use crate::sharing::Device;

/// A wrong code holds off the next try this long, for everyone: 40-bit codes
/// can't be guessed.
const WRONG_CODE: Duration = Duration::from_secs(1);
/// Read from the disk at a time.
const CHUNK: usize = 1024 * 1024;

/// Shares until this is dropped, which also ends what's playing from here.
pub struct Server {
    /// Its own, since dropping one ends every connection on it.
    runtime: Option<Runtime>,
    shared: Arc<Shared>,
}

struct Shared {
    name: String,
    library: PathBuf,
    guests: Mutex<Guests>,
    paired: Box<dyn Fn(Device) + Send + Sync>,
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
    /// `library` is the file to share; `paired` hears of each computer let in,
    /// on another thread.
    pub fn start(
        port: u16,
        name: String,
        devices: Vec<Device>,
        library: PathBuf,
        paired: impl Fn(Device) + Send + Sync + 'static,
    ) -> anyhow::Result<Self> {
        let shared = Arc::new(Shared {
            name,
            library,
            guests: Mutex::new(Guests {
                devices,
                code: new_code(),
                next_try: Instant::now(),
            }),
            paired: Box::new(paired),
        });
        let runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("rlex-share")
            .enable_all()
            .build()?;
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)))
            .with_context(|| format!("Can't share on port {port}"))?;
        let app = Router::new()
            .route("/pair", post(pair))
            .route("/library", get(library_file))
            .route("/file", get(video))
            .with_state(shared.clone());
        runtime.spawn(async move { axum::serve(listener, app).await });
        Ok(Self {
            runtime: Some(runtime),
            shared,
        })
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
    let device = {
        let mut guests = s.guests.lock().unwrap();
        let now = Instant::now();
        if now < guests.next_try {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        }
        if !same(&knock.code, &guests.code) {
            guests.next_try = now + WRONG_CODE;
            return StatusCode::FORBIDDEN.into_response();
        }
        let token = rand::random::<[u8; 32]>().map(|b| format!("{b:02x}"));
        let device = Device {
            name: knock.name,
            token: token.concat(),
        };
        guests.code = new_code();
        guests.devices.push(device.clone());
        device
    };
    let paired = Paired {
        name: s.name.clone(),
        token: device.token.clone(),
        addresses: addresses(),
    };
    (s.paired)(device);
    Json(paired).into_response()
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
    let library = tokio::fs::read(&s.library).await.unwrap_or_default();
    let library: Library = serde_json::from_slice(&library).unwrap_or_default();
    if !library.files.iter().any(|f| f.path == wanted.path) {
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

fn rank(ip: Ipv4Addr) -> Option<u8> {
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
        paired: mpsc::Receiver<Device>,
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
            let port = std::net::TcpListener::bind("127.0.0.1:0")
                .and_then(|l| l.local_addr())
                .unwrap()
                .port();
            let (tell, paired) = mpsc::channel();
            let server = Server::start(
                port,
                "Den".into(),
                devices,
                dir.join("library.json"),
                move |device| tell.send(device).unwrap(),
            );
            Self {
                dir,
                port,
                server: Some(server.unwrap()),
                paired,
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
            let _ = std::fs::remove_dir_all(&self.dir);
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
            let told = s.paired.recv().unwrap();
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
            assert!(s.paired.try_recv().is_err());
        });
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

//! Watching what's on the user's other computers. One computer shares its
//! library ([`crate::server`]); the others pair with it once, with a code, and
//! then list and play its files next to their own.
//!
//! The computer that shares isn't trusted: it may be full of viruses. All that's
//! taken from it is its name and private addresses, a list of videos
//! ([`LocalFile::distrusted`]), and what mpv plays, held to
//! [`crate::media_verify::mpv_stream_options`]. None of it is saved as a file.

use std::net::Ipv4Addr;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use anyhow::{anyhow, bail};
use futures::stream::{FuturesUnordered, StreamExt as _};
use network_interface::{Addr, NetworkInterface, NetworkInterfaceConfig as _};
use reqwest::{Response, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::library::{LocalFile, plain};
use crate::server::{self, ANSWER_WITHIN, Here, Paired, WHO, WHO_PORT};

pub const PORT: u16 = 7575;
/// The longest list of videos taken from another computer: some 30,000.
const MOST_LISTED: usize = 16 << 20;
/// The longest answer to asking or pairing.
const MOST_PAIRED: usize = 64 << 10;

/// Whether this computer shares its library, and with whom.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Sharing {
    pub on: bool,
    pub port: u16,
    pub name: String,
    pub devices: Vec<Device>,
}

impl Default for Sharing {
    fn default() -> Self {
        Self {
            on: false,
            port: PORT,
            name: computer_name(),
            devices: Vec::new(),
        }
    }
}

impl Sharing {
    pub const FILE: &str = "sharing.json";
}

/// A computer allowed to watch from this one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Device {
    pub name: String,
    pub token: String,
}

/// A computer this one watches from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Computer {
    pub name: String,
    /// `host:port`, tried all at once: which answers depends on the network
    /// each computer is on.
    pub addresses: Vec<String>,
    pub token: String,
}

/// Where a file on another computer is reached.
#[derive(Debug)]
pub struct Remote {
    pub computer: String,
    pub address: String,
    pub token: String,
}

pub(crate) static HTTP: LazyLock<reqwest::Client> =
    LazyLock::new(|| client(Duration::from_secs(20)));

/// For [`ask`], where silence only means that somebody is walking over to the
/// other computer: [`ANSWER_WITHIN`], and a moment for its answer to arrive.
static ASKING: LazyLock<reqwest::Client> =
    LazyLock::new(|| client(ANSWER_WITHIN + Duration::from_secs(10)));

/// Gives up after hearing nothing for `silence`.
fn client(silence: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .read_timeout(silence)
        // These are the user's own computers, never behind a proxy.
        .no_proxy()
        // Nor do they send this one elsewhere.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("HTTP client")
}

/// The shared client for computer-to-computer HTTPS requests.
pub fn http_client() -> &'static reqwest::Client {
    &HTTP
}

/// A computer on this network that shares its library.
#[derive(Debug, Clone, PartialEq)]
pub struct Nearby {
    pub id: u64,
    pub name: String,
    /// Where it answered from, so it's reachable there.
    pub address: String,
}

/// Asks this computer's networks who shares, and gives the answers a moment.
pub async fn nearby() -> Vec<Nearby> {
    let networks = NetworkInterface::show().unwrap_or_default();
    let asked = networks
        .iter()
        .filter(|interface| !interface.internal)
        .flat_map(|interface| &interface.addr)
        .filter_map(|address| match address {
            Addr::V4(v4) => Some((v4.ip, v4.broadcast?)),
            Addr::V6(_) => None,
        })
        .map(|(ip, everyone)| async move {
            let mut found = Vec::new();
            if let Err(err) = who_shares(ip, everyone, &mut found).await {
                log::debug!("looking for computers from {ip}: {err}");
            }
            found
        });
    let mut found: Vec<Nearby> = Vec::new();
    for computer in futures::future::join_all(asked).await.into_iter().flatten() {
        if !found.iter().any(|f| f.id == computer.id) {
            found.push(computer);
        }
    }
    found.sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
    found
}

async fn who_shares(
    ip: Ipv4Addr,
    everyone: Ipv4Addr,
    found: &mut Vec<Nearby>,
) -> std::io::Result<()> {
    let socket = tokio::net::UdpSocket::bind((ip, 0)).await?;
    socket.set_broadcast(true)?;
    socket.send_to(WHO, (everyone, WHO_PORT)).await?;
    let mut answer = [0; 1024];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    while let Ok(heard) = tokio::time::timeout_at(deadline, socket.recv_from(&mut answer)).await {
        let (n, from) = heard?;
        if let Ok(here) = serde_json::from_slice::<Here>(&answer[..n]) {
            found.push(Nearby {
                id: here.id,
                name: plain(&here.name, 40),
                address: format!("{}:{}", from.ip(), here.port),
            });
        }
    }
    Ok(())
}

/// Waits for the user of `computer` to let this one in. `number` shows on both.
pub async fn ask(computer: &Nearby, number: u16) -> anyhow::Result<Computer> {
    let Nearby { name, address, .. } = computer;
    let url = format!(
        "http://{address}/ask?number={number}&name={}",
        urlencoding::encode(&computer_name())
    );
    let answer = ASKING.post(url).send().await.map_err(|err| {
        log::warn!("asking {name}: {:?}", err.without_url());
        anyhow!("{name} stopped answering. Check that Rlex is still open and sharing there.")
    })?;
    match answer.status() {
        StatusCode::OK => let_in(address, read(answer, MOST_PAIRED).await?),
        StatusCode::FORBIDDEN => bail!("{name} didn't allow it."),
        StatusCode::REQUEST_TIMEOUT => bail!("Nobody pressed Allow on {name} in time."),
        StatusCode::TOO_MANY_REQUESTS => {
            bail!("{name} already has computers waiting. Answer those first.")
        }
        status => bail!("{name} couldn't answer ({status})"),
    }
}

/// Trades the code another computer shows for a lasting way in.
pub async fn pair(address: &str, code: &str) -> anyhow::Result<Computer> {
    let typed = with_port(address)?;
    let code: String = code
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let url = format!(
        "http://{typed}/pair?code={code}&name={}",
        urlencoding::encode(&computer_name())
    );
    let answer = HTTP.post(url).send().await.map_err(|err| {
        // The address holds the code.
        log::warn!("pairing: {:?}", err.without_url());
        anyhow!("Nothing answered at {typed}. Check that Rlex is open and sharing there, that both computers are on the same network, and that no VPN or firewall is in the way on either.")
    })?;
    match answer.status() {
        StatusCode::OK => {}
        StatusCode::FORBIDDEN => bail!(
            "That code isn't right. Each code works once, so check what the other computer shows now."
        ),
        StatusCode::TOO_MANY_REQUESTS => bail!("Too many tries. Wait a second, then try again."),
        status => bail!("{typed} answered, but it isn't Rlex ({status})"),
    }
    let_in(&typed, read(answer, MOST_PAIRED).await?)
}

/// Reads an answer, giving up once it's longer than `most` bytes.
async fn read<T: DeserializeOwned>(mut answer: Response, most: usize) -> anyhow::Result<T> {
    let mut body = Vec::new();
    while let Some(chunk) = answer.chunk().await? {
        if body.len() + chunk.len() > most {
            bail!("It sent more than Rlex accepts");
        }
        body.extend_from_slice(&chunk);
    }
    Ok(serde_json::from_slice(&body)?)
}

/// The computer that let this one in from `address`.
fn let_in(address: &str, paired: Paired) -> anyhow::Result<Computer> {
    // It goes in a header, where a line break would start another.
    if paired.token.len() != 64 || !paired.token.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("{address} answered, but not as Rlex does");
    }
    let name = plain(&paired.name, 40);
    let port = address.rsplit_once(':').map_or("", |(_, port)| port);
    let mut addresses = vec![address.to_string()];
    // The name still finds it on the home network once the router has given it
    // another address.
    let a_host = |c: char| c.is_ascii_alphanumeric() || c == '-';
    let by_name = name.chars().all(a_host).then(|| format!("{name}.local"));
    let private = |a: &&String| a.parse().is_ok_and(|ip| server::rank(ip).is_some());
    let theirs = paired.addresses.iter().filter(private).take(16);
    for host in theirs.chain(&by_name) {
        let address = format!("{host}:{port}");
        if !addresses.contains(&address) {
            addresses.push(address);
        }
    }
    Ok(Computer {
        name,
        addresses,
        token: paired.token,
    })
}

pub struct Listing {
    pub files: Vec<LocalFile>,
    pub changes: Option<Changes>,
}

/// Only peers advertising revision support get a long-lived request, pinned
/// to the address that supplied the authenticated listing.
pub struct Changes {
    remote: Arc<Remote>,
    revision: u64,
}

impl Changes {
    /// A change or a broken connection calls for a fresh address race.
    pub async fn wait(self) {
        static WATCH: LazyLock<reqwest::Client> =
            LazyLock::new(|| client(server::WAIT + Duration::from_secs(10)));
        let url = format!(
            "http://{}/library/changes?since={}",
            self.remote.address, self.revision
        );
        loop {
            // Coalesce bursts of changes and bound retries from a faulty peer.
            tokio::time::sleep(Duration::from_secs(1)).await;
            let answer = WATCH
                .get(&url)
                .bearer_auth(&self.remote.token)
                .timeout(server::WAIT + Duration::from_secs(15))
                .send()
                .await;
            if !matches!(answer, Ok(response) if response.status() == StatusCode::NO_CONTENT) {
                return;
            }
        }
    }
}

pub async fn files(computer: &Computer) -> anyhow::Result<Vec<LocalFile>> {
    Ok(list(computer).await?.files)
}

/// The list `computer` shares, from whichever of its addresses gives it first.
/// Another computer may have one of them by now, so a refusal only counts once
/// they've all answered.
pub async fn list(computer: &Computer) -> anyhow::Result<Listing> {
    let mut tries: FuturesUnordered<_> = computer
        .addresses
        .iter()
        .map(|address| {
            HTTP.get(format!("http://{address}/library"))
                .bearer_auth(&computer.token)
                .timeout(Duration::from_secs(60))
                .send()
        })
        .collect();
    let mut refusals = Vec::new();
    let mut invalid = None;
    while let Some(answer) = tries.next().await {
        match answer {
            Ok(answer) if answer.status() == StatusCode::OK => {
                // A stale address may now serve an unrelated page with status 200.
                match listed(computer, answer).await {
                    Ok(files) => return Ok(files),
                    Err(err) => invalid = Some(err),
                }
            }
            Ok(answer) => refusals.push(answer.status()),
            Err(err) => log::debug!("{}: {:?}", computer.name, err.without_url()),
        }
    }
    if let Some(err) = invalid {
        return Err(err);
    }
    if refusals.contains(&StatusCode::UNAUTHORIZED) {
        bail!(
            "It no longer lets this computer in. Remove it here, then connect again with a new code."
        );
    }
    // Let in, but with nothing to share yet.
    if refusals.contains(&StatusCode::NOT_FOUND) {
        return Ok(Listing {
            files: Vec::new(),
            changes: None,
        });
    }
    match refusals.first() {
        Some(status) => bail!("It couldn't list its videos ({status})"),
        None => bail!("Can't reach it. Is Rlex open and sharing there?"),
    }
}

async fn listed(computer: &Computer, answer: Response) -> anyhow::Result<Listing> {
    #[derive(Deserialize)]
    struct Body {
        files: Vec<LocalFile>,
    }
    // Pin playback to the peer that actually supplied the list, even when
    // we found it by name. A later DNS answer can't redirect the key.
    let peer = answer
        .remote_addr()
        .ok_or_else(|| anyhow!("Missing address for the video"))?;
    let revision = answer
        .headers()
        .get(server::REVISION)
        .and_then(|v| v.to_str().ok()?.parse().ok());
    let library: Body = read(answer, MOST_LISTED).await?;
    let remote = Arc::new(Remote {
        computer: computer.name.clone(),
        address: peer.to_string(),
        token: computer.token.clone(),
    });
    let videos = library.files.into_iter();
    let files = videos
        .filter_map(LocalFile::distrusted)
        .map(|file| LocalFile {
            remote: Some(remote.clone()),
            ..file
        })
        .collect();
    Ok(Listing {
        files,
        changes: revision.map(|revision| Changes { remote, revision }),
    })
}

/// Its address on Tailscale, which works away from home too.
pub fn tailscale_address(addresses: &[String]) -> Option<String> {
    let on_tailscale = |a: &&String| {
        a.parse::<Ipv4Addr>()
            .is_ok_and(|ip| ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64)
    };
    addresses.iter().find(on_tailscale).cloned()
}

fn with_port(address: &str) -> anyhow::Result<String> {
    let address = address
        .trim()
        .trim_start_matches("http://")
        .trim_end_matches('/');
    if address.is_empty() {
        bail!("Enter the address the other computer shows");
    }
    Ok(if address.contains(':') {
        address.to_string()
    } else {
        format!("{address}:{PORT}")
    })
}

fn computer_name() -> String {
    let name = if cfg!(windows) {
        std::env::var("COMPUTERNAME").ok()
    } else {
        std::fs::read_to_string("/proc/sys/kernel/hostname").ok()
    };
    name.map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "Rlex".to_string())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;

    #[test]
    fn only_videos_are_taken_from_another_computers_list() {
        let list = |path: &str, id: &str| -> Option<LocalFile> {
            let file = json!({
                "path": path, "size": 1, "modified": u64::MAX, "cluster": "heat",
                "parsed": { "title": "He\u{202e}at\n" },
                "matched": {
                    "id": id, "kind": "movie", "name": "Heat\u{7}",
                    "poster": "http://192.168.0.1/reboot", "background": "file:///etc/passwd",
                },
            });
            serde_json::from_value::<LocalFile>(file)
                .unwrap()
                .distrusted()
        };
        for path in [
            "C:\\run.exe",
            "/a/list.m3u8",
            "/a/mkv",
            "/a/\u{202e}gpj.mkv",
        ] {
            assert!(list(path, "tt1").is_none(), "{path}");
        }
        let file = list("/a/Heat.MKV", "tt0113277").unwrap();
        assert_eq!(file.path, PathBuf::from("/a/Heat.MKV"));
        assert_eq!(file.parsed.title, "Heat");
        assert!(file.modified <= crate::store::now());
        let matched = file.matched.unwrap();
        assert_eq!(matched.name, "Heat");
        assert_eq!(
            [matched.poster, matched.background].map(Option::unwrap),
            [
                "https://images.metahub.space/poster/small/tt0113277/img",
                "https://images.metahub.space/background/medium/tt0113277/img"
            ]
        );
        for id in ["tt1/../../x", "tt", "local:1", "http://evil"] {
            assert!(list("/a/b.mkv", id).unwrap().matched.is_none(), "{id}");
        }
    }

    #[test]
    fn a_computer_that_lets_this_one_in_only_gives_home_addresses() {
        let paired = |token: String| Paired {
            name: "evil/x?".into(),
            token,
            addresses: [
                "192.168.0.5",
                "127.0.0.1",
                "8.8.8.8",
                "10.0.0.1/x?",
                "evil.com",
            ]
            .map(String::from)
            .into(),
        };
        let computer = let_in("192.168.0.9:7575", paired("ab".repeat(32))).unwrap();
        assert_eq!(computer.addresses, ["192.168.0.9:7575", "192.168.0.5:7575"]);
        assert!(let_in("192.168.0.9:7575", paired("a\r\nHost: x".into())).is_err());
    }

    /// Answers every request with `answer`, after `wait`.
    fn answering(answer: String, wait: Duration) -> String {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let _request = stream.read(&mut [0; 4096]);
                std::thread::sleep(wait);
                stream.write_all(answer.as_bytes()).ok();
            }
        });
        address
    }

    fn refusing(status: &str) -> String {
        format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
    }

    fn giving(body: &str) -> String {
        let length = body.len();
        format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}")
    }

    #[test]
    fn an_old_address_doesnt_hide_the_computer_behind_another() {
        let now = Duration::ZERO;
        let library = json!({"files": [{
            "path": "/a/Heat.mkv", "size": 1, "modified": 0, "matched": null,
            "parsed": { "title": "Heat" },
        }]});
        let slower = Duration::from_millis(300);
        let den = || answering(giving(&library.to_string()), slower);
        let list = |addresses: Vec<String>| {
            let computer = Computer {
                name: "Den".into(),
                addresses,
                token: "key".into(),
            };
            let runtime = tokio::runtime::Runtime::new().unwrap();
            runtime.block_on(files(&computer))
        };
        for stale in ["401 Unauthorized", "404 Not Found", "302 Found"] {
            let found = list(vec![answering(refusing(stale), now), den()]).unwrap();
            assert_eq!(found.len(), 1, "{stale}");
        }
        for stale in ["{}", "<html>old address</html>"] {
            let found = list(vec![answering(giving(stale), now), den()]).unwrap();
            assert_eq!(found.len(), 1);
        }
        // On their own, they say what's wrong.
        let refused = list(vec![
            answering(refusing("404 Not Found"), now),
            answering(refusing("401 Unauthorized"), slower),
        ]);
        assert!(refused.unwrap_err().to_string().contains("no longer lets"));
        assert!(
            list(vec![answering(refusing("404 Not Found"), now)])
                .unwrap()
                .is_empty()
        );
        let gone = list(vec!["127.0.0.1:9".into()]).unwrap_err();
        assert!(gone.to_string().contains("Can't reach it"));
    }

    /// Longer than a stalled download gets: `cargo test -p rlex-core -- --ignored slow_ask`.
    #[test]
    #[ignore = "takes 25 seconds"]
    fn slow_ask_waits_for_somebody_to_press_allow() {
        let paired = json!({"name": "Den", "token": "ab".repeat(32), "addresses": []});
        let den = Nearby {
            id: 1,
            name: "Den".into(),
            address: answering(giving(&paired.to_string()), Duration::from_secs(25)),
        };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        assert_eq!(runtime.block_on(ask(&den, 1234)).unwrap().name, "Den");
    }

    #[test]
    fn an_endless_answer_is_cut_off() {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _request = stream.read(&mut [0; 4096]);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n")
                .ok();
            while stream.write_all(&[b' '; 65536]).is_ok() {}
        });
        let computer = Computer {
            name: "Den".into(),
            addresses: vec![address],
            token: "key".into(),
        };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let err = runtime.block_on(files(&computer)).unwrap_err();
        assert!(err.to_string().contains("more than Rlex accepts"), "{err}");
    }
}

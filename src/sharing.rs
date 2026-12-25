//! Watching what's on the user's other computers. One computer shares its
//! library ([`crate::server`]); the others pair with it once, with a code, and
//! then list and play its files next to their own.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use anyhow::{anyhow, bail};
use futures::FutureExt as _;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};

use crate::library::{Library, LocalFile};
use crate::server::Paired;

pub const PORT: u16 = 7575;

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

static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .read_timeout(Duration::from_secs(20))
        // These are the user's own computers, never behind a proxy.
        .no_proxy()
        .build()
        .expect("HTTP client")
});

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
        log::warn!("pairing: {err:?}");
        anyhow!("Nothing answered at {typed}. Check that Rlex is open and sharing there, and that both computers are on the same network.")
    })?;
    match answer.status() {
        StatusCode::OK => {}
        StatusCode::FORBIDDEN => bail!(
            "That code isn't right. Each code works once, so check what the other computer shows now."
        ),
        StatusCode::TOO_MANY_REQUESTS => bail!("Too many tries. Wait a second, then try again."),
        status => bail!("{typed} answered, but it isn't Rlex ({status})"),
    }
    let paired: Paired = answer.json().await?;
    let port = typed.rsplit_once(':').map_or("", |(_, port)| port);
    let mut addresses = vec![typed.clone()];
    // The name still finds it on the home network once the router has given it
    // another address.
    let by_name = format!("{}.local", paired.name);
    for host in paired.addresses.iter().chain([&by_name]) {
        let address = format!("{host}:{port}");
        if !addresses.contains(&address) {
            addresses.push(address);
        }
    }
    Ok(Computer {
        name: paired.name,
        addresses,
        token: paired.token,
    })
}

/// The files `computer` shares, from whichever of its addresses answers first.
pub async fn files(computer: &Computer) -> anyhow::Result<Vec<LocalFile>> {
    let tries = computer.addresses.iter().map(|address| {
        async move {
            let answer = HTTP
                .get(format!("http://{address}/library"))
                .bearer_auth(&computer.token)
                .send()
                .await?;
            anyhow::Ok((address, answer))
        }
        .boxed()
    });
    let ((address, answer), _) = futures::future::select_ok(tries).await.map_err(|err| {
        log::debug!("{}: {err:?}", computer.name);
        anyhow!("Can't reach it. Is Rlex open and sharing there?")
    })?;
    if answer.status() == StatusCode::UNAUTHORIZED {
        bail!(
            "It no longer lets this computer in. Remove it here, then connect again with a new code."
        );
    }
    if answer.status() == StatusCode::NOT_FOUND {
        return Ok(Vec::new());
    }
    let library: Library = answer.error_for_status()?.json().await?;
    let remote = Arc::new(Remote {
        computer: computer.name.clone(),
        address: address.clone(),
        token: computer.token.clone(),
    });
    let mut files = library.files;
    for file in &mut files {
        file.remote = Some(remote.clone());
    }
    Ok(files)
}

/// The address to read out: the one this computer reaches its network from,
/// not one a virtual machine or a VPN added. Finding it sends nothing.
pub fn home_address(addresses: &[String]) -> Option<String> {
    let route = || {
        let socket = std::net::UdpSocket::bind("0.0.0.0:0")?;
        socket.connect("192.0.2.1:9")?;
        socket.local_addr()
    };
    let used = route().map(|a| a.ip().to_string()).unwrap_or_default();
    addresses
        .iter()
        .find(|a| **a == used)
        .or(addresses.first())
        .cloned()
}

/// Its address on Tailscale, which works away from home too.
pub fn tailscale_address(addresses: &[String]) -> Option<String> {
    let on_tailscale = |a: &&String| {
        a.parse::<std::net::Ipv4Addr>()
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

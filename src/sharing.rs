//! Watching what's on the user's other computers. One computer shares its
//! library through `rlex-share`, a small server written in Blood that Rlex
//! runs beside itself (`share/`); the others pair with it once, with a code,
//! and then list and play its files next to their own.

use std::io::{BufRead as _, BufReader, Read as _};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use anyhow::{Context as _, anyhow, bail};
use futures::FutureExt as _;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};

use crate::library::{Library, LocalFile};
use crate::store;

pub const PORT: u16 = 7575;

/// What this computer shares, and with whom. `rlex-share` reads the name and
/// the devices from the file.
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

/// What `rlex-share` reports, a line of JSON each.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    Listening {
        addresses: Vec<String>,
        code: String,
    },
    Paired {
        name: String,
        token: String,
        code: String,
    },
    /// It ended, and why.
    #[serde(skip)]
    Stopped(String),
}

/// `rlex-share`, running until this is dropped.
pub struct Server(Child);

impl Server {
    /// `heard` gets each event, on another thread.
    pub fn start(port: u16, heard: impl Fn(Event) + Send + 'static) -> anyhow::Result<Self> {
        let program = std::env::current_exe()?
            .with_file_name(format!("rlex-share{}", std::env::consts::EXE_SUFFIX));
        if !program.exists() {
            bail!(
                "rlex-share is missing from Rlex's folder ({})",
                program.display()
            );
        }
        let mut command = Command::new(program);
        command
            .arg(store::data_dir())
            .arg(port.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command.spawn().context("starting rlex-share")?;
        let (out, mut err) = (child.stdout.take(), child.stderr.take());
        std::thread::Builder::new()
            .name("rlex-share".into())
            .spawn(move || {
                for line in BufReader::new(out.expect("piped"))
                    .lines()
                    .map_while(Result::ok)
                {
                    match serde_json::from_str(&line) {
                        Ok(event) => heard(event),
                        Err(problem) => log::warn!("rlex-share said {line:?}: {problem}"),
                    }
                }
                let mut why = String::new();
                let _ = err.as_mut().expect("piped").read_to_string(&mut why);
                heard(Event::Stopped(why.trim().to_string()));
            })?;
        Ok(Self(child))
    }
}

impl Drop for Server {
    /// It stops once its input closes.
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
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
    #[derive(Deserialize)]
    struct Paired {
        name: String,
        token: String,
        addresses: Vec<String>,
    }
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

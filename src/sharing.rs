//! Letting the user's other computers watch what's on this one, through
//! `rlex-share`, a small server written in Blood that Rlex runs beside itself
//! (`share/`). Another computer pairs with it once, with a code.

use std::io::{BufRead as _, BufReader, Read as _};
use std::process::{Child, Command, Stdio};

use anyhow::{Context as _, bail};
use serde::{Deserialize, Serialize};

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

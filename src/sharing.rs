//! Letting the user's other computers watch what's on this one. Each pairs
//! with it once, with a code; [`crate::server`] does the sending.

use serde::{Deserialize, Serialize};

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

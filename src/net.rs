//! Finding the address that a phone on the same Wi-Fi can reach.

use std::net::{IpAddr, Ipv4Addr, UdpSocket};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub ip: Ipv4Addr,
    pub interface: String,
}

/// Local network addresses, with the most likely one first.
///
/// PCs often have several, because virtual machines and VPNs add their own.
#[must_use]
pub fn addresses() -> Vec<Address> {
    let mut found: Vec<Address> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|interface| match interface.ip() {
            IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_link_local() => Some(Address {
                ip,
                interface: interface.name,
            }),
            _ => None,
        })
        .collect();
    let main = main_address();
    found.sort_by_key(|address| (Some(address.ip) != main, !address.ip.is_private()));
    found
}

/// The address used to reach the internet. Connecting a UDP socket only picks
/// a route, and sends nothing.
fn main_address() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(1, 1, 1, 1), 80)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) => Some(ip),
        IpAddr::V6(_) => None,
    }
}

#[must_use]
pub fn pc_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .map(|name| name.trim().to_owned())
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "PC".to_owned())
}

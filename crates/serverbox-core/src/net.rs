// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

//! Network address helpers.
//!
//! The utility must show an address a player can actually reach. A plain
//! "route to 8.8.8.8" probe is not enough on developer machines: WireGuard,
//! Hyper-V, WSL and other virtual adapters can win that route and produce an
//! address the game cannot use. We enumerate interfaces and prefer a physical
//! private LAN adapter.

use std::net::Ipv4Addr;

/// One IPv4 interface address together with the OS adapter name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanInterface {
    pub name: String,
    pub ip: Ipv4Addr,
}

const VIRTUAL_HINTS: &[&str] = &[
    "vethernet",
    "hyper-v",
    "wsl",
    "docker",
    "veth",
    "virbr",
    "vmware",
    "virtualbox",
    "vbox",
    "tailscale",
    "wireguard",
    "vpn",
    "tun",
    "tap",
    "zerotier",
    "hamachi",
    "radmin",
    "loopback",
    "bluetooth",
];

fn is_virtual_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    VIRTUAL_HINTS.iter().any(|hint| lower.contains(hint))
}

fn is_usable_ipv4(ip: Ipv4Addr) -> bool {
    ip.is_private() && !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified()
}

fn score(interface: &LanInterface) -> i32 {
    let lower = interface.name.to_ascii_lowercase();
    let mut score = 0;
    if lower.contains("ethernet") {
        score += 100;
    }
    if lower.contains("wi-fi") || lower.contains("wifi") || lower.contains("wlan") {
        score += 90;
    }
    if lower.contains("wireless") {
        score += 80;
    }
    // A classic home/office LAN is the safest default for the game client.
    if interface.ip.octets()[0] == 192 && interface.ip.octets()[1] == 168 {
        score += 30;
    } else if interface.ip.octets()[0] == 10 {
        score += 20;
    } else if interface.ip.octets()[0] == 172 {
        score += 10;
    }
    score
}

/// Pick the most suitable private IPv4 address from an interface list.
///
/// Returns `None` when only virtual/VPN/public addresses are present. The
/// caller can then fall back to a route probe or loopback.
pub fn pick_lan_ipv4(interfaces: &[LanInterface]) -> Option<Ipv4Addr> {
    let physical = interfaces
        .iter()
        .filter(|interface| is_usable_ipv4(interface.ip) && !is_virtual_name(&interface.name))
        .max_by_key(|interface| score(interface));
    physical.map(|interface| interface.ip)
}

/// Enumerate this machine's interfaces and return the best LAN address.
pub fn best_lan_ipv4() -> Option<Ipv4Addr> {
    let addresses = if_addrs::get_if_addrs().ok()?;
    let interfaces: Vec<LanInterface> = addresses
        .into_iter()
        .filter_map(|interface| match interface.addr {
            if_addrs::IfAddr::V4(v4) => Some(LanInterface {
                name: interface.name,
                ip: v4.ip,
            }),
            if_addrs::IfAddr::V6(_) => None,
        })
        .collect();
    pick_lan_ipv4(&interfaces)
}

/// Names of active VPN-style adapters (WireGuard, OpenVPN, TAP/TUN...).
///
/// A VPN can break the Steam client that `srcds` initializes: the embedded
/// client needs UDP to Steam, and many VPNs either block it or present a
/// shared address Steam rate-limits. The app cannot fix the network, but it
/// can warn the user and explain what to change.
pub fn vpn_adapters(interfaces: &[LanInterface]) -> Vec<String> {
    interfaces
        .iter()
        .filter(|interface| {
            let lower = interface.name.to_ascii_lowercase();
            [
                "vpn",
                "wireguard",
                "tun",
                "tap",
                "wintun",
                "openvpn",
                "tailscale",
                "zerotier",
                "nordlynx",
            ]
            .iter()
            .any(|hint| lower.contains(hint))
        })
        .map(|interface| interface.name.clone())
        .collect()
}

/// Active VPN adapters on this machine, if any.
pub fn active_vpn_adapters() -> Vec<String> {
    let Ok(addresses) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let interfaces: Vec<LanInterface> = addresses
        .into_iter()
        .map(|interface| LanInterface {
            name: interface.name,
            ip: match interface.addr {
                if_addrs::IfAddr::V4(v4) => v4.ip,
                if_addrs::IfAddr::V6(_) => Ipv4Addr::UNSPECIFIED,
            },
        })
        .collect();
    vpn_adapters(&interfaces)
}

/// Return true when both UDP and TCP can be bound on `port` right now.
///
/// Docker's Windows port proxy silently falls back to an IPv6-only listener
/// when the IPv4 socket is already taken. Checking before container creation
/// turns that silent failure into a clear error.
pub fn is_port_available(port: u16) -> bool {
    let udp = std::net::UdpSocket::bind(("0.0.0.0", port)).is_ok();
    let tcp = std::net::TcpListener::bind(("0.0.0.0", port)).is_ok();
    udp && tcp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_vpn_adapters_only() {
        let interfaces = vec![
            iface("Ethernet", "192.168.1.10"),
            iface("hidemy.name_VPN", "10.0.0.2"),
            iface("vEthernet (WSL (Hyper-V firewall))", "172.20.0.1"),
        ];
        assert_eq!(
            vpn_adapters(&interfaces),
            vec!["hidemy.name_VPN".to_string()],
            "only the VPN adapter is reported, not Ethernet or WSL"
        );
    }

    fn iface(name: &str, ip: &str) -> LanInterface {
        LanInterface {
            name: name.to_string(),
            ip: ip.parse().unwrap(),
        }
    }

    #[test]
    fn prefers_physical_ethernet_over_wireguard_and_hyperv() {
        let interfaces = vec![
            iface("WireGuard Tunnel", "10.73.236.170"),
            iface("vEthernet (WSL (Hyper-V firewall))", "172.27.176.1"),
            iface("Ethernet", "192.168.1.90"),
        ];
        assert_eq!(
            pick_lan_ipv4(&interfaces),
            Some("192.168.1.90".parse().unwrap())
        );
    }

    #[test]
    fn prefers_wifi_when_it_is_the_only_physical_adapter() {
        let interfaces = vec![
            iface("hidemy.name_VPN", "10.8.0.2"),
            iface("Wi-Fi", "192.168.0.44"),
        ];
        assert_eq!(
            pick_lan_ipv4(&interfaces),
            Some("192.168.0.44".parse().unwrap())
        );
    }

    #[test]
    fn accepts_physical_adapter_on_ten_range() {
        let interfaces = vec![iface("Ethernet 2", "10.20.30.40")];
        assert_eq!(
            pick_lan_ipv4(&interfaces),
            Some("10.20.30.40".parse().unwrap())
        );
    }

    #[test]
    fn vpn_adapters_matches_common_tunnels_without_hardcoding_a_brand() {
        let interfaces = vec![
            iface("Ethernet", "192.168.1.10"),
            iface("WireGuard Tunnel", "10.0.0.2"),
            iface("ProtonVPN TUN", "10.2.0.2"),
            iface("Tailscale", "100.64.0.1"),
        ];
        let found = vpn_adapters(&interfaces);
        assert!(found.contains(&"WireGuard Tunnel".to_string()));
        assert!(found.contains(&"ProtonVPN TUN".to_string()));
        assert!(found.contains(&"Tailscale".to_string()));
        assert!(!found.contains(&"Ethernet".to_string()));
    }

    #[test]
    fn returns_none_for_vpn_only() {
        let interfaces = vec![
            iface("WireGuard Tunnel", "10.73.236.170"),
            iface("vEthernet (Default Switch)", "172.17.192.1"),
        ];
        assert_eq!(pick_lan_ipv4(&interfaces), None);
    }

    #[test]
    fn ignores_public_and_loopback_addresses() {
        let interfaces = vec![
            iface("Ethernet", "8.8.8.8"),
            iface("Ethernet", "127.0.0.1"),
            iface("Ethernet", "169.254.10.20"),
        ];
        assert_eq!(pick_lan_ipv4(&interfaces), None);
    }
}

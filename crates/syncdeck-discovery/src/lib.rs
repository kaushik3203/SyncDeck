//! Zero-internet mDNS (`_lanbridge._tcp.local.`) discovery and local subnet helpers.

use if_addrs::IfAddr;
use mdns_sd::{ServiceDaemon, ServiceInfo};
use std::collections::HashMap;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr};
use syncdeck_protocol::{HostOs, PROTOCOL_VERSION};

/// mDNS service type advertised by SyncDeck desktop receivers (trailing dot required by `mdns-sd`).
pub const MDNS_SERVICE_TYPE: &str = "_lanbridge._tcp.local.";

/// Metadata advertised over local LAN / Wi-Fi Hotspot mDNS.
#[derive(Debug, Clone)]
pub struct ServiceAdvertisement {
    pub instance_name: String,
    pub port: u16,
    pub host_os: HostOs,
    pub receiver_version: String,
    pub bind_ips: Vec<Ipv4Addr>,
}

/// Errors produced by local discovery operations.
#[derive(Debug)]
pub enum DiscoveryError {
    NoUsableLanInterface,
    Mdns(String),
}

impl fmt::Display for DiscoveryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoUsableLanInterface => {
                write!(f, "no usable LAN or Wi-Fi Hotspot IPv4 interface found")
            }
            Self::Mdns(err) => write!(f, "mDNS error: {err}"),
        }
    }
}

impl std::error::Error for DiscoveryError {}

/// Returns `true` if `ip` is a routable local LAN / Hotspot RFC1918 IPv4 address.
pub fn is_private_lan_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == 10
        || (octets[0] == 172 && (16..=31).contains(&octets[1]))
        || (octets[0] == 192 && octets[1] == 168)
}

/// Returns `true` if an interface IPv4 address should be excluded from LAN discovery.
pub fn is_excluded_ipv4(ip: Ipv4Addr) -> bool {
    ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() || ip.is_multicast()
}

fn is_likely_virtual_adapter(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("vethernet")
        || lower.contains("wsl")
        || lower.contains("docker")
        || lower.contains("vmware")
        || lower.contains("virtualbox")
        || lower.contains("tailscale")
        || lower.contains("wireguard")
}

/// Enumerates usable local IPv4 addresses, prioritizing physical Wi-Fi/Hotspot/LAN adapters.
pub fn enumerate_lan_ipv4() -> Vec<Ipv4Addr> {
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };

    let mut primary = Vec::new();
    let mut secondary = Vec::new();

    for iface in ifaces {
        if let IfAddr::V4(v4) = iface.addr {
            let ip = v4.ip;
            if is_excluded_ipv4(ip) {
                continue;
            }
            if is_private_lan_ipv4(ip) && !is_likely_virtual_adapter(&iface.name) {
                if !primary.contains(&ip) {
                    primary.push(ip);
                }
            } else if !secondary.contains(&ip) {
                secondary.push(ip);
            }
        }
    }

    primary.extend(secondary);
    primary
}

/// Detects potential AP-isolation or missing-LAN conditions and returns a human-readable warning.
pub fn detect_ap_isolation_risk(ips: &[Ipv4Addr]) -> Option<String> {
    if ips.is_empty() {
        return Some(
            "No private LAN/Hotspot IPv4 detected. Connect PC and phone to the same Wi-Fi or PC Hotspot (AP isolation disabled)."
                .to_string(),
        );
    }
    None
}

/// Active mDNS advertisement handle. Dropping or calling `shutdown` unregisters the service.
pub struct MdnsAdvertiser {
    daemon: ServiceDaemon,
    fullname: String,
}

impl MdnsAdvertiser {
    /// Starts advertising `_lanbridge._tcp.local.` on the local subnet without external internet.
    pub fn start(ad: &ServiceAdvertisement) -> Result<Self, DiscoveryError> {
        if ad.bind_ips.is_empty() {
            return Err(DiscoveryError::NoUsableLanInterface);
        }

        let daemon = ServiceDaemon::new().map_err(|e| DiscoveryError::Mdns(e.to_string()))?;
        let host_label = format!("{}.local.", sanitize_label(&ad.instance_name));
        let ip_list: Vec<IpAddr> = ad.bind_ips.iter().copied().map(IpAddr::V4).collect();
        let port_str = ad.port.to_string();

        let mut properties = HashMap::new();
        properties.insert("proto".to_string(), PROTOCOL_VERSION.to_string());
        properties.insert("os".to_string(), ad.host_os.as_str().to_string());
        properties.insert("ver".to_string(), ad.receiver_version.clone());
        properties.insert("port".to_string(), port_str);

        let service_info = ServiceInfo::new(
            MDNS_SERVICE_TYPE,
            &ad.instance_name,
            &host_label,
            ip_list.as_slice(),
            ad.port,
            Some(properties),
        )
        .map_err(|e| DiscoveryError::Mdns(e.to_string()))?;

        let fullname = service_info.get_fullname().to_string();
        daemon
            .register(service_info)
            .map_err(|e| DiscoveryError::Mdns(e.to_string()))?;

        Ok(Self { daemon, fullname })
    }

    /// Returns the registered full mDNS service name.
    pub fn fullname(&self) -> &str {
        &self.fullname
    }

    /// Unregisters the service and shuts down the mDNS daemon cleanly.
    pub fn shutdown(self) {
        if let Ok(receiver) = self.daemon.unregister(&self.fullname) {
            let _ = receiver.recv_timeout(std::time::Duration::from_millis(250));
        }
        let _ = self.daemon.shutdown();
    }
}

fn sanitize_label(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "syncdeck-host".to_string()
    } else {
        cleaned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_loopback_and_link_local_addresses() {
        assert!(is_excluded_ipv4(Ipv4Addr::LOCALHOST));
        assert!(is_excluded_ipv4(Ipv4Addr::new(169, 254, 12, 34)));
        assert!(!is_excluded_ipv4(Ipv4Addr::new(192, 168, 137, 1)));
    }

    #[test]
    fn identifies_private_lan_and_hotspot_subnets() {
        assert!(is_private_lan_ipv4(Ipv4Addr::new(192, 168, 137, 1)));
        assert!(is_private_lan_ipv4(Ipv4Addr::new(10, 0, 0, 5)));
        assert!(is_private_lan_ipv4(Ipv4Addr::new(172, 20, 10, 1)));
        assert!(!is_private_lan_ipv4(Ipv4Addr::new(8, 8, 8, 8)));
    }

    #[test]
    fn ap_isolation_warning_only_when_no_ips() {
        assert!(detect_ap_isolation_risk(&[]).is_some());
        assert!(detect_ap_isolation_risk(&[Ipv4Addr::new(192, 168, 1, 10)]).is_none());
    }
}

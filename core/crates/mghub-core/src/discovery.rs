//! LAN discovery via mDNS/DNS-SD (`_mghub._tcp.local.`).
//!
//! Discovery is only a hint: it tells us where to find devices and what they
//! claim to be. Identity is always verified by TLS pinning afterwards.

use std::collections::HashMap;
use std::net::IpAddr;
use std::thread::JoinHandle;
use std::time::Instant;

use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use tokio::sync::mpsc;

use crate::config::discovery as cfg;
use crate::util::{b64_decode, is_auto_dial_addr, validate_device_id, validate_device_name};

pub const SERVICE_TYPE: &str = "_mghub._tcp.local.";

/// Maximum mDNS fullname length we track.
const MAX_FULLNAME_LEN: usize = 255;

/// Bounded, TTL-evicted map of advertised mDNS fullnames to peer ids.
struct KnownRecords {
    entries: HashMap<String, (String, Instant)>,
}

impl KnownRecords {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    fn prune(&mut self, now: Instant) {
        self.entries
            .retain(|_, (_, seen)| now.duration_since(*seen) <= cfg::RECORD_TTL);
    }

    fn insert(&mut self, now: Instant, fullname: String, peer_id: String) {
        self.prune(now);
        if !self.entries.contains_key(&fullname) && self.entries.len() >= cfg::MAX_KNOWN_RECORDS {
            if let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, seen))| *seen)
                .map(|(name, _)| name.clone())
            {
                self.entries.remove(&oldest);
            }
        }
        self.entries.insert(fullname, (peer_id, now));
    }

    fn remove(&mut self, now: Instant, fullname: &str) -> Option<String> {
        self.prune(now);
        self.entries.remove(fullname).map(|(peer_id, _)| peer_id)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Validate a single advertised record before forwarding it to the supervisor.
fn validate_record(device_id: &str, pin: &str, name: &str, port: u16) -> bool {
    port != 0
        && validate_device_id(device_id).is_ok()
        && validate_device_name(name).is_ok()
        && b64_decode(pin).is_ok_and(|bytes| bytes.len() == 32)
}

/// Events produced by the discovery thread.
#[derive(Clone, Debug)]
pub enum DiscoveryEvent {
    Resolved {
        device_id: String,
        name: String,
        pin: String,
        addr: IpAddr,
        port: u16,
    },
    Removed {
        device_id: String,
    },
}

/// Handle to the running mDNS daemon; dropping it shuts discovery down.
pub struct Discovery {
    daemon: ServiceDaemon,
    browse_thread: Option<JoinHandle<()>>,
}

impl Discovery {
    /// Advertise this node and browse for other nodes. Returns `None` (with a
    /// log line) if the platform refuses multicast, since discovery is optional.
    pub fn start(
        device_id: &str,
        name: &str,
        pin: &str,
        port: u16,
        events: mpsc::Sender<DiscoveryEvent>,
    ) -> Option<Self> {
        match Self::try_start(device_id, name, pin, port, events) {
            Ok(discovery) => Some(discovery),
            Err(err) => {
                tracing::warn!("mDNS discovery unavailable: {err}");
                None
            }
        }
    }

    fn try_start(
        device_id: &str,
        name: &str,
        pin: &str,
        port: u16,
        events: mpsc::Sender<DiscoveryEvent>,
    ) -> std::result::Result<Self, String> {
        // Owned copies so the browse thread can outlive this call.
        let device_id = device_id.to_string();
        let daemon = ServiceDaemon::new().map_err(|e| e.to_string())?;

        let host = format!("{device_id}.local.");
        let mut props = HashMap::new();
        props.insert("id".to_string(), device_id.to_string());
        props.insert("pk".to_string(), pin.to_string());
        props.insert("v".to_string(), "1".to_string());
        props.insert("name".to_string(), name.to_string());

        // Empty IP list + enable_addr_auto() advertises all current LAN addresses.
        let info = ServiceInfo::new(SERVICE_TYPE, &device_id, &host, "", port, props)
            .map_err(|e| e.to_string())?
            .enable_addr_auto();
        daemon.register(info).map_err(|e| e.to_string())?;

        let receiver = daemon.browse(SERVICE_TYPE).map_err(|e| e.to_string())?;
        let browse_thread = std::thread::Builder::new()
            .name("mghub-mdns".into())
            .spawn(move || {
                // fullname -> device id, so removals can be attributed.
                let mut known = KnownRecords::new();
                while let Ok(event) = receiver.recv() {
                    match event {
                        ServiceEvent::ServiceResolved(resolved) => {
                            let fullname = resolved.get_fullname().to_string();
                            if fullname.len() > MAX_FULLNAME_LEN {
                                continue;
                            }
                            let Some(peer_id) = resolved.get_property_val_str("id") else {
                                continue;
                            };
                            if peer_id == device_id {
                                continue; // ourselves
                            }
                            let Some(peer_pin) = resolved.get_property_val_str("pk") else {
                                continue;
                            };
                            let Some(peer_name) = resolved.get_property_val_str("name") else {
                                continue;
                            };
                            let port = resolved.get_port();
                            if !validate_record(peer_id, peer_pin, peer_name, port) {
                                tracing::debug!(
                                    "ignoring invalid mDNS record for {fullname:?}"
                                );
                                continue;
                            }
                            let Some(addr) = pick_address(&resolved) else {
                                continue;
                            };
                            known.insert(Instant::now(), fullname, peer_id.to_string());
                            match events.try_send(DiscoveryEvent::Resolved {
                                device_id: peer_id.to_string(),
                                name: peer_name.to_string(),
                                pin: peer_pin.to_string(),
                                addr,
                                port,
                            }) {
                                Ok(()) => {}
                                Err(mpsc::error::TrySendError::Full(_)) => {
                                    tracing::debug!("discovery event queue full; dropping event");
                                }
                                Err(mpsc::error::TrySendError::Closed(_)) => break,
                            }
                        }
                        ServiceEvent::ServiceRemoved(_service_type, fullname) => {
                            if let Some(peer_id) = known.remove(Instant::now(), &fullname) {
                                match events.try_send(DiscoveryEvent::Removed { device_id: peer_id }) {
                                    Ok(()) => {}
                                    Err(mpsc::error::TrySendError::Full(_)) => {
                                        tracing::debug!("discovery event queue full; dropping event");
                                    }
                                    Err(mpsc::error::TrySendError::Closed(_)) => break,
                                }
                            }
                        }
                        _ => {}
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        Ok(Self {
            daemon,
            browse_thread: Some(browse_thread),
        })
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        // Shutting the daemon down closes the browse channel, ending the thread.
        let _ = self.daemon.shutdown();
        if let Some(handle) = self.browse_thread.take() {
            let _ = handle.join();
        }
    }
}

/// Prefer a routable non-loopback IPv4 address, then any routable address,
/// then loopback (two nodes on one machine, e.g. during development). Link-local,
/// multicast and unspecified destinations are ignored.
fn pick_address(resolved: &mdns_sd::ResolvedService) -> Option<IpAddr> {
    let addrs: Vec<IpAddr> = resolved.addresses.iter().map(|a| a.to_ip_addr()).collect();
    let auto_dial = |ip: &&IpAddr| is_auto_dial_addr(**ip);
    let usable = |ip: &&IpAddr| !ip.is_unspecified() && !ip.is_multicast();
    addrs
        .iter()
        .filter(auto_dial)
        .find(|ip| ip.is_ipv4())
        .or_else(|| addrs.iter().find(auto_dial))
        .or_else(|| {
            addrs
                .iter()
                .filter(usable)
                .find(|ip| ip.is_ipv4() && ip.is_loopback())
        })
        .or_else(|| addrs.iter().filter(usable).find(|ip| ip.is_loopback()))
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_mdns_records() {
        let pin = crate::util::b64_encode(&[7u8; 32]);
        assert!(validate_record("peer-1", &pin, "Phone", 45870));
        assert!(!validate_record("peer 1", &pin, "Phone", 45870));
        assert!(!validate_record("peer-1", "not-a-pin", "Phone", 45870));
        assert!(!validate_record("peer-1", &pin, "bad\nname", 45870));
        assert!(!validate_record("peer-1", &pin, "Phone", 0));
    }

    #[test]
    fn known_records_are_bounded_and_expire() {
        let mut known = KnownRecords::new();
        let start = Instant::now();
        for i in 0..cfg::MAX_KNOWN_RECORDS + 10 {
            known.insert(start, format!("{i}._mghub._tcp.local."), format!("peer{i}"));
        }
        assert_eq!(known.len(), cfg::MAX_KNOWN_RECORDS);
        known.prune(start + cfg::RECORD_TTL + std::time::Duration::from_secs(1));
        assert_eq!(known.len(), 0);

        known.insert(start, "a._mghub._tcp.local.".into(), "peer-a".into());
        assert_eq!(
            known.remove(start, "a._mghub._tcp.local."),
            Some("peer-a".into())
        );
    }
}

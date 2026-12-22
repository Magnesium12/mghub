//! LAN discovery via mDNS/DNS-SD (`_mghub._tcp.local.`).
//!
//! Discovery is only a hint: it tells us where to find devices and what they
//! claim to be. Identity is always verified by TLS pinning afterwards.

use std::collections::HashMap;
use std::net::IpAddr;
use std::thread::JoinHandle;

use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use tokio::sync::mpsc;

pub const SERVICE_TYPE: &str = "_mghub._tcp.local.";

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
                let mut known: HashMap<String, String> = HashMap::new();
                while let Ok(event) = receiver.recv() {
                    match event {
                        ServiceEvent::ServiceResolved(resolved) => {
                            let fullname = resolved.get_fullname().to_string();
                            let Some(peer_id) = resolved.get_property_val_str("id") else {
                                continue;
                            };
                            if peer_id == device_id {
                                continue; // ourselves
                            }
                            let Some(peer_pin) = resolved.get_property_val_str("pk") else {
                                continue;
                            };
                            let Some(addr) = pick_address(&resolved) else {
                                continue;
                            };
                            let peer_name = resolved
                                .get_property_val_str("name")
                                .unwrap_or("Device")
                                .to_string();
                            known.insert(fullname, peer_id.to_string());
                            match events.try_send(DiscoveryEvent::Resolved {
                                device_id: peer_id.to_string(),
                                name: peer_name,
                                pin: peer_pin.to_string(),
                                addr,
                                port: resolved.get_port(),
                            }) {
                                Ok(()) => {}
                                Err(mpsc::error::TrySendError::Full(_)) => {
                                    tracing::debug!("discovery event queue full; dropping event");
                                }
                                Err(mpsc::error::TrySendError::Closed(_)) => break,
                            }
                        }
                        ServiceEvent::ServiceRemoved(_service_type, fullname) => {
                            if let Some(peer_id) = known.remove(&fullname) {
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

/// Prefer a non-loopback IPv4 address, then any non-loopback address, then
/// loopback (two nodes on one machine, e.g. during development).
fn pick_address(resolved: &mdns_sd::ResolvedService) -> Option<IpAddr> {
    let addrs: Vec<IpAddr> = resolved.addresses.iter().map(|a| a.to_ip_addr()).collect();
    let lan = |ip: &&IpAddr| !ip.is_loopback();
    addrs
        .iter()
        .filter(lan)
        .find(|ip| ip.is_ipv4())
        .or_else(|| addrs.iter().find(lan))
        .or_else(|| addrs.iter().find(|ip| ip.is_ipv4() && ip.is_loopback()))
        .or_else(|| addrs.first())
        .copied()
}

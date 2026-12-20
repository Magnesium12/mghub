//! Linux presence reporter: battery/charging from UPower (sysfs fallback)
//! and network class from sysfs. Periodic snapshots are pushed into the core,
//! which broadcasts changes to connected peers.

use std::path::Path;
use std::sync::Arc;
use std::thread;

use mghub_core::state::DeviceStatus;
use mghub_core::Node;

use crate::config::adapters;

const REPORT_INTERVAL: std::time::Duration = adapters::STATUS_REPORT_INTERVAL;

/// Start periodic status polling and core updates.
pub fn start(node: Arc<Node>, rt: tokio::runtime::Handle) {
    let _ = thread::Builder::new()
        .name("mghub-status".into())
        .spawn(move || loop {
            let status = collect_status();
            let node = node.clone();
            rt.spawn(async move {
                if let Err(error) = node.set_local_status(Some(status)).await {
                    tracing::debug!("status update failed: {error}");
                }
            });
            thread::sleep(REPORT_INTERVAL);
        });
}

fn collect_status() -> DeviceStatus {
    let (battery_percent, charging) = read_upower().unwrap_or_else(read_sysfs_battery);
    DeviceStatus {
        battery_percent,
        charging,
        network: read_network_class(),
    }
}

/// Query UPower's aggregate DisplayDevice over the system bus.
fn read_upower() -> Option<(Option<u8>, bool)> {
    let connection = zbus::blocking::Connection::system().ok()?;
    let proxy = zbus::blocking::Proxy::new(
        &connection,
        "org.freedesktop.UPower",
        "/org/freedesktop/UPower/devices/DisplayDevice",
        "org.freedesktop.UPower.Device",
    )
    .ok()?;
    let present: bool = proxy.get_property("IsPresent").ok()?;
    if !present {
        return Some((None, false));
    }
    let percentage: f64 = proxy.get_property("Percentage").ok()?;
    let state: u32 = proxy.get_property("State").ok()?;
    // UPower DeviceState: 1 charging, 2 discharging, 4 fully-charged,
    // 5 pending-charge, 6 pending-discharge.
    let charging = matches!(state, 1 | 4 | 5);
    Some((Some(percentage.clamp(0.0, 100.0).round() as u8), charging))
}

fn read_sysfs_battery() -> (Option<u8>, bool) {
    let Ok(entries) = std::fs::read_dir("/sys/class/power_supply") else {
        return (None, false);
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        let kind = std::fs::read_to_string(dir.join("type")).unwrap_or_default();
        if kind.trim() != "Battery" {
            continue;
        }
        let capacity = std::fs::read_to_string(dir.join("capacity"))
            .ok()
            .and_then(|value| value.trim().parse::<u8>().ok());
        let status = std::fs::read_to_string(dir.join("status")).unwrap_or_default();
        let charging = matches!(status.trim(), "Charging" | "Full");
        return (capacity, charging);
    }
    (None, false)
}

fn read_network_class() -> Option<String> {
    let Ok(entries) = std::fs::read_dir("/sys/class/net") else {
        return None;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name == "lo" {
            continue;
        }
        let dir = entry.path();
        let operstate = std::fs::read_to_string(dir.join("operstate")).unwrap_or_default();
        if operstate.trim() != "up" {
            continue;
        }
        let kind = if has_wireless_marker(&dir) || name.starts_with("wl") {
            "wifi"
        } else if name.starts_with("ww") || name.starts_with("rmnet") {
            "cellular"
        } else {
            "ethernet"
        };
        return Some(kind.to_string());
    }
    Some("offline".to_string())
}

fn has_wireless_marker(dir: &Path) -> bool {
    dir.join("wireless").exists() || dir.join("phy80211").exists()
}

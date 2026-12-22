//! Linux Wi-Fi trust management: NetworkManager detection, per-network answers,
//! and the unprivileged side of the firewalld polkit helper.
//!
//! The GTK app never runs privileged commands directly. Mutating operations
//! call `/usr/bin/pkexec /usr/lib/mghub/mghub-firewall-helper <op> <uuid>`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use mghub_core::util::{now_unix, read_json_if_exists, write_atomic};

pub const HELPER_PATH: &str = "/usr/lib/mghub/mghub-firewall-helper";
pub const PKEXEC_PATH: &str = "/usr/bin/pkexec";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustAnswer {
    Yes,
    Little,
    No,
}

impl TrustAnswer {
    pub fn label(self) -> &'static str {
        match self {
            TrustAnswer::Yes => "Yes — trusted home network",
            TrustAnswer::Little => "A little — allow for 1 hour",
            TrustAnswer::No => "No — don't change anything",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            TrustAnswer::Yes => "Yes (trusted home)",
            TrustAnswer::Little => "A little (1 hour)",
            TrustAnswer::No => "No",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct TrustEntry {
    ssid: String,
    answer: TrustAnswer,
    updated_at: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct TrustFile {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    entries: BTreeMap<String, TrustEntry>,
}

pub struct TrustStore {
    path: PathBuf,
    file: TrustFile,
}

impl TrustStore {
    pub fn load(path: &Path) -> Result<Self, String> {
        let file = read_json_if_exists(path)
            .map_err(|e| e.to_string())?
            .unwrap_or_else(|| TrustFile {
                version: 1,
                entries: BTreeMap::new(),
            });
        Ok(Self {
            path: path.to_path_buf(),
            file,
        })
    }

    pub fn answer(&self, uuid: &str, ssid: &str) -> Option<TrustAnswer> {
        self.file
            .entries
            .get(uuid)
            .filter(|entry| entry.ssid == ssid)
            .map(|entry| entry.answer)
    }

    pub fn set(&mut self, uuid: &str, ssid: &str, answer: TrustAnswer) -> Result<(), String> {
        let mut next = self.file.clone();
        next.version = 1;
        next.entries.insert(
            uuid.to_string(),
            TrustEntry {
                ssid: ssid.to_string(),
                answer,
                updated_at: now_unix(),
            },
        );
        let json = serde_json::to_vec_pretty(&next)
            .map_err(|e| format!("could not serialize Wi-Fi trust settings: {e}"))?;
        write_atomic(&self.path, &json, 0o600)
            .map_err(|e| format!("could not save Wi-Fi trust settings: {e}"))?;
        self.file = next;
        Ok(())
    }

    pub fn remove(&mut self, uuid: &str) -> Result<(), String> {
        let mut next = self.file.clone();
        next.entries.remove(uuid);
        let json = serde_json::to_vec_pretty(&next)
            .map_err(|e| format!("could not serialize Wi-Fi trust settings: {e}"))?;
        write_atomic(&self.path, &json, 0o600)
            .map_err(|e| format!("could not save Wi-Fi trust settings: {e}"))?;
        self.file = next;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WifiInfo {
    pub uuid: String,
    pub ssid: String,
    pub interface: Option<String>,
    pub zone: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Dependencies {
    pub network_manager: bool,
    pub firewalld_installed: bool,
    pub firewalld_active: bool,
    pub helper_installed: bool,
    pub pkexec_installed: bool,
}

impl Dependencies {
    pub fn ready(&self) -> bool {
        self.network_manager
            && self.firewalld_installed
            && self.firewalld_active
            && self.helper_installed
            && self.pkexec_installed
    }

    pub fn missing(&self) -> Vec<&'static str> {
        let mut missing = Vec::new();
        if !self.network_manager {
            missing.push("NetworkManager (nmcli)");
        }
        if !self.firewalld_installed {
            missing.push("firewalld");
        } else if !self.firewalld_active {
            missing.push("running firewalld");
        }
        if !self.helper_installed || !self.pkexec_installed {
            missing.push("mghub firewall helper / polkit");
        }
        missing
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WifiTrustStatus {
    pub wifi: Option<WifiInfo>,
    pub answer: Option<TrustAnswer>,
    pub deps: Dependencies,
    pub manual_instructions: String,
    pub error: Option<String>,
}

fn command_exists(name: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths).any(|dir| {
                let candidate = dir.join(name);
                candidate.is_file()
            })
        })
        .unwrap_or(false)
}

fn helper_invocation() -> (String, Vec<String>) {
    // Test-only seam: release builds always launch the installed helper via
    // the fixed polkit path, ignoring environment overrides.
    #[cfg(test)]
    if let Some(path) = std::env::var_os("MGHUB_FIREWALL_HELPER") {
        // The app still runs unprivileged; the helper itself refuses mutations
        // unless its effective UID is 0.
        return (path.to_string_lossy().to_string(), Vec::new());
    }
    (
        PKEXEC_PATH.to_string(),
        vec![HELPER_PATH.to_string()],
    )
}

fn firewalld_active() -> bool {
    if command_exists("systemctl") {
        if let Ok(status) = Command::new("systemctl")
            .args(["is-active", "--quiet", "firewalld"])
            .status()
        {
            return status.success();
        }
    }
    if command_exists("pgrep") {
        if let Ok(status) = Command::new("pgrep")
            .args(["-x", "firewalld"])
            .stdout(std::process::Stdio::null())
            .status()
        {
            return status.success();
        }
    }
    Path::new("/run/firewalld").exists()
}

pub fn detect_dependencies() -> Dependencies {
    let (program, prefix_args) = helper_invocation();
    let helper_installed = if program == PKEXEC_PATH {
        Path::new(HELPER_PATH).is_file()
    } else {
        Path::new(&program).is_file()
    };
    let pkexec_installed = if program == PKEXEC_PATH {
        Path::new(PKEXEC_PATH).is_file()
    } else {
        true
    };
    let _ = prefix_args;
    Dependencies {
        network_manager: command_exists("nmcli"),
        firewalld_installed: command_exists("firewall-cmd"),
        firewalld_active: firewalld_active(),
        helper_installed,
        pkexec_installed,
    }
}

fn run_command(program: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("could not run {program}: {e}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !stderr.is_empty() {
            Err(stderr)
        } else if !stdout.is_empty() {
            Err(stdout)
        } else {
            Err(format!("{program} exited with {}", output.status))
        }
    }
}

fn default_zone() -> String {
    if let Ok(conf) = std::fs::read_to_string("/etc/firewalld/firewalld.conf") {
        for line in conf.lines() {
            if let Some(zone) = line.strip_prefix("DefaultZone=") {
                let zone = zone.trim();
                if !zone.is_empty() {
                    return zone.to_string();
                }
            }
        }
    }
    "public".to_string()
}

fn active_wifi() -> Result<Option<WifiInfo>, String> {
    let out = run_command(
        "nmcli",
        &[
            "-t",
            "-f",
            "UUID,TYPE,DEVICE",
            "connection",
            "show",
            "--active",
        ],
    )?;
    for line in out.lines() {
        let mut parts = line.splitn(3, ':');
        let (Some(uuid), Some(kind), Some(device)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if kind != "802-11-wireless" && kind != "wifi" {
            continue;
        }
        let ssid = run_command(
            "nmcli",
            &[
                "-g",
                "802-11-wireless.ssid",
                "connection",
                "show",
                "uuid",
                uuid,
            ],
        )
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
        let ssid = if ssid.is_empty() {
            run_command(
                "nmcli",
                &[
                    "-g",
                    "connection.id",
                    "connection",
                    "show",
                    "uuid",
                    uuid,
                ],
            )
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "Wi-Fi".to_string())
        } else {
            ssid
        };
        let explicit = run_command(
            "nmcli",
            &[
                "-g",
                "connection.zone",
                "connection",
                "show",
                "uuid",
                uuid,
            ],
        )
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
        let zone = if explicit.is_empty() {
            default_zone()
        } else {
            explicit
        };
        return Ok(Some(WifiInfo {
            uuid: uuid.to_string(),
            ssid,
            interface: (!device.is_empty()).then(|| device.to_string()),
            zone: Some(zone),
        }));
    }
    Ok(None)
}

fn safe_zone_name(zone: &str) -> String {
    if !zone.is_empty()
        && zone.len() <= 64
        && zone
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        zone.to_string()
    } else {
        "public".to_string()
    }
}

pub fn manual_instructions(wifi: Option<&WifiInfo>, deps: &Dependencies) -> String {
    let mut sections = Vec::new();
    if !deps.ready() {
        let missing = deps.missing();
        sections.push(format!(
            "Automatic Wi-Fi trust is unavailable because {} {} missing.",
            missing.join(", "),
            if missing.len() == 1 { "is" } else { "are" }
        ));
    }

    let zone = safe_zone_name(wifi.and_then(|w| w.zone.as_deref()).unwrap_or("public"));
    if deps.firewalld_installed {
        sections.push(format!(
            "Manual firewall setup for zone {zone}:\n\
             sudo firewall-cmd --permanent --zone={zone} --add-port=45870-45879/tcp\n\
             sudo firewall-cmd --permanent --zone={zone} --add-service=mdns\n\
             sudo firewall-cmd --reload"
        ));
    } else {
        let iface = wifi
            .and_then(|w| w.interface.as_deref())
            .filter(|name| {
                !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
            })
            .unwrap_or("wlan0");
        sections.push(format!(
            "firewalld is not installed. Allow inbound TCP 45870-45879 and mDNS (UDP 5353) \
             on {iface} using your firewall's settings. With ufw:\n\
             sudo ufw allow in on {iface} to any port 45870:45879 proto tcp\n\
             sudo ufw allow in on {iface} to any port 5353 proto udp"
        ));
    }

    if !deps.helper_installed || !deps.pkexec_installed {
        sections.push(format!(
            "To enable automatic Wi-Fi trust, install the helper and polkit policy:\n\
             sudo install -Dm755 mghub-firewall-helper {HELPER_PATH}\n\
             sudo install -Dm644 dev.mghub.Linux.policy /usr/share/polkit-1/actions/dev.mghub.Linux.policy"
        ));
    }
    if !deps.network_manager {
        sections.push(
            "NetworkManager (nmcli) was not found, so mghub cannot identify or switch the \
             Wi-Fi connection's firewalld zone automatically."
                .to_string(),
        );
    }
    sections.join("\n\n")
}

pub fn snapshot(data_dir: &Path) -> WifiTrustStatus {
    let deps = detect_dependencies();
    let mut status = WifiTrustStatus {
        wifi: None,
        answer: None,
        deps: deps.clone(),
        manual_instructions: String::new(),
        error: None,
    };
    if deps.network_manager {
        match active_wifi() {
            Ok(wifi) => {
                if let Some(info) = &wifi {
                    let path = data_dir.join("wifi_trust.json");
                    match TrustStore::load(&path) {
                        Ok(store) => status.answer = store.answer(&info.uuid, &info.ssid),
                        Err(error) => status.error = Some(error),
                    }
                }
                status.wifi = wifi;
            }
            Err(error) => status.error = Some(error),
        }
    }
    status.manual_instructions = manual_instructions(status.wifi.as_ref(), &status.deps);
    status
}

pub trait HelperRunner {
    fn run(&self, op: &str, uuid: &str) -> Result<String, String>;
}

struct RealHelper;

impl HelperRunner for RealHelper {
    fn run(&self, op: &str, uuid: &str) -> Result<String, String> {
        let (program, mut args) = helper_invocation();
        args.push(op.to_string());
        args.push(uuid.to_string());
        let output = Command::new(&program)
            .args(&args)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("could not run firewall helper: {e}"))?;
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if output.status.success() {
            if let Ok(response) = serde_json::from_str::<HelperResponse>(&stdout) {
                if response.ok {
                    return Ok(response.message);
                }
                return Err(friendly_helper_error(&response.message));
            }
            if stdout.is_empty() {
                return Ok("Firewall updated.".to_string());
            }
            return Ok(stdout);
        }
        if let Ok(response) = serde_json::from_str::<HelperResponse>(&stdout) {
            return Err(friendly_helper_error(&response.message));
        }
        let message = if !stderr.is_empty() { stderr } else { stdout };
        Err(friendly_helper_error(&message))
    }
}

#[derive(Deserialize)]
struct HelperResponse {
    ok: bool,
    #[serde(default)]
    message: String,
}

fn friendly_helper_error(message: &str) -> String {
    let lower = message.to_lowercase();
    if lower.contains("not authorized")
        || lower.contains("dismissed")
        || lower.contains("authentication failed")
        || lower.contains("not permitted")
    {
        "Authentication was cancelled or not authorized.".to_string()
    } else if message.trim().is_empty() {
        "The firewall helper failed without an error message.".to_string()
    } else {
        message.trim().to_string()
    }
}

/// Apply a trust answer, undoing the previous mghub state first. Only saves the
/// new answer after the privileged helper succeeds.
pub fn apply_answer(
    data_dir: &Path,
    wifi: &WifiInfo,
    new_answer: TrustAnswer,
) -> Result<String, String> {
    let path = data_dir.join("wifi_trust.json");
    let mut store = TrustStore::load(&path)?;
    apply_answer_with(&mut store, &RealHelper, wifi, new_answer)
}

pub fn apply_answer_with(
    store: &mut TrustStore,
    helper: &dyn HelperRunner,
    wifi: &WifiInfo,
    new_answer: TrustAnswer,
) -> Result<String, String> {
    let old = store.answer(&wifi.uuid, &wifi.ssid);
    if old == Some(new_answer) {
        return Ok(format!(
            "Wi-Fi trust is already set to {}.",
            new_answer.short_label()
        ));
    }

    if matches!(old, Some(TrustAnswer::Yes | TrustAnswer::Little)) {
        helper
            .run("undo", &wifi.uuid)
            .map_err(|e| format!("Could not undo the previous firewall setting: {e}"))?;
    }

    if new_answer == TrustAnswer::No {
        store.set(&wifi.uuid, &wifi.ssid, TrustAnswer::No)?;
        return Ok(format!(
            "Wi-Fi “{}” marked untrusted. Phones may not be able to connect.",
            wifi.ssid
        ));
    }

    let op = match new_answer {
        TrustAnswer::Yes => "apply-home",
        TrustAnswer::Little => "apply-temp",
        TrustAnswer::No => unreachable!(),
    };
    match helper.run(op, &wifi.uuid) {
        Ok(message) => {
            store.set(&wifi.uuid, &wifi.ssid, new_answer)?;
            Ok(message)
        }
        Err(error) => {
            let restore = match old {
                Some(TrustAnswer::Yes) => helper
                    .run("apply-home", &wifi.uuid)
                    .map(|_| "restored the previous trusted-home setting"),
                Some(TrustAnswer::Little) => helper
                    .run("apply-temp", &wifi.uuid)
                    .map(|_| "restored the previous temporary setting"),
                _ => Ok("no previous firewall changes to restore"),
            };
            match restore {
                Ok(note) => Err(format!("Could not update Wi-Fi trust: {error}; {note}.")),
                Err(restore_error) => {
                    let _ = store.remove(&wifi.uuid);
                    Err(format!(
                        "Could not update Wi-Fi trust: {error}; restoring the previous setting \
                         also failed: {restore_error}."
                    ))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    struct FakeHelper {
        calls: RefCell<Vec<(String, String)>>,
        fail_apply: bool,
    }

    impl FakeHelper {
        fn new() -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                fail_apply: false,
            }
        }
    }

    impl HelperRunner for FakeHelper {
        fn run(&self, op: &str, uuid: &str) -> Result<String, String> {
            self.calls.borrow_mut().push((op.to_string(), uuid.to_string()));
            if self.fail_apply && op.starts_with("apply-") {
                return Err("simulated failure".into());
            }
            Ok(format!("{op} ok"))
        }
    }

    fn temp_store(name: &str) -> (PathBuf, TrustStore) {
        let dir = std::env::temp_dir().join(format!(
            "mghub-wifi-trust-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("wifi_trust.json");
        let store = TrustStore::load(&path).unwrap();
        (path, store)
    }

    fn wifi() -> WifiInfo {
        WifiInfo {
            uuid: "0fb81feb-34cf-4ade-9d34-ee6460724c8c".into(),
            ssid: "Test Wi-Fi".into(),
            interface: Some("wlan0".into()),
            zone: Some("public".into()),
        }
    }

    #[test]
    fn no_answer_changes_nothing_and_persists() {
        let (path, mut store) = temp_store("no");
        let helper = FakeHelper::new();
        apply_answer_with(&mut store, &helper, &wifi(), TrustAnswer::No).unwrap();
        assert!(helper.calls.borrow().is_empty());
        assert_eq!(store.answer(&wifi().uuid, &wifi().ssid), Some(TrustAnswer::No));
        let reloaded = TrustStore::load(&path).unwrap();
        assert_eq!(
            reloaded.answer(&wifi().uuid, &wifi().ssid),
            Some(TrustAnswer::No)
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn yes_and_little_call_helper_and_changes_undo_old_state() {
        let (path, mut store) = temp_store("transition");
        let helper = FakeHelper::new();
        apply_answer_with(&mut store, &helper, &wifi(), TrustAnswer::Yes).unwrap();
        assert_eq!(
            helper.calls.borrow().as_slice(),
            &[("apply-home".to_string(), wifi().uuid)]
        );

        apply_answer_with(&mut store, &helper, &wifi(), TrustAnswer::Little).unwrap();
        assert_eq!(
            helper.calls.borrow().as_slice(),
            &[
                ("apply-home".to_string(), wifi().uuid),
                ("undo".to_string(), wifi().uuid),
                ("apply-temp".to_string(), wifi().uuid),
            ]
        );
        assert_eq!(
            store.answer(&wifi().uuid, &wifi().ssid),
            Some(TrustAnswer::Little)
        );

        apply_answer_with(&mut store, &helper, &wifi(), TrustAnswer::No).unwrap();
        assert_eq!(
            helper.calls.borrow().as_slice(),
            &[
                ("apply-home".to_string(), wifi().uuid),
                ("undo".to_string(), wifi().uuid),
                ("apply-temp".to_string(), wifi().uuid),
                ("undo".to_string(), wifi().uuid),
            ]
        );
        assert_eq!(
            store.answer(&wifi().uuid, &wifi().ssid),
            Some(TrustAnswer::No)
        );
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn failed_change_attempts_to_restore_previous_answer() {
        let (path, mut store) = temp_store("failure");
        let mut helper = FakeHelper::new();
        apply_answer_with(&mut store, &helper, &wifi(), TrustAnswer::Yes).unwrap();
        helper.fail_apply = true;
        let error =
            apply_answer_with(&mut store, &helper, &wifi(), TrustAnswer::Little).unwrap_err();
        assert!(error.contains("restoring the previous setting also failed"), "{error}");
        assert_eq!(store.answer(&wifi().uuid, &wifi().ssid), None);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn manual_instructions_cover_missing_components() {
        let deps = Dependencies::default();
        let instructions = manual_instructions(Some(&wifi()), &deps);
        assert!(instructions.contains("NetworkManager"), "{instructions}");
        assert!(instructions.contains("ufw"), "{instructions}");
        assert!(instructions.contains("firewall helper"), "{instructions}");
        assert!(instructions.contains("45870:45879 proto tcp"), "{instructions}");
        assert!(instructions.contains("5353 proto udp"), "{instructions}");

        let only_firewalld = Dependencies {
            network_manager: true,
            firewalld_installed: true,
            firewalld_active: true,
            helper_installed: true,
            pkexec_installed: true,
        };
        assert!(only_firewalld.ready());
        let instructions = manual_instructions(Some(&wifi()), &only_firewalld);
        assert!(instructions.contains("--zone=public"), "{instructions}");
        assert!(!instructions.contains("unavailable"), "{instructions}");
    }

    #[test]
    fn ssid_mismatch_requires_a_new_answer() {
        let (path, mut store) = temp_store("ssid");
        store.set(&wifi().uuid, "Old Wi-Fi", TrustAnswer::Yes).unwrap();
        assert_eq!(store.answer(&wifi().uuid, &wifi().ssid), None);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}

//! Minimal privileged helper for mghub's Linux Wi-Fi trust settings.
//!
//! The desktop app never runs as root. It invokes this helper through polkit
//! (`pkexec`) with one of three fixed operations and a NetworkManager
//! connection UUID. The helper validates the UUID and connection type, derives
//! zones/interfaces itself, and records exactly what it changed in a
//! root-owned state file so undo removes only rules added by mghub.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const HOME_ZONE: &str = "mghub_home";
pub const PORT_RANGE: &str = "45870-45879/tcp";
pub const MDNS_SERVICE: &str = "mdns";
pub const DHCPV6_SERVICE: &str = "dhcpv6-client";
pub const TEMP_TIMEOUT: &str = "1h";
pub const DEFAULT_STATE_PATH: &str = "/var/lib/mghub/firewall-state.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HelperResponse {
    pub ok: bool,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
}

impl HelperResponse {
    fn ok(message: impl Into<String>, zone: Option<String>) -> Self {
        Self {
            ok: true,
            message: message.into(),
            zone,
        }
    }
}

/// Command runner abstraction so the firewall logic is unit-testable.
pub trait System {
    fn run(&self, program: &str, args: &[String]) -> Result<String, String>;
}

pub struct RealSystem;

/// Fixed system directories searched for the helper's approved tools.
const TRUSTED_DIRS: &[&str] = &["/usr/bin", "/usr/sbin", "/bin", "/sbin"];
/// Fixed `PATH` passed to children so helper lookups never use the caller's.
const TRUSTED_PATH: &str = "/usr/bin:/usr/sbin:/bin:/sbin";

/// Resolve only the helper's allowlisted logical tool names to a fixed
/// absolute path. Anything else, including path-like names, is rejected
/// without consulting the inherited `PATH`.
fn trusted_program(program: &str) -> Result<std::path::PathBuf, String> {
    let name = match program {
        "firewall-cmd" => "firewall-cmd",
        "nmcli" => "nmcli",
        other => return Err(format!("refusing to run untrusted program {other:?}")),
    };
    TRUSTED_DIRS
        .iter()
        .map(|dir| std::path::Path::new(dir).join(name))
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| format!("{program} was not found in trusted system directories"))
}

impl System for RealSystem {
    fn run(&self, program: &str, args: &[String]) -> Result<String, String> {
        let path = trusted_program(program)?;
        let output = std::process::Command::new(&path)
            .args(args)
            .env("PATH", TRUSTED_PATH)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("could not run {program}: {e}"))?;
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if output.status.success() {
            Ok(stdout)
        } else if !stderr.is_empty() {
            Err(stderr)
        } else if !stdout.is_empty() {
            Err(stdout)
        } else {
            Err(format!("{program} exited with {}", output.status))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum Rule {
    Service(String),
    Port(String),
    Protocol(String),
    SourcePort(String),
    RichRule(String),
    Forward,
    Masquerade,
}

impl Rule {
    fn kind(&self) -> &'static str {
        match self {
            Rule::Service(_) => "service",
            Rule::Port(_) => "port",
            Rule::Protocol(_) => "protocol",
            Rule::SourcePort(_) => "source-port",
            Rule::RichRule(_) => "rich-rule",
            Rule::Forward => "forward",
            Rule::Masquerade => "masquerade",
        }
    }

    fn value(&self) -> Option<&str> {
        match self {
            Rule::Service(v)
            | Rule::Port(v)
            | Rule::Protocol(v)
            | Rule::SourcePort(v)
            | Rule::RichRule(v) => Some(v),
            Rule::Forward | Rule::Masquerade => None,
        }
    }

    fn action_arg(&self, verb: &str) -> String {
        match self.value() {
            Some(value) => format!("--{verb}-{}={value}", self.kind()),
            None => format!("--{verb}-{}", self.kind()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HomeState {
    /// Explicit `connection.zone` before mghub changed it (`None` means unset).
    previous_zone: Option<String>,
    previous_effective_zone: String,
    zone_created: bool,
    added_permanent: Vec<Rule>,
    added_runtime: Vec<Rule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TempState {
    zone: String,
    added_ports: Vec<String>,
    added_services: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
enum AppliedState {
    Home(HomeState),
    Temp(TempState),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ConnectionState {
    uuid: String,
    ssid: String,
    applied: AppliedState,
    updated_at: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct StateFile {
    version: u32,
    #[serde(default)]
    connections: BTreeMap<String, ConnectionState>,
}

impl StateFile {
    fn load(path: &Path) -> Result<Self, String> {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| format!("invalid helper state {}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self {
                version: 1,
                connections: BTreeMap::new(),
            }),
            Err(e) => Err(format!("could not read helper state {}: {e}", path.display())),
        }
    }

    fn save(&self, path: &Path) -> Result<(), String> {
        let parent = path
            .parent()
            .ok_or_else(|| format!("state path has no parent: {}", path.display()))?;
        fs::create_dir_all(parent)
            .map_err(|e| format!("could not create state directory {}: {e}", parent.display()))?;
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp = parent.join(format!(
            ".{}.tmp-{}-{nonce}",
            path.file_name().and_then(|n| n.to_str()).unwrap_or("state"),
            std::process::id()
        ));
        let json = serde_json::to_vec_pretty(self)
            .map_err(|e| format!("could not serialize helper state: {e}"))?;
        let result = (|| -> Result<(), String> {
            let mut opts = fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                opts.mode(0o600);
            }
            let mut file = opts
                .open(&tmp)
                .map_err(|e| format!("could not write {}: {e}", tmp.display()))?;
            file.write_all(&json)
                .map_err(|e| format!("could not write {}: {e}", tmp.display()))?;
            file.sync_all()
                .map_err(|e| format!("could not sync {}: {e}", tmp.display()))?;
            fs::rename(&tmp, path)
                .map_err(|e| format!("could not replace {}: {e}", path.display()))?;
            #[cfg(unix)]
            {
                let dir = fs::File::open(parent).map_err(|e| {
                    format!(
                        "could not open state directory {}: {e}",
                        parent.display()
                    )
                })?;
                dir.sync_all().map_err(|e| {
                    format!(
                        "could not sync state directory {}: {e}",
                        parent.display()
                    )
                })?;
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }
}

#[derive(Debug, Clone)]
struct WifiConnection {
    ssid: String,
    interface: Option<String>,
}

/// Validate the only caller-supplied input: a NetworkManager connection UUID.
pub fn validate_uuid(uuid: &str) -> Result<(), String> {
    if uuid.len() != 36 {
        return Err("invalid connection UUID".into());
    }
    for (i, ch) in uuid.chars().enumerate() {
        match i {
            8 | 13 | 18 | 23 => {
                if ch != '-' {
                    return Err("invalid connection UUID".into());
                }
            }
            _ => {
                if !ch.is_ascii_hexdigit() {
                    return Err("invalid connection UUID".into());
                }
            }
        }
    }
    Ok(())
}

fn valid_zone_name(zone: &str) -> bool {
    !zone.is_empty()
        && zone.len() <= 64
        && zone
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn fw(system: &dyn System, args: &[String]) -> Result<String, String> {
    system.run("firewall-cmd", args)
}

fn nmcli(system: &dyn System, args: &[String]) -> Result<String, String> {
    system.run("nmcli", args)
}

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn get_explicit_zone(system: &dyn System, uuid: &str) -> Result<Option<String>, String> {
    let out = nmcli(
        system,
        &args(&["-g", "connection.zone", "connection", "show", "uuid", uuid]),
    )?;
    let zone = out.trim();
    if zone.is_empty() {
        Ok(None)
    } else if valid_zone_name(zone) {
        Ok(Some(zone.to_string()))
    } else {
        Err(format!("unexpected connection zone name: {zone}"))
    }
}

fn active_device_for_uuid(system: &dyn System, uuid: &str) -> Result<Option<String>, String> {
    let out = nmcli(
        system,
        &args(&["-t", "-f", "UUID,DEVICE", "connection", "show", "--active"]),
    )?;
    for line in out.lines() {
        let mut parts = line.splitn(2, ':');
        let Some(id) = parts.next() else { continue };
        let Some(device) = parts.next() else { continue };
        if id == uuid && !device.is_empty() {
            return Ok(Some(device.to_string()));
        }
    }
    Ok(None)
}

fn validate_wifi_connection(system: &dyn System, uuid: &str) -> Result<WifiConnection, String> {
    validate_uuid(uuid)?;
    let kind = nmcli(
        system,
        &args(&["-g", "connection.type", "connection", "show", "uuid", uuid]),
    )?;
    let kind = kind.trim();
    if kind != "802-11-wireless" && kind != "wifi" {
        return Err("connection is not a Wi-Fi connection".into());
    }
    let ssid = nmcli(
        system,
        &args(&[
            "-g",
            "802-11-wireless.ssid",
            "connection",
            "show",
            "uuid",
            uuid,
        ]),
    )
    .unwrap_or_default()
    .trim()
    .to_string();
    let interface = active_device_for_uuid(system, uuid)?.or_else(|| {
        nmcli(
            system,
            &args(&[
                "-g",
                "connection.interface-name",
                "connection",
                "show",
                "uuid",
                uuid,
            ]),
        )
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    });
    Ok(WifiConnection {
        ssid,
        interface,
    })
}

fn effective_zone(
    system: &dyn System,
    explicit: Option<&str>,
    interface: Option<&str>,
) -> Result<String, String> {
    if let Some(zone) = explicit {
        return Ok(zone.to_string());
    }
    if let Some(iface) = interface {
        if let Ok(zone) = fw(system, &args(&[&format!("--get-zone-of-interface={iface}")])) {
            let zone = zone.trim();
            if valid_zone_name(zone) {
                return Ok(zone.to_string());
            }
        }
    }
    let zone = fw(system, &args(&["--get-default-zone"]))?;
    let zone = zone.trim();
    if valid_zone_name(zone) {
        Ok(zone.to_string())
    } else {
        Err(format!("unexpected default zone name: {zone}"))
    }
}

#[derive(Clone, Copy)]
enum Scope {
    Permanent,
    Runtime,
}

impl Scope {
    fn prefix(self) -> Option<&'static str> {
        match self {
            Scope::Permanent => Some("--permanent"),
            Scope::Runtime => None,
        }
    }
}

fn zone_rules(
    system: &dyn System,
    scope: Scope,
    zone: &str,
) -> Result<Vec<Rule>, String> {
    let mut out = Vec::new();
    let run_get = |option: &str| -> Result<String, String> {
        let mut cmd = Vec::new();
        if let Some(prefix) = scope.prefix() {
            cmd.push(prefix.to_string());
        }
        cmd.push(format!("--zone={zone}"));
        cmd.push(option.to_string());
        fw(system, &cmd)
    };

    for service in run_get("--list-services")?.split_whitespace() {
        out.push(Rule::Service(service.to_string()));
    }
    for port in run_get("--list-ports")?.split_whitespace() {
        out.push(Rule::Port(port.to_string()));
    }
    for protocol in run_get("--list-protocols")?.split_whitespace() {
        out.push(Rule::Protocol(protocol.to_string()));
    }
    for source_port in run_get("--list-source-ports")?.split_whitespace() {
        out.push(Rule::SourcePort(source_port.to_string()));
    }
    for rich_rule in run_get("--list-rich-rules")?.lines() {
        let rich_rule = rich_rule.trim();
        if !rich_rule.is_empty() {
            out.push(Rule::RichRule(rich_rule.to_string()));
        }
    }
    let mut cmd = Vec::new();
    if let Some(prefix) = scope.prefix() {
        cmd.push(prefix.to_string());
    }
    cmd.push(format!("--zone={zone}"));
    cmd.push("--query-forward".into());
    if matches!(fw(system, &cmd), Ok(v) if v.trim() == "yes") {
        out.push(Rule::Forward);
    }
    cmd.pop();
    cmd.push("--query-masquerade".into());
    if matches!(fw(system, &cmd), Ok(v) if v.trim() == "yes") {
        out.push(Rule::Masquerade);
    }
    Ok(out)
}

fn get_zones(system: &dyn System, scope: Scope) -> Result<Vec<String>, String> {
    let mut cmd = Vec::new();
    if let Some(prefix) = scope.prefix() {
        cmd.push(prefix.to_string());
    }
    cmd.push("--get-zones".into());
    Ok(fw(system, &cmd)?
        .split_whitespace()
        .map(str::to_string)
        .collect())
}

fn rule_present(
    system: &dyn System,
    scope: Scope,
    zone: &str,
    rule: &Rule,
) -> Result<bool, String> {
    let mut cmd = Vec::new();
    if let Some(prefix) = scope.prefix() {
        cmd.push(prefix.to_string());
    }
    cmd.push(format!("--zone={zone}"));
    cmd.push(rule.action_arg("query"));
    match fw(system, &cmd) {
        Ok(v) => Ok(v.trim() != "no"),
        Err(_) => Ok(false),
    }
}

fn add_rule(
    system: &dyn System,
    scope: Scope,
    zone: &str,
    rule: &Rule,
) -> Result<(), String> {
    let mut cmd = Vec::new();
    if let Some(prefix) = scope.prefix() {
        cmd.push(prefix.to_string());
    }
    cmd.push(format!("--zone={zone}"));
    cmd.push(rule.action_arg("add"));
    fw(system, &cmd).map(|_| ())
}

fn remove_rule(
    system: &dyn System,
    scope: Scope,
    zone: &str,
    rule: &Rule,
) -> Result<(), String> {
    let mut cmd = Vec::new();
    if let Some(prefix) = scope.prefix() {
        cmd.push(prefix.to_string());
    }
    cmd.push(format!("--zone={zone}"));
    cmd.push(rule.action_arg("remove"));
    fw(system, &cmd).map(|_| ())
}

fn set_connection_zone(system: &dyn System, uuid: &str, zone: &str) -> Result<(), String> {
    nmcli(
        system,
        &args(&[
            "connection",
            "modify",
            "uuid",
            uuid,
            "connection.zone",
            zone,
        ]),
    )
    .map(|_| ())
}

fn reactivate_connection(system: &dyn System, uuid: &str) -> Result<(), String> {
    nmcli(system, &args(&["connection", "up", "uuid", uuid])).map(|_| ())
}

fn restore_connection_zone(
    system: &dyn System,
    uuid: &str,
    previous_zone: Option<&str>,
    active: bool,
) -> Result<(), String> {
    let zone = previous_zone.unwrap_or("");
    set_connection_zone(system, uuid, zone)?;
    if active {
        reactivate_connection(system, uuid)?;
    }
    Ok(())
}

fn required_rules() -> Vec<Rule> {
    vec![
        Rule::Port(PORT_RANGE.to_string()),
        Rule::Service(MDNS_SERVICE.to_string()),
        Rule::Service(DHCPV6_SERVICE.to_string()),
    ]
}

fn apply_home(
    system: &dyn System,
    state: &mut StateFile,
    uuid: &str,
) -> Result<HelperResponse, String> {
    let already_home = state
        .connections
        .get(uuid)
        .map(|existing| matches!(existing.applied, AppliedState::Home(_)));
    if already_home == Some(true) {
        return Ok(HelperResponse::ok(
            "This network is already trusted (zone mghub_home).",
            Some(HOME_ZONE.to_string()),
        ));
    }
    if state.connections.contains_key(uuid) {
        // The app normally undoes before switching, but helper state is
        // authoritative if the app's settings were lost or reset.
        undo(system, state, uuid)?;
    }

    let conn = validate_wifi_connection(system, uuid)?;
    let Some(interface) = conn.interface.clone() else {
        return Err("could not determine the Wi-Fi interface".into());
    };
    if active_device_for_uuid(system, uuid)?.is_none() {
        return Err("the Wi-Fi connection is not active".into());
    }

    let explicit_zone = get_explicit_zone(system, uuid)?;
    let previous_effective =
        effective_zone(system, explicit_zone.as_deref(), Some(&interface))?;
    let source_rules = zone_rules(system, Scope::Permanent, &previous_effective)?;

    let mut wanted: Vec<Rule> = source_rules;
    for rule in required_rules() {
        if !wanted.contains(&rule) {
            wanted.push(rule);
        }
    }
    wanted.sort();
    wanted.dedup();

    let permanent_zones = get_zones(system, Scope::Permanent)?;
    let zone_created = !permanent_zones.iter().any(|z| z == HOME_ZONE);
    let runtime_zones = get_zones(system, Scope::Runtime)?;
    let runtime_zone_exists = runtime_zones.iter().any(|z| z == HOME_ZONE);

    let mut home = HomeState {
        previous_zone: explicit_zone,
        previous_effective_zone: previous_effective,
        zone_created,
        added_permanent: Vec::new(),
        added_runtime: Vec::new(),
    };

    let result = (|| -> Result<(), String> {
        if zone_created {
            fw(system, &args(&["--permanent", &format!("--new-zone={HOME_ZONE}")]))?;
        }

        let existing_perm: Vec<Rule> = if zone_created {
            Vec::new()
        } else {
            zone_rules(system, Scope::Permanent, HOME_ZONE)?
        };
        for rule in &wanted {
            if !existing_perm.contains(rule) {
                add_rule(system, Scope::Permanent, HOME_ZONE, rule)?;
                home.added_permanent.push(rule.clone());
            }
        }

        if zone_created || !runtime_zone_exists {
            // Firewalld only loads new permanent zones into the runtime config
            // on reload. This is the only path that reloads the firewall.
            fw(system, &args(&["--reload"]))?;
        } else {
            let existing_runtime = zone_rules(system, Scope::Runtime, HOME_ZONE)?;
            for rule in &wanted {
                if !existing_runtime.contains(rule) {
                    add_rule(system, Scope::Runtime, HOME_ZONE, rule)?;
                    home.added_runtime.push(rule.clone());
                }
            }
        }

        if zone_created {
            // The reload applied the permanent rules; record them for the
            // unlikely case that zone deletion later fails.
            home.added_permanent = wanted.clone();
        }

        set_connection_zone(system, uuid, HOME_ZONE)?;
        reactivate_connection(system, uuid)?;

        if let Ok(zone) = fw(system, &args(&[&format!("--get-zone-of-interface={interface}")]))
        {
            let zone = zone.trim();
            if !zone.is_empty() && zone != HOME_ZONE {
                return Err(format!(
                    "connection reactivated but interface is still in zone {zone}"
                ));
            }
        }
        Ok(())
    })();

    if let Err(error) = result {
        let active = active_device_for_uuid(system, uuid)?.is_some();
        let _ = restore_connection_zone(system, uuid, home.previous_zone.as_deref(), active);
        let _ = rollback_home(system, &home);
        return Err(format!("could not apply trusted home network: {error}"));
    }

    state.connections.insert(
        uuid.to_string(),
        ConnectionState {
            uuid: uuid.to_string(),
            ssid: conn.ssid,
            applied: AppliedState::Home(home),
            updated_at: now_unix(),
        },
    );
    Ok(HelperResponse::ok(
        "Trusted home network enabled (zone mghub_home).",
        Some(HOME_ZONE.to_string()),
    ))
}

fn rollback_home(system: &dyn System, home: &HomeState) -> Result<(), String> {
    if home.zone_created {
        let delete = fw(
            system,
            &args(&["--permanent", &format!("--delete-zone={HOME_ZONE}")]),
        );
        if delete.is_ok() {
            let _ = fw(system, &args(&["--reload"]));
            return Ok(());
        }
    }
    for rule in &home.added_runtime {
        let _ = remove_rule(system, Scope::Runtime, HOME_ZONE, rule);
    }
    for rule in &home.added_permanent {
        let _ = remove_rule(system, Scope::Permanent, HOME_ZONE, rule);
    }
    Ok(())
}

fn apply_temp(
    system: &dyn System,
    state: &mut StateFile,
    uuid: &str,
) -> Result<HelperResponse, String> {
    let already_temp = state
        .connections
        .get(uuid)
        .map(|existing| matches!(existing.applied, AppliedState::Temp(_)));
    if already_temp == Some(true) {
        return Ok(HelperResponse::ok(
            "Temporary Wi-Fi access is already active.",
            None,
        ));
    }
    if state.connections.contains_key(uuid) {
        // Undo stale/previous mghub state before applying temporary rules.
        undo(system, state, uuid)?;
    }

    let conn = validate_wifi_connection(system, uuid)?;
    let Some(interface) = conn.interface.clone() else {
        return Err("could not determine the Wi-Fi interface".into());
    };
    if active_device_for_uuid(system, uuid)?.is_none() {
        return Err("the Wi-Fi connection is not active".into());
    }
    let explicit_zone = get_explicit_zone(system, uuid)?;
    let zone = effective_zone(system, explicit_zone.as_deref(), Some(&interface))?;

    let mut temp = TempState {
        zone: zone.clone(),
        added_ports: Vec::new(),
        added_services: Vec::new(),
    };
    let result = (|| -> Result<(), String> {
        let port_present = rule_present(
            system,
            Scope::Runtime,
            &zone,
            &Rule::Port(PORT_RANGE.to_string()),
        )?;
        if !port_present {
            fw(
                system,
                &args(&[
                    &format!("--zone={zone}"),
                    &format!("--add-port={PORT_RANGE}"),
                    &format!("--timeout={TEMP_TIMEOUT}"),
                ]),
            )?;
            temp.added_ports.push(PORT_RANGE.to_string());
        }

        let mdns_present = rule_present(
            system,
            Scope::Runtime,
            &zone,
            &Rule::Service(MDNS_SERVICE.to_string()),
        )?;
        if !mdns_present {
            fw(
                system,
                &args(&[
                    &format!("--zone={zone}"),
                    &format!("--add-service={MDNS_SERVICE}"),
                    &format!("--timeout={TEMP_TIMEOUT}"),
                ]),
            )?;
            temp.added_services.push(MDNS_SERVICE.to_string());
        }
        Ok(())
    })();

    if let Err(error) = result {
        for port in &temp.added_ports {
            let _ = fw(
                system,
                &args(&[&format!("--zone={zone}"), &format!("--remove-port={port}")]),
            );
        }
        for service in &temp.added_services {
            let _ = fw(
                system,
                &args(&[
                    &format!("--zone={zone}"),
                    &format!("--remove-service={service}"),
                ]),
            );
        }
        return Err(format!("could not add temporary firewall rules: {error}"));
    }

    state.connections.insert(
        uuid.to_string(),
        ConnectionState {
            uuid: uuid.to_string(),
            ssid: conn.ssid,
            applied: AppliedState::Temp(temp),
            updated_at: now_unix(),
        },
    );
    Ok(HelperResponse::ok(
        "Temporary Wi-Fi access enabled for 1 hour.",
        Some(zone),
    ))
}

fn undo(
    system: &dyn System,
    state: &mut StateFile,
    uuid: &str,
) -> Result<HelperResponse, String> {
    validate_uuid(uuid)?;
    let Some(existing) = state.connections.remove(uuid) else {
        return Ok(HelperResponse::ok("No mghub firewall changes to undo.", None));
    };

    match existing.applied {
        AppliedState::Home(home) => {
            let current_zone = get_explicit_zone(system, uuid)?;
            let active = active_device_for_uuid(system, uuid)?.is_some();
            if current_zone.as_deref() == Some(HOME_ZONE) {
                restore_connection_zone(system, uuid, home.previous_zone.as_deref(), active)
                    .map_err(|e| format!("could not restore the previous Wi-Fi zone: {e}"))?;
            }
            rollback_home(system, &home)?;
            Ok(HelperResponse::ok(
                "Restored the previous Wi-Fi firewall zone.",
                home.previous_zone.clone(),
            ))
        }
        AppliedState::Temp(temp) => {
            for port in &temp.added_ports {
                let _ = fw(
                    system,
                    &args(&[
                        &format!("--zone={}", temp.zone),
                        &format!("--remove-port={port}"),
                    ]),
                );
            }
            for service in &temp.added_services {
                let _ = fw(
                    system,
                    &args(&[
                        &format!("--zone={}", temp.zone),
                        &format!("--remove-service={service}"),
                    ]),
                );
            }
            Ok(HelperResponse::ok(
                "Removed mghub's temporary firewall rules.",
                Some(temp.zone),
            ))
        }
    }
}

/// Execute one helper operation. `state_path` is separate for tests.
pub fn execute(
    op: &str,
    uuid: &str,
    system: &dyn System,
    state_path: &Path,
) -> Result<HelperResponse, String> {
    validate_uuid(uuid)?;
    let mut state = StateFile::load(state_path)?;
    let response = match op {
        "apply-home" => apply_home_with_path(system, &mut state, uuid, state_path)?,
        "apply-temp" => apply_temp_with_path(system, &mut state, uuid, state_path)?,
        "undo" => undo_with_path(system, &mut state, uuid, state_path)?,
        _ => return Err(format!("unsupported operation: {op}")),
    };
    Ok(response)
}

// The functions below keep the production state path centralized while still
// allowing `execute` to use an explicit path in tests.
fn apply_home_with_path(
    system: &dyn System,
    state: &mut StateFile,
    uuid: &str,
    path: &Path,
) -> Result<HelperResponse, String> {
    let response = apply_home(system, state, uuid)?;
    if let Err(error) = state.save(path) {
        let _ = undo(system, state, uuid);
        return Err(format!("could not save helper state: {error}"));
    }
    Ok(response)
}

fn apply_temp_with_path(
    system: &dyn System,
    state: &mut StateFile,
    uuid: &str,
    path: &Path,
) -> Result<HelperResponse, String> {
    let response = apply_temp(system, state, uuid)?;
    if let Err(error) = state.save(path) {
        let _ = undo(system, state, uuid);
        return Err(format!("could not save helper state: {error}"));
    }
    Ok(response)
}

fn undo_with_path(
    system: &dyn System,
    state: &mut StateFile,
    uuid: &str,
    path: &Path,
) -> Result<HelperResponse, String> {
    let response = undo(system, state, uuid)?;
    state.save(path)?;
    Ok(response)
}

#[cfg(test)]
mod tests;

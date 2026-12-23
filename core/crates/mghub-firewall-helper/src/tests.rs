use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use super::*;

const UUID: &str = "0fb81feb-34cf-4ade-9d34-ee6460724c8c";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Zone {
    services: BTreeSet<String>,
    ports: BTreeSet<String>,
    protocols: BTreeSet<String>,
    source_ports: BTreeSet<String>,
    rich_rules: BTreeSet<String>,
    forward: bool,
    masquerade: bool,
}

#[derive(Clone)]
struct Conn {
    kind: String,
    ssid: String,
    zone: Option<String>,
    interface: String,
    active: bool,
}

struct FakeState {
    permanent: BTreeMap<String, Zone>,
    runtime: BTreeMap<String, Zone>,
    conns: BTreeMap<String, Conn>,
    default_zone: String,
    calls: Vec<Vec<String>>,
}

struct Fake {
    state: RefCell<FakeState>,
    fail_up: Cell<bool>,
}

impl Fake {
    fn new() -> Self {
        let mut public = Zone::default();
        public.services.insert("ssh".into());
        public.services.insert("dhcpv6-client".into());
        public.ports.insert("80/tcp".into());
        let mut permanent = BTreeMap::new();
        permanent.insert("public".to_string(), public.clone());
        let mut runtime = BTreeMap::new();
        runtime.insert("public".to_string(), public);
        let mut conns = BTreeMap::new();
        conns.insert(
            UUID.to_string(),
            Conn {
                kind: "802-11-wireless".into(),
                ssid: "Test Wi-Fi".into(),
                zone: None,
                interface: "wlan0".into(),
                active: true,
            },
        );
        Self {
            state: RefCell::new(FakeState {
                permanent,
                runtime,
                conns,
                default_zone: "public".into(),
                calls: Vec::new(),
            }),
            fail_up: Cell::new(false),
        }
    }

    fn zone(&self, scope: Scope, name: &str) -> Zone {
        let s = self.state.borrow();
        let map = match scope {
            Scope::Permanent => &s.permanent,
            Scope::Runtime => &s.runtime,
        };
        map.get(name).cloned().unwrap_or_default()
    }

    fn conn_zone(&self) -> Option<String> {
        self.state.borrow().conns.get(UUID).unwrap().zone.clone()
    }

    fn calls(&self) -> Vec<Vec<String>> {
        self.state.borrow().calls.clone()
    }

    fn add_conn(&self, uuid: &str, kind: &str, active: bool) {
        self.state.borrow_mut().conns.insert(
            uuid.to_string(),
            Conn {
                kind: kind.to_string(),
                ssid: "Other".into(),
                zone: None,
                interface: "eth0".into(),
                active,
            },
        );
    }
}

impl System for Fake {
    fn run(&self, program: &str, args: &[String]) -> Result<String, String> {
        self.state.borrow_mut().calls.push(
            std::iter::once(program.to_string())
                .chain(args.iter().cloned())
                .collect(),
        );
        match program {
            "firewall-cmd" => self.run_fw(args),
            "nmcli" => self.run_nmcli(args),
            other => Err(format!("unexpected program {other}")),
        }
    }
}

impl Fake {
    fn run_nmcli(&self, args: &[String]) -> Result<String, String> {
        let mut s = self.state.borrow_mut();
        if args.starts_with(&["-g".to_string()]) {
            let field = &args[1];
            let uuid = args.last().cloned().unwrap_or_default();
            let conn = s
                .conns
                .get(&uuid)
                .cloned()
                .ok_or_else(|| format!("unknown connection {uuid}"))?;
            return Ok(match field.as_str() {
                "connection.zone" => conn.zone.unwrap_or_default(),
                "connection.type" => conn.kind,
                "802-11-wireless.ssid" => conn.ssid,
                "connection.interface-name" => conn.interface,
                other => return Err(format!("unexpected field {other}")),
            });
        }
        if args.iter().any(|a| a == "--active") {
            let mut out = Vec::new();
            for (uuid, conn) in &s.conns {
                if conn.active {
                    out.push(format!("{uuid}:{}", conn.interface));
                }
            }
            return Ok(out.join("\n"));
        }
        if args.starts_with(&[
            "connection".to_string(),
            "modify".to_string(),
            "uuid".to_string(),
        ]) {
            let uuid = args[3].clone();
            let value = args.get(5).cloned().unwrap_or_default();
            if !value.is_empty() && !s.runtime.contains_key(&value) {
                return Err(format!("zone {value} is not loaded in firewalld runtime"));
            }
            let conn = s
                .conns
                .get_mut(&uuid)
                .ok_or_else(|| format!("unknown connection {uuid}"))?;
            conn.zone = if value.is_empty() { None } else { Some(value) };
            return Ok(String::new());
        }
        if args.starts_with(&[
            "connection".to_string(),
            "up".to_string(),
            "uuid".to_string(),
        ]) {
            if self.fail_up.get() {
                return Err("simulated activation failure".into());
            }
            return Ok(String::new());
        }
        Err(format!("unexpected nmcli args: {args:?}"))
    }

    fn run_fw(&self, args: &[String]) -> Result<String, String> {
        let mut s = self.state.borrow_mut();
        let permanent = args.iter().any(|a| a == "--permanent");
        let zone_arg = args
            .iter()
            .find_map(|a| a.strip_prefix("--zone=").map(str::to_string));
        let op = args
            .iter()
            .find(|a| a.starts_with("--") && !a.starts_with("--zone=") && a.as_str() != "--permanent")
            .cloned()
            .ok_or_else(|| format!("no firewall operation in {args:?}"))?;
        let (name, value) = match op.split_once('=') {
            Some((n, v)) => (n.to_string(), Some(v.to_string())),
            None => (op.clone(), None),
        };
        match name.as_str() {
            "--get-zones" => {
                let map = if permanent { &s.permanent } else { &s.runtime };
                Ok(map.keys().cloned().collect::<Vec<_>>().join(" "))
            }
            "--get-default-zone" => Ok(s.default_zone.clone()),
            "--get-zone-of-interface" => {
                let iface = value.unwrap_or_default();
                let conn = s
                    .conns
                    .values()
                    .find(|c| c.active && c.interface == iface)
                    .cloned()
                    .ok_or_else(|| "no interface".to_string())?;
                Ok(conn.zone.unwrap_or_else(|| s.default_zone.clone()))
            }
            "--new-zone" => {
                let zone = value.unwrap_or_default();
                if s.permanent.contains_key(&zone) {
                    return Err(format!("zone {zone} already exists"));
                }
                s.permanent.insert(zone, Zone::default());
                Ok("success".into())
            }
            "--delete-zone" => {
                let zone = value.unwrap_or_default();
                if s.permanent.remove(&zone).is_none() {
                    return Err(format!("zone {zone} does not exist"));
                }
                Ok("success".into())
            }
            "--reload" => {
                s.runtime = s.permanent.clone();
                Ok("success".into())
            }
            "--list-services" | "--list-ports" | "--list-protocols"
            | "--list-source-ports" | "--list-rich-rules" => {
                let zone = zone_arg.ok_or("missing zone")?;
                let map = if permanent { &s.permanent } else { &s.runtime };
                let z = map.get(&zone).ok_or_else(|| format!("unknown zone {zone}"))?;
                let out: Vec<String> = match name.as_str() {
                    "--list-services" => z.services.iter().cloned().collect(),
                    "--list-ports" => z.ports.iter().cloned().collect(),
                    "--list-protocols" => z.protocols.iter().cloned().collect(),
                    "--list-source-ports" => z.source_ports.iter().cloned().collect(),
                    _ => z.rich_rules.iter().cloned().collect(),
                };
                Ok(out.join("\n"))
            }
            "--query-service" | "--query-port" | "--query-protocol" | "--query-source-port"
            | "--query-rich-rule" | "--query-forward" | "--query-masquerade" => {
                let zone = zone_arg.ok_or("missing zone")?;
                let map = if permanent { &s.permanent } else { &s.runtime };
                let z = map.get(&zone).ok_or_else(|| format!("unknown zone {zone}"))?;
                let val = value.unwrap_or_default();
                let present = match name.as_str() {
                    "--query-service" => z.services.contains(&val),
                    "--query-port" => z.ports.contains(&val),
                    "--query-protocol" => z.protocols.contains(&val),
                    "--query-source-port" => z.source_ports.contains(&val),
                    "--query-rich-rule" => z.rich_rules.contains(&val),
                    "--query-forward" => z.forward,
                    "--query-masquerade" => z.masquerade,
                    _ => false,
                };
                if present {
                    Ok("yes".into())
                } else {
                    Err("no".into())
                }
            }
            "--add-service" | "--add-port" | "--add-protocol" | "--add-source-port"
            | "--add-rich-rule" | "--add-forward" | "--add-masquerade" => {
                let zone = zone_arg.ok_or("missing zone")?;
                let map = if permanent {
                    &mut s.permanent
                } else {
                    &mut s.runtime
                };
                let z = map.get_mut(&zone).ok_or_else(|| format!("unknown zone {zone}"))?;
                let val = value.unwrap_or_default();
                match name.as_str() {
                    "--add-service" => {
                        z.services.insert(val);
                    }
                    "--add-port" => {
                        z.ports.insert(val);
                    }
                    "--add-protocol" => {
                        z.protocols.insert(val);
                    }
                    "--add-source-port" => {
                        z.source_ports.insert(val);
                    }
                    "--add-rich-rule" => {
                        z.rich_rules.insert(val);
                    }
                    "--add-forward" => z.forward = true,
                    "--add-masquerade" => z.masquerade = true,
                    _ => {}
                }
                Ok("success".into())
            }
            "--remove-service" | "--remove-port" | "--remove-protocol"
            | "--remove-source-port" | "--remove-rich-rule" | "--remove-forward"
            | "--remove-masquerade" => {
                let zone = zone_arg.ok_or("missing zone")?;
                let map = if permanent {
                    &mut s.permanent
                } else {
                    &mut s.runtime
                };
                let z = map.get_mut(&zone).ok_or_else(|| format!("unknown zone {zone}"))?;
                let val = value.unwrap_or_default();
                let removed = match name.as_str() {
                    "--remove-service" => z.services.remove(&val),
                    "--remove-port" => z.ports.remove(&val),
                    "--remove-protocol" => z.protocols.remove(&val),
                    "--remove-source-port" => z.source_ports.remove(&val),
                    "--remove-rich-rule" => z.rich_rules.remove(&val),
                    "--remove-forward" => {
                        let old = z.forward;
                        z.forward = false;
                        old
                    }
                    "--remove-masquerade" => {
                        let old = z.masquerade;
                        z.masquerade = false;
                        old
                    }
                    _ => false,
                };
                if removed {
                    Ok("success".into())
                } else {
                    Err("not present".into())
                }
            }
            other => Err(format!("unexpected firewall option {other}")),
        }
    }
}

fn state_path(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "mghub-helper-test-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("state.json")
}

#[test]
fn validates_uuid_and_wifi_connection() {
    assert!(validate_uuid(UUID).is_ok());
    assert!(validate_uuid("not-a-uuid").is_err());
    let fake = Fake::new();
    let path = state_path("validate");
    assert!(execute("apply-home", "bad", &fake, &path).is_err());
    let other = "11111111-1111-1111-1111-111111111111";
    fake.add_conn(other, "802-3-ethernet", true);
    assert!(execute("apply-temp", other, &fake, &path).is_err());
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn home_creates_zone_copies_rules_and_undo_restores() {
    let fake = Fake::new();
    let path = state_path("home-create");
    let response = execute("apply-home", UUID, &fake, &path).unwrap();
    assert!(response.ok);
    assert_eq!(fake.conn_zone().as_deref(), Some(HOME_ZONE));

    let home_perm = fake.zone(Scope::Permanent, HOME_ZONE);
    assert!(home_perm.services.contains("ssh"));
    assert!(home_perm.services.contains("dhcpv6-client"));
    assert!(home_perm.services.contains("mdns"));
    assert!(home_perm.ports.contains(PORT_RANGE));
    assert!(home_perm.ports.contains("80/tcp"));
    let home_runtime = fake.zone(Scope::Runtime, HOME_ZONE);
    assert_eq!(home_perm, home_runtime);
    assert!(fake
        .calls()
        .iter()
        .any(|c| c.contains(&"connection".to_string()) && c.contains(&"up".to_string())));

    execute("undo", UUID, &fake, &path).unwrap();
    assert_eq!(fake.conn_zone(), None);
    assert!(!fake.zone(Scope::Permanent, HOME_ZONE).services.contains("mdns"));
    let public = fake.zone(Scope::Permanent, "public");
    assert!(public.services.contains("ssh"));
    assert!(public.services.contains("dhcpv6-client"));
    assert!(public.ports.contains("80/tcp"));
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn home_existing_zone_removes_only_mghub_additions() {
    let fake = Fake::new();
    {
        let mut s = fake.state.borrow_mut();
        let mut existing = Zone::default();
        existing.services.insert("ssh".into());
        existing.services.insert("user-service".into());
        s.permanent.insert(HOME_ZONE.into(), existing.clone());
        s.runtime.insert(HOME_ZONE.into(), existing);
    }
    let path = state_path("home-existing");
    execute("apply-home", UUID, &fake, &path).unwrap();
    let home = fake.zone(Scope::Permanent, HOME_ZONE);
    assert!(home.services.contains("user-service"));
    assert!(home.services.contains("mdns"));
    assert!(home.ports.contains(PORT_RANGE));

    execute("undo", UUID, &fake, &path).unwrap();
    let home = fake.zone(Scope::Permanent, HOME_ZONE);
    assert!(home.services.contains("ssh"));
    assert!(home.services.contains("user-service"));
    assert!(!home.services.contains("mdns"));
    assert!(!home.ports.contains(PORT_RANGE));
    assert!(!home.services.contains("dhcpv6-client"));
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn temp_adds_only_missing_rules_with_timeout_and_undo_removes_them() {
    let fake = Fake::new();
    {
        let mut s = fake.state.borrow_mut();
        s.permanent.get_mut("public").unwrap().services.insert("mdns".into());
        s.runtime.get_mut("public").unwrap().services.insert("mdns".into());
    }
    let path = state_path("temp");
    execute("apply-temp", UUID, &fake, &path).unwrap();
    let public_runtime = fake.zone(Scope::Runtime, "public");
    assert!(public_runtime.services.contains("mdns"));
    assert!(public_runtime.ports.contains(PORT_RANGE));
    let calls = fake.calls();
    assert!(calls.iter().any(|c| c.iter().any(|a| a == "--timeout=1h")
        && c.iter().any(|a| a == &format!("--add-port={PORT_RANGE}"))));
    assert!(!calls
        .iter()
        .any(|c| c.iter().any(|a| a == "--add-service=mdns")));
    assert!(!fake.zone(Scope::Permanent, "public").ports.contains(PORT_RANGE));

    execute("undo", UUID, &fake, &path).unwrap();
    let public_runtime = fake.zone(Scope::Runtime, "public");
    assert!(!public_runtime.ports.contains(PORT_RANGE));
    assert!(public_runtime.services.contains("mdns"));
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn temp_adds_both_rules_when_missing() {
    let fake = Fake::new();
    let path = state_path("temp-both");
    execute("apply-temp", UUID, &fake, &path).unwrap();
    let public = fake.zone(Scope::Runtime, "public");
    assert!(public.services.contains("mdns"));
    assert!(public.ports.contains(PORT_RANGE));
    execute("undo", UUID, &fake, &path).unwrap();
    let public = fake.zone(Scope::Runtime, "public");
    assert!(!public.services.contains("mdns"));
    assert!(!public.ports.contains(PORT_RANGE));
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn switching_between_answers_undoes_previous_helper_state() {
    let fake = Fake::new();
    let path = state_path("switch");
    execute("apply-temp", UUID, &fake, &path).unwrap();
    let public = fake.zone(Scope::Runtime, "public");
    assert!(public.services.contains("mdns"));
    assert!(public.ports.contains(PORT_RANGE));

    execute("apply-home", UUID, &fake, &path).unwrap();
    assert_eq!(fake.conn_zone().as_deref(), Some(HOME_ZONE));
    let public = fake.zone(Scope::Runtime, "public");
    assert!(!public.services.contains("mdns"));
    assert!(!public.ports.contains(PORT_RANGE));

    execute("apply-temp", UUID, &fake, &path).unwrap();
    assert_eq!(fake.conn_zone(), None);
    assert!(!fake.zone(Scope::Permanent, HOME_ZONE).services.contains("mdns"));
    let public = fake.zone(Scope::Runtime, "public");
    assert!(public.services.contains("mdns"));
    assert!(public.ports.contains(PORT_RANGE));
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn trusted_program_only_accepts_allowlisted_names() {
    for program in ["/bin/sh", "sh", "../nmcli", "firewall-cmd\0", "sudo"] {
        let error = trusted_program(program).unwrap_err();
        assert!(error.contains("untrusted program"), "{program}: {error}");
    }
    for program in ["firewall-cmd", "nmcli"] {
        match trusted_program(program) {
            Ok(path) => {
                assert!(path.is_absolute());
                assert!(TRUSTED_DIRS.iter().any(|dir| path.parent()
                    == Some(std::path::Path::new(dir))));
            }
            Err(error) => assert!(error.contains("not found"), "{program}: {error}"),
        }
    }
}

#[test]
fn home_activation_failure_rolls_back_zone_and_connection() {
    let fake = Fake::new();
    fake.fail_up.set(true);
    let path = state_path("rollback");
    let error = execute("apply-home", UUID, &fake, &path).unwrap_err();
    assert!(error.contains("activation failure"), "{error}");
    assert_eq!(fake.conn_zone(), None);
    assert!(!fake.zone(Scope::Permanent, HOME_ZONE).services.contains("mdns"));
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

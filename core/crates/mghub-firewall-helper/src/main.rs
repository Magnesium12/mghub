use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use mghub_firewall_helper::{execute, HelperResponse, RealSystem, DEFAULT_STATE_PATH};

fn effective_uid() -> Option<u32> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            return rest.split_whitespace().nth(1)?.parse().ok();
        }
    }
    None
}

fn emit(response: &HelperResponse) {
    match serde_json::to_string(response) {
        Ok(json) => println!("{json}"),
        Err(_) => println!(r#"{{"ok":false,"message":"could not encode response"}}"#),
    }
}

fn fail(message: &str) -> ExitCode {
    emit(&HelperResponse {
        ok: false,
        message: message.to_string(),
        zone: None,
    });
    ExitCode::from(1)
}

fn main() -> ExitCode {
    let mut args = env::args().skip(1);
    let (Some(op), Some(uuid)) = (args.next(), args.next()) else {
        return fail("usage: mghub-firewall-helper <apply-home|apply-temp|undo> <connection-uuid>");
    };
    if args.next().is_some() {
        return fail("too many arguments");
    }
    if !matches!(op.as_str(), "apply-home" | "apply-temp" | "undo") {
        return fail("unsupported operation");
    }
    if effective_uid() != Some(0) {
        return fail("mghub-firewall-helper must be run through polkit");
    }

    // The production helper always uses the compiled-in root-owned path.
    // Custom state paths are available only through `execute()` in tests.
    let state_path = PathBuf::from(DEFAULT_STATE_PATH);
    let system = RealSystem;
    match execute(&op, &uuid, &system, &state_path) {
        Ok(response) => {
            emit(&response);
            ExitCode::SUCCESS
        }
        Err(error) => fail(&error),
    }
}

//! Headless mghub peer.
//!
//! Runs a full node (identity, discovery, TLS, pairing) with no UI and prints
//! machine-readable events to stdout. Useful for two-process integration tests
//! on one machine and as a long-running peer on headless Linux boxes.
//!
//! ```text
//! mghub-cli --dir ~/.local/share/mghub --name Laptop run --offer --yes
//! mghub-cli --dir /tmp/phone-data --name Phone run --join mghub://pair?...
//! mghub-cli --dir /tmp/phone-data --name Phone run --join 192.168.1.20:41234 --yes
//! ```

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use mghub_core::config::engine as engine_config;
use mghub_core::state::{
    NodeState, PairingUi, StreamDirection, StreamKind, StreamStatus, TransferDirection,
    TransferStatus,
};
use mghub_core::{Node, NodeConfig};
use tracing_subscriber::EnvFilter;

struct Args {
    dir: PathBuf,
    name: String,
    mdns: bool,
    run: bool,
    offer: bool,
    join: Option<String>,
    yes: bool,
    seconds: Option<u64>,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        dir: PathBuf::from(".mghub"),
        name: "mghub-device".into(),
        mdns: true,
        run: false,
        offer: false,
        join: None,
        yes: false,
        seconds: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--dir" => args.dir = PathBuf::from(it.next().ok_or("--dir needs a value")?),
            "--name" => args.name = it.next().ok_or("--name needs a value")?,
            "--no-mdns" => args.mdns = false,
            "--offer" => args.offer = true,
            "--join" => args.join = Some(it.next().ok_or("--join needs a value")?),
            "--yes" => args.yes = true,
            "--seconds" => {
                let value = it.next().ok_or("--seconds needs a value")?;
                args.seconds = Some(value.parse().map_err(|_| "--seconds must be a number")?);
            }
            "run" => args.run = true,
            "-h" | "--help" => {
                println!("usage: mghub-cli --dir DIR --name NAME run [--offer] [--join URI|HOST:PORT] [--yes] [--no-mdns] [--seconds N]");
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    if !args.run {
        return Err("expected the `run` subcommand".into());
    }
    Ok(args)
}

fn main() {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(engine_config::RUNTIME_WORKER_THREADS)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("error: cannot start runtime: {e}");
            std::process::exit(1);
        }
    };
    if let Err(e) = runtime.block_on(run()) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), String> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("mghub_core=warn")),
        )
        .init();

    let args = parse_args()?;

    let mut config = NodeConfig::new(&args.dir, &args.name);
    config.enable_mdns = args.mdns;
    let node = Arc::new(
        Node::start(config)
            .await
            .map_err(|e| format!("could not start node: {e}"))?,
    );

    let initial = node.state();
    println!(
        "SELF id={} name=\"{}\" port={} pin={}",
        initial.self_id, initial.self_name, initial.listen_port, initial.self_pin
    );

    // Print state transitions and answer prompts automatically with --yes.
    let watcher = {
        let node = node.clone();
        let yes = args.yes;
        tokio::spawn(async move {
            let mut rx = node.subscribe();
            let mut last = NodeState::default();
            loop {
                let state = rx.borrow_and_update().clone();
                report_changes(&node, &last, &state, yes);
                last = state;
                if rx.changed().await.is_err() {
                    break;
                }
            }
        })
    };

    if args.offer {
        match node.begin_pairing().await {
            Ok(payload) => println!("PAYLOAD {payload}"),
            Err(e) => eprintln!("error: cannot start pairing: {e}"),
        }
    }

    if let Some(target) = &args.join {
        let result = if target.starts_with("mghub://") {
            node.pair_with_payload(target).await
        } else {
            node.pair_manual(target).await
        };
        if let Err(e) = result {
            eprintln!("error: cannot join: {e}");
        }
    }

    // Run until Ctrl+C or the optional time limit.
    let deadline = args.seconds.map(|s| tokio::time::Instant::now() + Duration::from_secs(s));
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = async {
            match deadline {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending::<()>().await,
            }
        } => {}
    }

    watcher.abort();
    node.shutdown().await;
    Ok(())
}

/// Diff two snapshots and print human/script-readable lines for what changed.
fn report_changes(node: &Node, last: &NodeState, state: &NodeState, yes: bool) {
    // Pairing interaction.
    if state.pairing != last.pairing {
        match &state.pairing {
            Some(PairingUi::Offer { payload, expires_in }) => {
                println!("OFFER expires_in={expires_in} payload={payload}");
            }
            Some(PairingUi::Incoming {
                peer_id,
                peer_name,
                code,
            }) => {
                println!("PROMPT role=host peer=\"{peer_name}\" peer_id={peer_id} code={code}");
                if yes {
                    node.confirm_pairing(true);
                }
            }
            Some(PairingUi::Joining {
                peer_name,
                code,
                can_confirm,
                ..
            }) => {
                println!("PROMPT role=joiner peer=\"{peer_name}\" code={code} can_confirm={can_confirm}");
                if yes && *can_confirm {
                    node.confirm_pairing(true);
                }
            }
            None => println!("PAIRING none"),
        }
    }

    // Trusted devices: report new devices and online/offline transitions.
    for device in &state.devices {
        let previous = last.devices.iter().find(|d| d.id == device.id);
        if previous.is_none() {
            println!(
                "DEVICE added id={} name=\"{}\" online={}",
                device.id, device.name, device.online
            );
        } else if previous.map(|d| d.online) != Some(device.online) {
            println!("DEVICE online={} id={} name=\"{}\"", device.online, device.id, device.name);
        }
    }
    for old in &last.devices {
        if !state.devices.iter().any(|d| d.id == old.id) {
            println!("DEVICE removed id={}", old.id);
        }
    }

    // Nearby (discovered, unpaired) devices.
    for peer in &state.nearby {
        if !last.nearby.iter().any(|d| d.id == peer.id) {
            println!(
                "NEARBY id={} name=\"{}\" addr={}:{}",
                peer.id,
                peer.name,
                peer.address.clone().unwrap_or_default(),
                peer.port
            );
        }
    }
    for old in &last.nearby {
        if !state.nearby.iter().any(|d| d.id == old.id) {
            println!("NEARBY gone id={}", old.id);
        }
    }

    // File transfers: new offers/transfers and status transitions.
    for transfer in &state.transfers {
        let previous = last.transfers.iter().find(|t| t.id == transfer.id);
        if previous.is_none() || previous.map(|t| t.status) != Some(transfer.status) {
            let direction = match transfer.direction {
                TransferDirection::Send => "send",
                TransferDirection::Receive => "receive",
            };
            let status = match transfer.status {
                TransferStatus::Pending => "pending",
                TransferStatus::Active => "active",
                TransferStatus::Completed => "completed",
                TransferStatus::Failed => "failed",
                TransferStatus::Cancelled => "cancelled",
            };
            println!(
                "TRANSFER id={} direction={} status={} peer=\"{}\" file=\"{}\" size={} bytes={}",
                transfer.id,
                direction,
                status,
                transfer.peer_name,
                transfer.file_name,
                transfer.file_size,
                transfer.bytes_transferred
            );
        }
    }

    // Media streams: new streams and status/detail transitions.
    for stream in &state.streams {
        let previous = last.streams.iter().find(|s| s.id == stream.id);
        if previous.is_none() || previous.map(|s| s.status) != Some(stream.status) {
            let kind = match stream.kind {
                StreamKind::Audio => "audio",
                StreamKind::Video => "video",
            };
            let direction = match stream.direction {
                StreamDirection::Send => "send",
                StreamDirection::Receive => "receive",
            };
            let status = match stream.status {
                StreamStatus::Pending => "pending",
                StreamStatus::Active => "active",
                StreamStatus::Ended => "ended",
                StreamStatus::Failed => "failed",
            };
            println!(
                "STREAM id={} kind={} direction={} status={} peer=\"{}\"",
                stream.id, kind, direction, status, stream.peer_name
            );
            if let Some(error) = &stream.error {
                println!("STREAM error id={} error=\"{}\"", stream.id, error);
            }
        }
    }
    for old in &last.streams {
        if !state.streams.iter().any(|s| s.id == old.id) {
            println!("STREAM removed id={}", old.id);
        }
    }

    // Clipboard updates: keep output compact but show peer and revision.
    if state.clipboard != last.clipboard {
        if let Some(clipboard) = &state.clipboard {
            println!(
                "CLIPBOARD peer=\"{}\" revision={} bytes={}",
                clipboard.peer_name,
                clipboard.revision,
                clipboard.text.len()
            );
        }
    }

    // Forwarded notifications.
    if state.notification != last.notification {
        if let Some(notification) = &state.notification {
            println!(
                "NOTIFICATION peer=\"{}\" app=\"{}\" title=\"{}\" body=\"{}\"",
                notification.peer_name,
                notification.app_name,
                notification.title.replace('\n', " "),
                notification.body.replace('\n', " ")
            );
        }
    }

    // Remote actions and presence status.
    if state.lock_request != last.lock_request {
        if let Some(lock) = &state.lock_request {
            println!("LOCK peer=\"{}\" revision={}", lock.peer_name, lock.revision);
        }
    }
    if state.find_request != last.find_request {
        if let Some(find) = &state.find_request {
            println!("FIND peer=\"{}\" revision={}", find.peer_name, find.revision);
        }
    }
    if state.open_url != last.open_url {
        if let Some(url) = &state.open_url {
            println!("OPEN_URL peer=\"{}\" url=\"{}\"", url.peer_name, url.url);
        }
    }
    for device in &state.devices {
        let previous = last.devices.iter().find(|d| d.id == device.id);
        if previous.map(|d| &d.status) != Some(&device.status) {
            if let Some(status) = &device.status {
                println!(
                    "STATUS id={} battery={} charging={} network=\"{}\"",
                    device.id,
                    status
                        .battery_percent
                        .map(|p| p.to_string())
                        .unwrap_or_else(|| "?".into()),
                    status.charging,
                    status.network.as_deref().unwrap_or("?")
                );
            }
        }
    }

    if state.notice != last.notice {
        if let Some(notice) = &state.notice {
            println!("NOTICE {notice}");
        }
    }
}

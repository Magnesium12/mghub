//! mghub desktop app for Linux (GTK4 + libadwaita).
//!
//! Hosts a full node in-process, runs a private Tokio runtime for networking
//! and forwards state snapshots into the GTK main loop.
//!
//! Usage: `mghub [--dir PATH] [--name NAME] [--no-mdns]`

mod audio;
mod clipboard;
mod commands;
mod config;
mod find_alert;
mod lock;
mod notifications;
mod qr_view;
mod status;
mod streams;
mod transfer_actions;
mod transfer_ui;
mod ui;
mod urls;
mod wifi_trust;

use std::path::PathBuf;
use std::sync::Arc;

use adw::prelude::*;
use gtk::glib;
use mghub_core::config::engine as engine_config;
use mghub_core::{Node, NodeConfig};
use tracing_subscriber::EnvFilter;

use crate::config::adapters as adapter_config;

struct Args {
    dir: PathBuf,
    name: String,
    mdns: bool,
}

fn parse_args() -> Result<Args, String> {
    let data_dir = glib::user_data_dir().join("mghub");
    let host_name = glib::host_name().to_string();
    let name = if host_name.is_empty() {
        "Linux device".to_string()
    } else {
        host_name
    };
    let mut args = Args {
        dir: data_dir,
        name,
        mdns: true,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--dir" => {
                args.dir = PathBuf::from(it.next().ok_or("--dir needs a value")?);
            }
            "--name" => {
                args.name = it.next().ok_or("--name needs a value")?;
            }
            "--no-mdns" => args.mdns = false,
            "-h" | "--help" => {
                println!("usage: mghub [--dir PATH] [--name NAME] [--no-mdns]");
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(args)
}

fn main() -> glib::ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("mghub_core=warn")),
        )
        .init();

    let args = match parse_args() {
        Ok(args) => args,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(2);
        }
    };

    // Private runtime for all networking; the GTK loop stays single-threaded.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(engine_config::RUNTIME_WORKER_THREADS)
        .thread_name("mghub")
        .enable_all()
        .build()
        .expect("cannot start Tokio runtime");

    let mut config = NodeConfig::new(&args.dir, &args.name);
    config.enable_mdns = args.mdns;
    let node = match runtime.block_on(Node::start(config)) {
        Ok(node) => Arc::new(node),
        Err(e) => {
            eprintln!("error: could not start node: {e}");
            std::process::exit(1);
        }
    };
    let handle = runtime.handle().clone();
    clipboard::start(node.clone(), handle.clone());
    notifications::start(node.clone(), handle.clone());
    lock::start(node.clone(), handle.clone());
    urls::start(node.clone(), handle.clone());
    status::start(node.clone(), handle.clone());

    let (ui_tx, ui_rx) = async_channel::unbounded();
    let media = streams::MediaHub::new(node.clone(), ui_tx.clone());
    node.set_media_listener(media.clone());

    let app = adw::Application::builder()
        .application_id("dev.mghub.Linux")
        .build();
    {
        let node = node.clone();
        let handle = handle.clone();
        let media = media.clone();
        let ui_tx = ui_tx.clone();
        let ui_rx = ui_rx.clone();
        app.connect_activate(move |app| {
            // Returned Ui is kept alive by widgets/callbacks and the local task.
            let _ui = ui::build(
                app,
                node.clone(),
                handle.clone(),
                media.clone(),
                ui_tx.clone(),
                ui_rx.clone(),
                args.dir.clone(),
            );
        });
    }

    // Pass only the program name: our own flags were already parsed above.
    let exit = app.run_with_args(&["mghub"]);
    media.shutdown();
    runtime.block_on(node.shutdown());
    runtime.shutdown_timeout(std::time::Duration::from_millis(
        adapter_config::RUNTIME_SHUTDOWN_TIMEOUT_MS,
    ));
    exit
}

//! Linux open-URL adapter: opens validated peer URLs with `xdg-open`.

use std::process::Stdio;
use std::sync::Arc;

use mghub_core::Node;

use crate::commands;

/// Start watching open-URL requests from the core.
pub fn start(node: Arc<Node>, rt: tokio::runtime::Handle) {
    rt.spawn(async move {
        let mut watch = node.subscribe();
        let mut last_revision = watch
            .borrow_and_update()
            .open_url
            .as_ref()
            .map(|url| url.revision)
            .unwrap_or(0);
        loop {
            if watch.changed().await.is_err() {
                break;
            }
            let snapshot = watch.borrow_and_update().clone();
            let Some(request) = snapshot.open_url else {
                continue;
            };
            if request.revision <= last_revision {
                continue;
            }
            last_revision = request.revision;
            let url = request.url;
            let Some(mut command) = commands::command("xdg-open") else {
                tracing::debug!("could not open URL {url}: xdg-open was not found");
                continue;
            };
            if let Err(error) = command
                .arg(&url)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                tracing::debug!("could not open URL {url}: {error}");
            }
        }
    });
}

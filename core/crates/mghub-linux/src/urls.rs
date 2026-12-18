//! Linux open-URL adapter: opens validated peer URLs with `xdg-open`.

use std::process::{Command, Stdio};
use std::sync::Arc;

use mghub_core::Node;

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
            if let Err(error) = Command::new("xdg-open")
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

//! GTK callbacks and dialogs for file transfers.
//!
//! Transfer row rendering lives in [`crate::transfer_ui`]; this module owns the
//! side effects behind those rows. Every click handler does only local UI work
//! and spawns the async core call on the Tokio runtime, because blocking the
//! GTK main thread during a dialog or network action would freeze the window.

use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use async_channel::Sender;
use mghub_core::Node;

use crate::commands;
use crate::transfer_ui::TransferCallbacks;
use crate::ui::UiMessage;

/// Build the callbacks used by every transfer row.
pub fn callbacks(
    window: adw::ApplicationWindow,
    node: Arc<Node>,
    rt: tokio::runtime::Handle,
    tx: Sender<UiMessage>,
) -> TransferCallbacks {
    TransferCallbacks {
        on_accept: accept_callback(window, node.clone(), rt.clone(), tx.clone()),
        on_decline: decline_callback(node.clone(), rt.clone(), tx.clone()),
        on_cancel: cancel_callback(node),
        on_open: Rc::new(open_folder),
    }
}

/// Accepting a receive opens a folder chooser first: the user decides where
/// the file lands instead of the core silently picking a directory.
fn accept_callback(
    window: adw::ApplicationWindow,
    node: Arc<Node>,
    rt: tokio::runtime::Handle,
    tx: Sender<UiMessage>,
) -> Rc<dyn Fn(&str)> {
    Rc::new(move |transfer_id: &str| {
        let dialog = gtk::FileDialog::new();
        dialog.set_title("Choose a folder to save into");
        let transfer_id = transfer_id.to_string();
        let node = node.clone();
        let rt = rt.clone();
        let tx = tx.clone();
        dialog.select_folder(
            Some(&window),
            None::<&gtk::gio::Cancellable>,
            move |result| {
                let Ok(folder) = result else {
                    return; // user cancelled the chooser
                };
                let Some(path) = folder.path() else {
                    return;
                };
                spawn_error_reporting(rt.clone(), tx.clone(), async move {
                    node.respond_transfer(&transfer_id, true, Some(path)).await
                });
            },
        );
    })
}

/// Declining requires no dialog: just tell the core not to receive the file.
fn decline_callback(
    node: Arc<Node>,
    rt: tokio::runtime::Handle,
    tx: Sender<UiMessage>,
) -> Rc<dyn Fn(&str)> {
    Rc::new(move |transfer_id: &str| {
        let node = node.clone();
        let transfer_id = transfer_id.to_string();
        spawn_error_reporting(rt.clone(), tx.clone(), async move {
            node.respond_transfer(&transfer_id, false, None).await
        });
    })
}

/// Cancelling is fire-and-forget because the core publishes the state change.
fn cancel_callback(node: Arc<Node>) -> Rc<dyn Fn(&str)> {
    Rc::new(move |transfer_id: &str| node.cancel_transfer(transfer_id))
}

/// "Open folder" shows the received file's parent directory in the desktop
/// file manager. `xdg-open` is best-effort because Linux desktops vary.
fn open_folder(path: &str) {
    let target = std::path::Path::new(path)
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from(path));
    if let Some(mut command) = commands::command("xdg-open") {
        let _ = command.arg(target).spawn();
    }
}

/// Open a file chooser and offer the selected file to `device_id`.
pub fn choose_file_and_send(
    window: adw::ApplicationWindow,
    node: Arc<Node>,
    rt: tokio::runtime::Handle,
    tx: Sender<UiMessage>,
    device_id: String,
) {
    let dialog = gtk::FileDialog::new();
    dialog.set_title("Choose a file to send");
    dialog.open(
        Some(&window),
        None::<&gtk::gio::Cancellable>,
        move |result| {
            let Ok(file) = result else {
                return; // user cancelled the chooser
            };
            let Some(path) = file.path() else {
                return;
            };
            spawn_error_reporting(rt.clone(), tx.clone(), async move {
                node.send_file(&device_id, &path).await.map(|_| ())
            });
        },
    );
}

/// Spawn a core action that returns `mghub_core::Result<()>` and forward any
/// error to the UI banner. Sharing this helper keeps dialog callbacks free of
/// duplicated spawn/error-reporting code.
fn spawn_error_reporting<F>(rt: tokio::runtime::Handle, tx: Sender<UiMessage>, action: F)
where
    F: std::future::Future<Output = mghub_core::Result<()>> + Send + 'static,
{
    rt.spawn(async move {
        if let Err(error) = action.await {
            let _ = tx.send(UiMessage::Error(error.to_string())).await;
        }
    });
}

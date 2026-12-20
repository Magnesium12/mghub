//! Transfer rows for the Linux GTK UI.
//!
//! Pure rendering helpers: builds widgets from a [`TransferView`] snapshot and
//! forwards button clicks to callbacks supplied by [`crate::transfer_actions`].
//! No networking or transfer state lives here.

use std::rc::Rc;

use adw::prelude::*;
use gtk::Align;

use mghub_core::state::{TransferDirection, TransferStatus, TransferView};

use crate::config::ui as ui_config;

/// Actions the transfer rows can trigger (implemented by `transfer_actions`).
#[derive(Clone)]
pub struct TransferCallbacks {
    /// Receiver accepts the offer (opens the destination folder chooser).
    pub on_accept: Rc<dyn Fn(&str)>,
    /// Receiver declines the offer.
    pub on_decline: Rc<dyn Fn(&str)>,
    /// Either side cancels a pending/active transfer.
    pub on_cancel: Rc<dyn Fn(&str)>,
    /// Opens the containing folder of a completed incoming file.
    pub on_open: Rc<dyn Fn(&str)>,
}

/// One transfer row: title/subtitle, inline progress bar and contextual buttons.
pub fn build_transfer_row(transfer: &TransferView, callbacks: &TransferCallbacks) -> gtk::Widget {
    let row = adw::ActionRow::builder()
        .title(&transfer.file_name)
        .subtitle(subtitle(transfer))
        .build();

    if transfer.status == TransferStatus::Active {
        add_progress_bar(&row, transfer);
    }
    // Buttons depend on both direction and status: pending receives are the
    // only rows where the local user can still accept or decline.
    add_action_buttons(&row, transfer, callbacks);

    row.upcast()
}

/// Inline progress bar in the row suffix so active transfers are visible
/// without opening a detail page.
fn add_progress_bar(row: &adw::ActionRow, transfer: &TransferView) {
    let bar = gtk::ProgressBar::new();
    bar.set_fraction(percent(transfer) as f64 / 100.0);
    bar.set_size_request(ui_config::TRANSFER_PROGRESS_WIDTH, -1);
    bar.set_valign(Align::Center);
    row.add_suffix(&bar);
}

fn add_action_buttons(
    row: &adw::ActionRow,
    transfer: &TransferView,
    callbacks: &TransferCallbacks,
) {
    let id = transfer.id.clone();
    match (transfer.direction, transfer.status) {
        (TransferDirection::Receive, TransferStatus::Pending) => {
            // Declining stays on the left, accepting (primary) on the right,
            // matching the pairing confirmation layout.
            row.add_suffix(&action_button(
                "Decline",
                None,
                callbacks.on_decline.clone(),
                id.clone(),
            ));
            row.add_suffix(&action_button(
                "Save…",
                Some("suggested-action"),
                callbacks.on_accept.clone(),
                id,
            ));
        }
        (_, TransferStatus::Pending) | (_, TransferStatus::Active) => {
            row.add_suffix(&action_button(
                "Cancel",
                Some("destructive-action"),
                callbacks.on_cancel.clone(),
                id,
            ));
        }
        (TransferDirection::Receive, TransferStatus::Completed) => {
            // Only received files have a local destination to reveal.
            if let Some(path) = &transfer.path {
                row.add_suffix(&action_button(
                    "Open folder",
                    None,
                    callbacks.on_open.clone(),
                    path.clone(),
                ));
            }
        }
        _ => {}
    }
}

fn button(label: &str) -> gtk::Button {
    let button = gtk::Button::with_label(label);
    button.add_css_class("flat");
    button.set_valign(Align::Center);
    button
}

/// Flat row button that forwards its associated id/path to `callback`.
fn action_button(
    label: &str,
    style_class: Option<&str>,
    callback: Rc<dyn Fn(&str)>,
    argument: String,
) -> gtk::Button {
    let button = button(label);
    if let Some(class) = style_class {
        button.add_css_class(class);
    }
    button.connect_clicked(move |_| callback(&argument));
    button
}

fn percent(transfer: &TransferView) -> u64 {
    if transfer.file_size == 0 {
        return 100;
    }
    (transfer.bytes_transferred.saturating_mul(100) / transfer.file_size).min(100)
}

fn subtitle(transfer: &TransferView) -> String {
    let peer = &transfer.peer_name;
    match transfer.status {
        TransferStatus::Pending => match transfer.direction {
            TransferDirection::Receive => format!("{peer} wants to send this file"),
            TransferDirection::Send => format!("Waiting for {peer} to accept"),
        },
        TransferStatus::Active => {
            let verb = match transfer.direction {
                TransferDirection::Send => "Sending to",
                TransferDirection::Receive => "Receiving from",
            };
            format!(
                "{verb} {peer} · {} / {} ({}%)",
                format_bytes(transfer.bytes_transferred),
                format_bytes(transfer.file_size),
                percent(transfer)
            )
        }
        TransferStatus::Completed => match transfer.direction {
            TransferDirection::Send => {
                format!("Sent to {peer} · {} · checksum verified", format_bytes(transfer.file_size))
            }
            TransferDirection::Receive => format!(
                "Saved from {peer} · {} · checksum verified",
                format_bytes(transfer.file_size)
            ),
        },
        TransferStatus::Failed => format!(
            "Failed · {}",
            transfer.error.as_deref().unwrap_or("unknown error")
        ),
        TransferStatus::Cancelled => format!(
            "Cancelled · {}",
            transfer.error.as_deref().unwrap_or("cancelled")
        ),
    }
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

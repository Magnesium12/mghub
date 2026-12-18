//! Main window: device list and pairing screens.
//!
//! The UI is deliberately "dumb": it renders [`NodeState`] snapshots pushed
//! from the core watcher task and calls [`Node`] methods for user actions.
//! No protocol or trust logic lives here.

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use async_channel::{Receiver, Sender};
use gtk::glib;
use gtk::{Align, Orientation};

use mghub_core::state::{NodeState, PairingUi};
use mghub_core::trust::PERM_CLIPBOARD;
use mghub_core::{Node, Result as CoreResult};

use crate::qr_view::QrView;
use crate::transfer_actions;
use crate::transfer_ui;

/// Messages delivered to the GTK main loop.
pub enum UiMessage {
    /// Fresh node state snapshot.
    State(NodeState),
    /// An action failed before the core could publish a notice.
    Error(String),
}

/// Build the main window and start forwarding node state into it.
pub fn build(
    app: &adw::Application,
    node: Arc<Node>,
    rt: tokio::runtime::Handle,
    ui_tx: Sender<UiMessage>,
    ui_rx: Receiver<UiMessage>,
) -> Rc<Ui> {
    install_css();

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .default_width(480)
        .default_height(760)
        .build();

    // ----- header / layout -------------------------------------------------
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();

    let back_btn = gtk::Button::from_icon_name("go-previous-symbolic");
    back_btn.set_tooltip_text(Some("Back"));
    back_btn.set_visible(false);
    header.pack_start(&back_btn);

    let header_title = gtk::Label::new(Some("mghub"));
    header_title.add_css_class("title");
    header.set_title_widget(Some(&header_title));

    let pair_btn = gtk::Button::with_label("Pair device");
    pair_btn.add_css_class("suggested-action");
    header.pack_end(&pair_btn);

    let banner = adw::Banner::new("");
    banner.set_revealed(false);

    toolbar.add_top_bar(&header);
    toolbar.add_top_bar(&banner);

    // ----- devices page ----------------------------------------------------
    let devices_box = gtk::Box::new(Orientation::Vertical, 18);
    devices_box.set_margin_top(18);
    devices_box.set_margin_bottom(18);
    devices_box.set_margin_start(18);
    devices_box.set_margin_end(18);

    let paired_empty = gtk::Label::new(Some(
        "No paired devices yet. Use “Pair device” to connect one on your network.",
    ));
    paired_empty.add_css_class("dim-label");
    paired_empty.set_wrap(true);
    paired_empty.set_justify(gtk::Justification::Center);
    paired_empty.set_margin_top(12);
    paired_empty.set_margin_bottom(12);
    devices_box.append(&paired_empty);

    let paired_group = adw::PreferencesGroup::builder()
        .title("Paired devices")
        .build();
    devices_box.append(&paired_group);

    let nearby_empty = gtk::Label::new(Some("Looking for other mghub devices on this network…"));
    nearby_empty.add_css_class("dim-label");
    nearby_empty.set_wrap(true);
    nearby_empty.set_justify(gtk::Justification::Center);
    devices_box.append(&nearby_empty);

    let nearby_group = adw::PreferencesGroup::builder()
        .title("Nearby devices")
        .build();
    devices_box.append(&nearby_group);

    // File transfers: pending offers, active progress and recent results.
    let transfers_group = adw::PreferencesGroup::builder()
        .title("Transfers")
        .build();
    transfers_group.set_visible(false);
    devices_box.append(&transfers_group);

    let self_label = gtk::Label::new(None);
    self_label.add_css_class("dim-label");
    self_label.add_css_class("caption");
    self_label.set_wrap(true);
    self_label.set_justify(gtk::Justification::Center);
    self_label.set_margin_top(6);
    devices_box.append(&self_label);

    let devices_scroll = gtk::ScrolledWindow::new();
    devices_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    devices_scroll.set_vexpand(true);
    devices_scroll.set_child(Some(&devices_box));

    // ----- pairing page ----------------------------------------------------
    let pair_stack = gtk::Stack::new();
    pair_stack.set_vexpand(true);

    // Idle: choose between hosting and joining.
    let idle_col = page_column();
    let idle_title = gtk::Label::new(Some("Pair a device"));
    idle_title.add_css_class("title-2");
    idle_col.append(&idle_title);

    let offer_btn = gtk::Button::with_label("Show pairing code");
    offer_btn.add_css_class("suggested-action");
    offer_btn.add_css_class("pill");
    idle_col.append(&offer_btn);

    let or_label = gtk::Label::new(Some("or join another device"));
    or_label.add_css_class("dim-label");
    idle_col.append(&or_label);

    let entry = gtk::Entry::new();
    entry.set_placeholder_text(Some("mghub://pair?… or host:port"));
    entry.set_hexpand(true);
    let join_btn = gtk::Button::with_label("Join");
    join_btn.set_valign(Align::Center);
    let join_row = gtk::Box::new(Orientation::Horizontal, 8);
    join_row.append(&entry);
    join_row.append(&join_btn);
    idle_col.append(&join_row);

    let idle_hint = gtk::Label::new(Some(
        "Scan the QR code on the other device to get a pairing link, or enter its address \
         (shown when it offers pairing) and compare the 6-digit code.",
    ));
    idle_hint.add_css_class("dim-label");
    idle_hint.add_css_class("caption");
    idle_hint.set_wrap(true);
    idle_hint.set_justify(gtk::Justification::Center);
    idle_col.append(&idle_hint);

    let idle_outer = page_outer(&idle_col);
    pair_stack.add_named(&idle_outer, Some("idle"));

    // Offer: host shows QR + link + countdown.
    let offer_col = page_column();
    let offer_title = gtk::Label::new(Some("Pairing code"));
    offer_title.add_css_class("title-2");
    offer_col.append(&offer_title);

    let qr = QrView::new();
    offer_col.append(&qr.area);

    let offer_expiry = gtk::Label::new(None);
    offer_expiry.add_css_class("dim-label");
    offer_col.append(&offer_expiry);

    let offer_payload = gtk::Label::new(None);
    offer_payload.add_css_class("monospace");
    offer_payload.add_css_class("caption");
    offer_payload.set_selectable(true);
    offer_payload.set_wrap(true);
    offer_payload.set_wrap_mode(gtk::pango::WrapMode::Char);
    offer_payload.set_justify(gtk::Justification::Center);
    offer_payload.set_max_width_chars(44);
    offer_col.append(&offer_payload);

    let offer_buttons = gtk::Box::new(Orientation::Horizontal, 10);
    offer_buttons.set_halign(Align::Center);
    let copy_btn = gtk::Button::with_label("Copy link");
    let offer_cancel_btn = gtk::Button::with_label("Cancel");
    offer_buttons.append(&copy_btn);
    offer_buttons.append(&offer_cancel_btn);
    offer_col.append(&offer_buttons);

    let offer_outer = page_outer(&offer_col);
    pair_stack.add_named(&offer_outer, Some("offer"));

    // Incoming: host receives a request, compares the code.
    let incoming_col = page_column();
    let incoming_peer = gtk::Label::new(None);
    incoming_peer.add_css_class("title-2");
    incoming_peer.set_wrap(true);
    incoming_peer.set_justify(gtk::Justification::Center);
    incoming_col.append(&incoming_peer);
    let incoming_hint = gtk::Label::new(Some(
        "Make sure the other device shows the same code before accepting.",
    ));
    incoming_hint.add_css_class("dim-label");
    incoming_hint.set_wrap(true);
    incoming_hint.set_justify(gtk::Justification::Center);
    incoming_col.append(&incoming_hint);
    let incoming_code = gtk::Label::new(None);
    incoming_code.add_css_class("pair-code");
    incoming_col.append(&incoming_code);
    let incoming_buttons = gtk::Box::new(Orientation::Horizontal, 10);
    incoming_buttons.set_halign(Align::Center);
    let incoming_reject = gtk::Button::with_label("Reject");
    let incoming_accept = gtk::Button::with_label("Accept");
    incoming_accept.add_css_class("suggested-action");
    incoming_buttons.append(&incoming_reject);
    incoming_buttons.append(&incoming_accept);
    incoming_col.append(&incoming_buttons);
    let incoming_outer = page_outer(&incoming_col);
    pair_stack.add_named(&incoming_outer, Some("incoming"));

    // Joining: joiner compares the code (or waits for the host after QR join).
    let joining_col = page_column();
    let joining_peer = gtk::Label::new(None);
    joining_peer.add_css_class("title-2");
    joining_peer.set_wrap(true);
    joining_peer.set_justify(gtk::Justification::Center);
    joining_col.append(&joining_peer);
    let joining_hint = gtk::Label::new(Some("Check that the other device shows this code."));
    joining_hint.add_css_class("dim-label");
    joining_hint.set_wrap(true);
    joining_hint.set_justify(gtk::Justification::Center);
    joining_col.append(&joining_hint);
    let joining_code = gtk::Label::new(None);
    joining_code.add_css_class("pair-code");
    joining_col.append(&joining_code);
    let joining_actions = gtk::Box::new(Orientation::Horizontal, 10);
    joining_actions.set_halign(Align::Center);
    let joining_reject = gtk::Button::with_label("Cancel");
    let joining_confirm = gtk::Button::with_label("Confirm code");
    joining_confirm.add_css_class("suggested-action");
    joining_actions.append(&joining_reject);
    joining_actions.append(&joining_confirm);
    joining_col.append(&joining_actions);
    let joining_waiting = gtk::Box::new(Orientation::Horizontal, 10);
    joining_waiting.set_halign(Align::Center);
    let spinner = gtk::Spinner::new();
    spinner.start();
    joining_waiting.append(&spinner);
    let waiting_label = gtk::Label::new(Some("Waiting for the other device to accept…"));
    waiting_label.add_css_class("dim-label");
    joining_waiting.append(&waiting_label);
    joining_waiting.set_visible(false);
    joining_col.append(&joining_waiting);
    let joining_outer = page_outer(&joining_col);
    pair_stack.add_named(&joining_outer, Some("joining"));

    // Root stack switches between the device list and the pairing flow.
    let root_stack = gtk::Stack::new();
    root_stack.add_named(&devices_scroll, Some("devices"));
    let pair_outer = gtk::Box::new(Orientation::Vertical, 0);
    pair_outer.append(&pair_stack);
    root_stack.add_named(&pair_outer, Some("pair"));
    root_stack.set_visible_child_name("devices");

    toolbar.set_content(Some(&root_stack));
    window.set_content(Some(&toolbar));

    let ui = Rc::new(Ui {
        node: node.clone(),
        rt: rt.clone(),
        ui_tx: ui_tx.clone(),
        window,
        root_stack,
        header_title,
        back_btn,
        pair_btn,
        banner,
        self_label,
        paired_group,
        paired_empty,
        nearby_group,
        nearby_empty,
        paired_rows: RefCell::new(Vec::new()),
        nearby_rows: RefCell::new(Vec::new()),
        transfers_group,
        transfer_rows: RefCell::new(Vec::new()),
        pair_stack,
        entry,
        qr,
        offer_payload,
        offer_expiry,
        incoming_peer,
        incoming_code,
        joining_peer,
        joining_code,
        joining_actions,
        joining_waiting,
        pairing_active: Cell::new(false),
        current_payload: RefCell::new(String::new()),
        is_core_banner: Cell::new(false),
    });

    // ----- callbacks -------------------------------------------------------
    {
        let button = ui.pair_btn.clone();
        let ui = ui.clone();
        button.connect_clicked(move |_| ui.open_pair_page());
    }
    {
        let button = ui.back_btn.clone();
        let ui = ui.clone();
        button.connect_clicked(move |_| {
            if ui.pairing_active.get() {
                // Cancelling clears state.pairing, which navigates back.
                ui.node.cancel_pairing();
            } else {
                ui.show_devices_page();
            }
        });
    }
    {
        let ui = ui.clone();
        offer_btn.connect_clicked(move |_| ui.begin_offer());
    }
    {
        let ui_click = ui.clone();
        let ui_enter = ui.clone();
        let entry_widget = ui.entry.clone();
        join_btn.connect_clicked(move |_| ui_click.trigger_join());
        entry_widget.connect_activate(move |_| ui_enter.trigger_join());
    }
    {
        let node = node.clone();
        offer_cancel_btn.connect_clicked(move |_| node.cancel_pairing());
    }
    {
        let ui = ui.clone();
        copy_btn.connect_clicked(move |_| {
            let text = ui.current_payload.borrow().clone();
            if let Some(display) = gtk::gdk::Display::default() {
                display.clipboard().set_text(&text);
                ui.banner.set_title("Pairing link copied");
                ui.banner.set_revealed(true);
            }
        });
    }
    {
        let node = node.clone();
        incoming_accept.connect_clicked(move |_| node.confirm_pairing(true));
    }
    {
        let node = node.clone();
        incoming_reject.connect_clicked(move |_| {
            node.confirm_pairing(false);
            node.cancel_pairing();
        });
    }
    {
        let node = node.clone();
        joining_confirm.connect_clicked(move |_| node.confirm_pairing(true));
    }
    {
        let node = node.clone();
        joining_reject.connect_clicked(move |_| node.confirm_pairing(false));
    }

    // ----- state watcher: core watch channel -> GTK main loop --------------
    {
        let node = node.clone();
        let tx = ui_tx.clone();
        rt.spawn(async move {
            let mut rx = node.subscribe();
            loop {
                let snapshot = rx.borrow_and_update().clone();
                if tx.send(UiMessage::State(snapshot)).await.is_err() {
                    break;
                }
                if rx.changed().await.is_err() {
                    break;
                }
            }
        });
    }

    // Deliver messages to the UI on the main loop.
    {
        let ui = ui.clone();
        glib::spawn_future_local(async move {
            while let Ok(msg) = ui_rx.recv().await {
                match msg {
                    UiMessage::State(state) => ui.update_state(&state),
                    UiMessage::Error(message) => ui.show_transient_error(&message),
                }
            }
        });
    }

    ui.window.present();
    ui
}

/// State and widgets of the main window.
pub struct Ui {
    node: Arc<Node>,
    rt: tokio::runtime::Handle,
    ui_tx: Sender<UiMessage>,
    window: adw::ApplicationWindow,
    root_stack: gtk::Stack,
    header_title: gtk::Label,
    back_btn: gtk::Button,
    pair_btn: gtk::Button,
    banner: adw::Banner,
    self_label: gtk::Label,
    paired_group: adw::PreferencesGroup,
    paired_empty: gtk::Label,
    nearby_group: adw::PreferencesGroup,
    nearby_empty: gtk::Label,
    paired_rows: RefCell<Vec<gtk::Widget>>,
    nearby_rows: RefCell<Vec<gtk::Widget>>,
    transfers_group: adw::PreferencesGroup,
    transfer_rows: RefCell<Vec<gtk::Widget>>,
    pair_stack: gtk::Stack,
    entry: gtk::Entry,
    qr: QrView,
    offer_payload: gtk::Label,
    offer_expiry: gtk::Label,
    incoming_peer: gtk::Label,
    incoming_code: gtk::Label,
    joining_peer: gtk::Label,
    joining_code: gtk::Label,
    joining_actions: gtk::Box,
    joining_waiting: gtk::Box,
    /// True while the pairing UI is driven by an active pairing session.
    pairing_active: Cell<bool>,
    /// Payload currently rendered in the QR widget (avoids redraws each tick).
    current_payload: RefCell<String>,
    /// Whether the visible banner is showing a core notice (vs. a local error).
    is_core_banner: Cell<bool>,
}

impl Ui {
    // ----- navigation ------------------------------------------------------

    fn open_pair_page(&self) {
        self.pair_stack.set_visible_child_name("idle");
        self.root_stack.set_visible_child_name("pair");
        self.header_title.set_text("Pair device");
        self.pair_btn.set_visible(false);
        self.back_btn.set_visible(true);
    }

    fn show_devices_page(&self) {
        self.pair_stack.set_visible_child_name("idle");
        self.root_stack.set_visible_child_name("devices");
        self.header_title.set_text("mghub");
        self.pair_btn.set_visible(true);
        self.back_btn.set_visible(false);
        self.pairing_active.set(false);
        self.clear_offer();
    }

    fn clear_offer(&self) {
        if !self.current_payload.borrow().is_empty() {
            self.current_payload.borrow_mut().clear();
            self.qr.set_payload(None);
        }
    }

    // ----- actions ---------------------------------------------------------

    fn begin_offer(&self) {
        let node = self.node.clone();
        self.spawn_action(async move { node.begin_pairing().await.map(|_| ()) });
    }

    fn trigger_join(&self) {
        let text = self.entry.text().trim().to_string();
        if text.is_empty() {
            return;
        }
        let node = self.node.clone();
        let tx = self.ui_tx.clone();
        self.rt.spawn(async move {
            let result = if text.starts_with("mghub://") {
                node.pair_with_payload(&text).await
            } else {
                node.pair_manual(&text).await
            };
            if let Err(e) = result {
                let _ = tx.send(UiMessage::Error(e.to_string())).await;
            }
        });
    }

    /// Spawn a core action and surface its error banner if it fails.
    fn spawn_action<F>(&self, fut: F)
    where
        F: Future<Output = CoreResult<()>> + Send + 'static,
    {
        let tx = self.ui_tx.clone();
        self.rt.spawn(async move {
            if let Err(e) = fut.await {
                let _ = tx.send(UiMessage::Error(e.to_string())).await;
            }
        });
    }

    // ----- state rendering -------------------------------------------------

    fn update_state(&self, state: &NodeState) {
        self.render_devices(state);

        // Banner follows state.notice; hide it when the core clears the notice,
        // but leave locally generated error banners alone.
        match state.notice.as_deref() {
            Some(message) => {
                if self.banner.title().as_str() != message || !self.is_core_banner.get() {
                    self.banner.set_title(message);
                    self.banner.set_revealed(true);
                }
                self.is_core_banner.set(true);
            }
            None => {
                if self.is_core_banner.get() {
                    self.banner.set_revealed(false);
                    self.is_core_banner.set(false);
                }
            }
        }

        match &state.pairing {
            Some(pairing) => {
                self.pairing_active.set(true);
                self.root_stack.set_visible_child_name("pair");
                self.header_title.set_text("Pair device");
                self.pair_btn.set_visible(false);
                self.back_btn.set_visible(true);
                match pairing {
                    PairingUi::Offer {
                        payload,
                        expires_in,
                    } => {
                        self.pair_stack.set_visible_child_name("offer");
                        if *self.current_payload.borrow() != *payload {
                            self.current_payload.borrow_mut().clone_from(payload);
                            self.qr.set_payload(Some(payload));
                            self.offer_payload.set_text(payload);
                        }
                        self.offer_expiry
                            .set_text(&format!("Expires in {expires_in} s"));
                    }
                    PairingUi::Incoming {
                        peer_name, code, ..
                    } => {
                        self.pair_stack.set_visible_child_name("incoming");
                        self.clear_offer();
                        self.incoming_peer
                            .set_text(&format!("{peer_name} wants to pair"));
                        self.incoming_code.set_text(code);
                    }
                    PairingUi::Joining {
                        peer_name,
                        code,
                        can_confirm,
                        ..
                    } => {
                        self.pair_stack.set_visible_child_name("joining");
                        self.clear_offer();
                        self.joining_peer
                            .set_text(&format!("Pairing with {peer_name}"));
                        self.joining_code.set_text(code);
                        self.joining_actions.set_visible(*can_confirm);
                        self.joining_waiting.set_visible(!*can_confirm);
                    }
                }
            }
            None => {
                if self.pairing_active.get() {
                    // Pairing finished, failed or was cancelled.
                    self.show_devices_page();
                }
            }
        }
    }

    fn render_devices(&self, state: &NodeState) {
        self.self_label.set_text(&format!(
            "This device: {} · listening on port {}",
            state.self_name, state.listen_port
        ));

        // Paired devices.
        {
            let mut rows = self.paired_rows.borrow_mut();
            for row in rows.drain(..) {
                self.paired_group.remove(&row);
            }
            self.paired_empty.set_visible(state.devices.is_empty());
            self.paired_group.set_visible(!state.devices.is_empty());
            for device in &state.devices {
                let subtitle = match (&device.address, device.online) {
                    (Some(addr), true) => format!("Online · {addr}"),
                    (Some(addr), false) => format!("Offline · {addr}"),
                    (None, true) => "Online".to_string(),
                    (None, false) => "Offline".to_string(),
                };
                let row = adw::ActionRow::builder()
                    .title(&device.name)
                    .subtitle(&subtitle)
                    .build();
                let send = gtk::Button::with_label("Send file");
                send.add_css_class("flat");
                send.set_valign(Align::Center);
                send.set_tooltip_text(Some("Send a file to this device"));
                {
                    let window = self.window.clone();
                    let node = self.node.clone();
                    let rt = self.rt.clone();
                    let tx = self.ui_tx.clone();
                    let id = device.id.clone();
                    send.connect_clicked(move |_| {
                        transfer_actions::choose_file_and_send(
                            window.clone(),
                            node.clone(),
                            rt.clone(),
                            tx.clone(),
                            id.clone(),
                        );
                    });
                }
                row.add_suffix(&send);
                row.add_suffix(&clipboard_toggle(
                    device.id.clone(),
                    device.permissions & PERM_CLIPBOARD != 0,
                    self.node.clone(),
                    self.rt.clone(),
                    self.ui_tx.clone(),
                ));
                let forget = gtk::Button::with_label("Forget");
                forget.add_css_class("flat");
                forget.set_valign(Align::Center);
                forget.set_tooltip_text(Some("Forget this device"));
                let node = self.node.clone();
                let id = device.id.clone();
                forget.connect_clicked(move |_| node.forget_device(&id));
                row.add_suffix(&forget);
                let widget: gtk::Widget = row.upcast();
                self.paired_group.add(&widget);
                rows.push(widget);
            }
        }

        // Nearby (discovered, unpaired) devices.
        {
            let mut rows = self.nearby_rows.borrow_mut();
            for row in rows.drain(..) {
                self.nearby_group.remove(&row);
            }
            self.nearby_empty.set_visible(state.nearby.is_empty());
            self.nearby_group.set_visible(!state.nearby.is_empty());
            for peer in &state.nearby {
                let addr = peer.address.as_deref().unwrap_or("?");
                let row = adw::ActionRow::builder()
                    .title(&peer.name)
                    .subtitle(format!("Nearby · {addr}:{}", peer.port))
                    .build();
                let tag = gtk::Label::new(Some("Not paired"));
                tag.add_css_class("dim-label");
                tag.add_css_class("caption");
                tag.set_valign(Align::Center);
                row.add_suffix(&tag);
                let widget: gtk::Widget = row.upcast();
                self.nearby_group.add(&widget);
                rows.push(widget);
            }
        }

        // File transfers: rebuild rows from the snapshot (newest first).
        {
            let mut rows = self.transfer_rows.borrow_mut();
            for row in rows.drain(..) {
                self.transfers_group.remove(&row);
            }
            self.transfers_group
                .set_visible(!state.transfers.is_empty());
            if !state.transfers.is_empty() {
                let callbacks = transfer_actions::callbacks(
                    self.window.clone(),
                    self.node.clone(),
                    self.rt.clone(),
                    self.ui_tx.clone(),
                );
                for transfer in state.transfers.iter().rev() {
                    let widget = transfer_ui::build_transfer_row(transfer, &callbacks);
                    self.transfers_group.add(&widget);
                    rows.push(widget);
                }
            }
        }
    }

    /// Show an error that happened in a UI-triggered action, auto-hiding it.
    fn show_transient_error(&self, message: &str) {
        self.banner.set_title(message);
        self.banner.set_revealed(true);
        self.is_core_banner.set(false);
        // The core notice check should not immediately hide a local error.
        let banner = self.banner.clone();
        let expected = message.to_string();
        glib::timeout_add_seconds_local_once(6, move || {
            if banner.title().as_str() == expected {
                banner.set_revealed(false);
            }
        });
    }
}

/// Per-peer opt-in switch for clipboard sync. The core persists the permission
/// bit; rebuilding the row on the next state snapshot reflects the new value.
fn clipboard_toggle(
    device_id: String,
    enabled: bool,
    node: Arc<Node>,
    rt: tokio::runtime::Handle,
    ui_tx: Sender<UiMessage>,
) -> gtk::Box {
    let container = gtk::Box::new(Orientation::Horizontal, 6);
    container.set_valign(Align::Center);
    container.set_tooltip_text(Some("Allow this device to send clipboard text to this one"));
    let label = gtk::Label::new(Some("Clipboard"));
    label.add_css_class("caption");
    container.append(&label);

    let toggle = gtk::Switch::new();
    toggle.set_active(enabled);
    toggle.set_valign(Align::Center);
    toggle.connect_state_set(move |_, state| {
        let node = node.clone();
        let device_id = device_id.clone();
        let ui_tx = ui_tx.clone();
        rt.spawn(async move {
            if let Err(error) = node.set_clipboard_enabled(&device_id, state).await {
                let _ = ui_tx.send(UiMessage::Error(error.to_string())).await;
            }
        });
        glib::Propagation::Proceed
    });
    container.append(&toggle);
    container
}

// ---------------------------------------------------------------------------
// Layout helpers
// ---------------------------------------------------------------------------

/// Column for a pairing subpage: centred, fixed comfortable width.
fn page_column() -> gtk::Box {
    let column = gtk::Box::new(Orientation::Vertical, 16);
    column.set_valign(Align::Center);
    column.set_halign(Align::Center);
    column.set_width_request(360);
    column
}

/// Outer padded container that vertically centres a page column.
fn page_outer(column: &gtk::Box) -> gtk::Box {
    let outer = gtk::Box::new(Orientation::Vertical, 0);
    outer.set_vexpand(true);
    outer.set_valign(Align::Fill);
    outer.set_margin_top(24);
    outer.set_margin_bottom(24);
    outer.set_margin_start(24);
    outer.set_margin_end(24);
    outer.append(column);
    outer
}

/// Load small application styles (large pairing code typography).
fn install_css() {
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    let provider = gtk::CssProvider::new();
    provider.load_from_string(
        r#"
        .pair-code {
            font-family: monospace;
            font-size: 42px;
            font-weight: 800;
            letter-spacing: 10px;
            padding-left: 10px;
        }
        "#,
    );
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

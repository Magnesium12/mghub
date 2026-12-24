//! Main window: device list and pairing screens.
//!
//! The UI is deliberately "dumb": it renders [`NodeState`] snapshots pushed
//! from the core watcher task and calls [`Node`] methods for user actions.
//! No protocol or trust logic lives here.

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use async_channel::{Receiver, Sender};
use gtk::glib;
use gtk::{Align, Orientation};

use mghub_core::config::stream as stream_config;
use mghub_core::state::{
    DeviceStatus, NodeState, PairingUi, StreamDirection, StreamKind, StreamStatus, StreamView,
};
use mghub_core::trust::{
    PERM_AUDIO, PERM_CLIPBOARD, PERM_FIND, PERM_LOCK, PERM_NOTIFY, PERM_SCREEN, PERM_STATUS,
    PERM_URL,
};
use mghub_core::{Node, Result as CoreResult};

use crate::config::ui as ui_config;
use crate::qr_view::QrView;
use crate::streams::MediaHub;
use crate::transfer_actions;
use crate::transfer_ui;
use crate::wifi_trust::{self, TrustAnswer, WifiInfo, WifiTrustStatus};

/// Messages delivered to the GTK main loop.
pub enum UiMessage {
    /// Fresh node state snapshot.
    State(Box<NodeState>),
    /// An action failed before the core could publish a notice.
    Error(String),
    /// A transient local confirmation or warning.
    Banner(String),
    /// Current Wi-Fi trust/firewall status.
    WifiTrust(WifiTrustStatus),
    /// Re-check the current Wi-Fi trust status.
    RefreshWifi,
}

/// Build the main window and start forwarding node state into it.
pub fn build(
    app: &adw::Application,
    node: Arc<Node>,
    rt: tokio::runtime::Handle,
    media: Arc<MediaHub>,
    ui_tx: Sender<UiMessage>,
    ui_rx: Receiver<UiMessage>,
    data_dir: PathBuf,
) -> Rc<Ui> {
    install_css();
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .icon_name("dev.mghub.Linux")
        .default_width(ui_config::WINDOW_WIDTH)
        .default_height(ui_config::WINDOW_HEIGHT)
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

    let settings_btn = gtk::Button::from_icon_name("emblem-system-symbolic");
    settings_btn.set_tooltip_text(Some("Settings"));
    header.pack_end(&settings_btn);

    let banner = adw::Banner::new("");
    banner.set_revealed(false);

    toolbar.add_top_bar(&header);
    toolbar.add_top_bar(&banner);

    // ----- devices page ----------------------------------------------------
    let devices_box = gtk::Box::new(Orientation::Vertical, ui_config::SPACING_LARGE);
    devices_box.set_margin_top(ui_config::CONTENT_MARGIN);
    devices_box.set_margin_bottom(ui_config::CONTENT_MARGIN);
    devices_box.set_margin_start(ui_config::CONTENT_MARGIN);
    devices_box.set_margin_end(ui_config::CONTENT_MARGIN);

    let wifi_warning = gtk::Label::new(None);
    wifi_warning.set_wrap(true);
    wifi_warning.set_halign(Align::Start);
    wifi_warning.add_css_class("warning");
    wifi_warning.set_visible(false);
    devices_box.append(&wifi_warning);

    let paired_empty = gtk::Label::new(Some(
        "No paired devices yet. Use “Pair device” to connect one on your network.",
    ));
    paired_empty.add_css_class("dim-label");
    paired_empty.set_wrap(true);
    paired_empty.set_justify(gtk::Justification::Center);
    paired_empty.set_margin_top(ui_config::SPACING);
    paired_empty.set_margin_bottom(ui_config::SPACING);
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

    // Media streams: pending/active audio or screen casts and recent results.
    let streams_group = adw::PreferencesGroup::builder()
        .title("Media streams")
        .build();
    streams_group.set_visible(false);
    devices_box.append(&streams_group);

    let self_label = gtk::Label::new(None);
    self_label.add_css_class("dim-label");
    self_label.add_css_class("caption");
    self_label.set_wrap(true);
    self_label.set_justify(gtk::Justification::Center);
    self_label.set_margin_top(ui_config::SPACING_SMALL);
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
    let join_row = gtk::Box::new(Orientation::Horizontal, ui_config::SPACING_ROW);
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
    offer_payload.set_max_width_chars(ui_config::OFFER_PAYLOAD_MAX_CHARS);
    offer_col.append(&offer_payload);

    let offer_buttons = gtk::Box::new(Orientation::Horizontal, ui_config::SPACING_BUTTONS);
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
    let incoming_buttons = gtk::Box::new(Orientation::Horizontal, ui_config::SPACING_BUTTONS);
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
    let joining_actions = gtk::Box::new(Orientation::Horizontal, ui_config::SPACING_BUTTONS);
    joining_actions.set_halign(Align::Center);
    let joining_reject = gtk::Button::with_label("Cancel");
    let joining_confirm = gtk::Button::with_label("Confirm code");
    joining_confirm.add_css_class("suggested-action");
    joining_actions.append(&joining_reject);
    joining_actions.append(&joining_confirm);
    joining_col.append(&joining_actions);
    let joining_waiting = gtk::Box::new(Orientation::Horizontal, ui_config::SPACING_BUTTONS);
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

    let wifi_status = Rc::new(RefCell::new(None::<WifiTrustStatus>));
    let ui = Rc::new(Ui {
        node: node.clone(),
        rt: rt.clone(),
        media: media.clone(),
        ui_tx: ui_tx.clone(),
        data_dir: data_dir.clone(),
        window,
        root_stack,
        header_title,
        back_btn,
        pair_btn,
        banner,
        wifi_warning,
        wifi_status: wifi_status.clone(),
        shown_wifi_prompt: RefCell::new(None),
        self_label,
        paired_group,
        paired_empty,
        nearby_group,
        nearby_empty,
        paired_rows: RefCell::new(Vec::new()),
        nearby_rows: RefCell::new(Vec::new()),
        transfers_group,
        transfer_rows: RefCell::new(Vec::new()),
        streams_group,
        stream_rows: RefCell::new(Vec::new()),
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
        find_alert: RefCell::new(None),
        shown_find_revision: Cell::new(0),
        shown_lock_prompt: RefCell::new(None),
    });

    // ----- callbacks -------------------------------------------------------
    {
        let button = ui.pair_btn.clone();
        let ui = ui.clone();
        button.connect_clicked(move |_| ui.open_pair_page());
    }
    {
        let window = ui.window.clone();
        let node = node.clone();
        let rt = rt.clone();
        let tx = ui_tx.clone();
        let dir = data_dir.clone();
        let wifi_status = wifi_status.clone();
        settings_btn.connect_clicked(move |_| {
            settings_dialog(
                &window,
                node.clone(),
                rt.clone(),
                tx.clone(),
                dir.clone(),
                wifi_status.clone(),
            );
        });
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
                if tx.send(UiMessage::State(Box::new(snapshot))).await.is_err() {
                    break;
                }
                if rx.changed().await.is_err() {
                    break;
                }
            }
        });
    }

    // ----- Wi-Fi trust watcher: NetworkManager/firewalld -> GTK main loop ---
    {
        let dir = data_dir.clone();
        let tx = ui_tx.clone();
        rt.spawn(async move {
            loop {
                let dir = dir.clone();
                if let Ok(status) =
                    tokio::task::spawn_blocking(move || wifi_trust::snapshot(&dir)).await
                {
                    if tx.send(UiMessage::WifiTrust(status)).await.is_err() {
                        break;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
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
                    UiMessage::Banner(message) => ui.show_transient_banner(&message),
                    UiMessage::WifiTrust(status) => {
                        *ui.wifi_status.borrow_mut() = Some(status.clone());
                        ui.handle_wifi_trust(&status);
                    }
                    UiMessage::RefreshWifi => ui.refresh_wifi(),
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
    media: Arc<MediaHub>,
    ui_tx: Sender<UiMessage>,
    data_dir: PathBuf,
    window: adw::ApplicationWindow,
    root_stack: gtk::Stack,
    header_title: gtk::Label,
    back_btn: gtk::Button,
    pair_btn: gtk::Button,
    banner: adw::Banner,
    wifi_warning: gtk::Label,
    wifi_status: Rc<RefCell<Option<WifiTrustStatus>>>,
    shown_wifi_prompt: RefCell<Option<(String, String)>>,
    self_label: gtk::Label,
    paired_group: adw::PreferencesGroup,
    paired_empty: gtk::Label,
    nearby_group: adw::PreferencesGroup,
    nearby_empty: gtk::Label,
    paired_rows: RefCell<Vec<gtk::Widget>>,
    nearby_rows: RefCell<Vec<gtk::Widget>>,
    transfers_group: adw::PreferencesGroup,
    transfer_rows: RefCell<Vec<gtk::Widget>>,
    streams_group: adw::PreferencesGroup,
    stream_rows: RefCell<Vec<gtk::Widget>>,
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
    /// Active full-screen find alert window, if any.
    find_alert: RefCell<Option<gtk::Window>>,
    /// Highest find revision already shown.
    shown_find_revision: Cell<u64>,
    /// Lock prompt currently presented (peer id + timestamp key).
    shown_lock_prompt: RefCell<Option<(String, u64)>>,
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

    /// Re-read NetworkManager/firewalld state in the background.
    fn refresh_wifi(&self) {
        let dir = self.data_dir.clone();
        let tx = self.ui_tx.clone();
        self.rt.spawn(async move {
            if let Ok(status) =
                tokio::task::spawn_blocking(move || wifi_trust::snapshot(&dir)).await
            {
                let _ = tx.send(UiMessage::WifiTrust(status)).await;
            }
        });
    }

    fn handle_wifi_trust(&self, status: &WifiTrustStatus) {
        let warning = match (&status.wifi, status.answer, status.deps.ready()) {
            (Some(wifi), Some(TrustAnswer::No), _) => Some(format!(
                "Wi-Fi “{}” is marked untrusted. Phones may not be able to connect — \
                 change this in Settings.",
                wifi.ssid
            )),
            (Some(wifi), _, false) => Some(format!(
                "Wi-Fi firewall setup needs attention on “{}” — see Settings for manual \
                 instructions.",
                wifi.ssid
            )),
            _ => None,
        };
        match warning {
            Some(text) => {
                self.wifi_warning.set_text(&text);
                self.wifi_warning.set_visible(true);
            }
            None => self.wifi_warning.set_visible(false),
        }

        let Some(wifi) = &status.wifi else {
            return;
        };
        if status.answer.is_some() {
            return;
        }
        let key = (wifi.uuid.clone(), wifi.ssid.clone());
        if self.shown_wifi_prompt.borrow().as_ref() == Some(&key) {
            return;
        }
        *self.shown_wifi_prompt.borrow_mut() = Some(key);
        if status.deps.ready() {
            show_wifi_trust_prompt(
                &self.window,
                wifi.clone(),
                self.data_dir.clone(),
                self.rt.clone(),
                self.ui_tx.clone(),
            );
        } else {
            show_info_dialog(
                &self.window,
                "Wi-Fi trust needs manual setup",
                &status.manual_instructions,
            );
        }
    }

    // ----- state rendering -------------------------------------------------

    fn update_state(&self, state: &NodeState) {
        self.media.sync_state(state);
        self.render_devices(state);
        self.check_find_request(state);
        self.check_lock_prompt(state);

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

    fn check_find_request(&self, state: &NodeState) {
        let Some(find) = &state.find_request else {
            return;
        };
        if find.revision <= self.shown_find_revision.get() {
            return;
        }
        self.shown_find_revision.set(find.revision);
        if let Some(previous) = self.find_alert.borrow_mut().take() {
            previous.close();
        }
        let window = crate::find_alert::show(&self.window, &find.peer_name);
        *self.find_alert.borrow_mut() = Some(window);
    }

    fn check_lock_prompt(&self, state: &NodeState) {
        let Some(prompt) = &state.lock_prompt else {
            *self.shown_lock_prompt.borrow_mut() = None;
            return;
        };
        let key = (prompt.peer_id.clone(), prompt.requested_at);
        if self.shown_lock_prompt.borrow().as_ref() == Some(&key) {
            return;
        }
        *self.shown_lock_prompt.borrow_mut() = Some(key);
        let dialog = adw::AlertDialog::builder()
            .title("Remote lock request")
            .body(format!("{} wants to lock this device.", prompt.peer_name))
            .build();
        dialog.add_response("decline", "Decline");
        dialog.add_response("lock", "Lock");
        dialog.set_response_appearance("lock", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("lock"));
        dialog.set_close_response("decline");
        let node = self.node.clone();
        dialog.connect_response(None, move |_, response| {
            node.respond_lock_request(response == "lock");
        });
        dialog.present(Some(&self.window));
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
                let subtitle = device_subtitle(device);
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
                let permissions = gtk::Grid::new();
                permissions.set_row_spacing(ui_config::SPACING_TINY as u32);
                permissions.set_column_spacing(ui_config::PERMISSION_GRID_COLUMN_SPACING);
                permissions.set_valign(Align::Center);
                let entries = [
                    ("Clipboard", "Allow this device to send clipboard text to this one", PERM_CLIPBOARD),
                    ("Notify", "Allow notifications forwarded from this device", PERM_NOTIFY),
                    ("Lock", "Allow this device to lock this one remotely", PERM_LOCK),
                    ("Find", "Allow this device to ring/find this one", PERM_FIND),
                    ("Links", "Allow this device to open URLs on this one", PERM_URL),
                    ("Status", "Allow this device to share its battery/network status", PERM_STATUS),
                    ("Audio", "Allow this device to send audio casting to this one", PERM_AUDIO),
                    ("Screen", "Allow screen streams from this device", PERM_SCREEN),
                ];
                for (index, (label, tooltip, permission)) in entries.into_iter().enumerate() {
                    let toggle = permission_toggle(
                        label,
                        tooltip,
                        permission,
                        device.id.clone(),
                        device.permissions & permission != 0,
                        self.node.clone(),
                        self.rt.clone(),
                        self.ui_tx.clone(),
                    );
                    permissions.attach(
                        &toggle,
                        (index as i32) % ui_config::PERMISSION_COLUMNS,
                        (index as i32) / ui_config::PERMISSION_COLUMNS,
                        1,
                        1,
                    );
                }
                row.add_suffix(&permissions);
                row.add_suffix(&device_actions_menu(
                    self.window.clone(),
                    device.id.clone(),
                    self.node.clone(),
                    self.rt.clone(),
                    self.ui_tx.clone(),
                    self.media.clone(),
                ));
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

        self.render_streams(state);
    }

    fn render_streams(&self, state: &NodeState) {
        let mut rows = self.stream_rows.borrow_mut();
        for row in rows.drain(..) {
            self.streams_group.remove(&row);
        }
        self.streams_group.set_visible(!state.streams.is_empty());
        for stream in state.streams.iter().rev() {
            let row = adw::ActionRow::builder()
                .title(stream_title(stream))
                .subtitle(stream_subtitle(stream))
                .build();
            if matches!(stream.status, StreamStatus::Pending | StreamStatus::Active) {
                let stop = gtk::Button::with_label("Stop");
                stop.add_css_class("flat");
                stop.set_valign(Align::Center);
                let node = self.node.clone();
                let id = stream.id.clone();
                stop.connect_clicked(move |_| node.stop_stream(&id));
                row.add_suffix(&stop);
            }
            let widget: gtk::Widget = row.upcast();
            self.streams_group.add(&widget);
            rows.push(widget);
        }
    }

    /// Show an error that happened in a UI-triggered action, auto-hiding it.
    fn show_transient_error(&self, message: &str) {
        self.show_transient_banner(message);
    }

    fn show_transient_banner(&self, message: &str) {
        self.banner.set_title(message);
        self.banner.set_revealed(true);
        self.is_core_banner.set(false);
        // The core notice check should not immediately hide a local banner.
        let banner = self.banner.clone();
        let expected = message.to_string();
        glib::timeout_add_seconds_local_once(ui_config::ERROR_BANNER_TIMEOUT_SECS, move || {
            if banner.title().as_str() == expected {
                banner.set_revealed(false);
            }
        });
    }
}

fn stream_title(stream: &StreamView) -> String {
    match stream.kind {
        StreamKind::Audio => "Audio cast".to_string(),
        StreamKind::Video => "Screen cast".to_string(),
    }
}

fn stream_subtitle(stream: &StreamView) -> String {
    let peer = match stream.direction {
        StreamDirection::Send => format!("To {}", stream.peer_name),
        StreamDirection::Receive => format!("From {}", stream.peer_name),
    };
    let state = match stream.status {
        StreamStatus::Pending => "Pending",
        StreamStatus::Active => "Active",
        StreamStatus::Ended => "Ended",
        StreamStatus::Failed => "Failed",
    };
    let mut parts = vec![peer, state.to_string()];
    match stream.kind {
        StreamKind::Audio => {
            let mut format = Vec::new();
            if let Some(rate) = stream.sample_rate {
                format.push(format!("{} kHz", rate / 1000));
            }
            if let Some(channels) = stream.channels {
                format.push(if channels == 1 {
                    "mono".to_string()
                } else {
                    format!("{channels} ch")
                });
            }
            if !format.is_empty() {
                parts.push(format.join(" · "));
            }
        }
        StreamKind::Video => {
            if let (Some(width), Some(height)) = (stream.width, stream.height) {
                parts.push(format!("{width}×{height}"));
            }
        }
    }
    if let Some(error) = &stream.error {
        parts.push(error.clone());
    }
    parts.join(" · ")
}

/// Format a paired device subtitle with optional presence status.
fn device_subtitle(device: &mghub_core::state::DeviceView) -> String {
    let mut parts = Vec::new();
    match (&device.address, device.online) {
        (Some(addr), true) => parts.push(format!("Online · {addr}")),
        (Some(addr), false) => parts.push(format!("Offline · {addr}")),
        (None, true) => parts.push("Online".to_string()),
        (None, false) => parts.push("Offline".to_string()),
    }
    if let Some(status) = &device.status {
        let status_text = status_summary(status);
        if !status_text.is_empty() {
            parts.push(status_text);
        }
    }
    parts.join(" · ")
}

fn status_summary(status: &DeviceStatus) -> String {
    let mut parts = Vec::new();
    if let Some(percent) = status.battery_percent {
        let mut battery = format!("{percent}%");
        if status.charging {
            battery.push_str(" charging");
        }
        parts.push(battery);
    } else if status.charging {
        parts.push("charging".to_string());
    }
    if let Some(network) = &status.network {
        parts.push(network.clone());
    }
    parts.join(" · ")
}

/// Per-peer opt-in permission switch. The core persists the bit; rebuilding
/// the row on the next state snapshot reflects the new value.
fn permission_toggle(
    label_text: &str,
    tooltip: &str,
    permission: u32,
    device_id: String,
    enabled: bool,
    node: Arc<Node>,
    rt: tokio::runtime::Handle,
    ui_tx: Sender<UiMessage>,
) -> gtk::Box {
    let container = gtk::Box::new(Orientation::Horizontal, ui_config::SPACING_INLINE);
    container.set_valign(Align::Center);
    container.set_tooltip_text(Some(tooltip));
    let label = gtk::Label::new(Some(label_text));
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
            if let Err(error) = node.set_permission(&device_id, permission, state).await {
                let _ = ui_tx.send(UiMessage::Error(error.to_string())).await;
            }
        });
        glib::Propagation::Proceed
    });
    container.append(&toggle);
    container
}

/// Overflow menu with per-device actions: lock, ring, open URL and forget.
fn device_actions_menu(
    window: adw::ApplicationWindow,
    device_id: String,
    node: Arc<Node>,
    rt: tokio::runtime::Handle,
    ui_tx: Sender<UiMessage>,
    media: Arc<MediaHub>,
) -> gtk::MenuButton {
    let button = gtk::MenuButton::new();
    button.set_icon_name("open-menu-symbolic");
    button.set_valign(Align::Center);
    button.set_tooltip_text(Some("Device actions"));

    let popover = gtk::Popover::new();
    let menu = gtk::Box::new(Orientation::Vertical, ui_config::SPACING_SMALL);
    menu.set_margin_top(ui_config::MENU_MARGIN);
    menu.set_margin_bottom(ui_config::MENU_MARGIN);
    menu.set_margin_start(ui_config::MENU_MARGIN);
    menu.set_margin_end(ui_config::MENU_MARGIN);

    let lock = gtk::Button::with_label("Lock device");
    lock.add_css_class("flat");
    {
        let window = window.clone();
        let node = node.clone();
        let id = device_id.clone();
        let rt = rt.clone();
        let tx = ui_tx.clone();
        let popover = popover.clone();
        lock.connect_clicked(move |_| {
            popover.popdown();
            lock_dialog(&window, &id, node.clone(), rt.clone(), tx.clone());
        });
    }
    menu.append(&lock);

    let ring = gtk::Button::with_label("Ring device");
    ring.add_css_class("flat");
    {
        let node = node.clone();
        let id = device_id.clone();
        let rt = rt.clone();
        let tx = ui_tx.clone();
        let popover = popover.clone();
        ring.connect_clicked(move |_| {
            popover.popdown();
            let node = node.clone();
            let id = id.clone();
            let tx = tx.clone();
            rt.spawn(async move {
                if let Err(error) = node.send_find(&id).await {
                    let _ = tx.send(UiMessage::Error(error.to_string())).await;
                }
            });
        });
    }
    menu.append(&ring);

    let open_url = gtk::Button::with_label("Open URL…");
    open_url.add_css_class("flat");
    {
        let window = window.clone();
        let node = node.clone();
        let id = device_id.clone();
        let rt = rt.clone();
        let tx = ui_tx.clone();
        let popover = popover.clone();
        open_url.connect_clicked(move |_| {
            popover.popdown();
            open_url_dialog(&window, &id, node.clone(), rt.clone(), tx.clone());
        });
    }
    menu.append(&open_url);

    let cast = gtk::Button::with_label("Cast audio…");
    cast.add_css_class("flat");
    {
        let window = window.clone();
        let node = node.clone();
        let id = device_id.clone();
        let rt = rt.clone();
        let tx = ui_tx.clone();
        let media = media.clone();
        let popover = popover.clone();
        cast.connect_clicked(move |_| {
            popover.popdown();
            cast_audio_dialog(
                &window,
                &id,
                node.clone(),
                rt.clone(),
                tx.clone(),
                media.clone(),
            );
        });
    }
    menu.append(&cast);

    let forget = gtk::Button::with_label("Forget device");
    forget.add_css_class("flat");
    forget.add_css_class("destructive-action");
    {
        let node = node.clone();
        let id = device_id.clone();
        let popover = popover.clone();
        forget.connect_clicked(move |_| {
            popover.popdown();
            node.forget_device(&id);
        });
    }
    menu.append(&forget);

    popover.set_child(Some(&menu));
    button.set_popover(Some(&popover));
    button
}

/// Small URL entry dialog used by the device actions menu.
fn open_url_dialog(
    parent: &adw::ApplicationWindow,
    device_id: &str,
    node: Arc<Node>,
    rt: tokio::runtime::Handle,
    ui_tx: Sender<UiMessage>,
) {
    let dialog = gtk::Window::builder()
        .title("Open URL on device")
        .modal(true)
        .default_width(ui_config::URL_DIALOG_WIDTH)
        .build();
    dialog.set_transient_for(Some(parent));
    let content = gtk::Box::new(Orientation::Vertical, ui_config::SPACING);
    content.set_margin_top(ui_config::CONTENT_MARGIN);
    content.set_margin_bottom(ui_config::CONTENT_MARGIN);
    content.set_margin_start(ui_config::CONTENT_MARGIN);
    content.set_margin_end(ui_config::CONTENT_MARGIN);
    let entry = gtk::Entry::new();
    entry.set_placeholder_text(Some("https://example.com"));
    entry.set_activates_default(true);
    content.append(&entry);
    let buttons = gtk::Box::new(Orientation::Horizontal, ui_config::SPACING_ROW);
    buttons.set_halign(Align::End);
    let cancel = gtk::Button::with_label("Cancel");
    let open = gtk::Button::with_label("Open");
    open.add_css_class("suggested-action");
    buttons.append(&cancel);
    buttons.append(&open);
    content.append(&buttons);
    dialog.set_child(Some(&content));

    {
        let dialog = dialog.clone();
        cancel.connect_clicked(move |_| dialog.close());
    }
    {
        let dialog = dialog.clone();
        let id = device_id.to_string();
        let entry = entry.clone();
        open.connect_clicked(move |_| {
            let url = entry.text().trim().to_string();
            if url.is_empty() {
                return;
            }
            dialog.close();
            let node = node.clone();
            let id = id.clone();
            let tx = ui_tx.clone();
            rt.spawn(async move {
                if let Err(error) = node.send_url(&id, &url).await {
                    let _ = tx.send(UiMessage::Error(error.to_string())).await;
                }
            });
        });
    }
    dialog.present();
    entry.grab_focus();
}

/// Optional PIN prompt for remote lock.
fn lock_dialog(
    parent: &adw::ApplicationWindow,
    device_id: &str,
    node: Arc<Node>,
    rt: tokio::runtime::Handle,
    ui_tx: Sender<UiMessage>,
) {
    let dialog = gtk::Window::builder()
        .title("Lock device")
        .modal(true)
        .default_width(ui_config::PIN_DIALOG_WIDTH)
        .build();
    dialog.set_transient_for(Some(parent));
    let content = gtk::Box::new(Orientation::Vertical, ui_config::SPACING);
    content.set_margin_top(ui_config::CONTENT_MARGIN);
    content.set_margin_bottom(ui_config::CONTENT_MARGIN);
    content.set_margin_start(ui_config::CONTENT_MARGIN);
    content.set_margin_end(ui_config::CONTENT_MARGIN);
    let hint = gtk::Label::new(Some(
        "Enter the device PIN if one is set on the target device.",
    ));
    hint.set_wrap(true);
    hint.set_halign(Align::Start);
    hint.add_css_class("dim-label");
    content.append(&hint);
    let entry = gtk::Entry::new();
    entry.set_placeholder_text(Some("PIN (optional)"));
    entry.set_input_purpose(gtk::InputPurpose::Digits);
    entry.set_activates_default(true);
    content.append(&entry);
    let buttons = gtk::Box::new(Orientation::Horizontal, ui_config::SPACING_ROW);
    buttons.set_halign(Align::End);
    let cancel = gtk::Button::with_label("Cancel");
    let confirm = gtk::Button::with_label("Lock");
    confirm.add_css_class("suggested-action");
    buttons.append(&cancel);
    buttons.append(&confirm);
    content.append(&buttons);
    dialog.set_child(Some(&content));

    {
        let dialog = dialog.clone();
        cancel.connect_clicked(move |_| dialog.close());
    }
    {
        let dialog = dialog.clone();
        let id = device_id.to_string();
        let entry = entry.clone();
        confirm.connect_clicked(move |_| {
            let pin = entry.text().trim().to_string();
            dialog.close();
            let node = node.clone();
            let id = id.clone();
            let tx = ui_tx.clone();
            rt.spawn(async move {
                let pin = if pin.is_empty() { None } else { Some(pin.as_str()) };
                if let Err(error) = node.send_lock(&id, pin).await {
                    let _ = tx.send(UiMessage::Error(error.to_string())).await;
                }
            });
        });
    }
    dialog.present();
    entry.grab_focus();
}

/// Refresh the monitor-source dropdown model and keep its index-to-name map
/// in sync with the displayed labels.
fn populate_source_dropdown(
    combo: &gtk::DropDown,
    model: &gtk::StringList,
    source_names: &Rc<RefCell<Vec<String>>>,
    media: &MediaHub,
    start: &gtk::Button,
) {
    let sources = media.sources();
    let labels: Vec<&str> = if sources.is_empty() {
        vec!["No PulseAudio monitor sources found"]
    } else {
        sources.iter().map(|source| source.label.as_str()).collect()
    };
    model.splice(0, model.n_items(), &labels);
    *source_names.borrow_mut() = sources.into_iter().map(|source| source.name).collect();
    let has_sources = !source_names.borrow().is_empty();
    combo.set_selected(0);
    combo.set_sensitive(has_sources);
    start.set_sensitive(has_sources);
}

/// Choose a PulseAudio monitor source and start an outgoing audio cast.
fn cast_audio_dialog(
    parent: &adw::ApplicationWindow,
    device_id: &str,
    node: Arc<Node>,
    rt: tokio::runtime::Handle,
    ui_tx: Sender<UiMessage>,
    media: Arc<MediaHub>,
) {
    let dialog = gtk::Window::builder()
        .title("Cast audio")
        .modal(true)
        .default_width(ui_config::URL_DIALOG_WIDTH)
        .build();
    dialog.set_transient_for(Some(parent));
    let content = gtk::Box::new(Orientation::Vertical, ui_config::SPACING);
    content.set_margin_top(ui_config::CONTENT_MARGIN);
    content.set_margin_bottom(ui_config::CONTENT_MARGIN);
    content.set_margin_start(ui_config::CONTENT_MARGIN);
    content.set_margin_end(ui_config::CONTENT_MARGIN);

    let hint = gtk::Label::new(Some(
        "Pick the output monitor to capture. The other device receives this audio only after accepting.",
    ));
    hint.set_wrap(true);
    hint.set_halign(Align::Start);
    hint.add_css_class("dim-label");
    hint.add_css_class("caption");
    content.append(&hint);

    let model = gtk::StringList::new(&[]);
    let combo = gtk::DropDown::new(Some(model.clone()), None::<gtk::Expression>);
    let start = gtk::Button::with_label("Start casting");
    let refresh = gtk::Button::with_label("Refresh sources");
    let source_names: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));

    populate_source_dropdown(
        &combo,
        &model,
        &source_names,
        &media,
        &start,
    );
    content.append(&combo);

    let source_row = gtk::Box::new(Orientation::Horizontal, ui_config::SPACING_ROW);
    source_row.append(&refresh);
    content.append(&source_row);

    let buttons = gtk::Box::new(Orientation::Horizontal, ui_config::SPACING_ROW);
    buttons.set_halign(Align::End);
    let cancel = gtk::Button::with_label("Cancel");
    let begin = gtk::Button::with_label("Start");
    begin.add_css_class("suggested-action");
    buttons.append(&cancel);
    buttons.append(&begin);
    content.append(&buttons);
    dialog.set_child(Some(&content));

    {
        let dialog = dialog.clone();
        cancel.connect_clicked(move |_| dialog.close());
    }
    {
        let media = media.clone();
        let combo = combo.clone();
        let model = model.clone();
        let source_names = source_names.clone();
        let start = start.clone();
        refresh.connect_clicked(move |_| {
            let generation = media.sources_generation();
            media.refresh_sources();
            let media_poll = media.clone();
            let combo = combo.clone();
            let model = model.clone();
            let source_names = source_names.clone();
            let start = start.clone();
            glib::timeout_add_local(
                std::time::Duration::from_millis(ui_config::SOURCE_REFRESH_POLL_MS),
                move || {
                    if media_poll.sources_generation() == generation {
                        return glib::ControlFlow::Continue;
                    }
                    populate_source_dropdown(&combo, &model, &source_names, &media_poll, &start);
                    glib::ControlFlow::Break
                },
            );
        });
    }
    {
        let dialog = dialog.clone();
        let combo = combo.clone();
        let source_names = source_names.clone();
        let id = device_id.to_string();
        let target = id.clone();
        begin.connect_clicked(move |_| {
            let selected = combo.selected() as usize;
            let Some(source) = source_names.borrow().get(selected).cloned() else {
                return;
            };
            dialog.close();
            let node = node.clone();
            let media = media.clone();
            let tx = ui_tx.clone();
            let id = target.clone();
            rt.spawn(async move {
                match node
                    .start_stream(&id, StreamKind::Audio, None, None, None, None)
                    .await
                {
                    Ok(stream_id) => media.arm_audio_capture(
                        &stream_id,
                        &source,
                        stream_config::DEFAULT_AUDIO_CHANNELS,
                    ),
                    Err(error) => {
                        let _ = tx.send(UiMessage::Error(error.to_string())).await;
                    }
                }
            });
        });
    }
    dialog.present();
}

/// Ask whether the current Wi-Fi is trusted and apply the chosen answer.
fn show_wifi_trust_prompt(
    parent: &adw::ApplicationWindow,
    wifi: WifiInfo,
    data_dir: PathBuf,
    rt: tokio::runtime::Handle,
    ui_tx: Sender<UiMessage>,
) {
    let dialog = gtk::Window::builder()
        .title("Wi-Fi trust")
        .modal(true)
        .default_width(ui_config::SETTINGS_DIALOG_WIDTH)
        .build();
    dialog.set_transient_for(Some(parent));
    let content = gtk::Box::new(Orientation::Vertical, ui_config::SPACING);
    content.set_margin_top(ui_config::CONTENT_MARGIN);
    content.set_margin_bottom(ui_config::CONTENT_MARGIN);
    content.set_margin_start(ui_config::CONTENT_MARGIN);
    content.set_margin_end(ui_config::CONTENT_MARGIN);

    let title = gtk::Label::new(Some("Do you trust this network?"));
    title.add_css_class("title-2");
    title.set_halign(Align::Start);
    title.set_wrap(true);
    content.append(&title);

    let body_text = format!(
        "Connected to Wi-Fi “{}”.\n\n\
         Allow other mghub devices on this network to reach this laptop?\n\n\
         • Yes: create or use the mghub_home firewall zone, preserving the current zone's \
         allowed services and ports.\n\
         • A little: add temporary firewall rules for 1 hour, then remove them.\n\
         • No: leave the firewall unchanged; phones may not be able to connect.\n\n\
         Pairing and end-to-end encryption are unchanged either way.",
        wifi.ssid
    );
    let body = gtk::Label::new(Some(&body_text));
    body.set_wrap(true);
    body.set_halign(Align::Start);
    body.set_xalign(0.0);
    content.append(&body);

    let buttons = gtk::Box::new(Orientation::Vertical, ui_config::SPACING_ROW);
    for answer in [TrustAnswer::Yes, TrustAnswer::Little, TrustAnswer::No] {
        let button = gtk::Button::with_label(answer.label());
        if answer == TrustAnswer::Yes {
            button.add_css_class("suggested-action");
        }
        let dialog = dialog.clone();
        let wifi = wifi.clone();
        let data_dir = data_dir.clone();
        let rt = rt.clone();
        let tx = ui_tx.clone();
        button.connect_clicked(move |_| {
            dialog.close();
            spawn_apply_wifi_answer(data_dir.clone(), wifi.clone(), answer, rt.clone(), tx.clone());
        });
        buttons.append(&button);
    }
    content.append(&buttons);
    dialog.set_child(Some(&content));
    dialog.present();
}

fn spawn_apply_wifi_answer(
    data_dir: PathBuf,
    wifi: WifiInfo,
    answer: TrustAnswer,
    rt: tokio::runtime::Handle,
    ui_tx: Sender<UiMessage>,
) {
    rt.spawn(async move {
        let wifi = wifi.clone();
        let result = tokio::task::spawn_blocking(move || {
            wifi_trust::apply_answer(&data_dir, &wifi, answer)
        })
        .await
        .unwrap_or_else(|e| Err(format!("Wi-Fi trust task failed: {e}")));
        match result {
            Ok(message) => {
                let _ = ui_tx.send(UiMessage::Banner(message)).await;
            }
            Err(error) => {
                let _ = ui_tx.send(UiMessage::Error(error)).await;
            }
        }
        let _ = ui_tx.send(UiMessage::RefreshWifi).await;
    });
}

/// Show manual firewall instructions when automatic setup is unavailable.
fn show_info_dialog(parent: &adw::ApplicationWindow, title_text: &str, body_text: &str) {
    let dialog = gtk::Window::builder()
        .title(title_text)
        .modal(true)
        .default_width(ui_config::SETTINGS_DIALOG_WIDTH)
        .default_height(ui_config::SETTINGS_DIALOG_HEIGHT)
        .build();
    dialog.set_transient_for(Some(parent));
    let content = gtk::Box::new(Orientation::Vertical, ui_config::SPACING);
    content.set_margin_top(ui_config::CONTENT_MARGIN);
    content.set_margin_bottom(ui_config::CONTENT_MARGIN);
    content.set_margin_start(ui_config::CONTENT_MARGIN);
    content.set_margin_end(ui_config::CONTENT_MARGIN);

    let title = gtk::Label::new(Some(title_text));
    title.add_css_class("title-2");
    title.set_halign(Align::Start);
    title.set_wrap(true);
    content.append(&title);

    let body = gtk::Label::new(Some(body_text));
    body.set_wrap(true);
    body.set_selectable(true);
    body.set_halign(Align::Start);
    body.set_xalign(0.0);
    content.append(&body);

    let close = gtk::Button::with_label("Close");
    close.set_halign(Align::End);
    {
        let dialog = dialog.clone();
        close.connect_clicked(move |_| dialog.close());
    }
    content.append(&close);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_vexpand(true);
    scroll.set_child(Some(&content));
    dialog.set_child(Some(&scroll));
    dialog.present();
}

/// Rebuild the Wi-Fi trust portion of the Settings dialog.
fn populate_wifi_trust_section(
    container: &gtk::Box,
    current_wifi: Option<&WifiTrustStatus>,
    data_dir: &PathBuf,
    rt: &tokio::runtime::Handle,
    ui_tx: &Sender<UiMessage>,
) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
    let Some(status) = current_wifi else {
        let label = gtk::Label::new(Some("Checking the current Wi-Fi network…"));
        label.set_wrap(true);
        label.set_halign(Align::Start);
        label.add_css_class("dim-label");
        container.append(&label);
        return;
    };
    let mut summary = if let Some(wifi) = &status.wifi {
        format!(
            "Network: {} (zone {})\nCurrent answer: {}",
            wifi.ssid,
            wifi.zone.as_deref().unwrap_or("default"),
            status
                .answer
                .map(TrustAnswer::short_label)
                .unwrap_or("not answered")
        )
    } else if let Some(error) = &status.error {
        format!("Could not read the current Wi-Fi connection: {error}")
    } else {
        "Not connected to Wi-Fi.".to_string()
    };
    if !status.deps.ready() {
        let missing = status.deps.missing();
        if !missing.is_empty() {
            summary.push_str(&format!("\nUnavailable: {}", missing.join(", ")));
        }
    }
    let summary_label = gtk::Label::new(Some(&summary));
    summary_label.set_wrap(true);
    summary_label.set_halign(Align::Start);
    summary_label.set_xalign(0.0);
    summary_label.add_css_class("dim-label");
    summary_label.add_css_class("caption");
    container.append(&summary_label);

    if let Some(wifi) = status.wifi.clone() {
        let row = gtk::Box::new(Orientation::Horizontal, ui_config::SPACING_ROW);
        for answer in [TrustAnswer::Yes, TrustAnswer::Little, TrustAnswer::No] {
            let button = gtk::Button::with_label(answer.short_label());
            button.set_sensitive(status.deps.ready());
            if status.answer == Some(answer) {
                button.add_css_class("suggested-action");
            }
            let dir = data_dir.clone();
            let wifi = wifi.clone();
            let rt_handle = rt.clone();
            let tx = ui_tx.clone();
            button.connect_clicked(move |_| {
                spawn_apply_wifi_answer(
                    dir.clone(),
                    wifi.clone(),
                    answer,
                    rt_handle.clone(),
                    tx.clone(),
                );
            });
            row.append(&button);
        }
        container.append(&row);
    }

    if !status.deps.ready() {
        let manual_title = gtk::Label::new(Some("Manual setup"));
        manual_title.set_halign(Align::Start);
        manual_title.add_css_class("heading");
        container.append(&manual_title);
        let manual = gtk::Label::new(Some(&status.manual_instructions));
        manual.set_wrap(true);
        manual.set_selectable(true);
        manual.set_halign(Align::Start);
        manual.set_xalign(0.0);
        manual.add_css_class("dim-label");
        manual.add_css_class("caption");
        container.append(&manual);
    }
}

/// Local hub settings: lock confirmation/PIN and sender-side app filter.
fn settings_dialog(
    parent: &adw::ApplicationWindow,
    node: Arc<Node>,
    rt: tokio::runtime::Handle,
    ui_tx: Sender<UiMessage>,
    data_dir: PathBuf,
    wifi_status: Rc<RefCell<Option<WifiTrustStatus>>>,
) {
    let state = node.state();
    let dialog = gtk::Window::builder()
        .title("Hub settings")
        .modal(true)
        .default_width(ui_config::SETTINGS_DIALOG_WIDTH)
        .default_height(ui_config::SETTINGS_DIALOG_HEIGHT)
        .build();
    dialog.set_transient_for(Some(parent));
    let content = gtk::Box::new(Orientation::Vertical, ui_config::SPACING);
    content.set_margin_top(ui_config::CONTENT_MARGIN);
    content.set_margin_bottom(ui_config::CONTENT_MARGIN);
    content.set_margin_start(ui_config::CONTENT_MARGIN);
    content.set_margin_end(ui_config::CONTENT_MARGIN);

    let lock_title = gtk::Label::new(Some("Remote lock policy for this device"));
    lock_title.set_halign(Align::Start);
    lock_title.add_css_class("heading");
    content.append(&lock_title);

    let confirm = gtk::CheckButton::with_label("Ask before locking");
    confirm.set_active(state.lock_requires_confirmation);
    {
        let node = node.clone();
        let tx = ui_tx.clone();
        let rt_handle = rt.clone();
        confirm.connect_toggled(move |button| {
            let enabled = button.is_active();
            let node = node.clone();
            let tx = tx.clone();
            rt_handle.spawn(async move {
                if let Err(error) = node.set_lock_requires_confirmation(enabled).await {
                    let _ = tx.send(UiMessage::Error(error.to_string())).await;
                }
            });
        });
    }
    content.append(&confirm);

    let pin_hint = gtk::Label::new(Some(if state.has_lock_pin {
        "A lock PIN is set on this device."
    } else {
        "No lock PIN is set (any paired device with Lock permission can lock this device)."
    }));
    pin_hint.set_wrap(true);
    pin_hint.set_halign(Align::Start);
    pin_hint.add_css_class("dim-label");
    pin_hint.add_css_class("caption");
    content.append(&pin_hint);

    let pin_row = gtk::Box::new(Orientation::Horizontal, ui_config::SPACING_ROW);
    let pin_entry = gtk::Entry::new();
    pin_entry.set_placeholder_text(Some("Lock PIN"));
    pin_entry.set_hexpand(true);
    let pin_set = gtk::Button::with_label("Set");
    let pin_clear = gtk::Button::with_label("Clear");
    pin_row.append(&pin_entry);
    pin_row.append(&pin_set);
    pin_row.append(&pin_clear);
    content.append(&pin_row);
    {
        let node = node.clone();
        let tx = ui_tx.clone();
        let entry = pin_entry.clone();
        let rt_handle = rt.clone();
        pin_set.connect_clicked(move |_| {
            let pin = entry.text().trim().to_string();
            if pin.is_empty() {
                return;
            }
            let node = node.clone();
            let tx = tx.clone();
            rt_handle.spawn(async move {
                if let Err(error) = node.set_lock_pin(Some(&pin)).await {
                    let _ = tx.send(UiMessage::Error(error.to_string())).await;
                }
            });
        });
    }
    {
        let node = node.clone();
        let tx = ui_tx.clone();
        let rt_handle = rt.clone();
        pin_clear.connect_clicked(move |_| {
            let node = node.clone();
            let tx = tx.clone();
            rt_handle.spawn(async move {
                if let Err(error) = node.set_lock_pin(None).await {
                    let _ = tx.send(UiMessage::Error(error.to_string())).await;
                }
            });
        });
    }

    let sep = gtk::Separator::new(Orientation::Horizontal);
    content.append(&sep);

    let filter_title = gtk::Label::new(Some("Blocked notification apps (sender-side filter)"));
    filter_title.set_halign(Align::Start);
    filter_title.add_css_class("heading");
    content.append(&filter_title);

    let blocked_text = if state.blocked_notification_apps.is_empty() {
        "No apps blocked.".to_string()
    } else {
        state.blocked_notification_apps.join(", ")
    };
    let blocked_label = gtk::Label::new(Some(&blocked_text));
    blocked_label.set_wrap(true);
    blocked_label.set_halign(Align::Start);
    blocked_label.add_css_class("dim-label");
    blocked_label.add_css_class("caption");
    content.append(&blocked_label);

    let app_row = gtk::Box::new(Orientation::Horizontal, ui_config::SPACING_ROW);
    let app_entry = gtk::Entry::new();
    app_entry.set_placeholder_text(Some("App package / id"));
    app_entry.set_hexpand(true);
    let block_btn = gtk::Button::with_label("Block");
    let unblock_btn = gtk::Button::with_label("Unblock");
    app_row.append(&app_entry);
    app_row.append(&block_btn);
    app_row.append(&unblock_btn);
    content.append(&app_row);
    for (button, blocked) in [(&block_btn, true), (&unblock_btn, false)] {
        let node = node.clone();
        let tx = ui_tx.clone();
        let entry = app_entry.clone();
        let rt_handle = rt.clone();
        button.connect_clicked(move |_| {
            let app = entry.text().trim().to_string();
            if app.is_empty() {
                return;
            }
            let node = node.clone();
            let tx = tx.clone();
            rt_handle.spawn(async move {
                if let Err(error) = node.set_notification_app_blocked(&app, blocked).await {
                    let _ = tx.send(UiMessage::Error(error.to_string())).await;
                }
            });
        });
    }

    let wifi_sep = gtk::Separator::new(Orientation::Horizontal);
    content.append(&wifi_sep);

    let wifi_title = gtk::Label::new(Some("Wi-Fi trust"));
    wifi_title.set_halign(Align::Start);
    wifi_title.add_css_class("heading");
    content.append(&wifi_title);

    let wifi_section = gtk::Box::new(Orientation::Vertical, ui_config::SPACING_ROW);
    content.append(&wifi_section);
    let last_wifi_status: Rc<RefCell<Option<WifiTrustStatus>>> = Rc::new(RefCell::new(None));
    populate_wifi_trust_section(
        &wifi_section,
        wifi_status.borrow().as_ref(),
        &data_dir,
        &rt,
        &ui_tx,
    );
    {
        let wifi_section = wifi_section.clone();
        let wifi_status = wifi_status.clone();
        let last_wifi_status = last_wifi_status.clone();
        let data_dir = data_dir.clone();
        let rt = rt.clone();
        let ui_tx = ui_tx.clone();
        glib::timeout_add_local(std::time::Duration::from_millis(250), move || {
            if wifi_section.parent().is_none() {
                return glib::ControlFlow::Break;
            }
            let current = wifi_status.borrow().clone();
            if *last_wifi_status.borrow() != current {
                populate_wifi_trust_section(
                    &wifi_section,
                    current.as_ref(),
                    &data_dir,
                    &rt,
                    &ui_tx,
                );
                *last_wifi_status.borrow_mut() = current;
            }
            glib::ControlFlow::Continue
        });
    }

    let close = gtk::Button::with_label("Done");
    close.set_halign(Align::End);
    {
        let dialog = dialog.clone();
        close.connect_clicked(move |_| dialog.close());
    }
    content.append(&close);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_child(Some(&content));
    dialog.set_child(Some(&scroll));
    dialog.present();
}

// ---------------------------------------------------------------------------
// Layout helpers
// ---------------------------------------------------------------------------

/// Column for a pairing subpage: centred, fixed comfortable width.
fn page_column() -> gtk::Box {
    let column = gtk::Box::new(Orientation::Vertical, ui_config::SPACING_XLARGE);
    column.set_valign(Align::Center);
    column.set_halign(Align::Center);
    column.set_width_request(ui_config::PAGE_WIDTH);
    column
}

/// Outer padded container that vertically centres a page column.
fn page_outer(column: &gtk::Box) -> gtk::Box {
    let outer = gtk::Box::new(Orientation::Vertical, 0);
    outer.set_vexpand(true);
    outer.set_valign(Align::Fill);
    outer.set_margin_top(ui_config::PAGE_MARGIN);
    outer.set_margin_bottom(ui_config::PAGE_MARGIN);
    outer.set_margin_start(ui_config::PAGE_MARGIN);
    outer.set_margin_end(ui_config::PAGE_MARGIN);
    outer.append(column);
    outer
}

/// Load application styles: console typography, dark palette and pairing code
/// emphasis.
fn install_css() {
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    let provider = gtk::CssProvider::new();
    provider.load_from_string(&format!(
        r#"
        @define-color window_bg_color #0d1117;
        @define-color window_fg_color #e6edf3;
        @define-color view_bg_color #0d1117;
        @define-color view_fg_color #e6edf3;
        @define-color headerbar_bg_color #0d1117;
        @define-color headerbar_fg_color #e6edf3;
        @define-color headerbar_border_color #21262d;
        @define-color headerbar_backdrop_color #0d1117;
        @define-color card_bg_color #161b22;
        @define-color card_fg_color #e6edf3;
        @define-color popover_bg_color #161b22;
        @define-color popover_fg_color #e6edf3;
        @define-color dialog_bg_color #161b22;
        @define-color dialog_fg_color #e6edf3;
        @define-color sidebar_bg_color #0d1117;
        @define-color sidebar_fg_color #e6edf3;
        @define-color accent_bg_color #1f6feb;
        @define-color accent_fg_color #ffffff;
        @define-color accent_color #58a6ff;
        @define-color warning_color #d29922;
        @define-color error_color #f85149;
        @define-color success_color #3fb950;

        window, popover, tooltip, window * {{
            font-family: "Fira Code", "FiraCode Nerd Font Mono", "JetBrains Mono",
                "DejaVu Sans Mono", monospace;
        }}
        window {{
            background-color: #0d1117;
            color: #e6edf3;
        }}
        headerbar {{
            background-color: #0d1117;
            border-bottom: 1px solid #21262d;
            box-shadow: none;
        }}
        headerbar .title {{
            color: #e6edf3;
            font-weight: 700;
        }}
        .dim-label {{
            color: #8b949e;
        }}
        .warning {{
            color: #d29922;
        }}
        .pair-code {{
            font-family: monospace;
            font-size: {font_size}px;
            font-weight: {font_weight};
            letter-spacing: {letter_spacing}px;
            padding-left: {padding_left}px;
            color: #58a6ff;
        }}
        .find-alert {{
            background-color: {background};
            color: {foreground};
        }}
        "#,
        font_size = ui_config::PAIR_CODE_FONT_PX,
        font_weight = ui_config::PAIR_CODE_FONT_WEIGHT,
        letter_spacing = ui_config::PAIR_CODE_LETTER_SPACING_PX,
        padding_left = ui_config::PAIR_CODE_PADDING_LEFT_PX,
        background = ui_config::FIND_ALERT_BACKGROUND,
        foreground = ui_config::FIND_ALERT_FOREGROUND,
    ));
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

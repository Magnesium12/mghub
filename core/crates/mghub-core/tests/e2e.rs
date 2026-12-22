//! End-to-end tests over real TLS connections on loopback (mDNS disabled).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use mghub_core::state::{
    DeviceStatus, PairingUi, StreamDirection, StreamKind, StreamStatus, TransferDirection,
    TransferStatus,
};
use mghub_core::config::engine as engine_cfg;
use mghub_core::identity::DeviceIdentity;
use mghub_core::protocol::{
    read_message, write_message, Hello, Message, PROTOCOL_VERSION,
};
use mghub_core::streaming::{
    AudioCodecParams, MediaFrame, MediaListener, OPUS_SAMPLE_RATE, OPUS_SAMPLES_PER_FRAME,
};
use mghub_core::trust::{PERM_AUDIO, PERM_CLIPBOARD, PERM_LOCK, PERM_NOTIFY};
use mghub_core::{Node, NodeConfig, NodeState};
use tokio::sync::watch;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "mghub-e2e-{tag}-{}-{}",
        std::process::id(),
        mghub_core::util::random_device_id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn init_tracing() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .with_test_writer()
            .try_init();
    });
}

async fn start_node(dir: &std::path::Path, name: &str) -> Node {
    init_tracing();
    let mut config = NodeConfig::new(dir, name);
    config.enable_mdns = false;
    Node::start(config).await.unwrap()
}

/// Wait (up to 5 s) until `predicate` holds for a published state snapshot.
async fn wait_until<F>(rx: &mut watch::Receiver<NodeState>, what: &str, predicate: F) -> NodeState
where
    F: Fn(&NodeState) -> bool,
{
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snapshot = rx.borrow_and_update().clone();
            if predicate(&snapshot) {
                return snapshot;
            }
            if rx.changed().await.is_err() {
                panic!("node stopped while waiting for {what}");
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

#[tokio::test]
async fn unknown_inbound_connection_is_closed_early_without_pairing_session() {
    let dir = temp_dir("early-reject");
    let host = start_node(&dir, "Host").await;
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], host.state().listen_port));

    // A stranger can finish the TLS handshake (the verifier accepts any key),
    // but with no pairing session active the host must drop it immediately
    // after checking the peer pin, without waiting for a first frame.
    let stranger = mghub_core::identity::DeviceIdentity::generate("Stranger").unwrap();
    let client_config = stranger.client_config().unwrap();
    let mut conn = tokio::time::timeout(
        Duration::from_secs(2),
        mghub_core::transport::connect(&client_config, addr),
    )
    .await
    .expect("TLS connect timed out")
    .expect("TLS handshake failed");

    let read = tokio::time::timeout(
        Duration::from_secs(2),
        mghub_core::protocol::read_message(&mut conn),
    )
    .await;
    match read {
        Ok(Err(_)) => {}
        Err(_) => panic!("host did not close unknown connection promptly"),
        Ok(Ok(message)) => panic!("unexpected message from host: {message:?}"),
    }

    host.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn control_connection_closes_after_inbound_rate_limit_exceeded() {
    let pair = pair_nodes("rate-limit").await;
    let host_addr = std::net::SocketAddr::from(([127, 0, 0, 1], pair.host.state().listen_port));
    let identity = DeviceIdentity::load_or_create(&pair.dir_b, "Joiner").unwrap();
    let client_config = identity.client_config().unwrap();
    let mut conn = tokio::time::timeout(
        Duration::from_secs(2),
        mghub_core::transport::connect(&client_config, host_addr),
    )
    .await
    .expect("TLS connect timed out")
    .expect("TLS handshake failed");

    write_message(
        &mut conn,
        &Message::Hello(Hello {
            device_id: identity.device_id.clone(),
            name: identity.name.clone(),
            proto: PROTOCOL_VERSION,
            listen_port: pair.joiner.state().listen_port,
            capabilities: 0,
        }),
    )
    .await
    .unwrap();

    // Send more frames than one connection is allowed per window. Writes may
    // fail once the host closes mid-flood; either way the connection must end.
    for seq in 0..engine_cfg::MAX_CONNECTION_MESSAGES_PER_WINDOW as u64 + 5 {
        if write_message(&mut conn, &Message::Ping(seq)).await.is_err() {
            break;
        }
    }

    let closed = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if read_message(&mut conn).await.is_err() {
                break;
            }
        }
    })
    .await;
    assert!(
        closed.is_ok(),
        "host did not close a connection that exceeded the inbound frame limit"
    );
    shutdown_pair(pair).await;
}

#[tokio::test]
async fn manual_pairing_with_code_confirmation() {
    let dir_a = temp_dir("manual-a");
    let dir_b = temp_dir("manual-b");
    let host = start_node(&dir_a, "Host").await;
    let joiner = start_node(&dir_b, "Joiner").await;
    let mut host_rx = host.subscribe();
    let mut joiner_rx = joiner.subscribe();

    host.begin_pairing().await.unwrap();
    let port = host.state().listen_port;
    joiner
        .pair_manual(&format!("127.0.0.1:{port}"))
        .await
        .unwrap();

    // Host is asked to accept, showing the same 6-digit code as the joiner.
    let host_state = wait_until(&mut host_rx, "incoming request", |s| {
        matches!(s.pairing, Some(PairingUi::Incoming { .. }))
    })
    .await;
    let joiner_state = wait_until(&mut joiner_rx, "challenge", |s| {
        matches!(s.pairing, Some(PairingUi::Joining { .. }))
    })
    .await;
    let (host_code, joiner_code, can_confirm) = match (&host_state.pairing, &joiner_state.pairing) {
        (
            Some(PairingUi::Incoming { code: hc, .. }),
            Some(PairingUi::Joining { code: jc, can_confirm, .. }),
        ) => (hc.clone(), jc.clone(), *can_confirm),
        _ => unreachable!(),
    };
    assert_eq!(host_code.len(), 6);
    assert_eq!(host_code, joiner_code);
    assert!(can_confirm, "manual joins must be confirmed by the user");

    // Both users accept.
    host.confirm_pairing(true);
    joiner.confirm_pairing(true);

    let host_state = wait_until(&mut host_rx, "host sees joiner online", |s| {
        s.devices.len() == 1 && s.devices[0].online
    })
    .await;
    let joiner_state = wait_until(&mut joiner_rx, "joiner sees host online", |s| {
        s.devices.len() == 1 && s.devices[0].online
    })
    .await;

    assert!(host_state.pairing.is_none());
    assert_eq!(host_state.devices[0].name, "Joiner");
    assert_eq!(joiner_state.devices[0].name, "Host");
    assert_eq!(host_state.devices[0].pin, joiner_state.self_pin);
    assert_eq!(joiner_state.devices[0].pin, host_state.self_pin);

    host.shutdown().await;
    joiner.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

#[tokio::test]
async fn qr_payload_pairing_verifies_pin_and_auto_confirms_joiner() {
    let dir_a = temp_dir("qr-a");
    let dir_b = temp_dir("qr-b");
    let host = start_node(&dir_a, "Host").await;
    let joiner = start_node(&dir_b, "Joiner").await;
    let mut host_rx = host.subscribe();
    let mut joiner_rx = joiner.subscribe();

    let payload = host.begin_pairing().await.unwrap();
    assert!(payload.starts_with("mghub://pair?"));
    joiner.pair_with_payload(&payload).await.unwrap();

    let host_state = wait_until(&mut host_rx, "incoming request", |s| {
        matches!(s.pairing, Some(PairingUi::Incoming { .. }))
    })
    .await;
    // The joiner already confirmed (the QR pins the host key) and waits for us.
    wait_until(&mut joiner_rx, "joiner waiting", |s| {
        matches!(s.pairing, Some(PairingUi::Joining { can_confirm: false, .. }))
    })
    .await;

    let host_code = match &host_state.pairing {
        Some(PairingUi::Incoming { code, .. }) => code.clone(),
        _ => unreachable!(),
    };
    let joiner_code = match &joiner.state().pairing {
        Some(PairingUi::Joining { code, .. }) => code.clone(),
        _ => unreachable!(),
    };
    assert_eq!(host_code, joiner_code);

    host.confirm_pairing(true);

    let st = wait_until(&mut host_rx, "host online", |s| {
        s.devices.len() == 1 && s.devices[0].online
    })
    .await;
    wait_until(&mut joiner_rx, "joiner online", |s| {
        s.devices.len() == 1 && s.devices[0].online
    })
    .await;
    assert_eq!(st.devices[0].name, "Joiner");

    host.shutdown().await;
    joiner.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

#[tokio::test]
async fn failed_qr_dial_surfaces_notice() {
    let dir = temp_dir("dial-fail");
    let joiner = start_node(&dir, "Joiner").await;
    let mut joiner_rx = joiner.subscribe();

    // Grab a free loopback port and close it so the dial is refused.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);

    let payload = mghub_core::pairing::PairingPayload {
        device_id: "a".repeat(32),
        pin: mghub_core::util::b64_encode(&[7u8; 32]),
        nonce: mghub_core::pairing::new_nonce(),
        host: Some("127.0.0.1".into()),
        port,
        name: "Host".into(),
    };
    joiner.pair_with_payload(&payload.to_uri()).await.unwrap();

    let state = wait_until(&mut joiner_rx, "dial failure notice", |s| {
        s.notice
            .as_deref()
            .is_some_and(|notice| notice.contains("Could not connect"))
    })
    .await;
    let notice = state.notice.unwrap();
    assert!(notice.contains(&port.to_string()), "notice was: {notice}");

    joiner.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn sends_file_between_paired_nodes() {
    let dir_a = temp_dir("file-a");
    let dir_b = temp_dir("file-b");
    let host = start_node(&dir_a, "Host").await;
    let joiner = start_node(&dir_b, "Joiner").await;
    let mut host_rx = host.subscribe();
    let mut joiner_rx = joiner.subscribe();

    // Pair quickly through the QR flow (joiner auto-confirms, host accepts).
    let payload = host.begin_pairing().await.unwrap();
    joiner.pair_with_payload(&payload).await.unwrap();
    wait_until(&mut host_rx, "incoming request", |s| {
        matches!(s.pairing, Some(PairingUi::Incoming { .. }))
    })
    .await;
    host.confirm_pairing(true);
    let host_state = wait_until(&mut host_rx, "host sees joiner online", |s| {
        s.devices.len() == 1 && s.devices[0].online
    })
    .await;
    wait_until(&mut joiner_rx, "joiner sees host online", |s| {
        s.devices.len() == 1 && s.devices[0].online
    })
    .await;

    // Host sends a small file; joiner sees the offer, accepts into a folder.
    let content = b"hello over mghub file transfer\n".repeat(200);
    let source = dir_a.join("notes.txt");
    std::fs::write(&source, &content).unwrap();
    let peer_id = host_state.devices[0].id.clone();
    let transfer_id = host.send_file(&peer_id, &source).await.unwrap();

    wait_until(&mut joiner_rx, "incoming file offer", |s| {
        s.transfers.iter().any(|t| {
            t.id == transfer_id
                && t.direction == TransferDirection::Receive
                && t.status == TransferStatus::Pending
                && t.file_name == "notes.txt"
        })
    })
    .await;

    let save_dir = dir_b.join("downloads");
    joiner
        .respond_transfer(&transfer_id, true, Some(save_dir.clone()))
        .await
        .unwrap();

    let host_done = wait_until(&mut host_rx, "host transfer complete", |s| {
        s.transfers
            .iter()
            .any(|t| t.id == transfer_id && t.status == TransferStatus::Completed)
    })
    .await;
    let joiner_done = wait_until(&mut joiner_rx, "joiner transfer complete", |s| {
        s.transfers
            .iter()
            .any(|t| t.id == transfer_id && t.status == TransferStatus::Completed)
    })
    .await;

    let expected_hash = mghub_core::transfer::sha256_hex(&content);
    let host_transfer = host_done
        .transfers
        .iter()
        .find(|t| t.id == transfer_id)
        .unwrap();
    let joiner_transfer = joiner_done
        .transfers
        .iter()
        .find(|t| t.id == transfer_id)
        .unwrap();
    assert_eq!(host_transfer.sha256.as_deref(), Some(expected_hash.as_str()));
    assert_eq!(
        joiner_transfer.sha256.as_deref(),
        Some(expected_hash.as_str())
    );
    assert_eq!(joiner_transfer.bytes_transferred, content.len() as u64);
    assert_eq!(std::fs::read(save_dir.join("notes.txt")).unwrap(), content);
    // No partial file left behind.
    assert!(!save_dir.join(format!(".mghub-{transfer_id}.part")).exists());

    host.shutdown().await;
    joiner.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

#[tokio::test]
async fn syncs_clipboard_only_after_peer_opts_in() {
    let dir_a = temp_dir("clip-a");
    let dir_b = temp_dir("clip-b");
    let host = start_node(&dir_a, "Host").await;
    let joiner = start_node(&dir_b, "Joiner").await;
    let mut host_rx = host.subscribe();
    let mut joiner_rx = joiner.subscribe();

    // Pair through the QR flow.
    let payload = host.begin_pairing().await.unwrap();
    joiner.pair_with_payload(&payload).await.unwrap();
    wait_until(&mut host_rx, "incoming request", |s| {
        matches!(s.pairing, Some(PairingUi::Incoming { .. }))
    })
    .await;
    host.confirm_pairing(true);
    let host_state = wait_until(&mut host_rx, "host sees joiner online", |s| {
        s.devices.len() == 1 && s.devices[0].online
    })
    .await;
    let joiner_state = wait_until(&mut joiner_rx, "joiner sees host online", |s| {
        s.devices.len() == 1 && s.devices[0].online
    })
    .await;
    let _joiner_id = host_state.devices[0].id.clone();
    let host_id = joiner_state.devices[0].id.clone();

    // Clipboard is opted in per peer and defaults off: the first update is
    // ignored by the receiver.
    assert_eq!(host.send_clipboard("first").await.unwrap(), 1);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(joiner.state().clipboard.is_none());

    // Opt in on the receiver, then the next update is accepted and published.
    joiner
        .set_clipboard_enabled(&host_id, true)
        .await
        .unwrap();
    wait_until(&mut joiner_rx, "clipboard permission saved", |s| {
        s.devices
            .iter()
            .any(|d| d.id == host_id && d.permissions & PERM_CLIPBOARD != 0)
    })
    .await;
    // A second permission change is idempotent.
    joiner
        .set_clipboard_enabled(&host_id, true)
        .await
        .unwrap();
    assert_eq!(host.send_clipboard("hello from host").await.unwrap(), 1);

    let state = wait_until(&mut joiner_rx, "clipboard update", |s| {
        s.clipboard
            .as_ref()
            .is_some_and(|c| c.text == "hello from host" && c.revision == 1)
    })
    .await;
    let clipboard = state.clipboard.unwrap();
    assert_eq!(clipboard.peer_id, host_id);
    assert_eq!(clipboard.peer_name, "Host");

    // The 64 KiB cap is enforced before anything reaches the wire.
    let oversized = "x".repeat(mghub_core::clipboard::MAX_CLIPBOARD_BYTES + 1);
    assert!(host.send_clipboard(&oversized).await.is_err());

    // The reverse direction remains off until the host also opts in.
    assert_eq!(joiner.send_clipboard("reply").await.unwrap(), 1);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(host.state().clipboard.is_none());

    host.shutdown().await;
    joiner.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}

#[tokio::test]
async fn rejected_pairing_leaves_no_trust() {
    let dir_a = temp_dir("reject-a");
    let dir_b = temp_dir("reject-b");
    let host = start_node(&dir_a, "Host").await;
    let joiner = start_node(&dir_b, "Joiner").await;
    let mut host_rx = host.subscribe();
    let mut joiner_rx = joiner.subscribe();

    host.begin_pairing().await.unwrap();
    let port = host.state().listen_port;
    joiner
        .pair_manual(&format!("127.0.0.1:{port}"))
        .await
        .unwrap();
    wait_until(&mut host_rx, "incoming request", |s| {
        matches!(s.pairing, Some(PairingUi::Incoming { .. }))
    })
    .await;
    wait_until(&mut joiner_rx, "challenge", |s| {
        matches!(s.pairing, Some(PairingUi::Joining { .. }))
    })
    .await;

    host.confirm_pairing(false);
    wait_until(&mut joiner_rx, "pairing cleared", |s| {
        s.pairing.is_none()
    })
    .await;
    assert!(joiner.state().devices.is_empty());
    assert!(host.state().devices.is_empty());

    host.shutdown().await;
    joiner.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
}


struct PairedNodes {
    dir_a: std::path::PathBuf,
    dir_b: std::path::PathBuf,
    host: Node,
    joiner: Node,
    joiner_rx: watch::Receiver<NodeState>,
    /// Joiner's device id as seen by the host.
    joiner_id: String,
    /// Host's device id as seen by the joiner.
    host_id: String,
}

async fn pair_nodes(tag: &str) -> PairedNodes {
    let dir_a = temp_dir(&format!("{tag}-a"));
    let dir_b = temp_dir(&format!("{tag}-b"));
    let host = start_node(&dir_a, "Host").await;
    let joiner = start_node(&dir_b, "Joiner").await;
    let mut host_rx = host.subscribe();
    let mut joiner_rx = joiner.subscribe();

    let payload = host.begin_pairing().await.unwrap();
    joiner.pair_with_payload(&payload).await.unwrap();
    wait_until(&mut host_rx, "incoming request", |s| {
        matches!(s.pairing, Some(PairingUi::Incoming { .. }))
    })
    .await;
    host.confirm_pairing(true);
    let host_state = wait_until(&mut host_rx, "host sees joiner online", |s| {
        s.devices.len() == 1 && s.devices[0].online
    })
    .await;
    let joiner_state = wait_until(&mut joiner_rx, "joiner sees host online", |s| {
        s.devices.len() == 1 && s.devices[0].online
    })
    .await;
    PairedNodes {
        dir_a,
        dir_b,
        host,
        joiner,
        joiner_rx,
        joiner_id: host_state.devices[0].id.clone(),
        host_id: joiner_state.devices[0].id.clone(),
    }
}

async fn shutdown_pair(pair: PairedNodes) {
    pair.host.shutdown().await;
    pair.joiner.shutdown().await;
    let _ = std::fs::remove_dir_all(&pair.dir_a);
    let _ = std::fs::remove_dir_all(&pair.dir_b);
}

#[tokio::test]
async fn forwards_notifications_with_app_filter_and_permission() {
    let mut pair = pair_nodes("notify").await;

    assert_eq!(
        pair.host
            .send_notification("com.example.chat", "Chat", "Alice", "Hello")
            .await
            .unwrap(),
        1
    );
    let state = wait_until(&mut pair.joiner_rx, "forwarded notification", |s| {
        s.notification
            .as_ref()
            .is_some_and(|n| n.revision == 1 && n.title == "Alice" && n.body == "Hello")
    })
    .await;
    let note = state.notification.unwrap();
    assert_eq!(note.app, "com.example.chat");
    assert_eq!(note.app_name, "Chat");
    assert_eq!(note.peer_name, "Host");

    // Sender-side per-app filter suppresses the send before it reaches a peer.
    pair.host
        .set_notification_app_blocked("com.example.chat", true)
        .await
        .unwrap();
    assert_eq!(
        pair.host
            .send_notification("com.example.chat", "Chat", "Alice", "Filtered")
            .await
            .unwrap(),
        0
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(pair.joiner.state().notification.unwrap().revision, 1);
    pair.host
        .set_notification_app_blocked("com.example.chat", false)
        .await
        .unwrap();

    // Receiver permission is enforced live: revoke, send, re-enable.
    pair.joiner
        .set_permission(&pair.host_id, PERM_NOTIFY, false)
        .await
        .unwrap();
    wait_until(&mut pair.joiner_rx, "notify permission revoked", |s| {
        s.devices
            .iter()
            .any(|d| d.id == pair.host_id && d.permissions & PERM_NOTIFY == 0)
    })
    .await;
    assert_eq!(
        pair.host
            .send_notification("com.example.chat", "Chat", "Alice", "Ignored")
            .await
            .unwrap(),
        1
    );
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(pair.joiner.state().notification.unwrap().revision, 1);
    pair.joiner
        .set_permission(&pair.host_id, PERM_NOTIFY, true)
        .await
        .unwrap();
    assert_eq!(
        pair.host
            .send_notification("com.example.chat", "Chat", "Alice", "Again")
            .await
            .unwrap(),
        1
    );
    wait_until(&mut pair.joiner_rx, "second notification", |s| {
        s.notification
            .as_ref()
            .is_some_and(|n| n.revision == 2 && n.body == "Again")
    })
    .await;

    // Oversized payloads are rejected before reaching the wire.
    assert!(pair
        .host
        .send_notification(
            "com.example.chat",
            "Chat",
            "Alice",
            &"x".repeat(mghub_core::notification::MAX_BODY_BYTES + 1)
        )
        .await
        .is_err());

    shutdown_pair(pair).await;
}

#[tokio::test]
async fn handles_status_lock_find_and_open_url_actions() {
    let mut pair = pair_nodes("actions").await;

    // Presence status is broadcast and reflected on the peer's device row.
    let status = DeviceStatus {
        battery_percent: Some(77),
        charging: true,
        network: Some("wifi".into()),
    };
    pair.host.set_local_status(Some(status.clone())).await.unwrap();
    wait_until(&mut pair.joiner_rx, "peer status", |s| {
        s.devices
            .iter()
            .any(|d| d.id == pair.host_id && d.status.as_ref() == Some(&status))
    })
    .await;
    assert_eq!(pair.host.state().self_status, Some(status));

    // Open URL validation and delivery.
    pair.host
        .send_url(&pair.joiner_id, "https://example.com/path?q=1")
        .await
        .unwrap();
    let state = wait_until(&mut pair.joiner_rx, "open url", |s| {
        s.open_url
            .as_ref()
            .is_some_and(|u| u.url == "https://example.com/path?q=1" && u.revision == 1)
    })
    .await;
    assert_eq!(state.open_url.unwrap().peer_name, "Host");
    assert!(pair
        .host
        .send_url(&pair.joiner_id, "javascript:alert(1)")
        .await
        .is_err());

    // Find/ring request.
    pair.host.send_find(&pair.joiner_id).await.unwrap();
    wait_until(&mut pair.joiner_rx, "find request", |s| {
        s.find_request
            .as_ref()
            .is_some_and(|f| f.revision == 1 && f.peer_id == pair.host_id)
    })
    .await;

    // Lock permission defaults off; enabling lets the command through.
    assert_eq!(
        pair.joiner.state().devices[0].permissions & PERM_LOCK,
        0
    );
    pair.host.send_lock(&pair.joiner_id, None).await.unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(pair.joiner.state().lock_request.is_none());

    pair.joiner
        .set_permission(&pair.host_id, PERM_LOCK, true)
        .await
        .unwrap();
    wait_until(&mut pair.joiner_rx, "lock permission granted", |s| {
        s.devices
            .iter()
            .any(|d| d.id == pair.host_id && d.permissions & PERM_LOCK != 0)
    })
    .await;
    pair.host.send_lock(&pair.joiner_id, None).await.unwrap();
    wait_until(&mut pair.joiner_rx, "lock requested", |s| {
        s.lock_request
            .as_ref()
            .is_some_and(|l| l.revision == 1 && l.peer_id == pair.host_id)
    })
    .await;

    // Optional target PIN rejects mismatches and accepts the configured PIN.
    pair.joiner.set_lock_pin(Some("4821")).await.unwrap();
    pair.host
        .send_lock(&pair.joiner_id, Some("0000"))
        .await
        .unwrap();
    // Wait past the initial failed-PIN backoff before trying again.
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(pair.joiner.state().lock_request.unwrap().revision, 1);
    pair.host
        .send_lock(&pair.joiner_id, Some("4821"))
        .await
        .unwrap();
    wait_until(&mut pair.joiner_rx, "lock with pin", |s| {
        s.lock_request
            .as_ref()
            .is_some_and(|l| l.revision == 2)
    })
    .await;

    // Optional local confirmation gates execution behind a prompt.
    pair.joiner
        .set_lock_requires_confirmation(true)
        .await
        .unwrap();
    pair.host
        .send_lock(&pair.joiner_id, Some("4821"))
        .await
        .unwrap();
    wait_until(&mut pair.joiner_rx, "lock confirmation prompt", |s| {
        s.lock_prompt.is_some()
    })
    .await;
    pair.joiner.respond_lock_request(false);
    wait_until(&mut pair.joiner_rx, "lock prompt declined", |s| {
        s.lock_prompt.is_none()
    })
    .await;
    assert_eq!(pair.joiner.state().lock_request.unwrap().revision, 2);

    pair.host
        .send_lock(&pair.joiner_id, Some("4821"))
        .await
        .unwrap();
    wait_until(&mut pair.joiner_rx, "second lock prompt", |s| {
        s.lock_prompt.is_some()
    })
    .await;
    pair.joiner.respond_lock_request(true);
    wait_until(&mut pair.joiner_rx, "lock confirmed", |s| {
        s.lock_request
            .as_ref()
            .is_some_and(|l| l.revision == 3)
    })
    .await;

    shutdown_pair(pair).await;
}


#[derive(Default)]
struct RecordingListener {
    audio: Mutex<Vec<(String, Vec<u8>, u32, u8)>>,
    video: Mutex<Vec<(String, Vec<u8>, u32, u32)>>,
}

impl MediaListener for RecordingListener {
    fn on_audio_frame(&self, stream_id: &str, pcm: Vec<u8>, sample_rate: u32, channels: u8) {
        self.audio.lock().unwrap().push((
            stream_id.to_string(),
            pcm,
            sample_rate,
            channels,
        ));
    }

    fn on_video_frame(&self, stream_id: &str, jpeg: Vec<u8>, width: u32, height: u32) {
        self.video.lock().unwrap().push((
            stream_id.to_string(),
            jpeg,
            width,
            height,
        ));
    }
}

fn test_tone_pcm(channels: u8) -> Vec<u8> {
    let frames = OPUS_SAMPLES_PER_FRAME;
    let mut samples = Vec::with_capacity(frames * channels as usize);
    for i in 0..frames {
        let sample =
            (((i as f32 * 440.0 * 2.0 * std::f32::consts::PI) / OPUS_SAMPLE_RATE as f32).sin()
                * 4000.0) as i16;
        for _ in 0..channels {
            samples.push(sample);
        }
    }
    mghub_core::streaming::pcm_i16_to_le(&samples)
}

#[tokio::test]
async fn streams_opus_audio_and_stops_from_both_sides() {
    let mut pair = pair_nodes("audio").await;
    let mut host_rx = pair.host.subscribe();
    let listener = Arc::new(RecordingListener::default());
    pair.joiner.set_media_listener(listener.clone());

    // Invalid identifiers and parameters fail before anything hits the wire.
    assert!(pair
        .host
        .start_stream(&pair.joiner_id, StreamKind::Audio, Some(3), None, None, None)
        .await
        .is_err());
    assert!(pair
        .host
        .start_stream(
            &pair.joiner_id,
            StreamKind::Audio,
            Some(2),
            Some(44_100),
            None,
            None,
        )
        .await
        .is_err());

    let channels = 2u8;
    let stream_id = pair
        .host
        .start_stream(
            &pair.joiner_id,
            StreamKind::Audio,
            Some(channels),
            Some(OPUS_SAMPLE_RATE),
            None,
            None,
        )
        .await
        .unwrap();

    let host_active = wait_until(&mut host_rx, "host audio stream active", |s| {
        s.streams.iter().any(|stream| {
            stream.id == stream_id
                && stream.direction == StreamDirection::Send
                && stream.status == StreamStatus::Active
                && stream.channels == Some(channels)
                && stream.sample_rate == Some(OPUS_SAMPLE_RATE)
        })
    })
    .await;
    assert_eq!(host_active.streams.len(), 1);
    wait_until(&mut pair.joiner_rx, "joiner audio stream active", |s| {
        s.streams.iter().any(|stream| {
            stream.id == stream_id
                && stream.direction == StreamDirection::Receive
                && stream.status == StreamStatus::Active
                && stream.kind == StreamKind::Audio
        })
    })
    .await;

    // Feed enough 20 ms frames to pass the jitter-buffer prefill.
    let pcm = test_tone_pcm(channels);
    let frame_bytes = AudioCodecParams::new(channels).frame_bytes();
    assert_eq!(pcm.len(), frame_bytes);
    for _ in 0..6 {
        pair.host
            .send_media_frame(&stream_id, MediaFrame::Audio(pcm.clone()))
            .unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if listener
                .audio
                .lock()
                .unwrap()
                .iter()
                .any(|(id, frame, rate, ch)| {
                    id == &stream_id
                        && frame.len() == frame_bytes
                        && *rate == OPUS_SAMPLE_RATE
                        && *ch == channels
                })
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("timed out waiting for decoded audio frame");

    // Sender stops: both sides converge on Ended and the sink is released.
    pair.host.stop_stream(&stream_id);
    wait_until(&mut host_rx, "host stream ended", |s| {
        s.streams
            .iter()
            .any(|stream| stream.id == stream_id && stream.status == StreamStatus::Ended)
    })
    .await;
    wait_until(&mut pair.joiner_rx, "joiner stream ended", |s| {
        s.streams
            .iter()
            .any(|stream| stream.id == stream_id && stream.status == StreamStatus::Ended)
    })
    .await;
    assert!(pair
        .host
        .send_media_frame(&stream_id, MediaFrame::Audio(pcm.clone()))
        .is_err());

    // Receiver-initiated stop propagates to the sender.
    let second_id = pair
        .host
        .start_stream(&pair.joiner_id, StreamKind::Audio, None, None, None, None)
        .await
        .unwrap();
    wait_until(&mut host_rx, "second host stream active", |s| {
        s.streams
            .iter()
            .any(|stream| stream.id == second_id && stream.status == StreamStatus::Active)
    })
    .await;
    wait_until(&mut pair.joiner_rx, "second joiner stream active", |s| {
        s.streams
            .iter()
            .any(|stream| stream.id == second_id && stream.status == StreamStatus::Active)
    })
    .await;
    pair.joiner.stop_stream(&second_id);
    wait_until(&mut host_rx, "sender sees receiver stop", |s| {
        s.streams
            .iter()
            .any(|stream| stream.id == second_id && stream.status == StreamStatus::Ended)
    })
    .await;
    wait_until(&mut pair.joiner_rx, "receiver stream ended", |s| {
        s.streams
            .iter()
            .any(|stream| stream.id == second_id && stream.status == StreamStatus::Ended)
    })
    .await;

    shutdown_pair(pair).await;
}

#[tokio::test]
async fn streams_video_and_enforces_media_permissions_and_dimensions() {
    let mut pair = pair_nodes("video").await;
    let mut host_rx = pair.host.subscribe();
    let listener = Arc::new(RecordingListener::default());
    pair.joiner.set_media_listener(listener.clone());

    // Video stream negotiation and JPEG frame forwarding.
    let stream_id = pair
        .host
        .start_stream(
            &pair.joiner_id,
            StreamKind::Video,
            None,
            None,
            Some(640),
            Some(480),
        )
        .await
        .unwrap();
    wait_until(&mut host_rx, "host video active", |s| {
        s.streams.iter().any(|stream| {
            stream.id == stream_id
                && stream.kind == StreamKind::Video
                && stream.status == StreamStatus::Active
                && stream.width == Some(640)
                && stream.height == Some(480)
        })
    })
    .await;
    wait_until(&mut pair.joiner_rx, "joiner video active", |s| {
        s.streams
            .iter()
            .any(|stream| stream.id == stream_id && stream.status == StreamStatus::Active)
    })
    .await;
    let jpeg = vec![0xff, 0xd8, 0xff, 0xd9];
    pair.host
        .send_media_frame(
            &stream_id,
            MediaFrame::Video {
                jpeg: jpeg.clone(),
                width: 640,
                height: 480,
            },
        )
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if listener.video.lock().unwrap().iter().any(
                |(id, frame, width, height)| {
                    id == &stream_id
                        && frame == &jpeg
                        && *width == 640
                        && *height == 480
                },
            ) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("timed out waiting for video frame");
    pair.host.stop_stream(&stream_id);
    wait_until(&mut host_rx, "video ended", |s| {
        s.streams
            .iter()
            .any(|stream| stream.id == stream_id && stream.status == StreamStatus::Ended)
    })
    .await;

    // Dimension validation happens before dialing the peer.
    assert!(pair
        .host
        .start_stream(&pair.joiner_id, StreamKind::Video, None, None, None, None)
        .await
        .is_err());
    assert!(pair
        .host
        .start_stream(
            &pair.joiner_id,
            StreamKind::Video,
            None,
            None,
            Some(0),
            Some(480)
        )
        .await
        .is_err());
    assert!(pair
        .host
        .start_stream(
            &pair.joiner_id,
            StreamKind::Video,
            None,
            None,
            Some(9000),
            Some(480)
        )
        .await
        .is_err());
    assert!(pair
        .host
        .start_stream(
            &pair.joiner_id,
            StreamKind::Audio,
            Some(0),
            None,
            None,
            None
        )
        .await
        .is_err());

    // Revoking PERM_AUDIO makes the receiver decline the stream.
    pair.joiner
        .set_permission(&pair.host_id, PERM_AUDIO, false)
        .await
        .unwrap();
    wait_until(&mut pair.joiner_rx, "audio permission revoked", |s| {
        s.devices
            .iter()
            .any(|d| d.id == pair.host_id && d.permissions & PERM_AUDIO == 0)
    })
    .await;
    let declined_id = pair
        .host
        .start_stream(&pair.joiner_id, StreamKind::Audio, None, None, None, None)
        .await
        .unwrap();
    let declined = wait_until(&mut host_rx, "declined stream failed", |s| {
        s.streams
            .iter()
            .any(|stream| stream.id == declined_id && stream.status == StreamStatus::Failed)
    })
    .await;
    let failed = declined
        .streams
        .iter()
        .find(|stream| stream.id == declined_id)
        .unwrap();
    assert!(failed.error.as_deref().unwrap_or("").contains("Declined"));
    assert!(pair
        .joiner
        .state()
        .streams
        .iter()
        .all(|stream| stream.id != declined_id));

    // Re-enabling permission allows a new audio stream again.
    pair.joiner
        .set_permission(&pair.host_id, PERM_AUDIO, true)
        .await
        .unwrap();
    let accepted_id = pair
        .host
        .start_stream(&pair.joiner_id, StreamKind::Audio, None, None, None, None)
        .await
        .unwrap();
    wait_until(&mut host_rx, "re-enabled audio active", |s| {
        s.streams
            .iter()
            .any(|stream| stream.id == accepted_id && stream.status == StreamStatus::Active)
    })
    .await;
    pair.host.stop_stream(&accepted_id);
    wait_until(&mut host_rx, "re-enabled audio ended", |s| {
        s.streams
            .iter()
            .any(|stream| stream.id == accepted_id && stream.status == StreamStatus::Ended)
    })
    .await;

    shutdown_pair(pair).await;
}

#[tokio::test]
async fn disconnecting_or_forgetting_peer_ends_media_streams() {
    let mut pair = pair_nodes("stream-disconnect").await;
    let mut host_rx = pair.host.subscribe();

    let stream_id = pair
        .host
        .start_stream(&pair.joiner_id, StreamKind::Audio, None, None, None, None)
        .await
        .unwrap();
    wait_until(&mut host_rx, "stream active before disconnect", |s| {
        s.streams
            .iter()
            .any(|stream| stream.id == stream_id && stream.status == StreamStatus::Active)
    })
    .await;
    wait_until(&mut pair.joiner_rx, "receiver active before disconnect", |s| {
        s.streams
            .iter()
            .any(|stream| stream.id == stream_id && stream.status == StreamStatus::Active)
    })
    .await;

    // Dropping the peer's node closes its control connection.
    pair.joiner.shutdown().await;
    let state = wait_until(&mut host_rx, "stream failed on disconnect", |s| {
        s.streams
            .iter()
            .any(|stream| stream.id == stream_id && stream.status == StreamStatus::Failed)
    })
    .await;
    let stream = state
        .streams
        .iter()
        .find(|stream| stream.id == stream_id)
        .unwrap();
    assert!(stream
        .error
        .as_deref()
        .unwrap_or("")
        .contains("disconnected"));
    assert!(pair
        .host
        .send_media_frame(&stream_id, MediaFrame::Audio(vec![0; 3840]))
        .is_err());

    pair.host.shutdown().await;
    let _ = std::fs::remove_dir_all(&pair.dir_a);
    let _ = std::fs::remove_dir_all(&pair.dir_b);

    // Forgetting a device also terminates live streams locally.
    let pair = pair_nodes("stream-forget").await;
    let mut host_rx = pair.host.subscribe();
    let stream_id = pair
        .host
        .start_stream(&pair.joiner_id, StreamKind::Audio, None, None, None, None)
        .await
        .unwrap();
    wait_until(&mut host_rx, "stream active before forget", |s| {
        s.streams
            .iter()
            .any(|stream| stream.id == stream_id && stream.status == StreamStatus::Active)
    })
    .await;
    pair.host.forget_device(&pair.joiner_id);
    let state = wait_until(&mut host_rx, "stream ended on forget", |s| {
        s.streams
            .iter()
            .any(|stream| stream.id == stream_id && stream.status == StreamStatus::Ended)
    })
    .await;
    assert!(state.devices.is_empty());
    assert!(pair
        .host
        .send_media_frame(&stream_id, MediaFrame::Audio(vec![0; 3840]))
        .is_err());

    shutdown_pair(pair).await;
}

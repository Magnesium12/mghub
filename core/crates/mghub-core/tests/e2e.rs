//! End-to-end tests over real TLS connections on loopback (mDNS disabled).

use std::time::Duration;

use mghub_core::state::{PairingUi, TransferDirection, TransferStatus};
use mghub_core::trust::PERM_CLIPBOARD;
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

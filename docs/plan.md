# mghub — Implementation Plan

A hub of devices on the same local network. One app per platform, all powered by a
single Rust core. No server, no cloud, no relay, no Windows/macOS. Every byte stays
on the LAN and is encrypted end to end.

## Decisions locked in

- **Stack:** native UIs (GTK4 on Linux, Jetpack Compose on Android, SwiftUI on iOS)
  over a shared **Rust core**. No Flutter.
- **Audio streaming:** cast system/media audio from one device to a peer
  (one-way, explicit start/stop, OS consent).
- **Extras included:** send-to-device share target, find/ring device, device status
  in the device list, open URL on another device.
- **Android permissions:** NotificationListenerService (notification forwarding) and
  MediaProjection (audio capture) are both allowed. Min SDK 29 (Android 10).
- **iOS:** lower priority; foreground peer + receiver, added in M6.
- **Out of scope:** screen mirroring, remote input/control, internet relay,
  accounts/cloud, clipboard history, Windows, macOS.

## 1. Architecture

```
mghub/
  core/                 Rust workspace
    crates/
      mghub-core/       identity, pairing, discovery, TLS transport, framing,
                        trust store, transfer engine, feature handlers, state store
      mghub-ffi/        UniFFI surface: async API + state-change stream for Kotlin/Swift
      mghub-linux/      GTK4 + libadwaita UI (gtk4-rs) + Linux platform adapters — links mghub-core directly
      mghub-cli/        headless peer for two-process integration tests (also a usable Linux daemon)
  android/              Kotlin + Jetpack Compose UI, adapters, foreground Service (cargo-ndk → .so)
  ios/                  SwiftUI (low priority; UniFFI → static lib)
  docs/                 protocol spec, threat model, platform notes
```

**Why this split is cheap:** Linux is written entirely in Rust, so its UI calls
`mghub-core` as a normal crate — no FFI, no IPC. Android and iOS get UniFFI-generated
bindings (Kotlin coroutines / Swift async) to the same crate, compiled as a
cdylib/static lib. The core owns *all* state; UIs are thin views subscribing to a
state-change stream.

**Android process model:** the core's tokio runtime lives inside a foreground
`Service` process, owned by the app. The UI binds to it, so transfers, notifications,
and lock stay alive when the Activity is closed.

## 2. Core design

- **Identity & crypto:** one long-lived P-256 keypair per device (stored in Android
  Keystore / iOS Keychain / Linux Secret Service via `keyring`, with a `0600` file
  fallback on headless boxes). Self-signed certificate generated with `rcgen`; rustls
  TLS 1.3 with mutual auth and a custom verifier that accepts a peer only if its cert
  SPKI hash matches the key pinned at pairing. No custom cryptography.
- **Pairing:** device A shows a QR (`id`, pubkey, host, port, one-time nonce); device B
  scans it, or both derive a 6-digit code from the nonce + both keys and the user
  compares. 60-second window, rate-limited attempts. Trust record = peer key +
  capabilities + **per-feature permissions** (clipboard, files, notifications, lock,
  audio, find).
- **Discovery:** mDNS `_mghub._tcp.local` via `mdns-sd` (pure Rust, same code on all
  platforms), with UDP broadcast and manual-IP fallbacks; QR carries the address for
  networks where multicast is blocked.
- **Messaging:** length-prefixed frames; CBOR control messages; raw binary chunks for
  file data and audio. **Separate TLS connections per stream** (control, each transfer,
  audio) so a large file never head-of-line-blocks clipboard, lock, or audio. Every
  connection authenticated by the same pinned-key check.
- **State:** JSON atomic files for settings + trust store. No database, no retained
  history.

## 3. Feature implementations (platform adapters)

| Feature | Core (Rust) | Android (Kotlin) | Linux (Rust) |
|---|---|---|---|
| **Files** | Streaming receiver, 1 MB chunks, SHA-256, progress/cancel | Share-sheet `ACTION_SEND` target, SAF/MediaStore writes | File-manager actions; writes to chosen folder |
| **Clipboard** | Text sync, opt-in per peer, 64 KB cap | Receive → store + tap-to-paste notification; send from foreground/share sheet | `arboard` on X11; `wl-paste --watch` best-effort on Wayland |
| **Notifications** | Forward + filter per app | **Send:** `NotificationListenerService`. **Receive:** local notification | Receive only → `zbus` `org.freedesktop.Notifications` |
| **Remote lock** | Lock command, optional confirm/PIN on target | Accessibility `GLOBAL_ACTION_LOCK_SCREEN` (or DeviceAdmin `lockNow`) | `zbus` → `logind` `LockSession`, fallback ScreenSaver |
| **Audio cast** | Opus 48 kHz/20 ms (`opus` crate), jitter buffer, dedicated stream | **Send:** MediaProjection + `AudioPlaybackCapture` → PCM → core encodes. **Recv:** decode → `AudioTrack` | **Send:** Pulse-compat monitor source (`libpulse-simple`, works under PipeWire). **Recv:** `cpal` playback |
| **Find / ring** | Trigger | Vibrate + full-screen alert + ringtone | Fullscreen alert + sound |
| **Device status** | Battery/charging/network pushed in presence | BatteryManager | UPower over D-Bus |
| **Open URL** | URL message | `ACTION_VIEW` | `xdg-open` / `gtk::UriLauncher` |

iOS (M6): SwiftUI shell + UniFFI, supporting files, foreground clipboard, audio
playback, notification receive, URL open, status.

## 4. Platform caveats

- **Android 10+:** background clipboard read/write is blocked — clipboard is
  foreground/share-sheet driven, receive shows a tap-to-paste notification.
  Notification forwarding needs user-granted notification access; audio capture needs
  the MediaProjection consent prompt. Min SDK 29.
- **Linux:** cannot read other apps' notifications (receive-only). Wayland clipboard is
  best-effort; X11 first-class.
- **iOS:** cannot send system notifications, cannot be remotely locked, cannot capture
  system audio; background execution is limited. It is a foreground peer + receiver.
- Client-isolated Wi-Fi can block mDNS *and* peer connections — network limitation, not
  solvable in the app.

## 5. Milestones

- **M0 — Foundations (highest risk):** cargo workspace, UniFFI scaffolding, cargo-ndk
  build, core TLS channel + pinning, identity, pairing (QR + code), mDNS discovery,
  trust store, state stream; Linux GTK device list + pairing screen; Android Service +
  Compose shell. *Proves every hard integration before features.*
- **M1 — Files:** transfer engine, checksum, progress, share targets both platforms.
- **M2 — Clipboard:** X11 + Android foreground adapters.
- **M3 — Notifications:** listener → local notifications / D-Bus.
- **M4 — Lock, find/ring, status, open-URL.**
- **M5 — Audio cast:** capture-consent flow, Opus encode/decode, jitter buffer,
  PipeWire-Pulse + Android adapters.
- **M6 — iOS parity + packaging:** AppImage/Flatpak (note sandbox limits on mDNS/D-Bus),
  APK/release build, iOS via UniFFI xcframework.

## 6. Testing

- Unit tests in core (pairing, pinning, framing, transfer integrity).
- `mghub-cli` two-process integration on one machine.
- Fuzzed frame parser.
- Manual matrix on real Android + Linux devices (emulator audio is unreliable, so audio
  gets real-device testing).

## 7. Budgets

- File transfer ≥ 80% of LAN link.
- Audio latency < 150 ms.
- Control actions < 150 ms.
- Core idle RSS well under 50 MB.

## 8. Risks

- **UniFFI + async + streams across Kotlin/Swift** is the main engineering risk —
  addressed first in M0 with a minimal vertical slice.
- Android foreground-service and battery restrictions; MediaProjection on Android 14+
  requires the capture session to be (re)started with user consent per session — the
  cast flow must show the consent dialog each time.
- PipeWire/Pulse capture device selection is finicky across distros — Linux capture
  will list selectable monitor sources rather than guess.
- iOS capability ceiling remains by design.

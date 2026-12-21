# mghub

A LAN-only hub for your devices. mghub connects phones and computers on the same
local network to share clipboard, files, audio, notifications and small remote
actions — with end-to-end encryption, no accounts, no cloud and no relay.

This repository currently implements **M0–M5** (foundations through audio cast):

- `core/` — Rust workspace
  - `crates/mghub-core` — identity, pairing (QR + 6-digit code), TLS 1.3 transport
    with public-key pinning, mDNS discovery, trust store, connection engine and
    observable state stream; file transfer, clipboard, notifications, remote
    lock/find/status/open-URL, and Opus audio / JPEG screen stream framing with a
    jitter buffer.
  - `crates/mghub-ffi` — UniFFI surface (Kotlin/Swift bindings) over the core,
    including media stream control and a media listener callback interface.
  - `crates/mghub-linux` — native GTK4 + libadwaita desktop app with clipboard,
    notifications, lock/find/status/open-URL and PulseAudio/PipeWire monitor
    capture + CPAL playback for audio casting.
  - `crates/mghub-cli` — headless peer for testing and scripting.
- `android/` — Jetpack Compose app with a foreground service owning the Rust core,
  file share target, clipboard, notification forwarding, lock/find/status/open-URL,
  QR scanning (CameraX + ZXing), audio casting (MediaProjection +
  `AudioPlaybackCapture` → core Opus encoder, decoded frames → `AudioTrack`) and
  generated UniFFI Kotlin bindings.
- `docs/plan.md` — the full implementation plan.

## How pairing works

1. One device offers pairing: it starts a 60-second session and shows a QR code
   (plus a manual `host:port` address).
2. The other device scans the QR code (or joins with the address).
3. Both devices independently compute the same 6-digit code from the handshake
   nonce and both public keys. Scan-initiated joins verify the host key in the
   payload and only need the host to confirm; manual joins ask the user on both
   devices.
4. On acceptance both sides pin each other's public key in the trust store.
   Later connections mutually authenticate against those pins, so no CA is
   involved and the network is untrusted.

Discovery uses mDNS (`_mghub._tcp.local.`), and the connection engine
automatically reconnects known devices when they reappear on the network.

## Linux desktop app

Requirements (Arch package names): `rust`, `gtk4`, `libadwaita`, `libpulse`,
`alsa-lib`, `pkg-config`. Audio capture works with PulseAudio and PipeWire's
Pulse compatibility layer; playback uses CPAL through the default output device.

### Install as a desktop app

Install mghub, its firewall helper, polkit policy, icon and application-menu
entry in one step (uses `sudo` for system paths):

```sh
./packaging/linux/install.sh
```

Then launch **mghub** from your desktop application menu, or run `mghub` from a
terminal. App data lives in `~/.local/share/mghub`. Re-run the script after
pulling updates. To remove the installed files, run
`./packaging/linux/install.sh --uninstall` (your app data and firewall settings
are left untouched).

### Run from source

```sh
cd core
cargo run -p mghub-linux -- --dir /tmp/mghub-a --name "My Laptop"
```

Options: `--dir PATH` (data directory, default `~/.local/share/mghub`),
`--name NAME`, `--no-mdns`, `--help`.

mghub listens on the first free TCP port in `45870–45879` (falling back to an
ephemeral port if all of them are busy). On Wi-Fi, the Linux app asks whether
you trust the current network:

- **Yes — trusted home network** creates/uses firewalld zone `mghub_home` with
  TCP `45870–45879`, `mdns`, `dhcpv6-client`, and the current zone's existing
  allowed rules, then assigns the NetworkManager connection to that zone.
- **A little — allow for 1 hour** adds runtime-only TCP `45870–45879` and
  `mdns` rules to the current zone with a 1-hour timeout.
- **No — don't change anything** leaves the firewall unchanged and warns that
  phones may not be able to connect.

You can change the answer later in **Settings → Wi-Fi trust**; changing it
undoes mghub's previous zone/rules first. The app itself never runs as root.
Privileged changes go through the minimal polkit helper
`mghub-firewall-helper`, which accepts only fixed operations and a validated
NetworkManager connection UUID. The desktop installer above installs the helper
and polkit policy automatically; to install them manually:

```sh
cd core
cargo build --release -p mghub-firewall-helper
sudo install -Dm755 target/release/mghub-firewall-helper \
  /usr/lib/mghub/mghub-firewall-helper
sudo install -Dm644 ../packaging/linux/dev.mghub.Linux.policy \
  /usr/share/polkit-1/actions/dev.mghub.Linux.policy
```

If `firewalld` or NetworkManager is missing, the app shows manual instructions
instead. Without automatic setup, allow the port range and mDNS so phones on
the LAN can reach the app:

```sh
sudo firewall-cmd --permanent --zone=public --add-port=45870-45879/tcp
sudo firewall-cmd --permanent --zone=public --add-service=mdns
sudo firewall-cmd --reload
```

With ufw, allow `45870:45879/tcp` and `5353/udp` from your local subnet.
Without an exception, pairing joins fail with `Could not connect to …: No route
to host` and automatic discovery/reconnect cannot work.

The window lists paired and nearby devices and offers a pairing screen, device
permissions, file transfers, settings and a **Cast audio…** action. Casting asks
you to pick a PulseAudio/PipeWire monitor source; capture begins only after the
receiving peer accepts the stream, and either side can stop it. Incoming audio
streams play automatically when the peer has the Audio permission. If two
instances are useful on one machine, give them different `--dir` and `--name`
values; the second instance normally activates the first (GtkApplication).

## Headless CLI peer

Useful for testing and scripting integrations:

```sh
cd core
cargo run -p mghub-cli -- --dir /tmp/mghub-b --name "Test Peer" run --offer --yes --seconds 60
cargo run -p mghub-cli -- --dir /tmp/mghub-c --name "Joiner" run --join 127.0.0.1:PORT --yes
```

`run` options: `--offer` (start pairing), `--join URI|HOST:PORT`, `--yes`
(auto-confirm prompts; QR payloads auto-confirm the joiner), `--no-mdns`,
`--seconds N`. Output lines are prefixed with `SELF`, `PAYLOAD`, `OFFER`,
`PROMPT`, `PAIRING`, `DEVICE`, `NEARBY`, `TRANSFER`, `STREAM`, `CLIPBOARD`,
`NOTIFICATION`, `LOCK`, `FIND`, `OPEN_URL`, `STATUS` and `NOTICE`.

## Android app

Requirements:

- JDK 17+ (JDK 21 works)
- Android SDK platform 35 with build-tools and NDK `27.2.12479018`
  (install via Android Studio or `sdkmanager`)
- Rust targets `aarch64-linux-android` and `x86_64-linux-android`
  (`rustup target add ...`)
- `cargo-ndk` (`cargo install cargo-ndk --locked`)

Point Gradle at your SDK — either set `ANDROID_HOME` (and optionally
`ANDROID_NDK_HOME`) or create `android/local.properties` with `sdk.dir=/path/to/sdk`.
The Gradle build invokes `cargo ndk` to compile `mghub-ffi` for `arm64-v8a` and
`x86_64` and copies `libmghub_ffi.so` into `jniLibs` automatically.

```sh
cd android
./gradlew :app:assembleDebug
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

The generated UniFFI Kotlin bindings live in
`android/app/src/main/java/uniffi/mghub_ffi/mghub_ffi.kt`. If you change the FFI
surface, regenerate them:

```sh
cd core
cargo run -p mghub-ffi --features cli --bin uniffi-bindgen -- \
  generate --library target/debug/libmghub_ffi.so \
  --language kotlin --out-dir ../android/app/src/main/java --no-format
```

(First build `mghub-ffi` for the host: `cargo build -p mghub-ffi --features cli`.)

The app runs a foreground service that owns `MghubNode`, keeps a multicast lock
for mDNS, shows paired/nearby devices, and supports showing a pairing QR,
scanning a QR, manual `host:port` join, confirmation and forgetting devices.
It also supports sharing files, clipboard sync, notification forwarding, remote
lock/find/open-URL, status reporting and audio casting.

Audio casting on Android requires `RECORD_AUDIO` plus a fresh MediaProjection
consent prompt for every cast. The service promotes itself with the
`mediaProjection` foreground-service type before obtaining the projection,
captures device playback through `AudioPlaybackCapture`, and streams Opus audio
to the selected peer; incoming decoded audio plays through a per-stream
`AudioTrack`. `POST_NOTIFICATIONS`, `CAMERA` and `RECORD_AUDIO` are requested at
runtime.

## Tests

```sh
cd core
cargo test --workspace
```

`mghub-core` unit tests cover protocol encoding, QR payloads, pairing codes,
trust behavior, stream framing/codecs, jitter buffering and media sinks;
`crates/mghub-core/tests/e2e.rs` exercises full TLS pairing over loopback
(manual code confirmation, QR join with pin verification, rejection), file
transfers, clipboard/notifications/actions and Opus audio + JPEG stream
round-trips including permission and cleanup behavior.

## Status / next milestones

M0–M5 are implemented for Linux and Android. The remaining **M6** work from
`docs/plan.md` is iOS parity plus release packaging (AppImage/Flatpak with
sandbox notes, APK/release builds, and an iOS UniFFI xcframework).

## License

MIT — see [LICENSE](LICENSE). You may use, modify and redistribute this project
for any purpose, provided the copyright notice and credit are preserved.


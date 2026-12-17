# mghub

A LAN-only hub for your devices. mghub connects phones and computers on the same
local network to share clipboard, files, audio, notifications and small remote
actions — with end-to-end encryption, no accounts, no cloud and no relay.

This repository currently contains **M0 (Foundations)**:

- `core/` — Rust workspace
  - `crates/mghub-core` — identity, pairing (QR + 6-digit code), TLS 1.3 transport
    with public-key pinning, mDNS discovery, trust store, connection engine and
    observable state stream.
  - `crates/mghub-ffi` — UniFFI surface (Kotlin/Swift bindings) over the core.
  - `crates/mghub-linux` — native GTK4 + libadwaita desktop app.
  - `crates/mghub-cli` — headless peer for testing and scripting.
- `android/` — Jetpack Compose app with a foreground service owning the Rust core,
  QR scanning (CameraX + ZXing) and generated UniFFI Kotlin bindings.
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

Requirements (Arch package names): `rust`, `gtk4`, `libadwaita`, `pkg-config`.

```sh
cd core
cargo run -p mghub-linux -- --dir /tmp/mghub-a --name "My Laptop"
```

Options: `--dir PATH` (data directory, default `~/.local/share/mghub`),
`--name NAME`, `--no-mdns`, `--help`.

The window lists paired and nearby devices and offers a pairing screen. If two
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
`PROMPT`, `PAIRING`, `DEVICE`, `NEARBY` and `NOTICE`.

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
`POST_NOTIFICATIONS` and `CAMERA` are requested at runtime.

## Tests

```sh
cd core
cargo test --workspace
```

`mghub-core` unit tests cover protocol encoding, QR payloads, pairing codes and
trust behavior; `crates/mghub-core/tests/e2e.rs` exercises full TLS pairing over
loopback (manual code confirmation, QR join with pin verification, and rejection).

## Status / next milestones

M0 foundations are implemented for Linux and Android. Next up per
`docs/plan.md`: clipboard, files, notifications, audio casting, remote
lock/find/open-URL, and the iOS peer.

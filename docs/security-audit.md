# mghub Rust Backend Security Audit

**Date:** 2026-12-21  
**Scope:** all crates under `core/crates/` (`mghub-core`, `mghub-cli`, `mghub-ffi`, `mghub-linux`, `mghub-firewall-helper`)  
**Method:** read-only source review; no production files were modified during the audit.

Only one Rust source file was not read: `core/crates/mghub-core/tests/e2e.rs` (test-only). No `unsafe` blocks or `unsafe fn` exist in production source.

## Summary

| # | Severity | Issue | Effort | Status |
|---|---|---|---|---|
| 1 | High | Unbounded inbound connection tasks; TLS handshake before authentication/rate limit | Medium (0.5-1 day) | **Fixed** |
| 2 | High | Unbounded inter-task channels and missing read/write/idle timeouts | Large (1-2 days) | **Fixed** |
| 3 | Medium | Pending file offers lack TTL/count limits; arbitrary `file_size` accepted | Medium (0.5-1 day) | **Fixed** |
| 4 | Medium | Untrusted pairing device ID/name not validated before persistence/display | Small-Medium (0.5 day) | **Fixed** |
| 5 | Medium | mDNS records unvalidated; spoofed records trigger automatic connections | Medium (0.5-1 day) | **Fixed** |
| 6 | Medium | Blocking DNS resolution in supervisor for QR payload hosts | Small (1-2 hours) | **Fixed** |
| 7 | Medium | FFI methods panic after `shutdown()` | Small (1-3 hours) | **Fixed** |
| 8 | Medium | Media receive path lacks rate limits/backpressure; stalled streams persist | Medium (0.5-1 day) | **Fixed** |
| 9 | Low | `TransferCancel` does not verify sender ownership | Small (1-2 hours) | **Fixed** |
| 10 | Low | Lock PIN stored in plaintext; weak validation and no attempt throttling | Medium (0.5-1 day) | **Fixed** |
| 11 | Low | Wayland clipboard adapter buffers unbounded local clipboard content | Small (0.5 day) | **Fixed** |
| 12 | Low | `notify-send` fallback allows option injection via peer-controlled text | Trivial (15-30 min) | **Fixed** |
| 13 | Low | Firewall helper accepts state path/helper path from environment (hardening) | Trivial (15-30 min) | **Fixed** |
| 14 | Low | Final transfer rename can overwrite a destination created after collision check (TOCTOU) | Small (1-2 hours) | **Fixed** |
| 15 | Low | Incoming file names may start with `.` (hidden files accepted) | Trivial (15-30 min) | **Fixed** |
| 16 | Low | Blocking filesystem calls on Tokio/supervisor paths | Small-Medium (0.5 day) | **Fixed** |
| 17 | Low | External commands resolved through `PATH` (privileged helper and desktop adapters; hardening) | Small (1-2 hours) | **Fixed** |

Effort estimates cover implementation plus focused tests, but not full release/platform validation.

---

## 1. Unbounded inbound connection spawning and handshake-before-rate-limit

- **Status:** Fixed. Inbound admission is now enforced immediately after `accept()` with global and per-IP connection caps, per-IP handshake quotas, bounded pending/unknown connections, early unknown-key rejection when no pairing session is active, trusted-pin synchronization, and shorter inbound/unauthenticated handshake timeouts.
- **Severity:** High
- **Effort:** Medium (0.5-1 day)
- **Location:** `core/crates/mghub-core/src/engine.rs:889-944`; rate limiting only at `engine.rs:1727-1734`
- **Trigger:** Any LAN host opens many TCP connections to the listening port. `accept_loop` spawns a task per connection with no cap. TLS handshake (up to 8 s) runs before pin lookup, authentication, or the per-IP rate limit. The rate limit only applies after a successful handshake and first frame, only to unknown keys, and only while a pairing session is active. This can exhaust file descriptors, Tokio tasks, memory, and handshake CPU.
- **Fix:** Add a global inbound-connection semaphore plus per-IP connection/handshake quotas enforced immediately after `accept()` and before spawning handshake work. Bound pending inbound connections. Reject unknown connections early when no pairing session is active. Use a shorter timeout for unauthenticated handshakes.

## 2. Unbounded inter-task channels and missing read/write/idle timeouts

- **Status:** Fixed. Supervisor events, commands, discovery events and per-connection outgoing queues are now bounded, with a per-connection queued-event budget and non-blocking control sends/backpressure. Control connections enforce per-frame write deadlines plus per-window caps on total frames, control frames, bulk payload frames and CBOR bytes. File transfers and media streams enforce per-chunk/frame write timeouts, receive/trailer idle timeouts, and fail/clean up stalled tasks, partial files and stream sinks.
- **Severity:** High
- **Effort:** Large (1-2 days)
- **Locations:**
  - `engine.rs:438-439` — unbounded `ev_tx` / `cmd_tx`
  - `engine.rs:449` — unbounded discovery channel
  - `engine.rs:835, 865` — unbounded per-connection outgoing queue; no write timeout
  - `engine/file_transfer/stream.rs:98-125` — receive waits for handoff then reads with no idle timeout
  - `engine/streaming/stream.rs:31-125, 202-215` — media send/receive tasks have no write/idle timeout
  - `transfer.rs:182-216, 267-305` — file chunk loops have no read/write timeout
- **Trigger:** A paired peer, or an unknown peer during an active pairing window, floods valid 1 MiB CBOR frames faster than the supervisor drains `ev_rx`. Each frame is copied into the unbounded event queue, growing memory without backpressure. Separately, a peer that stops reading blocks the connection pump at `write_message(...).await`; a peer that accepts a transfer/media stream then stops sending leaves tasks, active entries, and partial files alive indefinitely.
- **Fix:** Replace unbounded channels with bounded `mpsc::channel` and apply backpressure. Add per-connection write timeouts, per-message-type/size rate limits, idle timeouts on transfer/media connections, per-connection and global queued-event caps, and fail/cleanup stalled transfers and streams. Implement incrementally: bounded channels first, then timeouts on connection pumps, then transfer/media paths.

## 3. Pending file offers lack count/TTL limits and accept arbitrary `file_size`

- **Status:** Fixed. Offers are capped at a configurable file size, pending offers are limited per peer and globally, unanswered offers expire after a TTL and are pruned (with a decline response to the peer), and free disk space is checked before accepting and while receiving.
- **Severity:** Medium
- **Effort:** Medium (0.5-1 day)
- **Locations:**
  - `engine/file_transfer.rs:246-267` — `offer_rejection` validates ID and file name but not `file_size`, offer count, or offer age
  - `engine/file_transfer/store.rs:81-84, 174-178, 211-215` — pending entries have no TTL (`finished_at` is `None`, so `should_keep` always returns true); insertion is unthrottled
  - `engine/file_transfer.rs:451-488` — accepting spawns receive task using peer-declared `file_size`
  - `transfer.rs:340-372` — receive writes up to `file_size` with no total quota/disk-space check
- **Trigger:** A paired peer holding `PERM_FILES` sends repeated valid `TransferOffer` frames with unique IDs and any `u64` `file_size` (including `u64::MAX`). Pending entries accumulate forever in the transfer table and published UI snapshots. If accepted, the peer can stream unbounded data to disk and stall indefinitely.
- **Fix:** Enforce maximum pending offers per peer and globally; add pending-offer TTL and prune expired pending entries; cap `file_size` to a configurable maximum; check free disk space before and during receive; add receive idle timeout/rate limit.

## 4. Untrusted pairing device ID/name fields not validated before persistence and display

- **Status:** Fixed. Device ids, names and pairing nonces are validated on Hello/PairChallenge/PairRequest/payload parsing and before trust-store persistence; trust insertion rejects silent id/pin replacement; displayed names are sanitized.
- **Severity:** Medium
- **Effort:** Small-Medium (0.5 day)
- **Locations:**
  - `engine.rs:1864-1876` — `Hello` only checks `proto` and self-ID; `device_id`/`name` can be up to the 1 MiB frame limit
  - `engine.rs:1880, 1949-1992` — `PairChallenge.device_id`/`name` accepted without validation
  - `engine.rs:2031-2068` — `PairRequest.device_id`/`name` accepted after only equality checks
  - `engine.rs:2181-2189` — `finish_pairing` persists values via `TrustedDevice::new`
  - `trust.rs:139-147` — `TrustedDevice::new` performs no validation
  - `pairing.rs:80-110` — payload parser caps `device_id` at 64 bytes but does not limit or validate `name`
- **Trigger:** During an active pairing window, an untrusted peer supplies a near-1 MiB `device_id`/`name` or control/escape characters. After confirmation (or QR auto-confirm), these are written to `trust.json`, cloned into every `NodeState` snapshot, and rendered in UI/CLI/logs. A spoofed ID matching an existing trusted device can replace that record because `TrustStore::insert` removes matching `id` or `pin` (`trust.rs:92-99`).
- **Fix:** Validate `device_id` (e.g., 32 lowercase hex or bounded alphanumeric/`-_` ≤64 bytes), `name` (nonempty, bounded ≤128 bytes, reject control/format/escape characters), and `PairChallenge.nonce` before use or persistence. Reject silent replacement of existing trusted IDs and require an explicit re-pair flow. Sanitize displayed names.

## 5. mDNS records unvalidated and can trigger automatic connections to arbitrary addresses/ports

- **Status:** Fixed. mDNS records validate id/name/pin/port/fullname limits; spoofed pins for trusted ids are ignored; auto-dial only targets previously authenticated addresses (persisted per paired device), rejects loopback/link-local/multicast/unspecified destinations, and is rate-limited per device and per IP. Known and discovered maps are capped and TTL-pruned.
- **Severity:** Medium
- **Effort:** Medium (0.5-1 day)
- **Locations:**
  - `discovery.rs:87-112, 144-155` — TXT properties `id`, `pk`, `name` accepted without validation; `known` map is unbounded and keyed by fullname
  - `engine.rs:449` — unbounded discovery event channel
  - `engine.rs:2120-2157` — every resolved record is inserted into unbounded `discovered` map and republished
  - `engine.rs:2159-2177` — when the spoofed `device_id` matches a trusted device not currently connected, the node automatically dials attacker-supplied `addr`/`port`; TLS pin is checked only after the connection attempt
  - `discovery.rs:142-155` — loopback addresses are explicitly selected as a fallback
- **Trigger:** A LAN attacker advertises a trusted device's `id` with an arbitrary address/port, causing repeated TCP/TLS connection attempts to attacker-chosen LAN/loopback endpoints. Publishing many distinct IDs/fullnames grows `known`/`discovered` and causes repeated full-state publishes.
- **Fix:** Validate mDNS property lengths/charsets. Ignore records whose `pin` does not match the trusted record's pinned key before auto-dialing. Auto-dial only previously known addresses (or require explicit user action for new addresses). Cap `known`/`discovered` entries with TTL eviction, rate-limit discovery-triggered dials per device/IP, and ignore loopback/link-local/multicast destinations in production auto-dial.

## 6. Blocking DNS resolution in supervisor for QR payload hosts

- **Status:** Fixed. Payload pairing now resolves asynchronously with the shared timeout, and pairing URI/host lengths and host characters are validated before resolution.
- **Severity:** Medium
- **Effort:** Small (1-2 hours)
- **Location:** `engine.rs:1445-1465` and `engine.rs:2413-2422`; contrast async timeout path in `start_pair_manual` at `engine.rs:1483-1493`
- **Trigger:** A scanned/pasted `mghub://pair?...&host=<hostname>` makes `start_pair_with_payload` call synchronous `resolve_addr` (`std::net::ToSocketAddrs`) with no timeout on the supervisor task. Slow/unreachable DNS stalls the single supervisor actor, freezing commands, timeouts, heartbeats, pair expiry, and state updates. Total URI/host length is also not bounded.
- **Fix:** Make the path async and use timeout-wrapped `tokio::net::lookup_host` as in `start_pair_manual`, or run resolution in `spawn_blocking` with a hard timeout. Validate/bound `host` length and reject malformed addresses before resolution.

## 7. FFI methods panic after `shutdown()`

- **Status:** Fixed. FFI helpers no longer panic: fallible methods return `MghubError::Failure` after shutdown, infallible methods become safe no-ops (or return an empty state), and `runtime()` returns an `Option`.
- **Severity:** Medium
- **Effort:** Small (1-3 hours)
- **Location:** `mghub-ffi/src/lib.rs:876-909` (`shutdown` takes the node at line 877; `require_node` panics via `expect("mghub node already shut down")` at line 908; `runtime()` also uses `expect` at line 900)
- **Trigger:** A platform UI calls `MghubNode::shutdown()` (or races an operation with shutdown) and then calls any method using `require_node()`: `state()`, listener methods, pairing, transfers, streams, clipboard, notifications, lock, permissions, etc. The panic unwinds through UniFFI into Kotlin/Swift and can abort the host process. `shutdown()` is idempotent, but all other exported methods can panic after the first call.
- **Fix:** Remove `expect` from FFI-reachable helpers. Return a typed `Err(MghubError::Failure/Closed)` for post-shutdown calls or make them safe no-ops. Make `runtime()` non-panicking as well.

## 8. Media receive path lacks rate limits/backpressure; stalled streams persist

- **Status:** Fixed. Per-stream receive budgets limit audio packets/bytes and screen frames/bytes per window; audio playback fails after an idle gap; platform media delivery now uses a dedicated dispatcher thread with a bounded count/byte queue that drops frames when saturated instead of invoking callbacks inline; aggregate queued frame memory is capped.
- **Severity:** Medium
- **Effort:** Medium (0.5-1 day)
- **Location:** `streaming.rs:56-64, 380-443`; `engine/streaming/stream.rs:127-216`
- **Trigger:** A paired peer with `PERM_SCREEN` streams 8 MiB JPEG frames back-to-back over a dedicated media connection; `receive_video` allocates and forwards every frame synchronously via `dispatch.video_frame`, invoking platform listeners inline on a Tokio worker thread. A stalled audio stream keeps the jitter/tick loop alive with silence concealment indefinitely. Neither receive path has rate caps or idle timeouts.
- **Fix:** Add per-stream receive rate/bandwidth limits and idle timeouts. Dispatch frames through bounded platform queues instead of inline callbacks, drop or backpressure when the platform sink is saturated, and bound aggregate receive frame allocation.

## 9. `TransferCancel` does not verify sender ownership

- **Status:** Fixed. Peer-originated cancellation now requires matching the transfer's owning peer id; local cancellation remains unrestricted.
- **Severity:** Low
- **Effort:** Small (1-2 hours)
- **Location:** `engine.rs:1850-1852` -> `engine/file_transfer.rs:125-146`
- **Trigger:** Any paired online peer sends `TransferCancel { transfer_id }` for another peer's transfer. `handle_trusted_message` passes only the raw ID to `cancel_transfer_with_reason`, which looks up the global table and cancels any live entry without checking `entry.peer.id == peer_id`. `on_stream_stop` at `engine/streaming.rs:603-612` does check ownership. Transfer IDs are random 128-bit values, so exploitation requires learning/guessing an ID, but the authorization check is missing.
- **Fix:** Pass `peer_id` into `cancel_transfer_with_reason` and require `entry.peer.id == peer_id` for peer-originated cancellation; keep local cancellation separate. Scope duplicate-ID checks to the peer where practical.

## 10. Lock PIN stored in plaintext and weakly validated / not rate-limited

- **Status:** Fixed. PINs must be 4-12 ASCII digits; only a salted PBKDF2-HMAC-SHA256 hash (100k iterations, constant-time ring verification) is stored, legacy plaintext PINs are migrated/zeroized on load, temporary PIN strings are zeroized, and failed remote lock attempts trigger per-peer exponential backoff capped at 30 seconds. OS keychain storage was not added.
- **Severity:** Low
- **Effort:** Medium (0.5-1 day)
- **Locations:**
  - `settings.rs:21, 74-86, 103-109` — PIN stored verbatim in `settings.json` (`0600`)
  - `actions.rs:77-85` — only checks nonempty/≤64 bytes/no control chars; accepts 1-character non-digit PINs
  - `engine/actions.rs:129-142` — wrong-PIN attempts are rejected with no delay, lockout, or rate limit
- **Trigger:** Anyone able to read `settings.json` (backup, snapshot, same-user process) obtains the PIN. A paired peer granted `PERM_LOCK` can brute-force a short PIN at network speed. The PIN is also kept in memory as a plain `String`.
- **Fix:** Store a salted slow hash (Argon2/PBKDF2/scrypt) instead of plaintext, compare in constant time, and zeroize temporaries. Require a minimum numeric PIN length. Add exponential backoff/lockout on failed remote lock attempts. Consider OS keychain storage.

## 11. Wayland clipboard adapter buffers unbounded local clipboard content

- **Status:** Fixed. The `wl-paste --watch` reader now uses a bounded line reader that caps at the base64-encoded clipboard limit and discards oversized lines without buffering; the startup selection read uses a capped pipe read and kills/discards the child if it exceeds the limit.
- **Severity:** Low
- **Effort:** Small (0.5 day)
- **Location:** `mghub-linux/src/clipboard.rs:189-218, 256-268`
- **Trigger:** Any local application places very large content on the clipboard. `BufReader::new(stdout).lines()` allocates the entire base64-encoded line before checking `MAX_CLIPBOARD_BYTES` at line 212; `read_wayland_text()` uses `Command::output()`, buffering all `wl-paste` stdout without a limit. Large selections can spike memory or OOM the desktop process.
- **Fix:** Read output incrementally through a bounded reader/`take(limit)` and terminate the child once the cap is exceeded; avoid unbounded `.lines()`; cap and discard the startup selection read as well.

## 12. `notify-send` fallback allows option injection via peer-controlled text

- **Status:** Fixed. The `notify-send` fallback now inserts `--` before the positional summary/body arguments, and all formatted notification text is stripped of control/format characters with whitespace collapsed before display through either zbus or `notify-send`.
- **Severity:** Low
- **Effort:** Trivial (15-30 min)
- **Location:** `mghub-linux/src/notifications.rs:53-61, 66-80`
- **Trigger:** When the D-Bus notification call fails, the fallback runs `notify-send <summary> <body>` without `--`. `summary`/`body` include peer-controlled `app`, `app_name`, `title`, or `body`; a value beginning with `-` can be parsed as a `notify-send` option. Requires the D-Bus path to fail; this is option injection, not shell command execution.
- **Fix:** Insert `--` before positional summary/body arguments (or reject/prefix leading `-`) and strip control/escape characters from displayed notification text.

## 13. Firewall helper accepts state path/helper path from environment (hardening)

- **Status:** Fixed. The production helper always uses the compiled-in state path and ignores `MGHUB_FIREWALL_STATE`; the unprivileged app's `MGHUB_FIREWALL_HELPER` override is gated to `#[cfg(test)]`; the helper fsyncs the state directory after rename.
- **Severity:** Low
- **Effort:** Trivial (15-30 min)
- **Location:** `core/crates/mghub-firewall-helper/src/main.rs:48-52`; related unprivileged test seam in `core/crates/mghub-linux/src/wifi_trust.rs:180-184`
- **Trigger:** The root helper reads `MGHUB_FIREWALL_STATE` as the state file path. Normal `pkexec` sanitizes the environment, so unprivileged callers cannot inject it through polkit; however, a wrapper/sudo invocation that preserves environment variables could point the root-owned helper at an arbitrary state path. The unprivileged app also honors `MGHUB_FIREWALL_HELPER`, letting the environment choose which executable the app launches.
- **Fix:** Hard-code `DEFAULT_STATE_PATH` in the production binary and keep custom paths only in `execute()` tests. Gate `MGHUB_FIREWALL_STATE` and `MGHUB_FIREWALL_HELPER` behind `#[cfg(test)]` or remove them from release builds. Also fsync the parent directory after the helper state rename for durability.

## 14. Final transfer rename can overwrite a destination created after collision check (TOCTOU)

- **Status:** Fixed. The receiver commits its partial file with a no-replace `renameat2` (`rustix::fs::renameat_with` with `RENAME_NOREPLACE`) and retries collision-suffix candidates on `EEXIST`, so an existing destination is never overwritten; the final committed path is returned and reflected in transfer state. Tests cover both a pre-existing destination and a destination created after selection.
- **Severity:** Low
- **Effort:** Small (1-2 hours)
- **Location:** `core/crates/mghub-core/src/transfer.rs:110-135` (`pick_destination`), `core/crates/mghub-core/src/transfer.rs:425` (`tokio::fs::rename`), called via `core/crates/mghub-core/src/engine/file_transfer.rs:544`
- **Trigger:** When accepting an incoming offer, `pick_destination` checks `candidate.exists()` and compares against paths reserved by other in-app receives, then returns the path. The receive task later calls `tokio::fs::rename(&temp_path, final_path)`, which on Unix atomically replaces an existing destination. Any file or symlink created at `final_path` between destination selection and final rename (by the user, another local app, or a race with a local process) is silently overwritten. Another mghub receive is prevented by the reserved-path list, but the filesystem itself is not reserved.
- **Fix:** Reserve the final path atomically. After the hash verifies, use a no-replace rename (`renameat2` with `RENAME_NOREPLACE`, or `link` + unlink) and on `EEXIST` choose the next suffix and retry rather than replacing the destination. Alternatively create a placeholder with `create_new` at selection time, but still verify it was not replaced before publishing.

## 15. Incoming file names may start with `.` (hidden files accepted)

- **Status:** Fixed. `validate_file_name` rejects any name beginning with `.` in addition to `.`/`..`, path separators, NUL/control characters, and overlength names; tests cover `.bashrc`, `.profile`, and `.config`. Generated `.mghub-<id>.part` temporary names stay internal to `partial_path`.
- **Severity:** Low
- **Effort:** Trivial (15-30 min)
- **Location:** `core/crates/mghub-core/src/transfer.rs:40-54` (`validate_file_name`), used by offer validation at `core/crates/mghub-core/src/engine/file_transfer.rs:594`
- **Trigger:** A paired peer with `PERM_FILES` sends a valid offer whose `file_name` is a dotfile such as `.bashrc`, `.profile`, or `.config`. `validate_file_name` rejects only exact `.`/`..`, path separators, NUL/control characters, and overlong names; it accepts a leading `.`. If the user accepts the transfer into a directory where that name does not already exist (for example their home directory or `~/incoming`), the result is a hidden file that is not shown by default in many file managers and can be overlooked. Existing files are not overwritten because `pick_destination` adds a suffix, so this is concealment/planting of hidden files rather than arbitrary overwrite.
- **Fix:** Reject names beginning with `.` (and optionally trailing dots/spaces) in `validate_file_name` for peer-supplied destination names. Keep generated temporary names (for example `.mghub-<id>.part`) internal to `partial_path`, which does not rely on `validate_file_name`.

## 16. Blocking filesystem calls on Tokio/supervisor paths

- **Status:** Fixed. Destination preparation (`create_dir_all`, directory metadata, collision selection, free-space check) moved out of the supervisor actor into the receiving task on the blocking pool before accepting the offer. `receive_file_over` now runs `statvfs`, partial-file creation, cleanup removal, and the no-replace commit through `spawn_blocking`, and `PartialFileGuard::drop` offloads removal to the blocking pool. The supervisor actor no longer performs blocking filesystem I/O on transfer paths.
- **Severity:** Low
- **Effort:** Small-Medium (0.5 day)
- **Locations:**
  - `core/crates/mghub-core/src/engine/file_transfer.rs:533-536` — `std::fs::create_dir_all` and `std::fs::metadata` run inline in the supervisor actor while resolving a receive destination
  - `core/crates/mghub-core/src/transfer.rs:110-135` and `164-193` — sync `Path::exists`/metadata in `pick_destination` and `create_partial_file`
  - `core/crates/mghub-core/src/transfer.rs:72-88` — synchronous `rustix::fs::statvfs` via `ensure_free_space`, called at `transfer.rs:404` from the async receive task
  - `core/crates/mghub-core/src/transfer.rs:169-175` — `PartialFileGuard::drop` calls synchronous `std::fs::remove_file` during async task cleanup/abort
- **Trigger:** A local user accepts an incoming file into a slow, hung, or remote filesystem (NFS/FUSE/smb). The synchronous metadata, `statvfs`, `open`, and cleanup operations block the single supervisor actor or a Tokio worker thread, freezing all other node work (heartbeats, control messages, timers, UI state) for the duration. The supervisor path is also exercised on every acceptance, so a remote peer can repeatedly trigger it whenever the user accepts offers to such a location.
- **Fix:** Use `tokio::fs` APIs (or `tokio::task::spawn_blocking` / `block_in_place`) for all destination-side filesystem operations reachable from async tasks and the supervisor. Move destination validation and directory creation into the receive task or a blocking pool before responding/starting work, and perform partial-file cleanup in a blocking context. Keep the supervisor actor free of blocking I/O.

## 17. External commands resolved through `PATH` (privileged helper and desktop adapters; hardening)

- **Status:** Fixed. The privileged helper accepts only the allowlisted logical names `firewall-cmd` and `nmcli`, resolving them to fixed absolute paths under `/usr/bin`, `/usr/sbin`, `/bin`, or `/sbin` and passing a fixed child `PATH`; all other program names are refused. The Linux adapters resolve external tools through the new `commands` module against fixed system directories with a fixed child `PATH`, never the inherited process `PATH`; `pkexec` and helper paths remain fixed absolute paths in release builds.
- **Severity:** Low (defense-in-depth; no direct privilege escalation under normal `pkexec`/desktop launch)
- **Effort:** Small (1-2 hours)
- **Locations:**
  - `core/crates/mghub-firewall-helper/src/lib.rs:49-55, 267-273` — root helper runs `Command::new("firewall-cmd")` and `Command::new("nmcli")` by bare name
  - `core/crates/mghub-linux/src/wifi_trust.rs:169-214, 238-243` — `command_exists` and `Command::new` use the process `PATH` for `systemctl`, `pgrep`, `nmcli`, and `firewall-cmd`
  - `core/crates/mghub-linux/src/urls.rs:30-33`, `core/crates/mghub-linux/src/transfer_actions.rs:93`, `core/crates/mghub-linux/src/notifications.rs:58`, `core/crates/mghub-linux/src/clipboard.rs:194, 332, 357`, `core/crates/mghub-linux/src/lock.rs:91`, `core/crates/mghub-linux/src/find_alert.rs:92-101` — bare-name `xdg-open`, `notify-send`, `wl-paste`, `wl-copy`, `loginctl`, `xdg-screensaver`, and sound players
- **Trigger:** `pkexec` resets `PATH` to a safe system list plus the target user's home `bin` (`/usr/sbin:/usr/bin:/sbin:/bin:/root/bin` for root), so the root helper normally resolves expected system binaries. However, if the helper is launched outside `pkexec` by a wrapper/sudo configuration that preserves a caller-controlled `PATH`, or if the root home `bin` directory is modified, the bare command names execute attacker-chosen binaries as root. The unprivileged desktop adapters similarly resolve peer-triggered `xdg-open` and related tools from the session `PATH`; this is normally same-user only, but it weakens command integrity and makes a malicious inherited `PATH` able to intercept remote-triggered actions.
- **Fix:** In the privileged helper, resolve tools to fixed absolute paths (for example `/usr/bin/firewall-cmd`, `/usr/bin/nmcli`) or set a hardcoded trusted `PATH` before spawning and validate the resolved path. In the unprivileged adapters, prefer absolute paths for system tools and fall back to a fixed search list rather than arbitrary caller `PATH` entries.

---

## Checked Areas That Looked Sound

- **TLS/pinning:** rustls verifiers intentionally accept any certificate at the TLS layer, but trusted connections verify `peer_pin` against the trust store before promotion; data connections verify the pending transfer/stream pin; pairing checks QR pin and nonce where present.
- **Protocol framing:** `read_message` validates length before allocation and caps at 1 MiB; chunk streams validate chunk length before reading and bound it by remaining declared file size.
- **Transfer file paths:** `validate_file_name` rejects empty/overlong names, separators, NUL/control characters, `.` and `..`; destinations use `create_new` partial files with `0600` and a drop guard; checksum trailer verified before rename.
- **Streaming caps:** audio packets ≤4000 bytes, video frames ≤8 MiB, dimensions bounded, jitter buffer bounded at 25 packets, media sink queues bounded with `try_send` drop behavior.
- **Permissions:** clipboard, notifications, files, lock, find, URL, audio, screen, and status paths check live trust-record permission bits; clipboard and remote lock default off.
- **Unsafe/concurrency:** no `unsafe` in production code; no `std::sync` guard held across `.await`; `streaming.rs` locks are scoped synchronously before cloning senders/listeners.
- **Adapters:** URL validation enforces HTTP(S), rejects credentials/whitespace/control chars; external commands use separate argv without a shell; `xdg-open` receives validated URLs or core-generated local paths; the `wl-paste --watch` shell command is a fixed constant string.
- **Firewall helper:** UUID syntax validation, operation allowlist, euid-0 check, fixed firewalld commands, and nonce `create_new` + `0600` + rename state writes are implemented; the raw state/helper environment overrides are removed from release builds and the state directory is fsynced after rename.
- **State writes:** `write_atomic` uses `create_new` temp files with explicit mode and rename; trust/settings are single-writer through the `Supervisor` actor.

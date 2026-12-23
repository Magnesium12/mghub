//! Streaming file transfer helpers.
//!
//! File bytes never travel on the control connection. After a receiver accepts
//! a [`crate::protocol::TransferOffer`], the sender dials a **dedicated** TLS
//! connection and sends:
//!
//! 1. [`crate::protocol::Message::TransferOpen`] (identifies the transfer),
//! 2. raw chunks: `u32` big-endian length followed by that many bytes
//!    (at most [`CHUNK_SIZE`] = 1 MiB per chunk),
//! 3. one final CBOR [`crate::protocol::Message::TransferComplete`] trailer
//!    carrying the SHA-256 of everything sent.
//!
//! The receiver hashes the bytes as they arrive, writes to a hidden partial
//! file in the destination directory, verifies the trailer hash, and only then
//! renames the file into place. A failed or cancelled transfer removes its
//! partial file through [`PartialFileGuard`].

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use rustix::fs::{renameat_with, RenameFlags, CWD};
use rustix::io::Errno;
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::time::timeout;

use crate::config::transfer as cfg;
use crate::error::{Error, Result};
use crate::protocol::{read_message, write_message, Message, TransferComplete};

/// Payload size of one file-data chunk (1 MiB).
pub const CHUNK_SIZE: usize = 1024 * 1024;

/// Maximum accepted file-name length in bytes (typical filesystem limit).
const MAX_FILE_NAME_LEN: usize = cfg::MAX_FILE_NAME_LEN;

/// Check that a peer-supplied file name is a plain name, not a path.
///
/// Receivers must never let a peer write outside the chosen destination
/// directory, so separators, dot segments, hidden dotfiles and control
/// characters are rejected rather than silently rewritten.
pub fn validate_file_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > MAX_FILE_NAME_LEN {
        return Err(Error::InvalidInput("file name is empty or too long".into()));
    }
    if name.starts_with('.')
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.chars().any(|c| c.is_control())
    {
        return Err(Error::InvalidInput(format!("invalid file name {name:?}")));
    }
    Ok(())
}

/// Reject file sizes above the configured maximum.
///
/// Offers carry a peer-declared size; bounding it prevents a peer from
/// reserving unbounded space or streaming indefinitely.
pub fn validate_file_size(file_size: u64) -> Result<()> {
    if file_size > cfg::MAX_FILE_SIZE {
        return Err(Error::InvalidInput(format!(
            "file size {file_size} exceeds maximum {}",
            cfg::MAX_FILE_SIZE
        )));
    }
    Ok(())
}

/// Bytes currently available to unprivileged writers on the filesystem
/// containing `path`.
pub fn available_disk_space(path: &Path) -> Result<u64> {
    let stats = rustix::fs::statvfs(path).map_err(|e| Error::Io(e.into()))?;
    Ok(stats.f_bavail.saturating_mul(stats.f_frsize))
}

/// Check that `path`'s filesystem can hold `needed` more bytes without
/// consuming the configured safety margin.
pub fn ensure_free_space(path: &Path, needed: u64) -> Result<()> {
    let required = needed.saturating_add(cfg::DISK_SPACE_MARGIN);
    let available = available_disk_space(path)?;
    if available < required {
        return Err(Error::InvalidInput(format!(
            "not enough free disk space: need {required} bytes, {available} available"
        )));
    }
    Ok(())
}

/// Accept only bounded ids made of letters, digits, `-` and `_`.
///
/// Transfer ids are used in hidden partial-file names on the receiver, so a
/// peer-supplied id must never contain path separators or dots.
pub fn validate_transfer_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > cfg::MAX_TRANSFER_ID_LEN
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(Error::InvalidInput("invalid transfer id".into()));
    }
    Ok(())
}

/// Pick a destination path inside `dir` without overwriting an existing file
/// (or a path already reserved by another active receive).
///
/// Collisions get a `" (1)"`, `" (2)"`, … suffix before the extension.
pub fn pick_destination(dir: &Path, file_name: &str, reserved: &[PathBuf]) -> PathBuf {
    for n in 0..cfg::MAX_COLLISION_SUFFIX {
        let candidate = collision_candidate(dir, file_name, n);
        if !candidate.exists() && !reserved.contains(&candidate) {
            return candidate;
        }
    }
    // Practically unreachable; still stay inside `dir` and avoid overwriting.
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name);
    dir.join(format!(
        "{stem}-{}",
        crate::util::random_device_id()
    ))
}

/// Candidate name for collision index `n` (`0` is the original name).
fn collision_candidate(dir: &Path, file_name: &str, n: u32) -> PathBuf {
    if n == 0 {
        return dir.join(file_name);
    }
    let path = Path::new(file_name);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(file_name);
    let ext = path.extension().and_then(|s| s.to_str());
    let name = match ext {
        Some(ext) => format!("{stem} ({n}).{ext}"),
        None => format!("{stem} ({n})"),
    };
    dir.join(name)
}

/// Synchronous destination preparation for a receive.
///
/// Call this only from a blocking context (for example inside
/// `tokio::task::spawn_blocking`): it creates the destination directory,
/// verifies it is a directory, picks a non-colliding name and checks free
/// space.
pub fn prepare_destination(
    default_dir: &Path,
    save_dir: Option<&Path>,
    file_name: &str,
    reserved: &[PathBuf],
    file_size: u64,
) -> Result<PathBuf> {
    let dir = save_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| default_dir.join("incoming"));
    std::fs::create_dir_all(&dir)
        .map_err(|e| Error::InvalidInput(format!("cannot create {}: {e}", dir.display())))?;
    let metadata = std::fs::metadata(&dir)
        .map_err(|e| Error::InvalidInput(format!("cannot use {}: {e}", dir.display())))?;
    if !metadata.is_dir() {
        return Err(Error::InvalidInput(format!(
            "{} is not a directory",
            dir.display()
        )));
    }
    let final_path = pick_destination(&dir, file_name, reserved);
    let space_dir = final_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    ensure_free_space(space_dir, file_size)?;
    Ok(final_path)
}

/// Hidden temporary path used while a receive is in progress. It depends only
/// on the transfer id so long destination names cannot exceed filesystem
/// limits, and sits in the destination directory so the final rename is atomic.
pub fn partial_path(final_path: &Path, transfer_id: &str) -> PathBuf {
    let parent = final_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    parent.join(format!(".mghub-{transfer_id}.part"))
}

/// Lowercase hexadecimal SHA-256 digest.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex_digest(&Sha256::digest(bytes))
}

/// Removes the partial file on every error/cancellation path unless disarmed
/// after a successful rename.
struct PartialFileGuard {
    path: Option<PathBuf>,
}

impl PartialFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }

    fn take(&mut self) -> Option<PathBuf> {
        self.path.take()
    }
}

impl Drop for PartialFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            // Task cancellation/abort can drop the guard on an async worker.
            // Offload removal to the blocking pool when a runtime is available
            // so cleanup never blocks a Tokio worker.
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let _ = handle.spawn_blocking(move || {
                    let _ = std::fs::remove_file(path);
                });
            } else {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

async fn remove_partial(path: PathBuf) {
    let _ = tokio::task::spawn_blocking(move || {
        let _ = std::fs::remove_file(path);
    })
    .await;
}

fn join_blocking_error(error: tokio::task::JoinError) -> Error {
    Error::Internal(format!("blocking filesystem task failed: {error}"))
}

async fn ensure_free_space_async(path: &Path, needed: u64) -> Result<()> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || ensure_free_space(&path, needed))
        .await
        .map_err(join_blocking_error)?
}

/// Create a fresh partial file with owner-only permissions on Unix.
///
/// Synchronous: call from a blocking context.
fn create_partial_file(path: &Path) -> Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    Ok(options.open(path)?)
}

/// Rename `temp_path` to `final_path` (or the next free collision suffix)
/// without ever replacing an existing destination.
///
/// `renameat2(RENAME_NOREPLACE)` closes the check-then-rename race: if the
/// chosen destination appeared after a previous `exists()` check, the rename
/// fails with `EEXIST` and we try the next suffix instead.
fn commit_no_replace(temp_path: &Path, final_path: &Path) -> Result<PathBuf> {
    let parent = final_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = final_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| Error::Internal("destination path has no file name".into()))?;

    for n in 0..cfg::MAX_COLLISION_SUFFIX {
        let candidate = collision_candidate(parent, file_name, n);
        match renameat_with(CWD, temp_path, CWD, &candidate, RenameFlags::NOREPLACE) {
            Ok(()) => return Ok(candidate),
            Err(error) if error == Errno::EXIST => continue,
            Err(error) => return Err(Error::Io(error.into())),
        }
    }
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name);
    let fallback = parent.join(format!(
        "{stem}-{}",
        crate::util::random_device_id()
    ));
    match renameat_with(CWD, temp_path, CWD, &fallback, RenameFlags::NOREPLACE) {
        Ok(()) => Ok(fallback),
        Err(error) => Err(Error::Io(error.into())),
    }
}

/// Write one length-prefixed file chunk.
async fn write_chunk<S: AsyncWrite + Unpin>(stream: &mut S, chunk: &[u8]) -> Result<()> {
    if chunk.is_empty() || chunk.len() > CHUNK_SIZE {
        return Err(Error::Internal(format!(
            "invalid chunk length {}",
            chunk.len()
        )));
    }
    stream.write_all(&(chunk.len() as u32).to_be_bytes()).await?;
    stream.write_all(chunk).await?;
    Ok(())
}

/// Read and validate the length prefix of one file chunk.
async fn read_chunk_len<S: AsyncRead + Unpin>(stream: &mut S) -> Result<usize> {
    let mut header = [0u8; 4];
    match stream.read_exact(&mut header).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Err(Error::Closed),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_be_bytes(header) as usize;
    if len == 0 || len > CHUNK_SIZE {
        return Err(Error::Protocol(format!("invalid chunk length {len}")));
    }
    Ok(len)
}

/// Read and send `file_size` bytes from `file` in chunk frames, hashing as we
/// go. Returns the SHA-256 hex digest of the bytes sent.
async fn send_chunks<S, F>(
    file: &mut tokio::fs::File,
    stream: &mut S,
    file_size: u64,
    on_progress: &mut F,
) -> Result<String>
where
    S: AsyncWrite + Unpin,
    F: FnMut(u64),
{
    let mut hasher = Sha256::new();
    let mut sent: u64 = 0;
    let mut buf = vec![0u8; buffer_len(file_size)];

    while sent < file_size {
        let remaining = file_size - sent;
        let want = remaining.min(CHUNK_SIZE as u64) as usize;
        let read = file.read(&mut buf[..want]).await?;
        if read == 0 {
            // The file shrank after the offer was sent; abort rather than lie
            // about the byte count in the completion trailer.
            return Err(Error::Protocol(format!(
                "source file ended early ({sent} of {file_size} bytes)"
            )));
        }
        hasher.update(&buf[..read]);
        timeout(cfg::IO_TIMEOUT, write_chunk(stream, &buf[..read]))
            .await
            .map_err(|_| Error::Timeout)??;
        sent += read as u64;
        on_progress(sent);
    }

    Ok(hex_digest(&hasher.finalize()))
}

/// Stream exactly `file_size` bytes from `path` followed by the checksum
/// trailer. Returns the SHA-256 hex digest of the bytes sent.
///
/// Writes only to `stream` (the caller owns dialing/opening it and sends
/// `TransferOpen` first on a real connection), so this is also directly
/// testable over a duplex pipe.
pub async fn send_file_over<S, F>(
    stream: &mut S,
    transfer_id: &str,
    path: &Path,
    file_size: u64,
    mut on_progress: F,
) -> Result<String>
where
    S: AsyncWrite + Unpin,
    F: FnMut(u64),
{
    validate_file_size(file_size)?;
    let mut file = tokio::fs::File::open(path).await?;
    let hash = send_chunks(&mut file, stream, file_size, &mut on_progress).await?;
    timeout(
        cfg::IO_TIMEOUT,
        write_message(
            stream,
            &Message::TransferComplete(TransferComplete {
                transfer_id: transfer_id.to_string(),
                sha256: hash.clone(),
            }),
        ),
    )
    .await
    .map_err(|_| Error::Timeout)??;
    timeout(cfg::IO_TIMEOUT, stream.flush())
        .await
        .map_err(|_| Error::Timeout)??;
    Ok(hash)
}

fn hex_digest(digest: &[u8]) -> String {
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Buffer size for a transfer. Empty files still allocate one byte so the
/// helper can be used unconditionally; the loop simply runs zero times.
fn buffer_len(file_size: u64) -> usize {
    CHUNK_SIZE.min(file_size.max(1) as usize)
}

/// Hash and write `file_size` bytes from `stream` into `file`.
///
/// Returns the SHA-256 hex digest of the bytes received. The sender's trailer
/// is *not* read here so the caller can fsync before accepting the checksum.
async fn receive_chunks<S, F>(
    stream: &mut S,
    file_size: u64,
    file: &mut tokio::fs::File,
    space_path: &Path,
    on_progress: &mut F,
) -> Result<String>
where
    S: AsyncRead + Unpin,
    F: FnMut(u64),
{
    let mut hasher = Sha256::new();
    let mut received: u64 = 0;
    let mut buf = vec![0u8; buffer_len(file_size)];

    while received < file_size {
        let remaining = file_size - received;
        ensure_free_space_async(space_path, remaining).await?;
        let len = timeout(cfg::IO_TIMEOUT, read_chunk_len(stream))
            .await
            .map_err(|_| Error::Timeout)??;
        // Reject an oversized chunk before reading it so a malicious sender
        // cannot force us to buffer more than the declared file size.
        if len as u64 > remaining {
            return Err(Error::Protocol(format!(
                "chunk exceeds declared file size ({len} > {remaining} remaining)"
            )));
        }
        timeout(cfg::IO_TIMEOUT, stream.read_exact(&mut buf[..len]))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::UnexpectedEof {
                    Error::Closed
                } else {
                    e.into()
                }
            })?;
        hasher.update(&buf[..len]);
        file.write_all(&buf[..len]).await?;
        received += len as u64;
        on_progress(received);
    }

    Ok(hex_digest(&hasher.finalize()))
}

/// Read the final CBOR trailer and check both id and checksum.
async fn verify_trailer<S: AsyncRead + Unpin>(
    stream: &mut S,
    transfer_id: &str,
    local_hash: &str,
) -> Result<()> {
    let message = timeout(cfg::IO_TIMEOUT, read_message(stream))
        .await
        .map_err(|_| Error::Timeout)??;
    match message {
        Message::TransferComplete(complete) => {
            if complete.transfer_id != transfer_id {
                return Err(Error::Protocol("transfer trailer id mismatch".into()));
            }
            if complete.sha256.len() != 64 || !complete.sha256.eq_ignore_ascii_case(local_hash) {
                return Err(Error::Protocol("sha256 checksum mismatch".into()));
            }
            Ok(())
        }
        _ => Err(Error::Protocol(
            "expected transfer completion trailer".into(),
        )),
    }
}

/// A verified received file and its final path. The path can differ from the
/// initially requested name when a collision appeared before the atomic commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceivedFile {
    pub sha256: String,
    pub path: PathBuf,
}

/// Receive exactly `file_size` bytes from `stream` into `final_path`.
///
/// Data lands in a partial file first; it is hashed while streaming and only
/// committed after the sender's trailer hash matches. The commit uses a
/// no-replace rename and may add a collision suffix if another file appeared
/// at the destination in the meantime. Returns the verified SHA-256 hex digest
/// and final path.
pub async fn receive_file_over<S, F>(
    stream: &mut S,
    transfer_id: &str,
    file_size: u64,
    final_path: &Path,
    mut on_progress: F,
) -> Result<ReceivedFile>
where
    S: AsyncRead + Unpin,
    F: FnMut(u64),
{
    validate_file_size(file_size)?;
    let parent = final_path
        .parent()
        .ok_or_else(|| Error::Internal("destination path has no parent".into()))?
        .to_path_buf();
    tokio::fs::create_dir_all(&parent).await?;
    ensure_free_space_async(&parent, file_size).await?;

    // The guard removes the hidden partial file on every early return or task
    // abort; it is disarmed only after the atomic no-replace commit succeeds.
    let temp_path = partial_path(final_path, transfer_id);
    let mut guard = PartialFileGuard::new(temp_path.clone());

    let result = async {
        let create_path = temp_path.clone();
        let std_file = tokio::task::spawn_blocking(move || create_partial_file(&create_path))
            .await
            .map_err(join_blocking_error)??;
        let mut file = tokio::fs::File::from_std(std_file);

        let local_hash =
            receive_chunks(stream, file_size, &mut file, &parent, &mut on_progress).await?;

        // Persist the bytes before exposing the file under its final name. If
        // we crash after commit, the file is durable; if we crash before, only
        // a removable partial file exists.
        file.flush().await?;
        file.sync_all().await?;
        drop(file);

        verify_trailer(stream, transfer_id, &local_hash).await?;

        let temp_for_commit = temp_path.clone();
        let final_for_commit = final_path.to_path_buf();
        let committed =
            tokio::task::spawn_blocking(move || commit_no_replace(&temp_for_commit, &final_for_commit))
                .await
                .map_err(join_blocking_error)??;
        Ok::<(String, PathBuf), Error>((local_hash, committed))
    }
    .await;

    match result {
        Ok((sha256, path)) => {
            guard.disarm();
            Ok(ReceivedFile { sha256, path })
        }
        Err(error) => {
            if let Some(path) = guard.take() {
                remove_partial(path).await;
            }
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::TransferComplete;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mghub-transfer-{tag}-{}",
            crate::util::random_device_id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn rejects_path_traversal_names() {
        assert!(validate_file_name("photo.jpg").is_ok());
        assert!(validate_file_name("").is_err());
        assert!(validate_file_name(".").is_err());
        assert!(validate_file_name("..").is_err());
        assert!(validate_file_name("../secret").is_err());
        assert!(validate_file_name("a/b").is_err());
        assert!(validate_file_name("a\\b").is_err());
    }

    #[test]
    fn rejects_hidden_dotfile_names() {
        for name in [".bashrc", ".profile", ".config", ".mghub-id.part"] {
            assert!(validate_file_name(name).is_err(), "{name} was accepted");
        }
        assert!(validate_file_name("notes.txt").is_ok());
        assert!(validate_file_name("a.b.c").is_ok());
    }

    #[test]
    fn rejects_oversized_file_sizes_and_insufficient_disk_space() {
        assert!(validate_file_size(0).is_ok());
        assert!(validate_file_size(cfg::MAX_FILE_SIZE).is_ok());
        assert!(validate_file_size(cfg::MAX_FILE_SIZE + 1).is_err());
        assert!(ensure_free_space(std::env::temp_dir().as_path(), u64::MAX).is_err());
    }

    #[tokio::test]
    async fn receive_rejects_oversized_declared_file_before_touching_disk() {
        let dir = temp_dir("oversize");
        let dest = dir.join("huge.bin");
        let (_writer, mut reader) = tokio::io::duplex(64);
        let result = receive_file_over(
            &mut reader,
            "oversize",
            cfg::MAX_FILE_SIZE + 1,
            &dest,
            |_| {},
        )
        .await;
        assert!(matches!(result, Err(Error::InvalidInput(_))));
        assert!(!dest.exists());
        assert!(!partial_path(&dest, "oversize").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rejects_unsafe_transfer_ids() {
        assert!(validate_transfer_id("3f6a9b1c-2e4d-4c5f-8a7b-9c0d1e2f3a4b").is_ok());
        assert!(validate_transfer_id("").is_err());
        assert!(validate_transfer_id("../escape").is_err());
        assert!(validate_transfer_id("a/b").is_err());
        assert!(validate_transfer_id("id with spaces").is_err());
    }

    #[test]
    fn picks_non_colliding_destination() {
        let dir = temp_dir("pick");
        std::fs::write(dir.join("report.txt"), b"old").unwrap();
        let chosen = pick_destination(&dir, "report.txt", &[]);
        assert_eq!(chosen.file_name().unwrap(), "report (1).txt");
        let reserved = vec![chosen.clone()];
        let next = pick_destination(&dir, "report.txt", &reserved);
        assert_eq!(next.file_name().unwrap(), "report (2).txt");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn commit_never_replaces_destination_created_after_pick() {
        let dir = temp_dir("commit-race");
        let picked = pick_destination(&dir, "report.txt", &[]);
        let temp = dir.join(".mghub-race.part");
        std::fs::write(&temp, b"incoming").unwrap();
        // Simulate a local writer creating the picked name after selection.
        std::fs::write(&picked, b"local").unwrap();

        let committed = commit_no_replace(&temp, &picked).unwrap();

        assert_eq!(committed.file_name().unwrap(), "report (1).txt");
        assert_eq!(std::fs::read(&picked).unwrap(), b"local");
        assert_eq!(std::fs::read(&committed).unwrap(), b"incoming");
        assert!(!temp.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn streams_file_with_checksum() {
        let dir = temp_dir("roundtrip");
        let source = dir.join("input.bin");
        // More than two chunks exercises loop splitting and a short final chunk.
        let size = CHUNK_SIZE * 2 + 1234;
        let data: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
        std::fs::write(&source, &data).unwrap();
        let dest = dir.join("received.bin");

        let (mut writer, mut reader) = tokio::io::duplex(64 * 1024);
        let send_path = source.clone();
        let sender = tokio::spawn(async move {
            send_file_over(&mut writer, "t1", &send_path, size as u64, |_| {})
                .await
                .unwrap()
        });

        let mut progress = Vec::new();
        let received = receive_file_over(&mut reader, "t1", size as u64, &dest, |b| {
            progress.push(b)
        })
        .await
        .unwrap();
        let received_hash = received.sha256;
        let sent_hash = sender.await.unwrap();

        assert_eq!(sent_hash, received_hash);
        assert_eq!(sent_hash, sha256_hex(&data));
        assert_eq!(received.path, dest);
        assert_eq!(std::fs::read(&dest).unwrap(), data);
        assert_eq!(*progress.last().unwrap(), size as u64);
        assert!(!partial_path(&dest, "t1").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn receive_never_overwrites_existing_destination() {
        let dir = temp_dir("no-overwrite");
        let dest = dir.join("report.txt");
        std::fs::write(&dest, b"older local file").unwrap();
        let content = b"incoming bytes must get their own name";
        let (mut writer, mut reader) = tokio::io::duplex(4096);
        write_chunk(&mut writer, content).await.unwrap();
        write_message(
            &mut writer,
            &Message::TransferComplete(TransferComplete {
                transfer_id: "no-overwrite".into(),
                sha256: sha256_hex(content),
            }),
        )
        .await
        .unwrap();

        let received = receive_file_over(
            &mut reader,
            "no-overwrite",
            content.len() as u64,
            &dest,
            |_| {},
        )
        .await
        .unwrap();

        assert_eq!(std::fs::read(&dest).unwrap(), b"older local file");
        assert_ne!(received.path, dest);
        assert_eq!(
            received.path.file_name().unwrap().to_str().unwrap(),
            "report (1).txt"
        );
        assert_eq!(std::fs::read(&received.path).unwrap(), content);
        assert!(!partial_path(&dest, "no-overwrite").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn rejects_bad_checksum_and_cleans_partial() {
        let dir = temp_dir("badhash");
        let dest = dir.join("out.bin");
        let (mut writer, mut reader) = tokio::io::duplex(1024);
        tokio::spawn(async move {
            write_chunk(&mut writer, b"hello").await.unwrap();
            let bad = "0".repeat(64);
            write_message(
                &mut writer,
                &Message::TransferComplete(TransferComplete {
                    transfer_id: "t2".into(),
                    sha256: bad,
                }),
            )
            .await
            .unwrap();
        });

        let result = receive_file_over(&mut reader, "t2", 5, &dest, |_| {}).await;
        assert!(matches!(result, Err(Error::Protocol(_))));
        assert!(!dest.exists());
        assert!(!partial_path(&dest, "t2").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn receive_times_out_on_stalled_chunk_and_cleans_partial() {
        let dir = temp_dir("stall-chunk");
        let dest = dir.join("stalled.bin");
        let (_writer, mut reader) = tokio::io::duplex(64);

        let result = receive_file_over(&mut reader, "stall-chunk", 16, &dest, |_| {}).await;
        assert!(matches!(result, Err(Error::Timeout)));
        assert!(!dest.exists());
        assert!(!partial_path(&dest, "stall-chunk").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn receive_times_out_on_missing_trailer_and_cleans_partial() {
        let dir = temp_dir("stall-trailer");
        let dest = dir.join("empty.bin");
        let (_writer, mut reader) = tokio::io::duplex(64);

        let result = receive_file_over(&mut reader, "stall-trailer", 0, &dest, |_| {}).await;
        assert!(matches!(result, Err(Error::Timeout)));
        assert!(!dest.exists());
        assert!(!partial_path(&dest, "stall-trailer").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn send_times_out_when_peer_stops_reading() {
        let dir = temp_dir("stall-send");
        let source = dir.join("input.bin");
        let data: Vec<u8> = (0..4096).map(|i| (i % 251) as u8).collect();
        std::fs::write(&source, &data).unwrap();

        let (mut writer, _reader) = tokio::io::duplex(1);
        let result = send_file_over(&mut writer, "stall-send", &source, data.len() as u64, |_| {})
            .await;
        assert!(matches!(result, Err(Error::Timeout)));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

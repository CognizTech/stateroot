//! First-class peer attachments: actual file bytes, never message text chunks.
//!
//! Bytes live in a private content-addressed store beside the receiving
//! mailbox under `.stateroot/local/`. Portable snapshots never include that
//! tree. Message metadata carries only a safe basename, size, digest,
//! content reference and UTC expiry — never the sender's absolute path.

use super::Message;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// Maximum attachments on one peer message.
pub const MAX_ATTACHMENTS: usize = 8;
/// Maximum bytes for one attachment.
pub const MAX_ATTACHMENT_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum combined attachment bytes on one message.
pub const MAX_TOTAL_BYTES: u64 = 32 * 1024 * 1024;
/// How long materialized bytes remain fetchable.
pub const VALIDITY_DAYS: i64 = 7;
/// Per receiving-mailbox store bound, including live blobs.
pub const MAX_STORE_BYTES: u64 = 256 * 1024 * 1024;

const STORE_DIR: &str = "attachments";
const MAX_REFERENCE_LEN: usize = 1024;

/// Public attachment metadata stored on a peer message.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
    pub reference: String,
    pub expires_at: String,
}

/// Bytes prepared from a sender file. The original path is never retained.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreparedAttachment {
    name: String,
    bytes: Vec<u8>,
    sha256: String,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

fn hex_sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_reference(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_REFERENCE_LEN
        && value
            .chars()
            .all(|ch| !ch.is_control() && !ch.is_whitespace())
}

fn legacy_reference_matches(item: &Attachment) -> bool {
    !item.reference.starts_with("sha256:") || item.reference == format!("sha256:{}", item.sha256)
}

fn bad_display_char(ch: char) -> bool {
    ch.is_control() || matches!(ch, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Replace control characters so a stored name cannot reshape a terminal.
pub fn display_name(name: &str) -> String {
    name.chars()
        .map(|ch| if bad_display_char(ch) { '\u{FFFD}' } else { ch })
        .collect()
}

/// A stored attachment name must already be a single safe path component.
pub fn is_safe_basename(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." || name.len() > 255 {
        return false;
    }
    if name.contains('/') || name.contains('\\') || name.contains('\0') {
        return false;
    }
    !name.chars().any(bad_display_char)
}

fn basename_of(path: &Path) -> io::Result<String> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("attachment path has no UTF-8 file name"))?;
    if !is_safe_basename(name) {
        return Err(invalid(
            "attachment name must be a safe basename without path separators or controls",
        ));
    }
    Ok(name.to_owned())
}

fn open_nofollow_read(path: &Path) -> io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    options.open(path)
}

fn read_regular_nofollow(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Err(invalid("attachment source must not be a symlink"));
    }
    if !meta.is_file() {
        return Err(invalid("attachment source must be a regular file"));
    }
    if meta.len() > max {
        return Err(invalid(format!(
            "attachment exceeds the {max} byte per-file limit"
        )));
    }
    let file = open_nofollow_read(path)?;
    let opened = file.metadata()?;
    if !opened.is_file() {
        return Err(invalid("attachment source must be a regular file"));
    }
    if opened.len() > max {
        return Err(invalid(format!(
            "attachment exceeds the {max} byte per-file limit"
        )));
    }
    let mut bytes = Vec::new();
    (&file).take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(invalid(format!(
            "attachment exceeds the {max} byte per-file limit"
        )));
    }
    if bytes.len() as u64 != opened.len()
        || file.metadata()?.modified().ok() != opened.modified().ok()
    {
        return Err(invalid("attachment changed while reading"));
    }
    Ok(bytes)
}

/// Read sender files into memory. Directories, symlinks and oversized files
/// are refused. Only the basename is kept.
pub fn prepare_paths(paths: &[PathBuf]) -> io::Result<Vec<PreparedAttachment>> {
    if paths.len() > MAX_ATTACHMENTS {
        return Err(invalid(format!(
            "a peer message can attach at most {MAX_ATTACHMENTS} files"
        )));
    }
    let mut prepared = Vec::with_capacity(paths.len());
    let mut total = 0_u64;
    for path in paths {
        let name = basename_of(path)?;
        let bytes = read_regular_nofollow(path, MAX_ATTACHMENT_BYTES)?;
        total = total.saturating_add(bytes.len() as u64);
        if total > MAX_TOTAL_BYTES {
            return Err(invalid(format!(
                "attachments exceed the {MAX_TOTAL_BYTES} byte total limit"
            )));
        }
        let sha256 = hex_sha256(&bytes);
        prepared.push(PreparedAttachment {
            name,
            bytes,
            sha256,
        });
    }
    Ok(prepared)
}

fn parse_utc(value: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|stamp| stamp.with_timezone(&chrono::Utc))
        .filter(|_| value.ends_with('Z') || value.contains("+00:00"))
}

/// v1 attachment metadata shape, independent of local size and count limits.
/// Opaque references may use colons or slashes; they are never treated as
/// paths or URLs.
pub fn valid_metadata(item: &Attachment) -> bool {
    is_safe_basename(&item.name)
        && valid_sha256(&item.sha256)
        && valid_reference(&item.reference)
        && legacy_reference_matches(item)
        && parse_utc(&item.expires_at).is_some()
}

pub fn valid_metadata_list(items: &[Attachment]) -> bool {
    items.iter().all(valid_metadata)
}

pub fn valid_attachment(item: &Attachment) -> bool {
    valid_metadata(item) && item.bytes <= MAX_ATTACHMENT_BYTES
}

pub fn valid_list(items: &[Attachment]) -> bool {
    if items.len() > MAX_ATTACHMENTS {
        return false;
    }
    let mut total = 0_u64;
    for item in items {
        if !valid_attachment(item) {
            return false;
        }
        total = total.saturating_add(item.bytes);
        if total > MAX_TOTAL_BYTES {
            return false;
        }
    }
    true
}

/// Retry intent is the ordered names, sizes and digests. Expiry is assigned
/// once at first publication and reused afterwards.
pub fn same_intent(stored: &[Attachment], prepared: &[PreparedAttachment]) -> bool {
    stored.len() == prepared.len()
        && stored.iter().zip(prepared).all(|(item, source)| {
            item.name == source.name
                && item.bytes == source.bytes.len() as u64
                && item.sha256 == source.sha256
        })
}

fn store_dir(mailbox: &Path) -> PathBuf {
    mailbox.join(STORE_DIR)
}

fn blob_path(mailbox: &Path, sha256: &str) -> PathBuf {
    store_dir(mailbox).join(sha256)
}

fn is_sha256_name(name: &str) -> bool {
    valid_sha256(name)
}

// The digest addresses local storage. A separate, randomly assigned ID
// identifies this recipient's copy. Never open a path from a reference.
// The caller holds the mailbox lock until the message has been committed.
fn local_reference(mailbox: &Path, sha256: &str, create: bool) -> io::Result<Option<String>> {
    if !valid_sha256(sha256) {
        return Err(invalid("invalid local content digest"));
    }
    let path = blob_path(mailbox, sha256).with_extension("ref");
    let token = match read_regular_nofollow(&path, 16) {
        Ok(bytes) => Uuid::from_slice(&bytes).map_err(|_| invalid("invalid attachment binding"))?,
        Err(error) if error.kind() == io::ErrorKind::NotFound && create => {
            let token = Uuid::new_v4();
            write_exclusive(&path, token.as_bytes())?;
            token
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    Ok(Some(format!("native:{}", token.simple())))
}

/// Called after checking the addressed delivery. Only a previously published
/// local reference resolves here. Cloud references are data for their issuer.
pub(super) fn is_local_reference(mailbox: &Path, item: &Attachment) -> io::Result<bool> {
    if item.reference == format!("sha256:{}", item.sha256) {
        return Ok(true); // Pre-manifest local receipt.
    }
    if !item.reference.starts_with("native:") {
        return Ok(false);
    }
    Ok(local_reference(mailbox, &item.sha256, false)?.as_deref() == Some(item.reference.as_str()))
}

// No caller-provided content ever becomes a store path. Validate the
// directory before scanning (particularly before removing expired blobs).
fn check_store(mailbox: &Path) -> io::Result<()> {
    for dir in [mailbox.to_owned(), store_dir(mailbox)] {
        match fs::symlink_metadata(&dir) {
            Ok(meta) if !meta.is_dir() || meta.file_type().is_symlink() => {
                return Err(invalid("invalid attachment store directory"))
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

fn expires_at_from(now: chrono::DateTime<chrono::Utc>) -> String {
    (now + chrono::Duration::days(VALIDITY_DAYS))
        .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
}

pub(super) fn expired(expires_at: &str, now: chrono::DateTime<chrono::Utc>) -> bool {
    parse_utc(expires_at).is_none_or(|stamp| stamp <= now)
}

fn read_blob(mailbox: &Path, sha256: &str) -> io::Result<Vec<u8>> {
    let path = blob_path(mailbox, sha256);
    let meta = fs::symlink_metadata(&path)?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(invalid("attachment blob is not a regular file"));
    }
    if meta.len() > MAX_ATTACHMENT_BYTES {
        return Err(invalid("attachment blob exceeds the per-file limit"));
    }
    let bytes = read_regular_nofollow(&path, MAX_ATTACHMENT_BYTES)?;
    if hex_sha256(&bytes) != sha256 {
        return Err(invalid("attachment blob failed digest verification"));
    }
    Ok(bytes)
}

fn store_usage(mailbox: &Path) -> io::Result<(u64, u64)> {
    let dir = store_dir(mailbox);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((0, 0)),
        Err(error) => return Err(error),
    };
    let mut bytes = 0_u64;
    let mut count = 0_u64;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !is_sha256_name(name) {
            continue;
        }
        let meta = fs::symlink_metadata(entry.path())?;
        if meta.is_file() && !meta.file_type().is_symlink() {
            bytes = bytes.saturating_add(meta.len());
            count += 1;
        }
    }
    Ok((bytes, count))
}

fn write_blob(mailbox: &Path, sha256: &str, bytes: &[u8]) -> io::Result<()> {
    let path = blob_path(mailbox, sha256);
    if let Ok(meta) = fs::symlink_metadata(&path) {
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(invalid("attachment store path is not a regular file"));
        }
        let existing = read_blob(mailbox, sha256)?;
        if existing != bytes {
            return Err(invalid(
                "attachment store content does not match its digest",
            ));
        }
        return Ok(());
    }
    let (used, count) = store_usage(mailbox)?;
    if count >= 16_384 || used.saturating_add(bytes.len() as u64) > MAX_STORE_BYTES {
        return Err(invalid("attachment store is at its size bound"));
    }
    let mut dir = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dir.mode(0o700);
    }
    dir.recursive(true).create(store_dir(mailbox))?;
    check_store(mailbox)?;
    write_exclusive(&path, bytes)?;
    let stored = read_blob(mailbox, sha256)?;
    if stored != bytes {
        return Err(invalid("attachment store write did not round-trip"));
    }
    Ok(())
}

/// Write verified blobs into the receiving mailbox store. Duplicate content
/// reuses one blob. Call this before publishing the message JSON.
pub(super) fn materialize(
    mailbox: &Path,
    prepared: &[PreparedAttachment],
    now: chrono::DateTime<chrono::Utc>,
) -> io::Result<Vec<Attachment>> {
    if prepared.is_empty() {
        return Ok(Vec::new());
    }
    cleanup(mailbox, now)?;
    if prepared.len() > MAX_ATTACHMENTS {
        return Err(invalid(format!(
            "a peer message can attach at most {MAX_ATTACHMENTS} files"
        )));
    }
    let mut total = 0_u64;
    for item in prepared {
        if !is_safe_basename(&item.name) {
            return Err(invalid("attachment name is not a safe basename"));
        }
        if item.bytes.len() as u64 > MAX_ATTACHMENT_BYTES {
            return Err(invalid("attachment exceeds the per-file limit"));
        }
        if hex_sha256(&item.bytes) != item.sha256 {
            return Err(invalid("prepared attachment digest mismatch"));
        }
        total = total.saturating_add(item.bytes.len() as u64);
        if total > MAX_TOTAL_BYTES {
            return Err(invalid("attachments exceed the total size limit"));
        }
    }
    let expires_at = expires_at_from(now);
    let mut recorded = Vec::with_capacity(prepared.len());
    for item in prepared {
        write_blob(mailbox, &item.sha256, &item.bytes)?;
        recorded.push(Attachment {
            name: item.name.clone(),
            bytes: item.bytes.len() as u64,
            sha256: item.sha256.clone(),
            reference: local_reference(mailbox, &item.sha256, true)?
                .ok_or_else(|| invalid("missing local attachment binding"))?,
            expires_at: expires_at.clone(),
        });
    }
    Ok(recorded)
}

fn collect_live_refs(
    mailbox: &Path,
    now: chrono::DateTime<chrono::Utc>,
) -> io::Result<Option<std::collections::BTreeSet<String>>> {
    let mut live = std::collections::BTreeSet::new();
    for folder in ["pending", "presented"] {
        let dir = mailbox.join(folder);
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let bytes = match fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            let Ok(message) = serde_json::from_slice::<Message>(&bytes) else {
                // An unreadable message might still own blobs; skip deletion.
                return Ok(None);
            };
            if !valid_metadata_list(&message.attachments) {
                return Ok(None);
            }
            for item in &message.attachments {
                if !expired(&item.expires_at, now)
                    && !live.contains(&item.sha256)
                    && is_local_reference(mailbox, item)?
                {
                    live.insert(item.sha256.clone());
                }
            }
        }
    }
    Ok(Some(live))
}

/// Remove interrupted writes, expired blobs and blobs no live message owns.
fn cleanup(mailbox: &Path, now: chrono::DateTime<chrono::Utc>) -> io::Result<()> {
    check_store(mailbox)?;
    let entries = match fs::read_dir(store_dir(mailbox)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let live = collect_live_refs(mailbox, now)?;
    for entry in entries {
        let entry = entry?;
        let component = entry.file_name();
        let Some(name) = component.to_str() else {
            continue;
        };
        let interrupted = name.starts_with(".sr-peer-") && name.ends_with(".tmp");
        let digest = name.strip_suffix(".ref").unwrap_or(name);
        let unreferenced =
            valid_sha256(digest) && live.as_ref().is_some_and(|refs| !refs.contains(digest));
        if (interrupted || unreferenced) && entry.file_type()?.is_file() {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn write_exclusive(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    for dir in parent.ancestors().take_while(|p| !p.as_os_str().is_empty()) {
        // macOS exposes the system temp directories through /private.
        #[cfg(target_os = "macos")]
        if dir == Path::new("/tmp") || dir == Path::new("/var") {
            continue;
        }
        let meta = fs::symlink_metadata(dir)?;
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return Err(invalid(
                "attachment destination parent must be a real directory",
            ));
        }
    }
    if fs::symlink_metadata(path).is_ok() {
        return Err(invalid(
            "attachment destination already exists; refusing to overwrite",
        ));
    }
    let mut temp = tempfile::Builder::new()
        .prefix(".sr-peer-")
        .suffix(".tmp")
        .tempfile_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(())
}

/// Validate live metadata and blob bytes, then write to `out` without
/// following or overwriting the destination.
pub(super) fn fetch_to(
    mailbox: &Path,
    attachments: &[Attachment],
    index: usize,
    out: &Path,
    now: chrono::DateTime<chrono::Utc>,
) -> io::Result<Attachment> {
    check_store(mailbox)?;
    if !valid_metadata_list(attachments) {
        return Err(invalid("peer attachment metadata is invalid"));
    }
    if index == 0 || index > attachments.len() {
        return Err(invalid("attachment index is out of range"));
    }
    let item = &attachments[index - 1];
    if !is_local_reference(mailbox, item)? {
        return Err(invalid("attachment reference is not local to this mailbox"));
    }
    if expired(&item.expires_at, now) {
        cleanup(mailbox, now)?;
        return Err(invalid("attachment has expired"));
    }
    let bytes = read_blob(mailbox, &item.sha256)?;
    if bytes.len() as u64 != item.bytes {
        return Err(invalid("attachment size does not match live metadata"));
    }
    if out.components().any(|part| {
        let component = part.as_os_str();
        component.eq_ignore_ascii_case(".git") || component.eq_ignore_ascii_case(".stateroot")
    }) {
        return Err(invalid(
            "choose a destination outside repository control directories",
        ));
    }
    #[cfg(windows)]
    if out.components().any(
        |part| matches!(part, std::path::Component::Normal(n) if n.to_string_lossy().contains(':')),
    ) {
        return Err(invalid("alternate data streams are not attachment files"));
    }
    write_exclusive(out, &bytes)?;
    Ok(item.clone())
}

/// Compact discovery text for inbox, show and wake hints.
pub fn discovery_hint(thread: &str, recipient: &str, attachments: &[Attachment]) -> String {
    if attachments.is_empty() {
        return String::new();
    }
    let mut text = format!("Attachments ({}):", attachments.len());
    for (offset, item) in attachments.iter().enumerate() {
        text.push_str(&format!(
            "\n{}. {} ({} bytes, {})",
            offset + 1,
            display_name(&item.name),
            item.bytes,
            item.reference
        ));
    }
    text.push_str(&format!(
        "\nRetrieve with `stateroot peer fetch {thread} --index 1 --out PATH --as {recipient}`."
    ));
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_basename_rejects_paths_and_controls() {
        assert!(is_safe_basename("报告.bin"));
        assert!(is_safe_basename("file name.txt"));
        assert!(!is_safe_basename("../secret"));
        assert!(!is_safe_basename("a/b"));
        assert!(!is_safe_basename("a\\b"));
        assert!(!is_safe_basename("bad\nname"));
        assert_eq!(display_name("ok\u{0007}name"), "ok\u{FFFD}name");
    }

    #[test]
    fn prepare_refuses_symlink_and_keeps_basename_only() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("payload.bin");
        fs::write(&file, b"abc\0def").unwrap();
        let prepared = prepare_paths(std::slice::from_ref(&file)).unwrap();
        assert_eq!(prepared[0].name, "payload.bin");
        assert_eq!(prepared[0].bytes, b"abc\0def");
        #[cfg(unix)]
        {
            let link = dir.path().join("link.bin");
            std::os::unix::fs::symlink(&file, &link).unwrap();
            assert!(prepare_paths(&[link]).is_err());
        }
        let encoded = serde_json::to_string(&prepared[0].name).unwrap();
        assert!(!encoded.contains(dir.path().to_str().unwrap()));
    }
}

#[cfg(test)]
mod store_tests {
    use super::*;

    #[test]
    fn interrupted_or_redirected_attachment_writes_do_not_replace_user_files() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path();
        let inbox = dir.join("inbox");
        let source = dir.join("sample");
        fs::write(&source, b"attachment")?;
        let prepared = prepare_paths(&[source])?;
        let now = chrono::Utc::now();
        let first = materialize(&inbox, &prepared, now)?;
        let orphan = blob_path(&inbox, &first[0].sha256);
        assert!(orphan.exists());
        // Crash before the envelope was published.
        cleanup(&inbox, now)?;
        assert!(!orphan.exists());
        let files = materialize(&inbox, &prepared, now)?;
        let out = dir.join("new");
        let result = fetch_to(&inbox, &files, 1, &out, now)?;
        assert_eq!(result, files[0]);
        assert_eq!(result.sha256, first[0].sha256);
        assert_ne!(result.reference, first[0].reference);
        let stale = dir.join("interrupted");
        assert!(fetch_to(&inbox, &first, 1, &stale, now).is_err());
        assert!(!stale.exists());
        assert!(write_exclusive(&out, b"no").is_err());
        assert_eq!(fs::read(&out)?, b"attachment");
        let state = dir.join(".git");
        fs::create_dir(&state)?;
        assert!(fetch_to(&inbox, &files, 1, &state.join("config"), now).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::{symlink, PermissionsExt};
            assert_eq!(fs::metadata(out)?.permissions().mode() & 0o177, 0);
            let nested = dir.join("path");
            fs::create_dir(&nested)?;
            let link = dir.join("link");
            symlink(dir, &link)?;
            assert!(fetch_to(&inbox, &files, 1, &link.join("path/new"), now).is_err());
            assert!(!nested.join("new").exists());
            let outside = nested.join(&files[0].sha256);
            fs::write(&outside, b"untouched")?;
            let other = dir.join("other");
            fs::create_dir(&other)?;
            symlink(&nested, store_dir(&other))?;
            assert!(cleanup(&other, now).is_err());
            assert!(materialize(&other, &prepared, now).is_err());
            assert_eq!(fs::read(outside)?, b"untouched");
        }
        Ok(())
    }

    #[test]
    fn reject_excess_count_oversize_and_control_names_before_delivery() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let big = dir.path().join("large");
        fs::File::create(&big)?.set_len(MAX_ATTACHMENT_BYTES + 1)?;
        assert!(prepare_paths(std::slice::from_ref(&big)).is_err());
        assert!(prepare_paths(&vec![big; MAX_ATTACHMENTS + 1]).is_err());
        assert!(!is_safe_basename("x\u{202e}txt"));
        Ok(())
    }
}

#[cfg(test)]
mod reference_authority_tests {
    use super::*;
    use crate::peers::{Kind, Peer};

    fn write_pending(mailbox: &Path, thread: &str, attachments: Vec<Attachment>) -> io::Result<()> {
        let message = super::super::Message {
            thread: thread.into(),
            kind: Kind::Question,
            from: Peer {
                address: "a".repeat(32),
                harness: "codex".into(),
                session: "sender".into(),
                fork: None,
                registered_at: "2027-01-01T00:00:00Z".into(),
            },
            to: "b".repeat(32),
            sent_at: "2027-01-01T00:00:00Z".into(),
            root: None,
            plan: None,
            text: "payload".into(),
            mode: Default::default(),
            one_way: false,
            reopen_on_delivery: false,
            from_project: None,
            links: None,
            work_id: None,
            attachments,
        };
        let dir = mailbox.join("pending");
        fs::create_dir_all(&dir)?;
        fs::write(
            dir.join(format!("{thread}.json")),
            serde_json::to_vec(&message)?,
        )?;
        Ok(())
    }

    #[test]
    fn v1_metadata_is_checked_independently_of_local_limits() {
        let now = chrono::Utc::now();
        let exp = expires_at_from(now);
        let sha = hex_sha256(b"payload");
        let remote = Attachment {
            name: "file.bin".into(),
            bytes: MAX_ATTACHMENT_BYTES + 1,
            sha256: sha.clone(),
            reference: "cloud:tenant/mailbox:item/7".into(),
            expires_at: exp.clone(),
        };
        assert!(valid_metadata(&remote));
        assert!(!valid_attachment(&remote));

        let legacy = Attachment {
            name: "file.bin".into(),
            bytes: 7,
            sha256: sha.clone(),
            reference: format!("sha256:{sha}"),
            expires_at: exp.clone(),
        };
        assert!(valid_metadata(&legacy));

        let mismatch = Attachment {
            reference: format!("sha256:{}", hex_sha256(b"other")),
            ..legacy.clone()
        };
        assert!(!valid_metadata(&mismatch));
        for bad in ["", "bad ref", "line\nbreak"] {
            let item = Attachment {
                reference: bad.into(),
                ..legacy.clone()
            };
            assert!(!valid_metadata(&item));
        }
        let too_long = Attachment {
            reference: "r".repeat(MAX_REFERENCE_LEN + 1),
            ..legacy.clone()
        };
        assert!(!valid_metadata(&too_long));
        let bad_exp = Attachment {
            expires_at: "not-a-time".into(),
            ..legacy.clone()
        };
        assert!(!valid_metadata(&bad_exp));
        let bad_sha = Attachment {
            sha256: "zz".repeat(32),
            ..legacy.clone()
        };
        assert!(!valid_metadata(&bad_sha));

        let many = vec![
            Attachment {
                name: "a".into(),
                bytes: MAX_ATTACHMENT_BYTES,
                sha256: sha,
                reference: "cloud:opaque/id:1".into(),
                expires_at: exp,
            };
            MAX_ATTACHMENTS + 2
        ];
        assert!(valid_metadata_list(&many));
        assert!(!valid_list(&many));
    }

    #[test]
    fn new_local_references_are_native_and_legacy_receipts_stay_readable() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let mailbox = root.path().join("receiver-a");
        let source = root.path().join("payload.bin");
        fs::write(&source, b"abc")?;
        let prepared = prepare_paths(&[source])?;
        let now = chrono::Utc::now();
        let files = materialize(&mailbox, &prepared, now)?;
        let item = files[0].clone();
        let legacy_ref = format!("sha256:{}", item.sha256);
        assert!(item.reference.starts_with("native:"));
        assert_ne!(item.reference, legacy_ref);
        assert!(valid_metadata(&item));
        assert!(valid_attachment(&item));

        let out = root.path().join("native.bin");
        assert_eq!(fetch_to(&mailbox, &files, 1, &out, now)?, item);
        assert_eq!(fs::read(&out)?, b"abc");

        let legacy = Attachment {
            reference: legacy_ref,
            ..item.clone()
        };
        assert!(valid_metadata(&legacy));
        let out2 = root.path().join("legacy.bin");
        assert_eq!(
            fetch_to(&mailbox, std::slice::from_ref(&legacy), 1, &out2, now)?,
            legacy
        );
        assert_eq!(fs::read(&out2)?, b"abc");
        Ok(())
    }

    #[test]
    fn copied_reference_from_another_receiver_never_authorizes_same_digest() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let a_dir = root.path().join("receiver-a");
        let b_dir = root.path().join("receiver-b");
        let source = root.path().join("payload.bin");
        fs::write(&source, b"abc")?;
        let prepared = prepare_paths(&[source])?;
        let now = chrono::Utc::now();
        let a = materialize(&a_dir, &prepared, now)?;
        let b = materialize(&b_dir, &prepared, now)?;
        assert_eq!(a[0].sha256, b[0].sha256);
        assert_ne!(a[0].reference, b[0].reference);
        assert!(blob_path(&b_dir, &b[0].sha256).exists());
        assert!(blob_path(&b_dir, &b[0].sha256)
            .with_extension("ref")
            .exists());

        let stolen = root.path().join("stolen.bin");
        assert!(fetch_to(&b_dir, &a, 1, &stolen, now).is_err());
        assert!(!stolen.exists());

        let ok = root.path().join("ok.bin");
        fetch_to(&b_dir, &b, 1, &ok, now)?;
        assert_eq!(fs::read(&ok)?, b"abc");

        write_pending(&b_dir, "q-remote", a)?;
        cleanup(&b_dir, now)?;
        assert!(!blob_path(&b_dir, &b[0].sha256).exists());
        assert!(!blob_path(&b_dir, &b[0].sha256)
            .with_extension("ref")
            .exists());
        Ok(())
    }

    #[test]
    fn opaque_and_foreign_references_never_grant_read_or_cleanup() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let mailbox = root.path().join("receiver-a");
        let source = root.path().join("payload.bin");
        fs::write(&source, b"abc")?;
        let prepared = prepare_paths(&[source])?;
        let now = chrono::Utc::now();
        let item = materialize(&mailbox, &prepared, now)?[0].clone();

        let remote = Attachment {
            reference: "cloud:opaque/id:9".into(),
            ..item.clone()
        };
        assert!(valid_metadata(&remote));
        let out = root.path().join("remote.bin");
        assert!(fetch_to(&mailbox, std::slice::from_ref(&remote), 1, &out, now).is_err());
        assert!(!out.exists());

        let mismatch = Attachment {
            reference: format!("sha256:{}", hex_sha256(b"different")),
            ..item.clone()
        };
        assert!(!valid_metadata(&mismatch));
        assert!(fetch_to(&mailbox, std::slice::from_ref(&mismatch), 1, &out, now).is_err());

        write_pending(&mailbox, "q-remote", vec![remote])?;
        cleanup(&mailbox, now)?;
        assert!(!blob_path(&mailbox, &item.sha256).exists());

        let files = materialize(&mailbox, &prepared, now)?;
        write_pending(&mailbox, "q-local", files.clone())?;
        cleanup(&mailbox, now)?;
        assert!(blob_path(&mailbox, &files[0].sha256).exists());

        let evil = Attachment {
            reference: "native:../../outside".into(),
            ..files[0].clone()
        };
        assert!(valid_metadata(&evil));
        let evil_out = root.path().join("evil.bin");
        assert!(fetch_to(&mailbox, std::slice::from_ref(&evil), 1, &evil_out, now).is_err());
        assert!(!evil_out.exists());
        assert!(!root.path().join("outside").exists());

        cleanup(&mailbox, now + chrono::Duration::days(VALIDITY_DAYS + 1))?;
        assert!(!blob_path(&mailbox, &files[0].sha256).exists());
        Ok(())
    }
}

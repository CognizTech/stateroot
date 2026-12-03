//! Explicit recovery of a torn legacy owner after every writer is quiescent.
use super::{publish_new, LockOwner, MutationGuard};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

struct Snapshot {
    bytes: Vec<u8>,
    fingerprint: String,
}

fn snapshot(path: &Path) -> io::Result<Option<Snapshot>> {
    let regular = |m: &fs::Metadata| {
        if !m.is_file() {
            return Err(io::Error::other("owner path is not a regular file"));
        }
        Ok(())
    };
    match fs::symlink_metadata(path) {
        Ok(m) => regular(&m)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let mut file = options.open(path)?;
    let meta = file.metadata()?;
    regular(&meta)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let modified = meta.modified()?;
    if bytes.len() as u64 != meta.len() || modified != file.metadata()?.modified()? {
        return Err(io::Error::other("owner changed during inspection"));
    }
    // Empty records all have identical bytes. Bind the witness to this
    // filesystem entry too; time qualifies identity, never liveness.
    let mut digest = Sha256::new();
    digest.update(b"stateroot.resource-owner.witness.v1\0");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        digest.update(meta.dev().to_le_bytes());
        digest.update(meta.ino().to_le_bytes());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        digest.update(meta.creation_time().to_le_bytes());
    }
    digest.update(chrono::DateTime::<chrono::Utc>::from(modified).to_rfc3339());
    digest.update([0]);
    digest.update(&bytes);
    Ok(Some(Snapshot {
        bytes,
        fingerprint: format!("{:x}", digest.finalize()),
    }))
}

/// Observe the final name without creating files or acquiring ownership.
pub fn inspect_resource_owner(path: &Path) -> io::Result<Value> {
    let _guard = match MutationGuard::open(path, false, false, false) {
        Ok(Some(guard)) => Some(guard),
        Ok(None) => return Ok(json!({"state":"busy","path":path})),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(err),
    };
    let Some(record) = snapshot(path)? else {
        return Ok(json!({"state":"available","path":path}));
    };
    match serde_json::from_slice::<LockOwner>(&record.bytes) {
        Ok(owner) => Ok(json!({
            "state": if owner.provably_stale() { "recoverable" } else { "recorded" },
            "path":path,"owner":owner
        })),
        Err(_) => Ok(json!({
            "state":"malformed","path":path,"bytes":record.bytes.len(),"fingerprint":record.fingerprint
        })),
    }
}

/// Caller must confirm that writers sharing this checkout have stopped.
/// Ordinary owners do not keep an exclusive descriptor during their work.
pub fn recover_malformed_owner(path: &Path, expected: &str) -> io::Result<PathBuf> {
    if expected.len() != 64 || !expected.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(io::Error::other(
            "expected the owner fingerprint from inspection",
        ));
    }
    let Some(_guard) = MutationGuard::acquire(path, false)? else {
        return Err(io::Error::other("owner mutation guard is busy"));
    };
    let record = snapshot(path)?.ok_or_else(|| io::Error::other("owner record is absent"))?;
    if serde_json::from_slice::<LockOwner>(&record.bytes).is_ok() {
        return Err(io::Error::other(
            "owner record is parseable; malformed-owner repair refused",
        ));
    }
    if record.fingerprint != expected {
        return Err(io::Error::other(
            "owner fingerprint changed; inspect the current record",
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing lock directory"))?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("missing lock name"))?;
    let archive = parent
        .join("recovered")
        .join(name)
        .join(format!("{expected}.bin"));
    match publish_new(&archive, &record.bytes, &tempfile::Builder::new()) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            if snapshot(&archive)?.is_none_or(|a| a.bytes != record.bytes) {
                return Err(io::Error::other(
                    "existing recovery archive has different bytes",
                ));
            }
        }
        Err(err) => return Err(err),
    }
    if snapshot(path)?.is_none_or(|current| current.fingerprint != expected) {
        return Err(io::Error::other("owner changed before release"));
    }
    fs::remove_file(path)?;
    if let Ok(dir) = fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(archive)
}

//! Local delivery subscriptions created by a verified delegating conversation.
//! The delegation record remains the sole source of outcome evidence.

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use stateroot_core::{
    delegation_status::{self, DelegationStatus, SCHEMA_V2},
    local_store,
    peers::{Mailbox, Message},
    roots,
    safe_io::{atomic_replace_json, ResourceMutationGuard},
};
use std::{
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
struct Watch {
    caller_fork: Option<String>,
    id: String,
    attempt: u64,
    reserved_at: String,
    parent: Option<String>,
    request: String,
}

pub(super) const RECEIPT_LABEL: &str = "StateRoot delegation receipt: ";

fn directory(owner: &Path) -> PathBuf {
    local_store::root(owner).join("local/delegation-notifications")
}

fn watch_key(fork: Option<&str>, id: &str, attempt: u64) -> String {
    let key = serde_json::to_vec(&(fork, id, attempt)).expect("local subscription key");
    format!("{:x}", Sha256::digest(key))
}

fn receipt_path(owner: &Path, request: Uuid) -> PathBuf {
    directory(owner)
        .join("launches")
        .join(format!("{request}.json"))
}

pub(super) fn parent_peer(
    caller: &Path,
    parent_address: Option<&str>,
) -> Result<Option<stateroot_core::peers::Peer>> {
    let mailbox = Mailbox::open(caller)?;
    let parent = if let Some(address) = parent_address {
        Some(mailbox.own(address, None)?)
    } else if let Some(session) = std::env::var("CODEX_THREAD_ID")
        .ok()
        .filter(|s| Uuid::parse_str(s).is_ok())
    {
        // Codex passes its thread ID to its tool subprocesses.
        mailbox.session_peer("codex", &session)?
    } else {
        None
    };
    Ok(parent)
}

pub(super) fn reserve(
    caller: &Path,
    record: &Value,
    parent: Option<stateroot_core::peers::Peer>,
) -> Result<Option<String>> {
    let id = record["id"].as_str().context("delegation has no id")?;
    super::validate_key(id)?;
    let request = Uuid::now_v7();
    let watch = Watch {
        caller_fork: local_store::fork_context(caller).map(|context| context.fork),
        parent: parent.map(|peer| peer.address),
        id: id.into(),
        attempt: record["attempt"].as_u64().unwrap_or(1),
        reserved_at: record["ts"].as_str().unwrap_or_default().into(),
        request: request.to_string(),
    };
    let owner = roots::retained_storage_owner(caller)?;
    let awaiting_parent = watch.parent.is_none();
    let path = if awaiting_parent {
        receipt_path(&owner, request)
    } else {
        let key = watch_key(watch.caller_fork.as_deref(), id, watch.attempt);
        directory(&owner).join(format!("{key}.json"))
    };
    fs::create_dir_all(path.parent().expect("local watch directory"))?;
    atomic_replace_json(&path, &serde_json::to_value(watch)?)?;
    Ok(awaiting_parent.then(|| request.to_string()))
}

/// Only parse the host's actual tool result. Use the same receipt for text
/// and JSON launches, including tool APIs that wrap output in text blocks.
pub(in super::super) fn launch_receipts(payload: &Value) -> Vec<Uuid> {
    fn collect(value: &Value, receipts: &mut Vec<Uuid>) {
        match value {
            Value::String(value) => {
                let json = value.trim_start();
                if matches!(json.as_bytes().first(), Some(b'{' | b'['))
                    && (value.contains(RECEIPT_LABEL) || value.contains("launch_receipt"))
                {
                    if let Ok(result) = serde_json::from_str::<Value>(json) {
                        collect(&result, receipts);
                        return;
                    }
                }
                for line in value.lines().map(str::trim) {
                    let key = line.strip_prefix(RECEIPT_LABEL).or_else(|| {
                        line.strip_prefix("\"launch_receipt\":")?
                            .trim()
                            .trim_end_matches(',')
                            .strip_prefix('"')?
                            .strip_suffix('"')
                    });
                    if let Some(receipt) = key.and_then(|key| Uuid::parse_str(key).ok()) {
                        receipts.push(receipt);
                    }
                }
            }
            Value::Array(parts) => parts.iter().for_each(|part| collect(part, receipts)),
            Value::Object(fields) => {
                if let Some(receipt) = fields
                    .get("launch_receipt")
                    .and_then(Value::as_str)
                    .and_then(|key| Uuid::parse_str(key).ok())
                {
                    receipts.push(receipt);
                }
                for key in ["text", "content", "output", "stdout", "result"] {
                    if let Some(value) = fields.get(key) {
                        collect(value, receipts);
                    }
                }
            }
            _ => {}
        }
    }

    let mut receipts = Vec::new();
    for key in [
        "tool_response",
        "tool_result",
        "tool_output",
        "toolResponse",
        "toolResult",
        "toolOutput",
        "output",
        "result",
        "response",
        "stdout",
    ] {
        if let Some(value) = payload.get(key) {
            collect(value, &mut receipts);
        }
    }
    // Hermes wraps its post-tool result in the hook's extra envelope.
    if let Some(value) = payload.pointer("/extra/result") {
        collect(value, &mut receipts);
    }
    receipts.sort_unstable();
    receipts.dedup();
    receipts
}

/// A successful result hook can prove where the launch ran even if the worker
/// already finished. Rename the one-use receipt into the watched directory,
/// binding the recipient atomically as part of that move.
pub(in super::super) fn bind_launch(
    caller: &Path,
    harness: &str,
    session: &str,
    request: Uuid,
) -> Result<()> {
    let owner = roots::retained_storage_owner(caller)?;
    let receipt = receipt_path(&owner, request);
    if !receipt.try_exists()? {
        return Ok(());
    }
    let Some(_guard) = ResourceMutationGuard::acquire(&receipt)? else {
        return Ok(());
    };
    let Some(watch) = read::<Watch>(&receipt)? else {
        return Ok(());
    };
    let fork = local_store::fork_context(caller).map(|context| context.fork);
    ensure!(
        watch.caller_fork == fork && watch.request == request.to_string() && watch.parent.is_none(),
        "delegation launch receipt does not match this checkout"
    );
    super::validate_key(&watch.id)?;
    let mailbox = Mailbox::open(caller)?;
    let parent = mailbox.join(harness, session)?;
    let key = watch_key(fork.as_deref(), &watch.id, watch.attempt);
    let path = directory(&owner).join(format!("{key}@{}.json", parent.address));
    ensure!(!path.try_exists()?, "delegation receipt is already bound");
    fs::rename(&receipt, &path)?;
    // A live worker still owns outcome capture. The immediate read covers the
    // race where it exited before this hook arrived. Existing native/plugin
    // receivers and service recovery process the queued message normally.
    deliver(&owner, &path)?;
    Ok(())
}

fn deliver(owner: &Path, path: &Path) -> Result<Option<(Mailbox, Message)>> {
    let Some(_guard) = ResourceMutationGuard::acquire(path)? else {
        return Ok(None);
    };
    let Some(watch) = read::<Watch>(path)? else {
        return Ok(None);
    };
    super::validate_key(&watch.id)?;
    let key = watch_key(watch.caller_fork.as_deref(), &watch.id, watch.attempt);
    let name = path.file_stem().and_then(|name| name.to_str());
    let parent = match &watch.parent {
        Some(parent) if name == Some(key.as_str()) => parent.as_str(),
        None => name
            .and_then(|name| name.split_once('@'))
            .filter(|(stored_key, _)| *stored_key == key)
            .map(|(_, parent)| parent)
            .context("delegation subscription key mismatch")?,
        _ => anyhow::bail!("delegation subscription key mismatch"),
    };
    let caller = match &watch.caller_fork {
        Some(fork) => match roots::registered_worktree_path(owner, fork) {
            Some(dir) => dir,
            None => return Ok(None),
        },
        None => owner.to_path_buf(),
    };
    let mailbox = Mailbox::open(&caller)?;
    mailbox.own(parent, None)?;
    let record_path = super::delegations_dir(&caller).join(format!("{}.json", watch.id));
    let Some(record) = read::<Value>(&record_path)? else {
        return Ok(None);
    };
    ensure!(
        record["schema_version"] == SCHEMA_V2 && record["id"] == watch.id,
        "delegation record does not match the subscription"
    );
    let (attempt, outcome) = if record["attempt"] == watch.attempt
        && record["ts"] == watch.reserved_at
    {
        match delegation_status::interpret(&record) {
            DelegationStatus::Terminal(outcome)
                if matches!(
                    outcome.as_str(),
                    "completed" | "failed" | "lost" | "timed_out" | "cancelled_with_root"
                ) =>
            {
                (&record, outcome)
            }
            DelegationStatus::Lost => (&record, "lost".into()),
            _ => return Ok(None),
        }
    } else {
        let previous = record["retries"].as_array().and_then(|rows| {
            rows.iter().find(|row| {
                row["attempt"] == watch.attempt && row["reserved_at"] == watch.reserved_at
            })
        });
        let Some(previous) = previous else {
            return Ok(None);
        };
        let Some(outcome @ ("failed" | "lost" | "timed_out")) = previous["outcome"].as_str() else {
            return Ok(None);
        };
        (previous, outcome.into())
    };
    let mut text = format!(
        "Delegation {} (attempt {}) finished with status {}.",
        watch.id, watch.attempt, outcome
    );
    if let Some(code) = attempt["exit_code"].as_i64() {
        text.push_str(&format!(" Exit code {code}."));
    }
    if let Some(root) = attempt["outcome_root"]
        .as_str()
        .filter(|root| matches!(root.len(), 40 | 64) && root.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        text.push_str(&format!(" Retained outcome root {root}."));
    } else {
        text.push_str(" No outcome root was recorded.");
    }
    // Only stored identifiers and observed outcomes cross the inbox. The
    // parent opens the existing result command for raw worker output.
    for (field, label) in [("plan_id", "Plan"), ("fork_id", "Worktree fork")] {
        if let Some(value) = record[field].as_str().filter(|v| {
            !v.is_empty()
                && v.len() <= 160
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        }) {
            text.push_str(&format!(" {label} {value}."));
        }
    }
    text.push_str(&format!(" Review the recorded outcome with `stateroot delegate status {}` before deciding how to continue.", watch.id));
    let message = mailbox.delegation_notice(parent, &text, Uuid::parse_str(&watch.request)?)?;
    fs::remove_file(path)?;
    Ok(Some((mailbox, message)))
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

pub(super) async fn worker_finished(caller: &Path, id: &str) -> Result<()> {
    super::validate_key(id)?;
    let owner = roots::retained_storage_owner(caller)?;
    if !directory(&owner).try_exists()? {
        return Ok(());
    }
    let path = super::delegations_dir(caller).join(format!("{id}.json"));
    let Some(record) = read::<Value>(&path)? else {
        return Ok(());
    };
    let fork = local_store::fork_context(caller).map(|context| context.fork);
    let key = watch_key(fork.as_deref(), id, record["attempt"].as_u64().unwrap_or(1));
    for entry in fs::read_dir(directory(&owner))? {
        let path = entry?.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "json")
            && path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| stem.split_once('@').map_or(stem, |(key, _)| key) == key)
        {
            if let Some((mailbox, message)) = deliver(&owner, &path)? {
                super::super::peer::wake(&mailbox, &message).await?;
            }
        }
    }
    Ok(())
}

pub(in super::super) fn recover(owner: &Path) -> Result<()> {
    let dir = directory(owner);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
    };
    for item in entries.flatten() {
        let path = item.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            if let Err(err) = deliver(owner, &path) {
                tracing::debug!("delegation notification deferred: {err:#}");
            }
        }
    }
    Ok(())
}

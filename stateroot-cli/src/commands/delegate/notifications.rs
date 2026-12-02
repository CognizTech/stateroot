//! Local delivery subscriptions created by a verified delegating conversation.
//! The delegation record remains the sole source of outcome evidence.

use anyhow::{ensure, Result};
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
    parent: String,
    request: String,
}

fn directory(owner: &Path) -> PathBuf {
    local_store::root(owner).join("local/delegation-notifications")
}

fn watch_path(owner: &Path, fork: Option<&str>, id: &str, attempt: u64) -> PathBuf {
    let key = serde_json::to_vec(&(fork, id, attempt)).expect("local subscription key");
    directory(owner).join(format!("{:x}.json", Sha256::digest(key)))
}

pub(super) fn reserve(caller: &Path, record: &Value) -> Result<()> {
    // Codex passes this exact thread ID to its tool subprocesses. The
    // corresponding hook must have registered it in the calling checkout.
    let Some(session) = std::env::var("CODEX_THREAD_ID")
        .ok()
        .filter(|s| Uuid::parse_str(s).is_ok())
    else {
        return Ok(());
    };
    let mailbox = Mailbox::open(caller)?;
    let Some(parent) = mailbox.session_peer("codex", &session)? else {
        return Ok(());
    };
    let Some(id) = record["id"].as_str() else {
        return Ok(());
    };
    super::validate_key(id)?;
    let watch = Watch {
        caller_fork: parent.fork,
        parent: parent.address,
        id: id.into(),
        attempt: record["attempt"].as_u64().unwrap_or(1),
        reserved_at: record["ts"].as_str().unwrap_or_default().into(),
        request: Uuid::now_v7().to_string(),
    };
    let owner = roots::retained_storage_owner(caller)?;
    let dir = directory(&owner);
    fs::create_dir_all(&dir)?;
    let path = watch_path(&owner, watch.caller_fork.as_deref(), id, watch.attempt);
    atomic_replace_json(&path, &serde_json::to_value(watch)?)?;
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
    ensure!(
        watch_path(
            owner,
            watch.caller_fork.as_deref(),
            &watch.id,
            watch.attempt
        ) == path,
        "delegation subscription key mismatch"
    );
    let caller = match &watch.caller_fork {
        Some(fork) => match roots::registered_worktree_path(owner, fork) {
            Some(dir) => dir,
            None => return Ok(None),
        },
        None => owner.to_path_buf(),
    };
    let mailbox = Mailbox::open(&caller)?;
    mailbox.own(&watch.parent, Some("codex"))?;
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
    let message =
        mailbox.delegation_notice(&watch.parent, &text, Uuid::parse_str(&watch.request)?)?;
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
    let watch = watch_path(
        &owner,
        fork.as_deref(),
        id,
        record["attempt"].as_u64().unwrap_or(1),
    );
    if !watch.try_exists()? {
        return Ok(());
    }
    if let Some((mailbox, message)) = deliver(&owner, &watch)? {
        super::super::peer::wake(&mailbox, &message).await?;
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

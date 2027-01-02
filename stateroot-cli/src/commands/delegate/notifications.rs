//! Local delivery subscriptions created by a verified delegating conversation.
//! The delegation record remains the sole source of outcome evidence.

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use stateroot_core::{
    delegation_status::{self, DelegationStatus, SCHEMA_V2},
    harness_identity, local_store,
    peers::{Kind, Mailbox, Message, Peer},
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

/// A parent can see a terminal result while its follow-up is still queued.
/// Match exactly the versions printed by this command, never a later reread.
pub(super) async fn reviewed(
    caller: &Path,
    address: Option<&str>,
    rows: &[&Value],
    bulk: bool,
) -> Result<()> {
    let parent = if address.is_some() {
        parent_peer(caller, address)?
    } else {
        // Do not make passive tools or an inherited subprocess into the
        // parent. Only a unique registered native session may settle a result.
        let mut exact = None;
        for harness in ["codex", "claude", "cursor", "codebuddy"] {
            let Some(harness) = super::super::desktop::resolve_harness(Some(harness)) else {
                continue;
            };
            let Some(session) = super::super::peer::native_session(harness) else {
                continue;
            };
            if exact.is_some() {
                return Ok(());
            }
            exact = Some((harness, session));
        }
        let Some((harness, session)) = exact else {
            return Ok(());
        };
        Mailbox::open(caller)?.session_peer(harness, &session)?
    };
    let Some(parent) = parent else { return Ok(()) };
    if let Some(session) = super::super::peer::native_session(&parent.harness) {
        ensure!(
            session == parent.session,
            "native session differs from delegation parent"
        );
    }
    let mail = Mailbox::open(caller)?;
    let pending = if bulk {
        mail.pending_notices(&parent)?
    } else {
        Vec::new()
    };
    let mut changed = false;
    for record in rows {
        let Some(id) = record["id"].as_str() else {
            continue;
        };
        if bulk
            && !pending
                .iter()
                .any(|message| message.delegation_id() == Some(id))
        {
            continue;
        }
        if record["schema_version"] != SCHEMA_V2 || record["outcome"].is_null() {
            continue;
        }
        mail.review_delegation(&parent, record)?;
        changed = true;
    }
    if changed || bulk {
        super::super::peer::reconcile_notices(&mail, &parent).await;
    }
    Ok(())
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
) -> Result<Option<(Mailbox, Message)>> {
    let owner = roots::retained_storage_owner(caller)?;
    let receipt = receipt_path(&owner, request);
    if !receipt.try_exists()? {
        return Ok(None);
    }
    let Some(_guard) = ResourceMutationGuard::acquire(&receipt)? else {
        return Ok(None);
    };
    let Some(watch) = read::<Watch>(&receipt)? else {
        return Ok(None);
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
    // race where it exited before this hook arrived.
    deliver(&owner, &path)
}

fn same_uuid(left: &str, right: &str) -> bool {
    matches!(
        (Uuid::parse_str(left).ok(), Uuid::parse_str(right).ok()),
        (Some(a), Some(b)) if a == b
    )
}

fn valid_root(root: &str) -> bool {
    matches!(root.len(), 40 | 64) && root.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Prove that the SAME terminal outcome is already handled by the parent.
/// This reads only an exact indexed structured-return receipt plus its exact
/// message; it never scans historical mail or matches message prose. Missing
/// or mismatched sender checkout, delegation, launch, attempt, outcome,
/// root, or manual handling evidence keeps the normal wake.
#[allow(clippy::too_many_arguments)]
fn explicit_return_evidence(
    mailbox: &Mailbox,
    parent: &Peer,
    caller: &Path,
    owner: &Path,
    record: &Value,
    attempt: &Value,
    watch_id: &str,
    attempt_no: u64,
    terminal_outcome: &str,
) -> Result<Option<Value>> {
    if terminal_outcome != "completed" {
        return Ok(None);
    }
    let Some(launch_raw) = attempt
        .get("worker_launch")
        .and_then(Value::as_str)
        .or_else(|| record.get("worker_launch").and_then(Value::as_str))
    else {
        return Ok(None);
    };
    let Some(launch) = Uuid::parse_str(launch_raw).ok() else {
        return Ok(None);
    };
    let Some(outcome_root) = attempt
        .get("outcome_root")
        .and_then(Value::as_str)
        .filter(|root| valid_root(root))
    else {
        return Ok(None);
    };
    let Ok(bytes) = fs::read(mailbox.worker_path(launch)) else {
        return Ok(None);
    };
    let Ok(address) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(None);
    };
    let Some(address) = address.as_str() else {
        return Ok(None);
    };
    let Ok(worker) = mailbox.resolve_recipient(address) else {
        return Ok(None);
    };
    let harness = record
        .get("harness")
        .and_then(Value::as_str)
        .or_else(|| attempt.get("harness").and_then(Value::as_str));
    let fork = record
        .get("fork_id")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if harness.is_none_or(|harness| worker.harness != harness_identity::normalize(harness))
        || worker.fork != fork
    {
        return Ok(None);
    }
    // Exact sender checkout: match the recorded worktree when present; a
    // delegation without --worktree belongs to the calling checkout.
    let sender_checkout = if let Some(worktree) = record.get("worktree").and_then(Value::as_str) {
        let path = if Path::new(worktree).is_absolute() {
            PathBuf::from(worktree)
        } else {
            caller.join(worktree)
        };
        match local_store::fork_context(&path) {
            Some(context) => {
                if fork.as_deref() != Some(context.fork.as_str()) {
                    return Ok(None);
                }
            }
            None if fork.is_some() => return Ok(None),
            None => {}
        }
        path
    } else {
        let mut candidates = vec![caller.to_path_buf()];
        if let Some(fork_id) = fork.as_deref() {
            if let Some(path) = roots::registered_worktree_path(owner, fork_id) {
                candidates.push(path);
            }
        }
        let actual = mailbox.checkout(&worker)?;
        let Some(path) = candidates.into_iter().find(|candidate| {
            stateroot_core::path_identity::same_directory(candidate, &actual).unwrap_or(false)
        }) else {
            return Ok(None);
        };
        path
    };
    if !stateroot_core::path_identity::same_directory(
        &sender_checkout,
        &mailbox.checkout(&worker)?,
    )? {
        return Ok(None);
    }
    let Some(receipt) = mailbox.handled_return(parent, watch_id, launch_raw, attempt_no)? else {
        return Ok(None);
    };
    let receipt_text = |key: &str| receipt.get(key).and_then(Value::as_str);
    if receipt_text("schema") != Some("stateroot.peer.return_receipt.v1")
        || receipt_text("delegation") != Some(watch_id)
        || receipt_text("sender") != Some(worker.address.as_str())
        || receipt.get("worker_attempt").and_then(Value::as_u64) != Some(attempt_no)
        || receipt_text("worker_launch").is_none_or(|value| !same_uuid(value, launch_raw))
        || receipt_text("message_root") != Some(outcome_root)
        || receipt_text("handled_at").is_none()
    {
        return Ok(None);
    }
    let Some(thread) = receipt_text("thread") else {
        return Ok(None);
    };
    let Some(delivery) = mailbox.delivery_by_thread(parent, thread)? else {
        return Ok(None);
    };
    let message = &delivery.message;
    if !delivery.presented
        || message.from.address != worker.address
        || message.to != parent.address
        || message.thread != thread
        || message.root.as_deref() != Some(outcome_root)
    {
        return Ok(None);
    }
    let Some(links) = message.links.as_ref() else {
        return Ok(None);
    };
    let explicit_return = message.kind == Kind::Reply
        && links.responds_to.as_deref() == Some(thread)
        && links.relation == Some(stateroot_core::peers::Relation::Return);
    if !explicit_return
        || links.delegation.as_deref() != Some(watch_id)
        || links
            .worker_launch
            .as_deref()
            .is_none_or(|value| !same_uuid(value, launch_raw))
        || links.worker_attempt != Some(attempt_no)
    {
        return Ok(None);
    }
    let digest = stateroot_core::peers::message_digest(message);
    if receipt_text("message_digest") != Some(digest.as_str()) {
        return Ok(None);
    }
    let Some(handled) = delivery.handled.as_ref() else {
        return Ok(None);
    };
    if handled.get("schema").and_then(Value::as_str) != Some("stateroot.peer.handled.v1")
        || handled.get("message_digest").and_then(Value::as_str) != Some(digest.as_str())
        || handled.get("thread").and_then(Value::as_str) != Some(thread)
        || handled.get("method").and_then(Value::as_str) != Some("manual_ack")
    {
        return Ok(None);
    }
    Ok(Some(serde_json::json!({
        "schema": "stateroot.peer.wake_suppressed.v1",
        "reason": "explicit_return_already_handled",
        "delegation_id": watch_id,
        "sender_address": worker.address,
        "sender_checkout": sender_checkout.to_string_lossy(),
        "worker_launch": launch.to_string(),
        "worker_attempt": attempt_no,
        "terminal_outcome": terminal_outcome,
        "outcome_root": outcome_root,
        "explicit_return_thread": thread,
        "explicit_return_digest": digest,
        "handled_at": receipt_text("handled_at"),
    })))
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
    let parent_peer = mailbox.own(parent, None)?;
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
    let text = stateroot_core::peers::delegation::outcome_text(
        &watch.id,
        watch.attempt,
        &outcome,
        attempt,
        &record,
    );
    let request = Uuid::parse_str(&watch.request)?;
    let message = match attempt["worker_launch"]
        .as_str()
        .and_then(|value| Uuid::parse_str(value).ok())
    {
        Some(launch) => {
            mailbox.outcome_notice(parent, &text, request, &watch.id, watch.attempt, launch)?
        }
        None => mailbox.delegation_notice(parent, &text, request)?,
    };
    if let Ok(Some(evidence)) = explicit_return_evidence(
        &mailbox,
        &parent_peer,
        &caller,
        owner,
        &record,
        attempt,
        &watch.id,
        watch.attempt,
        &outcome,
    ) {
        if let Err(error) = mailbox.suppress_wake(&message, &evidence) {
            tracing::warn!("delegation wake suppression evidence unavailable: {error:#}");
        }
    }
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
                super::super::peer::wake_receipt(&mailbox, &message, true).await;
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
    let mut delivered = Vec::new();
    for item in entries.flatten() {
        let path = item.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            match deliver(owner, &path) {
                Ok(Some(pair)) => delivered.push(pair),
                Ok(None) => {}
                Err(err) => tracing::debug!("delegation notification deferred: {err:#}"),
            }
        }
    }
    if !delivered.is_empty() {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                for (mailbox, message) in delivered {
                    super::super::peer::wake_receipt(&mailbox, &message, true).await;
                }
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use stateroot_core::peers::{DeliveryMode, LinkInput, Relation};

    fn project() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().expect("project");
        stateroot_core::local_store::init_skeleton(dir.path(), "test", "test", "owner")
            .expect("skeleton");
        let (manifest, _) = roots::create_root(dir.path(), "cli", "base", None).expect("root");
        (dir, manifest.id)
    }

    struct Fixture {
        dir: tempfile::TempDir,
        mail: Mailbox,
        parent: Peer,
        worker: Peer,
        launch: Uuid,
        record: Value,
        reply: Message,
        root: String,
    }

    fn fixture() -> Fixture {
        let (dir, root) = project();
        let mail = Mailbox::open(dir.path()).expect("mail");
        let parent = mail.join("codex", "parent").expect("parent");
        let worker = mail.join("codex", "worker").expect("worker");
        let launch = Uuid::now_v7();
        fs::create_dir_all(mail.worker_path(launch).parent().unwrap()).unwrap();
        fs::write(
            mail.worker_path(launch),
            serde_json::to_vec(&serde_json::json!(worker.address)).unwrap(),
        )
        .unwrap();
        let id = "deleg-1";
        let links = LinkInput {
            worker_launch: Some(launch.to_string()),
            worker_attempt: Some(1),
            delegation: Some(id.into()),
            ..Default::default()
        };
        let question = mail
            .start_linked(
                &parent,
                &worker.address,
                "task",
                Uuid::now_v7(),
                DeliveryMode::Followup,
                false,
                Some(links.clone()),
            )
            .expect("question");
        let reply = mail
            .reply(&worker, &question.thread, "returned result")
            .expect("reply");
        let record = serde_json::json!({
            "schema_version": SCHEMA_V2,
            "id": id,
            "attempt": 1,
            "ts": "2027-01-01T00:00:00Z",
            "harness": "codex",
            "worker_launch": launch.to_string(),
            "outcome_root": root,
            "outcome": "completed",
        });
        Fixture {
            dir,
            mail,
            parent,
            worker,
            launch,
            record,
            reply,
            root,
        }
    }

    fn correlate(
        fixture: &Fixture,
        record: &Value,
        attempt: &Value,
        outcome: &str,
    ) -> Option<Value> {
        explicit_return_evidence(
            &fixture.mail,
            &fixture.parent,
            fixture.dir.path(),
            fixture.dir.path(),
            record,
            attempt,
            "deleg-1",
            1,
            outcome,
        )
        .expect("correlation")
    }

    #[test]
    fn explicit_return_suppresses_only_structurally_matching_handled_outcome() {
        let fixture = fixture();
        fixture
            .mail
            .acknowledge_handled(&fixture.parent, &fixture.reply.thread)
            .expect("handled");
        let evidence = correlate(&fixture, &fixture.record, &fixture.record, "completed")
            .expect("matching handled return");
        assert_eq!(evidence["reason"], "explicit_return_already_handled");
        assert_eq!(evidence["delegation_id"], "deleg-1");
        assert_eq!(evidence["outcome_root"], fixture.root);
        assert_eq!(evidence["worker_attempt"], 1);
        assert_eq!(evidence["explicit_return_thread"], fixture.reply.thread);
        // Suppression is auditable and does not alter the explicit return.
        let delivery = fixture.mail.delivery(&fixture.reply).unwrap();
        assert!(delivery.presented);
        assert!(delivery.handled.is_some());
    }

    #[test]
    fn presentation_without_handling_is_not_suppressed() {
        let fixture = fixture();
        fixture
            .mail
            .acknowledge(&fixture.parent, &fixture.reply.thread)
            .expect("presentation only");
        assert!(correlate(&fixture, &fixture.record, &fixture.record, "completed").is_none());
    }

    #[test]
    fn unrelated_notice_quoting_ids_is_not_suppressed() {
        let fixture = fixture();
        let unrelated = fixture
            .mail
            .start_linked(
                &fixture.worker,
                &fixture.parent.address,
                &format!(
                    "unrelated notice quoting {} and {}",
                    fixture.root, "deleg-1"
                ),
                Uuid::now_v7(),
                DeliveryMode::Followup,
                true,
                None,
            )
            .expect("unrelated notice");
        fixture
            .mail
            .acknowledge_handled(&fixture.parent, &unrelated.thread)
            .expect("handled notice");
        assert!(correlate(&fixture, &fixture.record, &fixture.record, "completed").is_none());
    }

    #[test]
    fn one_way_progress_notice_manual_ack_does_not_suppress_later_completion() {
        let fixture = fixture();
        let notice = fixture
            .mail
            .start_linked(
                &fixture.worker,
                &fixture.parent.address,
                "progress: still blocked, no outcome intended",
                Uuid::now_v7(),
                DeliveryMode::Followup,
                true,
                Some(LinkInput {
                    worker_launch: Some(fixture.launch.to_string()),
                    worker_attempt: Some(1),
                    delegation: Some("deleg-1".into()),
                    ..Default::default()
                }),
            )
            .expect("progress notice");
        assert_eq!(notice.root.as_deref(), Some(fixture.root.as_str()));
        assert_eq!(notice.links.as_ref().unwrap().responds_to, None);
        assert_eq!(notice.links.as_ref().unwrap().relation, None);
        let handled = fixture
            .mail
            .acknowledge_handled(&fixture.parent, &notice.thread)
            .expect("manual ack")
            .expect("simple receipt");
        assert_eq!(handled["method"], "manual_ack");
        assert!(fixture
            .mail
            .handled_return(&fixture.parent, "deleg-1", &fixture.launch.to_string(), 1)
            .unwrap()
            .is_none());
        assert!(correlate(&fixture, &fixture.record, &fixture.record, "completed").is_none());
        assert!(fixture.mail.delivery(&notice).unwrap().presented);
    }

    #[test]
    fn missing_or_different_root_is_not_suppressed() {
        let fixture = fixture();
        fixture
            .mail
            .acknowledge_handled(&fixture.parent, &fixture.reply.thread)
            .expect("handled");
        let mut missing = fixture.record.clone();
        missing["outcome_root"] = Value::Null;
        assert!(correlate(&fixture, &missing, &missing, "completed").is_none());
        let mut different = fixture.record.clone();
        different["outcome_root"] = serde_json::json!("b".repeat(64));
        assert!(correlate(&fixture, &different, &different, "completed").is_none());
    }

    #[test]
    fn changed_or_failed_outcome_is_not_suppressed() {
        let fixture = fixture();
        fixture
            .mail
            .acknowledge_handled(&fixture.parent, &fixture.reply.thread)
            .expect("handled");
        let mut failed = fixture.record.clone();
        failed["outcome"] = serde_json::json!("failed");
        assert!(correlate(&fixture, &failed, &failed, "failed").is_none());
        // Same root but a later terminal outcome change keeps the new wake.
        let mut changed = fixture.record.clone();
        changed["outcome"] = serde_json::json!("cancelled_with_root");
        assert!(correlate(&fixture, &changed, &changed, "cancelled_with_root").is_none());
    }

    #[test]
    fn stale_attempt_is_not_suppressed() {
        let fixture = fixture();
        fixture
            .mail
            .acknowledge_handled(&fixture.parent, &fixture.reply.thread)
            .expect("handled");
        let mut stale = fixture.record.clone();
        stale["attempt"] = serde_json::json!(2);
        let found = explicit_return_evidence(
            &fixture.mail,
            &fixture.parent,
            fixture.dir.path(),
            fixture.dir.path(),
            &stale,
            &stale,
            "deleg-1",
            2,
            "completed",
        )
        .expect("correlation");
        assert!(found.is_none());
    }

    #[test]
    fn corrections_and_wrong_checkouts_are_not_suppressed() {
        let fixture = fixture();
        let base = fixture
            .mail
            .start_linked(
                &fixture.parent,
                &fixture.worker.address,
                "base",
                Uuid::now_v7(),
                DeliveryMode::Followup,
                false,
                Some(LinkInput {
                    worker_launch: Some(fixture.launch.to_string()),
                    worker_attempt: Some(1),
                    delegation: Some("deleg-1".into()),
                    ..Default::default()
                }),
            )
            .expect("base");
        let correction = fixture
            .mail
            .start_linked(
                &fixture.worker,
                &fixture.parent.address,
                "correction to the result",
                Uuid::now_v7(),
                DeliveryMode::Followup,
                true,
                Some(LinkInput {
                    relation: Some(Relation::Correction),
                    responds_to: Some(base.thread),
                    worker_launch: Some(fixture.launch.to_string()),
                    worker_attempt: Some(1),
                    delegation: Some("deleg-1".into()),
                }),
            )
            .expect("correction");
        fixture
            .mail
            .acknowledge_handled(&fixture.parent, &correction.thread)
            .expect("handled correction");
        assert!(fixture
            .mail
            .handled_return(&fixture.parent, "deleg-1", &fixture.launch.to_string(), 1)
            .unwrap()
            .is_none());
        assert!(correlate(&fixture, &fixture.record, &fixture.record, "completed").is_none());
        let delivery = fixture.mail.delivery(&correction).unwrap();
        assert!(delivery.presented);
        assert!(delivery.handled.is_some());

        let fixture = self::fixture();
        fixture
            .mail
            .acknowledge_handled(&fixture.parent, &fixture.reply.thread)
            .expect("handled");
        let other = fixture.dir.path().join("other-checkout");
        fs::create_dir_all(&other).unwrap();
        let mut wrong_checkout = fixture.record.clone();
        wrong_checkout["worktree"] = serde_json::json!(other.to_string_lossy());
        assert!(correlate(&fixture, &wrong_checkout, &wrong_checkout, "completed").is_none());
    }
}

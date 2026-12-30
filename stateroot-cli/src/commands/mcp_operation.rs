//! Explicit logical MCP operations: durable identity, provider evidence and
//! recovery. Ordinary `tools/call` traffic stays in the proxy transport.
use super::delegate::worker;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use stateroot_core::{
    local_store,
    safe_io::{self, ResourceLock},
    verification,
};
use std::path::{Path, PathBuf};

pub(crate) const LOOKUP_METHOD: &str = "stateroot/operations/inspect";
pub(crate) const KEY_META: &str = "stateroot/operation-key";
const OPERATION_SCHEMA: &str = "stateroot.operation.v1";
const RESULT_SCHEMA: &str = "stateroot.operation_result.local.v1";
const OPERATION_META: &str = "stateroot/operation";
const MAX_ATTEMPTS: usize = 128;
const MAX_RECORD_BYTES: usize = 1024 * 1024;
const MAX_RESULT_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_LOOKUP_TIMEOUT_MS: u64 = 2000;
const TEST_EXIT: i32 = 86;

pub(crate) struct OperationPending {
    pub key: String,
    pub intent_sha256: String,
    pub attempt_id: String,
    pub lock: ResourceLock,
}

pub(crate) struct LookupPending {
    pub key: String,
    pub intent_sha256: String,
    pub attempt_id: String,
    pub actor: String,
    pub client_id: Value,
    pub client_request: Value,
    pub record: Value,
    pub allow_retry_on_unsent: bool,
    pub deadline: tokio::time::Instant,
    pub lock: ResourceLock,
}

struct StoredResult {
    sha256: String,
    bytes: u64,
    kind: String,
    reference: Option<String>,
}

#[derive(Clone, Copy)]
pub(crate) struct OperationTarget<'a> {
    pub project: &'a Path,
    pub server: &'a str,
    pub tool: &'a str,
    pub actor: &'a str,
}

pub(crate) enum OperationPlan {
    Refuse {
        status: &'static str,
        reason: String,
    },
    Replay {
        reply: Value,
    },
    Lookup {
        record: Value,
        attempt_id: String,
        allow_retry_on_unsent: bool,
    },
    Send {
        record: Value,
        attempt_id: String,
    },
}

enum LookupEvidence {
    Found {
        kind: String,
        body: Value,
        reference: String,
    },
    Unsent {
        reference: String,
    },
    Unresolved(&'static str),
    Stale(&'static str),
}

pub(crate) fn test_interrupt(point: &str) {
    if std::env::var_os("STATEROOT_TEST_CMD_PROBES").is_none() {
        return;
    }
    if std::env::var("STATEROOT_TEST_OPERATION_INTERRUPT")
        .ok()
        .as_deref()
        == Some(point)
    {
        std::process::exit(TEST_EXIT);
    }
}

pub(crate) fn lookup_timeout() -> std::time::Duration {
    if std::env::var_os("STATEROOT_TEST_CMD_PROBES").is_some() {
        if let Ok(value) = std::env::var("STATEROOT_TEST_OPERATION_LOOKUP_TIMEOUT_MS") {
            if let Ok(ms) = value.parse::<u64>() {
                if ms > 0 {
                    return std::time::Duration::from_millis(ms);
                }
            }
        }
    }
    std::time::Duration::from_millis(DEFAULT_LOOKUP_TIMEOUT_MS)
}

fn hex_digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn value_digest(value: &Value) -> String {
    hex_digest(&serde_json::to_vec(value).expect("JSON value serializes"))
}

pub(crate) fn intent_digest(server: &str, tool: &str, arguments: &Value) -> String {
    value_digest(&json!({
        "server": server,
        "tool": tool,
        "arguments": arguments
    }))
}

fn operation_key(hint: &str) -> String {
    format!(
        "op_{}",
        &hex_digest(format!("explicit\0{hint}").as_bytes())[..32]
    )
}

pub(crate) fn explicit_key_hint(meta: &Value) -> Result<Option<String>, String> {
    match meta.get(KEY_META) {
        None => Ok(None),
        Some(Value::String(hint)) => {
            if hint.is_empty() || hint.len() > 256 || hint.chars().any(char::is_control) {
                return Err("operation key hint must be 1-256 non-control bytes".into());
            }
            Ok(Some(hint.clone()))
        }
        Some(_) => Err("operation key hint must be a string".into()),
    }
}

pub(crate) fn validate_request_meta(request: &Value) -> Result<(), String> {
    let params = request
        .get("params")
        .and_then(Value::as_object)
        .ok_or("tools/call params must be an object")?;
    match params.get("_meta") {
        None | Some(Value::Null) => Ok(()),
        Some(Value::Object(_)) => Ok(()),
        Some(_) => Err("tools/call _meta must be an object".into()),
    }
}

fn sanitize_request_id(value: &Value) -> Value {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
        Value::String(text) if text.len() <= 256 && !text.chars().any(char::is_control) => {
            value.clone()
        }
        other => json!({ "sha256": value_digest(other) }),
    }
}

pub(crate) fn operation_error(id: &Value, key: &str, status: &str, message: &str) -> Value {
    let payload = json!({
        "error": message,
        "operation_key": key,
        "operation_status": status,
        "attempt_sent": false,
        "do_not_retry_blindly": true
    });
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "isError": true,
            "content": [{ "type": "text", "text": payload.to_string() }]
        }
    })
}

fn operations_dir(project: &Path) -> PathBuf {
    local_store::root(project).join("local/operations")
}

fn record_path(project: &Path, key: &str) -> PathBuf {
    operations_dir(project).join(format!("{key}.json"))
}

fn result_path(project: &Path, sha256: &str) -> PathBuf {
    operations_dir(project)
        .join("results")
        .join(format!("{sha256}.json"))
}

pub(crate) fn operation_lock_path(project: &Path, key: &str) -> PathBuf {
    local_store::root(project)
        .join("local/locks/operations")
        .join(format!("{key}.lock"))
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn read_record(project: &Path, key: &str) -> Result<Option<Value>, String> {
    let bytes = match std::fs::read(record_path(project, key)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "operation evidence unreadable; preserved ({error})"
            ))
        }
    };
    if bytes.len() > MAX_RECORD_BYTES {
        return Err("operation evidence byte budget exceeded; preserved".into());
    }
    let record: Value = serde_json::from_slice(&bytes)
        .map_err(|_| "operation evidence is unreadable JSON; preserved".to_owned())?;
    if record.get("schema_version").and_then(Value::as_str) != Some(OPERATION_SCHEMA) {
        return Err("unsupported operation evidence schema; preserved".into());
    }
    if record.get("key").and_then(Value::as_str) != Some(key) {
        return Err("mismatched operation evidence key; preserved".into());
    }
    if record
        .get("intent_sha256")
        .and_then(Value::as_str)
        .is_none()
    {
        return Err("operation evidence lacks input identity; preserved".into());
    }
    if !record.get("attempts").is_some_and(Value::is_array) {
        return Err("operation evidence lacks attempt history; preserved".into());
    }
    Ok(Some(record))
}

fn write_record(project: &Path, key: &str, record: &Value) -> Result<(), String> {
    let mut bytes = serde_json::to_vec_pretty(record)
        .map_err(|_| "operation evidence serialization failed".to_owned())?;
    bytes.push(b'\n');
    if bytes.len() > MAX_RECORD_BYTES {
        return Err("operation evidence byte budget exceeded; evidence not written".into());
    }
    safe_io::atomic_replace(&record_path(project, key), &bytes)
        .map_err(|error| format!("operation evidence write failed: {error}"))
}

fn identity_matches(record: &Value, target: OperationTarget<'_>) -> bool {
    let identity = &record["identity"];
    if identity.get("server").and_then(Value::as_str) != Some(target.server) {
        return false;
    }
    if identity.get("tool").and_then(Value::as_str) != Some(target.tool) {
        return false;
    }
    let current = base_identity(target);
    identity.get("project_id") == current.get("project_id")
        && identity.get("fork") == current.get("fork")
        && identity.get("checkout") == current.get("checkout")
        && identity.get("device") == current.get("device")
}

fn base_identity(target: OperationTarget<'_>) -> Value {
    let manifest = local_store::read_manifest(target.project).ok().flatten();
    let project_id = manifest
        .as_ref()
        .and_then(|value| value.get("project_id"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let fork = local_store::fork_context(target.project);
    let worker = worker::operation_context(target.project);
    let native_session = worker.get("native_session").cloned().unwrap_or(Value::Null);
    let plan_id = worker.get("plan_id").cloned().unwrap_or(Value::Null);
    let plan_revision = worker.get("plan_revision").cloned().unwrap_or(Value::Null);
    let plan_digest = worker.get("plan_digest").cloned().unwrap_or(Value::Null);
    let intended_root = worker.get("intended_root").cloned().unwrap_or(Value::Null);
    let live_plan_digest = worker
        .get("live_plan_digest")
        .cloned()
        .unwrap_or(Value::Null);
    let plan_digest_drift = worker
        .get("plan_digest_drift")
        .cloned()
        .unwrap_or(Value::Null);
    let source_root = stateroot_core::roots::latest_root(target.project)
        .ok()
        .flatten();
    let staged_candidate = verification::operation_candidate(target.project);
    let checkout = fork.as_ref().map(|fork| {
        json!({
            "fork": fork.fork,
            "parent_root": fork.parent_root,
            "claimed_plan": fork.plan
        })
    });
    let fork_id = fork.as_ref().map(|fork| fork.fork.clone());
    json!({
        "server": target.server,
        "tool": target.tool,
        "actor": target.actor,
        "project_id": project_id,
        "device": safe_io::host_namespace(),
        "checkout": checkout,
        "fork": fork_id,
        "native_session": native_session,
        "worker": worker,
        "plan_id": plan_id,
        "plan_revision": plan_revision,
        "plan_digest": plan_digest,
        "intended_root": intended_root,
        "live_plan_digest": live_plan_digest,
        "plan_digest_drift": plan_digest_drift,
        "source_root": source_root,
        "staged_candidate": staged_candidate,
        "verification": Value::Null
    })
}

fn new_attempt_id() -> String {
    format!("a_{}", uuid::Uuid::now_v7().simple())
}

fn new_operation_record(target: OperationTarget<'_>, key: &str, intent_sha256: &str) -> Value {
    let now = local_store::now_rfc3339();
    json!({
        "schema_version": OPERATION_SCHEMA,
        "key": key,
        "intent_sha256": intent_sha256,
        "status": "prepared",
        "identity": base_identity(target),
        "attempts": [],
        "result": Value::Null,
        "limits": {
            "scope": "explicit stateroot/operation-key on instrumented mcp-proxy tools/call only; ordinary calls, arbitrary shell commands, direct Code Mode transport calls and unsupported providers are outside exactly-once recovery",
            "portable": "raw output, credentials and transient leases are excluded from this record",
            "evidence": "uncertain sends require explicit provider operation evidence before reuse"
        },
        "created_at": now,
        "updated_at": now
    })
}

fn append_attempt(record: &mut Value, actor: &str, request_id: &Value) -> Result<String, String> {
    let attempts = record
        .get_mut("attempts")
        .and_then(Value::as_array_mut)
        .ok_or("operation evidence lacks attempt history; preserved".to_owned())?;
    if attempts.len() >= MAX_ATTEMPTS {
        return Err("operation attempt budget reached; no new attempt was sent".into());
    }
    let id = new_attempt_id();
    let number = attempts.len() as u64 + 1;
    let now = local_store::now_rfc3339();
    attempts.push(json!({
        "id": id,
        "number": number,
        "actor": actor,
        "request_id": sanitize_request_id(request_id),
        "action": "send",
        "status": "prepared",
        "sent": false,
        "prepared_at": now,
        "sending_at": Value::Null,
        "sent_at": Value::Null,
        "finished_at": Value::Null,
        "result_sha256": Value::Null,
        "result_kind": Value::Null,
        "evidence": Value::Null,
        "reason": Value::Null,
        "updated_at": now
    }));
    Ok(id)
}

fn prepare_for_send(
    project: &Path,
    key: &str,
    record: &mut Value,
    actor: &str,
    request_id: &Value,
) -> Result<String, String> {
    let id = append_attempt(record, actor, request_id)?;
    record["status"] = json!("prepared");
    record["updated_at"] = json!(local_store::now_rfc3339());
    write_record(project, key, record)?;
    Ok(id)
}

fn prepare_attempt(
    target: OperationTarget<'_>,
    existing: Option<Value>,
    key: &str,
    intent_sha256: &str,
    request_id: &Value,
) -> Result<(Value, String), String> {
    let mut record = match existing {
        Some(record) => {
            if record.get("intent_sha256").and_then(Value::as_str) != Some(intent_sha256) {
                return Err("changed intent under operation key; no attempt was sent".into());
            }
            record
        }
        None => new_operation_record(target, key, intent_sha256),
    };
    let attempt_id = prepare_for_send(target.project, key, &mut record, target.actor, request_id)?;
    Ok((record, attempt_id))
}

fn mark_attempt_phase(
    project: &Path,
    key: &str,
    record: &mut Value,
    attempt_id: &str,
    status: &str,
    top_status: &str,
    evidence: Option<&str>,
) -> Result<(), String> {
    let now = local_store::now_rfc3339();
    let attempts = record
        .get_mut("attempts")
        .and_then(Value::as_array_mut)
        .ok_or("operation evidence lacks attempt history; preserved".to_owned())?;
    let attempt = attempts
        .iter_mut()
        .rev()
        .find(|attempt| attempt.get("id").and_then(Value::as_str) == Some(attempt_id))
        .ok_or("operation attempt disappeared; evidence preserved")?;
    attempt["status"] = json!(status);
    attempt["updated_at"] = json!(now);
    match status {
        "sending" => attempt["sending_at"] = json!(now),
        "sent" => {
            attempt["sent"] = json!(true);
            attempt["sent_at"] = json!(now);
        }
        "acknowledged" | "recovered" | "unresolved" => attempt["finished_at"] = json!(now),
        _ => {}
    }
    if let Some(evidence) = evidence {
        attempt["evidence"] = json!(evidence);
    }
    record["status"] = json!(top_status);
    record["updated_at"] = json!(now);
    write_record(project, key, record)
}

pub(crate) fn mark_attempt_unresolved(
    project: &Path,
    key: &str,
    record: &mut Value,
    attempt_id: &str,
    reason: &str,
) -> Result<(), String> {
    let now = local_store::now_rfc3339();
    let attempts = record
        .get_mut("attempts")
        .and_then(Value::as_array_mut)
        .ok_or("operation evidence lacks attempt history; preserved".to_owned())?;
    let attempt = attempts
        .iter_mut()
        .rev()
        .find(|attempt| attempt.get("id").and_then(Value::as_str) == Some(attempt_id))
        .ok_or("operation attempt disappeared; evidence preserved")?;
    attempt["status"] = json!("unresolved");
    attempt["finished_at"] = json!(now);
    attempt["reason"] = json!(reason);
    attempt["updated_at"] = json!(now);
    record["status"] = json!("unresolved");
    record["updated_at"] = json!(now);
    write_record(project, key, record)
}

pub(crate) fn begin_send(
    project: &Path,
    key: &str,
    record: &mut Value,
    attempt_id: &str,
) -> Result<(), String> {
    test_interrupt("before-send");
    mark_attempt_phase(
        project,
        key,
        record,
        attempt_id,
        "sending",
        "sending",
        Some("provider_send"),
    )?;
    test_interrupt("after-send-marker");
    Ok(())
}

pub(crate) fn finish_sent(
    project: &Path,
    key: &str,
    record: &mut Value,
    attempt_id: &str,
) -> Result<(), String> {
    mark_attempt_phase(
        project,
        key,
        record,
        attempt_id,
        "sent",
        "sent",
        Some("provider_send"),
    )
}

fn provider_metadata(key: &str, intent_sha256: &str, attempt_id: &str) -> Value {
    json!({
        "version": 1,
        "key": key,
        "intent_sha256": intent_sha256,
        "attempt": attempt_id
    })
}

pub(crate) fn build_outgoing_request(
    request: &Value,
    key: &str,
    intent_sha256: &str,
    attempt_id: &str,
    attach_metadata: bool,
) -> Result<Value, String> {
    let mut outgoing = request.clone();
    let params = outgoing
        .get_mut("params")
        .and_then(Value::as_object_mut)
        .ok_or("tools/call params must be an object")?;
    match params.get_mut("_meta") {
        Some(Value::Null) => {
            if attach_metadata {
                params.insert(
                    "_meta".into(),
                    json!({
                        OPERATION_META: provider_metadata(key, intent_sha256, attempt_id)
                    }),
                );
            } else {
                params.remove("_meta");
            }
        }
        Some(meta) => {
            let meta = meta
                .as_object_mut()
                .ok_or("tools/call _meta must be an object")?;
            meta.remove(KEY_META);
            if attach_metadata {
                meta.insert(
                    OPERATION_META.to_string(),
                    provider_metadata(key, intent_sha256, attempt_id),
                );
            } else {
                meta.remove(OPERATION_META);
            }
            if meta.is_empty() {
                params.remove("_meta");
            }
        }
        None => {
            if attach_metadata {
                params.insert(
                    "_meta".into(),
                    json!({
                        OPERATION_META: provider_metadata(key, intent_sha256, attempt_id)
                    }),
                );
            }
        }
    }
    Ok(outgoing)
}

fn result_envelope(kind: &str, body: &Value) -> Result<Vec<u8>, String> {
    if kind != "result" && kind != "error" {
        return Err("unsupported operation result kind".into());
    }
    serde_json::to_vec(&json!({
        "schema_version": RESULT_SCHEMA,
        "kind": kind,
        "body": body
    }))
    .map_err(|_| "operation result serialization failed".into())
}

fn result_digest(kind: &str, body: &Value) -> Result<(String, usize), String> {
    let bytes = result_envelope(kind, body)?;
    Ok((hex_digest(&bytes), bytes.len()))
}

fn store_result(project: &Path, kind: &str, body: &Value) -> Result<StoredResult, String> {
    let bytes = result_envelope(kind, body)?;
    let sha256 = hex_digest(&bytes);
    if bytes.len() > MAX_RESULT_BYTES {
        return Ok(StoredResult {
            sha256,
            bytes: bytes.len() as u64,
            kind: kind.into(),
            reference: None,
        });
    }
    let path = result_path(project, &sha256);
    match std::fs::read(&path) {
        Ok(existing) => {
            if existing != bytes {
                return Err("machine-local result cache content conflict".into());
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let parent = path
                .parent()
                .ok_or("operation result cache has no parent directory")?;
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("operation result cache unavailable: {error}"))?;
            safe_io::atomic_replace(&path, &bytes)
                .map_err(|error| format!("operation result cache write failed: {error}"))?;
        }
        Err(error) => return Err(format!("operation result cache unreadable: {error}")),
    }
    Ok(StoredResult {
        sha256: sha256.clone(),
        bytes: bytes.len() as u64,
        kind: kind.into(),
        reference: Some(format!("local/operations/results/{sha256}.json")),
    })
}

fn stored_result_json(stored: &StoredResult) -> Value {
    json!({
        "sha256": stored.sha256,
        "bytes": stored.bytes,
        "kind": stored.kind,
        "reference": stored.reference
    })
}

fn load_result(project: &Path, sha256: &str) -> Result<Option<(String, Value)>, String> {
    if !valid_sha256(sha256) {
        return Err("invalid operation result digest; preserved".into());
    }
    let bytes = match std::fs::read(result_path(project, sha256)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("operation result cache unreadable: {error}")),
    };
    if bytes.len() > MAX_RESULT_BYTES + 1024 {
        return Err("operation result cache byte budget exceeded".into());
    }
    if hex_digest(&bytes) != sha256 {
        return Err("operation result cache digest mismatch; preserved".into());
    }
    let envelope: Value = serde_json::from_slice(&bytes)
        .map_err(|_| "operation result cache is unreadable JSON".to_owned())?;
    if envelope.get("schema_version").and_then(Value::as_str) != Some(RESULT_SCHEMA) {
        return Err("unsupported operation result cache schema; preserved".into());
    }
    let kind = envelope
        .get("kind")
        .and_then(Value::as_str)
        .filter(|kind| *kind == "result" || *kind == "error")
        .ok_or("operation result cache kind is unsupported")?
        .to_owned();
    let body = envelope
        .get("body")
        .cloned()
        .ok_or("operation result cache lacks a body")?;
    Ok(Some((kind, body)))
}

pub(crate) fn build_reply(client_id: &Value, kind: &str, body: Value) -> Value {
    if kind == "error" {
        json!({ "jsonrpc": "2.0", "id": client_id, "error": body })
    } else {
        json!({ "jsonrpc": "2.0", "id": client_id, "result": body })
    }
}

fn replay_reply(
    project: &Path,
    record: &Value,
    client_id: &Value,
) -> Result<Option<Value>, String> {
    let result = &record["result"];
    if !result.is_object() {
        return Ok(None);
    }
    let Some(sha256) = result.get("sha256").and_then(Value::as_str) else {
        return Ok(None);
    };
    let Some(kind) = result.get("kind").and_then(Value::as_str) else {
        return Ok(None);
    };
    let Some((stored_kind, body)) = load_result(project, sha256)? else {
        return Ok(None);
    };
    if stored_kind != kind {
        return Err("retained result kind does not match its cache; preserved".into());
    }
    Ok(Some(build_reply(client_id, &stored_kind, body)))
}

pub(crate) fn complete_attempt(
    project: &Path,
    key: &str,
    record: &mut Value,
    attempt_id: &str,
    kind: &str,
    body: &Value,
    evidence: &str,
) -> Result<(), String> {
    let stored = store_result(project, kind, body)?;
    if record.get("status").and_then(Value::as_str) == Some("completed")
        && record.get("result").is_some_and(Value::is_object)
    {
        let existing_sha = record["result"].get("sha256").and_then(Value::as_str);
        if existing_sha != Some(stored.sha256.as_str()) {
            return Err("retained original result differs; preserved".into());
        }
    }
    let now = local_store::now_rfc3339();
    let attempts = record
        .get_mut("attempts")
        .and_then(Value::as_array_mut)
        .ok_or("operation evidence lacks attempt history; preserved".to_owned())?;
    let attempt = attempts
        .iter_mut()
        .rev()
        .find(|attempt| attempt.get("id").and_then(Value::as_str) == Some(attempt_id))
        .ok_or("operation attempt disappeared; evidence preserved")?;
    attempt["status"] = json!("acknowledged");
    attempt["finished_at"] = json!(now);
    attempt["evidence"] = json!(evidence);
    attempt["result_sha256"] = json!(stored.sha256);
    attempt["result_kind"] = json!(stored.kind);
    attempt["updated_at"] = json!(now);
    record["status"] = json!("completed");
    record["result"] = stored_result_json(&stored);
    record["updated_at"] = json!(now);
    write_record(project, key, record)
}

fn record_recovered_result(
    project: &Path,
    key: &str,
    record: &mut Value,
    actor: &str,
    request_id: &Value,
    stored: &StoredResult,
    provider_reference: &str,
) -> Result<(), String> {
    let now = local_store::now_rfc3339();
    let attempts = record
        .get_mut("attempts")
        .and_then(Value::as_array_mut)
        .ok_or("operation evidence lacks attempt history; preserved".to_owned())?;
    if attempts.len() >= MAX_ATTEMPTS {
        return Err("operation attempt budget reached; recovered result not persisted".into());
    }
    let number = attempts.len() as u64 + 1;
    attempts.push(json!({
        "id": new_attempt_id(),
        "number": number,
        "actor": actor,
        "request_id": sanitize_request_id(request_id),
        "action": "recovery",
        "status": "recovered",
        "sent": false,
        "prepared_at": now,
        "sending_at": Value::Null,
        "sent_at": Value::Null,
        "finished_at": now,
        "result_sha256": stored.sha256,
        "result_kind": stored.kind,
        "evidence": "provider_lookup",
        "provider_reference": provider_reference,
        "reason": Value::Null,
        "updated_at": now
    }));
    record["status"] = json!("completed");
    record["result"] = stored_result_json(stored);
    record["updated_at"] = json!(now);
    write_record(project, key, record)
}

fn record_recovery_unresolved(
    project: &Path,
    key: &str,
    record: &mut Value,
    actor: &str,
    request_id: &Value,
    evidence: &str,
    reason: &str,
) -> Value {
    let now = local_store::now_rfc3339();
    if let Some(attempts) = record.get_mut("attempts").and_then(Value::as_array_mut) {
        if attempts.len() < MAX_ATTEMPTS {
            let number = attempts.len() as u64 + 1;
            attempts.push(json!({
                "id": new_attempt_id(),
                "number": number,
                "actor": actor,
                "request_id": sanitize_request_id(request_id),
                "action": "recovery",
                "status": "unresolved",
                "sent": false,
                "prepared_at": now,
                "sending_at": Value::Null,
                "sent_at": Value::Null,
                "finished_at": now,
                "result_sha256": Value::Null,
                "result_kind": Value::Null,
                "evidence": evidence,
                "reason": reason,
                "updated_at": now
            }));
        }
    }
    if record.get("status").and_then(Value::as_str) != Some("completed") {
        record["status"] = json!("unresolved");
    }
    record["updated_at"] = json!(now);
    let _ = write_record(project, key, record);
    let message = format!(
        "MCP operation {key} has an unresolved outcome ({reason}); no new attempt was sent. Recover from provider evidence before retrying."
    );
    operation_error(request_id, key, "unresolved", &message)
}

pub(crate) fn record_lookup_unresolved(
    project: &Path,
    key: &str,
    record: &mut Value,
    actor: &str,
    request_id: &Value,
    reason: &str,
) -> Value {
    record_recovery_unresolved(
        project,
        key,
        record,
        actor,
        request_id,
        "provider_lookup",
        reason,
    )
}

fn last_send_attempt_id(record: &Value) -> Option<String> {
    record
        .get("attempts")
        .and_then(Value::as_array)
        .and_then(|attempts| {
            attempts.iter().rev().find_map(|attempt| {
                if attempt.get("action").and_then(Value::as_str) == Some("send") {
                    attempt
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned)
                } else {
                    None
                }
            })
        })
}

fn lookup_attempt_id(record: &Value, key: &str) -> Result<String, OperationPlan> {
    last_send_attempt_id(record).ok_or_else(|| OperationPlan::Refuse {
        status: "unresolved",
        reason: format!(
            "operation {key} has incomplete attempt history; evidence preserved and no attempt was sent"
        ),
    })
}

fn retain_negative_proof(
    project: &Path,
    key: &str,
    record: &mut Value,
    attempt_id: &str,
    reference: &str,
) -> Result<(), String> {
    if attempt_id.is_empty() || reference.is_empty() {
        return Err("incomplete negative proof; preserved".into());
    }
    let now = local_store::now_rfc3339();
    let attempts = record
        .get_mut("attempts")
        .and_then(Value::as_array_mut)
        .ok_or("operation evidence lacks attempt history; preserved".to_owned())?;
    let attempt = attempts
        .iter_mut()
        .rev()
        .find(|attempt| attempt.get("id").and_then(Value::as_str) == Some(attempt_id))
        .ok_or("operation attempt disappeared; evidence preserved")?;
    if attempt.get("action").and_then(Value::as_str) != Some("send") {
        return Err("negative proof is not bound to a send attempt; preserved".into());
    }
    attempt["provider_reference"] = json!(reference);
    attempt["negative_proof"] = json!({
        "attempt": attempt_id,
        "reference": reference,
        "outcome": "unsent"
    });
    attempt["evidence"] = json!("provider_negative_unsent");
    attempt["updated_at"] = json!(now);
    record["updated_at"] = json!(now);
    write_record(project, key, record)
}

pub(crate) fn plan_operation(
    target: OperationTarget<'_>,
    existing: Option<Value>,
    key: &str,
    intent_sha256: &str,
    client_id: &Value,
    provider_lookup_supported: bool,
) -> Result<OperationPlan, String> {
    if let Some(record) = existing {
        if record.get("intent_sha256").and_then(Value::as_str) != Some(intent_sha256) {
            return Ok(OperationPlan::Refuse {
                status: "rejected_changed_intent",
                reason: format!(
                    "operation {key} already belongs to a different input intent; changed intent refused and no attempt was sent"
                ),
            });
        }
        if !identity_matches(&record, target) {
            return Ok(OperationPlan::Refuse {
                status: "unresolved",
                reason: format!(
                    "operation {key} identity does not match retained evidence; preserved and no attempt was sent"
                ),
            });
        }
        match record.get("status").and_then(Value::as_str) {
            Some("completed") => match replay_reply(target.project, &record, client_id) {
                Ok(Some(reply)) => Ok(OperationPlan::Replay { reply }),
                Ok(None) => {
                    if provider_lookup_supported {
                        match lookup_attempt_id(&record, key) {
                            Ok(attempt_id) => Ok(OperationPlan::Lookup {
                                record,
                                attempt_id,
                                allow_retry_on_unsent: false,
                            }),
                            Err(plan) => Ok(plan),
                        }
                    } else {
                        let mut record = record;
                        let reply = record_recovery_unresolved(
                            target.project,
                            key,
                            &mut record,
                            target.actor,
                            client_id,
                            "provider_evidence_unsupported",
                            "completed_result_unavailable_provider_evidence_unsupported",
                        );
                        Ok(OperationPlan::Replay { reply })
                    }
                }
                Err(_) => {
                    let mut record = record;
                    let reply = record_recovery_unresolved(
                        target.project,
                        key,
                        &mut record,
                        target.actor,
                        client_id,
                        "local_result_cache",
                        "local_original_result_unavailable",
                    );
                    Ok(OperationPlan::Replay { reply })
                }
            },
            Some("prepared") => {
                let (record, attempt_id) =
                    prepare_attempt(target, Some(record), key, intent_sha256, client_id)?;
                Ok(OperationPlan::Send { record, attempt_id })
            }
            Some("sending") | Some("sent") | Some("unresolved") => {
                if provider_lookup_supported {
                    match lookup_attempt_id(&record, key) {
                        Ok(attempt_id) => Ok(OperationPlan::Lookup {
                            record,
                            attempt_id,
                            allow_retry_on_unsent: true,
                        }),
                        Err(plan) => Ok(plan),
                    }
                } else {
                    let mut record = record;
                    let reply = record_recovery_unresolved(
                        target.project,
                        key,
                        &mut record,
                        target.actor,
                        client_id,
                        "provider_evidence_unsupported",
                        "provider_evidence_unsupported",
                    );
                    Ok(OperationPlan::Replay { reply })
                }
            }
            Some(_) | None => Ok(OperationPlan::Refuse {
                status: "unresolved",
                reason: format!(
                    "operation {key} has an unsupported recorded status; evidence preserved and no attempt was sent"
                ),
            }),
        }
    } else {
        let (record, attempt_id) = prepare_attempt(target, None, key, intent_sha256, client_id)?;
        Ok(OperationPlan::Send { record, attempt_id })
    }
}

pub(crate) fn provider_lookup_from_initialize(msg: &Value) -> Option<String> {
    let operations = msg.pointer("/result/capabilities/experimental/stateroot.operations")?;
    if operations.get("version").and_then(Value::as_u64) != Some(1) {
        return None;
    }
    let method = operations
        .get("lookup")
        .and_then(Value::as_str)
        .filter(|method| !method.is_empty())
        .unwrap_or(LOOKUP_METHOD);
    Some(method.to_owned())
}

fn operation_meta_matches(meta: &Value, key: &str, intent_sha256: &str, attempt_id: &str) -> bool {
    meta.get("version").and_then(Value::as_u64) == Some(1)
        && meta.get("key").and_then(Value::as_str) == Some(key)
        && meta.get("intent_sha256").and_then(Value::as_str) == Some(intent_sha256)
        && meta.get("attempt").and_then(Value::as_str) == Some(attempt_id)
}

pub(crate) fn reply_meta_matches(
    msg: &Value,
    key: &str,
    intent_sha256: &str,
    attempt_id: &str,
) -> bool {
    let Some(meta) = msg
        .pointer("/result/_meta")
        .and_then(|meta| meta.get(OPERATION_META))
    else {
        return true;
    };
    operation_meta_matches(meta, key, intent_sha256, attempt_id)
}

fn result_meta_matches(body: &Value, key: &str, intent_sha256: &str, attempt_id: &str) -> bool {
    let Some(meta) = body
        .pointer("/_meta")
        .and_then(|meta| meta.get(OPERATION_META))
    else {
        return true;
    };
    operation_meta_matches(meta, key, intent_sha256, attempt_id)
}

fn echoed_caller_reference(
    reference: &str,
    key: &str,
    intent_sha256: &str,
    attempt_id: &str,
) -> bool {
    reference == key
        || reference == intent_sha256
        || reference == attempt_id
        || reference == format!("{key}/{attempt_id}")
        || reference == format!("{key}:{attempt_id}")
        || reference == format!("{attempt_id}:{intent_sha256}")
}

fn independent_reference(
    result: &serde_json::Map<String, Value>,
    key: &str,
    intent_sha256: &str,
    attempt_id: &str,
) -> Result<String, &'static str> {
    let Some(reference) = result
        .get("reference")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty() && value.len() <= 512)
        .map(str::to_owned)
    else {
        return Err("provider_evidence_missing_reference");
    };
    if echoed_caller_reference(&reference, key, intent_sha256, attempt_id) {
        return Err("provider_evidence_echoed_reference");
    }
    Ok(reference)
}

fn contradictory_unsent(result: &serde_json::Map<String, Value>) -> bool {
    result.get("result").is_some_and(|value| !value.is_null())
        || result.get("error").is_some_and(|value| !value.is_null())
}

fn parse_lookup_reply(
    msg: &Value,
    key: &str,
    intent_sha256: &str,
    attempt_id: &str,
) -> LookupEvidence {
    if msg.get("error").is_some_and(|error| !error.is_null()) {
        return LookupEvidence::Unresolved("provider_lookup_error");
    }
    let Some(result) = msg.get("result").and_then(Value::as_object) else {
        return LookupEvidence::Unresolved("provider_lookup_missing_result");
    };
    if result.get("key").and_then(Value::as_str) != Some(key) {
        return LookupEvidence::Stale("provider_evidence_key_mismatch");
    }
    if result.get("intent_sha256").and_then(Value::as_str) != Some(intent_sha256) {
        return LookupEvidence::Stale("provider_evidence_intent_mismatch");
    }
    if attempt_id.is_empty() || result.get("attempt").and_then(Value::as_str) != Some(attempt_id) {
        return LookupEvidence::Stale("provider_evidence_attempt_mismatch");
    }
    match result.get("found").and_then(Value::as_bool) {
        Some(true) => {
            let reference = match independent_reference(result, key, intent_sha256, attempt_id) {
                Ok(reference) => reference,
                Err(reason) => return LookupEvidence::Unresolved(reason),
            };
            if result.get("outcome").and_then(Value::as_str) != Some("confirmed") {
                return LookupEvidence::Unresolved("provider_evidence_not_confirmed");
            }
            if result.get("received").and_then(Value::as_bool) != Some(true) {
                return LookupEvidence::Unresolved("provider_evidence_received_unconfirmed");
            }
            let (kind, body) =
                if let Some(error) = result.get("error").filter(|value| !value.is_null()) {
                    ("error", error.clone())
                } else if let Some(body) = result.get("result").filter(|value| !value.is_null()) {
                    ("result", body.clone())
                } else {
                    return LookupEvidence::Unresolved("provider_evidence_missing_result");
                };
            if kind == "result" && !result_meta_matches(&body, key, intent_sha256, attempt_id) {
                return LookupEvidence::Stale("provider_evidence_intent_mismatch");
            }
            LookupEvidence::Found {
                kind: kind.into(),
                body,
                reference,
            }
        }
        Some(false) => {
            if contradictory_unsent(result) {
                return LookupEvidence::Unresolved("provider_evidence_contradictory_unsent");
            }
            if result.get("received").and_then(Value::as_bool) != Some(false)
                || result.get("outcome").and_then(Value::as_str) != Some("unsent")
            {
                return LookupEvidence::Unresolved("provider_evidence_does_not_prove_unsent");
            }
            match independent_reference(result, key, intent_sha256, attempt_id) {
                Ok(reference) => LookupEvidence::Unsent { reference },
                Err(reason) => LookupEvidence::Unresolved(reason),
            }
        }
        None => LookupEvidence::Unresolved("provider_evidence_malformed"),
    }
}

pub(crate) fn provider_outcome(msg: &Value) -> Option<(String, Value)> {
    if let Some(error) = msg.get("error").filter(|value| !value.is_null()) {
        return Some(("error".into(), error.clone()));
    }
    if let Some(result) = msg.get("result").filter(|value| !value.is_null()) {
        return Some(("result".into(), result.clone()));
    }
    None
}

pub(crate) fn instrumented_request(
    request: &Value,
) -> Result<Option<(String, String, Value)>, String> {
    validate_request_meta(request)?;
    let Some(name) = request.pointer("/params/name").and_then(Value::as_str) else {
        return Ok(None);
    };
    let meta = request
        .pointer("/params/_meta")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let Some(hint) = explicit_key_hint(&meta)? else {
        return Ok(None);
    };
    let arguments = request
        .pointer("/params/arguments")
        .cloned()
        .unwrap_or(Value::Null);
    Ok(Some((hint, name.to_owned(), arguments)))
}

pub(crate) fn resolve_key(hint: &str) -> String {
    operation_key(hint)
}

pub(crate) enum LookupApply {
    Reply(Value),
    Retry {
        record: Value,
        attempt_id: String,
        lock: ResourceLock,
    },
}

pub(crate) fn apply_lookup(project: &Path, lookup: LookupPending, msg: &Value) -> LookupApply {
    let LookupPending {
        key,
        intent_sha256,
        attempt_id,
        actor,
        client_id,
        client_request: _,
        mut record,
        allow_retry_on_unsent,
        deadline: _,
        lock,
    } = lookup;
    match parse_lookup_reply(msg, &key, &intent_sha256, &attempt_id) {
        LookupEvidence::Found {
            kind,
            body,
            reference,
        } => match result_digest(&kind, &body) {
            Err(reason) => LookupApply::Reply(operation_error(
                &client_id,
                &key,
                "unresolved",
                &format!("MCP operation {key} provider result is unsupported ({reason}); no new attempt was sent."),
            )),
            Ok((actual_sha, _)) => {
                let conflict = record.get("status").and_then(Value::as_str) == Some("completed")
                    && record.get("result").is_some_and(Value::is_object)
                    && (record["result"].get("sha256").and_then(Value::as_str)
                        != Some(actual_sha.as_str())
                        || record["result"].get("kind").and_then(Value::as_str)
                            != Some(kind.as_str()));
                if conflict {
                    LookupApply::Reply(record_lookup_unresolved(
                        project,
                        &key,
                        &mut record,
                        &actor,
                        &client_id,
                        "provider_evidence_conflicts_with_retained_result",
                    ))
                } else {
                    match store_result(project, &kind, &body) {
                        Err(_) => LookupApply::Reply(record_lookup_unresolved(
                            project,
                            &key,
                            &mut record,
                            &actor,
                            &client_id,
                            "provider_result_cache_unavailable",
                        )),
                        Ok(stored) => match record_recovered_result(
                            project,
                            &key,
                            &mut record,
                            &actor,
                            &client_id,
                            &stored,
                            &reference,
                        ) {
                            Err(_) => LookupApply::Reply(operation_error(
                                &client_id,
                                &key,
                                "unresolved",
                                &format!("MCP operation {key} recovered provider evidence but could not retain it; no new attempt was sent."),
                            )),
                            Ok(()) => {
                                test_interrupt("after-receipt-before-return");
                                LookupApply::Reply(build_reply(&client_id, &stored.kind, body))
                            }
                        },
                    }
                }
            }
        },
        LookupEvidence::Unsent { reference } => {
            if let Err(reason) =
                retain_negative_proof(project, &key, &mut record, &attempt_id, &reference)
            {
                LookupApply::Reply(record_lookup_unresolved(
                    project,
                    &key,
                    &mut record,
                    &actor,
                    &client_id,
                    &format!("provider_negative_proof_unretained:{reason}"),
                ))
            } else if !allow_retry_on_unsent {
                LookupApply::Reply(record_lookup_unresolved(
                    project,
                    &key,
                    &mut record,
                    &actor,
                    &client_id,
                    "provider_has_no_evidence_for_completed_operation",
                ))
            } else {
                match prepare_for_send(project, &key, &mut record, &actor, &client_id) {
                    Err(reason) => LookupApply::Reply(record_lookup_unresolved(
                        project, &key, &mut record, &actor, &client_id, &reason,
                    )),
                    Ok(new_attempt) => LookupApply::Retry {
                        record,
                        attempt_id: new_attempt,
                        lock,
                    },
                }
            }
        }
        LookupEvidence::Unresolved(reason) | LookupEvidence::Stale(reason) => {
            LookupApply::Reply(record_lookup_unresolved(
                project,
                &key,
                &mut record,
                &actor,
                &client_id,
                reason,
            ))
        }
    }
}

pub(crate) fn finish_tool_reply(
    project: &Path,
    operation: OperationPending,
    msg: &Value,
) -> Result<Value, Value> {
    let OperationPending {
        key,
        intent_sha256,
        attempt_id,
        lock: _lock,
    } = operation;
    if !reply_meta_matches(msg, &key, &intent_sha256, &attempt_id) {
        if let Ok(Some(mut record)) = read_record(project, &key) {
            let _ = mark_attempt_unresolved(
                project,
                &key,
                &mut record,
                &attempt_id,
                "stale_or_mismatched_provider_reply",
            );
        }
        return Err(operation_error(
            &msg["id"],
            &key,
            "unresolved",
            &format!("MCP operation {key} received a stale or mismatched provider reply; no result was returned and no new attempt was sent."),
        ));
    }
    let Some((kind, body)) = provider_outcome(msg) else {
        if let Ok(Some(mut record)) = read_record(project, &key) {
            let _ = mark_attempt_unresolved(
                project,
                &key,
                &mut record,
                &attempt_id,
                "malformed_provider_reply",
            );
        }
        return Err(operation_error(
            &msg["id"],
            &key,
            "unresolved",
            &format!("MCP operation {key} received a malformed provider reply; no result was returned and no new attempt was sent."),
        ));
    };
    let mut record = match read_record(project, &key) {
        Ok(Some(record)) => record,
        _ => {
            return Err(operation_error(
                &msg["id"],
                &key,
                "unresolved",
                &format!("MCP operation {key} evidence is unavailable; the provider result was not returned and no new attempt was sent."),
            ));
        }
    };
    if let Err(reason) = complete_attempt(
        project,
        &key,
        &mut record,
        &attempt_id,
        &kind,
        &body,
        "provider_reply",
    ) {
        return Err(operation_error(
            &msg["id"],
            &key,
            "unresolved",
            &format!("MCP operation {key} result evidence could not be retained ({reason}); do not retry blindly."),
        ));
    }
    test_interrupt("after-receipt-before-return");
    Ok(msg.clone())
}

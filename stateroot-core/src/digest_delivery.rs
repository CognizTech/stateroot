//! Machine-local ledger for identity/resume digest delivery.
//!
//! Hook injection and `stateroot resume` share one file under
//! `.stateroot/local/` so a consumed digest is not reprinted, a missed
//! session-start can still inject on the first prompt, and two chats are
//! not collapsed into one delivery slot.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::local_store;
#[cfg(test)]
use crate::local_store::SESSION_STALE_MINUTES;
use crate::skill_federation::normalize_harness;

/// Schema id written into the ledger.
pub const SCHEMA_VERSION: &str = "stateroot.digest_delivery.v1";
/// Near-simultaneous hook retries without a session id are collapsed.
pub const RETRY_DEBOUNCE_MS: i64 = 5_000;
/// Test-only override for the debounce window: integration tests on slow
/// filesystems/CI can take longer than 5s between two spawned commands, and
/// must not turn that machine latency into a red suite. Never set in
/// production.
const RETRY_DEBOUNCE_ENV: &str = "STATEROOT_TEST_RETRY_DEBOUNCE_MS";
/// Ring-buffer cap.
pub const MAX_ENTRIES: usize = 64;

fn retry_debounce_ms() -> i64 {
    std::env::var(RETRY_DEBOUNCE_ENV)
        .ok()
        .and_then(|raw| raw.parse::<i64>().ok())
        .filter(|ms| *ms > 0)
        .unwrap_or(RETRY_DEBOUNCE_MS)
}

/// Millisecond-precision delivery stamps: second-truncated stamps add ±1s of
/// quantization noise to debounce math, which flips borderline decisions.
fn now_stamp() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Why a digest is being considered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryIntent {
    /// Ordinary session identity/resume.
    Session,
    /// Compaction re-injection (never suppressed by session delivery).
    Compact,
}

/// Which CLI surface is asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryChannel {
    /// Lifecycle hook stdout.
    Hook,
    /// `stateroot resume`.
    Resume,
}

/// Outcome of [`should_deliver`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeliveryDecision {
    /// Print the digest.
    pub deliver: bool,
    /// Stable reason token.
    pub reason: &'static str,
}

impl DeliveryDecision {
    fn yes(reason: &'static str) -> Self {
        Self {
            deliver: true,
            reason,
        }
    }

    fn no(reason: &'static str) -> Self {
        Self {
            deliver: false,
            reason,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Ledger {
    schema_version: String,
    entries: Vec<LedgerEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LedgerEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runtime: Option<String>,
    harness: String,
    handoff_seq: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_id: Option<String>,
    content_fp: String,
    intent: DeliveryIntent,
    channel: DeliveryChannel,
    #[serde(default)]
    event: String,
    delivered_at: String,
}

/// Extract a conversation/session id from a hook payload when present.
pub fn session_id_from_payload(payload: &Value) -> Option<String> {
    for key in [
        "session_id",
        "conversation_id",
        "generation_id",
        "sessionId",
        "conversationId",
        "generationId",
        "messageID",
        "composerId",
    ] {
        if let Some(id) = payload.get(key).and_then(Value::as_str) {
            let id = id.trim();
            if !id.is_empty() {
                return Some(id.to_string());
            }
        }
    }
    if let Some(nested) = payload.get("session").and_then(Value::as_object) {
        for key in ["id", "session_id", "conversation_id"] {
            if let Some(id) = nested.get(key).and_then(Value::as_str) {
                let id = id.trim();
                if !id.is_empty() {
                    return Some(id.to_string());
                }
            }
        }
    }
    None
}

/// Current handoff sequence, or `0` when none exists yet.
pub fn handoff_seq(project_dir: &Path) -> i64 {
    local_store::read_handoff_local(project_dir)
        .ok()
        .flatten()
        .and_then(|handoff| handoff.get("seq").and_then(Value::as_i64))
        .unwrap_or(0)
}

/// Fingerprint of identity + handoff state that should invalidate a prior delivery.
pub fn content_fingerprint(project_dir: &Path) -> String {
    let seq = handoff_seq(project_dir);
    let mut handoff = local_store::read_handoff_local(project_dir)
        .ok()
        .flatten()
        .unwrap_or(Value::Null);
    if let Some(obj) = handoff.as_object_mut() {
        // Acceptance is updated by resume itself — exclude from delivery fp.
        obj.remove("accepted_by");
    }
    let home = crate::harness_install::home_dir().ok();
    let user = home
        .as_deref()
        .and_then(crate::user_profile::read)
        .unwrap_or_default();
    let soul = home
        .as_ref()
        .and_then(|h| crate::soul::read_canonical(h))
        .unwrap_or_default();
    let persona_cache = crate::config::config_dir()
        .ok()
        .and_then(|dir| fs::read_to_string(dir.join("persona.md")).ok())
        .unwrap_or_default();
    let overlay = local_store::root(project_dir).join("soul/OVERLAY.md");
    let overlay_text = fs::read_to_string(overlay).unwrap_or_default();
    let payload = json!({
        "handoff": handoff,
        "overlay": overlay_text,
        "persona_cache": persona_cache,
        "seq": seq,
        "soul": soul,
        "user": user,
    });
    crate::canonical::content_hash(&payload).unwrap_or_else(|_| {
        format!(
            "sha256:seq-{seq}-len-{}",
            user.len() + soul.len() + persona_cache.len()
        )
    })
}

/// Decide whether to print a digest.
pub fn should_deliver(
    project_dir: &Path,
    harness: &str,
    intent: DeliveryIntent,
    channel: DeliveryChannel,
    payload: &Value,
    content_fp: &str,
    force: bool,
) -> DeliveryDecision {
    if force {
        return DeliveryDecision::yes("forced");
    }
    if intent == DeliveryIntent::Compact {
        return DeliveryDecision::yes("compact");
    }
    let harness = normalize_harness(harness);
    let seq = handoff_seq(project_dir);
    let session_id = session_id_from_payload(payload);
    let ledger = load_or_migrate(project_dir);
    decide(
        &ledger,
        &harness,
        seq,
        session_id.as_deref(),
        content_fp,
        channel,
        &now_stamp(),
    )
}

/// Record a successful print.
pub fn mark_delivered(
    project_dir: &Path,
    harness: &str,
    intent: DeliveryIntent,
    channel: DeliveryChannel,
    event: &str,
    payload: &Value,
    content_fp: &str,
) {
    let _lock = crate::fs_lock::FileLock::acquire(
        local_store::root(project_dir).join("local/digest-delivery.v1.json.lock"),
    );
    let mut ledger = load_or_migrate(project_dir);
    ledger.entries.push(LedgerEntry {
        runtime: Some(runtime_scope()),
        harness: normalize_harness(harness),
        handoff_seq: handoff_seq(project_dir),
        session_id: session_id_from_payload(payload),
        content_fp: content_fp.to_string(),
        intent,
        channel,
        event: event.to_string(),
        delivered_at: now_stamp(),
    });
    if ledger.entries.len() > MAX_ENTRIES {
        let drop = ledger.entries.len() - MAX_ENTRIES;
        ledger.entries.drain(0..drop);
    }
    let _ = write_ledger(project_dir, &ledger);
}

fn decide(
    ledger: &Ledger,
    harness: &str,
    seq: i64,
    session_id: Option<&str>,
    content_fp: &str,
    channel: DeliveryChannel,
    now: &str,
) -> DeliveryDecision {
    let runtime = runtime_scope();
    let session_entries: Vec<&LedgerEntry> = ledger
        .entries
        .iter()
        .filter(|e| {
            e.intent == DeliveryIntent::Session
                && e.harness == harness
                && e.runtime.as_ref().is_none_or(|r| r == &runtime)
        })
        .collect();

    match channel {
        DeliveryChannel::Resume => {
            // A manual resume carries no session id, so a matching entry
            // may be THIS session's earlier print or a brand-new session
            // that has received nothing (hook-less IDE/ACP sessions rely
            // on resume as their only channel). Only collapse
            // near-simultaneous retries; anything older is a new session
            // and must receive the digest — a starved session (no state,
            // no identity) costs far more than a rare double print.
            if let Some(id) = session_id {
                if let Some(latest) = session_entries.iter().rev().find(|e| {
                    e.session_id.as_deref() == Some(id) && e.runtime.as_ref() == Some(&runtime)
                }) {
                    if latest.handoff_seq == seq && latest.content_fp == content_fp {
                        return DeliveryDecision::no("same_session");
                    }
                }
                return DeliveryDecision::yes("fresh");
            }
            let duplicate = session_entries.iter().any(|e| {
                e.handoff_seq == seq
                    && e.content_fp == content_fp
                    && within_debounce(&e.delivered_at, now)
            });
            if duplicate {
                return DeliveryDecision::no("duplicate");
            }
            DeliveryDecision::yes("fresh")
        }
        DeliveryChannel::Hook => {
            if let Some(session_id) = session_id {
                if session_entries.iter().any(|e| {
                    e.session_id.as_deref() == Some(session_id) && e.content_fp == content_fp
                }) {
                    return DeliveryDecision::no("duplicate");
                }
                if session_entries.iter().any(|e| {
                    e.session_id.as_deref() == Some(session_id) && e.content_fp != content_fp
                }) {
                    return DeliveryDecision::yes("stale_content");
                }
                return DeliveryDecision::yes("fresh");
            }
            if let Some(last) = session_entries
                .iter()
                .rev()
                .find(|e| e.session_id.is_none())
            {
                if within_debounce(&last.delivered_at, now) {
                    return DeliveryDecision::no("retry_debounce");
                }
            }
            DeliveryDecision::yes("fresh")
        }
    }
}

fn within_debounce(delivered_at: &str, now: &str) -> bool {
    let Ok(then) = chrono::DateTime::parse_from_rfc3339(delivered_at) else {
        return false;
    };
    let Ok(now) = chrono::DateTime::parse_from_rfc3339(now) else {
        return false;
    };
    (now.timestamp_millis() - then.timestamp_millis()).abs() <= retry_debounce_ms()
}

fn ledger_path(project_dir: &Path) -> std::path::PathBuf {
    local_store::root(project_dir).join(local_store::DIGEST_DELIVERY_PATH)
}

/// Recover older scheduler records using the exact session's post-output
/// receipt. A manual resume or a different conversation is not evidence.
pub fn hook_output_since(project_dir: &Path, harness: &str, session: &str, attempt: &str) -> bool {
    let Ok(attempt) = chrono::DateTime::parse_from_rfc3339(attempt) else {
        return false;
    };
    let Some(ledger) = fs::read_to_string(ledger_path(project_dir))
        .ok()
        .and_then(|text| serde_json::from_str::<Ledger>(&text).ok())
        .filter(|ledger| ledger.schema_version == SCHEMA_VERSION)
    else {
        return false;
    };
    let harness = normalize_harness(harness);
    let runtime = runtime_scope();
    ledger.entries.iter().rev().any(|entry| {
        entry.runtime.as_ref() == Some(&runtime)
            && entry.harness == harness
            && entry.session_id.as_deref() == Some(session)
            && entry.channel == DeliveryChannel::Hook
            && chrono::DateTime::parse_from_rfc3339(&entry.delivered_at)
                .is_ok_and(|at| at.timestamp_millis() >= attempt.timestamp_millis())
    })
}

/// Read-only projection for health surfaces: latest `delivered_at` per
/// harness. Never migrates or writes — a store holding only legacy markers
/// simply reports no deliveries (unknown stays unknown).
pub fn last_delivery_by_harness(project_dir: &Path) -> std::collections::BTreeMap<String, String> {
    delivery_evidence(project_dir).0
}

/// Read-only delivery evidence for health surfaces (WS3 C1): the per-harness
/// projection plus a diagnosis when the ledger EXISTS but cannot be read or
/// parsed. Absent (no ledger file) is honest "no deliveries"; unreadable or
/// corrupt is diagnosed — never silently collapsed into absent. A ledger
/// with an unrecognized schema version is a legacy/future store: readable
/// but not evidence here, so it reports absent without a corruption claim.
pub fn delivery_evidence(
    project_dir: &Path,
) -> (std::collections::BTreeMap<String, String>, Option<String>) {
    delivery_evidence_matching(project_dir, |_| true)
}

/// A checkout can be shared between Windows, WSL and separate installations.
/// The opaque scope contains no stored host paths or user names.
pub(crate) fn runtime_scope() -> String {
    let dir = crate::config::config_dir().unwrap_or_default();
    let name = std::env::var("WSL_DISTRO_NAME").unwrap_or_default();
    let input = format!("{}|{name}|{}", std::env::consts::OS, dir.display());
    blake3::hash(input.as_bytes()).to_hex()[..24].to_string()
}

/// A desktop calling resume is a separate observation from a native hook.
/// Only match this installation and this precise conversation.
pub fn session_delivery(
    project: &Path,
    harness: &str,
    session: &str,
    channel: DeliveryChannel,
) -> Option<String> {
    let harness = normalize_harness(harness);
    let runtime = runtime_scope();
    delivery_evidence_matching(project, |entry| {
        entry.channel == channel
            && entry.runtime.as_ref() == Some(&runtime)
            && entry.session_id.as_deref() == Some(session)
    })
    .0
    .remove(&harness)
}

pub(crate) fn integration_delivery_evidence(
    project_dir: &Path,
) -> (std::collections::BTreeMap<String, String>, Option<String>) {
    let runtime = runtime_scope();
    delivery_evidence_matching(project_dir, |entry| {
        entry.runtime.as_ref() == Some(&runtime) && entry.channel == DeliveryChannel::Hook
    })
}

fn delivery_evidence_matching(
    project_dir: &Path,
    include: impl Fn(&LedgerEntry) -> bool,
) -> (std::collections::BTreeMap<String, String>, Option<String>) {
    let mut out: std::collections::BTreeMap<String, String> = Default::default();
    let path = ledger_path(project_dir);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return (out, None),
        Err(err) => return (out, Some(format!("{} unreadable: {err}", path.display()))),
    };
    let ledger = match serde_json::from_str::<Ledger>(&text) {
        Ok(ledger) => ledger,
        Err(err) => {
            return (
                out,
                Some(format!("{} is not parseable ({err})", path.display())),
            )
        }
    };
    if ledger.schema_version != SCHEMA_VERSION {
        return (out, None);
    }
    for entry in ledger.entries.iter().filter(|entry| include(entry)) {
        // Entries are append-ordered; the last write per harness wins.
        out.insert(entry.harness.clone(), entry.delivered_at.clone());
    }
    (out, None)
}

fn load_or_migrate(project_dir: &Path) -> Ledger {
    let path = ledger_path(project_dir);
    if let Ok(text) = fs::read_to_string(&path) {
        if let Ok(ledger) = serde_json::from_str::<Ledger>(&text) {
            if ledger.schema_version == SCHEMA_VERSION {
                return ledger;
            }
        }
    }
    let mut ledger = Ledger {
        schema_version: SCHEMA_VERSION.to_string(),
        entries: Vec::new(),
    };
    migrate_legacy(project_dir, &mut ledger);
    if !ledger.entries.is_empty() {
        let _ = write_ledger(project_dir, &ledger);
    }
    ledger
}

fn migrate_legacy(project_dir: &Path, ledger: &mut Ledger) {
    let root = local_store::root(project_dir);
    for (rel, channel) in [
        (
            local_store::LEGACY_HOOK_RESUME_MARKER,
            DeliveryChannel::Hook,
        ),
        (local_store::LEGACY_RESUME_MARKER, DeliveryChannel::Resume),
    ] {
        let path = root.join(rel);
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(marker) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let harness = marker
            .get("harness")
            .and_then(Value::as_str)
            .unwrap_or("unattributed");
        ledger.entries.push(LedgerEntry {
            runtime: None,
            harness: normalize_harness(harness),
            handoff_seq: marker
                .get("handoff_seq")
                .and_then(Value::as_i64)
                .unwrap_or(0),
            session_id: marker
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::to_string),
            content_fp: marker
                .get("content_fp")
                .and_then(Value::as_str)
                .unwrap_or("legacy")
                .to_string(),
            intent: DeliveryIntent::Session,
            channel,
            event: "migrated".into(),
            delivered_at: marker
                .get("delivered_at")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        });
    }
}

fn write_ledger(project_dir: &Path, ledger: &Ledger) -> std::io::Result<()> {
    let path = ledger_path(project_dir);
    let text = serde_json::to_string_pretty(ledger).unwrap_or_else(|_| "{}".into());
    crate::safe_io::atomic_replace(&path, format!("{text}\n").as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_store::init_skeleton;

    fn project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        init_skeleton(dir.path(), "p1", "demo", "default").unwrap();
        dir
    }

    #[test]
    fn session_ids_are_independent() {
        let dir = project();
        let fp = content_fingerprint(dir.path());
        mark_delivered(
            dir.path(),
            "cursor",
            DeliveryIntent::Session,
            DeliveryChannel::Hook,
            "session_start",
            &json!({"conversation_id": "a"}),
            &fp,
        );
        let again_a = should_deliver(
            dir.path(),
            "cursor",
            DeliveryIntent::Session,
            DeliveryChannel::Hook,
            &json!({"conversation_id": "a"}),
            &fp,
            false,
        );
        let chat_b = should_deliver(
            dir.path(),
            "cursor",
            DeliveryIntent::Session,
            DeliveryChannel::Hook,
            &json!({"conversation_id": "b"}),
            &fp,
            false,
        );
        assert!(!again_a.deliver);
        assert!(chat_b.deliver);
    }

    #[test]
    fn anonymous_retries_debounce_but_later_chat_redelivers() {
        let dir = project();
        let fp = content_fingerprint(dir.path());
        mark_delivered(
            dir.path(),
            "claude-code",
            DeliveryIntent::Session,
            DeliveryChannel::Hook,
            "session_start",
            &json!({}),
            &fp,
        );
        let retry = should_deliver(
            dir.path(),
            "claude",
            DeliveryIntent::Session,
            DeliveryChannel::Hook,
            &json!({}),
            &fp,
            false,
        );
        assert_eq!(retry.reason, "retry_debounce");
        assert!(!retry.deliver);

        let _lock = crate::fs_lock::FileLock::acquire(
            local_store::root(dir.path()).join("local/digest-delivery.v1.json.lock"),
        );
        let mut ledger = load_or_migrate(dir.path());
        ledger.entries[0].delivered_at = "2020-01-01T00:00:00Z".into();
        write_ledger(dir.path(), &ledger).unwrap();
        drop(_lock);

        let later = should_deliver(
            dir.path(),
            "claude-code",
            DeliveryIntent::Session,
            DeliveryChannel::Hook,
            &json!({}),
            &fp,
            false,
        );
        assert!(later.deliver, "{}", later.reason);
    }

    #[test]
    fn hook_then_resume_is_cross_channel_duplicate() {
        let dir = project();
        let fp = content_fingerprint(dir.path());
        mark_delivered(
            dir.path(),
            "codex",
            DeliveryIntent::Session,
            DeliveryChannel::Hook,
            "session_start",
            &json!({}),
            &fp,
        );
        let resume = should_deliver(
            dir.path(),
            "codex",
            DeliveryIntent::Session,
            DeliveryChannel::Resume,
            &json!({}),
            &fp,
            false,
        );
        assert!(!resume.deliver);
        assert_eq!(resume.reason, "duplicate");
    }

    #[test]
    fn hook_then_resume_after_debounce_delivers() {
        // The tradeoff, documented: a manual resume carries no session id,
        // so past the retry debounce an earlier hook delivery counts as a
        // different (possibly hook-less) session and the digest reprints.
        // A wasted reprint is cheap; a starved session is not.
        let dir = project();
        let fp = content_fingerprint(dir.path());
        mark_delivered(
            dir.path(),
            "codex",
            DeliveryIntent::Session,
            DeliveryChannel::Hook,
            "session_start",
            &json!({}),
            &fp,
        );
        edit_only_entry(&dir, |e| {
            e.delivered_at = aged_rfc3339(1);
        });
        let resume = should_deliver(
            dir.path(),
            "codex",
            DeliveryIntent::Session,
            DeliveryChannel::Resume,
            &json!({}),
            &fp,
            false,
        );
        assert!(resume.deliver, "{}", resume.reason);
    }

    /// Rewrite the single ledger entry in place (the project() fixture
    /// records exactly one delivery per test before this runs).
    fn edit_only_entry(dir: &tempfile::TempDir, f: impl FnOnce(&mut LedgerEntry)) {
        let _lock = crate::fs_lock::FileLock::acquire(
            local_store::root(dir.path()).join("local/digest-delivery.v1.json.lock"),
        );
        let mut ledger = load_or_migrate(dir.path());
        f(&mut ledger.entries[0]);
        write_ledger(dir.path(), &ledger).unwrap();
    }

    fn aged_rfc3339(age_minutes: i64) -> String {
        (chrono::Utc::now() - chrono::Duration::minutes(age_minutes)).to_rfc3339()
    }

    #[test]
    fn resume_fresh_duplicate_is_still_suppressed() {
        // Same-breath reprint guard: a matching entry inside the retry
        // debounce still collapses the duplicate.
        let dir = project();
        let fp = content_fingerprint(dir.path());
        mark_delivered(
            dir.path(),
            "kimi",
            DeliveryIntent::Session,
            DeliveryChannel::Resume,
            "resume",
            &json!({}),
            &fp,
        );
        let again = should_deliver(
            dir.path(),
            "kimi",
            DeliveryIntent::Session,
            DeliveryChannel::Resume,
            &json!({}),
            &fp,
            false,
        );
        assert!(!again.deliver);
        assert_eq!(again.reason, "duplicate");
    }

    #[test]
    fn resume_minutes_old_entry_is_a_new_session_and_delivers() {
        // Demo-take regression: back-to-back sessions start minutes apart,
        // and a manual resume carries no session id — an entry a few
        // minutes old belongs to a DIFFERENT session, never to a retry.
        let dir = project();
        let fp = content_fingerprint(dir.path());
        mark_delivered(
            dir.path(),
            "kimi",
            DeliveryIntent::Session,
            DeliveryChannel::Resume,
            "resume",
            &json!({}),
            &fp,
        );
        edit_only_entry(&dir, |e| {
            e.delivered_at = aged_rfc3339(2);
        });
        let next = should_deliver(
            dir.path(),
            "kimi",
            DeliveryIntent::Session,
            DeliveryChannel::Resume,
            &json!({}),
            &fp,
            false,
        );
        assert!(next.deliver, "{}", next.reason);
        assert_eq!(next.reason, "fresh");
    }

    #[test]
    fn resume_stale_entry_is_a_new_session_and_delivers() {
        // The reported regression: a matching entry older than the
        // staleness threshold belongs to an earlier session — deliver.
        let dir = project();
        let fp = content_fingerprint(dir.path());
        mark_delivered(
            dir.path(),
            "kimi",
            DeliveryIntent::Session,
            DeliveryChannel::Resume,
            "resume",
            &json!({}),
            &fp,
        );
        edit_only_entry(&dir, |e| {
            e.delivered_at = aged_rfc3339(SESSION_STALE_MINUTES + 5);
        });
        let next = should_deliver(
            dir.path(),
            "kimi",
            DeliveryIntent::Session,
            DeliveryChannel::Resume,
            &json!({}),
            &fp,
            false,
        );
        assert!(next.deliver, "{}", next.reason);
        assert_eq!(next.reason, "fresh");
    }

    #[test]
    fn resume_seq_change_delivers() {
        let dir = project();
        let fp = content_fingerprint(dir.path());
        mark_delivered(
            dir.path(),
            "kimi",
            DeliveryIntent::Session,
            DeliveryChannel::Resume,
            "resume",
            &json!({}),
            &fp,
        );
        // Recorded seq no longer matches the current handoff seq.
        edit_only_entry(&dir, |e| e.handoff_seq += 999);
        let next = should_deliver(
            dir.path(),
            "kimi",
            DeliveryIntent::Session,
            DeliveryChannel::Resume,
            &json!({}),
            &fp,
            false,
        );
        assert!(next.deliver, "{}", next.reason);
    }

    #[test]
    fn resume_content_fp_change_delivers() {
        let dir = project();
        mark_delivered(
            dir.path(),
            "kimi",
            DeliveryIntent::Session,
            DeliveryChannel::Resume,
            "resume",
            &json!({}),
            "fp-old",
        );
        let next = should_deliver(
            dir.path(),
            "kimi",
            DeliveryIntent::Session,
            DeliveryChannel::Resume,
            &json!({}),
            "fp-new",
            false,
        );
        assert!(next.deliver, "{}", next.reason);
    }

    #[test]
    fn resume_malformed_delivered_at_is_treated_as_stale() {
        let dir = project();
        let fp = content_fingerprint(dir.path());
        mark_delivered(
            dir.path(),
            "kimi",
            DeliveryIntent::Session,
            DeliveryChannel::Resume,
            "resume",
            &json!({}),
            &fp,
        );
        edit_only_entry(&dir, |e| e.delivered_at = "not-a-timestamp".into());
        let next = should_deliver(
            dir.path(),
            "kimi",
            DeliveryIntent::Session,
            DeliveryChannel::Resume,
            &json!({}),
            &fp,
            false,
        );
        assert!(next.deliver, "{}", next.reason);
    }

    #[test]
    fn hook_duplicate_suppression_has_no_staleness_rule() {
        // The Hook arm is unchanged: a session-id duplicate stays
        // suppressed even when the entry is older than the threshold
        // (its retry collapse is debounce-based, separate and correct).
        let dir = project();
        let fp = content_fingerprint(dir.path());
        mark_delivered(
            dir.path(),
            "cursor",
            DeliveryIntent::Session,
            DeliveryChannel::Hook,
            "session_start",
            &json!({"session_id": "s1"}),
            &fp,
        );
        edit_only_entry(&dir, |e| {
            e.delivered_at = aged_rfc3339(SESSION_STALE_MINUTES + 5);
        });
        let again = should_deliver(
            dir.path(),
            "cursor",
            DeliveryIntent::Session,
            DeliveryChannel::Hook,
            &json!({"session_id": "s1"}),
            &fp,
            false,
        );
        assert!(!again.deliver);
        assert_eq!(again.reason, "duplicate");
    }

    #[test]
    fn content_change_redelivers_same_session() {
        let dir = project();
        mark_delivered(
            dir.path(),
            "cursor",
            DeliveryIntent::Session,
            DeliveryChannel::Hook,
            "session_start",
            &json!({"session_id": "s1"}),
            "fp-old",
        );
        let next = should_deliver(
            dir.path(),
            "cursor",
            DeliveryIntent::Session,
            DeliveryChannel::Hook,
            &json!({"session_id": "s1"}),
            "fp-new",
            false,
        );
        assert!(next.deliver);
        assert_eq!(next.reason, "stale_content");
    }

    #[test]
    fn compact_is_never_suppressed() {
        let dir = project();
        let fp = content_fingerprint(dir.path());
        mark_delivered(
            dir.path(),
            "claude-code",
            DeliveryIntent::Session,
            DeliveryChannel::Hook,
            "session_start",
            &json!({}),
            &fp,
        );
        let compact = should_deliver(
            dir.path(),
            "claude-code",
            DeliveryIntent::Compact,
            DeliveryChannel::Hook,
            &json!({}),
            &fp,
            false,
        );
        assert!(compact.deliver);
    }

    #[test]
    fn legacy_markers_migrate() {
        let dir = project();
        let root = local_store::root(dir.path());
        // Same-breath timestamp: an older migrated marker now belongs to
        // an earlier session under the resume retry-debounce rule.
        let delivered_at = aged_rfc3339(0);
        fs::write(
            root.join(local_store::LEGACY_HOOK_RESUME_MARKER),
            format!(
                r#"{{"harness":"claude-code","handoff_seq":0,"content_fp":"legacy","delivered_at":"{delivered_at}"}}"#
            ),
        )
        .unwrap();
        let decision = should_deliver(
            dir.path(),
            "claude",
            DeliveryIntent::Session,
            DeliveryChannel::Resume,
            &json!({}),
            "legacy",
            false,
        );
        assert!(!decision.deliver);
        assert!(ledger_path(dir.path()).is_file());
    }

    #[test]
    fn session_id_reads_common_aliases() {
        assert_eq!(
            session_id_from_payload(&json!({"conversation_id": "c1"})).as_deref(),
            Some("c1")
        );
        assert_eq!(
            session_id_from_payload(&json!({"messageID": "m9"})).as_deref(),
            Some("m9")
        );
        assert_eq!(
            session_id_from_payload(&json!({"session": {"id": "nested"}})).as_deref(),
            Some("nested")
        );
    }
}

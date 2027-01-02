//! `stateroot hook <event> --harness <id>` — the single entry point every
//! harness lifecycle hook calls.
//!
//! Rules of engagement (plan P1.2): hooks must NEVER break the harness —
//! unknown harness/event exits 0 silently. Capture/checkpoint still no-op
//! outside a `.stateroot/` project. Resume still injects **identity**
//! (persona + USER.md) with no project — working identity is global.
//! Event normalization uses the registry's per-harness vocabulary; behavior
//! per event kind:
//!
//! - resume (`session_start`, plus `user_prompt_submit` when the harness
//!   policy says so): print the hook digest (persona + USER.md + work body).
//!   Outside a project, print identity only. First-prompt fallback injects
//!   when session-start stdout was discarded or never marked delivered.
//!   Output shape follows the harness's injection channel.
//! - capture (`post_tool_use`, `notification`, `subagent_*`, `pre_tool_use`):
//!   durably append one observation to the session's immutable segment under
//!   `.stateroot/spool/segments/` (locked append + sync before ack; dedup by
//!   verified native event identity; full body + raw payload retained unless
//!   an explicitly declared file-tool capture exclusion keeps them local).
//! - checkpoint (`tool_failure`, `pre_compact`, `post_compaction`, `stop`,
//!   `session_end`): checkpoint from the observation tail into the local
//!   episodic log. `stop`/`session_end` enqueue snapshot and ingest work, with
//!   transcript handoff finalization at session end. The detached
//!   `_drain-finalize` worker also handles post-ingest segment sealing. Stop
//!   never scans or seals segments synchronously — stop latency stays
//!   bounded on long segments. Evidence is never rotated, cleared, or
//!   truncated.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use stateroot_core::digest_delivery::{self, DeliveryChannel, DeliveryIntent};
use stateroot_core::harness_install::registry::{
    self, event_kind, normalize_event, quirk_any, EventKind, Injection,
};
use stateroot_core::local_store;
use stateroot_core::local_store::now_rfc3339;

use super::{note, truncate, Ctx};

/// Observations included in a checkpoint note.
const CHECKPOINT_TAIL: usize = 10;

/// Walk up from `start` looking for `.stateroot/manifest.json`.
fn find_project_root(start: &Path) -> Option<PathBuf> {
    local_store::find_project_root(start)
}

/// The agent's working directory from a hook payload, when the harness sends
/// one: `cwd` / `project_dir` / `workspace_dir` string fields, or the first
/// `workspace_roots` entry (cursor's shape), or Antigravity's `workspacePaths`
/// array. Translates Windows ↔ WSL forms so a payload from the other OS still
/// attaches. Returns None on anything odd.
pub(super) fn payload_project_dir(payload: &Value) -> Option<PathBuf> {
    for key in ["cwd", "project_dir", "projectDir", "workspace_dir"] {
        if let Some(dir) = payload.get(key).and_then(|v| v.as_str()) {
            if let Some(path) = stateroot_core::path_identity::resolve_existing_dir(Path::new(dir))
            {
                return Some(path);
            }
        }
    }
    if let Some(dir) = payload
        .get("workspace_roots")
        .and_then(|v| v.as_array())
        .and_then(|roots| roots.first())
        .and_then(|v| v.as_str())
        .map(Path::new)
        .and_then(stateroot_core::path_identity::resolve_existing_dir)
    {
        return Some(dir);
    }
    payload_workspace_paths(payload)
}

/// Antigravity payloads carry `workspacePaths`: every mounted workspace, any
/// of which may hold the project. Prefer the entry that resolves inside an
/// initialized project; fall back to the first existing directory so capture
/// still attaches to a real cwd outside any project.
fn payload_workspace_paths(payload: &Value) -> Option<PathBuf> {
    let dirs: Vec<PathBuf> = payload
        .get("workspacePaths")
        .and_then(|v| v.as_array())
        .map(|roots| {
            roots
                .iter()
                .filter_map(|v| v.as_str())
                .filter_map(|dir| {
                    stateroot_core::path_identity::resolve_existing_dir(Path::new(dir))
                })
                .collect()
        })
        .unwrap_or_default();
    dirs.iter()
        .find(|dir| find_project_root(dir).is_some())
        .or_else(|| dirs.first())
        .cloned()
}

/// Antigravity's PreInvocation fires before every model call and carries
/// `invocationNum` (0-indexed). Past the first invocation the event is
/// classified mid-turn — the host's model counter, not a session boundary.
/// SessionStart payloads carry no `invocationNum`, and legacy
/// SessionStart-less hosts open with `invocationNum: 0`: both are treated as
/// session starts. A non-numeric or negative value degrades to "treat as a
/// start" rather than dropping a genuine boundary. The classification only
/// feeds the state-based delivery gate in `run` — the counter itself never
/// suppresses delivery (StateRoot may first observe a conversation at any
/// invocation number).
fn preinvocation_mid_turn(payload: &Value) -> bool {
    payload
        .get("invocationNum")
        .and_then(Value::as_i64)
        .is_some_and(|n| n > 0)
}

/// Read-only preflight for a mid-turn PreInvocation (`invocationNum` > 0).
/// True only when this conversation is already settled: the persona-injection
/// scheduler recorded a completed first FULL with unchanged identity and no
/// armed compaction, so it could only decide Nothing. Anything else — a
/// conversation StateRoot never observed (late attach, resumed conversation),
/// changed identity, a pending compaction — returns false and falls through
/// to normal session-start handling, which delivers once and re-settles.
fn antigravity_mid_turn_settled(
    ctx: &Ctx,
    quirk: &registry::HarnessQuirk,
    project_dir: Option<&Path>,
    payload: &Value,
) -> bool {
    let home =
        stateroot_core::harness_install::home_dir().unwrap_or_else(|_| ctx.config_dir.clone());
    let identity = hook_identity_prefix(&ctx.config_dir, &home, project_dir, quirk.id);
    let hash = stateroot_core::persona_injection::content_hash(&identity);
    let key = format!(
        "{}:{}",
        quirk.id,
        stateroot_core::persona_injection::session_key(project_dir.unwrap_or(&ctx.cwd), payload)
    );
    let Some(state) = stateroot_core::persona_injection::load_state(&home, &key) else {
        return false;
    };
    !state.last_full_ts.is_empty()
        && !state.pending_compaction
        && (hash.is_empty() || hash == state.content_hash)
}

/// kimi-code IDE sessions report the extension host's cwd in hook payloads
/// (kimi_code_vscode), so project resolution from the payload lands nowhere.
/// The harness's session index maps sessionId → workDir — resolve the true
/// project from it. Terminal kimi sessions already send the project cwd.
fn kimi_session_project(quirk: &registry::HarnessQuirk, payload: &Value) -> Option<PathBuf> {
    if quirk.id != "kimi" && quirk.id != "kimi-code" {
        return None;
    }
    let home = stateroot_core::harness_install::home_dir().ok()?;
    let dir = stateroot_core::session_identity::kimi_session_workdir(&home, payload)?;
    find_project_root(&dir)
}

/// Hermes hook payloads carry the hermes PROCESS cwd (`Path.cwd()` of the
/// CLI or gateway — for a gateway that is its launch dir, not the agent's
/// project; `agent/shell_hooks.py` `_serialize_payload`). The configured
/// working directory rides the inherited `TERMINAL_CWD` env instead (the
/// gateway sets it; CLI/cron fall back to launch cwd — `agent/runtime_cwd.py`),
/// so for hermes it resolves BEFORE the payload cwd.
fn hermes_terminal_project(quirk: &registry::HarnessQuirk) -> Option<PathBuf> {
    if quirk.id != "hermes" {
        return None;
    }
    let raw = std::env::var_os("TERMINAL_CWD")?;
    if raw.to_str().map(str::trim).unwrap_or_default().is_empty() {
        return None;
    }
    let dir = stateroot_core::path_identity::resolve_existing_dir(Path::new(&raw))?;
    find_project_root(&dir)
}

/// A hermes `delegate_task` child is its own agent with its own session
/// (`tools/delegate_tool.py`: `platform="subagent"`, `parent_session_id`
/// stamped). The current serializer consumes `parent_session_id` into the
/// `session_id` fallback (so `platform` is the reliable marker); the docs
/// also list it as a payload field, so both placements count. A child must
/// never consume its parent's identity digest or finalize its parent's
/// session — its own evidence stays captured under its own native session id.
fn hermes_delegated_child(quirk: &registry::HarnessQuirk, payload: &Value) -> bool {
    if quirk.id != "hermes" {
        return false;
    }
    let non_empty_str = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string()
    };
    let extra = payload.get("extra");
    if non_empty_str(extra.and_then(|e| e.get("platform"))) == "subagent" {
        return true;
    }
    !non_empty_str(payload.get("parent_session_id")).is_empty()
        || !non_empty_str(extra.and_then(|e| e.get("parent_session_id"))).is_empty()
}

/// Part types hermes itself drops when it flattens message content
/// (`agent/message_content.py`); text is read from these keys, in order.
const HERMES_NON_TEXT_PART_TYPES: [&str; 5] =
    ["image", "image_url", "input_image", "audio", "input_audio"];
const HERMES_TEXT_PART_KEYS: [&str; 5] = [
    "text",
    "content",
    "input_text",
    "output_text",
    "summary_text",
];

/// The visible text of a hermes `user_message`, flattened the way hermes
/// flattens message content: a string as-is, a list of content parts joined
/// by line with image/audio parts dropped. Empty means a non-text turn.
fn hermes_prompt_text(message: &Value) -> Option<String> {
    let text = match message {
        Value::Array(parts) => parts
            .iter()
            .filter_map(hermes_part_text)
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        other => hermes_part_text(other)?.to_owned(),
    };
    (!text.trim().is_empty()).then_some(text)
}

fn hermes_part_text(part: &Value) -> Option<&str> {
    match part {
        Value::String(text) => Some(text),
        Value::Object(fields) => {
            let kind = fields
                .get("type")
                .and_then(Value::as_str)
                .map(|kind| kind.trim().to_ascii_lowercase());
            if kind.is_some_and(|kind| HERMES_NON_TEXT_PART_TYPES.contains(&kind.as_str())) {
                return None;
            }
            HERMES_TEXT_PART_KEYS
                .iter()
                .find_map(|key| fields.get(*key).and_then(Value::as_str))
        }
        _ => None,
    }
}

/// The turn-outcome suffix for a hermes on_session_end checkpoint note:
/// `failed`/`interrupted`/`turn_exit_reason` ride `extra`
/// (`agent/turn_finalizer.py`). Some only when the turn did not complete
/// cleanly — clean turns add no noise.
fn hermes_turn_outcome(quirk: &registry::HarnessQuirk, payload: &Value) -> Option<String> {
    if quirk.id != "hermes" {
        return None;
    }
    let extra = payload.get("extra").and_then(Value::as_object)?;
    let flag = |key: &str| extra.get(key).and_then(Value::as_bool).unwrap_or(false);
    let failed = flag("failed");
    let interrupted = flag("interrupted");
    let reason = extra
        .get("turn_exit_reason")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if !failed && !interrupted && reason.is_empty() {
        return None;
    }
    Some(format!(
        "outcome: failed={failed} interrupted={interrupted} reason={}",
        if reason.is_empty() { "n/a" } else { &reason }
    ))
}

/// Shape a hermes native payload before any consumer sees it. `pre_llm_call`
/// carries the turn's prompt in `extra.user_message` (string or content
/// parts) next to `extra.conversation_history` — the WHOLE conversation so
/// far. Keep the flattened prompt plus bounded routing/identity fields and
/// drop the history: capture must never spool an entire conversation per
/// turn. Other hermes payloads are bounded by contract (tool args/result,
/// outcome flags, child summaries) and pass through untouched.
fn shape_hermes_payload(canonical: &str, payload: &mut Value) {
    if canonical != "user_prompt_submit" || !payload.is_object() {
        return;
    }
    let mut shaped = serde_json::Map::new();
    for key in [
        "hook_event_name",
        "cwd",
        "session_id",
        "profile",
        "parent_session_id",
    ] {
        if let Some(value) = payload.get(key) {
            if !value.is_null() {
                shaped.insert(key.to_string(), value.clone());
            }
        }
    }
    if let Some(extra) = payload.get("extra").and_then(Value::as_object) {
        if let Some(prompt) = extra.get("user_message").and_then(hermes_prompt_text) {
            shaped.insert("prompt".to_string(), prompt.into());
        }
        let mut kept = serde_json::Map::new();
        for key in [
            "model",
            "platform",
            "is_first_turn",
            "turn_id",
            "task_id",
            "parent_session_id",
            "sender_id",
        ] {
            if let Some(value) = extra.get(key) {
                if !value.is_null() {
                    kept.insert(key.to_string(), value.clone());
                }
            }
        }
        if !kept.is_empty() {
            shaped.insert("extra".to_string(), Value::Object(kept));
        }
    }
    *payload = Value::Object(shaped);
}

/// Lenient stdin payload parse (tolerates empty or non-JSON input). A failed
/// stdin read is surfaced as `_transport_error` so capture never acknowledges
/// complete evidence it never received.
fn read_payload() -> Value {
    use std::io::Read;
    let mut text = String::new();
    if std::io::stdin().read_to_string(&mut text).is_err() {
        return json!({"_transport_error": "stdin read failed"});
    }
    let text = text.trim();
    if text.is_empty() {
        return json!({});
    }
    serde_json::from_str(text).unwrap_or_else(|_| json!({"_raw": text}))
}

/// Debug capture: STATEROOT_HOOK_DEBUG=1 — or the marker file
/// /tmp/stateroot-hook-debug.on, because IDE/ACP-spawned hook processes
/// inherit no shell env — appends every hook payload to
/// /tmp/stateroot-hook-payloads.jsonl (payload-shape forensics).
fn debug_dump_payload(event: &str, harness: &str, emitter: &str, cwd: &Path, payload: &Value) {
    let armed = std::env::var_os("STATEROOT_HOOK_DEBUG").is_some()
        || Path::new("/tmp/stateroot-hook-debug.on").exists();
    if !armed {
        return;
    }
    let line = serde_json::json!({
        "event": event,
        "harness": harness,
        "emitter": emitter,
        "cwd": cwd.display().to_string(),
        "env": {
            "HOME": std::env::var_os("HOME").is_some(),
            "USERPROFILE": std::env::var_os("USERPROFILE").is_some(),
            "STATEROOT_HOME": std::env::var_os("STATEROOT_HOME").is_some(),
            "STATEROOT_TEST_HOME": std::env::var_os("STATEROOT_TEST_HOME").is_some(),
        },
        "payload": payload,
    });
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("/tmp/stateroot-hook-payloads.jsonl")
    {
        use std::io::Write as _;
        let _ = writeln!(f, "{line}");
    }
}

/// Run the hook. Always exits 0 on harness-facing paths.
pub async fn run(ctx: &Ctx, event: &str, harness: &str) -> anyhow::Result<u8> {
    let Some(configured) = quirk_any(harness) else {
        return Ok(0);
    };

    run_payload(ctx, event, harness, configured, read_payload()).await
}

pub(super) async fn run_payload(
    ctx: &Ctx,
    event: &str,
    harness: &str,
    configured: &registry::HarnessQuirk,
    mut payload: Value,
) -> anyhow::Result<u8> {
    let configured = if matches!(configured.id, "codebuddy" | "workbuddy") {
        let owner = super::desktop::buddy_hook(configured.id, event, &mut payload);
        if !ctx.config.integrates(owner) {
            return Ok(0);
        }
        quirk_any(owner).expect("built-in Buddy adapter")
    } else if configured.id == "codex"
        && (registry::codex_work() || payload["originator"] == "codex_work_desktop")
    {
        if super::peer::observed_session(configured.id, &payload).is_none()
            && payload.get("agent_id").is_none()
            && payload.get("parent_session_id").is_none()
        {
            if let Some(id) = super::desktop::work_thread() {
                payload["session_id"] = json!(id);
            }
        }
        quirk_any("chatgpt-work").expect("Work adapter")
    } else {
        configured
    };
    let imported_event = (configured.id == "claude-code")
        .then(|| registry::cursor_hook_event(&payload))
        .flatten();
    if configured.id == "claude-code" && matches!(event, "claude_peer" | "claude_peer_wait") {
        if imported_event.is_some() {
            return Ok(0);
        }
        return super::peer_claude::hook(&payload, event == "claude_peer_wait").await;
    }
    let quirk = if imported_event.is_some() {
        quirk_any("cursor").expect("built-in Cursor adapter")
    } else {
        configured
    };
    debug_dump_payload(event, harness, quirk.id, &ctx.cwd, &payload);
    let actual_event = imported_event.unwrap_or(event);
    let Some(canonical) =
        normalize_event(quirk, actual_event).or_else(|| normalize_event(configured, actual_event))
    else {
        return Ok(0);
    };

    // hermes: bound the native payload before any consumer sees it —
    // pre_llm_call carries the whole conversation in extra.conversation_history;
    // only the flattened prompt and bounded routing fields survive.
    if quirk.id == "hermes" {
        shape_hermes_payload(canonical, &mut payload);
    }
    let delegated_child = hermes_delegated_child(quirk, &payload);
    // Antigravity lifecycle routing (native contract: PreInvocation fires
    // before EVERY model invocation, SessionStart fires once per
    // conversation; both register as `session_start` for legacy hosts):
    // - A PreInvocation payload carries `invocationNum`; anything past the
    //   first invocation is mid-turn, never a session boundary. The counter
    //   is the host's model counter, not StateRoot's delivery state, so it
    //   never suppresses delivery on its own: the state-based gate after
    //   project resolution stays silent only for a conversation whose
    //   identity was already delivered unchanged, while a first-seen
    //   conversation (late attach, resumed) or a changed/pending identity
    //   still delivers once. Ordinary repeats for a delivered conversation
    //   never re-accept a handoff (the scheduler and the delivery ledger
    //   dedupe per project+session).
    // - PostToolUse carries an `error` string (empty on success): failures
    //   route to the checkpoint lane for an immediate failure checkpoint, and
    //   the checkpoint arm first captures the full payload durably (the
    //   checkpoint alone would only label the failure over the prior tail).
    let canonical = if quirk.id == "antigravity"
        && canonical == "post_tool_use"
        && payload
            .get("error")
            .and_then(Value::as_str)
            .is_some_and(|error| !error.trim().is_empty())
    {
        "tool_failure"
    } else {
        canonical
    };

    // Bind delegation receipts only from an actual native tool-result
    // session. The context re-anchor below can derive IDs for anonymous
    // events, which cannot address a specific conversation.
    let launch_origin = if !delegated_child && matches!(canonical, "post_tool_use" | "tool_failure")
    {
        super::peer::observed_session(quirk.id, &payload).and_then(|session| {
            let receipts = super::delegate::notifications::launch_receipts(&payload);
            (!receipts.is_empty()).then(|| (session.to_owned(), receipts))
        })
    } else {
        None
    };

    // Harnesses whose hook payloads carry no conversation id (IDE/ACP
    // adapters) get a StateRoot-managed session id, rotated per real
    // conversation — every downstream consumer sees a true per-session id.
    if let Ok(home) = stateroot_core::harness_install::home_dir() {
        stateroot_core::session_identity::tag_payload(
            &home,
            quirk.id,
            canonical,
            &ctx.cwd,
            &mut payload,
        );
    }

    // Project resolution: the event payload's cwd/workspace first (gateway
    // daemons and IDEs run hooks with THEIR cwd, not the agent's project —
    // the openclaw gateway bug), then walk-up from our process cwd, then the
    // registry. hermes is the reverse case: its payload cwd IS the process
    // cwd (a gateway's launch dir), so the inherited TERMINAL_CWD env — the
    // harness's configured working directory — resolves first.
    let payload_root = payload_project_dir(&payload).and_then(|d| find_project_root(&d));
    let kimi_root = || kimi_session_project(quirk, &payload);
    let project_dir = hermes_terminal_project(quirk).or_else(|| {
        payload_root.or_else(|| {
            kimi_root().or_else(|| {
                find_project_root(&ctx.cwd).or_else(|| {
                    ctx.current_project()
                        .ok()
                        .flatten()
                        .and_then(|_| ctx.cwd.canonicalize().ok())
                        .filter(|cwd| local_store::is_stateroot_dir(cwd))
                })
            })
        })
    });
    let Some(kind) = event_kind(canonical) else {
        return Ok(0);
    };
    if let (Some(root), Some((session, receipts))) = (&project_dir, launch_origin) {
        if peer_project_matches(quirk, root, &payload) {
            for receipt in receipts {
                match super::delegate::notifications::bind_launch(root, quirk.id, &session, receipt)
                {
                    Ok(Some((mailbox, message))) => {
                        super::peer::wake_receipt(&mailbox, &message, true).await;
                    }
                    Ok(None) => {}
                    Err(error) => {
                        tracing::debug!("delegation parent could not be bound: {error:#}")
                    }
                }
            }
        }
    }
    #[cfg(target_os = "linux")]
    if matches!(quirk.id, "kimi" | "kimi-code") && canonical == "session_start" {
        if let Some(root) = project_dir.as_deref() {
            if let Err(error) =
                super::peer_kimi_web::observe_profile(root, quirk.id, &payload).await
            {
                tracing::debug!("Kimi Web peer profile unavailable: {error}");
            }
        }
    }

    // Antigravity mid-turn PreInvocation: silent only when this conversation
    // already settled (first FULL delivered, identity unchanged, no armed
    // compaction). A conversation StateRoot first observes past invocation 0
    // — install/attach mid-conversation, or a resumed conversation the
    // ledger never saw — falls through and receives its one first delivery.
    if quirk.id == "antigravity"
        && canonical == "session_start"
        && preinvocation_mid_turn(&payload)
        && antigravity_mid_turn_settled(ctx, quirk, project_dir.as_deref(), &payload)
    {
        if let Some(project) = &project_dir {
            HookContext::default()
                .emit(ctx, quirk, canonical, project, &payload)
                .await;
        }
        return Ok(0);
    }

    match kind {
        EventKind::Resume => match project_dir.as_ref() {
            Some(project_dir) => {
                // A hermes delegated child never consumes the parent's
                // identity digest or its session-boundary federation work.
                if delegated_child {
                    return Ok(0);
                }
                if let Err(err) = super::active_harness::record(project_dir, quirk.id) {
                    note!("warning: could not record active harness: {err}");
                }
                resume_output(ctx, quirk, canonical, project_dir, &payload).await
            }
            None if delegated_child => Ok(0),
            None => resume_identity_only(ctx, quirk, canonical, &payload),
        },
        EventKind::Capture => match project_dir.as_ref() {
            Some(project_dir) => {
                if let Err(err) = super::active_harness::record(project_dir, quirk.id) {
                    note!("warning: could not record active harness: {err}");
                }
                let code = capture_observation(quirk, canonical, project_dir, &payload)?;
                let prompt_injects = canonical == "user_prompt_submit"
                    && quirk.delivery().prompt_submit_injects
                    && !delegated_child;
                let post_tool_reanchors = canonical == "post_tool_use"
                    && post_tool_reanchor_harness(quirk.id)
                    && post_tool_needs_identity(ctx, quirk, project_dir, &payload);
                if prompt_injects || post_tool_reanchors {
                    resume_output(ctx, quirk, canonical, project_dir, &payload).await?;
                } else if !delegated_child && peer_event_delivers(quirk, canonical) {
                    HookContext::default()
                        .emit(ctx, quirk, canonical, project_dir, &payload)
                        .await;
                }
                Ok(code)
            }
            None if canonical == "user_prompt_submit"
                && quirk.delivery().prompt_submit_injects
                && !delegated_child =>
            {
                resume_identity_only(ctx, quirk, canonical, &payload)
            }
            None => Ok(0),
        },
        EventKind::Checkpoint => match project_dir.as_ref() {
            Some(project_dir) => {
                // A hermes delegated child's session_finalize is not the
                // parent's session teardown — retain the child's captured
                // evidence and drop the boundary semantics entirely.
                if delegated_child && canonical == "session_end" {
                    return Ok(0);
                }
                // A tool failure is only evidence if its payload lands: the
                // checkpoint lane alone retains a label over the prior tail.
                // Persist tool results reported on the failure-only channel
                // before the checkpoint. These adapters send no success-path
                // capture event for the same failure.
                if canonical == "tool_failure"
                    && matches!(configured.id, "antigravity" | "claude-code" | "opencode")
                {
                    capture_observation(quirk, canonical, project_dir, &payload)?;
                }
                let code =
                    checkpoint_from_spool(ctx, quirk, canonical, project_dir, &payload).await?;
                if code == 0 && quirk.id == "cursor" && canonical == "stop" {
                    cursor_peer_followup(quirk, project_dir, &payload);
                }
                // Plan federation: session boundaries pull the firing
                // harness's native plans into the store (interval-gated).
                if let Ok(home) = stateroot_core::harness_install::home_dir() {
                    if let Some(report) = stateroot_core::plan_federation::maybe_auto(
                        &home,
                        project_dir,
                        quirk.id,
                        15,
                    ) {
                        for line in &report.ingested {
                            hook_note(quirk, &format!("plan sync: ingested {line}"));
                        }
                        for line in &report.updated {
                            hook_note(quirk, &format!("plan sync: updated {line}"));
                        }
                        for line in &report.closure_obligations {
                            hook_note(quirk, &format!("plan sync: closure-obligation {line}"));
                        }
                        for line in &report.notes {
                            hook_note(quirk, &format!("plan sync: {line}"));
                        }
                    }
                }
                // Compact boundaries ARM a FULL identity injection for the
                // next deliverable event — but only where the harness has
                // no working compact channel of its own. kimi discards
                // compact-boundary stdout outright (arm + deliver later);
                // `compact_injection` harnesses (claude) already re-inject
                // identity with the bounded digest below, so arming would
                // only buy a redundant FULL on the next prompt.
                if matches!(canonical, "pre_compact" | "post_compaction")
                    && quirk.injection != Injection::None
                    && !quirk.compact_injection
                {
                    let home = stateroot_core::harness_install::home_dir()
                        .unwrap_or_else(|_| ctx.config_dir.clone());
                    let identity =
                        hook_identity_prefix(&ctx.config_dir, &home, Some(project_dir), quirk.id);
                    let key = format!(
                        "{}:{}",
                        quirk.id,
                        stateroot_core::persona_injection::session_key(project_dir, &payload)
                    );
                    // Compact boundaries never print: the core operation
                    // records the armed flag and resolves Nothing here — the
                    // next deliverable event carries the re-anchoring FULL.
                    // (The old orchestration carried a print branch that was
                    // unreachable: compaction events never resolve to a
                    // delivery by contract.)
                    let _ = stateroot_core::persona_injection::resolve_injection(
                        &home,
                        &key,
                        canonical,
                        &identity,
                        hook_now(),
                        true,
                        false,
                    );
                }
                Ok(code)
            }
            None => Ok(0),
        },
    }
}

// ---------------------------------------------------------------------
// resume
// ---------------------------------------------------------------------

/// Build the identity prefix (full persona + full USER.md). Never budgeted.
fn hook_identity_prefix(
    config_dir: &Path,
    home: &Path,
    project_dir: Option<&Path>,
    harness_id: &str,
) -> String {
    let mut out = String::new();
    out.push_str(super::persona::IDENTITY_ACTIVATION);
    out.push_str("\n\n");
    if let Some(persona) =
        super::persona::resolve_in_project(config_dir, project_dir, Some(harness_id))
    {
        out.push_str(persona.trim());
        out.push_str("\n\n");
    }
    if let Some(text) = stateroot_core::user_profile::read(home) {
        out.push_str("(apex user/USER.md)\n");
        out.push_str(text.trim());
        out.push('\n');
    }
    out
}

/// Persona + USER.md for harnesses that fired a resume hook outside any
/// initialized project. No handoff, wiki, learnings seed, or protocol.
fn identity_only_digest(config_dir: &Path, harness_id: &str) -> Option<String> {
    let home = stateroot_core::harness_install::home_dir().ok();
    let home_ref = home.as_deref().unwrap_or(config_dir);
    let digest = hook_identity_prefix(config_dir, home_ref, None, harness_id);
    let digest = digest.trim();
    if digest.is_empty() || digest == super::persona::IDENTITY_ACTIVATION {
        return None;
    }
    Some(digest.to_string())
}

fn resume_identity_only(
    ctx: &Ctx,
    quirk: &registry::HarnessQuirk,
    canonical: &str,
    payload: &Value,
) -> anyhow::Result<u8> {
    let Some(digest) = identity_only_digest(&ctx.config_dir, quirk.id) else {
        return Ok(0);
    };
    if !identity_event_prints(quirk, canonical) {
        return Ok(0);
    }
    let home =
        stateroot_core::harness_install::home_dir().unwrap_or_else(|_| ctx.config_dir.clone());
    let key = format!(
        "{}:{}",
        quirk.id,
        stateroot_core::persona_injection::session_key(&ctx.cwd, payload)
    );
    let mark = match canonical {
        "session_start" => identity_event_marks(quirk, canonical),
        _ => true,
    };
    let deliverable = identity_event_marks(quirk, canonical);
    // The identity-only digest IS the whole content outside a project — no
    // project context exists to build; the scheduler decides full block,
    // compressed pointer, or silence.
    let text = match stateroot_core::persona_injection::resolve_injection(
        &home,
        &key,
        canonical,
        &digest,
        hook_now(),
        mark,
        deliverable,
    ) {
        stateroot_core::persona_injection::InjectionResolution::Full => digest,
        stateroot_core::persona_injection::InjectionResolution::Compressed(pointer) => pointer,
        stateroot_core::persona_injection::InjectionResolution::Nothing => return Ok(0),
    };
    match quirk.injection {
        Injection::None => Ok(0),
        Injection::StdoutJson
        | Injection::PortableJson
        | Injection::CursorJson
        | Injection::ContextJson
        | Injection::AntigravityJson
        | Injection::StdoutText
        | Injection::McpPull
        | Injection::UserPromptSubmit => {
            print_hook_injection(quirk, canonical, &text);
            Ok(0)
        }
    }
}

fn identity_event_prints(quirk: &registry::HarnessQuirk, canonical: &str) -> bool {
    if quirk.injection == Injection::PortableJson {
        return matches!(canonical, "session_start" | "user_prompt_submit");
    }
    let policy = quirk.delivery();
    match canonical {
        "session_start" => policy.session_start_prints,
        "user_prompt_submit" => policy.prompt_submit_injects,
        // Cursor and Command Code cannot inject on their prompt/compaction
        // events (Cursor: beforeSubmitPrompt/preCompact; Command Code: no
        // such events at all). Both DO honor `additionalContext` on the
        // post-tool result, making the first tool after compaction the only
        // native re-anchor.
        "post_tool_use" => post_tool_reanchor_harness(quirk.id),
        _ => false,
    }
}

/// Harnesses whose only post-compaction identity channel is the post-tool
/// result (`additionalContext` / `additional_context`).
fn post_tool_reanchor_harness(id: &str) -> bool {
    matches!(id, "cursor" | "commandcode")
}

/// Cheap preflight for the high-frequency postToolUse event. Building a
/// complete digest on every tool would be wasteful; read only the tiny
/// per-session scheduler record unless a FULL can actually be due.
fn post_tool_needs_identity(
    ctx: &Ctx,
    quirk: &registry::HarnessQuirk,
    project_dir: &Path,
    payload: &Value,
) -> bool {
    let home =
        stateroot_core::harness_install::home_dir().unwrap_or_else(|_| ctx.config_dir.clone());
    let identity = hook_identity_prefix(&ctx.config_dir, &home, Some(project_dir), quirk.id);
    let hash = stateroot_core::persona_injection::content_hash(&identity);
    let key = format!(
        "{}:{}",
        quirk.id,
        stateroot_core::persona_injection::session_key(project_dir, payload)
    );
    // Command Code has no PreCompact hook; its transcript records the
    // compaction entry itself, so arm the re-anchor from that evidence.
    if quirk.id == "commandcode" {
        arm_commandcode_compaction(&home, &key, &identity, payload);
    }
    match stateroot_core::persona_injection::load_state(&home, &key) {
        None => true,
        Some(state) => {
            state.pending_compaction
                || (!hash.is_empty() && hash != state.content_hash)
                || !state.started
                || missed_hook_output(project_dir, quirk.id, payload, &state)
        }
    }
}

fn missed_hook_output(
    project_dir: &Path,
    harness: &str,
    payload: &Value,
    state: &stateroot_core::persona_injection::InjectionState,
) -> bool {
    state.started
        && !state.output_confirmed
        && digest_delivery::session_id_from_payload(payload).is_some_and(|session| {
            !digest_delivery::hook_output_since(project_dir, harness, &session, &state.last_full_ts)
        })
}

/// Command Code transcript entries carry compaction as
/// `{"type":"compaction","timestamp":…,"summary":…}`. A compaction newer than
/// the last delivered FULL means the persona was rewritten out of context:
/// arm `pending_compaction` through the canonical compaction path so the next
/// deliverable event carries a FULL. Best-effort; hooks never fail on IO.
fn arm_commandcode_compaction(home: &Path, key: &str, identity: &str, payload: &Value) {
    let Some(state) = stateroot_core::persona_injection::load_state(home, key) else {
        return; // no state yet → the next event delivers a FULL anyway
    };
    let Some(compacted_at) = latest_compaction_timestamp(payload) else {
        return;
    };
    let delivered_at = chrono::DateTime::parse_from_rfc3339(&state.last_full_ts)
        .ok()
        .map(|t| t.with_timezone(&chrono::Utc));
    let compacted_at = chrono::DateTime::parse_from_rfc3339(&compacted_at)
        .ok()
        .map(|t| t.with_timezone(&chrono::Utc));
    let (Some(compacted_at), Some(delivered_at)) = (compacted_at, delivered_at) else {
        return;
    };
    if compacted_at <= delivered_at || state.pending_compaction {
        return;
    }
    let _ = stateroot_core::persona_injection::resolve_injection(
        home,
        key,
        "post_compaction",
        identity,
        hook_now(),
        false,
        false,
    );
}

/// Tail-window scan of the hook payload's `transcript_path` for the newest
/// `type:"compaction"` entry. The entry is appended just before the post-tool
/// event that follows it, so the tail covers the case with a bounded read.
fn latest_compaction_timestamp(payload: &Value) -> Option<String> {
    const TAIL_BYTES: u64 = 128 * 1024;
    use std::io::{Read, Seek, SeekFrom};
    let path = payload.get("transcript_path").and_then(|v| v.as_str())?;
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES)))
        .ok()?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let mut newest: Option<String> = None;
    for line in text.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue; // a partial first line, or a non-JSON record
        };
        if entry.get("type").and_then(|v| v.as_str()) != Some("compaction") {
            continue;
        }
        if let Some(ts) = entry.get("timestamp").and_then(|v| v.as_str()) {
            newest = Some(match newest {
                Some(prev) if prev.as_str() >= ts => prev,
                _ => ts.to_string(),
            });
        }
    }
    newest
}

/// DECISION (persona scheduling only — no project context is built here):
/// what this event carries, if anything. Silent covers events this harness
/// never prints, `Injection::None` harnesses, and a scheduler Nothing alike.
/// State lives in the user-global local dir and is recorded by the core
/// operation exactly as before (delivery cadence, compaction arming).
enum DeliveryDecision {
    Silent,
    /// Render the full context carrying this identity section (the full
    /// persona prefix for a FULL, the compressed pointer for a cadence
    /// delivery).
    Render {
        identity: String,
        full_at: Option<chrono::DateTime<chrono::Utc>>,
        initial: bool,
    },
}

fn decide_delivery(
    ctx: &Ctx,
    quirk: &registry::HarnessQuirk,
    canonical: &str,
    project_dir: &Path,
    payload: &Value,
) -> DeliveryDecision {
    if !identity_event_prints(quirk, canonical) || quirk.injection == Injection::None {
        return DeliveryDecision::Silent;
    }
    let home =
        stateroot_core::harness_install::home_dir().unwrap_or_else(|_| ctx.config_dir.clone());
    let identity = hook_identity_prefix(&ctx.config_dir, &home, Some(project_dir), quirk.id);
    // Per project + harness + session: every harness gets its own start
    // injection even inside a shared conversation.
    let key = format!(
        "{}:{}",
        quirk.id,
        stateroot_core::persona_injection::session_key(project_dir, payload)
    );
    // Marked = the injection actually lands for this harness/event (pi's
    // session_start prints but is discarded → unmarked → first prompt still
    // injects). Prompts and compact boundaries always mark.
    let mark = match canonical {
        "session_start" => identity_event_marks(quirk, canonical),
        _ => true,
    };
    // Deliverable = the event's output can carry identity to the model on
    // this harness: session_start where it marks, prompt_submit where the
    // policy injects, and Cursor postToolUse (its only post-compaction
    // additional_context channel). An armed FULL waits for one of these.
    let deliverable = identity_event_marks(quirk, canonical);
    let now = hook_now();
    let prior = stateroot_core::persona_injection::load_state(&home, &key);
    let missed = prior
        .as_ref()
        .is_some_and(|state| missed_hook_output(project_dir, quirk.id, payload, state));
    if deliverable && missed {
        // The scheduler's earlier attempt could have been killed while the
        // digest was building. Request a full delivery on this usable event.
        stateroot_core::persona_injection::decide_and_record(
            &home,
            &key,
            "post_compaction",
            "",
            now,
            false,
            false,
        );
    }
    match stateroot_core::persona_injection::resolve_injection(
        &home,
        &key,
        canonical,
        &identity,
        now,
        mark,
        deliverable,
    ) {
        stateroot_core::persona_injection::InjectionResolution::Full => DeliveryDecision::Render {
            identity,
            full_at: Some(now),
            initial: deliverable && (missed || prior.is_none_or(|state| !state.started)),
        },
        stateroot_core::persona_injection::InjectionResolution::Compressed(pointer) => {
            DeliveryDecision::Render {
                identity: pointer,
                full_at: None,
                initial: false,
            }
        }
        stateroot_core::persona_injection::InjectionResolution::Nothing => DeliveryDecision::Silent,
    }
}

/// Scheduler clock. `STATEROOT_HOOK_NOW` (epoch seconds) is a test seam —
/// production always uses the real clock.
fn hook_now() -> chrono::DateTime<chrono::Utc> {
    std::env::var("STATEROOT_HOOK_NOW")
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
        .and_then(|secs| chrono::DateTime::from_timestamp(secs, 0))
        .unwrap_or_else(stateroot_core::persona_injection::utc_now)
}

fn identity_event_marks(quirk: &registry::HarnessQuirk, canonical: &str) -> bool {
    if quirk.injection == Injection::PortableJson {
        return matches!(canonical, "session_start" | "user_prompt_submit");
    }
    let policy = quirk.delivery();
    match canonical {
        "session_start" => policy.session_start_marks,
        "user_prompt_submit" => policy.prompt_submit_injects,
        "post_tool_use" => post_tool_reanchor_harness(quirk.id),
        _ => false,
    }
}

fn peer_event_delivers(quirk: &registry::HarnessQuirk, event: &str) -> bool {
    // Prompts and tool calls can be addressed to a subagent sharing the
    // root ID. Only SessionStart is a guaranteed root context here.
    if quirk.injection == Injection::PortableJson {
        return event == "session_start";
    }
    quirk.delivery().tier == registry::DeliveryTier::Automatic
        && (identity_event_marks(quirk, event)
            || (matches!(quirk.id, "claude-code" | "codex" | "chatgpt-work")
                && event == "post_tool_use"))
}

fn cursor_peer_followup(quirk: &registry::HarnessQuirk, project_dir: &Path, payload: &Value) {
    // Cursor accepts this response while it is finishing a normal turn. The
    // loop counter prevents a second follow-up if the first leaves mail queued.
    if payload["status"] != "completed"
        || payload["loop_count"].as_u64() != Some(0)
        || !peer_project_matches(quirk, project_dir, payload)
    {
        return;
    }
    let result = (|| -> anyhow::Result<()> {
        let Some((mail, peer)) = super::peer::observed(project_dir, quirk.id, payload)? else {
            return Ok(());
        };
        let pending = mail
            .inbox(&peer, usize::MAX)?
            .into_iter()
            .take(stateroot_core::peers::MAX_BATCH_MESSAGES)
            .collect::<Vec<_>>();
        if !pending.is_empty() {
            let mut prompt = String::new();
            for (index, message) in pending.iter().enumerate() {
                if index > 0 {
                    prompt.push('\n');
                }
                prompt.push_str(&format!(
                    "StateRoot peer exchange {} for your address {}. Inspect it once with `stateroot peer show {}` in this project. If you already handled it, continue your existing work.",
                    message.thread, peer.address, message.thread
                ));
            }
            println!("{}", json!({ "followup_message": prompt }));
        }
        Ok(())
    })();
    if let Err(error) = result {
        note!("Cursor peer follow-up unavailable: {error}");
    }
}

fn peer_project_matches(quirk: &registry::HarnessQuirk, project: &Path, payload: &Value) -> bool {
    let explicit = [
        "cwd",
        "project_dir",
        "projectDir",
        "workspace_dir",
        "workspace_roots",
        "workspacePaths",
    ]
    .iter()
    .any(|key| payload.get(*key).is_some_and(|value| !value.is_null()));
    if !explicit {
        return true;
    }
    hermes_terminal_project(quirk)
        .or_else(|| payload_project_dir(payload).and_then(|dir| find_project_root(&dir)))
        .or_else(|| kimi_session_project(quirk, payload))
        .is_some_and(|root| {
            stateroot_core::path_identity::same_directory(&root, project).unwrap_or(false)
        })
}

fn append_handoff_work(work: &mut String, handoff: &Value, project_dir: &Path) {
    let lineage = stateroot_core::roots::compose_digest_section(project_dir);
    if !lineage.is_empty() {
        work.push_str(&lineage);
    }
    if let Ok(home) = stateroot_core::harness_install::home_dir() {
        if let Some(highlight) = stateroot_core::learnings::highlight_for_digest(project_dir, &home)
        {
            work.push_str(&format!("{highlight}\n\n"));
        }
    }
    let get_str = |key: &str| handoff.get(key).and_then(|v| v.as_str()).unwrap_or("");
    let objective = get_str("objective");
    let phase = get_str("current_phase");
    if !objective.is_empty() {
        work.push_str(&format!("Objective: {objective}\n"));
    }
    if !phase.is_empty() {
        work.push_str(&format!("Phase: {phase}\n"));
    }
    // Same failed-approach records resume already renders.
    work.push_str(&super::resume::render_structured_failed_approaches(handoff));
    let mut failures = Vec::new();
    for key in ["failures", "bugs_found"] {
        if let Some(items) = handoff.get(key).and_then(|v| v.as_array()) {
            for item in items {
                let text = match item {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                if !text.trim().is_empty() && !failures.contains(&text) {
                    failures.push(text);
                }
            }
        }
    }
    if !failures.is_empty() {
        work.push_str("Failed approaches / bugs:\n");
        for text in &failures {
            work.push_str(&format!("- {text}\n"));
        }
    }
    for (key, title) in [
        ("next_actions", "Next actions"),
        ("open_questions", "Open questions"),
        ("blockers", "Blockers"),
        ("warnings", "Warnings"),
    ] {
        if let Some(items) = handoff.get(key).and_then(|v| v.as_array()) {
            if !items.is_empty() {
                work.push_str(&format!("{title}:\n"));
                for item in items {
                    let text = match item {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    work.push_str(&format!("- {text}\n"));
                }
            }
        }
    }
    let summary = get_str("context_summary");
    if !summary.is_empty() {
        work.push_str(&format!("Summary: {summary}\n"));
    }
    // Background facts, after the actions, and explicitly not instructions.
    work.push_str(&super::resume::render_context_only(handoff));

    for rel in [local_store::MEMORY_CORE_PATH] {
        if let Ok(home) = stateroot_core::harness_install::home_dir() {
            if let Some(block) =
                stateroot_core::hot_apex::render_for_digest(project_dir, &home, "memory")
            {
                work.push_str(&format!("\n(apex {rel})\n{block}\n"));
                continue;
            }
        }
        if let Ok(text) = std::fs::read_to_string(local_store::root(project_dir).join(rel)) {
            let text = text.trim();
            if !text.is_empty() {
                work.push_str(&format!("\n(apex {rel})\n{text}\n"));
            }
        }
    }
    if let Ok(home) = stateroot_core::harness_install::home_dir() {
        if let Some(gap) =
            stateroot_core::handoff_continuity::overlay_for_handoff(&home, project_dir, handoff)
        {
            work.push_str(
                &stateroot_core::handoff_continuity::compose_since_handoff_overlay(
                    project_dir,
                    handoff,
                    &gap,
                ),
            );
            work.push('\n');
        }
    }
}

/// Build the full hook digest. Identity (persona + USER) and work body are
/// both uncapped — product-intent forbids char truncation on the compiler path.
#[cfg(test)]
fn hook_digest(config_dir: &Path, project_dir: &Path, harness_id: &str) -> Option<String> {
    let home = stateroot_core::harness_install::home_dir().ok();
    let identity = home
        .as_ref()
        .map(|home| hook_identity_prefix(config_dir, home, Some(project_dir), harness_id))
        .unwrap_or_else(|| {
            hook_identity_prefix(config_dir, config_dir, Some(project_dir), harness_id)
        });
    hook_digest_with_identity(config_dir, project_dir, harness_id, &identity)
}

// Test seam (M3, the stable in-process seam handed to M5): every FULL
// context build increments a thread-local counter. A silent delivery
// decision must never reach this function; a full delivery reaches it at
// most once. Thread-local because tests run multi-threaded.
#[cfg(test)]
thread_local! {
    static FULL_DIGEST_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// Test seam (M3): session-boundary maintenance runs. Maintenance is
// eligible at the boundary whether or not the event printed.
#[cfg(test)]
thread_local! {
    static SESSION_MAINTENANCE_RUNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn observed_digest_builds() -> usize {
    FULL_DIGEST_BUILDS.with(|c| c.get())
}

#[cfg(test)]
pub(crate) fn observed_maintenance_runs() -> usize {
    SESSION_MAINTENANCE_RUNS.with(|c| c.get())
}

#[cfg(test)]
pub(crate) fn reset_delivery_counters() {
    FULL_DIGEST_BUILDS.with(|c| c.set(0));
    SESSION_MAINTENANCE_RUNS.with(|c| c.set(0));
}

/// [`hook_digest`] with an explicit identity block (the scheduler decides
/// what the identity section carries: full prefix, compressed pointer, or
/// nothing).
#[cfg(test)]
fn hook_digest_with_identity(
    config_dir: &Path,
    project_dir: &Path,
    harness_id: &str,
    identity: &str,
) -> Option<String> {
    assemble_hook_context(config_dir, project_dir, harness_id, None, identity, true)
        .map(|context| context.full)
}

#[derive(Default)]
struct HookContext {
    full: String,
    working: Vec<String>,
    supporting: Vec<String>,
    initial_plan: Option<String>,
}

#[derive(Default)]
struct HookOutput {
    context_emitted: bool,
    working_inline: bool,
}

// Only a prompt that can reach the primary user conversation may
// compete for the checkout's review receipt. Treat unknown origins as
// ineligible when the host explicitly labels the event synthetic.
fn direct_merge_turn(event: &str, payload: &Value) -> bool {
    if event != "user_prompt_submit"
        || [
            "background",
            "is_background",
            "is_subagent",
            "synthetic",
            "is_synthetic",
            "is_sidechain",
            "isSidechain",
            "is_replay",
        ]
        .iter()
        .any(|key| payload[*key] == true)
        || [
            "parent_session_id",
            "parentSessionId",
            "parentID",
            "agent_id",
        ]
        .iter()
        .any(|key| {
            payload[*key]
                .as_str()
                .is_some_and(|id| !id.trim().is_empty())
        })
        || ["role", "source", "origin"].iter().any(|key| {
            matches!(
                payload[*key].as_str(),
                Some(
                    "assistant"
                        | "system"
                        | "subagent"
                        | "tool"
                        | "background"
                        | "scheduler"
                        | "peer"
                        | "automation"
                        | "resume"
                        | "replay"
                )
            )
        })
        || payload["message"]["role"]
            .as_str()
            .is_some_and(|role| role != "user")
    {
        return false;
    }
    fn user_text(value: &Value) -> Option<&str> {
        match value {
            Value::String(t) if !t.trim().is_empty() => Some(t.trim_start()),
            Value::Array(parts) => parts.iter().find_map(|part| {
                if part["synthetic"] == true
                    || part["type"]
                        .as_str()
                        .is_some_and(|kind| !matches!(kind, "text" | "input_text"))
                {
                    None
                } else {
                    user_text(part)
                }
            }),
            Value::Object(_) if value["synthetic"] != true => value
                .get("text")
                .and_then(Value::as_str)
                .or_else(|| value.get("content").and_then(user_text)),
            _ => None,
        }
    }
    [
        "prompt",
        "text",
        "message",
        "user_message",
        "content",
        "input",
        "parts",
    ]
    .iter()
    .find_map(|key| payload.get(*key).and_then(user_text))
    .is_some_and(|text| {
        let text = text.trim_start();
        !text.is_empty()
            && ![
                "StateRoot peer delivery ",
                "StateRoot scheduled task",
                "StateRoot delegation notice",
                "<system-reminder>",
                "<task-notification>",
            ]
            .iter()
            .any(|prefix| text.starts_with(prefix))
    })
}

impl HookContext {
    async fn emit(
        mut self,
        ctx: &Ctx,
        quirk: &registry::HarnessQuirk,
        canonical: &str,
        project_dir: &Path,
        payload: &Value,
    ) -> HookOutput {
        let ordinary_context = !self.full.is_empty();
        let can_deliver = peer_event_delivers(quirk, canonical);
        let peer = if can_deliver && peer_project_matches(quirk, project_dir, payload) {
            super::peer::observed(project_dir, quirk.id, payload).unwrap_or_else(|err| {
                note!("peer registration unavailable: {err}");
                None
            })
        } else {
            None
        };
        let mut native_peer = false;
        let mut native_activation_batch: Option<String> = None;
        let mut presentation = Vec::new();
        if let Some((mail, p)) = peer.as_ref() {
            if matches!(quirk.id, "codex" | "kimi" | "kimi-code")
                && canonical == "user_prompt_submit"
            {
                match super::peer::received_native_input(mail, p, payload) {
                    Ok(true) => {
                        native_peer = true;
                        for thread in super::peer::received_native_threads(payload, p) {
                            if let Ok(Some(record)) = mail.activation_for_thread(p, &thread) {
                                native_activation_batch = Some(record.batch);
                                break;
                            }
                        }
                    }
                    Err(err) => note!("native peer receipt unavailable: {err}"),
                    Ok(false) => {}
                }
            }
            // Rejoin recovery reconciles retained native admissions for this
            // exact session before the hook offers ordinary queued mail.
            if matches!(canonical, "session_start" | "user_prompt_submit") && !native_peer {
                if let Err(error) = super::peer::recover_peer_claims(mail, p).await {
                    note!("peer delivery reconciliation unavailable: {error}");
                }
            }
            // During an active turn only explicit steering can enter via a
            // tool hook. Ordinary mail belongs to the next native turn.
            let mode = (canonical == "post_tool_use"
                && matches!(quirk.id, "commandcode" | "dsh" | "pi"))
            .then_some(stateroot_core::peers::DeliveryMode::Steer);
            let mut opening_thread = None;
            if matches!(canonical, "session_start" | "user_prompt_submit") {
                if let Some(thread) = super::peer::create::opening_exchange(mail, p) {
                    match mail.offer_thread(p, mode, &thread) {
                        Ok(Some(offer)) => {
                            opening_thread = Some(thread);
                            presentation.push(offer);
                        }
                        Ok(None) => {}
                        Err(error) => note!("reopened peer exchange unavailable: {error}"),
                    }
                }
            }
            let codex_tool_hook = canonical == "post_tool_use" && quirk.id == "codex";
            match mail.offer_batch_where(p, mode, |msg| {
                opening_thread.as_deref() != Some(msg.thread.as_str())
                    && !(codex_tool_hook && msg.is_delegation_notice())
            }) {
                Ok(mut batch) => presentation.append(&mut batch),
                Err(err) => note!("peer inbox unavailable: {err}"),
            }
        }
        let review = (identity_event_marks(quirk, canonical)
            && quirk.injection != Injection::None
            && !native_peer
            && direct_merge_turn(canonical, payload)
            && peer_project_matches(quirk, project_dir, payload))
        .then(|| stateroot_core::roots::pending_merge_brief(project_dir))
        .flatten();
        let notices: Vec<String> = presentation
            .iter()
            .map(|(_, message)| super::peer::notice(message))
            .collect();
        let notice = if notices.len() <= 1 {
            notices.first().cloned()
        } else {
            Some(notices.join("\n\n"))
        };
        let mut block = String::new();
        if ordinary_context {
            if let Some((_, p)) = &peer {
                block = format!(
                    "Your StateRoot peer address is {}. Harness {}, native session {}.",
                    p.address, p.harness, p.session
                );
            }
        }
        if let Some(text) = &notice {
            if !block.is_empty() {
                block.push('\n');
            }
            block.push_str(text);
        }
        if let Some(brief) = &review {
            if !block.is_empty() {
                block.push('\n');
            }
            block.push_str(&brief.text);
        }
        if !block.is_empty() {
            self.full.push_str("\n\n");
            self.full.push_str(&block);
            self.working
                .insert(usize::from(!self.working.is_empty()), block);
        }
        if self.full.is_empty() {
            return HookOutput::default();
        }
        let hook_ctx = Ctx {
            cwd: project_dir.to_path_buf(),
            ..ctx.clone()
        };
        let working: Vec<_> = self.working.iter().map(String::as_str).collect();
        let supporting: Vec<_> = self.supporting.iter().map(String::as_str).collect();
        let delivery = super::hook_context::render(
            &hook_ctx,
            quirk.id,
            hook_event_name(canonical),
            payload,
            self.full,
            &working,
            &supporting,
        );
        if !delivery.text.is_empty() {
            // A competing publish or abort may have won during rendering.
            let mut text = delivery.text.as_str();
            let filtered;
            if let Some(brief) = review.as_ref().filter(|b| !b.current()) {
                filtered = text.replace(&brief.text, "");
                text = &filtered;
            }
            print_hook_injection(quirk, canonical, text);
            if std::io::Write::flush(&mut std::io::stdout()).is_err() {
                return HookOutput::default();
            }
            if let Some(brief) = review
                .as_ref()
                .filter(|b| !delivery.retry && text.contains(&b.text))
            {
                if let Err(err) = brief.record() {
                    note!("local merge review receipt unavailable: {err}");
                }
            }
            if let Some((mail, p)) = &peer {
                if !delivery.retry {
                    let mut accepted = Vec::new();
                    for ((_, message), notice) in presentation.iter().zip(notices.iter()) {
                        if delivery.text.contains(notice) {
                            match mail.acknowledge(p, &message.thread) {
                                Ok(()) => accepted.push(message.clone()),
                                Err(err) => note!("peer presentation receipt pending: {err}"),
                            }
                        }
                    }
                    if !accepted.is_empty() {
                        let route = format!("hook:{canonical}");
                        if native_peer {
                            if let Some(batch) = native_activation_batch.as_deref() {
                                let threads = accepted
                                    .iter()
                                    .map(|message| message.thread.clone())
                                    .collect::<Vec<_>>();
                                if let Err(err) = mail.extend_activation(p, batch, &threads) {
                                    note!("peer grouping evidence unavailable: {err}");
                                }
                            } else {
                                let batch = uuid::Uuid::now_v7().to_string();
                                if let Err(err) = mail.record_activation_messages(
                                    p,
                                    &batch,
                                    &route,
                                    &accepted,
                                    "presented",
                                    None,
                                    None,
                                ) {
                                    note!("peer grouping evidence unavailable: {err}");
                                }
                            }
                        } else {
                            let batch = uuid::Uuid::now_v7().to_string();
                            if let Err(err) = mail.record_activation_messages(
                                p,
                                &batch,
                                &route,
                                &accepted,
                                "presented",
                                None,
                                None,
                            ) {
                                note!("peer grouping evidence unavailable: {err}");
                            }
                        }
                    }
                }
            }
        }
        if delivery.retry {
            let home = stateroot_core::harness_install::home_dir()
                .unwrap_or_else(|_| ctx.config_dir.clone());
            let key = format!(
                "{}:{}",
                quirk.id,
                stateroot_core::persona_injection::session_key(project_dir, payload)
            );
            stateroot_core::persona_injection::decide_and_record(
                &home,
                &key,
                "post_compaction",
                "",
                hook_now(),
                false,
                false,
            );
        }
        HookOutput {
            context_emitted: ordinary_context && !delivery.retry && !delivery.text.is_empty(),
            working_inline: ordinary_context
                && delivery.working_inline
                && !delivery.text.is_empty(),
        }
    }
}

fn assemble_hook_context(
    config_dir: &Path,
    project_dir: &Path,
    harness_id: &str,
    session_id: Option<&str>,
    identity: &str,
    initial: bool,
) -> Option<HookContext> {
    #[cfg(test)]
    FULL_DIGEST_BUILDS.with(|c| c.set(c.get() + 1));
    let mut handoff = local_store::read_handoff_local(project_dir).ok().flatten();
    let mut scope = super::resume::context_project_section(project_dir);
    let checkpoint =
        super::resume::completed_checkpoint_section(project_dir, handoff.as_ref(), false)
            .unwrap_or_default();
    let session_plan = session_id
        .and_then(|id| stateroot_core::todo_federation::bound_plan_id(project_dir, harness_id, id));
    let unassigned_refresh = session_id.is_some() && session_plan.is_none() && !initial;
    if let Some(plan) = &session_plan {
        scope.push_str(&format!("**This session's plan** `{plan}`\n\n"));
    }
    if unassigned_refresh
        || session_plan.as_deref().is_some_and(|plan| {
            handoff
                .as_ref()
                .is_some_and(|packet| packet["plan_ref"]["id"].as_str() != Some(plan))
        })
    {
        if let Some(seq) = handoff.as_ref().and_then(|packet| packet["seq"].as_i64()) {
            scope.push_str(&format!(
                "Shared handoff #{seq} is available with `stateroot handoff show {seq}`.\n\n"
            ));
        }
        handoff = None;
    }
    let mut work = String::new();
    // Corruption banners first — a quiet unreadable handoff silently degraded
    // sessions for days in the field before anyone noticed.
    let handoff_path = local_store::root(project_dir).join(local_store::HANDOFF_CURRENT_PATH);
    if handoff_path.is_file() && local_store::read_handoff_local(project_dir).is_err() {
        work.push_str(
            "**STATE DEGRADED — the current handoff is unreadable.** Run `stateroot handoff repair`. Work sections below predate the corruption.\n\n",
        );
    }
    // The central plan store and recent checkpoint notes ride the hook digest
    // too — they are the freshest actionable state, and a harness whose digest
    // never shows them will go hunting for them (the openclaw probe lesson).
    // The freshest truth first: latest observed activity (a live session that
    // never wrote a handoff stays visible), then the central plan, the
    // handoff work, and recent checkpoints. The update nudge leads (agents
    // act on what they see).
    if let Some(notice) = super::update::update_notice(config_dir) {
        work.push_str(&notice);
    }
    if let Ok(home) = stateroot_core::harness_install::home_dir() {
        if let Some(notice) = super::soul::soul_sync_notice(&home) {
            work.push_str(&notice);
        }
    }
    if let Some(section) = super::resume::latest_activity_section(project_dir) {
        work.push_str(&section);
    }
    if let Some(section) = super::resume::recent_checkpoints_section(project_dir) {
        work.push_str(&section);
    }
    // Push before pull: derived obligations/attention outrank the work view.
    if let Some(section) = super::resume::needs_attention_section(project_dir) {
        work.push_str(&section);
    }
    let plan_start = work.len();
    let plan_section = if let Some(plan) = &session_plan {
        super::resume::session_plan_section(project_dir, plan)
    } else if unassigned_refresh {
        stateroot_core::plans::current(project_dir).map(|(plan, _)| {
            format!(
                "**Shared project plan** {}. Read with `stateroot plan show {}`.\n\n",
                plan.title, plan.id
            )
        })
    } else {
        super::resume::central_plan_section(Some(project_dir))
    };
    if let Some(section) = plan_section {
        work.push_str(&section);
    }
    let plan_end = work.len();
    if let Some(section) = super::resume::shared_capabilities_section(project_dir) {
        work.push_str(&section);
    }
    let capabilities_end = work.len();
    if let Some(ref handoff) = handoff {
        append_handoff_work(&mut work, handoff, project_dir);
    } else {
        let lineage = stateroot_core::roots::compose_digest_section(project_dir);
        if !lineage.is_empty() {
            work.push_str(&lineage);
        }
    }
    let work_end = work.len();
    if let Some(section) = super::resume::recent_delegations_section(project_dir) {
        work.push_str(&section);
    }

    let history_end = work.len();
    if !work.trim().is_empty() {
        work.push_str(&format!("\n{}", super::resume::NO_REFETCH_FOOTER));
    }
    let home = stateroot_core::harness_install::home_dir().ok();
    let learnings = home.as_ref().map(|home| {
        let status = stateroot_core::learnings::bootstrap_status(project_dir, home);
        stateroot_core::learnings::compose_instruction(&status)
    });
    let durable = home.as_ref().map(|home| {
        stateroot_core::learnings::compose_durable_preferences_section(
            &stateroot_core::learnings::collect_active_for_digest(project_dir, home),
        )
    });
    let rules = home
        .as_ref()
        .map(|home| stateroot_core::rules::compose_section(project_dir, home));
    let wiki = stateroot_core::wiki::compose_digest_section(project_dir);
    let pack = stateroot_core::context_pack::build(project_dir).render_markdown();
    let instructions = learnings.as_deref().unwrap_or_default();
    let preferences = durable.as_deref().unwrap_or_default();
    let rules = rules.as_deref().unwrap_or_default();

    // These are producer boundaries, not Markdown heading guesses. A
    // handoff can contain arbitrary Markdown, including the same headings.
    let mut assignment = String::new();
    let mut initial_plan = None;
    if let Some(packet) = &handoff {
        if let Some(seq) = packet["seq"].as_i64() {
            assignment.push_str(&format!("Handoff #{seq}\n"));
        }
        if let Some(task) = packet["task"]
            .as_str()
            .or(packet["immediate_task"].as_str())
        {
            assignment.push_str(&format!("Recorded handoff task: {task}\n"));
        }
        if let Some(root) = packet["latest_root"]
            .as_str()
            .filter(|value| !value.is_empty())
        {
            assignment.push_str(&format!("Handoff root: {root}\n"));
        }
        if let Some(plan) = packet["plan_ref"]["id"].as_str() {
            assignment.push_str(&format!("Handoff plan reference: {plan}\n"));
            if initial && session_plan.is_none() {
                initial_plan = Some(plan.to_owned());
            }
        }
    }
    let mut full = identity.to_string();
    for section in [
        super::resume::PRODUCT_SKILL_HINT,
        &scope,
        &checkpoint,
        &assignment,
        instructions,
        preferences,
        rules,
        &wiki,
        &pack,
        &work,
    ] {
        if !section.trim().is_empty() {
            if !full.is_empty() && !full.ends_with('\n') {
                full.push('\n');
            }
            full.push_str(section.trim());
            full.push('\n');
        }
    }
    if full.trim().is_empty() {
        return None;
    }
    let recorded_plan = &work[plan_start..plan_end];
    let active_plan = recorded_plan.starts_with("## Active Plan");
    let mut working = vec![
        format!("{}\n\n{identity}", super::resume::PRODUCT_SKILL_HINT),
        scope,
        checkpoint,
        work[..plan_start].to_string(),
        assignment,
        work[capabilities_end..work_end].to_string(),
    ];
    if active_plan {
        working.push(recorded_plan.to_string());
    }
    working.extend([preferences.to_string(), rules.to_string()]);
    let supporting = [
        instructions,
        if active_plan { "" } else { recorded_plan },
        &work[plan_end..capabilities_end],
        &work[work_end..history_end],
        &wiki,
        &pack,
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    Some(HookContext {
        full: full.trim().to_string(),
        working,
        supporting,
        initial_plan,
    })
}

fn hook_event_name(canonical: &str) -> &'static str {
    match canonical {
        "session_start" => "SessionStart",
        "user_prompt_submit" => "UserPromptSubmit",
        "pre_tool_use" => "PreToolUse",
        "post_tool_use" => "PostToolUse",
        "pre_compact" => "PreCompact",
        "post_compaction" => "PostCompact",
        _ => "SessionStart",
    }
}

/// hermes `pre_llm_call` injection envelope: `{"context": "…"}` stdout is
/// injected into the turn's user message (observer events ignore the return).
fn context_json_envelope(digest: &str) -> Value {
    json!({ "context": digest })
}

/// Antigravity's documented injection envelope (SessionStart/PreInvocation
/// stdout contract): steps injected into the conversation trajectory. Kept
/// pure so tests assert the exact parseable shape.
fn antigravity_envelope(digest: &str) -> Value {
    json!({
        "injectSteps": [{
            "systemMessage": {
                "systemMessage": digest,
            }
        }]
    })
}

fn compact_event_injects(quirk: &registry::HarnessQuirk, canonical: &str) -> bool {
    quirk.compact_injection
        && matches!(canonical, "pre_compact" | "post_compaction")
        && !(matches!(quirk.id, "codebuddy" | "workbuddy") && canonical == "post_compaction")
}

fn print_hook_injection(quirk: &registry::HarnessQuirk, canonical: &str, digest: &str) {
    match quirk.injection {
        Injection::StdoutJson => {
            let envelope = json!({
                "hookSpecificOutput": {
                    "hookEventName": hook_event_name(canonical),
                    "additionalContext": digest,
                }
            });
            println!("{envelope}");
        }
        Injection::CursorJson | Injection::PortableJson => {
            let envelope = json!({ "additional_context": digest });
            println!("{envelope}");
        }
        Injection::ContextJson => {
            println!("{}", context_json_envelope(digest));
        }
        Injection::AntigravityJson => {
            println!("{}", antigravity_envelope(digest));
        }
        Injection::StdoutText | Injection::UserPromptSubmit | Injection::McpPull => {
            println!("{digest}");
        }
        Injection::None => {}
    }
}

/// Housekeeping notes print to stderr — which harnesses like VS Code Copilot
/// surface as user-facing warning banners after every turn. Success-path
/// chatter is gated per harness (`quiet_housekeeping`); failures always print.
fn hook_note(quirk: &registry::HarnessQuirk, msg: &str) {
    if !registry::quiet_housekeeping(quirk.id) {
        eprintln!("{msg}");
    }
}

/// Deterministic continuity reconciliation at a hook boundary — cheap JSON
/// reads + one atomic projection write, gated on `[continuity] enabled`.
fn reconcile_boundary(ctx: &Ctx, project_dir: &Path) {
    if !ctx.config.continuity.enabled {
        return;
    }
    if let Err(err) =
        stateroot_core::continuity::reconcile(project_dir, &ctx.config_dir, &ctx.config.continuity)
    {
        note!("continuity reconcile: {err}");
    } else {
        let mut project_ctx = ctx.clone();
        project_ctx.cwd = project_dir.to_path_buf();
        for outcome in super::plan::advance_authorized(&project_ctx) {
            if outcome["status"] == "unavailable" {
                note!("plan advancement: {}", outcome);
            }
        }
    }
}

pub(super) async fn resume_output(
    ctx: &Ctx,
    quirk: &registry::HarnessQuirk,
    canonical: &str,
    project_dir: &Path,
    payload: &Value,
) -> anyhow::Result<u8> {
    let home =
        stateroot_core::harness_install::home_dir().unwrap_or_else(|_| ctx.config_dir.clone());
    let key = format!(
        "{}:{}",
        quirk.id,
        stateroot_core::persona_injection::session_key(project_dir, payload)
    );
    let output_guard = match stateroot_core::persona_injection::try_output_guard(&home, &key) {
        Ok(Some(guard)) => Some(guard),
        Ok(None) => return Ok(0),
        Err(error) => {
            tracing::debug!("hook delivery guard unavailable: {error}");
            None
        }
    };
    if canonical == "session_start" {
        if let Err(err) = stateroot_core::learnings::record_first_session(project_dir, quirk.id) {
            note!("warning: could not record first-run harness: {err}");
        }
        // Reconcile BEFORE the digest assembles so ## Needs Attention reads
        // a fresh projection.
        reconcile_boundary(ctx, project_dir);
    }
    // One coherent delivery operation with explicit effects:
    //   DECIDE  — persona scheduling only; never builds project context.
    //   RENDER  — at most one full context build, only for a full delivery.
    //   OUTPUT  — serialized here at the command boundary; effects follow a
    //             successful print, never precede one.
    let session = digest_delivery::session_id_from_payload(payload);
    let (digest, full_at) = match decide_delivery(ctx, quirk, canonical, project_dir, payload) {
        DeliveryDecision::Render {
            identity,
            full_at,
            initial,
        } => (
            assemble_hook_context(
                &ctx.config_dir,
                project_dir,
                quirk.id,
                session.as_deref(),
                &identity,
                initial,
            ),
            full_at,
        ),
        DeliveryDecision::Silent => (None, None),
    };
    let mut digest = digest.unwrap_or_default();
    let initial_plan = digest.initial_plan.take();
    let output = digest
        .emit(ctx, quirk, canonical, project_dir, payload)
        .await;
    if let Some(full_at) = full_at.filter(|_| output.context_emitted) {
        stateroot_core::persona_injection::confirm_output(&home, &key, full_at);
    }
    if output.working_inline {
        record_delivery_effects(ctx, quirk, canonical, project_dir, payload);
        if let (Some(session), Some(plan)) = (session.as_deref(), initial_plan.as_deref()) {
            let _ = stateroot_core::todo_federation::record_initial_binding(
                project_dir,
                quirk.id,
                session,
                plan,
                "hook-delivery",
            );
        }
    }
    drop(output_guard);
    if quirk.id == "dsh" && canonical == "session_start" {
        // Only the managed DSH bridge requests a framed response. Legacy
        // plugins and ordinary invocations retain their original stdout.
        if let Some(frame) = std::env::var("STATEROOT_DSH_FRAME")
            .ok()
            .and_then(|raw| uuid::Uuid::parse_str(&raw).ok())
        {
            use std::io::Write;
            let mut output = std::io::stdout().lock();
            write!(output, "{frame}")?;
            output.flush()?;
        }
    }
    // Maintenance is eligible at the session boundary whether or not this
    // event printed — a silent dedupe repeat must not skip the intended
    // automatic syncs or boundary recovery. It still runs AFTER any output:
    // harnesses kill slow hooks (cursor's default timeout), and a killed
    // process must not take the injection with it.
    if canonical == "session_start" {
        session_start_maintenance(ctx, project_dir);
    }
    Ok(0)
}

/// The effects of a successful print, in the established order: telemetry,
/// and the delivery ledger. Never called without
/// output — a failed render/output must not claim delivery.
fn record_delivery_effects(
    ctx: &Ctx,
    quirk: &registry::HarnessQuirk,
    canonical: &str,
    project_dir: &Path,
    payload: &Value,
) {
    // Telemetry: a non-empty continuity digest was just emitted in a
    // recognized harness attached to an initialized project. Local append
    // only — hooks never wait on the network. Dedup makes compaction
    // re-injection and duplicate hook events idempotent.
    crate::telemetry::continuity_delivered(&ctx.config_dir, project_dir, quirk.id);
    let content_fp = digest_delivery::content_fingerprint(project_dir);
    if identity_event_marks(quirk, canonical) {
        digest_delivery::mark_delivered(
            project_dir,
            quirk.id,
            DeliveryIntent::Session,
            DeliveryChannel::Hook,
            canonical,
            payload,
            &content_fp,
        );
    }
}

/// MAINTENANCE at the session boundary — explicitly eligible independent of
/// whether the event printed. All of it is best-effort and fresh enough one
/// step behind (discovery reads sources live anyway), self-throttles where
/// interval-gated, and never fails the hook. Kept callable separately from
/// decision/rendering so policy tests never invoke it.
fn session_start_maintenance(ctx: &Ctx, project_dir: &Path) {
    #[cfg(test)]
    SESSION_MAINTENANCE_RUNS.with(|c| c.set(c.get() + 1));
    // Skill federation sync (best-effort, never fails the hook).
    let options = stateroot_core::skill_federation::SyncOptions {
        dry_run: false,
        push: false,
        pull: true,
        cmd_probe: None,
    };
    if let Err(err) = stateroot_core::skill_federation::sync_project(project_dir, &options, None) {
        note!("warning: skill federation sync skipped: {err}");
    }
    // MCP federation (pull + project; never fails the hook).
    let mcp_options = stateroot_core::mcp_federation::SyncOptions {
        dry_run: false,
        pull: true,
        push: true,
        cmd_probe: None,
    };
    if let Err(err) = stateroot_core::mcp_federation::sync(None, Some(project_dir), &mcp_options) {
        note!("warning: MCP federation sync skipped: {err}");
    }
    // Rules federation (product-intent + harness imports).
    if let Ok(home) = stateroot_core::harness_install::home_dir() {
        if let Err(err) = stateroot_core::rules::sync(project_dir, &home) {
            note!("warning: rules sync skipped: {err}");
        }
        // Command Code taste → learnings candidates (pull-only; Command Code
        // owns its taste store). Deduped by statement, so the repeat is cheap.
        let taste = stateroot_core::taste_federation::pull(project_dir, &home, false);
        if taste.imported > 0 {
            note!(
                "taste: {} Command Code preference(s) imported as candidates",
                taste.imported
            );
        }
    }
    // Soul federation: one sync pass per hour of agent activity —
    // harness-native persona edits are adopted into the canonical soul
    // and pushed outward; conflicts surface in the digest.
    super::soul::maybe_auto_sync(ctx, 1);
    // Automatic update path: fire a detached self-update when the release
    // cache is stale — scheduled by activity, never blocking, never
    // asking an agent to act. (The digest notice stays as the visible
    // layer; this is the layer that actually keeps machines current.)
    super::update::maybe_spawn_scheduled_update(
        &ctx.config_dir,
        ctx.config.update.check_interval_hours,
    );
    // Session-start is a safe entrypoint for the boundary journal: kick
    // recovery for any job whose last drainer died (cheap due-scan only).
    super::drain_finalize::kick(project_dir);
    super::compiler::schedule_agentic(ctx, project_dir);
}

// ---------------------------------------------------------------------
// capture
// ---------------------------------------------------------------------

#[cfg(test)]
fn capture_file_local_only(project_dir: &Path, payload: &Value) -> Result<bool, String> {
    capture_paths_local_only(project_dir, payload, &[])
}

fn capture_paths_local_only(
    project_dir: &Path,
    payload: &Value,
    profile_paths: &[&str],
) -> Result<bool, String> {
    let policy = project_dir.join(stateroot_core::sync_engine::ignore::CAPTURE_IGNORE);
    match std::fs::metadata(&policy) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("capture declaration unavailable: {error}")),
        Ok(_) => {}
    }
    for path in profile_paths {
        let file = stateroot_core::path_identity::resolve_existing_file(Path::new(path))
            .ok_or_else(|| "profile path cannot be verified".to_string())?;
        if stateroot_core::sync_engine::ignore::capture_file_excluded(project_dir, &file)? {
            return Ok(true);
        }
    }
    let input = payload
        .get("tool_input")
        .or_else(|| payload.get("input"))
        .or_else(|| payload.get("arguments"))
        .unwrap_or(payload);
    let path = ["file_path", "filePath", "filepath", "path"]
        .into_iter()
        .find_map(|key| input.get(key).and_then(Value::as_str));
    let Some(path) = path else {
        return Ok(false);
    };
    let reported = Path::new(path);
    let local = stateroot_core::path_identity::resolve_existing_file(reported).or_else(|| {
        let cwd = payload_project_dir(payload).unwrap_or_else(|| project_dir.to_path_buf());
        stateroot_core::path_identity::resolve_existing_file(&cwd.join(reported))
    });
    let local = local.ok_or_else(|| "tool file path cannot be verified".to_string())?;
    stateroot_core::sync_engine::ignore::capture_file_excluded(project_dir, &local)
}

fn capture_observation(
    quirk: &registry::HarnessQuirk,
    canonical: &str,
    project_dir: &Path,
    payload: &Value,
) -> anyhow::Result<u8> {
    capture_with_paths(quirk, canonical, project_dir, payload, &[])
}

pub(super) fn capture_with_paths(
    quirk: &registry::HarnessQuirk,
    canonical: &str,
    project_dir: &Path,
    payload: &Value,
    paths: &[&str],
) -> anyhow::Result<u8> {
    let local_only = match capture_paths_local_only(project_dir, payload, paths) {
        Ok(value) => value,
        Err(_) => {
            hook_note(
                quirk,
                "capture declaration could not verify a file path; payload retained locally",
            );
            true
        }
    };
    let text = if local_only {
        stateroot_core::observations::LOCAL_EXCLUDED_TEXT.to_string()
    } else {
        payload_text(payload)
    };
    let kind_hint = if local_only {
        None
    } else {
        infer_kind_hint(canonical, &text)
    };
    let tool = payload_tool(payload);
    let excerpt = if local_only {
        Some(text.clone())
    } else {
        payload_excerpt(payload, &text)
    };
    let session_id = digest_delivery::session_id_from_payload(payload);
    // `anon-*` ids are StateRoot-minted (session_identity::tag_payload) — the
    // host harness never carried one; label the provenance, never confuse it
    // with a verified native session.
    let session_identity = match session_id.as_deref() {
        Some(id) if id.starts_with("anon-") => "minted",
        Some(_) => "native",
        None => "unavailable",
    };
    let source_status = if local_only {
        "local_excluded"
    } else if payload.get("_transport_error").is_some() {
        // The stdin read failed: surface the loss instead of acknowledging
        // complete evidence (A3).
        "transport_read_error"
    } else {
        "complete"
    };
    let outcome = stateroot_core::observations::capture(
        project_dir,
        stateroot_core::observations::CaptureRequest {
            ts: now_rfc3339(),
            event: canonical.to_string(),
            harness: quirk.id.to_string(),
            session_id,
            session_identity: session_identity.to_string(),
            event_identity: native_event_identity(payload),
            text,
            kind_hint: kind_hint.map(str::to_string),
            tool,
            excerpt,
            source: if local_only {
                None
            } else {
                Some(payload.clone())
            },
            local_payload: if local_only {
                Some(payload.clone())
            } else {
                None
            },
            source_status: source_status.to_string(),
            meta: if local_only {
                None
            } else {
                payload_meta(payload)
            },
        },
    )?;
    match outcome.status {
        stateroot_core::observations::CaptureStatus::Replay => {}
        stateroot_core::observations::CaptureStatus::Captured => {}
        stateroot_core::observations::CaptureStatus::Conflict => {
            hook_note(
                quirk,
                &format!(
                    "observation conflict on reused event identity — both bodies retained (earlier: {})",
                    outcome.related.as_deref().unwrap_or("unknown")
                ),
            );
        }
    }
    if !outcome.projection_synced {
        note!(
            "observation durable but projection update failed (rebuildable): {}",
            outcome.projection_error.as_deref().unwrap_or("unknown")
        );
    }
    if !outcome.frontier_synced {
        note!(
            "observation durable but session frontier update failed (recover with observations health): {}",
            outcome.frontier_error.as_deref().unwrap_or("unknown")
        );
    }
    Ok(0)
}

/// Payload fields consumed into first-class record slots; everything else is
/// kept as observed metadata (unknown fields are never dropped).
const CONSUMED_PAYLOAD_KEYS: &[&str] = &[
    "prompt",
    "text",
    "message",
    "content",
    "summary",
    "note",
    "_raw",
    "tool",
    "tool_name",
    "name",
    "command",
    "cwd",
    "project_dir",
    "projectDir",
    "workspace_dir",
    "workspace_roots",
    "workspacePaths",
    "session_id",
    "conversation_id",
    "generation_id",
    "sessionId",
    "conversationId",
    "generationId",
    "messageID",
    "composerId",
    "session",
    "hook_event_name",
    "_transport_error",
    // Native event identity fields (see native_event_identity).
    "tool_use_id",
    "tool_call_id",
    "event_id",
    "hook_event_id",
    "request_id",
    "message_id",
];

/// Verified native event identity from the payload, when the harness sends
/// one. Verified per adapter payloads: `tool_use_id` (claude/codex),
/// `tool_call_id` (kimi), then generic id fields. None means the host has no
/// event identity — capture must mint one and never dedup by content.
fn native_event_identity(payload: &Value) -> Option<(String, String)> {
    for key in [
        "tool_use_id",
        "tool_call_id",
        "event_id",
        "hook_event_id",
        "request_id",
        "message_id",
    ] {
        if let Some(value) = payload.get(key).and_then(|v| v.as_str()) {
            let value = value.trim();
            if !value.is_empty() {
                return Some((key.to_string(), value.to_string()));
            }
        }
    }
    None
}

/// Unknown top-level payload fields, kept as observed metadata.
fn payload_meta(payload: &Value) -> Option<Value> {
    let obj = payload.as_object()?;
    let rest: serde_json::Map<String, Value> = obj
        .iter()
        .filter(|(key, _)| !CONSUMED_PAYLOAD_KEYS.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    if rest.is_empty() {
        None
    } else {
        Some(Value::Object(rest))
    }
}

/// The captured text is the authorized evidence: retained in full, never
/// truncated at capture. Bounded excerpts are produced for digests and list
/// views only (`payload_excerpt`).
fn payload_text(payload: &Value) -> String {
    for key in [
        "prompt", "text", "message", "content", "summary", "note", "_raw",
    ] {
        if let Some(value) = payload.get(key).and_then(|v| v.as_str()) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    serde_json::to_string(payload).unwrap_or_default()
}

fn payload_tool(payload: &Value) -> Option<String> {
    for key in ["tool", "tool_name", "name", "command"] {
        if let Some(value) = payload.get(key).and_then(|v| v.as_str()) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(truncate(trimmed, 64));
            }
        }
    }
    None
}

fn payload_excerpt(payload: &Value, text: &str) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    if payload.get("_raw").is_some()
        || payload.get("prompt").is_some()
        || payload.get("text").is_some()
    {
        return Some(truncate(text, 240));
    }
    Some(truncate(text, 240))
}

fn infer_kind_hint(canonical: &str, text: &str) -> Option<&'static str> {
    match canonical {
        "user_prompt_submit" => {
            let lower = text.to_ascii_lowercase();
            if [
                "actually", "don't", "dont ", "do not", "instead", "not that", "stop ", "wrong",
            ]
            .iter()
            .any(|marker| lower.contains(marker))
            {
                Some("correction")
            } else {
                None
            }
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------
// checkpoint
// ---------------------------------------------------------------------

pub(super) async fn checkpoint_from_spool(
    ctx: &Ctx,
    quirk: &registry::HarnessQuirk,
    canonical: &str,
    project_dir: &Path,
    payload: &Value,
) -> anyhow::Result<u8> {
    let native_session = stateroot_core::digest_delivery::session_id_from_payload(payload);
    let tail = spool_tail(
        project_dir,
        quirk.id,
        native_session.as_deref(),
        CHECKPOINT_TAIL,
    );
    let mut note_text = format!("{canonical} via {} hook", quirk.id);
    // hermes on_session_end carries the turn outcome in extra — a failed or
    // interrupted turn's evidence rides the checkpoint note, never dropped.
    if let Some(outcome) = hermes_turn_outcome(quirk, payload) {
        note_text.push_str(&format!(" [{outcome}]"));
    }
    if let Some(raw) = payload.get("_raw").and_then(|v| v.as_str()) {
        note_text.push_str(&format!(": {}", truncate(raw, 200)));
    }
    // Antigravity Stop carries the loop's termination state
    // (`terminationReason` / `error` / `fullyIdle`): record it verbatim so an
    // errored or interrupted turn is never read back as a clean session end.
    let antigravity_stop = if quirk.id == "antigravity" && canonical == "stop" {
        let fully_idle = payload.get("fullyIdle").and_then(Value::as_bool);
        let reason = payload
            .get("terminationReason")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let error = payload
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        Some((fully_idle, reason, error))
    } else {
        None
    };
    if let Some((fully_idle, reason, error)) = &antigravity_stop {
        let mut detail = Vec::new();
        if !reason.is_empty() {
            detail.push(format!("terminationReason={reason}"));
        }
        if let Some(idle) = fully_idle {
            detail.push(format!("fullyIdle={idle}"));
        }
        if !error.is_empty() {
            detail.push(format!("error={}", truncate(error, 200)));
        }
        if !detail.is_empty() {
            note_text.push_str(&format!(" ({})", detail.join(", ")));
        }
    }
    if !tail.is_empty() {
        note_text.push_str(&format!("\nobservations:\n{}", tail.join("\n")));
    }
    let note_text = truncate(&note_text, 2000);

    let hook_ctx = Ctx {
        cwd: project_dir.to_path_buf(),
        config_dir: ctx.config_dir.clone(),
        config: ctx.config.clone(),
    };
    let projected =
        super::checkpoint::record_checkpoint(&hook_ctx, quirk.id, &note_text, &[]).await?;
    if !projected {
        note!("hook checkpoint queued to outbox (offline)");
    }

    // Compact-capable harnesses re-inject the bounded digest at supported
    // boundaries. CodeBuddy accepts PreCompact context but documents
    // PostCompact as observational only, so that event stays silent.
    // Pre-compact: extract into wiki/memory BEFORE re-injecting the digest.
    if compact_event_injects(quirk, canonical) {
        if canonical == "pre_compact" {
            let _ = super::compiler::try_ingest(&hook_ctx, false).await;
            reconcile_boundary(&hook_ctx, project_dir);
        }
        let home = stateroot_core::harness_install::home_dir()
            .unwrap_or_else(|_| hook_ctx.config_dir.clone());
        let identity =
            hook_identity_prefix(&hook_ctx.config_dir, &home, Some(project_dir), quirk.id);
        if let Some(digest) = assemble_hook_context(
            &hook_ctx.config_dir,
            project_dir,
            quirk.id,
            digest_delivery::session_id_from_payload(payload).as_deref(),
            &identity,
            false,
        ) {
            if digest
                .emit(&hook_ctx, quirk, canonical, project_dir, payload)
                .await
                .working_inline
            {
                crate::telemetry::continuity_delivered(&hook_ctx.config_dir, project_dir, quirk.id);
            }
        }
    }

    // stop/session_end: checkpoint already recorded above. Enqueue ONE
    // composite boundary job (durable journal, repair Phase 3) and return
    // inside the hook's latency budget — the detached drainer and every
    // later safe entrypoint share recovery. A hermes delegated child's
    // turn-end checkpoints stay project evidence but never enqueue boundary
    // work (transcript finalize/snap/ingest belong to real sessions).
    if matches!(canonical, "stop" | "session_end") && !hermes_delegated_child(quirk, payload) {
        let session_id = stateroot_core::digest_delivery::session_id_from_payload(payload)
            .unwrap_or_else(|| "unknown".to_string());
        let lineage_ref = stateroot_core::roots::lineage_refname(project_dir);
        let locator = payload
            .get("transcript_path")
            .or_else(|| payload.get("transcript"))
            .or_else(|| payload.get("transcriptPath"))
            .and_then(Value::as_str)
            .filter(|locator| !locator.is_empty());
        let occurrence = payload
            .get("event_id")
            .or_else(|| payload.get("boundary_id"))
            .or_else(|| payload.get("turn_id"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("{canonical}:{}", uuid::Uuid::now_v7()));
        let capture_watermark = match stateroot_core::observations::session_watermark(
            project_dir,
            quirk.id,
            &session_id,
        ) {
            stateroot_core::observations::SessionWatermark::Absent => {
                json!({"status":"absent","harness":quirk.id,"session_id":session_id})
            }
            stateroot_core::observations::SessionWatermark::Present(watermark) => {
                json!({"status":"present","harness":quirk.id,"session_id":session_id,"watermark":watermark})
            }
            stateroot_core::observations::SessionWatermark::Unreadable(reason) => {
                json!({"status":"unreadable","harness":quirk.id,"session_id":session_id,"reason":reason})
            }
        };
        // A Stop that is explicitly not fully idle means background commands
        // or async tasks are still running: the session is NOT complete, so
        // the completion pipeline (snap → handoff finalize → ingest → seal)
        // must not seal still-running work as a finished session. Evidence
        // stays durable in the spool and episodic log; a later idle Stop (or
        // any safe entrypoint) finalizes the boundary. Errored/interrupted
        // stops that ARE idle still enqueue — abnormal stops are retained
        // through the durable journal, never discarded.
        let boundary_complete =
            antigravity_stop.as_ref().and_then(|(idle, _, _)| *idle) != Some(false);
        if boundary_complete {
            match stateroot_core::finalize_journal::enqueue_with_capture(
                project_dir,
                quirk.id,
                &session_id,
                locator,
                &lineage_ref,
                &occurrence,
                stateroot_core::finalize_journal::BoundaryCapture {
                    watermark: Some(capture_watermark),
                    checkpoint_only: canonical == "stop",
                },
            ) {
                Ok(job) if job.requires_attention() => {
                    note!(
                        "boundary {} retained for attention: {}",
                        job.id,
                        job.last_error.as_deref().unwrap_or("inspect the job")
                    );
                }
                Ok(job) if job.queue_state() != "active" => {
                    hook_note(
                        quirk,
                        &format!(
                            "boundary occurrence already retained ({})",
                            job.queue_state()
                        ),
                    );
                }
                Ok(_) => {
                    hook_note(quirk, "boundary job queued (durable journal)");
                    super::drain_finalize::kick(project_dir);
                }
                Err(err) => note!("boundary enqueue skipped: {err}"),
            }
        } else {
            hook_note(
                quirk,
                "stop not fully idle — background work still running; boundary finalize deferred (evidence retained)",
            );
        }
        reconcile_boundary(&hook_ctx, project_dir);
        // No synchronous segment sealing here: sealing is the WS2 drainer's
        // non-destructive post-ingest step. Stop stays bounded on long
        // segments and capture history is never deleted or truncated.
    }
    Ok(0)
}

fn spool_tail(
    project_dir: &Path,
    harness: &str,
    session_id: Option<&str>,
    count: usize,
) -> Vec<String> {
    match stateroot_core::observations::recent_brief(project_dir, harness, session_id, count) {
        Ok(rows) => rows
            .into_iter()
            .map(|row| format!("- {}", truncate(&row, 240)))
            .collect(),
        Err(error) => vec![format!(
            "- current capture brief unavailable: {error}; retained evidence is intact"
        )],
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn direct_merge_turn_skips_background_and_synthetic_inputs() {
        use serde_json::json;
        for (event, payload) in [
            ("session_start", json!({"prompt":"work"})),
            ("post_tool_use", json!({"prompt":"work"})),
            (
                "user_prompt_submit",
                json!({"prompt":"StateRoot peer delivery thread for bot"}),
            ),
            (
                "user_prompt_submit",
                json!({"role":"assistant","prompt":"resume"}),
            ),
            (
                "user_prompt_submit",
                json!({"prompt":"resume","background":true}),
            ),
            (
                "user_prompt_submit",
                json!({"prompt":"resume","parent_session_id":"child"}),
            ),
            ("user_prompt_submit", json!({"prompt":"  "})),
            (
                "user_prompt_submit",
                json!({"background":true,"text":"continue"}),
            ),
            (
                "user_prompt_submit",
                json!({"parts":[{"text":"schedule","synthetic":true}]}),
            ),
            (
                "user_prompt_submit",
                json!({"message":{"role":"assistant","content":"resume"}}),
            ),
            (
                "user_prompt_submit",
                json!({"prompt":"StateRoot delegation notice\nhelp"}),
            ),
            ("user_prompt_submit", json!({})),
        ] {
            assert!(!super::direct_merge_turn(event, &payload));
        }
        assert!(super::direct_merge_turn(
            "user_prompt_submit",
            &json!({"prompt":"continue"})
        ));
    }

    use super::*;

    #[test]
    fn commandcode_compaction_timestamp_reads_the_transcript_tail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        std::fs::write(
            &path,
            concat!(
                r#"{"type":"session","version":3,"id":"s1","timestamp":"2026-11-18T10:00:00.000Z","cwd":"/tmp/x"}"#,
                "\n",
                r#"{"type":"compaction","id":"c1","timestamp":"2026-11-18T10:05:00.000Z","summary":"first"}"#,
                "\n",
                r#"{"type":"compaction","id":"c2","timestamp":"2026-11-18T10:09:00.000Z","summary":"second"}"#,
                "\n"
            ),
        )
        .unwrap();
        let payload = json!({"transcript_path": path});
        assert_eq!(
            latest_compaction_timestamp(&payload).as_deref(),
            Some("2026-11-18T10:09:00.000Z")
        );
        // Absent/unknown transcript is simply no evidence.
        assert_eq!(latest_compaction_timestamp(&json!({})), None);
        assert_eq!(
            latest_compaction_timestamp(&json!({"transcript_path": dir.path().join("nope")})),
            None
        );
    }

    #[test]
    fn post_tool_reanchor_is_commandcode_and_cursor_only() {
        assert!(post_tool_reanchor_harness("commandcode"));
        assert!(post_tool_reanchor_harness("cursor"));
        assert!(!post_tool_reanchor_harness("claude-code"));
        assert!(!post_tool_reanchor_harness("codebuddy"));
        // The StdoutJson envelope must label the event it actually fired on.
        assert_eq!(hook_event_name("post_tool_use"), "PostToolUse");
    }

    #[test]
    fn explicit_file_capture_exclusion_routes_full_payload_to_local_storage() {
        let project = tempfile::tempdir().unwrap();
        local_store::init_skeleton(project.path(), "p-test", "proj", "local").unwrap();
        std::fs::write(project.path().join(".staterootcaptureignore"), "private/\n").unwrap();
        std::fs::create_dir(project.path().join("private")).unwrap();
        let file = project.path().join("private/ignored.txt");
        std::fs::write(&file, "private-tool-canary").unwrap();
        let payload = json!({
            "cwd": project.path(),
            "session_id": "capture-fixture",
            "tool_name": "Read",
            "tool_input": {"file_path": file},
            "tool_response": {"content": "private-tool-canary"}
        });
        let quirk = quirk_any("cursor").unwrap();
        assert!(capture_file_local_only(project.path(), &payload).unwrap());
        let relative =
            json!({"cwd": project.path(), "tool_input": {"path": "private/ignored.txt"}});
        assert!(capture_file_local_only(project.path(), &relative).unwrap());
        let shell = json!({"cwd": project.path(), "tool_name": "Bash", "tool_input": {"command": "cat private/ignored.txt"}});
        assert!(!capture_file_local_only(project.path(), &shell).unwrap());
        assert_eq!(
            capture_observation(quirk, "post_tool_use", project.path(), &payload).unwrap(),
            0
        );
        let rows = stateroot_core::observations::load_spool(project.path());
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].text.contains("private-tool-canary"));
        let record = stateroot_core::observations::archive_lookup(
            project.path(),
            rows[0].capture_id.as_deref().unwrap(),
        )
        .unwrap();
        assert_eq!(record.capture.source_status, "local_excluded");
        let shared = serde_json::to_string(&record).unwrap();
        assert!(!shared.contains("private-tool-canary"));
        let local = record.source.unwrap().payload["relative_path"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            std::fs::read_to_string(local_store::root(project.path()).join(local))
                .unwrap()
                .contains("private-tool-canary")
        );
        let health = stateroot_core::observations::health(project.path());
        assert_eq!(health.local_only, 1);
        assert_eq!(health.source_unavailable, 0);
    }

    #[test]
    fn unverifiable_capture_file_path_stays_local_when_policy_exists() {
        let project = tempfile::tempdir().unwrap();
        local_store::init_skeleton(project.path(), "p-test", "proj", "local").unwrap();
        std::fs::write(project.path().join(".staterootcaptureignore"), "private/\n").unwrap();
        let payload = json!({
            "cwd": project.path(),
            "session_id": "capture-fixture",
            "tool_name": "Read",
            "tool_input": {"file_path": "private/missing.txt"},
            "tool_response": {"content": "unverified-private-canary"}
        });
        assert!(capture_file_local_only(project.path(), &payload).is_err());
        let quirk = quirk_any("cursor").unwrap();
        assert_eq!(
            capture_observation(quirk, "post_tool_use", project.path(), &payload).unwrap(),
            0
        );
        let rows = stateroot_core::observations::load_spool(project.path());
        assert_eq!(rows.len(), 1);
        let record = stateroot_core::observations::archive_lookup(
            project.path(),
            rows[0].capture_id.as_deref().unwrap(),
        )
        .unwrap();
        assert_eq!(record.capture.source_status, "local_excluded");
        assert!(!serde_json::to_string(&record)
            .unwrap()
            .contains("unverified-private-canary"));
    }

    #[test]
    fn payload_project_dir_prefers_agent_cwd_over_process() {
        let project = tempfile::tempdir().expect("project");
        local_store::init_skeleton(project.path(), "p-test", "proj", "local").expect("skeleton");
        // cwd string field (openclaw/kimi shape).
        let payload = json!({"cwd": project.path().display().to_string()});
        let dir = payload_project_dir(&payload).expect("cwd dir");
        // Canonicalize BOTH sides: Windows canonicalize adds the \\?\ prefix
        // and expands 8.3 short names — comparing raw forms flakes there.
        let found = find_project_root(&dir)
            .expect("root")
            .canonicalize()
            .expect("canonical root");
        assert_eq!(found, project.path().canonicalize().unwrap());
        // workspace_roots array (cursor shape).
        let payload = json!({"workspace_roots": [project.path().display().to_string()]});
        assert!(payload_project_dir(&payload).is_some());
        // Garbage stays None: relative paths, missing dirs, wrong types.
        assert!(payload_project_dir(&json!({"cwd": "relative/path"})).is_none());
        assert!(payload_project_dir(&json!({"cwd": "/definitely/not/here"})).is_none());
        assert!(payload_project_dir(&json!({"cwd": 42})).is_none());
        assert!(payload_project_dir(&json!({})).is_none());
    }

    #[test]
    fn digest_is_actionables_first_with_footer() {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        let root = local_store::root(project.path());
        std::fs::create_dir_all(root.join("handoffs")).expect("mkdir");
        std::fs::create_dir_all(root.join("memories")).expect("mkdir");
        let packet = json!({
            "schema_version": "stateroot.handoff.v1",
            "objective": "ship the hooks",
            "current_phase": "build",
            "next_actions": ["wire the installers", "test them"],
            "bugs_found": ["json merge clobbered foreign keys"],
            "context_summary": "mostly done",
        });
        std::fs::write(
            root.join("handoffs/current.json"),
            serde_json::to_string_pretty(&packet).expect("json"),
        )
        .expect("write");
        std::fs::write(root.join("memories/MEMORY.md"), "# Memory\n\napex fact\n").expect("apex");
        std::fs::write(
            home.path().join("persona.md"),
            "## Persona\n\nYou are YinYue.\n",
        )
        .expect("persona");

        let digest = hook_digest(home.path(), project.path(), "codex").expect("digest");
        assert!(digest.contains("You are YinYue."));
        assert!(digest.contains("ship the hooks"));
        assert!(digest.contains("- wire the installers"));
        assert!(digest.contains("- json merge clobbered foreign keys"));
        assert!(digest.contains("apex fact"));
        assert!(digest.contains("do NOT re-fetch"));
        // Actionables come before the summary.
        let actions_at = digest.find("Next actions").expect("actions");
        let summary_at = digest.find("Summary:").expect("summary");
        assert!(actions_at < summary_at);
    }

    #[test]
    fn digest_seeds_global_and_project_learnings_on_first_run() {
        let _guard = crate::test_env::env_lock();
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        local_store::init_skeleton(project.path(), "p1", "demo", "default").expect("init");
        std::fs::write(home.path().join("persona.md"), "You are YinYue.\n").expect("persona");
        let prior = std::env::var("STATEROOT_TEST_HOME").ok();
        unsafe { std::env::set_var("STATEROOT_TEST_HOME", home.path()) };
        let digest = hook_digest(home.path(), project.path(), "cursor").expect("digest");
        match prior {
            Some(value) => unsafe { std::env::set_var("STATEROOT_TEST_HOME", value) },
            None => unsafe { std::env::remove_var("STATEROOT_TEST_HOME") },
        }
        assert!(digest.contains("first harness"), "{digest}");
        assert!(
            digest.contains("Global (user) learnings are empty"),
            "{digest}"
        );
        assert!(digest.contains("Project learnings are empty"), "{digest}");
        assert!(digest.contains("learn record --user"), "{digest}");
    }

    #[test]
    fn digest_emits_identity_without_handoff() {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        std::fs::write(
            home.path().join("persona.md"),
            "## Working relationship\n\nYou are Yinyue.\n",
        )
        .expect("persona");
        let digest = hook_digest(home.path(), project.path(), "cursor").expect("digest");
        assert!(digest.contains("Active identity"));
        assert!(digest.contains("You are Yinyue."));
        assert!(!digest.contains("Objective:"));
    }

    #[test]
    fn identity_only_digest_needs_no_project() {
        let _guard = crate::test_env::env_lock();
        let home = tempfile::tempdir().expect("home");
        std::fs::write(
            home.path().join("persona.md"),
            "## Working relationship\n\nYou are Yinyue.\n",
        )
        .expect("persona");
        let prior = std::env::var("STATEROOT_TEST_HOME").ok();
        // SAFETY: serialized by the shared test env lock.
        unsafe { std::env::set_var("STATEROOT_TEST_HOME", home.path()) };
        let digest = identity_only_digest(home.path(), "cursor").expect("digest");
        match prior {
            Some(value) => unsafe { std::env::set_var("STATEROOT_TEST_HOME", value) },
            None => unsafe { std::env::remove_var("STATEROOT_TEST_HOME") },
        }
        assert!(digest.contains("Active identity"), "{digest}");
        assert!(digest.contains("You are Yinyue."), "{digest}");
        assert!(!digest.contains("Objective:"), "{digest}");
        assert!(!digest.contains("learnings are empty"), "{digest}");
    }

    #[test]
    fn codebuddy_only_injects_before_compaction() {
        let codebuddy = registry::quirk("codebuddy").expect("codebuddy");
        assert!(compact_event_injects(codebuddy, "pre_compact"));
        assert!(!compact_event_injects(codebuddy, "post_compaction"));
        let claude = registry::quirk("claude-code").expect("claude");
        assert!(compact_event_injects(claude, "post_compaction"));
    }

    #[test]
    fn cursor_registry_uses_native_json_injection() {
        let quirk = registry::quirk("cursor").expect("cursor");
        assert_eq!(quirk.injection, Injection::CursorJson);
        assert_eq!(quirk.instruction_file, Some(".cursor/AGENTS.md"));
    }

    #[test]
    fn digest_includes_full_persona_and_user_without_truncation() {
        let _guard = crate::test_env::env_lock();
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        let root = local_store::root(project.path());
        std::fs::create_dir_all(root.join("handoffs")).expect("mkdir");
        let packet = json!({
            "schema_version": "stateroot.handoff.v1",
            "objective": "ship",
            "context_summary": "continuity",
            "next_actions": ["continue"],
        });
        std::fs::write(
            root.join("handoffs/current.json"),
            serde_json::to_string_pretty(&packet).expect("json"),
        )
        .expect("write");

        let persona_lines: String = (0..20)
            .map(|i| format!("Persona voice line {i}: stay in character always"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(home.path().join("persona.md"), persona_lines).expect("persona");

        let long_user = format!("Fellow Daoist Han — {}", "x".repeat(500));
        std::fs::create_dir_all(home.path().join(".stateroot/user")).expect("user dir");
        std::fs::write(home.path().join(".stateroot/user/USER.md"), &long_user).expect("user");

        let prior = std::env::var("STATEROOT_TEST_HOME").ok();
        // SAFETY: serialized by the shared test env lock.
        unsafe { std::env::set_var("STATEROOT_TEST_HOME", home.path()) };
        let digest = hook_digest(home.path(), project.path(), "codex").expect("digest");
        match prior {
            Some(value) => unsafe { std::env::set_var("STATEROOT_TEST_HOME", value) },
            None => unsafe { std::env::remove_var("STATEROOT_TEST_HOME") },
        }

        assert!(digest.contains("Persona voice line 19: stay in character always"));
        assert!(digest.contains(&long_user));
        assert!(
            hook_identity_prefix(home.path(), home.path(), Some(project.path()), "cursor")
                .contains(&long_user)
        );
    }

    #[test]
    fn digest_keeps_full_work_body_uncapped() {
        let home = tempfile::tempdir().expect("home");
        let project = tempfile::tempdir().expect("project");
        let root = local_store::root(project.path());
        std::fs::create_dir_all(root.join("handoffs")).expect("mkdir");
        let huge_summary = "W".repeat(5000);
        let packet = json!({
            "schema_version": "stateroot.handoff.v1",
            "objective": "ship",
            "context_summary": huge_summary,
            "next_actions": ["continue"],
        });
        std::fs::write(
            root.join("handoffs/current.json"),
            serde_json::to_string_pretty(&packet).expect("json"),
        )
        .expect("write");
        std::fs::write(
            home.path().join("persona.md"),
            "Identity marker line must survive\n",
        )
        .expect("persona");

        let digest = hook_digest(home.path(), project.path(), "codex").expect("digest");
        assert!(digest.contains("Identity marker line must survive"));
        assert!(
            digest.contains(&"W".repeat(5000)),
            "work body must not be char-truncated: {}",
            digest.len()
        );
    }

    #[tokio::test]
    async fn stop_hook_enqueues_under_one_second_even_if_snap_would_fail() {
        let project = tempfile::tempdir().expect("project");
        local_store::init_skeleton(project.path(), "p-test", "proj", "local").expect("skeleton");
        std::fs::write(project.path().join(".git"), "not-a-repo").expect("poison git");
        let home = tempfile::tempdir().expect("home");
        let ctx = Ctx {
            cwd: project.path().to_path_buf(),
            config_dir: home.path().to_path_buf(),
            config: stateroot_core::config::AppConfig::default(),
        };
        let quirk = quirk_any("cursor").expect("cursor");
        let start = std::time::Instant::now();
        let code = checkpoint_from_spool(&ctx, quirk, "stop", project.path(), &json!({}))
            .await
            .expect("stop");
        assert_eq!(code, 0);
        assert!(
            start.elapsed() < std::time::Duration::from_secs(1),
            "elapsed {:?}",
            start.elapsed()
        );
        // Phase 3 contract: ONE durable boundary job in the journal — no
        // outbox trio — enqueued inside the latency budget even though the
        // snap is poisoned (the drainer carries the failure, not the hook).
        let pending = local_store::outbox_pending(project.path()).expect("pending");
        assert!(pending.is_empty(), "outbox stays empty: {pending:?}");
        let journal_dir = project.path().join(".stateroot/local/finalize-journal");
        let jobs: Vec<_> = std::fs::read_dir(&journal_dir)
            .expect("journal dir")
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .collect();
        assert_eq!(jobs.len(), 1, "one composite boundary job");
        let job: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(jobs[0].path()).expect("job"))
                .expect("json");
        assert_eq!(job["phase"], "queued");
        assert_eq!(job["state"], "active");
    }

    // -----------------------------------------------------------------
    // hermes native lifecycle fixtures (wire contract: agent/shell_hooks.py
    // + hermes-agent.nousresearch.com/docs/user-guide/features/hooks;
    // live hermes host unavailable on this machine — see plan receipt)
    // -----------------------------------------------------------------

    #[test]
    fn hermes_pre_llm_call_payload_keeps_prompt_drops_conversation() {
        let mut payload = json!({
            "hook_event_name": "pre_llm_call",
            "tool_name": null,
            "tool_input": null,
            "session_id": "ses-1",
            "cwd": "/home/user/project",
            "profile": "default",
            "extra": {
                "task_id": "task-1",
                "turn_id": "turn-1",
                "user_message": "fix the flaky test",
                "conversation_history": [
                    {"role": "user", "content": "HISTORY_SENTINEL earlier prompt"},
                    {"role": "assistant", "content": "HISTORY_SENTINEL earlier answer"}
                ],
                "is_first_turn": false,
                "model": "hermes-4",
                "platform": "cli",
                "parent_session_id": "",
                "sender_id": ""
            }
        });
        shape_hermes_payload("user_prompt_submit", &mut payload);
        let text = serde_json::to_string(&payload).expect("json");
        assert!(
            !text.contains("HISTORY_SENTINEL"),
            "history dropped: {text}"
        );
        assert_eq!(payload["prompt"].as_str(), Some("fix the flaky test"));
        assert_eq!(payload["session_id"].as_str(), Some("ses-1"));
        // The docs-newer `profile` key is tolerated (passthrough), as is a
        // checkout that predates it.
        assert_eq!(payload["profile"].as_str(), Some("default"));
        assert_eq!(payload["extra"]["model"].as_str(), Some("hermes-4"));
        assert_eq!(payload["extra"]["turn_id"].as_str(), Some("turn-1"));

        // Parts-form prompt (multimodal turn): text parts joined, image dropped.
        let mut parts_payload = json!({
            "hook_event_name": "pre_llm_call",
            "session_id": "ses-2",
            "extra": {
                "user_message": [
                    {"type": "text", "text": "describe this"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,xx"}},
                    {"type": "input_text", "input_text": "carefully"}
                ],
                "conversation_history": ["HISTORY_SENTINEL"]
            }
        });
        shape_hermes_payload("user_prompt_submit", &mut parts_payload);
        assert_eq!(
            parts_payload["prompt"].as_str(),
            Some("describe this\ncarefully")
        );
        assert!(!serde_json::to_string(&parts_payload)
            .unwrap()
            .contains("HISTORY_SENTINEL"));

        // Image-only turn: no prompt key, still no history.
        let mut image_only = json!({
            "session_id": "ses-3",
            "extra": {
                "user_message": [{"type": "image", "image": "data:image/png;base64,xx"}],
                "conversation_history": ["HISTORY_SENTINEL"]
            }
        });
        shape_hermes_payload("user_prompt_submit", &mut image_only);
        assert!(image_only.get("prompt").is_none());
        assert!(!serde_json::to_string(&image_only)
            .unwrap()
            .contains("HISTORY_SENTINEL"));

        // Non-prompt events are never shaped.
        let mut stop = json!({"session_id": "ses-1", "extra": {"completed": true}});
        let before = stop.clone();
        shape_hermes_payload("stop", &mut stop);
        assert_eq!(stop, before);
    }

    #[test]
    fn hermes_finalize_payload_finalizes_the_ending_session() {
        // Gateway /new: on_session_finalize names the ENDING session in
        // session_id; old/new ids ride extra. The new session that has just
        // begun must never be closed by it.
        let payload = json!({
            "hook_event_name": "on_session_finalize",
            "session_id": "ses-OLD",
            "cwd": "/home/user/project",
            "extra": {
                "reason": "new_session",
                "old_session_id": "ses-OLD",
                "new_session_id": "ses-NEW",
                "platform": "cli"
            }
        });
        assert_eq!(
            digest_delivery::session_id_from_payload(&payload).as_deref(),
            Some("ses-OLD"),
            "the ending session is the payload's session_id"
        );
        let mut shaped = payload.clone();
        shape_hermes_payload("session_end", &mut shaped);
        assert_eq!(shaped, payload, "finalize payloads are bounded already");
    }

    #[test]
    fn hermes_context_json_envelope_is_the_native_injection_shape() {
        let quirk = quirk_any("hermes").expect("hermes");
        assert_eq!(quirk.injection, Injection::ContextJson);
        let envelope = context_json_envelope("DIGEST BODY");
        assert_eq!(envelope, json!({ "context": "DIGEST BODY" }));
        // The envelope hermes parses on pre_llm_call stdout: a dict with a
        // non-empty string `context` key (agent/shell_hooks.py _parse_response).
        let text = serde_json::to_string(&envelope).expect("json");
        let parsed: Value = serde_json::from_str(&text).expect("round-trip");
        assert!(parsed["context"]
            .as_str()
            .is_some_and(|c| !c.trim().is_empty()));
    }

    #[test]
    fn hermes_turn_outcome_flags_failed_and_interrupted_evidence() {
        let hermes = quirk_any("hermes").expect("hermes");
        let cursor = quirk_any("cursor").expect("cursor");
        // Clean turn: no suffix.
        assert!(hermes_turn_outcome(
            hermes,
            &json!({"extra": {"completed": true, "failed": false, "interrupted": false}})
        )
        .is_none());
        // Failed turn.
        let failed = hermes_turn_outcome(
            hermes,
            &json!({"extra": {"completed": false, "failed": true, "interrupted": false, "turn_exit_reason": "error"}}),
        )
        .expect("failed outcome");
        assert!(failed.contains("failed=true"), "{failed}");
        assert!(failed.contains("reason=error"), "{failed}");
        // Interrupted turn.
        let interrupted = hermes_turn_outcome(
            hermes,
            &json!({"extra": {"completed": false, "failed": false, "interrupted": true, "turn_exit_reason": "user_interrupt"}}),
        )
        .expect("interrupted outcome");
        assert!(interrupted.contains("interrupted=true"), "{interrupted}");
        // Iteration-limit exit with no flags still keeps its reason.
        let limited = hermes_turn_outcome(
            hermes,
            &json!({"extra": {"completed": false, "turn_exit_reason": "max_iterations"}}),
        )
        .expect("reason-only outcome");
        assert!(limited.contains("reason=max_iterations"), "{limited}");
        // The suffix is hermes-scoped.
        assert!(hermes_turn_outcome(cursor, &json!({"extra": {"failed": true}})).is_none());
    }

    #[test]
    fn hermes_delegated_child_markers() {
        let hermes = quirk_any("hermes").expect("hermes");
        let cursor = quirk_any("cursor").expect("cursor");
        // tools/delegate_tool.py: children run with platform="subagent" and
        // a stamped parent_session_id; either marker scopes the payload.
        assert!(hermes_delegated_child(
            hermes,
            &json!({"extra": {"platform": "subagent"}})
        ));
        assert!(hermes_delegated_child(
            hermes,
            &json!({"extra": {"platform": "cli", "parent_session_id": "parent-1"}})
        ));
        assert!(!hermes_delegated_child(
            hermes,
            &json!({"extra": {"platform": "cli", "parent_session_id": ""}})
        ));
        assert!(!hermes_delegated_child(
            hermes,
            &json!({"extra": {"platform": "telegram"}})
        ));
        assert!(!hermes_delegated_child(hermes, &json!({})));
        // The markers are hermes-scoped — no other harness is affected.
        assert!(!hermes_delegated_child(
            cursor,
            &json!({"extra": {"platform": "subagent"}})
        ));
    }

    #[test]
    fn hermes_terminal_cwd_resolves_project() {
        let _guard = crate::test_env::env_lock();
        let project = tempfile::tempdir().expect("project");
        local_store::init_skeleton(project.path(), "p-test", "proj", "local").expect("skeleton");
        let quirk = quirk_any("hermes").expect("hermes");
        let prior = std::env::var_os("TERMINAL_CWD");
        // SAFETY: serialized by the shared test env lock.
        unsafe { std::env::set_var("TERMINAL_CWD", project.path()) };
        let found = hermes_terminal_project(quirk).map(|p| p.canonicalize().expect("canonical"));
        // Non-hermes quirks never consult TERMINAL_CWD.
        let cursor = hermes_terminal_project(quirk_any("cursor").expect("cursor"));
        match prior {
            Some(value) => unsafe { std::env::set_var("TERMINAL_CWD", value) },
            None => unsafe { std::env::remove_var("TERMINAL_CWD") },
        }
        assert_eq!(
            found,
            Some(project.path().canonicalize().expect("canonical")),
            "gateway-configured workdir resolves the project"
        );
        assert!(cursor.is_none());
    }

    #[test]
    fn hermes_shaped_prompt_capture_stores_prompt_not_history() {
        let project = tempfile::tempdir().expect("project");
        local_store::init_skeleton(project.path(), "p-test", "proj", "local").expect("skeleton");
        let quirk = quirk_any("hermes").expect("hermes");
        let mut payload = json!({
            "hook_event_name": "pre_llm_call",
            "session_id": "ses-1",
            "cwd": project.path(),
            "extra": {
                "user_message": "actually, use the staging bucket instead",
                "conversation_history": [{"role": "user", "content": "HISTORY_SENTINEL"}],
                "is_first_turn": false,
                "model": "hermes-4",
                "platform": "cli"
            }
        });
        shape_hermes_payload("user_prompt_submit", &mut payload);
        assert_eq!(
            capture_observation(quirk, "user_prompt_submit", project.path(), &payload)
                .expect("capture"),
            0
        );
        let rows = stateroot_core::observations::load_spool(project.path());
        assert_eq!(rows.len(), 1);
        assert!(rows[0].text.contains("staging bucket"));
        assert!(!rows[0].text.contains("HISTORY_SENTINEL"));
        assert_eq!(rows[0].session_id.as_deref(), Some("ses-1"));
        assert_eq!(rows[0].session_identity.as_deref(), Some("native"));
        // Correction hinting works on the flattened prompt.
        assert_eq!(rows[0].kind_hint.as_deref(), Some("correction"));
        // The archived source payload carries no conversation history either.
        let record = stateroot_core::observations::archive_lookup(
            project.path(),
            rows[0].capture_id.as_deref().unwrap(),
        )
        .unwrap();
        let serialized = serde_json::to_string(&record).unwrap();
        assert!(!serialized.contains("HISTORY_SENTINEL"));
        assert!(serialized.contains("staging bucket"));
    }

    #[tokio::test]
    async fn hermes_child_turn_checkpoint_never_enqueues_boundary_work() {
        let project = tempfile::tempdir().expect("project");
        local_store::init_skeleton(project.path(), "p-test", "proj", "local").expect("skeleton");
        let home = tempfile::tempdir().expect("home");
        let ctx = Ctx {
            cwd: project.path().to_path_buf(),
            config_dir: home.path().to_path_buf(),
            config: stateroot_core::config::AppConfig::default(),
        };
        let quirk = quirk_any("hermes").expect("hermes");
        let journal_dir = project.path().join(".stateroot/local/finalize-journal");
        let count_jobs = || -> usize {
            std::fs::read_dir(&journal_dir)
                .map(|rd| {
                    rd.flatten()
                        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
                        .count()
                })
                .unwrap_or(0)
        };

        // A delegated child's on_session_end (turn finalization with
        // platform="subagent") checkpoints but never enqueues boundary work.
        let child_payload = json!({
            "hook_event_name": "on_session_end",
            "session_id": "child-ses-1",
            "cwd": project.path(),
            "extra": {
                "platform": "subagent",
                "parent_session_id": "parent-ses-1",
                "completed": true,
                "interrupted": false,
                "model": "hermes-4",
                "turn_id": "t-1"
            }
        });
        let code = checkpoint_from_spool(&ctx, quirk, "stop", project.path(), &child_payload)
            .await
            .expect("child stop");
        assert_eq!(code, 0);
        assert_eq!(count_jobs(), 0, "child never enqueues boundary jobs");

        // The parent's own turn-end DOES enqueue — turn checkpoints are not
        // dropped evidence, and real sessions keep their boundary job.
        let parent_payload = json!({
            "hook_event_name": "on_session_end",
            "session_id": "parent-ses-1",
            "cwd": project.path(),
            "extra": {
                "platform": "cli",
                "parent_session_id": "",
                "completed": true,
                "interrupted": false,
                "turn_id": "t-2"
            }
        });
        checkpoint_from_spool(&ctx, quirk, "stop", project.path(), &parent_payload)
            .await
            .expect("parent stop");
        assert_eq!(count_jobs(), 1, "parent turn enqueues one boundary job");
    }

    // ---- Antigravity native contract regressions -------------------------

    fn journal_jobs(project: &Path) -> Vec<Value> {
        let journal_dir = project.join(".stateroot/local/finalize-journal");
        std::fs::read_dir(&journal_dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .filter_map(|e| serde_json::from_str(&std::fs::read_to_string(e.path()).ok()?).ok())
            .collect()
    }

    fn episodic_notes(project: &Path) -> String {
        std::fs::read_to_string(project.join(".stateroot/memories/episodic.jsonl"))
            .unwrap_or_default()
    }

    #[test]
    fn antigravity_envelope_is_the_native_injectsteps_shape() {
        let digest = "persona line\nObjective: ship the hooks";
        let text = serde_json::to_string(&antigravity_envelope(digest)).expect("serialize");
        // Exact parseable output: one systemMessage step carrying the digest.
        let parsed: Value = serde_json::from_str(&text).expect("parseable JSON");
        let steps = parsed["injectSteps"].as_array().expect("injectSteps array");
        assert_eq!(steps.len(), 1, "{text}");
        assert_eq!(
            steps[0]["systemMessage"]["systemMessage"],
            json!(digest),
            "{text}"
        );
        // The documented shape only — no Claude/Cursor envelope leaks in.
        assert!(parsed.get("hookSpecificOutput").is_none(), "{text}");
        assert!(parsed.get("additional_context").is_none(), "{text}");
        // Unrelated harnesses keep their own channels.
        assert_eq!(
            quirk_any("claude-code").unwrap().injection,
            Injection::StdoutJson
        );
        assert_eq!(
            quirk_any("cursor").unwrap().injection,
            Injection::CursorJson
        );
        assert_eq!(
            quirk_any("gemini-cli").unwrap().injection,
            Injection::StdoutText
        );
        assert_eq!(quirk_any("kimi").unwrap().injection, Injection::StdoutText);
    }

    #[test]
    fn preinvocation_mid_turn_gating() {
        // SessionStart payloads carry no invocationNum → a real boundary.
        assert!(!preinvocation_mid_turn(&json!({})));
        // Legacy hosts without SessionStart open with invocationNum 0.
        assert!(!preinvocation_mid_turn(&json!({"invocationNum": 0})));
        // Every later model invocation is mid-turn noise.
        assert!(preinvocation_mid_turn(&json!({"invocationNum": 1})));
        assert!(preinvocation_mid_turn(&json!({"invocationNum": 19})));
        // Malformed values degrade toward treating the event as a boundary
        // (the scheduler dedupes repeats) rather than dropping a real start.
        assert!(!preinvocation_mid_turn(&json!({"invocationNum": "3"})));
        assert!(!preinvocation_mid_turn(&json!({"invocationNum": -1})));
        assert!(!preinvocation_mid_turn(&json!({"invocationNum": 1.5})));
    }

    #[test]
    fn workspace_paths_project_routing() {
        let base = tempfile::tempdir().expect("base");
        // Spaces and Unicode in mounted workspace names.
        let other = base.path().join("plain workspace");
        std::fs::create_dir(&other).expect("other");
        let project = base.path().join("projet étendu");
        std::fs::create_dir(&project).expect("project");
        local_store::init_skeleton(&project, "p-test", "proj", "local").expect("skeleton");
        let missing = base.path().join("not-here");
        // Multiple roots: the project may be any entry (serde_json escapes
        // the paths — never hand-built JSON).
        let payload = json!({
            "workspacePaths": [
                missing.to_string_lossy(),
                other.to_string_lossy(),
                project.to_string_lossy(),
            ]
        });
        let dir = payload_project_dir(&payload).expect("dir");
        assert_eq!(dir.canonicalize().unwrap(), project.canonicalize().unwrap());
        assert!(find_project_root(&dir).is_some());
        // Without any project, the first existing workspace attaches.
        let payload =
            json!({"workspacePaths": [other.to_string_lossy(), missing.to_string_lossy()]});
        let dir = payload_project_dir(&payload).expect("dir");
        assert_eq!(dir.canonicalize().unwrap(), other.canonicalize().unwrap());
        // Garbage degrades to None, never a guess.
        assert!(payload_project_dir(&json!({"workspacePaths": 42})).is_none());
        assert!(payload_project_dir(&json!({"workspacePaths": []})).is_none());
        assert!(payload_project_dir(&json!({"workspacePaths": ["relative/dir"]})).is_none());
        assert!(
            payload_project_dir(&json!({"workspacePaths": ["/definitely/not/here"]})).is_none()
        );
    }

    #[test]
    fn workspace_paths_windows_json_escaping_round_trips() {
        // A Windows-shaped path must survive the JSON round-trip exactly
        // (serde_json does the escaping; hand-built JSON corrupted these).
        let win = r"C:\Users\Usama\work\projet étendu";
        let text = serde_json::to_string(&json!({"workspacePaths": [win]})).expect("serialize");
        let parsed: Value = serde_json::from_str(&text).expect("parse");
        assert_eq!(parsed["workspacePaths"][0], json!(win));
        // A path that does not exist on this host degrades to None cleanly.
        assert!(payload_project_dir(&parsed).is_none());
    }

    #[tokio::test]
    async fn antigravity_stop_not_fully_idle_defers_finalize_but_keeps_evidence() {
        let project = tempfile::tempdir().expect("project");
        local_store::init_skeleton(project.path(), "p-test", "proj", "local").expect("skeleton");
        let home = tempfile::tempdir().expect("home");
        let ctx = Ctx {
            cwd: project.path().to_path_buf(),
            config_dir: home.path().to_path_buf(),
            config: stateroot_core::config::AppConfig::default(),
        };
        let quirk = quirk_any("antigravity").expect("antigravity");
        let payload = json!({
            "conversationId": "conv-nonidle",
            "executionNum": 1,
            "terminationReason": "model_stop",
            "fullyIdle": false,
            "transcriptPath": "/tmp/transcript.jsonl",
            "event_id": "stop-nonidle-1",
        });
        let code = checkpoint_from_spool(&ctx, quirk, "stop", project.path(), &payload)
            .await
            .expect("stop");
        assert_eq!(code, 0);
        // Still-running background work is not sealed as a completed session.
        assert!(
            journal_jobs(project.path()).is_empty(),
            "non-idle stop must not enqueue a boundary job"
        );
        // Evidence stays durable and honest about the termination state.
        let notes = episodic_notes(project.path());
        assert!(notes.contains("stop via antigravity hook"), "{notes}");
        assert!(notes.contains("fullyIdle=false"), "{notes}");
        assert!(notes.contains("terminationReason=model_stop"), "{notes}");
        assert!(!notes.contains("successful"), "{notes}");
    }

    #[tokio::test]
    async fn antigravity_idle_error_stop_enqueues_once_per_occurrence() {
        let project = tempfile::tempdir().expect("project");
        local_store::init_skeleton(project.path(), "p-test", "proj", "local").expect("skeleton");
        let home = tempfile::tempdir().expect("home");
        let ctx = Ctx {
            cwd: project.path().to_path_buf(),
            config_dir: home.path().to_path_buf(),
            config: stateroot_core::config::AppConfig::default(),
        };
        let quirk = quirk_any("antigravity").expect("antigravity");
        let transcript =
            "/home/u/.gemini/antigravity/brain/conv-err/.system_generated/logs/transcript.jsonl";
        let payload = json!({
            "conversationId": "conv-err",
            "terminationReason": "error",
            "error": "model exploded: quota",
            "fullyIdle": true,
            "transcriptPath": transcript,
            "event_id": "stop-err-1",
        });
        for _ in 0..2 {
            // Replay of the same boundary occurrence.
            let code = checkpoint_from_spool(&ctx, quirk, "stop", project.path(), &payload)
                .await
                .expect("stop");
            assert_eq!(code, 0);
        }
        // Abnormal-but-idle stops are retained through the durable journal —
        // exactly once per boundary occurrence.
        let jobs = journal_jobs(project.path());
        assert_eq!(jobs.len(), 1, "replay dedupes by occurrence: {jobs:?}");
        assert_eq!(jobs[0]["transcript"], json!(transcript));
        let notes = episodic_notes(project.path());
        assert!(notes.contains("terminationReason=error"), "{notes}");
        assert!(notes.contains("fullyIdle=true"), "{notes}");
        assert!(notes.contains("error=model exploded: quota"), "{notes}");
    }

    #[tokio::test]
    async fn antigravity_abnormal_stop_without_idle_state_still_enqueues() {
        let project = tempfile::tempdir().expect("project");
        local_store::init_skeleton(project.path(), "p-test", "proj", "local").expect("skeleton");
        let home = tempfile::tempdir().expect("home");
        let ctx = Ctx {
            cwd: project.path().to_path_buf(),
            config_dir: home.path().to_path_buf(),
            config: stateroot_core::config::AppConfig::default(),
        };
        let quirk = quirk_any("antigravity").expect("antigravity");
        // An interrupted stop whose fullyIdle never arrived: absent is not
        // "still running" — the evidence must not be discarded.
        let payload = json!({
            "conversationId": "conv-maxsteps",
            "terminationReason": "max_steps_exceeded",
            "event_id": "stop-max-1",
        });
        let code = checkpoint_from_spool(&ctx, quirk, "stop", project.path(), &payload)
            .await
            .expect("stop");
        assert_eq!(code, 0);
        assert_eq!(journal_jobs(project.path()).len(), 1);
        let notes = episodic_notes(project.path());
        assert!(
            notes.contains("terminationReason=max_steps_exceeded"),
            "{notes}"
        );
    }

    #[tokio::test]
    async fn antigravity_stop_malformed_fields_degrade_to_finalize() {
        let project = tempfile::tempdir().expect("project");
        local_store::init_skeleton(project.path(), "p-test", "proj", "local").expect("skeleton");
        let home = tempfile::tempdir().expect("home");
        let ctx = Ctx {
            cwd: project.path().to_path_buf(),
            config_dir: home.path().to_path_buf(),
            config: stateroot_core::config::AppConfig::default(),
        };
        let quirk = quirk_any("antigravity").expect("antigravity");
        // Wrong-typed fields: not an explicit "still running" signal, so the
        // boundary proceeds and nothing panics.
        let payload = json!({
            "conversationId": "conv-malformed",
            "fullyIdle": "no",
            "terminationReason": 7,
            "event_id": "stop-mal-1",
        });
        let code = checkpoint_from_spool(&ctx, quirk, "stop", project.path(), &payload)
            .await
            .expect("stop");
        assert_eq!(code, 0);
        assert_eq!(journal_jobs(project.path()).len(), 1);
    }

    // -----------------------------------------------------------------
    // M3 delivery-structure contract: silent decisions build NO full
    // context, a full delivery builds it AT MOST once, and session
    // maintenance is eligible at the boundary whether or not output
    // printed. Measured by the thread-local counter seams, never timing.
    // -----------------------------------------------------------------

    /// Hermetic resume_output fixture: temp home/config/project, cursor
    /// quirk (native JSON injection, session_start prints+marks).
    struct DeliveryFixture {
        _home: tempfile::TempDir,
        _config: tempfile::TempDir,
        project: tempfile::TempDir,
        ctx: Ctx,
        prior_home: Option<std::ffi::OsString>,
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    impl DeliveryFixture {
        fn new() -> Self {
            let guard = crate::test_env::env_lock();
            let home = tempfile::tempdir().expect("home");
            let config = tempfile::tempdir().expect("config");
            let project = tempfile::tempdir().expect("project");
            local_store::init_skeleton(project.path(), "p-test", "proj", "local")
                .expect("skeleton");
            std::fs::write(
                config
                    .path()
                    .join(super::super::persona::PERSONA_CACHE_FILE),
                "## Persona\n\nYou are YinYue.\n",
            )
            .expect("persona");
            let prior_home = std::env::var_os("STATEROOT_TEST_HOME");
            unsafe {
                std::env::set_var("STATEROOT_TEST_HOME", home.path());
            }
            let ctx = Ctx {
                cwd: project.path().to_path_buf(),
                config_dir: config.path().to_path_buf(),
                config: stateroot_core::config::AppConfig::default(),
            };
            reset_delivery_counters();
            Self {
                _home: home,
                _config: config,
                project,
                ctx,
                prior_home,
                _guard: guard,
            }
        }

        fn payload(&self) -> Value {
            json!({"session_id": "m3-counter-fixture", "cwd": self.project.path()})
        }
    }

    impl Drop for DeliveryFixture {
        fn drop(&mut self) {
            unsafe {
                match &self.prior_home {
                    Some(prior) => std::env::set_var("STATEROOT_TEST_HOME", prior),
                    None => std::env::remove_var("STATEROOT_TEST_HOME"),
                }
            }
        }
    }

    #[tokio::test]
    async fn full_delivery_builds_context_at_most_once() {
        let fixture = DeliveryFixture::new();
        let quirk = quirk_any("cursor").expect("cursor quirk");
        resume_output(
            &fixture.ctx,
            quirk,
            "session_start",
            fixture.project.path(),
            &fixture.payload(),
        )
        .await
        .expect("resume_output");
        assert_eq!(
            observed_digest_builds(),
            1,
            "a full delivery builds the full context AT MOST once"
        );
    }

    #[tokio::test]
    async fn silent_repeat_builds_no_context() {
        let fixture = DeliveryFixture::new();
        let quirk = quirk_any("cursor").expect("cursor quirk");
        let payload = fixture.payload();
        // First delivery settles the session.
        resume_output(
            &fixture.ctx,
            quirk,
            "session_start",
            fixture.project.path(),
            &payload,
        )
        .await
        .expect("first");
        reset_delivery_counters();
        // The unchanged repeat is deduped to silent — no build at all.
        resume_output(
            &fixture.ctx,
            quirk,
            "session_start",
            fixture.project.path(),
            &payload,
        )
        .await
        .expect("repeat");
        assert_eq!(
            observed_digest_builds(),
            0,
            "a silent decision must perform ZERO full digest builds"
        );
    }

    #[tokio::test]
    async fn silent_repeat_still_runs_session_maintenance() {
        let fixture = DeliveryFixture::new();
        let quirk = quirk_any("cursor").expect("cursor quirk");
        let payload = fixture.payload();
        resume_output(
            &fixture.ctx,
            quirk,
            "session_start",
            fixture.project.path(),
            &payload,
        )
        .await
        .expect("first");
        reset_delivery_counters();
        resume_output(
            &fixture.ctx,
            quirk,
            "session_start",
            fixture.project.path(),
            &payload,
        )
        .await
        .expect("repeat");
        assert_eq!(
            observed_maintenance_runs(),
            1,
            "a silent session_start must still run its boundary maintenance"
        );
    }
}

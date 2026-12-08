//! Todo federation — harness todo lists as first-class state.
//!
//! Plan-bound todos live inside a Cursor plan file's frontmatter `todos:`
//! and drive deterministic plan completion. Standalone todos are session
//! working lists (Claude `TodoWrite`, Kimi `TodoList`, Codex `update_plan`,
//! Cursor `TodoWrite` not in a plan file) — visibility only, never plan
//! status. No heuristic linking: `plan_id` is set only when the harness
//! structurally binds the list to a plan.
//!
//! One record per (harness, session) at `.stateroot/todos/<harness>/<session>.json`.
//! Last-list-wins per session: kimi/codex replace; cursor merge-form merges
//! by `id`. Jsonl sources replay only a tail, never the whole transcript.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::local_store::{self, now_rfc3339};
use crate::path_identity;

/// Schema tag on a todo record.
pub const SCHEMA_TODO_V1: &str = "stateroot.todo.v1";
/// Todos dir, relative to `.stateroot/`.
pub const TODOS_REL: &str = "todos";
/// Tail window for jsonl replay (bytes).
const JSONL_TAIL: usize = 512 * 1024;
/// Head window for session meta / cwd (bytes).
const JSONL_HEAD: usize = 16 * 1024;

/// One item in a federated todo list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    /// Harness-native key, verbatim (cursor `id`, kimi `title`, claude
    /// `content`, codex `step`).
    pub key: String,
    /// Display text.
    pub content: String,
    /// `pending`, `in_progress`, or `completed`.
    pub status: String,
}

/// One persisted (harness, session) record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TodoRecord {
    /// Schema tag.
    #[serde(default = "todo_schema")]
    pub schema_version: String,
    /// Canonical harness id.
    pub harness: String,
    /// Session (or plan-file) key.
    pub session_id: String,
    /// Set only when structurally bound to a plan (cursor frontmatter).
    pub plan_id: Option<String>,
    /// Current items.
    pub items: Vec<TodoItem>,
    /// Last write.
    pub updated_at: String,
    /// `observed · <source path>`.
    pub provenance: String,
}

fn todo_schema() -> String {
    SCHEMA_TODO_V1.to_string()
}

/// Outcome of one standalone federation pass.
#[derive(Debug, Default)]
pub struct TodoSyncReport {
    /// Records written or replaced.
    pub written: Vec<String>,
    /// Notes (skipped, parse gaps).
    pub notes: Vec<String>,
}

impl TodoSyncReport {
    /// True when nothing happened.
    pub fn is_quiet(&self) -> bool {
        self.written.is_empty() && self.notes.is_empty()
    }
}

fn todos_dir(project_dir: &Path) -> PathBuf {
    local_store::root(project_dir).join(TODOS_REL)
}

fn record_path(project_dir: &Path, harness: &str, session_key: &str) -> PathBuf {
    todos_dir(project_dir)
        .join(sanitize_key(harness))
        .join(format!("{}.json", sanitize_key(session_key)))
}

/// Filesystem-safe key (Windows-hostile `:` `*` etc. folded).
pub fn sanitize_key(raw: &str) -> String {
    let mapped: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = mapped.trim_matches('-');
    if trimmed.is_empty() {
        "session".to_string()
    } else {
        trimmed.chars().take(120).collect()
    }
}

fn normalize_status(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "completed" | "complete" | "done" => "completed".into(),
        "in_progress" | "in-progress" | "inprogress" => "in_progress".into(),
        "pending" | "todo" | "not_started" => "pending".into(),
        "" => "pending".into(),
        other => other.to_string(),
    }
}

/// True when every item is `completed` and the list is non-empty.
pub fn all_completed(items: &[TodoItem]) -> bool {
    !items.is_empty() && items.iter().all(|item| item.status == "completed")
}

/// `(completed, total)` for a plan-bound record, when any.
pub fn plan_todo_progress(project_dir: &Path, plan_id: &str) -> Option<(usize, usize)> {
    let record = load_plan_bound(project_dir, plan_id)?;
    if record.items.is_empty() {
        return None;
    }
    let done = record
        .items
        .iter()
        .filter(|item| item.status == "completed")
        .count();
    Some((done, record.items.len()))
}

fn load_plan_bound(project_dir: &Path, plan_id: &str) -> Option<TodoRecord> {
    let dir = todos_dir(project_dir);
    let Ok(harnesses) = std::fs::read_dir(&dir) else {
        return None;
    };
    for harness in harnesses.flatten() {
        let Ok(files) = std::fs::read_dir(harness.path()) else {
            continue;
        };
        for file in files.flatten() {
            let Ok(text) = std::fs::read_to_string(file.path()) else {
                continue;
            };
            let Ok(record) = serde_json::from_str::<TodoRecord>(&text) else {
                continue;
            };
            if record.plan_id.as_deref() == Some(plan_id) {
                return Some(record);
            }
        }
    }
    None
}

fn write_record(project_dir: &Path, record: &TodoRecord) -> Result<PathBuf, String> {
    let path = record_path(project_dir, &record.harness, &record.session_id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create todos dir: {e}"))?;
    }
    let json = serde_json::to_string_pretty(record).map_err(|e| e.to_string())?;
    std::fs::write(&path, format!("{json}\n")).map_err(|e| format!("write todo record: {e}"))?;
    Ok(path)
}

fn load_record(project_dir: &Path, harness: &str, session_key: &str) -> Option<TodoRecord> {
    let text = std::fs::read_to_string(record_path(project_dir, harness, session_key)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Replace the session list (kimi / codex / cursor full rewrite).
pub fn replace_list(
    project_dir: &Path,
    harness: &str,
    session_id: &str,
    items: Vec<TodoItem>,
    provenance: &str,
    plan_id: Option<String>,
) -> Result<TodoRecord, String> {
    let record = TodoRecord {
        schema_version: SCHEMA_TODO_V1.into(),
        harness: harness.to_string(),
        session_id: session_id.to_string(),
        plan_id,
        items,
        updated_at: now_rfc3339(),
        provenance: format!("observed · {provenance}"),
    };
    write_record(project_dir, &record)?;
    Ok(record)
}

/// Merge incoming items by `key` (cursor merge-form). Existing content is
/// kept when the incoming item omits it.
pub fn merge_by_id(
    project_dir: &Path,
    harness: &str,
    session_id: &str,
    incoming: Vec<TodoItem>,
    provenance: &str,
) -> Result<TodoRecord, String> {
    let mut record = load_record(project_dir, harness, session_id).unwrap_or(TodoRecord {
        schema_version: SCHEMA_TODO_V1.into(),
        harness: harness.to_string(),
        session_id: session_id.to_string(),
        plan_id: None,
        items: Vec::new(),
        updated_at: now_rfc3339(),
        provenance: String::new(),
    });
    for item in incoming {
        if let Some(existing) = record.items.iter_mut().find(|row| row.key == item.key) {
            existing.status = item.status;
            if !item.content.is_empty() {
                existing.content = item.content;
            }
        } else {
            record.items.push(item);
        }
    }
    record.updated_at = now_rfc3339();
    record.provenance = format!("observed · {provenance}");
    write_record(project_dir, &record)?;
    Ok(record)
}

/// Write a plan-bound record from Cursor frontmatter (replace, structural bind).
pub fn upsert_plan_bound(
    project_dir: &Path,
    session_key: &str,
    plan_id: &str,
    items: Vec<TodoItem>,
    source: &Path,
) -> Result<TodoRecord, String> {
    replace_list(
        project_dir,
        "cursor",
        session_key,
        items,
        &source.to_string_lossy(),
        Some(plan_id.to_string()),
    )
}

// ---------------------------------------------------------------------
// verified session-to-plan bindings
// ---------------------------------------------------------------------
//
// When a harness receives a plan-bearing handoff (digest delivery marks the
// receipt), the (harness, session) pair binds to that plan. Todo updates
// from Codex/Kimi/Claude then attach to the plan STRUCTURALLY — never by
// inferring plan membership from task wording.

/// Bindings dir, relative to `.stateroot/`.
pub const BINDINGS_REL: &str = "plan-bindings";
/// Schema tag on a binding record.
pub const SCHEMA_BINDING_V1: &str = "stateroot.plan-binding.v1";

/// One verified session-to-plan binding.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PlanBinding {
    pub schema_version: String,
    pub harness: String,
    pub session_id: String,
    pub plan_id: String,
    pub bound_at: String,
    /// Where the binding was verified (`hook-delivery` | `resume`).
    pub source: String,
    /// Checkout owning current routing; absent legacy bindings are history in forks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout: Option<String>,
}

fn binding_checkout(project: &Path) -> Result<String, String> {
    if local_store::fork_context(project)
        .is_some_and(|context| context.schema != "stateroot.fork-context.v1")
    {
        return Err(
            "unsupported fork context; current session routing cannot be established".into(),
        );
    }
    let lineage =
        crate::roots::lineage_refname_checked(project).map_err(|error| error.to_string())?;
    if let Some(fork) = lineage.strip_prefix(crate::roots::FORKS_REF_PREFIX) {
        return Ok(fork.into());
    }
    if let Ok(repo) = git2::Repository::open(project) {
        if repo.is_worktree()
            && repo
                .path()
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    repo.refname_to_id(&format!("{}{name}", crate::roots::FORKS_REF_PREFIX))
                        .is_ok()
                })
        {
            return Err(
                "StateRoot fork context unavailable; current session routing cannot be established"
                    .into(),
            );
        }
    }
    Ok("trunk".into())
}

pub(crate) fn current_binding_path(path: &str) -> bool {
    let parts: Vec<_> = path.split('/').collect();
    matches!(parts.as_slice(), [".stateroot", "plan-bindings", harness, file] if *harness != "history" && !harness.is_empty() && file.ends_with(".json"))
}

pub(crate) fn binding_history_path(bytes: &[u8]) -> String {
    format!(
        ".stateroot/plan-bindings/history/{}.json",
        blake3::hash(bytes).to_hex()
    )
}

fn preserve_binding_bytes(project: &Path, bytes: &[u8]) -> Result<(), String> {
    let relative = binding_history_path(bytes);
    let path = project.join(&relative);
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|error| error.to_string())?;
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(mut file) => {
            use std::io::Write;
            file.write_all(bytes)
                .and_then(|()| file.sync_all())
                .map_err(|error| error.to_string())?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            if std::fs::read(path).map_err(|error| error.to_string())? != bytes {
                return Err("binding history identity conflict".into());
            }
        }
        Err(error) => return Err(error.to_string()),
    }
    local_store::report_written(project, relative.strip_prefix(".stateroot/").unwrap());
    Ok(())
}

fn binding_path(project_dir: &Path, harness: &str, session_id: &str) -> PathBuf {
    local_store::root(project_dir)
        .join(BINDINGS_REL)
        .join(sanitize_key(harness))
        .join(format!("{}.json", sanitize_key(session_id)))
}

/// Record (or refresh) a binding. Only approved/active plans bind — a
/// verified binding must point at executable work.
pub fn record_binding(
    project_dir: &Path,
    harness: &str,
    session_id: &str,
    plan_id: &str,
    source: &str,
) -> Result<PlanBinding, String> {
    let _guard = crate::plans::write_guard(project_dir)?;
    write_binding(project_dir, harness, session_id, plan_id, source)
}

/// A hook can attach an unassigned session to a delivered plan. Its project
/// digest does not reassign an existing open session.
pub fn record_initial_binding(
    project_dir: &Path,
    harness: &str,
    session_id: &str,
    plan_id: &str,
    source: &str,
) -> Result<(), String> {
    let _guard = crate::plans::write_guard(project_dir)?;
    if bound_plan_id(project_dir, harness, session_id).is_some() {
        return Ok(());
    }
    write_binding(project_dir, harness, session_id, plan_id, source).map(|_| ())
}

fn write_binding(
    project_dir: &Path,
    harness: &str,
    session_id: &str,
    plan_id: &str,
    source: &str,
) -> Result<PlanBinding, String> {
    let Some((meta, _)) = crate::plans::load(project_dir, plan_id) else {
        return Err(format!("cannot bind to unknown plan `{plan_id}`"));
    };
    if !matches!(
        meta.status(),
        crate::plans::PlanStatus::Approved | crate::plans::PlanStatus::Active
    ) {
        return Err(format!(
            "cannot bind session to plan {plan_id} (status {})",
            meta.status
        ));
    }
    let binding = PlanBinding {
        schema_version: SCHEMA_BINDING_V1.into(),
        harness: harness.to_string(),
        session_id: session_id.to_string(),
        plan_id: plan_id.to_string(),
        bound_at: now_rfc3339(),
        source: source.to_string(),
        checkout: Some(binding_checkout(project_dir)?),
    };
    let path = binding_path(project_dir, harness, session_id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create bindings dir: {e}"))?;
    }
    let json = serde_json::to_string_pretty(&binding).map_err(|e| e.to_string())?;
    let bytes = format!("{json}\n");
    match std::fs::read(&path) {
        Ok(previous) => preserve_binding_bytes(project_dir, &previous)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("existing binding unreadable: {error}")),
    }
    preserve_binding_bytes(project_dir, bytes.as_bytes())?;
    crate::safe_io::atomic_replace(&path, bytes.as_bytes())
        .map_err(|e| format!("write binding: {e}"))?;
    local_store::report_written(
        project_dir,
        &format!(
            "{BINDINGS_REL}/{}/{}.json",
            sanitize_key(harness),
            sanitize_key(session_id)
        ),
    );
    Ok(binding)
}

/// The binding for one (harness, session), when it points at a still-open
/// plan. Stale bindings (plan done/abandoned) resolve to None.
pub fn bound_plan_id(project_dir: &Path, harness: &str, session_id: &str) -> Option<String> {
    let text = std::fs::read_to_string(binding_path(project_dir, harness, session_id)).ok()?;
    let binding: PlanBinding = serde_json::from_str(&text).ok()?;
    if binding.schema_version != SCHEMA_BINDING_V1 {
        return None;
    }
    let checkout = binding_checkout(project_dir).ok()?;
    if binding.harness != harness
        || binding.session_id != session_id
        || binding
            .checkout
            .as_ref()
            .is_some_and(|owner| *owner != checkout)
        || (binding.checkout.is_none() && local_store::fork_context(project_dir).is_some())
    {
        return None;
    }
    let (meta, _) = crate::plans::load(project_dir, &binding.plan_id)?;
    matches!(
        meta.status(),
        crate::plans::PlanStatus::Approved | crate::plans::PlanStatus::Active
    )
    .then_some(binding.plan_id)
}

/// Parse Cursor plan frontmatter `todos:` (real shape includes `isProject`).
pub fn parse_frontmatter_todos(text: &str) -> Vec<TodoItem> {
    let Some(yaml) = frontmatter_yaml(text) else {
        return Vec::new();
    };
    let Ok(value) = serde_yaml::from_str::<Value>(&yaml) else {
        return Vec::new();
    };
    let Some(todos) = value.get("todos").and_then(Value::as_array) else {
        return Vec::new();
    };
    todos.iter().filter_map(item_from_cursor_yaml).collect()
}

fn frontmatter_yaml(text: &str) -> Option<String> {
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    let mut body = String::new();
    for line in lines {
        if line.trim() == "---" {
            return Some(body);
        }
        body.push_str(line);
        body.push('\n');
    }
    None
}

fn item_from_cursor_yaml(value: &Value) -> Option<TodoItem> {
    let key = value
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let content = value
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let status = normalize_status(value.get("status").and_then(Value::as_str).unwrap_or(""));
    if key.is_empty() && content.is_empty() {
        return None;
    }
    Some(TodoItem {
        key: if key.is_empty() { content.clone() } else { key },
        content,
        status,
    })
}

fn items_from_cursor_input(input: &Value) -> Vec<TodoItem> {
    let Some(todos) = input.get("todos").and_then(Value::as_array) else {
        return Vec::new();
    };
    todos
        .iter()
        .filter_map(|value| {
            let key = value
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let content = value
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let status =
                normalize_status(value.get("status").and_then(Value::as_str).unwrap_or(""));
            if key.is_empty() && content.is_empty() {
                return None;
            }
            Some(TodoItem {
                key: if key.is_empty() { content.clone() } else { key },
                content,
                status,
            })
        })
        .collect()
}

fn cursor_merge_flag(input: &Value) -> bool {
    input.get("merge").and_then(Value::as_bool).unwrap_or(false)
}

/// True when this harness has a standalone todo source.
pub fn harness_has_sources(harness: &str) -> bool {
    matches!(
        harness,
        "cursor"
            | "claude"
            | "claude-code"
            | "codebuddy"
            | "commandcode"
            | "kimi"
            | "kimi-code"
            | "codex"
            | "dsh"
    )
}

/// Standalone pass for one harness (plan-bound Cursor todos are applied
/// from `plan_federation::sync_from`).
pub fn sync_from(home: &Path, project_dir: &Path, harness: &str) -> TodoSyncReport {
    match harness {
        "cursor" => sync_cursor_standalone(home, project_dir),
        "claude" | "claude-code" => sync_claude(home, project_dir),
        "codebuddy" => sync_codebuddy(home, project_dir),
        "commandcode" => sync_commandcode(home, project_dir),
        "kimi" | "kimi-code" => sync_kimi(home, project_dir),
        "codex" => sync_codex(home, project_dir),
        "dsh" => sync_dsh(home, project_dir),
        _ => TodoSyncReport::default(),
    }
}

fn sync_dsh(home: &Path, project_dir: &Path) -> TodoSyncReport {
    let mut report = TodoSyncReport::default();
    let (plain, compressed) = crate::transcripts::dsh::session_files(home);
    for path in plain.iter().chain(&compressed) {
        let Some(raw) = crate::transcripts::dsh::parse_session_file(path) else {
            report
                .notes
                .push(format!("dsh: unreadable session {}", path.display()));
            continue;
        };
        let Some(cwd) = raw.header.get("cwd").and_then(Value::as_str) else {
            continue;
        };
        if !crate::transcripts::cwd_matches(cwd, project_dir) {
            continue;
        }
        let Some(session_id) = raw.header.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(event) = raw
            .events
            .iter()
            .rev()
            .find(|event| event.get("type").and_then(Value::as_str) == Some("todo/write"))
        else {
            continue;
        };
        let Some(todos) = event.pointer("/data/todos").and_then(Value::as_array) else {
            report
                .notes
                .push(format!("dsh/{session_id}: malformed todo snapshot"));
            continue;
        };
        let items: Option<Vec<TodoItem>> = todos
            .iter()
            .map(|item| {
                let content = item.get("content")?.as_str()?.to_string();
                Some(TodoItem {
                    key: content.clone(),
                    content,
                    status: normalize_status(item.get("status")?.as_str()?),
                })
            })
            .collect();
        let Some(items) = items else {
            report.notes.push(format!(
                "dsh/{session_id}: malformed todo item (retained prior list)"
            ));
            continue;
        };
        let plan_id = bound_plan_id(project_dir, "dsh", session_id);
        if load_record(project_dir, "dsh", session_id)
            .is_some_and(|record| record.items == items && record.plan_id == plan_id)
        {
            continue;
        }
        let mut record = TodoRecord {
            schema_version: SCHEMA_TODO_V1.into(),
            harness: "dsh".into(),
            session_id: session_id.into(),
            plan_id,
            items,
            updated_at: event
                .get("time")
                .and_then(Value::as_i64)
                .and_then(chrono::DateTime::from_timestamp_millis)
                .map(|time| time.to_rfc3339())
                .unwrap_or_else(now_rfc3339),
            provenance: format!("observed · {}", path.display()),
        };
        // A torn/corrupt tail may omit a newer whole-list write. Retain the
        // last accepted list rather than replacing it with an older prefix.
        if let Some(previous) = load_record(project_dir, "dsh", session_id) {
            if (raw.torn || raw.truncated) && previous.updated_at > record.updated_at {
                report.notes.push(format!(
                    "dsh/{session_id}: incomplete source (retained newer list)"
                ));
                continue;
            }
            if previous.items == record.items {
                record.updated_at = previous.updated_at;
            }
        }
        match write_record(project_dir, &record) {
            Ok(_) => report
                .written
                .push(format!("dsh/{session_id} ({} items)", record.items.len())),
            Err(error) => report.notes.push(error),
        }
    }
    report
}

fn sync_cursor_standalone(home: &Path, project_dir: &Path) -> TodoSyncReport {
    let mut report = TodoSyncReport::default();
    let project_key = path_identity::equivalent_project_key(project_dir);
    let projects = home.join(".cursor/projects");
    let Ok(workspaces) = std::fs::read_dir(&projects) else {
        return report;
    };
    for workspace in workspaces.flatten() {
        let Ok(sessions) = std::fs::read_dir(workspace.path().join("agent-transcripts")) else {
            continue;
        };
        for session in sessions.flatten() {
            let Ok(files) = std::fs::read_dir(session.path()) else {
                continue;
            };
            for file in files.flatten() {
                let path = file.path();
                if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                    continue;
                }
                if !transcript_head_belongs(&path, &project_key) {
                    continue;
                }
                let Some(items) = cursor_todowrite_state(&path) else {
                    continue;
                };
                let session_id = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("session");
                let result = replace_list(
                    project_dir,
                    "cursor",
                    session_id,
                    items,
                    &path.to_string_lossy(),
                    None,
                );
                match result {
                    Ok(record) => report.written.push(format!(
                        "cursor/{} ({} items)",
                        record.session_id,
                        record.items.len()
                    )),
                    Err(err) => report.notes.push(err),
                }
            }
        }
    }
    report
}

fn transcript_head_belongs(path: &Path, project_key: &str) -> bool {
    let Ok(head) = read_head(path, JSONL_HEAD) else {
        return false;
    };
    for token in head.split(|c: char| c == '"' || c == '\'' || c.is_whitespace()) {
        let t = token.trim_matches(|c| ",{}[]()".contains(c));
        let looks_absolute = t.starts_with('/')
            || (t.len() > 2
                && t.as_bytes()[1] == b':'
                && (t.as_bytes()[2] == b'\\' || t.as_bytes()[2] == b'/'));
        if !looks_absolute {
            continue;
        }
        if let Some(root) = local_store::find_project_root(Path::new(t)) {
            if path_identity::equivalent_project_key(&root) == project_key {
                return true;
            }
        }
    }
    false
}

/// Replay one transcript's todo state: the last full TodoWrite (merge=false)
/// is the base list; every merge call after it updates statuses by id with
/// content preserved from the base. Reading only the LAST call leaves
/// merge-only items contentless — the blank `[x]` bug: a transcript that
/// ends on a merge call would push id+status items with no text at all.
fn cursor_todowrite_state(path: &Path) -> Option<Vec<TodoItem>> {
    let tail = read_tail(path, JSONL_TAIL).ok()?;
    let mut base: Option<Vec<TodoItem>> = None;
    let mut merges: Vec<Vec<TodoItem>> = Vec::new();
    for line in tail.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(input) = cursor_todowrite_input(&value) else {
            continue;
        };
        let items = items_from_cursor_input(input);
        if items.is_empty() {
            continue;
        }
        if cursor_merge_flag(input) {
            if base.is_some() {
                merges.push(items);
            } else {
                // A merge with no full write before it: treat as the base —
                // nothing earlier exists to borrow content from.
                base = Some(items);
                merges.clear();
            }
        } else {
            base = Some(items);
            merges.clear();
        }
    }
    let mut items = base?;
    for merge_items in merges {
        for item in merge_items {
            if let Some(row) = items.iter_mut().find(|r| r.key == item.key) {
                row.status = item.status;
                if !item.content.is_empty() {
                    row.content = item.content;
                }
            } else {
                items.push(item);
            }
        }
    }
    Some(items)
}

fn cursor_todowrite_input(value: &Value) -> Option<&Value> {
    walk_tool_use(value, "TodoWrite")
}

fn walk_tool_use<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
    if value.get("name").and_then(Value::as_str) == Some(name) {
        if let Some(input) = value.get("input") {
            return Some(input);
        }
        if let Some(input) = value.get("arguments") {
            return Some(input);
        }
    }
    match value {
        Value::Object(map) => map.values().find_map(|inner| walk_tool_use(inner, name)),
        Value::Array(arr) => arr.iter().find_map(|inner| walk_tool_use(inner, name)),
        _ => None,
    }
}

fn sync_claude(home: &Path, project_dir: &Path) -> TodoSyncReport {
    let mut report = TodoSyncReport::default();
    let projects = crate::harness_install::paths::claude_projects_root(home);
    let Ok(entries) = std::fs::read_dir(&projects) else {
        return report;
    };
    let project_norm = path_identity::normalize_host_path(&project_dir.to_string_lossy());
    for entry in entries.flatten() {
        let slug = entry.file_name().to_string_lossy().to_string();
        if !claude_slug_overlaps(&slug, &project_norm) {
            continue;
        }
        let Ok(files) = std::fs::read_dir(entry.path()) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(items) = cursor_todowrite_state(&path) else {
                continue;
            };
            if items.is_empty() {
                continue;
            }
            let session_id = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("session");
            let result = replace_list(
                project_dir,
                "claude-code",
                session_id,
                items,
                &path.to_string_lossy(),
                bound_plan_id(project_dir, "claude-code", session_id),
            );
            match result {
                Ok(record) => report.written.push(format!(
                    "claude-code/{} ({} items)",
                    record.session_id,
                    record.items.len()
                )),
                Err(err) => report.notes.push(err),
            }
        }
    }
    report
}

fn claude_slug_overlaps(slug: &str, project_norm: &str) -> bool {
    let rest = slug.strip_prefix('-').unwrap_or(slug);
    let decoded = path_identity::normalize_host_path(&format!("/{}", rest.replace('-', "/")));
    decoded == *project_norm
        || (decoded.len() > project_norm.len()
            && decoded.starts_with(project_norm)
            && decoded.as_bytes()[project_norm.len()] == b'/')
        || (project_norm.len() > decoded.len()
            && project_norm.starts_with(&decoded)
            && project_norm.as_bytes()[decoded.len()] == b'/')
}

fn sync_kimi(home: &Path, project_dir: &Path) -> TodoSyncReport {
    let mut report = TodoSyncReport::default();
    let sessions = home.join(".kimi-code/sessions");
    let Ok(workspace_dirs) = std::fs::read_dir(&sessions) else {
        return report;
    };
    let project_key = path_identity::equivalent_project_key(project_dir);
    for workspace in workspace_dirs.flatten() {
        let Ok(session_dirs) = std::fs::read_dir(workspace.path()) else {
            continue;
        };
        for session in session_dirs.flatten() {
            let session_dir = session.path();
            let state_path = session_dir.join("state.json");
            let Ok(state) = std::fs::read_to_string(&state_path) else {
                continue;
            };
            let Ok(state) = serde_json::from_str::<Value>(&state) else {
                continue;
            };
            let Some(cwd) = state.get("cwd").and_then(Value::as_str) else {
                continue;
            };
            if path_identity::equivalent_project_key(Path::new(cwd)) != project_key {
                continue;
            }
            let wire = session_dir.join("agents/main/wire.jsonl");
            let Some(items) = last_kimi_todolist(&wire) else {
                continue;
            };
            let session_id = session_dir
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("session");
            match replace_list(
                project_dir,
                "kimi-code",
                session_id,
                items,
                &wire.to_string_lossy(),
                bound_plan_id(project_dir, "kimi-code", session_id),
            ) {
                Ok(record) => report.written.push(format!(
                    "kimi-code/{} ({} items)",
                    record.session_id,
                    record.items.len()
                )),
                Err(err) => report.notes.push(err),
            }
        }
    }
    report
}

fn last_kimi_todolist(path: &Path) -> Option<Vec<TodoItem>> {
    let value = last_jsonl_value(path, is_kimi_todolist)?;
    kimi_items(&value)
}

fn is_kimi_todolist(value: &Value) -> bool {
    kimi_items(value).is_some()
}

fn kimi_items(value: &Value) -> Option<Vec<TodoItem>> {
    let event = value.get("event").unwrap_or(value);
    if event.get("name").and_then(Value::as_str) != Some("TodoList") {
        return None;
    }
    let todos = event
        .get("args")
        .and_then(|args| args.get("todos"))
        .and_then(Value::as_array)?;
    let items: Vec<TodoItem> = todos
        .iter()
        .filter_map(|todo| {
            let title = todo.get("title").and_then(Value::as_str)?;
            Some(TodoItem {
                key: title.to_string(),
                content: title.to_string(),
                status: normalize_status(todo.get("status").and_then(Value::as_str).unwrap_or("")),
            })
        })
        .collect();
    if items.is_empty() {
        None
    } else {
        Some(items)
    }
}

/// Command Code has no on-disk todo store: `task_create` / `task_update` /
/// `task_stop` (and `todo_write`) live in the transcript as tool calls. Replay
/// them per session — creation ids come from the tool result text
/// (`Task #N created: <subject>`), updates carry `taskId` + `status`. No plan
/// binding is invented (the same stance as CodeBuddy).
fn sync_commandcode(home: &Path, project_dir: &Path) -> TodoSyncReport {
    let mut report = TodoSyncReport::default();
    for transcript in crate::transcripts::commandcode::session_files(home) {
        let Some((session_id, _)) =
            crate::transcripts::commandcode::session_identity(&transcript, project_dir)
        else {
            continue;
        };
        let Some(events) = crate::transcripts::commandcode::parse_session_file(&transcript) else {
            continue;
        };
        let Some(items) = commandcode_task_items(&events) else {
            continue;
        };
        match replace_list(
            project_dir,
            "commandcode",
            &session_id,
            items,
            &transcript.to_string_lossy(),
            None,
        ) {
            Ok(record) => report.written.push(format!(
                "commandcode/{} ({} items)",
                record.session_id,
                record.items.len()
            )),
            Err(err) => report.notes.push(err),
        }
    }
    report
}

/// Replay Command Code's task tool calls into one todo snapshot.
fn commandcode_task_items(events: &[Value]) -> Option<Vec<TodoItem>> {
    use std::collections::BTreeMap;

    // tool_use id → (tool name, input) so a result can be attributed.
    let mut calls: BTreeMap<String, (String, Value)> = BTreeMap::new();
    // Created tasks: numeric id → subject (creation order).
    let mut created: BTreeMap<u64, String> = BTreeMap::new();
    // Latest status per created id.
    let mut status: BTreeMap<u64, String> = BTreeMap::new();
    let mut stopped: std::collections::BTreeSet<u64> = std::collections::BTreeSet::new();
    // `todo_write` carries a complete snapshot; the newest one wins.
    let mut todo_snapshot: Option<Vec<TodoItem>> = None;

    for event in events {
        if event.get("type").and_then(Value::as_str) != Some("message") {
            continue;
        }
        let Some(message) = event.get("message") else {
            continue;
        };
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        let Some(blocks) = message.get("content").and_then(Value::as_array) else {
            continue;
        };
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("tool_use") if role == "assistant" => {
                    let Some(call_id) = block.get("id").and_then(Value::as_str) else {
                        continue;
                    };
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let input = block.get("input").cloned().unwrap_or(Value::Null);
                    match name.as_str() {
                        "task_update" => {
                            if let Some(id) = task_id_value(input.get("taskId")) {
                                if let Some(new_status) =
                                    input.get("status").and_then(Value::as_str)
                                {
                                    status.insert(id, new_status.to_string());
                                }
                                if let Some(subject) = input.get("subject").and_then(Value::as_str)
                                {
                                    created.insert(id, subject.to_string());
                                }
                            }
                        }
                        "task_stop" => {
                            if let Some(id) = task_id_value(input.get("taskId")) {
                                stopped.insert(id);
                            }
                        }
                        "todo_write" => {
                            todo_snapshot = todo_write_items(&input);
                        }
                        _ => {}
                    }
                    calls.insert(call_id.to_string(), (name, input));
                }
                Some("tool_result") => {
                    let Some(call_id) = block.get("tool_use_id").and_then(Value::as_str) else {
                        continue;
                    };
                    let Some((name, _)) = calls.get(call_id) else {
                        continue;
                    };
                    if name != "task_create" {
                        continue;
                    }
                    let Some(text) = crate::transcripts::commandcode::tool_result_text(block)
                    else {
                        continue;
                    };
                    if let Some((id, subject)) = parse_task_created(&text) {
                        created.insert(id, subject);
                    }
                }
                _ => {}
            }
        }
    }

    if created.is_empty() {
        return todo_snapshot;
    }
    let items: Vec<TodoItem> = created
        .into_iter()
        .filter(|(id, _)| !stopped.contains(id))
        .map(|(id, subject)| TodoItem {
            key: id.to_string(),
            content: subject,
            status: normalize_status(status.get(&id).map(String::as_str).unwrap_or("")),
        })
        .collect();
    (!items.is_empty()).then_some(items)
}

/// Task ids arrive as strings ("1") or numbers in tool input.
fn task_id_value(value: Option<&Value>) -> Option<u64> {
    match value? {
        Value::String(text) => text.trim().parse().ok(),
        Value::Number(number) => number.as_u64(),
        _ => None,
    }
}

/// `Task #3 created: subject` → (3, "subject").
fn parse_task_created(text: &str) -> Option<(u64, String)> {
    let rest = text.trim().strip_prefix("Task #")?;
    let (id, rest) = rest.split_once(" created:")?;
    let id = id.trim().parse().ok()?;
    let subject = rest.trim();
    (!subject.is_empty()).then(|| (id, subject.to_string()))
}

fn todo_write_items(input: &Value) -> Option<Vec<TodoItem>> {
    let todos = input.get("todos")?.as_array()?;
    let items: Vec<TodoItem> = todos
        .iter()
        .filter_map(|todo| {
            let title = todo
                .get("content")
                .or_else(|| todo.get("title"))
                .and_then(Value::as_str)?;
            Some(TodoItem {
                key: title.to_string(),
                content: title.to_string(),
                status: normalize_status(todo.get("status").and_then(Value::as_str).unwrap_or("")),
            })
        })
        .collect();
    (!items.is_empty()).then_some(items)
}

fn sync_codebuddy(home: &Path, project_dir: &Path) -> TodoSyncReport {
    let mut report = TodoSyncReport::default();
    let tasks_root = crate::harness_install::paths::codebuddy_root(home).join("tasks");
    for transcript in crate::transcripts::codebuddy::session_files(home) {
        let Some((session_id, _)) =
            crate::transcripts::codebuddy::session_identity(&transcript, project_dir)
        else {
            continue;
        };
        let task_dir = tasks_root.join(&session_id);
        if !task_dir.is_dir() {
            continue;
        }
        let mut items = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&task_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                let Ok(task) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                let Some(id) = task.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let subject = task.get("subject").and_then(Value::as_str).unwrap_or("");
                let status = task.get("status").and_then(Value::as_str).unwrap_or("");
                if status == "deleted" {
                    continue;
                }
                items.push(TodoItem {
                    key: id.to_string(),
                    content: subject.to_string(),
                    status: normalize_status(status),
                });
            }
        }
        items.sort_by(|left, right| left.key.cmp(&right.key));
        match replace_list(
            project_dir,
            "codebuddy",
            &session_id,
            items,
            &transcript.to_string_lossy(),
            None,
        ) {
            Ok(record) => report.written.push(format!(
                "codebuddy/{} ({} items)",
                record.session_id,
                record.items.len()
            )),
            Err(err) => report.notes.push(err),
        }
    }
    report
}

fn sync_codex(home: &Path, project_dir: &Path) -> TodoSyncReport {
    let mut report = TodoSyncReport::default();
    let (sessions, archived) = crate::harness_install::paths::codex_transcript_roots(home);
    let mut files = Vec::new();
    collect_rollouts(&sessions, &mut files);
    collect_rollouts(&archived, &mut files);
    let project_key = path_identity::equivalent_project_key(project_dir);
    for path in files {
        let Ok(head) = read_head(&path, JSONL_HEAD) else {
            continue;
        };
        let Some(first) = head.lines().find(|line| !line.trim().is_empty()) else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<Value>(first) else {
            continue;
        };
        if meta.get("type").and_then(Value::as_str) != Some("session_meta") {
            continue;
        }
        let Some(cwd) = meta.pointer("/payload/cwd").and_then(Value::as_str) else {
            continue;
        };
        if path_identity::equivalent_project_key(Path::new(cwd)) != project_key {
            continue;
        }
        let session_id = meta
            .pointer("/payload/id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| {
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("session")
                    .to_string()
            });
        let Some(items) = last_codex_plan(&path) else {
            continue;
        };
        match replace_list(
            project_dir,
            "codex",
            &session_id,
            items,
            &path.to_string_lossy(),
            bound_plan_id(project_dir, "codex", &session_id),
        ) {
            Ok(record) => report.written.push(format!(
                "codex/{} ({} items)",
                record.session_id,
                record.items.len()
            )),
            Err(err) => report.notes.push(err),
        }
    }
    report
}

fn collect_rollouts(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(walker) = std::fs::read_dir(root) else {
        return;
    };
    for entry in walker.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rollouts(&path, out);
            continue;
        }
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with("rollout-") && name.ends_with(".jsonl") {
            out.push(path);
        }
    }
}

fn last_codex_plan(path: &Path) -> Option<Vec<TodoItem>> {
    let value = last_jsonl_value(path, is_codex_update_plan)?;
    codex_items(&value)
}

fn is_codex_update_plan(value: &Value) -> bool {
    value
        .pointer("/payload/name")
        .and_then(Value::as_str)
        .is_some_and(|name| name == "update_plan")
        || value.get("name").and_then(Value::as_str) == Some("update_plan")
}

fn codex_items(value: &Value) -> Option<Vec<TodoItem>> {
    let args_raw = value
        .pointer("/payload/arguments")
        .and_then(Value::as_str)
        .or_else(|| value.get("arguments").and_then(Value::as_str))?;
    let args: Value = serde_json::from_str(args_raw).ok()?;
    let plan = args.get("plan").and_then(Value::as_array)?;
    let items: Vec<TodoItem> = plan
        .iter()
        .filter_map(|step| {
            let text = step.get("step").and_then(Value::as_str)?;
            Some(TodoItem {
                key: text.to_string(),
                content: text.to_string(),
                status: normalize_status(step.get("status").and_then(Value::as_str).unwrap_or("")),
            })
        })
        .collect();
    if items.is_empty() {
        None
    } else {
        Some(items)
    }
}

/// Newest session record per harness (current view).
pub fn current_lists(project_dir: &Path, harness: Option<&str>) -> Vec<TodoRecord> {
    let dir = todos_dir(project_dir);
    let Ok(harnesses) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut all = Vec::new();
    for entry in harnesses.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if let Some(filter) = harness {
            let want = match filter.trim().to_ascii_lowercase().as_str() {
                "kimi" | "kimi-code" => "kimi-code".to_string(),
                "claude" | "claude-code" => "claude-code".to_string(),
                "cursor" => "cursor".to_string(),
                "codex" => "codex".to_string(),
                other => sanitize_key(other),
            };
            if name != want {
                continue;
            }
        }
        let Ok(files) = std::fs::read_dir(entry.path()) else {
            continue;
        };
        for file in files.flatten() {
            let Ok(text) = std::fs::read_to_string(file.path()) else {
                continue;
            };
            if let Ok(record) = serde_json::from_str::<TodoRecord>(&text) {
                all.push(record);
            }
        }
    }
    all.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then(b.session_id.cmp(&a.session_id))
    });
    let mut seen = std::collections::HashSet::new();
    let mut current = Vec::new();
    for record in all {
        if seen.insert(record.harness.clone()) {
            current.push(record);
        }
    }
    current.sort_by(|a, b| a.harness.cmp(&b.harness));
    current
}

fn read_head(path: &Path, bytes: usize) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut buf = vec![0u8; bytes];
    let n = file.read(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf[..n]).to_string())
}

fn last_jsonl_value(path: &Path, pred: impl Fn(&Value) -> bool) -> Option<Value> {
    let tail = read_tail(path, JSONL_TAIL).ok()?;
    let mut last = None;
    for line in tail.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if pred(&value) {
            last = Some(value);
        }
    }
    last
}

fn read_tail(path: &Path, cap: usize) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(String::new());
    }
    let take = u64::try_from(cap).unwrap_or(u64::MAX).min(len);
    let start = len.saturating_sub(take);
    file.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf)?;
    if start > 0 {
        if let Some(idx) = buf.iter().position(|&b| b == b'\n') {
            buf = buf.split_off(idx + 1);
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plans::{self, PlanStatus};

    fn project() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().expect("project");
        crate::local_store::init_skeleton(tmp.path(), "p", "n", "default").expect("init");
        tmp
    }

    #[test]
    fn dsh_todos_use_latest_project_scoped_snapshot_and_verified_binding() {
        let home = tempfile::tempdir().unwrap();
        let project = project();
        let dir = home.path().join(".dsh/sessions/workspace/s1");
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("s1.jsonl");
        let seed = |cwd: &Path, todos: Value| {
            let rows = [
                serde_json::json!({"type": "session", "version": 4, "id": "s1", "cwd": cwd}),
                serde_json::json!({"type": "todo/write", "seq": 0, "time": 1000, "data": {"todos": [{"content": "old", "status": "pending"}]}}),
                serde_json::json!({"type": "todo/write", "seq": 1, "time": 2000, "data": {"todos": todos}}),
            ];
            std::fs::write(
                &source,
                rows.iter().map(|r| format!("{r}\n")).collect::<String>(),
            )
            .unwrap();
        };
        seed(
            home.path(),
            serde_json::json!([{ "content": "foreign", "status": "pending" }]),
        );
        assert!(sync_from(home.path(), project.path(), "dsh")
            .written
            .is_empty());
        seed(
            project.path(),
            serde_json::json!([{ "content": "check result", "status": "completed" }]),
        );
        assert_eq!(
            sync_from(home.path(), project.path(), "dsh").written.len(),
            1
        );
        let record = load_record(project.path(), "dsh", "s1").unwrap();
        assert_eq!(record.items[0].content, "check result");
        assert_eq!(record.items[0].status, "completed");
        assert!(record.plan_id.is_none(), "wording never invents a binding");
        assert!(sync_from(home.path(), project.path(), "dsh").is_quiet());
        let plan = plans::record(project.path(), "DSH work", "codex", None, "# Work\n").unwrap();
        plans::transition(project.path(), &plan.id, PlanStatus::Approved).unwrap();
        record_binding(project.path(), "dsh", "s1", &plan.id, "verified delivery").unwrap();
        assert_eq!(
            sync_from(home.path(), project.path(), "dsh").written.len(),
            1
        );
        assert_eq!(
            load_record(project.path(), "dsh", "s1")
                .unwrap()
                .plan_id
                .as_deref(),
            Some(plan.id.as_str())
        );
        // Empty is a real replacement, not absence of source.
        seed(project.path(), serde_json::json!([]));
        assert_eq!(
            sync_from(home.path(), project.path(), "dsh").written.len(),
            1
        );
        assert!(load_record(project.path(), "dsh", "s1")
            .unwrap()
            .items
            .is_empty());
        // An incomplete list cannot erase the last accepted snapshot.
        seed(project.path(), serde_json::json!([{ "status": "pending" }]));
        assert!(!sync_from(home.path(), project.path(), "dsh")
            .notes
            .is_empty());
        assert!(load_record(project.path(), "dsh", "s1")
            .unwrap()
            .items
            .is_empty());
        seed(
            project.path(),
            serde_json::json!([{ "content": "compressed", "status": "in_progress" }]),
        );
        let bytes = std::fs::read(&source).unwrap();
        std::fs::write(
            source.with_extension("jsonl.zstd"),
            zstd::stream::encode_all(bytes.as_slice(), 1).unwrap(),
        )
        .unwrap();
        std::fs::remove_file(&source).unwrap();
        assert_eq!(
            sync_from(home.path(), project.path(), "dsh").written.len(),
            1
        );
        assert_eq!(
            load_record(project.path(), "dsh", "s1").unwrap().items[0].content,
            "compressed"
        );
    }

    const FRONTMATTER: &str = r#"---
name: cli-autoinstall
overview: Add a confirmed stable-channel CLI bootstrap
todos:
  - id: installer
    content: Implement platform detection
    status: completed
  - id: cli-wrapper
    content: Route every CLI action
    status: completed
  - id: surface
    content: Add install command
    status: completed
  - id: verify
    content: Compile, package, and smoke
    status: completed
isProject: false
---

# Confirmed CLI auto-install
"#;

    #[test]
    fn frontmatter_parse_includes_is_project_shape() {
        let items = parse_frontmatter_todos(FRONTMATTER);
        assert_eq!(items.len(), 4, "{items:?}");
        assert_eq!(items[0].key, "installer");
        assert_eq!(items[0].status, "completed");
        assert!(all_completed(&items));
    }

    #[test]
    fn kimi_full_list_replace() {
        let dir = project();
        let first = vec![
            TodoItem {
                key: "a".into(),
                content: "a".into(),
                status: "in_progress".into(),
            },
            TodoItem {
                key: "b".into(),
                content: "b".into(),
                status: "pending".into(),
            },
        ];
        replace_list(dir.path(), "kimi-code", "sess-1", first, "wire", None).expect("write");
        let second = vec![TodoItem {
            key: "b".into(),
            content: "b".into(),
            status: "completed".into(),
        }];
        let record =
            replace_list(dir.path(), "kimi-code", "sess-1", second, "wire", None).expect("replace");
        assert_eq!(record.items.len(), 1);
        assert_eq!(record.items[0].key, "b");
        assert!(record.plan_id.is_none());
    }

    #[test]
    fn cursor_merge_by_id_keeps_content() {
        let dir = project();
        replace_list(
            dir.path(),
            "cursor",
            "abc",
            vec![TodoItem {
                key: "audit".into(),
                content: "Audit the seams".into(),
                status: "in_progress".into(),
            }],
            "t.jsonl",
            None,
        )
        .expect("seed");
        let record = merge_by_id(
            dir.path(),
            "cursor",
            "abc",
            vec![TodoItem {
                key: "audit".into(),
                content: String::new(),
                status: "completed".into(),
            }],
            "t.jsonl",
        )
        .expect("merge");
        assert_eq!(record.items.len(), 1);
        assert_eq!(record.items[0].content, "Audit the seams");
        assert_eq!(record.items[0].status, "completed");
    }

    #[test]
    fn todowrite_state_replays_full_write_then_merges() {
        let tmp = tempfile::tempdir().expect("tmp");
        let transcript = tmp.path().join("s1.jsonl");
        let full = r#"{"role":"assistant","message":{"content":[{"type":"tool_use","name":"TodoWrite","input":{"merge":false,"todos":[{"id":"trace","content":"Trace the path","status":"in_progress"},{"id":"cause","content":"Name the cause","status":"pending"}]}}]}}"#;
        let merge = r#"{"role":"assistant","message":{"content":[{"type":"tool_use","name":"TodoWrite","input":{"merge":true,"todos":[{"id":"trace","status":"completed"},{"id":"fix","status":"completed"}]}}]}}"#;
        std::fs::write(&transcript, format!("{full}\n{merge}\n")).expect("write");
        let items = cursor_todowrite_state(&transcript).expect("state");
        let trace = items.iter().find(|i| i.key == "trace").expect("trace");
        assert_eq!(trace.content, "Trace the path");
        assert_eq!(trace.status, "completed");
        let cause = items.iter().find(|i| i.key == "cause").expect("cause");
        assert_eq!(cause.content, "Name the cause");
        assert_eq!(cause.status, "pending");
        // A merge-only id is added (contentless — nothing to borrow from).
        let fix = items.iter().find(|i| i.key == "fix").expect("fix");
        assert_eq!(fix.status, "completed");
        // Crucially: the merge must not blank any content-bearing row.
        assert!(items.iter().filter(|i| !i.content.is_empty()).count() >= 2);

        // A merge before any full write becomes the base — no blanks panic.
        std::fs::write(&transcript, format!("{merge}\n")).expect("rewrite");
        let items = cursor_todowrite_state(&transcript).expect("merge-only");
        assert!(items
            .iter()
            .any(|i| i.key == "trace" && i.status == "completed"));
    }

    #[test]
    fn complete_requires_evidence_and_open_status() {
        let dir = project();
        for start in [PlanStatus::Draft, PlanStatus::Approved, PlanStatus::Active] {
            let meta = plans::record(
                dir.path(),
                &format!("Plan {start:?}"),
                "cursor",
                None,
                "# body\n\nDo it.\n",
            )
            .expect("record");
            match start {
                PlanStatus::Approved => {
                    plans::transition(dir.path(), &meta.id, PlanStatus::Approved).expect("ap");
                }
                PlanStatus::Active => {
                    plans::transition(dir.path(), &meta.id, PlanStatus::Approved).expect("ap");
                    plans::transition(dir.path(), &meta.id, PlanStatus::Active).expect("act");
                }
                PlanStatus::Draft => {}
                _ => unreachable!(),
            }
            // Evidence is mandatory at every status.
            assert!(plans::complete(dir.path(), &meta.id, "", "cli", None).is_err());
            match start {
                PlanStatus::Draft => {
                    // Drafts cannot complete — approve first.
                    assert!(
                        plans::complete(dir.path(), &meta.id, "gate green", "cli", None).is_err()
                    );
                }
                _ => {
                    let done = plans::complete(dir.path(), &meta.id, "gate green", "cli", None)
                        .expect("complete");
                    assert_eq!(done.status(), PlanStatus::Done);
                    let receipt = done.completion_receipt.expect("receipt");
                    assert_eq!(receipt.evidence, "gate green");
                    assert_eq!(receipt.completed_by, "cli");
                    assert!(!receipt.body_digest.is_empty());
                }
            }
        }
    }

    #[test]
    fn abandoned_and_zero_todo_untouched() {
        let dir = project();
        let abandoned =
            plans::record(dir.path(), "Drop", "cursor", None, "# Drop\n\nno.\n").expect("record");
        plans::transition(dir.path(), &abandoned.id, PlanStatus::Abandoned).expect("abandon");
        // Terminal plans refuse completion, receipt or not.
        assert!(plans::complete(dir.path(), &abandoned.id, "x", "cli", None).is_err());
        let (meta, _) = plans::load(dir.path(), &abandoned.id).expect("load");
        assert_eq!(meta.status(), PlanStatus::Abandoned);

        assert!(!all_completed(&[]));
        let open = plans::record(dir.path(), "Open", "cursor", None, "# Open\n\nbody.\n")
            .expect("record2");
        // zero-todo: no plan-bound record exists at all
        assert_eq!(plan_todo_progress(dir.path(), &open.id), None);
        let (meta, _) = plans::load(dir.path(), &open.id).expect("load2");
        assert_eq!(meta.status(), PlanStatus::Draft);
    }

    #[test]
    fn standalone_never_transitions_plans() {
        let dir = project();
        let meta = plans::record(dir.path(), "Stay", "kimi-code", None, "# Stay\n\nbody.\n")
            .expect("record");
        replace_list(
            dir.path(),
            "kimi-code",
            "s1",
            vec![TodoItem {
                key: "done".into(),
                content: "done".into(),
                status: "completed".into(),
            }],
            "wire",
            None,
        )
        .expect("todos");
        let (still, _) = plans::load(dir.path(), &meta.id).expect("load");
        assert_eq!(still.status(), PlanStatus::Draft);
        assert!(plan_todo_progress(dir.path(), &meta.id).is_none());
    }

    #[test]
    fn last_list_wins_and_session_freeze() {
        let dir = project();
        replace_list(
            dir.path(),
            "kimi-code",
            "old",
            vec![TodoItem {
                key: "old".into(),
                content: "old".into(),
                status: "completed".into(),
            }],
            "a",
            None,
        )
        .expect("old");
        std::thread::sleep(std::time::Duration::from_millis(1100));
        replace_list(
            dir.path(),
            "kimi-code",
            "new",
            vec![TodoItem {
                key: "new".into(),
                content: "new".into(),
                status: "pending".into(),
            }],
            "b",
            None,
        )
        .expect("new");
        let current = current_lists(dir.path(), Some("kimi-code"));
        assert_eq!(current.len(), 1);
        assert_eq!(current[0].session_id, "new");
        let old = load_record(dir.path(), "kimi-code", "old").expect("frozen");
        assert_eq!(old.items[0].key, "old");
    }

    #[test]
    fn windows_path_rules_canonicalize_both_sides() {
        let dir = project();
        let unix = dir.path().to_string_lossy().replace('\\', "/");
        let key_a = path_identity::equivalent_project_key(Path::new(&unix));
        let key_b = path_identity::equivalent_project_key(dir.path());
        assert_eq!(key_a, key_b);
        let folded = path_identity::normalize_host_path(r"D:\siderai\skillsAgent\stateroot");
        let wsl = path_identity::normalize_host_path("/mnt/d/siderai/skillsAgent/stateroot");
        assert_eq!(folded, wsl, "{folded} vs {wsl}");
    }

    #[test]
    fn cursor_plan_frontmatter_completes_via_plan_federation() {
        let home = tempfile::tempdir().expect("home");
        let project = project();
        let session = home.path().join(".cursor/projects/ws/agent-transcripts/s1");
        std::fs::create_dir_all(&session).expect("mkdir");
        let cwd = project.path().display().to_string().replace('\\', "/");
        std::fs::write(
            session.join("s1.jsonl"),
            format!(
                "{{\"role\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"name\":\"Read\",\"input\":{{\"path\":\"{cwd}/src/lib.rs\"}}}}]}}}}"
            ),
        )
        .expect("transcript");
        let plans = home.path().join(".cursor/plans");
        std::fs::create_dir_all(&plans).expect("plans");
        std::fs::write(plans.join("auto_abcd1234.plan.md"), FRONTMATTER).expect("plan");

        let report = crate::plan_federation::sync_from(home.path(), project.path(), "cursor");
        // All todos completed: the plan is NOT auto-completed anymore — a
        // plan-closure obligation is opened instead.
        assert_eq!(report.closure_obligations.len(), 1, "{report:?}");
        let (meta, _) = crate::plans::list(project.path())
            .into_iter()
            .find(|m| m.title == "cli-autoinstall")
            .map(|m| crate::plans::load(project.path(), &m.id).expect("load"))
            .expect("plan");
        assert_ne!(meta.status(), PlanStatus::Done);
        let (done, total) = plan_todo_progress(project.path(), &meta.id).expect("progress");
        assert_eq!((done, total), (4, 4));
        let closure = crate::obligations::find_by_operation(
            project.path(),
            &crate::obligations::plan_closure_operation_id(&meta.id),
        )
        .expect("closure obligation");
        assert_eq!(closure.plan_id.as_deref(), Some(meta.id.as_str()));
        assert!(!closure.state().is_terminal());
    }

    #[test]
    fn commandcode_tasks_are_replayed_from_the_transcript() {
        let home = tempfile::tempdir().expect("home");
        let project = project();
        let dir = home
            .path()
            .join(".commandcode/projects")
            .join(project.path().file_name().expect("slug"));
        std::fs::create_dir_all(&dir).expect("dir");
        let cwd = project.path().to_string_lossy();
        let events = [
            serde_json::json!({"type":"session","version":3,"id":"cc1","timestamp":"2026-11-18T10:00:00.000Z","cwd":cwd}),
            serde_json::json!({"type":"message","id":"m1","timestamp":"2026-11-18T10:00:01.000Z","message":{"role":"assistant","content":[
                {"type":"tool_use","id":"c1","name":"task_create","input":{"subject":"Wire the reader","description":"x"}},
                {"type":"tool_use","id":"c2","name":"task_create","input":{"subject":"Add tests","description":"y"}}
            ]}}),
            serde_json::json!({"type":"message","id":"m2","parentId":"m1","timestamp":"2026-11-18T10:00:02.000Z","message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"c1","content":[{"type":"text","text":"Task #1 created: Wire the reader"}]},
                {"type":"tool_result","tool_use_id":"c2","content":[{"type":"text","text":"Task #2 created: Add tests"}]}
            ]}}),
            serde_json::json!({"type":"message","id":"m3","parentId":"m2","timestamp":"2026-11-18T10:00:03.000Z","message":{"role":"assistant","content":[
                {"type":"tool_use","id":"c3","name":"task_update","input":{"taskId":"1","status":"in_progress"}},
                {"type":"tool_use","id":"c4","name":"task_update","input":{"taskId":2,"status":"completed"}}
            ]}}),
        ];
        std::fs::write(
            dir.join("cc1.jsonl"),
            events
                .iter()
                .map(|event| event.to_string())
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .expect("transcript");

        let report = sync_from(home.path(), project.path(), "commandcode");
        assert_eq!(report.written.len(), 1, "{report:?}");
        let record = load_record(project.path(), "commandcode", "cc1").expect("record");
        assert_eq!(record.items.len(), 2, "{record:?}");
        assert_eq!(record.items[0].content, "Wire the reader");
        assert_eq!(record.items[0].status, "in_progress");
        assert_eq!(record.items[1].content, "Add tests");
        assert_eq!(record.items[1].status, "completed");
        assert!(record.plan_id.is_none(), "no plan binding is invented");
    }

    #[test]
    fn codebuddy_tasks_follow_native_session_and_storage() {
        let home = tempfile::tempdir().expect("home");
        let project = project();
        let transcript_dir = home.path().join(".codebuddy/projects/native");
        std::fs::create_dir_all(&transcript_dir).expect("transcript dir");
        let transcript = transcript_dir.join("cb-tasks.jsonl");
        let event = serde_json::json!({
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": "plan work"}],
            "sessionId": "cb-tasks",
            "cwd": project.path().to_string_lossy(),
            "timestamp": 1i64,
        });
        std::fs::write(&transcript, serde_json::to_string(&event).unwrap()).expect("transcript");
        let task_dir = home.path().join(".codebuddy/tasks/cb-tasks");
        std::fs::create_dir_all(&task_dir).expect("task dir");
        std::fs::write(
            task_dir.join("1.json"),
            serde_json::to_string(&serde_json::json!({
                "id": "1",
                "subject": "Verify native tasks",
                "description": "Read the task store",
                "status": "in_progress"
            }))
            .unwrap(),
        )
        .expect("task");

        let report = sync_from(home.path(), project.path(), "codebuddy");
        assert_eq!(report.written.len(), 1, "{report:?}");
        let lists = current_lists(project.path(), Some("codebuddy"));
        assert_eq!(lists.len(), 1);
        assert_eq!(lists[0].items.len(), 1);
        assert_eq!(lists[0].items[0].key, "1");
        assert_eq!(lists[0].items[0].status, "in_progress");
        assert!(lists[0].plan_id.is_none());

        std::fs::write(
            task_dir.join("1.json"),
            serde_json::to_string(&serde_json::json!({
                "id": "1",
                "subject": "Verify native tasks",
                "status": "completed"
            }))
            .unwrap(),
        )
        .expect("completed task");
        let report = sync_from(home.path(), project.path(), "codebuddy");
        assert_eq!(report.written.len(), 1, "{report:?}");
        let lists = current_lists(project.path(), Some("codebuddy"));
        assert_eq!(lists[0].items[0].status, "completed");
    }

    #[test]
    fn kimi_wire_tail_replace_and_codex_update_plan() {
        let home = tempfile::tempdir().expect("home");
        let project = project();
        let session = home.path().join(".kimi-code/sessions/wd/session-abc");
        std::fs::create_dir_all(session.join("agents/main")).expect("mkdir");
        std::fs::write(
            session.join("state.json"),
            format!(
                r#"{{"cwd":{}}}"#,
                serde_json::to_string(&crate::transcripts::path_for_json(project.path())).unwrap()
            ),
        )
        .expect("state");
        std::fs::write(
            session.join("agents/main/wire.jsonl"),
            r#"{"type":"context.append_loop_event","event":{"type":"tool.call","name":"TodoList","args":{"todos":[{"status":"pending","title":"one"},{"status":"in_progress","title":"two"}]}}}
{"type":"context.append_loop_event","event":{"type":"tool.call","name":"TodoList","args":{"todos":[{"status":"done","title":"one"}]}}}
"#,
        )
        .expect("wire");
        let report = sync_from(home.path(), project.path(), "kimi-code");
        assert_eq!(report.written.len(), 1, "{report:?}");
        let rec = load_record(project.path(), "kimi-code", "session-abc").expect("rec");
        assert_eq!(rec.items.len(), 1);
        assert_eq!(rec.items[0].status, "completed");

        let roll = home
            .path()
            .join(".codex/sessions/2026/08/31/rollout-x.jsonl");
        std::fs::create_dir_all(roll.parent().unwrap()).expect("codex dir");
        let cwd = crate::transcripts::path_for_json(project.path());
        std::fs::write(
            &roll,
            format!(
                "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"sess-c\",\"cwd\":{cwd}}}}}\n{{\"type\":\"response_item\",\"payload\":{{\"type\":\"function_call\",\"name\":\"update_plan\",\"arguments\":\"{{\\\"plan\\\":[{{\\\"step\\\":\\\"A\\\",\\\"status\\\":\\\"completed\\\"}}]}}\"}}}}\n",
                cwd = serde_json::to_string(&cwd).unwrap()
            ),
        )
        .expect("rollout");
        // harness_install paths may point at default home; write under both
        // common roots used by the helper.
        let report = sync_from(home.path(), project.path(), "codex");
        assert!(
            report.written.iter().any(|line| line.contains("codex")),
            "{report:?}"
        );
    }
}

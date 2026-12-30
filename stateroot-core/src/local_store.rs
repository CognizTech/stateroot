//! Local `.stateroot/` directory management.
//!
//! The on-disk layout mirrors the canonical schema in
//! `technical/stateroot_canonical_schema.md`:
//!
//! ```text
//! .stateroot/
//! ├── manifest.json            # stateroot.manifest.v1
//! ├── project/state.json       # stateroot.project_state.v1
//! ├── project/objectives.md
//! ├── handoffs/current.json    # stateroot.handoff.v1
//! ├── handoffs/history/<ts>-<harness>.json
//! ├── memories/episodic.jsonl  # one JSON record per line
//! ├── memories/MEMORY.md
//! ├── instructions/AGENTS.md
//! └── outbox.jsonl             # CLI-local offline op queue
//! ```

use std::path::{Path, PathBuf};

use serde_json::Value;
use sha2::Digest as _;
use thiserror::Error;

/// Name of the per-project marker directory.
pub const STROOT_DIR_NAME: &str = ".stateroot";

/// Manifest path relative to `.stateroot/`.
pub const MANIFEST_PATH: &str = "manifest.json";
/// Project state path relative to `.stateroot/`.
pub const STATE_PATH: &str = "project/state.json";
/// Episodic JSONL path relative to `.stateroot/`.
pub const EPISODIC_PATH: &str = "memories/episodic.jsonl";
/// Current handoff path relative to `.stateroot/`.
pub const HANDOFF_CURRENT_PATH: &str = "handoffs/current.json";
/// Handoff history directory relative to `.stateroot/`.
pub const HANDOFF_HISTORY_DIR: &str = "handoffs/history";
/// Soul document path relative to `.stateroot/`.
pub const SOUL_PATH: &str = "soul/SOUL.md";
/// Shared instructions path relative to `.stateroot/`.
pub const INSTRUCTIONS_PATH: &str = "instructions/AGENTS.md";
/// Hot-apex user profile path relative to `.stateroot/`.
pub const USER_PROFILE_PATH: &str = "user/USER.md";
/// Hot-apex core memory path relative to `.stateroot/`.
pub const MEMORY_CORE_PATH: &str = "memories/MEMORY.md";
/// Offline outbox path relative to `.stateroot/`.
pub const OUTBOX_PATH: &str = "outbox.jsonl";
/// In-flight outbox batch (rename of `outbox.jsonl` while draining).
pub const OUTBOX_DRAINING_PATH: &str = "outbox.draining";
/// Consumed finalize ingest_keys (append-only ledger).
pub const FINALIZE_CONSUMED_PATH: &str = "local/finalize-consumed.jsonl";
/// Single-flight lock for `_drain-finalize`.
pub const FINALIZE_LOCK_PATH: &str = "local/drain-finalize.lock";
/// Capped log for the detached finalize drainer.
pub const FINALIZE_LOG_PATH: &str = "local/drain-finalize.log";
/// Proven finalize kinds (unrecognized kinds stay in the outbox).
pub const FINALIZE_KINDS: &[&str] = &["finalize", "snap", "ingest"];
/// First-run marker written by `init`; first harness session consumes it.
pub const FIRST_RUN_PATH: &str = "first-run.json";
/// Machine-local digest delivery ledger (never synced).
pub const DIGEST_DELIVERY_PATH: &str = "local/digest-delivery.v1.json";
/// Legacy hook delivery marker (migrated into the ledger).
pub const LEGACY_HOOK_RESUME_MARKER: &str = "hook-resume-delivered.json";
/// Legacy CLI resume marker (migrated into the ledger).
pub const LEGACY_RESUME_MARKER: &str = "resume-delivered.json";

/// New-session staleness threshold shared by the persona scheduler and the
/// digest-delivery ledger: an idle gap past this many minutes means the old
/// session is gone. Hook payloads without a session id share one state
/// entry per project dir — without this rule, a new session would stay
/// silenced by the previous session's records.
pub const SESSION_STALE_MINUTES: i64 = 30;

/// Schema version strings (canonical; must not drift).
pub const SCHEMA_MANIFEST_V1: &str = "stateroot.manifest.v1";
/// Project state schema version.
pub const SCHEMA_PROJECT_STATE_V1: &str = "stateroot.project_state.v1";
/// Handoff packet schema version.
pub const SCHEMA_HANDOFF_V1: &str = "stateroot.handoff.v1";

/// Errors from local `.stateroot` IO.
#[derive(Debug, Error)]
pub enum LocalStoreError {
    /// Filesystem failure.
    #[error("io error on {path}: {source}")]
    Io {
        /// Path being accessed.
        path: PathBuf,
        /// Underlying error.
        source: std::io::Error,
    },
    /// JSON (de)serialization failure.
    #[error("json error on {path}: {source}")]
    Json {
        /// Path being accessed.
        path: PathBuf,
        /// Underlying error.
        source: serde_json::Error,
    },
}

/// Outcome of a supported recovery of a malformed current handoff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffRepair {
    /// The invalid bytes were retained here, under machine-local state.
    pub quarantined: Option<PathBuf>,
    /// The newest valid immutable history packet restored to `current.json`.
    pub restored_from: Option<PathBuf>,
}

fn io_err(path: &Path) -> impl Fn(std::io::Error) -> LocalStoreError + '_ {
    move |source| LocalStoreError::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn json_err(path: &Path) -> impl Fn(serde_json::Error) -> LocalStoreError + '_ {
    move |source| LocalStoreError::Json {
        path: path.to_path_buf(),
        source,
    }
}

/// The `.stateroot` root inside a project directory.
pub fn root(project_dir: &Path) -> PathBuf {
    project_dir.join(STROOT_DIR_NAME)
}

/// True when `project_dir` is a stateroot project (marker: `.stateroot/manifest.json`).
pub fn is_stateroot_dir(project_dir: &Path) -> bool {
    root(project_dir).join(MANIFEST_PATH).is_file()
}

/// Walk up from `start` looking for `.stateroot/manifest.json`.
///
/// Translates Windows ↔ WSL path forms first so a payload from the other
/// OS still attaches to the shared project store on DrvFs.
pub fn find_project_root(start: &Path) -> Option<PathBuf> {
    let owned =
        crate::path_identity::resolve_existing_dir(start).unwrap_or_else(|| start.to_path_buf());
    let mut dir = Some(owned.as_path());
    while let Some(d) = dir {
        if is_stateroot_dir(d) {
            return Some(d.to_path_buf());
        }
        dir = d.parent();
    }
    None
}

/// Read and parse the manifest, or `None` when absent.
pub fn read_manifest(project_dir: &Path) -> Result<Option<Value>, LocalStoreError> {
    let path = root(project_dir).join(MANIFEST_PATH);
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let value = serde_json::from_str(&text).map_err(json_err(&path))?;
            Ok(Some(value))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(io_err(&path)(err)),
    }
}

fn write_text_if_absent(
    path: &Path,
    content: &str,
    created: &mut Vec<String>,
) -> Result<(), LocalStoreError> {
    if path.exists() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io_err(parent))?;
    }
    std::fs::write(path, content).map_err(io_err(path))?;
    created.push(path.to_string_lossy().to_string());
    Ok(())
}

fn write_json_if_absent(
    path: &Path,
    value: &Value,
    created: &mut Vec<String>,
) -> Result<(), LocalStoreError> {
    let text = serde_json::to_string_pretty(value).map_err(json_err(path))?;
    write_text_if_absent(path, &format!("{text}\n"), created)
}

/// Create the `.stateroot/` skeleton in `project_dir`.
///
/// Idempotent: existing files are left untouched. Returns the list of files
/// that were created.
pub fn init_skeleton(
    project_dir: &Path,
    project_id: &str,
    name: &str,
    owner_user_id: &str,
) -> Result<Vec<String>, LocalStoreError> {
    let root = root(project_dir);
    let now = now_rfc3339();
    let mut created = Vec::new();

    let manifest = serde_json::json!({
        "schema_version": SCHEMA_MANIFEST_V1,
        "project_id": project_id,
        "name": name,
        "created_at": now,
        "owner_user_id": owner_user_id,
        "tier": "free",
        "harness_registry": [],
        "stateroot_layout_version": 1,
    });
    write_json_if_absent(&root.join(MANIFEST_PATH), &manifest, &mut created)?;

    let state = serde_json::json!({
        "schema_version": SCHEMA_PROJECT_STATE_V1,
        "project_id": project_id,
        "objective": "",
        "current_phase": "init",
        "status": "active",
        "last_harness": null,
        "recommended_next_harness": null,
        "task_tree_ref": "project/task-tree.json",
        "updated_at": now,
        "updated_by_harness": "statesmith",
    });
    write_json_if_absent(&root.join(STATE_PATH), &state, &mut created)?;

    write_text_if_absent(
        &root.join("project/objectives.md"),
        "# Objectives\n\nDescribe the project goal and success criteria.\n",
        &mut created,
    )?;
    write_text_if_absent(
        &root.join(INSTRUCTIONS_PATH),
        "# Agent Instructions\n\nShared instructions for all harnesses attached to this StateRoot project.\nHarness-specific guidance lives in `instructions/{harness}.md`.\n",
        &mut created,
    )?;
    write_text_if_absent(
        &root.join(MEMORY_CORE_PATH),
        "# Project Memory\n\nCurated long-term memory for this project.\n",
        &mut created,
    )?;
    write_text_if_absent(&root.join(EPISODIC_PATH), "", &mut created)?;

    let first_run = serde_json::json!({
        "schema_version": "stateroot.first_run.v1",
        "pending": true,
        "created_at": now,
        "first_harness": null,
        "first_session_at": null,
    });
    write_json_if_absent(&root.join(FIRST_RUN_PATH), &first_run, &mut created)?;

    // Collaboration defaults: teams that commit `.stateroot/` get a sane
    // shared/local boundary out of the box (write-if-absent; user edits win).
    ensure_collab_files(&root, &mut created)?;

    let learnings_dir = root.join("learnings");
    if !learnings_dir.exists() {
        std::fs::create_dir_all(&learnings_dir).map_err(io_err(&learnings_dir))?;
        created.push(learnings_dir.to_string_lossy().to_string());
    }

    // History directory starts empty but must exist for later writes.
    let history_dir = root.join(HANDOFF_HISTORY_DIR);
    if !history_dir.exists() {
        std::fs::create_dir_all(&history_dir).map_err(io_err(&history_dir))?;
        created.push(history_dir.to_string_lossy().to_string());
    }

    Ok(created)
}

/// Machine-local and per-person paths inside `.stateroot/` — the do-not-
/// commit set written to `.stateroot/.gitignore` at init and checked by
/// `doctor`. Everything else in the store (goal, plans, learnings, rules,
/// wiki, memory pages, handoff history, tools/mcp.json, transitions) is
/// the shareable state of record for a team.
pub const COLLAB_LOCAL_PATHS: &[&str] = &[
    // Machine-local: search index, transient buffers, delegation pids,
    // sync/compiler cursors, per-machine markers.
    "local/",
    "spool/",
    "delegations/",
    "outbox.jsonl",
    "first-run.json",
    "ingest-gov.json",
    "memories/federation.json",
    "tools/mcp.projections.json",
    // Lineage lives in Git plumbing under refs/stateroot — it travels by
    // explicit ref push, not by committing its index.
    "roots/",
    // Per-person continuity: rewritten or appended constantly, and private.
    // The hot-apex lens compiles per person from the shared wiki; the
    // episodic journal captures raw session input.
    "handoffs/current.json",
    "memories/MEMORY.md",
    "memories/episodic.jsonl",
];

const COLLAB_GITIGNORE: &str = "\
# StateRoot — machine-local and per-person state. Do not commit these.
# Everything else in .stateroot/ (goal, plans, learnings, rules, wiki,
# memory pages, handoff history, project soul, tools/mcp.json) is the
# shareable state of record for a team.

# Machine-local: search index, transient buffers, delegation pids, cursors.
local/
spool/
delegations/
outbox.jsonl
first-run.json
ingest-gov.json
memories/federation.json
tools/mcp.projections.json

# Lineage travels via git refs (refs/stateroot/*), not committed files.
roots/

# Per-person continuity: the hot-apex lens compiles per person from the
# shared wiki; the episodic journal captures raw session input; the current
# handoff is per-session continuity (history/ stays shared).
handoffs/current.json
memories/MEMORY.md
memories/episodic.jsonl
";

const COLLAB_GITATTRIBUTES: &str = "\
# Append-only journals merge by union (keep both sides' lines) when a team
# commits StateRoot state.
*.jsonl merge=union
";

/// Write `.stateroot/.gitignore` + `.stateroot/.gitattributes` when absent
/// (init and install's project refresh; user edits are never overwritten).
pub fn ensure_collab_files(root: &Path, created: &mut Vec<String>) -> Result<(), LocalStoreError> {
    write_text_if_absent(&root.join(".gitignore"), COLLAB_GITIGNORE, created)?;
    write_text_if_absent(&root.join(".gitattributes"), COLLAB_GITATTRIBUTES, created)?;
    Ok(())
}

/// Append one JSON record to `memories/episodic.jsonl`.
pub fn append_episodic(project_dir: &Path, record: &Value) -> Result<(), LocalStoreError> {
    let _guard =
        episodic_guard(project_dir).map_err(io_err(&root(project_dir).join(EPISODIC_PATH)))?;
    let path = root(project_dir).join(EPISODIC_PATH);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io_err(parent))?;
    }
    let mut line = serde_json::to_string(record).map_err(json_err(&path))?;
    line.push('\n');
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(io_err(&path))?;
    file.write_all(line.as_bytes()).map_err(io_err(&path))?;
    report_written(project_dir, EPISODIC_PATH);
    Ok(())
}

/// Append and materialization serialize, preserving complete raw records.
pub fn episodic_guard(project_dir: &Path) -> std::io::Result<crate::safe_io::ResourceLock> {
    crate::safe_io::ResourceLock::acquire(root(project_dir).join("local/locks/episodic.lock"))
        .map_err(std::io::Error::other)
}

pub(crate) fn validated_episodic_suffix<'a>(
    baseline: &[u8],
    journal: &'a [u8],
) -> Result<&'a [u8], &'static str> {
    let suffix = journal.strip_prefix(baseline).ok_or("is not append-only")?;
    if !suffix.is_empty()
        && (suffix.last() != Some(&b'\n')
            || suffix
                .split(|byte| *byte == b'\n')
                .filter(|line| !line.is_empty())
                .any(|line| serde_json::from_slice::<Value>(line).is_err()))
    {
        return Err("contains incomplete or invalid appended bytes");
    }
    Ok(suffix)
}

// ---------------------------------------------------------------------------
// Write-audit ledger (WS3.4)
//
// High-traffic `.stateroot/` writers report each path they touch, so `snap`
// can name writes that BYPASSED the funnel and re-verify ignore rules (the
// privacy net). Cross-process analog of an in-process report set:
// append-only JSONL at `local/written-log.jsonl`, rotated at ~128 KiB.
// Best-effort — reporting never fails the writer.
// ---------------------------------------------------------------------------

const WRITTEN_LOG_REL: &str = "local/written-log.jsonl";
const WRITTEN_LOG_CAP: u64 = 128 * 1024;

// ---------------------------------------------------------------------------
// Fork-worktree context (WS5)
//
// A fork materialized with `fork --worktree` stamps the worktree's
// machine-local store with its lineage identity. Snap/read paths in that
// worktree parent on the fork ref instead of refs/stateroot/latest — the
// fork's line of roots stays its own until an explicit merge.
// ---------------------------------------------------------------------------

const FORK_CONTEXT_REL: &str = "local/fork-context.json";

/// Lineage identity of a fork worktree.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ForkContext {
    /// Schema tag (`stateroot.fork-context.v1`).
    pub schema: String,
    /// Fork name (`refs/stateroot/forks/<fork>`).
    pub fork: String,
    /// Git administrative name when the owning trunk is a linked worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_worktree: Option<String>,
    /// Root the fork branched from.
    pub parent_root: String,
    /// Plan claimed by this fork, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
}

/// Read the worktree's fork context (`None` on the trunk / unreadable).
pub fn fork_context(project_dir: &Path) -> Option<ForkContext> {
    let text = std::fs::read_to_string(root(project_dir).join(FORK_CONTEXT_REL)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Stamp a worktree as a fork checkout (checked atomic replace; local/
/// never syncs).
pub fn write_fork_context(project_dir: &Path, ctx: &ForkContext) -> std::io::Result<()> {
    let path = root(project_dir).join(FORK_CONTEXT_REL);
    let text = serde_json::to_string_pretty(ctx)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    crate::safe_io::atomic_replace(&path, format!("{text}\n").as_bytes())
}

/// `memories/x` → `.stateroot/memories/x` (the form git tree paths take).
/// Always forward slashes: this string is compared against git tree paths,
/// which are platform-independent, so `Path::join` (backslash on Windows)
/// would silently miss every lookup there.
fn stateroot_rel(rel: &str) -> String {
    format!(".stateroot/{}", rel.replace('\\', "/"))
}

/// FNV-1a 128-bit over the last 64 KiB of `bytes` (shared by the ledger
/// and the audit's tree-side recomputation).
pub fn fnv128_tail(bytes: &[u8]) -> String {
    const BASIS: u128 = 0x6c62272e07bb014262b821756295c58d;
    const PRIME: u128 = 0x0000000001000000000000000000013B;
    let tail = &bytes[bytes.len().saturating_sub(65536)..];
    let mut hash: u128 = BASIS;
    for byte in tail {
        hash ^= u128::from(*byte);
        hash = hash.wrapping_mul(PRIME);
    }
    format!("fnv128:{hash:032x}")
}

/// FNV-1a 128-bit over the last 64 KiB + total length (repair Phase 4):
/// non-cryptographic content identity for the write audit — cheap per
/// write even for append-heavy files, strong enough that an earlier
/// legitimate write cannot mask a later direct rewrite.
pub fn content_identity(path: &Path) -> std::io::Result<(u64, String)> {
    let meta = std::fs::metadata(path)?;
    let len = meta.len();
    let mut file = std::fs::File::open(path)?;
    use std::io::{Read as _, Seek as _, SeekFrom};
    let tail = len.min(65536);
    if len > tail {
        file.seek(SeekFrom::End(-(tail as i64)))?;
    }
    let mut buf = Vec::with_capacity(tail as usize);
    file.read_to_end(&mut buf)?;
    Ok((len, fnv128_tail(&buf)))
}

/// Record that `root_rel` (relative to the `.stateroot/` root) was written.
pub fn report_written(project_dir: &Path, root_rel: &str) {
    let path = root(project_dir).join(WRITTEN_LOG_REL);
    let target = root(project_dir).join(root_rel);
    let identity = content_identity(&target)
        .map(|(len, id)| serde_json::json!({"len": len, "id": id}))
        .unwrap_or(serde_json::json!(null));
    let line = format!(
        "{}\n",
        serde_json::json!({
            "ts": now_rfc3339(),
            "path": stateroot_rel(root_rel),
            "identity": identity,
        })
    );
    let _ = (|| -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        file.write_all(line.as_bytes())?;
        file.sync_all()?;
        if file.metadata()?.len() > WRITTEN_LOG_CAP {
            let text = std::fs::read_to_string(&path)?;
            let tail = (WRITTEN_LOG_CAP / 2) as usize;
            let from = text.len().saturating_sub(tail);
            let from = text[from..]
                .find('\n')
                .map(|i| from + i + 1)
                .unwrap_or(from);
            crate::safe_io::atomic_replace(&path, &text.as_bytes()[from..])?;
        }
        Ok(())
    })();
}

/// Latest reported content identity per path with `ts >= since` (RFC3339;
/// empty string matches all). Later lines win — a rewrite updates identity.
pub fn reported_writes_since(
    project_dir: &Path,
    since: &str,
) -> std::collections::BTreeMap<String, serde_json::Value> {
    let path = root(project_dir).join(WRITTEN_LOG_REL);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return std::collections::BTreeMap::new();
    };
    let mut map = std::collections::BTreeMap::new();
    for record in text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|v| {
            v.get("ts")
                .and_then(|t| t.as_str())
                .map(|t| t >= since)
                .unwrap_or(false)
        })
    {
        if let Some(path) = record.get("path").and_then(|p| p.as_str()) {
            map.insert(
                path.to_string(),
                record
                    .get("identity")
                    .cloned()
                    .unwrap_or(serde_json::json!(null)),
            );
        }
    }
    map
}

/// Read the last `limit` episodic records, oldest-of-kept first. Tolerant:
/// unparseable lines are skipped; a missing or empty file yields nothing.
pub fn recent_episodic(project_dir: &Path, limit: usize) -> Vec<Value> {
    let path = root(project_dir).join(EPISODIC_PATH);
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let records: Vec<Value> = text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    records.into_iter().rev().take(limit).rev().collect()
}

/// Stamp `last_activity: {harness, kind, at}` into the current handoff — an
/// additive in-place update under the same convention as `accepted_by`
/// (history files stay immutable; no new handoff is written). Called by
/// checkpoint and snap so the next harness sees who worked last even when no
/// formal handoff exists. Best-effort: never fails on IO.
pub fn stamp_handoff_activity(project_dir: &Path, harness: &str, kind: &str) {
    let path = root(project_dir).join(HANDOFF_CURRENT_PATH);
    let lock = root(project_dir).join("local/locks/handoff-current.lock");
    let Ok(_lock) = crate::safe_io::ResourceLock::acquire(lock) else {
        return;
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let Ok(mut packet) = serde_json::from_str::<Value>(&text) else {
        return;
    };
    packet["last_activity"] = serde_json::json!({
        "harness": harness,
        "kind": kind,
        "at": now_rfc3339(),
    });
    if let Ok(text) = serde_json::to_string_pretty(&packet) {
        if crate::safe_io::atomic_replace(&path, format!("{text}\n").as_bytes()).is_ok() {
            report_written(project_dir, HANDOFF_CURRENT_PATH);
        }
    }
}

/// Persist a handoff packet locally: `handoffs/current.json` plus an immutable
/// copy in `handoffs/history/<ts>-<harness>.json`.
pub fn write_handoff_local(project_dir: &Path, packet: &Value) -> Result<(), LocalStoreError> {
    let root = root(project_dir);
    let current = root.join(HANDOFF_CURRENT_PATH);
    let lock = root.join("local/locks/handoff-current.lock");
    let _lock = crate::safe_io::ResourceLock::acquire(lock).map_err(|err| {
        io_err(&current)(std::io::Error::new(std::io::ErrorKind::WouldBlock, err))
    })?;
    write_handoff_local_locked(project_dir, packet)
}

fn write_handoff_local_locked(project_dir: &Path, packet: &Value) -> Result<(), LocalStoreError> {
    let root = root(project_dir);
    let current = root.join(HANDOFF_CURRENT_PATH);
    let text = serde_json::to_string_pretty(packet).map_err(json_err(&current))?;
    crate::safe_io::atomic_replace(&current, format!("{text}\n").as_bytes())
        .map_err(io_err(&current))?;

    let ts = packet
        .get("created_at")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .replace([':', '.'], "-");
    let harness = packet
        .get("created_by_harness")
        .and_then(|v| v.as_str())
        .unwrap_or("cli");
    let history_dir = root.join(HANDOFF_HISTORY_DIR);
    std::fs::create_dir_all(&history_dir).map_err(io_err(&history_dir))?;
    let history = history_dir.join(format!("{ts}-{harness}.json"));
    crate::safe_io::atomic_replace(&history, format!("{text}\n").as_bytes())
        .map_err(io_err(&history))?;
    report_written(project_dir, HANDOFF_CURRENT_PATH);
    report_written(
        project_dir,
        &format!("{HANDOFF_HISTORY_DIR}/{ts}-{harness}.json"),
    );
    Ok(())
}

/// Read `handoffs/current.json`, or `None` when absent.
pub fn read_handoff_local(project_dir: &Path) -> Result<Option<Value>, LocalStoreError> {
    let path = root(project_dir).join(HANDOFF_CURRENT_PATH);
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let value = serde_json::from_str(&text).map_err(json_err(&path))?;
            Ok(Some(value))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(io_err(&path)(err)),
    }
}

/// Repair a malformed `handoffs/current.json` without editing StateRoot files
/// by hand. Invalid bytes are retained under `local/handoff-quarantine/`; the
/// newest valid immutable history packet is restored when one exists.
///
/// A valid current handoff is a no-op. When no valid history exists, the
/// corrupt current file remains in place and the caller receives the
/// quarantine location so no continuity is fabricated.
pub fn repair_handoff_current(project_dir: &Path) -> Result<HandoffRepair, LocalStoreError> {
    let root = root(project_dir);
    let current = root.join(HANDOFF_CURRENT_PATH);
    let lock = root.join("local/locks/handoff-current.lock");
    let _lock = crate::safe_io::ResourceLock::acquire(lock).map_err(|err| {
        io_err(&current)(std::io::Error::new(std::io::ErrorKind::WouldBlock, err))
    })?;
    let raw = match std::fs::read(&current) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(HandoffRepair {
                quarantined: None,
                restored_from: None,
            })
        }
        Err(err) => return Err(io_err(&current)(err)),
    };
    if serde_json::from_slice::<Value>(&raw).is_ok() {
        return Ok(HandoffRepair {
            quarantined: None,
            restored_from: None,
        });
    }

    let digest = format!("{:x}", sha2::Sha256::digest(&raw));
    let quarantine = root.join("local/handoff-quarantine").join(format!(
        "{}-{}.json",
        now_rfc3339().replace([':', '-'], ""),
        &digest[..16]
    ));
    crate::safe_io::atomic_replace(&quarantine, &raw).map_err(io_err(&quarantine))?;

    let history_dir = root.join(HANDOFF_HISTORY_DIR);
    let mut candidates: Vec<(String, PathBuf, Value)> = match std::fs::read_dir(&history_dir) {
        Ok(entries) => entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                let text = std::fs::read_to_string(&path).ok()?;
                let value = serde_json::from_str::<Value>(&text).ok()?;
                let created = value
                    .get("created_at")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                Some((created, path, value))
            })
            .collect(),
        Err(_) => Vec::new(),
    };
    candidates.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    let Some((_created, restored_from, packet)) = candidates.pop() else {
        return Ok(HandoffRepair {
            quarantined: Some(quarantine),
            restored_from: None,
        });
    };
    let text = serde_json::to_string_pretty(&packet).map_err(json_err(&current))?;
    crate::safe_io::atomic_replace(&current, format!("{text}\n").as_bytes())
        .map_err(io_err(&current))?;
    report_written(project_dir, HANDOFF_CURRENT_PATH);
    Ok(HandoffRepair {
        quarantined: Some(quarantine),
        restored_from: Some(restored_from),
    })
}

/// Rewrite `handoffs/current.json` in place via a mutation closure — used for
/// in-place updates (acceptance marks) that must NOT create a history entry.
/// Returns true when the closure changed the document.
pub fn update_handoff_current(
    project_dir: &Path,
    mutate: impl FnOnce(&mut Value) -> bool,
) -> Result<bool, LocalStoreError> {
    update_or_create_handoff_current(project_dir, |current| {
        let mut packet = current?.clone();
        mutate(&mut packet).then_some(packet)
    })
}

/// Compare/mutate the latest packet, or create a formal history-bearing shell
/// when still absent. The closure runs under the same current-handoff lock as
/// ordinary authored writes; returning None leaves all bytes untouched.
pub fn update_or_create_handoff_current(
    project_dir: &Path,
    mutate: impl FnOnce(Option<&Value>) -> Option<Value>,
) -> Result<bool, LocalStoreError> {
    let path = root(project_dir).join(HANDOFF_CURRENT_PATH);
    let lock = root(project_dir).join("local/locks/handoff-current.lock");
    let _lock = crate::safe_io::ResourceLock::acquire(lock)
        .map_err(|err| io_err(&path)(std::io::Error::new(std::io::ErrorKind::WouldBlock, err)))?;
    let current: Option<Value> = match std::fs::read_to_string(&path) {
        Ok(text) => Some(serde_json::from_str(&text).map_err(json_err(&path))?),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(io_err(&path)(err)),
    };
    let Some(packet) = mutate(current.as_ref()) else {
        return Ok(false);
    };
    if current.is_none() {
        write_handoff_local_locked(project_dir, &packet)?;
    } else {
        let text = serde_json::to_string_pretty(&packet).map_err(json_err(&path))?;
        crate::safe_io::atomic_replace(&path, format!("{text}\n").as_bytes())
            .map_err(io_err(&path))?;
        report_written(project_dir, HANDOFF_CURRENT_PATH);
    }
    Ok(true)
}

/// List local handoff history packets, newest first.
pub fn list_handoffs_local(project_dir: &Path) -> Result<Vec<Value>, LocalStoreError> {
    let dir = root(project_dir).join(HANDOFF_HISTORY_DIR);
    let mut packets = Vec::new();
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(packets),
        Err(err) => return Err(io_err(&dir)(err)),
    };
    let mut names: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(io_err(&dir))?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("json") {
            names.push(path);
        }
    }
    names.sort();
    // History lists newest first: the "what is latest?" question is the
    // common case; filename timestamps make lexicographic == chronological.
    names.reverse();
    for path in names {
        let text = std::fs::read_to_string(&path).map_err(io_err(&path))?;
        let value = serde_json::from_str(&text).map_err(json_err(&path))?;
        packets.push(value);
    }
    Ok(packets)
}

/// Append an offline operation to `.stateroot/outbox.jsonl`.
pub fn outbox_append(project_dir: &Path, op: &Value) -> Result<(), LocalStoreError> {
    let path = root(project_dir).join(OUTBOX_PATH);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io_err(parent))?;
    }
    let mut line = serde_json::to_string(op).map_err(json_err(&path))?;
    line.push('\n');
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(io_err(&path))?;
    file.write_all(line.as_bytes()).map_err(io_err(&path))?;
    Ok(())
}

/// Read all pending outbox operations without removing them.
pub fn outbox_pending(project_dir: &Path) -> Result<Vec<Value>, LocalStoreError> {
    let path = root(project_dir).join(OUTBOX_PATH);
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let mut ops = Vec::new();
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                ops.push(serde_json::from_str(line).map_err(json_err(&path))?);
            }
            Ok(ops)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(io_err(&path)(err)),
    }
}

/// Read all pending outbox operations and clear the queue.
pub fn outbox_drain(project_dir: &Path) -> Result<Vec<Value>, LocalStoreError> {
    let ops = outbox_pending(project_dir)?;
    let path = root(project_dir).join(OUTBOX_PATH);
    if path.exists() {
        std::fs::remove_file(&path).map_err(io_err(&path))?;
    }
    Ok(ops)
}

/// Once-minted ingest key (UUID v7 — time-ordered, ulid-shaped uniqueness).
pub fn mint_ingest_key() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// True when `ingest_key` is already in the consumed ledger.
pub fn ingest_key_consumed(project_dir: &Path, key: &str) -> Result<bool, LocalStoreError> {
    Ok(consumed_key_set(project_dir)?.contains(key))
}

fn consumed_key_set(
    project_dir: &Path,
) -> Result<std::collections::HashSet<String>, LocalStoreError> {
    let path = root(project_dir).join(FINALIZE_CONSUMED_PATH);
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let mut keys = std::collections::HashSet::new();
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                if let Ok(value) = serde_json::from_str::<Value>(line) {
                    if let Some(key) = value.get("ingest_key").and_then(|v| v.as_str()) {
                        keys.insert(key.to_string());
                    }
                }
            }
            Ok(keys)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            Ok(std::collections::HashSet::new())
        }
        Err(err) => Err(io_err(&path)(err)),
    }
}

/// Append `ingest_key` to the consumed ledger (same write the work retires on).
pub fn record_ingest_key_consumed(
    project_dir: &Path,
    key: &str,
    kind: &str,
) -> Result<(), LocalStoreError> {
    let path = root(project_dir).join(FINALIZE_CONSUMED_PATH);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(io_err(parent))?;
    }
    let mut line = serde_json::to_string(&serde_json::json!({
        "ingest_key": key,
        "kind": kind,
        "ts": now_rfc3339(),
    }))
    .map_err(json_err(&path))?;
    line.push('\n');
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(io_err(&path))?;
    file.write_all(line.as_bytes()).map_err(io_err(&path))?;
    Ok(())
}

/// Directory holding canonical skill copies inside `.stateroot/`.
pub const SKILLS_DIR: &str = "skills";

/// A locally available skill discovered under `.stateroot/skills/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSkill {
    /// Directory slug.
    pub slug: String,
    /// `name:` from the SKILL.md frontmatter (falls back to slug).
    pub name: String,
    /// `description:` from the SKILL.md frontmatter (may be empty).
    pub description: String,
}

fn skip_leading_html_comments(text: &str) -> &str {
    let mut rest = text.trim_start();
    while rest.starts_with("<!--") {
        match rest.find("-->") {
            Some(end) => rest = rest[end + 3..].trim_start(),
            None => break,
        }
    }
    rest
}

/// Parse the YAML-ish frontmatter of a SKILL.md (`---` fenced `key: value`).
/// Tolerant by design: unknown lines are ignored, multiline values are not
/// supported (fine for name/description). Leading HTML provenance comments
/// (W7 `stateroot:skill`) are skipped so projected skills still parse.
fn parse_frontmatter(text: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let mut lines = skip_leading_html_comments(text).lines();
    if lines.next().map(str::trim) != Some("---") {
        return pairs;
    }
    for line in lines {
        let line = line.trim_end();
        if line.trim() == "---" {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            let key = key.trim().to_string();
            let value = value
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .to_string();
            if !key.is_empty() {
                pairs.push((key, value));
            }
        }
    }
    pairs
}

/// Scan `.stateroot/skills/*/SKILL.md` for available skills.
pub fn list_local_skills(project_dir: &Path) -> Vec<LocalSkill> {
    let skills_root = root(project_dir).join(SKILLS_DIR);
    let mut skills = Vec::new();
    let entries = match std::fs::read_dir(&skills_root) {
        Ok(entries) => entries,
        Err(_) => return skills,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let slug = entry.file_name().to_string_lossy().to_string();
        let skill_md = path.join("SKILL.md");
        let Ok(text) = std::fs::read_to_string(&skill_md) else {
            continue;
        };
        let pairs = parse_frontmatter(&text);
        let get = |key: &str| {
            pairs
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        let name = {
            let name = get("name");
            if name.is_empty() {
                slug.clone()
            } else {
                name
            }
        };
        skills.push(LocalSkill {
            slug,
            name,
            description: get("description"),
        });
    }
    skills.sort_by(|a, b| a.slug.cmp(&b.slug));
    skills
}

/// Read one local skill's SKILL.md by slug.
pub fn read_local_skill(project_dir: &Path, slug: &str) -> Option<String> {
    let path = root(project_dir)
        .join(SKILLS_DIR)
        .join(slug)
        .join("SKILL.md");
    std::fs::read_to_string(path).ok()
}

/// RFC 3339 UTC timestamp (seconds precision) — lifted verbatim from the
/// monorepo's `auth::token` helper to keep local_store free of the auth module.
pub fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamp_handoff_activity_updates_in_place_without_touching_the_packet() {
        let tmp = tempfile::tempdir().expect("tmp");
        init_skeleton(tmp.path(), "p", "proj", "local").expect("skeleton");
        let packet = serde_json::json!({
            "schema_version": SCHEMA_HANDOFF_V1,
            "project_id": "p", "seq": 1, "created_by_harness": "cli",
            "objective": "keep me", "task": "t", "context_summary": "",
            "next_actions": []
        });
        write_handoff_local(tmp.path(), &packet).expect("write");
        stamp_handoff_activity(tmp.path(), "kimi", "checkpoint");
        let text =
            std::fs::read_to_string(root(tmp.path()).join(HANDOFF_CURRENT_PATH)).expect("read");
        let after: Value = serde_json::from_str(&text).expect("json");
        let activity = &after["last_activity"];
        assert_eq!(activity["harness"], "kimi");
        assert_eq!(activity["kind"], "checkpoint");
        assert!(activity["at"].as_str().is_some_and(|t| !t.is_empty()));
        assert_eq!(after["objective"], "keep me", "body untouched");
        // Idempotent: a later stamp replaces, never accumulates.
        stamp_handoff_activity(tmp.path(), "codex", "root");
        let text =
            std::fs::read_to_string(root(tmp.path()).join(HANDOFF_CURRENT_PATH)).expect("read");
        let after: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(after["last_activity"]["harness"], "codex");
    }

    #[test]
    fn recent_episodic_reads_the_tail_and_tolerates_gaps() {
        let tmp = tempfile::tempdir().expect("tmp");
        assert!(recent_episodic(tmp.path(), 5).is_empty(), "missing file");
        for i in 0..7 {
            append_episodic(
                tmp.path(),
                &serde_json::json!({"ts": format!("t{i}"), "note": format!("note {i}")}),
            )
            .expect("append");
        }
        let records = recent_episodic(tmp.path(), 3);
        let notes: Vec<&str> = records
            .iter()
            .filter_map(|r| r.get("note").and_then(|v| v.as_str()))
            .collect();
        assert_eq!(
            notes,
            ["note 4", "note 5", "note 6"],
            "last 3, oldest first"
        );
    }

    #[test]
    fn local_skills_scan_and_read() {
        let tmp = tempfile::tempdir().expect("tmp");
        let skill_dir = root(tmp.path()).join(SKILLS_DIR).join("demo");
        std::fs::create_dir_all(&skill_dir).expect("mkdir");
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "<!-- stateroot:skill origin=learning_review harness=statesmith version=1 -->\n---\nname: demo-skill\ndescription: Does demo things\n---\n\n# Demo\n",
        )
        .expect("write");
        // A directory without SKILL.md is skipped.
        std::fs::create_dir_all(root(tmp.path()).join(SKILLS_DIR).join("broken")).expect("mkdir2");

        let skills = list_local_skills(tmp.path());
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].slug, "demo");
        assert_eq!(skills[0].name, "demo-skill");
        assert_eq!(skills[0].description, "Does demo things");
        assert!(read_local_skill(tmp.path(), "demo")
            .expect("read")
            .contains("# Demo"));
        assert!(read_local_skill(tmp.path(), "missing").is_none());
    }

    #[test]
    fn skeleton_matches_canonical_layout() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let created = init_skeleton(tmp.path(), "proj-1", "demo", "default").expect("init");
        assert!(!created.is_empty());
        assert!(is_stateroot_dir(tmp.path()));

        let root = root(tmp.path());
        for rel in [
            MANIFEST_PATH,
            STATE_PATH,
            "project/objectives.md",
            INSTRUCTIONS_PATH,
            MEMORY_CORE_PATH,
            EPISODIC_PATH,
            FIRST_RUN_PATH,
        ] {
            assert!(root.join(rel).is_file(), "missing {rel}");
        }
        assert!(!root.join(SOUL_PATH).exists());
        assert!(!root.join(USER_PROFILE_PATH).exists());
        assert!(root.join(HANDOFF_HISTORY_DIR).is_dir());

        let manifest = read_manifest(tmp.path()).expect("read").expect("manifest");
        assert_eq!(manifest["schema_version"], SCHEMA_MANIFEST_V1);
        assert_eq!(manifest["project_id"], "proj-1");
        assert_eq!(manifest["name"], "demo");
        assert_eq!(manifest["stateroot_layout_version"], 1);

        let state: Value = serde_json::from_str(
            &std::fs::read_to_string(root.join(STATE_PATH)).expect("state file"),
        )
        .expect("state json");
        assert_eq!(state["schema_version"], SCHEMA_PROJECT_STATE_V1);
        assert_eq!(state["status"], "active");

        // Idempotent: second run creates nothing and keeps content.
        let created_again = init_skeleton(tmp.path(), "proj-1", "demo", "default").expect("init2");
        assert!(created_again.is_empty());
    }

    #[test]
    fn collab_files_written_once_and_user_edits_win() {
        let tmp = tempfile::tempdir().expect("tempdir");
        init_skeleton(tmp.path(), "p", "n", "default").expect("init");
        let r = root(tmp.path());
        let ignore = std::fs::read_to_string(r.join(".gitignore")).expect("gitignore");
        assert!(ignore.contains("memories/episodic.jsonl"));
        assert!(ignore.contains("handoffs/current.json"));
        assert!(ignore.contains("roots/"));
        assert!(ignore.contains("Do not commit"), "guidance present");
        let attrs = std::fs::read_to_string(r.join(".gitattributes")).expect("gitattributes");
        assert!(attrs.contains("merge=union"));
        // User edits are never overwritten by a refresh.
        std::fs::write(r.join(".gitignore"), "# custom\n").expect("edit");
        let mut created = Vec::new();
        ensure_collab_files(&r, &mut created).expect("refresh");
        assert!(created.is_empty(), "nothing rewritten: {created:?}");
        let after = std::fs::read_to_string(r.join(".gitignore")).expect("read");
        assert_eq!(after, "# custom\n");
    }

    #[test]
    fn episodic_append_writes_jsonl() {
        let tmp = tempfile::tempdir().expect("tempdir");
        init_skeleton(tmp.path(), "p", "n", "default").expect("init");
        append_episodic(
            tmp.path(),
            &serde_json::json!({"ts": "t1", "note": "first"}),
        )
        .expect("append 1");
        append_episodic(
            tmp.path(),
            &serde_json::json!({"ts": "t2", "note": "second"}),
        )
        .expect("append 2");
        let text = std::fs::read_to_string(root(tmp.path()).join(EPISODIC_PATH)).expect("read");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        let first: Value = serde_json::from_str(lines[0]).expect("json");
        assert_eq!(first["note"], "first");
    }

    #[test]
    fn handoff_write_read_and_history() {
        let tmp = tempfile::tempdir().expect("tempdir");
        init_skeleton(tmp.path(), "p", "n", "default").expect("init");
        let packet = serde_json::json!({
            "schema_version": SCHEMA_HANDOFF_V1,
            "project_id": "p",
            "seq": 1,
            "created_at": "2026-07-18T12:00:00Z",
            "created_by_harness": "statesmith",
        });
        write_handoff_local(tmp.path(), &packet).expect("write");
        let read = read_handoff_local(tmp.path())
            .expect("read")
            .expect("packet");
        assert_eq!(read["seq"], 1);
        let history = list_handoffs_local(tmp.path()).expect("history");
        assert_eq!(history.len(), 1);

        // History lists newest first. Harness names are chosen so the
        // filename tiebreak agrees with the timestamp order.
        let second = serde_json::json!({
            "schema_version": SCHEMA_HANDOFF_V1,
            "project_id": "p",
            "seq": 2,
            "created_at": "2026-07-18T12:05:00Z",
            "created_by_harness": "zzz-harness",
        });
        write_handoff_local(tmp.path(), &second).expect("write 2");
        let history = list_handoffs_local(tmp.path()).expect("history 2");
        assert_eq!(history.len(), 2);
        assert_eq!(history[0]["seq"], 2, "newest first");
        assert_eq!(history[1]["seq"], 1);
    }

    #[test]
    fn handoff_repair_quarantines_corruption_and_restores_newest_history() {
        let tmp = tempfile::tempdir().expect("tempdir");
        init_skeleton(tmp.path(), "p", "n", "default").expect("init");
        let older = serde_json::json!({
            "schema_version": SCHEMA_HANDOFF_V1,
            "project_id": "p",
            "seq": 1,
            "created_at": "2026-07-18T12:00:00Z",
            "created_by_harness": "statesmith",
        });
        let newer = serde_json::json!({
            "schema_version": SCHEMA_HANDOFF_V1,
            "project_id": "p",
            "seq": 2,
            "created_at": "2026-07-19T12:00:00Z",
            "created_by_harness": "codex",
        });
        write_handoff_local(tmp.path(), &older).expect("older");
        write_handoff_local(tmp.path(), &newer).expect("newer");
        let current = root(tmp.path()).join(HANDOFF_CURRENT_PATH);
        std::fs::write(&current, b"{\"seq\":2}\ntrailing corruption").expect("corrupt");

        let repaired = repair_handoff_current(tmp.path()).expect("repair");
        let quarantine = repaired.quarantined.expect("quarantine");
        assert_eq!(
            std::fs::read(&quarantine).expect("saved corrupt bytes"),
            b"{\"seq\":2}\ntrailing corruption"
        );
        assert!(repaired.restored_from.is_some(), "history restored");
        assert_eq!(
            read_handoff_local(tmp.path())
                .expect("read")
                .expect("packet")["seq"],
            2
        );
    }

    #[test]
    fn concurrent_activity_stamps_never_leave_torn_handoff_json() {
        let tmp = tempfile::tempdir().expect("tempdir");
        init_skeleton(tmp.path(), "p", "n", "default").expect("init");
        let packet = serde_json::json!({
            "schema_version": SCHEMA_HANDOFF_V1,
            "project_id": "p",
            "seq": 1,
            "created_at": "2026-07-18T12:00:00Z",
            "created_by_harness": "statesmith",
        });
        write_handoff_local(tmp.path(), &packet).expect("write");
        let mut writers = Vec::new();
        for n in 0..8 {
            let project = tmp.path().to_path_buf();
            writers.push(std::thread::spawn(move || {
                stamp_handoff_activity(&project, &format!("h{n}"), "checkpoint");
            }));
        }
        for writer in writers {
            writer.join().expect("stamp thread");
        }
        let current = root(tmp.path()).join(HANDOFF_CURRENT_PATH);
        let text = std::fs::read_to_string(current).expect("read");
        assert!(
            serde_json::from_str::<Value>(&text).is_ok(),
            "torn JSON: {text}"
        );
    }

    #[test]
    fn outbox_append_pending_drain() {
        let tmp = tempfile::tempdir().expect("tempdir");
        init_skeleton(tmp.path(), "p", "n", "default").expect("init");
        assert!(outbox_pending(tmp.path()).expect("pending").is_empty());
        outbox_append(
            tmp.path(),
            &serde_json::json!({"kind": "checkpoint", "note": "n1"}),
        )
        .expect("append");
        outbox_append(tmp.path(), &serde_json::json!({"kind": "handoff"})).expect("append");
        let pending = outbox_pending(tmp.path()).expect("pending");
        assert_eq!(pending.len(), 2);
        let drained = outbox_drain(tmp.path()).expect("drain");
        assert_eq!(drained.len(), 2);
        assert!(outbox_pending(tmp.path())
            .expect("pending after")
            .is_empty());
    }

    #[test]
    fn find_project_root_walks_up_from_nested_cwd() {
        let tmp = tempfile::tempdir().expect("tempdir");
        init_skeleton(tmp.path(), "p", "n", "default").expect("init");
        let nested = tmp.path().join("src").join("nested");
        std::fs::create_dir_all(&nested).expect("mkdir");
        let found = find_project_root(&nested).expect("walk-up");
        assert_eq!(found, tmp.path());
        assert!(find_project_root(tmp.path().parent().expect("parent")).is_none());
    }
}

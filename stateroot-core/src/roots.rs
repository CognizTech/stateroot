//! Git-plumbing roots (M2) — the files-first centerpiece.
//!
//! A **root** is a `git commit-tree` of the working state: project files
//! (honoring root `.gitignore` and `.staterootignore` via
//! [`crate::sync_engine::ignore`], plus hardcoded `.git/` / `.stateroot/local/`)
//! plus the `.stateroot/` tree itself. Commits live under
//! `refs/stateroot/roots/<hash>` with `refs/stateroot/latest` as the head
//! pointer; the user's branch log and index are never touched (plumbing
//! only — no checkout, no `refs/heads/*`, no index writes).
//!
//! Revert is append-only: a NEW root whose tree equals the target root's
//! tree. Forks are branch refs under `refs/stateroot/forks/` (kept out of
//! `refs/heads/` so the user's branch list stays clean; the report prints
//! the worktree command for real materialization).
//!
//! Lineage self-containment: the transition + root-manifest files are
//! written right after their commit, so every snapshot carries the full
//! history *up to its predecessor* (a root cannot contain its own hash —
//! the egg comes after the chicken by construction).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::local_store::{self, now_rfc3339};
use crate::sync_engine::ignore::IgnoreRules;
use crate::wiki::{
    native_inbox_appended, normalize_inbox_bullet, parse_native_log, NativeLogBlock,
};

/// Binary marker so `strings` can prove WS3(1-3) is in the linked CLI.
#[used]
static WS3_ROOTS_COMMIT_LOCK: &str = "WS3_ROOTS_COMMIT_LOCK";

/// Ref namespace for root commits.
pub const ROOTS_REF_PREFIX: &str = "refs/stateroot/roots/";
/// Head pointer to the latest root.
pub const LATEST_REF: &str = "refs/stateroot/latest";
/// Ref namespace for fork materializations.
pub const FORKS_REF_PREFIX: &str = "refs/stateroot/forks/";
/// `.stateroot/roots/<hash>.json`.
pub const ROOTS_DIR: &str = "roots";
/// `.stateroot/transitions/<id>.json`.
pub const TRANSITIONS_DIR: &str = "transitions";
/// `.stateroot/forks/<name>.json`.
pub const FORKS_DIR: &str = "forks";
/// Default wall-clock budget for an explicit merged-worktree cleanup retry.
pub const MERGE_CLEANUP_BUDGET: Duration = Duration::from_secs(5);
/// Automatic checkpoint snapshots must return promptly even in a dependency
/// tree accidentally left outside the project's ignore rules.
pub const AUTO_SNAPSHOT_TIME_BUDGET: Duration = Duration::from_secs(10);
pub const AUTO_SNAPSHOT_ENTRY_LIMIT: u64 = 100_000;
pub const AUTO_SNAPSHOT_BYTE_LIMIT: u64 = 512 * 1024 * 1024;
// Allow time for both the capture and its confirming scan on large checkouts.
const DEFERRED_SNAPSHOT_TIME_BUDGET: Duration = Duration::from_secs(90);
const SNAPSHOT_RETRY_DELAY: chrono::TimeDelta = chrono::TimeDelta::minutes(5);

#[cfg(test)]
thread_local! {
    /// Per-test override for the automatic-snapshot entry limit. A thread
    /// local, not a static: a parallel test must never see another test's
    /// injected budget.
    static TEST_AUTO_SNAPSHOT_ENTRY_LIMIT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static TEST_BEFORE_LIVE_REBUILD: std::cell::RefCell<Option<PublicationObserver>> = const { std::cell::RefCell::new(None) };
    static TEST_BEFORE_ROOT_PUBLICATION: std::cell::RefCell<Option<PublicationObserver>> = const { std::cell::RefCell::new(None) };
    static TEST_FAIL_PUBLICATION_PHASE:std::cell::Cell<u8> = const {std::cell::Cell::new(0)};
    static TEST_BEFORE_STORE_OVERWRITE:std::cell::RefCell<Option<PublicationObserver>> = const {std::cell::RefCell::new(None)};
    static TEST_FORK_FAILURE_PHASE: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    static TEST_BEFORE_FORK_TEMP_CLEANUP: std::cell::RefCell<Option<PublicationObserver>> = const { std::cell::RefCell::new(None) };
    static TEST_AFTER_FORK_CLAIM: std::cell::RefCell<Option<PublicationObserver>> = const { std::cell::RefCell::new(None) };
    static TEST_BEFORE_FORK_ROLLBACK: std::cell::RefCell<Option<PublicationObserver>> = const { std::cell::RefCell::new(None) };
    static TEST_BEFORE_FORK_RETIREMENT: std::cell::RefCell<Option<PublicationObserver>> = const { std::cell::RefCell::new(None) };
    static TEST_BEFORE_FORK_CLOSE_GUARDS: std::cell::RefCell<Option<PublicationObserver>> = const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
type PublicationObserver = Box<dyn FnOnce(&Path)>;
#[cfg(test)]
type CleanupObserver = Box<dyn FnOnce(&Path) + Send>;

fn publication_observer(_project_dir: &Path) {
    #[cfg(test)]
    if let Some(observer) = TEST_BEFORE_ROOT_PUBLICATION.with(|slot| slot.borrow_mut().take()) {
        observer(_project_dir);
    }
}

fn live_rebuild_observer(_project_dir: &Path) {
    #[cfg(test)]
    if let Some(observer) = TEST_BEFORE_LIVE_REBUILD.with(|slot| slot.borrow_mut().take()) {
        observer(_project_dir);
    }
}

fn publication_fault(_phase: u8) -> Result<(), RootsError> {
    #[cfg(test)]
    if TEST_FAIL_PUBLICATION_PHASE.with(|value| value.get() == _phase) {
        TEST_FAIL_PUBLICATION_PHASE.with(|value| value.set(0));
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "injected publication write failure",
        )
        .into());
    }
    Ok(())
}

/// Lock only mutable families this materialization actually changes. The
/// order follows existing writers (memory -> wiki -> episodic; segment ->
/// projection). Unchanged and append-only identity-addressed paths are not
/// overwritten by checkout.
pub(crate) fn materialization_guards(
    repo: &Repository,
    project: &Path,
    before: git2::Oid,
    target: git2::Oid,
    retain_controls: bool,
) -> Result<Vec<crate::safe_io::ResourceLock>, RootsError> {
    materialization_guards_retaining_main(repo, project, before, target, retain_controls, &[])
}

fn materialization_requirements(
    repo: &Repository,
    project: &Path,
    before: git2::Oid,
    target: git2::Oid,
    retain_controls: bool,
    keep_main: &[RetainedMainPath],
) -> Result<(BTreeSet<String>, Vec<String>), RootsError> {
    let before = repo.find_tree(before)?;
    let target = repo.find_tree(target)?;
    let delta = repo.diff_tree_to_tree(Some(&before), Some(&target), None)?;
    let mut names = BTreeSet::new();
    let mut unsupported = Vec::new();
    for change in delta.deltas() {
        let Some(path) = change
            .new_file()
            .path()
            .or_else(|| change.old_file().path())
        else {
            continue;
        };
        let path = path.to_string_lossy().replace('\\', "/");
        if IgnoreRules::none().is_ignored(&path, false) {
            continue;
        }
        let Some(relative) = path.strip_prefix(".stateroot/") else {
            continue;
        };
        if let Some(selection) = keep_main.iter().find(|selection| selection.path == path) {
            verify_retained_main_paths(&target, std::slice::from_ref(selection))?;
            let live_matches = match std::fs::symlink_metadata(project.join(&path)) {
                Ok(metadata) if metadata.file_type().is_file() => {
                    selection.blob.as_deref()
                        == Some(
                            repo.blob(&std::fs::read(project.join(&path))?)?
                                .to_string()
                                .as_str(),
                        )
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    selection.blob.is_none() && selection.mode.is_none()
                }
                Err(error) => return Err(error.into()),
                _ => false,
            };
            if !live_matches {
                return Err(RootsError::Merge(format!(
                    "retained main path `{path}` changed; nothing overwritten or published; explicitly stage it again"
                )));
            }
            // This exact path already has the selected live bytes. Publication
            // must leave it untouched, rather than inventing a writer lock.
            continue;
        }
        if receiver_owned_path(&path, retain_controls) {
            continue;
        }
        if relative.starts_with("learnings/") {
            names.insert("01-learnings".into());
        } else if relative.starts_with("plans/") || relative.starts_with("plan-bindings/") {
            names.insert("02-plans".into());
        } else if relative == local_store::MEMORY_CORE_PATH {
            names.insert("03-memory".into());
        } else if relative.starts_with("wiki/") || relative.starts_with("memories/pages/") {
            names.insert("04-wiki".into());
        } else if relative == local_store::EPISODIC_PATH {
            names.insert("05-episodic".into());
        } else if relative.starts_with("handoffs/") {
            names.insert("06-handoff-write".into());
            names.insert("07-handoff-current".into());
        } else if let Some(key) = relative
            .strip_prefix("spool/acknowledgements/")
            .and_then(|name| name.strip_suffix(".json"))
        {
            let entry = target
                .get_path(Path::new(&path))
                .or_else(|_| before.get_path(Path::new(&path)))?;
            let blob = repo.find_blob(entry.id())?;
            let Ok(segment) = crate::observations::acknowledgement_segment(blob.content(), key)
            else {
                unsupported.push(path);
                continue;
            };
            names.insert(format!(
                "08-segment:{}",
                segment.strip_suffix(".jsonl").unwrap()
            ));
        } else if relative.starts_with("spool/segments/") {
            let name = relative.strip_prefix("spool/segments/").unwrap();
            let stem = name
                .strip_suffix(".jsonl")
                .or_else(|| name.strip_suffix(".frontier.json"))
                .or_else(|| name.strip_suffix(".sealed.json"));
            if let Some(stem) = stem {
                names.insert(format!("08-segment:{stem}"));
            }
        } else if relative == "spool/current.json" {
            names.insert("09-projection".into());
        } else if relative.starts_with("rules/") {
            names.insert("10-rules".into());
        } else if relative.starts_with("skills/") {
            names.insert("11-skills".into());
        } else if relative.starts_with("tools/") {
            names.insert("12-tools".into());
        } else if relative == "soul/OVERLAY.md" {
            // An authored project overlay has no independent managed mutator:
            // soul propose/edit write the user-global canonical soul, outside
            // this project tree. Root materialization is its only CLI writer.
        } else if relative.starts_with("roots/")
            || relative.starts_with("transitions/")
            || relative == "reproducibility.json"
        {
            // Root publication already holds the lineage resource.
        } else {
            unsupported.push(path);
        }
    }
    Ok((names, unsupported))
}

fn unsupported_store_writes(paths: &[String]) -> RootsError {
    RootsError::Merge(format!(
        "no safe concurrent-writer contract for changed existing state paths; nothing overwritten or published; preserve/reconcile their source explicitly: {}",
        paths.join(", ")
    ))
}

fn materialization_guards_retaining_main(
    repo: &Repository,
    project: &Path,
    before: git2::Oid,
    target: git2::Oid,
    retain_controls: bool,
    keep_main: &[RetainedMainPath],
) -> Result<Vec<crate::safe_io::ResourceLock>, RootsError> {
    let (names, unsupported) =
        materialization_requirements(repo, project, before, target, retain_controls, keep_main)?;
    if !unsupported.is_empty() {
        return Err(unsupported_store_writes(&unsupported));
    }
    let mut guards = Vec::new();
    for name in names {
        let guard = match name.as_str() {
            "01-learnings" => crate::learnings::write_guard(project, project, "project")?,
            "02-plans" => crate::plans::write_guard(project).map_err(RootsError::Merge)?,
            "03-memory" => crate::hot_apex::write_guard(project)?,
            "04-wiki" => crate::wiki::write_guard(project)?,
            "05-episodic" => local_store::episodic_guard(project)?,
            "06-handoff-write" => crate::safe_io::ResourceLock::acquire(
                local_store::root(project).join("local/locks/handoff-write.lock"),
            )
            .map_err(crate::safe_io::RefCasError::from)?,
            "07-handoff-current" => crate::safe_io::ResourceLock::acquire(
                local_store::root(project).join("local/locks/handoff-current.lock"),
            )
            .map_err(crate::safe_io::RefCasError::from)?,
            "09-projection" => crate::safe_io::ResourceLock::acquire(
                local_store::root(project).join("spool/current.lock"),
            )
            .map_err(crate::safe_io::RefCasError::from)?,
            "10-rules" => crate::rules::write_guard(project)?,
            "11-skills" => {
                crate::skill_federation::write_guard(project).map_err(RootsError::Merge)?
            }
            "12-tools" => crate::mcp_federation::write_guard(project).map_err(RootsError::Merge)?,
            _ => crate::safe_io::ResourceLock::acquire(
                local_store::root(project)
                    .join("spool/segments")
                    .join(format!(
                        "{}.lock",
                        name.strip_prefix("08-segment:").unwrap()
                    )),
            )
            .map_err(crate::safe_io::RefCasError::from)?,
        };
        guards.push(guard);
    }
    Ok(guards)
}

fn observed_materialized_tree(
    repo: &Repository,
    project: &Path,
    planned: git2::Oid,
    parent: git2::Oid,
) -> Result<git2::Oid, RootsError> {
    let actual = build_tree(repo, project)?.tree;
    let expected = repo.find_tree(planned)?;
    let observed = repo.find_tree(actual)?;
    let delta = repo.diff_tree_to_tree(Some(&expected), Some(&observed), None)?;
    if delta.deltas().any(|delta| {
        delta
            .new_file()
            .path()
            .or_else(|| delta.old_file().path())
            .is_some_and(|path| !path.starts_with(".stateroot"))
    }) {
        let recovery = commit_root(repo, actual, &[parent], "materialization recovery")?;
        repo.reference(
            &format!("{}{recovery}", lineage_refs(repo)?.roots),
            recovery,
            true,
            "materialization recovery",
        )?;
        return Err(RootsError::Merge(format!("late project write detected during materialization; no latest root published; current bytes left intact and retained at recovery root {recovery}; inspect/reconcile before retry")));
    }
    // Unchanged paths were not overwritten. Store-only arrivals remain live
    // and are pinned here rather than silently discarded by a frozen tree.
    Ok(actual)
}
/// Root manifest schema.
pub const ROOT_SCHEMA: &str = "stateroot.root.local.v1";
/// Transition schema (same shape family as the server variant).
pub const TRANSITION_SCHEMA: &str = "stateroot.transition.local.v1";

/// Errors from the roots engine.
#[derive(Debug, thiserror::Error)]
pub enum RootsError {
    /// git2 plumbing failure.
    #[error(transparent)]
    Git(#[from] git2::Error),
    /// Local filesystem failure.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// Local store failure.
    #[error(transparent)]
    Store(#[from] local_store::LocalStoreError),
    /// JSON (de)serialization failure.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// A named object does not exist.
    #[error("{0}")]
    NotFound(String),
    /// A merge cannot complete cleanly (conflicts or nothing to fold).
    #[error("{0}")]
    Merge(String),
    /// A fork name is not portable across filesystems and git refnames.
    #[error("{0}")]
    InvalidForkName(String),
    /// An automatic snapshot reached its bounded scan budget. The checkpoint
    /// itself remains durable; only its optional root is skipped.
    #[error("automatic snapshot skipped: {0}")]
    SnapshotBudget(String),
    /// Ref CAS / mandatory-lock failure.
    #[error(transparent)]
    RefCas(#[from] crate::safe_io::RefCasError),
}

/// Checkout-local root metadata provenance; Git remains the content authority.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RootMetadataAvailability {
    CheckoutSidecar,
    CheckoutSidecarAbsentGitRetained,
    CheckoutSidecarUnavailable,
}

/// Persisted root manifest (`.stateroot/roots/<hash>.json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RootManifest {
    /// Sidecar availability/integrity; content authority always comes from Git.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub metadata_status: String,
    /// Checkout-local metadata provenance; retained Git authority is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata_availability: Option<RootMetadataAvailability>,
    /// Schema id.
    #[serde(default)]
    pub schema_version: String,
    /// Commit hash.
    #[serde(default)]
    pub id: String,
    /// Parent root hashes (0 = genesis, 1 = previous root).
    #[serde(default)]
    pub parents: Vec<String>,
    /// Creation timestamp (RFC 3339).
    #[serde(default)]
    pub created_at: String,
    /// Harness that created the root.
    #[serde(default)]
    pub created_by_harness: String,
    /// Free-text creation reason.
    #[serde(default)]
    pub created_reason: String,
    /// Project files pinned (the `.stateroot/` tree is not counted).
    #[serde(default)]
    pub files_pinned: i64,
    /// `full` | `state_only` (empty/ignored project tree).
    #[serde(default)]
    pub coverage: String,
    /// Total pinned bytes (large-repo guard; sync warns past the cap).
    #[serde(default)]
    pub tree_bytes: u64,
}

/// A transition linking from-root → to-root.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Transition {
    /// Schema id.
    #[serde(default)]
    pub schema_version: String,
    /// Transition id (uuid v7 — time-ordered).
    #[serde(default)]
    pub id: String,
    /// Source root (empty for genesis).
    #[serde(default)]
    pub from_root: String,
    /// Destination root.
    #[serde(default)]
    pub to_root: String,
    /// `snapshot` | `revert`.
    #[serde(default)]
    pub kind: String,
    /// Objective at transition time (from project state).
    #[serde(default)]
    pub objective: String,
    /// Harness that drove it.
    #[serde(default)]
    pub harness: String,
    /// Evidence bag (reason, revert_to, …).
    #[serde(default)]
    pub evidence: Value,
    /// Creation timestamp.
    #[serde(default)]
    pub created_at: String,
}

/// Open the repo at `dir`, or `git init` it (M1 rule: non-git folders get a
/// silent repo). A parent repo is NOT reused — the project dir is the sync
/// root, and snapshotting an ancestor's whole tree would be wrong.
pub fn ensure_repo(dir: &Path) -> Result<Repository, RootsError> {
    if let Some((owner, _)) = reconciliation_owner(dir)? {
        return Ok(Repository::open(owner)?);
    }
    if dir.join(".git").exists() {
        return Ok(git2::Repository::open(dir)?);
    }
    Ok(git2::Repository::init(dir)?)
}

use git2::Repository;

mod scope;
pub(crate) use scope::recorded_project;
pub use scope::{lineage_refs, LineageRefs};
mod lifecycle;
mod local_merge;
pub use lifecycle::{
    fork_lifecycle, park_fork, reconcile_retirements, reopen_fork, retire_eligible_fork,
    retirement_candidates, retirement_checkout, storage_lifecycle_report,
};
pub use local_merge::{pending_merge_brief, MergeBrief};

fn signature() -> Result<git2::Signature<'static>, git2::Error> {
    git2::Signature::now("StateRoot", "local@stateroot")
}

/// Build a git tree from the working directory honoring the ignore rules.
/// Returns the tree oid and the number of project (non-`.stateroot`) files.
/// Large-repo guard threshold (sync warn): trees beyond this get a
/// `.staterootignore` hint.
pub const TREE_SIZE_WARN_BYTES: u64 = 200 * 1024 * 1024;

/// The outcome of one `build_tree` run (tree + counters for proof tests).
#[derive(Debug, Clone)]
pub(crate) struct TreeBuild {
    pub(crate) tree: git2::Oid,
    pub(crate) pinned: i64,
    /// Files reused from the stat index without re-hashing.
    #[allow(dead_code)]
    pub(crate) index_hits: u64,
    /// Files read + hashed this run.
    #[allow(dead_code)]
    pub(crate) index_misses: u64,
}

/// Machine-local stat index (`.stateroot/local/blob_index.json` — never
/// pinned into roots, never synced). Maps rel path → ((mtime secs, nanos),
/// len, oid).
///
/// The reuse rule is git's racy-clean rule, not naive stat matching: a
/// stored blob is reused only when the file's mtime is STRICTLY OLDER than
/// the index's own write time. Anything newer-or-equal is re-hashed — on
/// filesystems with lying or coarse mtimes (DrvFs) that costs extra hashes
/// (safe), never stale roots (correct). A missing or corrupt index is the
/// recovery path: one full re-hash, then the index is rewritten.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct BlobIndex {
    #[serde(default)]
    owner: PathBuf,
    written_at: (u64, u32),
    entries: std::collections::HashMap<String, ((u64, u32), u64, String)>,
}

fn blob_index_path(dir: &Path) -> PathBuf {
    dir.join(".stateroot/local/blob_index.json")
}

fn load_blob_index(dir: &Path, owner: &Path) -> BlobIndex {
    let text = std::fs::read_to_string(blob_index_path(dir)).unwrap_or_default();
    serde_json::from_str::<BlobIndex>(&text)
        .ok()
        .filter(|index| index.owner == owner)
        .unwrap_or_default()
}

fn write_blob_index(dir: &Path, index: &BlobIndex) {
    let path = blob_index_path(dir);
    let Ok(text) = serde_json::to_string(index) else {
        return;
    };
    let _ = crate::safe_io::atomic_replace(&path, text.as_bytes());
}

fn now_stamp() -> (u64, u32) {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| (d.as_secs(), d.subsec_nanos()))
        .unwrap_or((0, 0))
}

struct ScanBudget {
    started: Instant,
    time_limit: Duration,
    entries: u64,
    bytes: u64,
    top_level: BTreeSet<String>,
    generated: BTreeSet<String>,
}

impl ScanBudget {
    fn new(started: Instant, time_limit: Duration) -> Self {
        Self {
            started,
            time_limit,
            entries: 0,
            bytes: 0,
            top_level: BTreeSet::new(),
            generated: BTreeSet::new(),
        }
    }

    fn observe_entry(&mut self, rel: &str) -> Result<(), RootsError> {
        self.entries += 1;
        if let Some(top) = rel.split('/').next().filter(|part| !part.is_empty()) {
            self.top_level.insert(top.to_string());
        }
        self.check()
    }

    fn observe_bytes(&mut self, bytes: u64) -> Result<(), RootsError> {
        self.bytes = self.bytes.saturating_add(bytes);
        self.check()
    }

    fn check(&self) -> Result<(), RootsError> {
        let elapsed = self.started.elapsed();
        if elapsed <= self.time_limit
            && self.entries <= automatic_snapshot_entry_limit()
            && self.bytes <= AUTO_SNAPSHOT_BYTE_LIMIT
        {
            return Ok(());
        }
        let reason = if elapsed > self.time_limit {
            format!("{}ms time budget", elapsed.as_millis())
        } else if self.entries > automatic_snapshot_entry_limit() {
            format!("{} visited entries", self.entries)
        } else {
            format!("{} scanned bytes", self.bytes)
        };
        let top_level = self
            .top_level
            .iter()
            .take(8)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let generated = self
            .generated
            .iter()
            .take(4)
            .map(|s| format!("`/{s}/`"))
            .collect::<Vec<_>>();
        let hint = if generated.is_empty() {
            String::new()
        } else {
            format!("; review generated paths {}", generated.join(", "))
        };
        Err(RootsError::SnapshotBudget(format!(
            "{reason}; review root .gitignore or .staterootignore (top-level paths seen: {top_level}){hint}"
        )))
    }
}

fn automatic_snapshot_entry_limit() -> u64 {
    #[cfg(test)]
    {
        let limit = TEST_AUTO_SNAPSHOT_ENTRY_LIMIT.with(std::cell::Cell::get);
        if limit > 0 {
            return limit;
        }
    }
    // Test-only override for CLI integration fixtures (the spawned binary
    // has no access to test thread-locals). Never set in production.
    if let Some(limit) = std::env::var("STATEROOT_TEST_AUTO_SNAPSHOT_ENTRY_LIMIT")
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
    {
        if limit > 0 {
            return limit;
        }
    }
    AUTO_SNAPSHOT_ENTRY_LIMIT
}

/// Build the working tree without the automatic scan limits.
fn build_tree(repo: &Repository, dir: &Path) -> Result<TreeBuild, RootsError> {
    build_tree_with_budget(repo, dir, None, TreeScope::Full)
}

const PENDING_SNAPSHOT_SCHEMA: &str = "stateroot.automatic-snapshot-skip.v1";

/// Checkout-local record of an incomplete snapshot. Older budget-skip records
/// are still readable and eligible for the background retry.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct PendingSnapshot {
    schema_version: String,
    #[serde(default)]
    generation: String,
    pub at: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<chrono::DateTime<chrono::Utc>>,
}

fn pending_snapshot_path(project_dir: &Path) -> PathBuf {
    local_store::root(project_dir).join("local/automatic-snapshot-skip.json")
}

pub fn pending_snapshot(project_dir: &Path) -> Result<Option<PendingSnapshot>, RootsError> {
    let bytes = match std::fs::read(pending_snapshot_path(project_dir)) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    let pending: PendingSnapshot = serde_json::from_slice(&bytes)?;
    if pending.schema_version != PENDING_SNAPSHOT_SCHEMA {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "unsupported pending snapshot record",
        )
        .into());
    }
    Ok(Some(pending))
}

fn update_pending_snapshot(
    project_dir: &Path,
    edit: impl FnOnce(&mut Option<PendingSnapshot>),
) -> Result<Option<PendingSnapshot>, RootsError> {
    let lock = local_store::root(project_dir).join("local/locks/automatic-snapshot-skip.lock");
    let _guard = crate::safe_io::ResourceLock::acquire(lock).map_err(std::io::Error::other)?;
    let previous = pending_snapshot(project_dir)?;
    let mut current = previous.clone();
    edit(&mut current);
    if current != previous {
        let path = pending_snapshot_path(project_dir);
        if let Some(record) = &current {
            crate::safe_io::atomic_replace_json(&path, &serde_json::to_value(record)?)?;
        } else {
            std::fs::remove_file(path)?;
        }
    }
    Ok(current)
}

fn clear_observed_snapshot(project_dir: &Path, observed: Option<&PendingSnapshot>) {
    if let Some(observed) = observed {
        if let Err(err) = update_pending_snapshot(project_dir, |current| {
            if current.as_ref() == Some(observed) {
                *current = None;
            }
        }) {
            tracing::warn!(%err, "could not clear the pending snapshot record");
        }
    }
}

fn snapshot_retry_due(record: &PendingSnapshot) -> bool {
    record.retry_after.is_none_or(|at| at <= chrono::Utc::now())
}

/// Cheap due check used by the existing detached continuity worker.
pub fn has_due_snapshot_retry(project_dir: &Path) -> bool {
    pending_snapshot(project_dir)
        .ok()
        .flatten()
        .is_some_and(|record| snapshot_retry_due(&record))
}

/// Attempt a bounded catch-up of current files. The later snapshot carries
/// its own timing and never rewrites the root attached to an earlier handoff.
pub fn retry_pending_snapshot(project_dir: &Path) -> Result<(), RootsError> {
    let mut claimed = false;
    let observed = update_pending_snapshot(project_dir, |current| {
        if let Some(record) = current.as_mut().filter(|record| snapshot_retry_due(record)) {
            record.retry_after = Some(chrono::Utc::now() + SNAPSHOT_RETRY_DELAY);
            claimed = true;
        }
    })?;
    let Some(observed) = observed.filter(|_| claimed) else {
        return Ok(());
    };
    match snap_if_changed_with_scan(
        project_dir,
        "cli",
        "deferred snapshot of current checkout",
        None,
        Some(DEFERRED_SNAPSHOT_TIME_BUDGET),
    ) {
        Ok(_) => clear_observed_snapshot(project_dir, Some(&observed)),
        Err(err) => {
            update_pending_snapshot(project_dir, |current| {
                if let Some(record) = current.as_mut().filter(|record| **record == observed) {
                    record.detail = format!("background retry: {err}");
                }
            })?;
            return Err(err);
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TreeScope {
    Full,
    ProductPreview,
    ProductVerification,
}

/// Build the working tree and report its pin count and blob cache hits.
fn build_tree_with_budget(
    repo: &Repository,
    dir: &Path,
    mut budget: Option<&mut ScanBudget>,
    scope: TreeScope,
) -> Result<TreeBuild, RootsError> {
    let rules = IgnoreRules::load(dir);
    let index_written_at = now_stamp();
    let owner = repo.commondir().canonicalize()?;
    let index = if scope == TreeScope::ProductVerification {
        BlobIndex::default()
    } else {
        load_blob_index(dir, &owner)
    };
    let odb = repo.odb()?;
    let mut next_index = BlobIndex {
        owner,
        written_at: index_written_at,
        ..Default::default()
    };
    let mut hits = 0u64;
    let mut misses = 0u64;
    #[allow(clippy::too_many_arguments)]
    fn walk(
        repo: &Repository,
        odb: &git2::Odb<'_>,
        known_blobs: &mut std::collections::HashSet<(git2::Oid, u64)>,
        root: &Path,
        dir: &Path,
        rules: &IgnoreRules,
        product_only: bool,
        index: &BlobIndex,
        next_index: &mut BlobIndex,
        budget: &mut Option<&mut ScanBudget>,
        hits: &mut u64,
        misses: &mut u64,
        pinned: &mut i64,
    ) -> Result<Option<git2::Oid>, RootsError> {
        let mut builder = repo.treebuilder(None)?;
        let mut any = false;
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<_, _>>()?;
        entries.sort();
        for path in entries {
            let name = match path.file_name().and_then(|n| n.to_str()) {
                Some(name) => name.to_string(),
                None => continue,
            };
            let rel = path
                .strip_prefix(root)
                .map(|r| r.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            // Verification binds source bytes. Never even inspect a store
            // entry, including a symlink or an unreadable store directory.
            if product_only && rel == ".stateroot" {
                continue;
            }
            if let Some(budget) = budget.as_deref_mut() {
                budget.observe_entry(&rel)?;
            }
            if rel == ".stateroot/local" || rel.starts_with(".stateroot/local/") {
                continue;
            }
            let meta = match std::fs::metadata(&path) {
                Ok(meta) => meta,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err.into()),
            };
            if rules.is_ignored(&rel, meta.is_dir()) {
                continue;
            }
            if meta.is_dir() {
                if let Some(budget) = budget.as_deref_mut() {
                    if matches!(
                        name.as_str(),
                        "node_modules" | ".venv" | "target" | "__pycache__"
                    ) && budget.generated.len() < 4
                    {
                        budget.generated.insert(rel.clone());
                    }
                }
                if let Some(sub) = walk(
                    repo,
                    odb,
                    known_blobs,
                    root,
                    &path,
                    rules,
                    product_only,
                    index,
                    next_index,
                    budget,
                    hits,
                    misses,
                    pinned,
                )? {
                    builder.insert(&name, sub, 0o040000)?;
                    any = true;
                }
            } else if meta.is_file() {
                let len = meta.len();
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| (d.as_secs(), d.subsec_nanos()))
                    .unwrap_or((0, 0));
                // Racy-clean reuse: only strictly-older mtimes trust the index.
                let reused = index
                    .entries
                    .get(&rel)
                    .filter(|(stored_mtime, stored_len, _)| {
                        *stored_mtime == mtime && *stored_len == len && mtime < index.written_at
                    })
                    .and_then(|(_, _, oid)| git2::Oid::from_str(oid).ok())
                    .filter(|oid| {
                        known_blobs.contains(&(*oid, len))
                            || odb.read_header(*oid).is_ok_and(|(size, kind)| {
                                kind == git2::ObjectType::Blob && size as u64 == len
                            })
                    });
                let blob = match reused {
                    Some(oid) => {
                        *hits += 1;
                        next_index
                            .entries
                            .insert(rel.clone(), (mtime, len, oid.to_string()));
                        oid
                    }
                    None => {
                        *misses += 1;
                        // Charge the byte budget for reads, not stat-index hits.
                        if let Some(budget) = budget.as_deref_mut() {
                            budget.observe_bytes(len)?;
                        }
                        let (bytes, cacheable) = read_validated(&path, len, mtime, &rel)?;
                        let oid = if bytes.len() <= 65536 {
                            let id = git2::Oid::hash_object(git2::ObjectType::Blob, &bytes)?;
                            if !known_blobs.contains(&(id, bytes.len() as u64)) {
                                repo.blob(&bytes)?;
                            }
                            id
                        } else {
                            repo.blob(&bytes)?
                        };
                        if cacheable {
                            next_index
                                .entries
                                .insert(rel.clone(), (mtime, len, oid.to_string()));
                        }
                        oid
                    }
                };
                if next_index.entries.contains_key(&rel) {
                    known_blobs.insert((blob, len));
                }
                builder.insert(&name, blob, 0o100644)?;
                any = true;
                if !rel.starts_with(".stateroot/") && rel != ".stateroot" {
                    *pinned += 1;
                }
            }
            // Symlinks and special files are skipped (M2 minimal).
        }
        if any {
            Ok(Some(builder.write()?))
        } else {
            Ok(None)
        }
    }
    let mut pinned = 0i64;
    let walked = walk(
        repo,
        &odb,
        &mut std::collections::HashSet::new(),
        dir,
        dir,
        &rules,
        scope != TreeScope::Full,
        &index,
        &mut next_index,
        &mut budget,
        &mut hits,
        &mut misses,
        &mut pinned,
    );
    if scope != TreeScope::ProductVerification
        && matches!(&walked, Err(RootsError::SnapshotBudget(_)))
        && !next_index.entries.is_empty()
    {
        // Progress is only a cache. A retry still walks the entire current
        // tree. Carry forward unvisited blobs only if their original index
        // already considered them older than its own write timestamp.
        for (path, cached) in index.entries {
            if cached.0 < index.written_at {
                next_index.entries.entry(path).or_insert(cached);
            }
        }
        write_blob_index(dir, &next_index);
    }
    let tree = walked?;
    // An empty tree is legal (state_only roots before any project file).
    let tree = match tree {
        Some(oid) => oid,
        None => repo.treebuilder(None)?.write()?,
    };
    if scope == TreeScope::Full {
        write_blob_index(dir, &next_index);
    }
    Ok(TreeBuild {
        tree,
        pinned,
        index_hits: hits,
        index_misses: misses,
    })
}

/// Read a file for a blob with metadata validation BEFORE and AFTER the
/// read (repair Phase 4): a short/torn or mid-write read retries with
/// backoff; a file that never stabilizes is an honest error, never a
/// silently wrong blob.
fn read_validated(
    path: &Path,
    expected_len: u64,
    expected_mtime: (u64, u32),
    relative: &str,
) -> std::io::Result<(Vec<u8>, bool)> {
    for attempt in 0..4 {
        let journal = relative.starts_with(SPOOL_SEGMENTS_PREFIX) && relative.ends_with(".jsonl");
        let log = receiver_delegation_log_path(relative);
        let bytes = if journal || log {
            use std::io::Read;
            let mut bytes = Vec::new();
            std::fs::File::open(path)?
                .take(expected_len)
                .read_to_end(&mut bytes)?;
            bytes
        } else {
            crate::fs_lock::read_with_retry(path)?
        };
        let after = std::fs::metadata(path)?;
        let after_len = after.len();
        let after_mtime = after
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| (d.as_secs(), d.subsec_nanos()))
            .unwrap_or((0, 0));
        if after_len == expected_len
            && after_mtime == expected_mtime
            && bytes.len() as u64 == expected_len
        {
            return Ok((bytes, true));
        }
        if log && after_len > expected_len && bytes.len() as u64 == expected_len {
            use std::io::Read;
            let mut check = Vec::new();
            std::fs::File::open(path)?
                .take(expected_len)
                .read_to_end(&mut check)?;
            if bytes == check {
                return Ok((bytes, false));
            }
            break;
        }
        if journal && after_len > expected_len {
            // Capture owns this lock through append, fsync and frontier
            // replacement. Read one complete generation on contention. Never
            // cache its bytes against the earlier stat or edit the live file.
            let _guard = crate::safe_io::ResourceLock::acquire(path.with_extension("lock"))
                .map_err(std::io::Error::other)?;
            let generation = crate::fs_lock::read_with_retry(path)?;
            if generation.len() as u64 >= after_len
                && generation.starts_with(&bytes)
                && generation.ends_with(b"\n")
            {
                return Ok((generation, false));
            }
            break;
        }
        if relative.starts_with(".stateroot/delegations/") && relative.ends_with(".json")
            || relative == SPOOL_CURRENT_PATH
            || (relative.starts_with(SPOOL_SEGMENTS_PREFIX) && relative.ends_with(".json"))
        {
            // These writers replace a complete file atomically. Only accept
            // a stable re-read, never cache it with the previous metadata.
            let generation = crate::fs_lock::read_with_retry(path)?;
            if generation.len() as u64 == after_len
                && std::fs::metadata(path)?.modified()? == after.modified()?
            {
                return Ok((generation, false));
            }
        }
        if attempt < 3 {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!("file kept changing mid-read: {}", path.display()),
    ))
}

/// Informational only. Never label an unreadable checkout as the primary trunk.
pub fn lineage_refname(project_dir: &Path) -> String {
    lineage_refname_checked(project_dir).unwrap_or_else(|_| "unavailable".to_owned())
}

/// Compute the checkout's exact publication ref. A linked Git worktree can
/// be an independent StateRoot trunk or a registered StateRoot fork.
pub fn lineage_refname_checked(project_dir: &Path) -> Result<String, RootsError> {
    if reconciliation_owner(project_dir)?.is_some() {
        return Err(RootsError::Merge(
            "reconciliation candidates cannot advance lineage; stage and continue from the owning project".into(),
        ));
    }
    let context_path = local_store::root(project_dir).join("local/fork-context.json");
    let context = if context_path.try_exists()? {
        Some(local_store::fork_context(project_dir).ok_or_else(|| {
            RootsError::Merge(format!(
                "fork context at {} is unreadable — refusing to fall back to the trunk",
                context_path.display()
            ))
        })?)
    } else {
        None
    };
    if !project_dir.join(".git").try_exists()? {
        return Ok(context
            .map(|c| format!("{FORKS_REF_PREFIX}{}", c.fork))
            .unwrap_or_else(|| LATEST_REF.to_owned()));
    }
    let repo = Repository::open(project_dir)?;
    let refs = lineage_refs(&repo)?;
    match context {
        Some(context) => {
            validate_fork_name(&context.fork)?;
            Ok(refs.fork(&context.fork))
        }
        None => Ok(refs.latest),
    }
}

fn latest_oid_for(repo: &Repository, project_dir: &Path) -> Result<Option<git2::Oid>, RootsError> {
    let refname = lineage_refname_checked(project_dir)?;
    match repo.refname_to_id(&refname) {
        Ok(oid) => {
            validate_root_project(repo, project_dir, &repo.find_commit(oid)?)?;
            Ok(Some(oid))
        }
        Err(e)
            if e.code() == git2::ErrorCode::NotFound && refname == lineage_refs(repo)?.latest =>
        {
            Ok(None)
        }
        Err(err) => Err(RootsError::Merge(format!(
            "fork lineage ref {refname} is missing ({err}) — refusing to fall back to the trunk"
        ))),
    }
}

fn read_objective(project_dir: &Path) -> String {
    let path = local_store::root(project_dir).join(local_store::STATE_PATH);
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|state| {
            state
                .get("objective")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
        .unwrap_or_default()
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<(), RootsError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let pretty = serde_json::to_string_pretty(value)?;
    crate::safe_io::atomic_replace(path, format!("{pretty}\n").as_bytes())?;
    Ok(())
}

fn commit_root(
    repo: &Repository,
    tree: git2::Oid,
    parents: &[git2::Oid],
    message: &str,
) -> Result<git2::Oid, RootsError> {
    let sig = signature()?;
    let tree = repo.find_tree(tree)?;
    let parent_commits: Vec<git2::Commit> = parents
        .iter()
        .map(|oid| repo.find_commit(*oid))
        .collect::<Result<_, _>>()?;
    let parent_refs: Vec<&git2::Commit> = parent_commits.iter().collect();
    Ok(repo.commit(None, &sig, &sig, message, &tree, &parent_refs)?)
}

#[allow(clippy::too_many_arguments)]
fn persist_root(
    repo: &Repository,
    project_dir: &Path,
    oid: git2::Oid,
    parent_hashes: Vec<String>,
    harness: &str,
    reason: &str,
    files_pinned: i64,
    tree_bytes: u64,
    kind: &str,
    evidence: Value,
    lineage_guard: Option<&crate::safe_io::ResourceLock>,
) -> Result<(RootManifest, Transition), RootsError> {
    // The lineage write span — per-hash ref, tip check, tip write — holds
    // the ref's resource lock for the WHOLE span (repair Phase 4): two
    // simultaneous identical commits can no longer collide on libgit2's
    // per-ref lock file, and the caller's parent must still be the tip
    // (CAS). Acquisition failure fails closed.
    let hash = oid.to_string();
    let expected_parent: Option<git2::Oid> = parent_hashes
        .first()
        .and_then(|h| git2::Oid::from_str(h).ok());
    let lock_dir = local_store::root(project_dir).join("local/locks");
    let lineage = lineage_refname_checked(project_dir)?;
    let _lock = if lineage_guard.is_none() {
        Some(
            crate::safe_io::ResourceLock::acquire(crate::safe_io::ref_lock_path(
                &lock_dir, &lineage,
            ))
            .map_err(crate::safe_io::RefCasError::from)?,
        )
    } else {
        None
    };
    // WS5: inside a fork worktree this advances the fork's tip ref, so the
    // trunk's `latest` is untouched by fork-side work (and vice versa).
    let current = repo.refname_to_id(&lineage).ok();
    if current != expected_parent {
        return Err(crate::safe_io::RefCasError::Moved {
            refname: lineage,
            expected: expected_parent
                .map(|o| o.to_string())
                .unwrap_or_else(|| "<none>".into()),
            current: current
                .map(|o| o.to_string())
                .unwrap_or_else(|| "<none>".into()),
        }
        .into());
    }
    // Retain the immutable candidate even when a later metadata/tip write
    // fails. Its receipt readout distinguishes retention from publication.
    repo.reference(
        &format!("{}{hash}", lineage_refs(repo)?.roots),
        oid,
        true,
        "retained root",
    )?;

    let from = parent_hashes.first().cloned().unwrap_or_default();
    let transition = Transition {
        schema_version: TRANSITION_SCHEMA.into(),
        id: uuid::Uuid::now_v7().to_string(),
        from_root: from,
        to_root: hash.clone(),
        kind: kind.into(),
        objective: read_objective(project_dir),
        harness: harness.into(),
        evidence,
        created_at: now_rfc3339(),
    };
    let root = local_store::root(project_dir);
    let transition_rel = format!("{TRANSITIONS_DIR}/{}.json", transition.id);
    publication_fault(1).and_then(|()|write_json(&root.join(&transition_rel), &transition)).map_err(|error|
        RootsError::Merge(format!("root {hash} retained but not published: transition write failed: {error}; latest unchanged")))?;
    // Root-generated writes go through the same provenance funnel
    // (Phase 4) — the next snap's audit must be empty for a clean flow.
    local_store::report_written(project_dir, &transition_rel);

    let coverage = if files_pinned == 0 {
        "state_only"
    } else {
        "full"
    };
    let manifest = RootManifest {
        metadata_status: "recorded".into(),
        metadata_availability: Some(RootMetadataAvailability::CheckoutSidecar),
        schema_version: ROOT_SCHEMA.into(),
        id: hash,
        parents: parent_hashes,
        created_at: now_rfc3339(),
        created_by_harness: harness.into(),
        created_reason: reason.into(),
        files_pinned,
        coverage: coverage.into(),
        tree_bytes,
    };
    let manifest_rel = format!("{ROOTS_DIR}/{}.json", manifest.id);
    publication_fault(2).and_then(|()|write_json(&root.join(&manifest_rel), &manifest)).map_err(|error|
        RootsError::Merge(format!("root {} retained but not published: manifest write failed: {error}; latest unchanged",manifest.id)))?;
    local_store::report_written(project_dir, &manifest_rel);
    // Metadata durability precedes tip publication. An I/O failure must not
    // report failure after silently publishing a root whose disk state the
    // caller is about to roll back.
    publication_fault(3)?;
    let published = match expected_parent {
        Some(old) => repo.reference_matching(&lineage, oid, true, old, "latest root"),
        None => repo.reference(&lineage, oid, false, "first root"),
    };
    match published {
        Ok(_) => {}
        Err(e)
            if matches!(
                e.code(),
                git2::ErrorCode::Modified | git2::ErrorCode::Exists | git2::ErrorCode::NotFound
            ) =>
        {
            return Err(crate::safe_io::RefCasError::Moved {
                refname: lineage.clone(),
                expected: expected_parent
                    .map_or_else(|| "<none>".to_owned(), |oid| oid.to_string()),
                current: repo
                    .refname_to_id(&lineage)
                    .map_or_else(|_| "<none>".to_owned(), |oid| oid.to_string()),
            }
            .into());
        }
        Err(error) => return Err(error.into()),
    }
    Ok((manifest, transition))
}

/// `snap`: commit-tree the working state, link to the previous root.
pub fn create_root(
    project_dir: &Path,
    harness: &str,
    reason: &str,
    snap_ctx: Option<&crate::snap_context::SnapContext>,
) -> Result<(RootManifest, Transition), RootsError> {
    lineage_refname_checked(project_dir)?;
    let pending = pending_snapshot(project_dir).ok().flatten();
    let repo = ensure_repo(project_dir)?;
    let build = build_tree(&repo, project_dir)?;
    let result = commit_new_root(
        &repo,
        project_dir,
        build.tree,
        build.pinned,
        harness,
        reason,
        snap_ctx,
    )?;
    clear_observed_snapshot(project_dir, pending.as_ref());
    Ok(result)
}

/// Capture only if the full lineage tip still matches. None requires an empty lineage.
pub fn create_root_expected(
    project_dir: &Path,
    harness: &str,
    reason: &str,
    snap_ctx: Option<&crate::snap_context::SnapContext>,
    expected: Option<&str>,
) -> Result<(RootManifest, Transition), RootsError> {
    let lineage = lineage_refname_checked(project_dir)?;
    let repo = ensure_repo(project_dir)?;
    let guard = crate::safe_io::ResourceLock::acquire(crate::safe_io::ref_lock_path(
        &local_store::root(project_dir).join("local/locks"),
        &lineage,
    ))
    .map_err(crate::safe_io::RefCasError::from)?;
    let current = latest_oid_for(&repo, project_dir)?.map(|oid| oid.to_string());
    if current.as_deref() != expected {
        return Err(RootsError::Merge(
            "checkpoint capture refused: expected local root changed".into(),
        ));
    }
    let pending = pending_snapshot(project_dir).ok().flatten();
    let build = build_tree(&repo, project_dir)?;
    let result = commit_new_root_locked(
        &repo,
        project_dir,
        build.tree,
        build.pinned,
        harness,
        reason,
        snap_ctx,
        Some(&guard),
    )?;
    clear_observed_snapshot(project_dir, pending.as_ref());
    Ok(result)
}

/// Outcome of an automatic snap attempt (`snap_if_changed`).
#[derive(Debug)]
pub enum SnapOutcome {
    /// The project tree moved since the last root — a new root was created.
    /// Transition is boxed to keep the enum small next to `Unchanged`.
    Created(RootManifest, Box<Transition>),
    /// Project files are identical to the last root — no root created.
    Unchanged {
        /// The root that still describes the current project tree.
        root: String,
    },
}

/// Automatic snap for agent-independent surfaces (checkpoint, turn end).
/// Lineage must never depend on an agent remembering to run `snap`: a root
/// is created ONLY when project files changed since the last root.
/// Bookkeeping churn inside `.stateroot/` is not work and never creates one.
pub fn snap_if_changed(
    project_dir: &Path,
    harness: &str,
    reason: &str,
    snap_ctx: Option<&crate::snap_context::SnapContext>,
) -> Result<SnapOutcome, RootsError> {
    lineage_refname_checked(project_dir)?;
    let pending = pending_snapshot(project_dir).ok().flatten();
    let result = snap_if_changed_with_scan(
        project_dir,
        harness,
        reason,
        snap_ctx,
        Some(AUTO_SNAPSHOT_TIME_BUDGET),
    );
    match &result {
        Ok(_) => clear_observed_snapshot(project_dir, pending.as_ref()),
        Err(err) => {
            if let Err(write_err) = update_pending_snapshot(project_dir, |current| {
                let retry_after = current.as_ref().and_then(|record| record.retry_after);
                let at = current
                    .as_ref()
                    .map_or_else(now_rfc3339, |record| record.at.clone());
                *current = Some(PendingSnapshot {
                    schema_version: PENDING_SNAPSHOT_SCHEMA.into(),
                    generation: uuid::Uuid::now_v7().to_string(),
                    at,
                    detail: err.to_string(),
                    retry_after,
                });
            }) {
                tracing::warn!(%write_err, "could not record pending snapshot");
            }
        }
    }
    result
}

/// Snapshot for an explicit, evidence-bearing operation. It uses the same
/// unchanged-tree and racing-writer reconciliation as automatic snapshots,
/// but completes the full scan rather than applying the hook time budget.
pub fn snap_if_changed_explicit(
    project_dir: &Path,
    harness: &str,
    reason: &str,
    snap_ctx: Option<&crate::snap_context::SnapContext>,
) -> Result<SnapOutcome, RootsError> {
    let pending = pending_snapshot(project_dir).ok().flatten();
    let result = snap_if_changed_with_scan(project_dir, harness, reason, snap_ctx, None)?;
    clear_observed_snapshot(project_dir, pending.as_ref());
    Ok(result)
}

fn snap_if_changed_with_scan(
    project_dir: &Path,
    harness: &str,
    reason: &str,
    snap_ctx: Option<&crate::snap_context::SnapContext>,
    time_limit: Option<Duration>,
) -> Result<SnapOutcome, RootsError> {
    lineage_refname_checked(project_dir)?;
    let repo = ensure_repo(project_dir)?;
    let started = Instant::now();
    let scan = |scope| {
        let mut budget = time_limit.map(|limit| ScanBudget::new(started, limit));
        build_tree_with_budget(&repo, project_dir, budget.as_mut(), scope)
    };
    // A racing snap can publish a tree built before another racer finished
    // writing.  CAS makes the roots a chain, but does not by itself make the
    // winning tree include that later filesystem state.  Re-read after each
    // publish and append one reconciled root when real project files moved.
    const RECONCILE_RETRIES: usize = 8;
    for attempt in 0..=RECONCILE_RETRIES {
        // Establish that a snapshot is warranted before staging growing
        // internal logs. Staging an unchanged checkpoint would leave an
        // unreferenced whole-file blob for every capture since the last scan.
        if let Some(parent) = latest_oid_for(&repo, project_dir)? {
            let preview = scan(TreeScope::ProductPreview)?;
            if !project_files_changed(&repo, parent, preview.tree)?
                && latest_oid_for(&repo, project_dir)? == Some(parent)
            {
                return Ok(SnapOutcome::Unchanged {
                    root: parent.to_string(),
                });
            }
        }
        let build = scan(TreeScope::Full)?;
        if let Some(parent) = latest_oid_for(&repo, project_dir)? {
            if !project_files_changed(&repo, parent, build.tree)? {
                return Ok(SnapOutcome::Unchanged {
                    root: parent.to_string(),
                });
            }
        }
        let (manifest, transition) = commit_new_root(
            &repo,
            project_dir,
            build.tree,
            build.pinned,
            harness,
            reason,
            snap_ctx,
        )?;
        let published = git2::Oid::from_str(&manifest.id)?;
        let observed = scan(TreeScope::ProductPreview)?;
        if project_files_changed(&repo, published, observed.tree)? {
            if attempt < RECONCILE_RETRIES {
                continue;
            }
            return Err(RootsError::SnapshotBudget(
                "checkout kept changing during snapshot verification".into(),
            ));
        }
        return Ok(SnapOutcome::Created(manifest, Box::new(transition)));
    }
    unreachable!("bounded reconciliation loop always returns")
}

/// True when `new_tree` differs from `parent_root`'s tree anywhere outside
/// `.stateroot/`. The store's own bookkeeping (checkpoints, handoff stamps)
/// must not fabricate lineage.
fn project_files_changed(
    repo: &Repository,
    parent_root: git2::Oid,
    new_tree: git2::Oid,
) -> Result<bool, RootsError> {
    let old_tree = repo.find_commit(parent_root)?.tree()?;
    let new_tree = repo.find_tree(new_tree)?;
    let diff = repo.diff_tree_to_tree(Some(&old_tree), Some(&new_tree), None)?;
    Ok(diff.deltas().any(|delta| {
        let path = delta.new_file().path().or_else(|| delta.old_file().path());
        path.map(|p| !p.starts_with(".stateroot")).unwrap_or(true)
    }))
}

/// Compare eligible project files against the supplied checkpoint.
pub fn working_files_match_checkpoint(project: &Path, root: &str) -> Result<bool, RootsError> {
    let repo = ensure_repo(project)?;
    product_files_match(&repo, project, git2::Oid::from_str(root)?)
}

pub(crate) fn product_files_match(
    repo: &Repository,
    project: &Path,
    root: git2::Oid,
) -> Result<bool, RootsError> {
    let mut budget = ScanBudget::new(Instant::now(), Duration::MAX);
    let preview =
        build_tree_with_budget(repo, project, Some(&mut budget), TreeScope::ProductPreview)?;
    Ok(!project_files_changed(repo, root, preview.tree)?)
}

/// Eligible project bytes only: bookkeeping roots may move without changing
/// the input a command checked. Uses the same declared exclusions as roots.
pub fn current_product_tree(project: &Path) -> Result<String, RootsError> {
    let repo = ensure_repo(project)?;
    Ok(
        build_tree_with_budget(&repo, project, None, TreeScope::ProductVerification)?
            .tree
            .to_string(),
    )
}

/// Read-only, bounded comparison against an already captured eligible tree.
/// Missing objects or exhausted budgets are unavailable evidence, not a pass.
pub fn product_tree_matches(project: &Path, id: &str) -> Result<bool, String> {
    use std::io::Read;
    let owner = repository_owner(project).map_err(|e| e.to_string())?;
    let repo = Repository::open(owner).map_err(|e| e.to_string())?;
    let tree = repo
        .find_tree(git2::Oid::from_str(id).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let mut expected = std::collections::BTreeMap::new();
    let mut visited = 0usize;
    tree.walk(git2::TreeWalkMode::PreOrder, |dir, entry| {
        visited += 1;
        if visited > 4096 {
            return git2::TreeWalkResult::Abort;
        }
        if entry.kind() == Some(git2::ObjectType::Blob) {
            expected.insert(
                format!("{dir}{}", entry.name().unwrap_or_default()),
                entry.id(),
            );
        }
        git2::TreeWalkResult::Ok
    })
    .map_err(|e| e.to_string())?;
    if visited > 4096 {
        return Err("source comparison entry budget exceeded".into());
    }
    let mut declarations = Vec::new();
    for name in [".gitignore", ".staterootignore"] {
        let mut bytes = Vec::new();
        match std::fs::File::open(project.join(name)) {
            Ok(file) => {
                file.take(1024 * 1024 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|e| e.to_string())?;
                if bytes.len() > 1024 * 1024 {
                    return Err("ignore declaration diagnostic budget exceeded".into());
                }
                declarations.push(Some(String::from_utf8(bytes).map_err(|e| e.to_string())?));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => declarations.push(None),
            Err(error) => return Err(error.to_string()),
        }
    }
    let rules = crate::sync_engine::ignore::IgnoreRules::from_contents(
        project,
        declarations[0].as_deref(),
        declarations[1].as_deref(),
    );
    let mut stack = vec![project.to_path_buf()];
    let start = std::time::Instant::now();
    let mut entries = 0usize;
    let mut bytes = 0u64;
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
            entries += 1;
            if entries > 4096 || start.elapsed() > Duration::from_secs(10) {
                return Err("source comparison budget exceeded".into());
            }
            let path = entry.map_err(|e| e.to_string())?.path();
            if path.file_name().and_then(|name| name.to_str()).is_none() {
                continue;
            }
            let rel = path
                .strip_prefix(project)
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .replace('\\', "/");
            if rel == ".stateroot" || rel == ".git" {
                continue;
            }
            if rules.is_ignored(&rel, path.is_dir()) {
                continue;
            }
            if path.is_dir() {
                stack.push(path);
            } else if path.is_file() {
                let Some(oid) = expected.remove(&rel) else {
                    return Ok(false);
                };
                let size = std::fs::metadata(&path).map_err(|e| e.to_string())?.len();
                let remaining = 64 * 1024 * 1024 - bytes;
                if size > remaining {
                    return Err("source comparison byte budget exceeded".into());
                }
                let mut content = Vec::new();
                std::fs::File::open(path)
                    .map_err(|e| e.to_string())?
                    .take(remaining + 1)
                    .read_to_end(&mut content)
                    .map_err(|e| e.to_string())?;
                if content.len() as u64 > remaining {
                    return Err("source comparison byte budget exceeded".into());
                }
                bytes += content.len() as u64;
                if content != repo.find_blob(oid).map_err(|e| e.to_string())?.content() {
                    return Ok(false);
                }
            }
        }
    }
    Ok(expected.is_empty())
}

// ---------------------------------------------------------------------------
// Write audit (WS3.4)
//
// Two checks run at every parented root creation, recorded into the
// transition's evidence:
// 1. **Funnel drift** — `.stateroot/` paths (minus `local/`) that changed
//    since the parent root but were never reported through
//    `local_store::report_written`. The funnel only tracks our own
//    high-traffic writers (episodic, handoffs, plans); project code is
//    out of scope by design.
// 2. **Privacy re-verification** — every path in the NEW tree is re-run
//    through the ignore rules. The build walk applies them on the way in;
//    this is the independent net for a rule bug ever letting one through.
// ---------------------------------------------------------------------------

/// Audit outcome for the transition evidence (empty vecs → nothing recorded).
pub struct WriteAudit {
    /// Changed-but-unreported `.stateroot/` paths (capped).
    pub unreported: Vec<String>,
    /// Total unreported count before capping.
    pub unreported_total: usize,
    /// Tree paths that fail the ignore rules (capped).
    pub privacy_violations: Vec<String>,
    /// Total violation count before capping.
    pub privacy_violations_total: usize,
}

const AUDIT_CAP: usize = 20;

fn audit_writes(
    repo: &Repository,
    project_dir: &Path,
    parent: git2::Oid,
    new_tree: git2::Oid,
) -> WriteAudit {
    // Changed `.stateroot/` paths since the parent, with content identity
    // (Phase 4): a path reported once can never mask a later direct
    // rewrite — the tree's content must match the ledger's latest report.
    let mut changed: Vec<(String, u64, String)> = Vec::new();
    if let (Ok(old), Ok(new)) = (
        repo.find_commit(parent).and_then(|c| c.tree()),
        repo.find_tree(new_tree),
    ) {
        if let Ok(diff) = repo.diff_tree_to_tree(Some(&old), Some(&new), None) {
            for delta in diff.deltas() {
                let path = delta.new_file().path();
                let Some(p) = path else { continue };
                let rel = p.to_string_lossy().replace('\\', "/");
                if !rel.starts_with(".stateroot/") || rel.starts_with(".stateroot/local/") {
                    continue;
                }
                let blob_id = delta.new_file().id();
                // This Git-only result declaration is constructed by root
                // publication, not an authored disk write in the funnel.
                if rel == crate::fidelity::MANIFEST_PATH
                    && crate::fidelity::generated_declaration(repo, blob_id)
                {
                    continue;
                }
                let identity = repo
                    .find_blob(blob_id)
                    .map(|blob| {
                        let content = blob.content();
                        (content.len() as u64, local_store::fnv128_tail(content))
                    })
                    .unwrap_or((0, String::new()));
                changed.push((rel, identity.0, identity.1));
            }
        }
    }
    // Watermark: the parent commit's time (ledger entries at/after it are
    // "since the last root"). Same format as local_store::now_rfc3339
    // (Zulu seconds) so string comparison is exact.
    let since = repo
        .find_commit(parent)
        .ok()
        .and_then(|c| chrono::DateTime::from_timestamp(c.time().seconds(), 0))
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_default();
    let reported = local_store::reported_writes_since(project_dir, &since);
    let mut unreported: Vec<String> = changed
        .into_iter()
        .filter(|(path, len, id)| match reported.get(path) {
            Some(reported_id) if !reported_id.is_null() => {
                reported_id.get("id").and_then(|v| v.as_str()) != Some(id.as_str())
                    || reported_id.get("len").and_then(|v| v.as_u64()) != Some(*len)
            }
            _ => true,
        })
        .map(|(path, _, _)| path)
        .collect();
    unreported.sort();
    unreported.dedup();
    let unreported_total = unreported.len();
    unreported.truncate(AUDIT_CAP);

    let privacy_violations = tree_violations(repo, project_dir, new_tree);
    let privacy_violations_total = privacy_violations.len();
    WriteAudit {
        unreported,
        unreported_total,
        privacy_violations: privacy_violations.into_iter().take(AUDIT_CAP).collect(),
        privacy_violations_total,
    }
}

/// Re-run the ignore rules over every blob path in a tree (metadata-only;
/// reads no file contents). Any hit is a privacy violation: that path must
/// never be in a root.
fn tree_violations(repo: &Repository, project_dir: &Path, tree_oid: git2::Oid) -> Vec<String> {
    let rules = crate::sync_engine::ignore::IgnoreRules::load(project_dir);
    let mut violations = Vec::new();
    let Ok(tree) = repo.find_tree(tree_oid) else {
        return violations;
    };
    let _ = tree.walk(git2::TreeWalkMode::PreOrder, |dir, entry| {
        if entry.kind() == Some(git2::ObjectType::Blob) {
            let name = entry.name().unwrap_or("");
            let full = format!("{dir}{name}");
            if rules.is_ignored(&full, false) {
                violations.push(full);
            }
        }
        git2::TreeWalkResult::Ok
    });
    violations
}

/// The audit's evidence value, or None when everything is clean.
fn audit_evidence(audit: &WriteAudit) -> Option<serde_json::Value> {
    if audit.unreported_total == 0 && audit.privacy_violations_total == 0 {
        return None;
    }
    Some(serde_json::json!({
        "unreported_writes": audit.unreported,
        "unreported_total": audit.unreported_total,
        "privacy_violations": audit.privacy_violations,
        "privacy_violations_total": audit.privacy_violations_total,
    }))
}

#[allow(clippy::too_many_arguments)]
fn commit_new_root(
    repo: &Repository,
    project_dir: &Path,
    tree: git2::Oid,
    pinned: i64,
    harness: &str,
    reason: &str,
    snap_ctx: Option<&crate::snap_context::SnapContext>,
) -> Result<(RootManifest, Transition), RootsError> {
    commit_new_root_locked(
        repo,
        project_dir,
        tree,
        pinned,
        harness,
        reason,
        snap_ctx,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn commit_new_root_locked(
    repo: &Repository,
    project_dir: &Path,
    tree: git2::Oid,
    pinned: i64,
    harness: &str,
    reason: &str,
    snap_ctx: Option<&crate::snap_context::SnapContext>,
    lineage_guard: Option<&crate::safe_io::ResourceLock>,
) -> Result<(RootManifest, Transition), RootsError> {
    let tree =
        crate::fidelity::publication_tree(repo, tree, project_dir, snap_ctx, "snapshot", None)?;
    let tree_bytes = tree_stats(repo, tree).1;
    // Same-ref CAS span (repair Phase 4): tip read → parent selection →
    // commit construction → ref update CAS, retried against the new tip on
    // a Moved conflict. The tree is parent-independent, so a retry only
    // re-selects the parent and re-commits — never a silent sibling.
    const CAS_RETRIES: usize = 8;
    let mut attempt = 0;
    loop {
        let parent = latest_oid_for(repo, project_dir)?;
        let parents: Vec<git2::Oid> = parent.into_iter().collect();
        let parent_hashes: Vec<String> = parents.iter().map(|o| o.to_string()).collect();
        let from_root = parent_hashes.first().cloned().unwrap_or_default();
        let message = match reason {
            "" => format!("root by {harness}"),
            r => format!("root: {r} (by {harness})"),
        };
        let oid = commit_root(repo, tree, &parents, &message)?;
        let to_root = oid.to_string();
        let mut evidence = crate::snap_context::build_snap_evidence(
            project_dir,
            harness,
            reason,
            &from_root,
            &to_root,
            snap_ctx,
        );
        // WS3.4 write audit: parented roots only — genesis has no baseline
        // and its whole-tree diff would be pure noise.
        if let Some(p) = parent {
            let audit = audit_writes(repo, project_dir, p, tree);
            // Privacy enforcement (Phase 4): a forbidden path BLOCKS the ref
            // advance and surfaces the exact problem — never a hidden
            // evidence note on a published root.
            if audit.privacy_violations_total > 0 {
                return Err(RootsError::Merge(format!(
                    "privacy: forbidden path(s) in the new tree — ref not advanced: {}",
                    audit.privacy_violations.join(", ")
                )));
            }
            if let Some(value) = audit_evidence(&audit) {
                evidence["write_audit"] = value;
            }
        }
        match persist_root(
            repo,
            project_dir,
            oid,
            parent_hashes,
            harness,
            reason,
            pinned,
            tree_bytes,
            "snapshot",
            evidence,
            lineage_guard,
        ) {
            Err(RootsError::RefCas(crate::safe_io::RefCasError::Moved { .. }))
                if lineage_guard.is_none() && attempt < CAS_RETRIES =>
            {
                attempt += 1;
                continue;
            }
            other => return other,
        }
    }
}

/// The latest root hash, if any.
pub fn latest_root(project_dir: &Path) -> Result<Option<String>, RootsError> {
    if let Some((_, attempt)) = reconciliation_owner(project_dir)? {
        return Ok(Some(attempt.trunk_tip));
    }
    let repo = ensure_repo(project_dir)?;
    Ok(latest_oid_for(&repo, project_dir)?.map(|oid| oid.to_string()))
}

/// Load a root manifest by hash (prefix match allowed, git-style).
pub fn get_root(project_dir: &Path, hash_prefix: &str) -> Result<RootManifest, RootsError> {
    let id = resolve_hash(project_dir, hash_prefix)?;
    let repo = ensure_repo(project_dir)?;
    get_root_with_repo(&repo, project_dir, id)
}

fn get_root_with_repo(
    repo: &git2::Repository,
    project_dir: &Path,
    id: String,
) -> Result<RootManifest, RootsError> {
    let path = local_store::root(project_dir)
        .join(ROOTS_DIR)
        .join(format!("{id}.json"));
    // Sidecars are written after their commit and are checkout-local. The
    // retained object, not the presence of a sidecar, is root authority.
    let commit = repo.find_commit(git2::Oid::from_str(&id)?)?;
    validate_root_project(repo, project_dir, &commit)?;
    let parents: Vec<String> = commit.parent_ids().map(|p| p.to_string()).collect();
    let (metadata_status, metadata_availability) = match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<RootManifest>(&text) {
            Ok(mut manifest) if manifest.id == id && manifest.parents == parents => {
                if manifest.schema_version != ROOT_SCHEMA {
                    return Ok(RootManifest {
                        id,
                        parents,
                        schema_version: manifest.schema_version.clone(),
                        metadata_status: if manifest.schema_version.is_empty() {
                            "legacy_unknown"
                        } else {
                            "unsupported"
                        }
                        .into(),
                        metadata_availability: Some(RootMetadataAvailability::CheckoutSidecar),
                        coverage: "unknown".into(),
                        ..Default::default()
                    });
                }
                manifest.metadata_status = "recorded".into();
                manifest.metadata_availability = Some(RootMetadataAvailability::CheckoutSidecar);
                return Ok(manifest);
            }
            Ok(_) => ("mismatched", RootMetadataAvailability::CheckoutSidecar),
            Err(_) => ("corrupt", RootMetadataAvailability::CheckoutSidecar),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (
            "legacy_unknown",
            RootMetadataAvailability::CheckoutSidecarAbsentGitRetained,
        ),
        Err(_) => (
            "unavailable",
            RootMetadataAvailability::CheckoutSidecarUnavailable,
        ),
    };
    Ok(RootManifest {
        id,
        parents,
        metadata_status: metadata_status.into(),
        metadata_availability: Some(metadata_availability),
        coverage: "unknown".into(),
        ..Default::default()
    })
}

/// Resolve retained StateRoot refs/ancestry; sidecars are enrichment only.
pub fn resolve_hash(project_dir: &Path, hash_prefix: &str) -> Result<String, RootsError> {
    let repo = ensure_repo(project_dir)?;
    let refs = lineage_refs(&repo)?;
    if hash_prefix.len() == 40 {
        if let Ok(oid) = git2::Oid::from_str(hash_prefix) {
            if repo.find_commit(oid).is_ok()
                && repo
                    .refname_to_id(&format!("{}{hash_prefix}", refs.roots))
                    .ok()
                    == Some(oid)
            {
                validate_root_project(&repo, project_dir, &repo.find_commit(oid)?)?;
                return Ok(oid.to_string());
            }
        }
    }
    let mut entries: Vec<String> = Vec::new();
    let mut walk = repo.revwalk()?;
    for reference in repo.references_glob(&refs.glob())?.flatten() {
        if let Some(oid) = reference.target() {
            if repo.find_commit(oid).is_ok() {
                walk.push(oid)?;
            }
        }
    }
    for oid in walk.flatten() {
        if oid.to_string().starts_with(hash_prefix)
            && validate_root_project(&repo, project_dir, &repo.find_commit(oid)?).is_ok()
        {
            entries.push(oid.to_string());
        }
    }
    entries.sort();
    entries.dedup();
    let mut matches = entries;
    match matches.len() {
        0 => Err(RootsError::NotFound(format!(
            "no root matching '{hash_prefix}'"
        ))),
        1 => Ok(matches.remove(0)),
        _ => Err(RootsError::NotFound(format!(
            "ambiguous hash prefix '{hash_prefix}' ({} matches)",
            matches.len()
        ))),
    }
}

fn commit_for<'r>(
    repo: &'r Repository,
    project_dir: &Path,
    hash_prefix: &str,
) -> Result<git2::Commit<'r>, RootsError> {
    let id = resolve_hash(project_dir, hash_prefix)?;
    let oid = git2::Oid::from_str(&id)
        .map_err(|e| RootsError::NotFound(format!("bad hash {id}: {e}")))?;
    let commit = repo.find_commit(oid)?;
    validate_root_project(repo, project_dir, &commit)?;
    Ok(commit)
}

fn validate_root_project(
    repo: &Repository,
    project: &Path,
    commit: &git2::Commit<'_>,
) -> Result<(), RootsError> {
    let expected = local_store::read_manifest(project)?
        .and_then(|value| value["project_id"].as_str().map(str::to_owned));
    let recorded = scope::recorded_project(repo, commit)?;
    if matches!((&expected,&recorded),(Some(expected),Some(recorded)) if expected!=recorded) {
        return Err(RootsError::NotFound(
            "retained root belongs to a different declared project identity".into(),
        ));
    }
    // Missing legacy identity is unknown, not invented; retained refs still
    // prove the object's ancestry and Git content.
    Ok(())
}

/// One lineage entry: manifest + whether it is on the latest first-parent chain.
#[derive(Debug)]
pub struct LineageEntry {
    /// The manifest (commit-derived fallback when the file is missing).
    pub manifest: RootManifest,
    /// True when on the mainline from `refs/stateroot/latest`.
    pub mainline: bool,
    /// True when another root branches off this one (fork point).
    pub fork_point: bool,
}

struct LineageIndexEntry {
    id: String,
    mainline: bool,
    fork_point: bool,
}

// Enumerate topology once; paged readers enrich only their selected manifests.
fn lineage_index(
    repo: &git2::Repository,
    tip: Option<git2::Oid>,
) -> Result<Vec<LineageIndexEntry>, RootsError> {
    let mut mainline: Vec<String> = Vec::new();
    let mut children: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    if let Some(tip) = tip {
        let mut current = Some(tip);
        while let Some(oid) = current {
            mainline.push(oid.to_string());
            let commit = repo.find_commit(oid)?;
            for parent in commit.parents() {
                *children.entry(parent.id().to_string()).or_insert(0) += 1;
            }
            current = commit.parent(0).ok().map(|c| c.id());
        }
    }
    let mainline_set: std::collections::BTreeSet<String> = mainline.iter().cloned().collect();
    // All root refs not on the mainline are side branches.
    let mut side: Vec<String> = Vec::new();
    let refs = lineage_refs(repo)?;
    let expected = if refs.legacy_shared() {
        repo.workdir()
            .map(local_store::read_manifest)
            .transpose()?
            .flatten()
            .and_then(|manifest| manifest["project_id"].as_str().map(str::to_owned))
    } else {
        None
    };
    for reference in repo.references_glob(&format!("{}*", refs.roots))?.flatten() {
        if let Some(oid) = reference.target() {
            let id = oid.to_string();
            if !mainline_set.contains(&id) {
                if let Some(expected) = &expected {
                    if recorded_project(repo, &repo.find_commit(oid)?)?
                        .as_ref()
                        .is_some_and(|id| id != expected)
                    {
                        continue;
                    }
                }
                side.push(id);
            }
        }
    }
    side.sort();
    // Fork points: a side branch's first-parent chain credits one child edge
    // to each ancestor it crosses (bounded walk until the mainline or genesis).
    let mut visited = std::collections::HashSet::new();
    for tip in &side {
        let mut current = repo.find_commit(git2::Oid::from_str(tip)?).ok();
        while let Some(commit) = current {
            // Shared prefixes of side histories contribute their edges once.
            if !visited.insert(commit.id()) {
                break;
            }
            match commit.parent(0).ok() {
                Some(parent) => {
                    *children.entry(parent.id().to_string()).or_insert(0) += 1;
                    if mainline_set.contains(&parent.id().to_string()) {
                        break;
                    }
                    current = Some(parent);
                }
                None => break,
            }
        }
    }
    Ok(mainline
        .into_iter()
        .chain(side)
        .map(|id| LineageIndexEntry {
            mainline: mainline_set.contains(&id),
            fork_point: children.get(&id).copied().unwrap_or(0) > 1,
            id,
        })
        .collect())
}

fn lineage_entry(
    repo: &git2::Repository,
    project_dir: &Path,
    entry: LineageIndexEntry,
) -> LineageEntry {
    let manifest =
        get_root_with_repo(repo, project_dir, entry.id.clone()).unwrap_or_else(|_| RootManifest {
            schema_version: ROOT_SCHEMA.into(),
            id: entry.id,
            coverage: "unknown".into(),
            ..Default::default()
        });
    LineageEntry {
        manifest,
        mainline: entry.mainline,
        fork_point: entry.fork_point,
    }
}

/// Containment follows all Git parents, including a fork folded as the
/// second parent. The log's first-parent pagination is a display choice.
pub fn lineage_contains(project: &Path, tip: &str, prior: &str) -> Result<bool, RootsError> {
    let repo = ensure_repo(project)?;
    let tip = commit_for(&repo, project, tip)?.id();
    let prior = commit_for(&repo, project, prior)?.id();
    Ok(tip == prior || repo.graph_descendant_of(tip, prior)?)
}

/// Walk the root lineage: mainline from latest, then side roots as forks.
pub fn lineage(project_dir: &Path) -> Result<Vec<LineageEntry>, RootsError> {
    let repo = ensure_repo(project_dir)?;
    Ok(lineage_index(&repo, latest_oid_for(&repo, project_dir)?)?
        .into_iter()
        .map(|entry| lineage_entry(&repo, project_dir, entry))
        .collect())
}

/// Stable, side-effect-free lineage projection for integrations.  It derives
/// topology from the authoritative plumbing refs and enriches it only with
/// persisted fork records and the machine-local worktree registry.
pub fn lineage_projection(project_dir: &Path) -> Result<Value, RootsError> {
    lineage_projection_window(project_dir, None)
}

/// Read a bounded metadata page plus complete lightweight connection topology.
/// Unpaged callers retain the original v1 projection, without pagination fields.
pub fn lineage_projection_page(
    project_dir: &Path,
    limit: usize,
    offset: usize,
) -> Result<Value, RootsError> {
    lineage_projection_window(project_dir, Some((limit.clamp(1, 500), offset)))
}

fn lineage_projection_window(
    project_dir: &Path,
    page: Option<(usize, usize)>,
) -> Result<Value, RootsError> {
    let repo = ensure_repo(project_dir)?;
    let tip = latest_oid_for(&repo, project_dir)?;
    let trunk_tip = tip.map(|oid| oid.to_string());
    let refs = lineage_refs(&repo)?;
    let index = lineage_index(&repo, tip)?;
    let total = index.len();
    let topology = if page.is_some() {
        index.iter().map(|entry| {
            let parents = git2::Oid::from_str(&entry.id).ok()
                .and_then(|oid| repo.find_commit(oid).ok())
                .map(|commit| commit.parent_ids().map(|id| id.to_string()).collect::<Vec<_>>())
                .unwrap_or_default();
            json!({"id": entry.id, "parents": parents, "mainline": entry.mainline, "fork_point": entry.fork_point})
        }).collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let (limit, offset) = page.unwrap_or((total, 0));
    let entries = index
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|entry| lineage_entry(&repo, project_dir, entry));
    let roots = entries
        .into_iter()
        .map(|entry| {
            let manifest = entry.manifest;
            json!({
                "id": manifest.id,
                "ref": format!("{}{}",refs.roots, manifest.id),
                "parents": manifest.parents,
                "created_at": manifest.created_at,
                "created_by_harness": manifest.created_by_harness,
                "created_reason": manifest.created_reason,
                "metadata_status": manifest.metadata_status,
                "metadata_availability": manifest.metadata_availability,
                "coverage": manifest.coverage,
                "files_pinned": manifest.files_pinned,
                "mainline": entry.mainline,
                "fork_point": entry.fork_point,
            })
        })
        .collect::<Vec<_>>();

    let records_dir = local_store::root(project_dir).join(FORKS_DIR);
    let mut records = std::collections::BTreeMap::<String, Value>::new();
    if let Ok(entries) = std::fs::read_dir(records_dir) {
        for entry in entries.flatten() {
            let filename = entry.file_name();
            let Some(name) = filename
                .to_str()
                .and_then(|name| name.strip_suffix(".json"))
            else {
                continue;
            };
            if let Ok(text) = std::fs::read_to_string(entry.path()) {
                if let Ok(record) = serde_json::from_str::<Value>(&text) {
                    records.insert(name.to_string(), record);
                }
            }
        }
    }
    for reference in repo.references_glob(&format!("{}*", refs.forks))?.flatten() {
        if refs.legacy_shared() {
            let tip = reference.peel_to_commit()?;
            if validate_root_project(&repo, project_dir, &tip).is_err() {
                continue;
            }
        }
        if let Some(name) = reference
            .name()
            .and_then(|name| name.strip_prefix(&refs.forks))
        {
            records
                .entry(name.to_string())
                .or_insert_with(|| json!({"name": name}));
        }
    }

    let forks = records
        .into_iter()
        .map(|(name, record)| {
            let reference = refs.fork(&name);
            let tip = repo.refname_to_id(&reference).ok().map(|oid| oid.to_string());
            let contained = match (trunk_tip.as_deref(), tip.as_deref()) {
                (Some(trunk), Some(fork_tip)) if trunk == fork_tip => true,
                (Some(trunk), Some(fork_tip)) => {
                    let trunk = git2::Oid::from_str(trunk).ok();
                    let fork_tip = git2::Oid::from_str(fork_tip).ok();
                    match (trunk, fork_tip) {
                        (Some(trunk), Some(fork_tip)) => repo.graph_descendant_of(trunk, fork_tip).unwrap_or(false),
                        _ => false,
                    }
                }
                _ => false,
            };
            let worktree = registered_worktree_path(project_dir, &name).map(|path| {
                json!({"registered": true, "path": path.to_string_lossy()})
            });
            let cleanup_pending = record.get("cleanup_pending").cloned();
            let cleanup_state = if cleanup_pending.is_some() {
                "pending"
            } else if worktree.is_some() {
                "active"
            } else {
                "not_materialized_or_cleaned"
            };
            json!({
                "name": name,
                "ref": reference,
                "tip": tip,
                "base_root": record.get("root").cloned().unwrap_or(Value::Null),
                "plan": record.get("plan").cloned().unwrap_or(Value::Null),
                "created_at": record.get("created_at").cloned().unwrap_or(Value::Null),
                "created_by_harness": record.get("created_by_harness").cloned().unwrap_or(Value::Null),
                "contained": contained,
                "worktree": worktree.unwrap_or(Value::Null),
                "cleanup": {"state": cleanup_state, "pending": cleanup_pending},
                "lifecycle": record.get("lifecycle").cloned().unwrap_or(Value::Null),
            })
        })
        .collect::<Vec<_>>();

    let mut projection = json!({
        "schema_version": "stateroot.lineage.v1",
        "trunk": {"ref": refs.latest, "tip": trunk_tip},
        "forks": forks,
        "roots": roots,
    });
    if page.is_some() {
        // Identity covers ordering, connections and fork state. Readers never
        // join metadata pages from different observed histories.
        use sha2::Digest;
        let history = format!(
            "{:x}",
            sha2::Sha256::digest(serde_json::to_vec(&json!([topology, projection["forks"]]))?)
        );
        projection["topology"] = json!(topology);
        projection["pagination"] = json!({
            "schema_version": "stateroot.lineage.pagination.v1",
            "offset": offset, "limit": limit, "total": total,
            "has_more": offset.saturating_add(limit) < total,
            "history": history,
        });
    }
    Ok(projection)
}

/// A file delta entry for `diff` (name + status).
#[derive(Debug, Clone)]
pub struct FileDelta {
    /// Project-relative path (new path for renames).
    pub path: String,
    /// `A` | `M` | `D` | `R` | `T`.
    pub status: char,
    /// True when the path is under `.stateroot/`.
    pub internal: bool,
}

fn collect_deltas(diff: &git2::Diff) -> Vec<FileDelta> {
    diff.deltas()
        .map(|delta| {
            let status = match delta.status() {
                git2::Delta::Added => 'A',
                git2::Delta::Deleted => 'D',
                git2::Delta::Modified => 'M',
                git2::Delta::Renamed => 'R',
                git2::Delta::Typechange => 'T',
                _ => '?',
            };
            let path = delta
                .new_file()
                .path()
                .or_else(|| delta.old_file().path())
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            let internal = path.starts_with(".stateroot/");
            FileDelta {
                path,
                status,
                internal,
            }
        })
        .collect()
}

/// `diff a b`: names+status, or unified content diffs with caps and honest
/// binary/unavailable markers. Returns (files-section, state-section, content).
pub fn diff_roots(
    project_dir: &Path,
    from: &str,
    to: &str,
    content: bool,
    max_files: usize,
    max_lines_per_file: usize,
) -> Result<Value, RootsError> {
    let repo = ensure_repo(project_dir)?;
    let a = commit_for(&repo, project_dir, from)?;
    let b = commit_for(&repo, project_dir, to)?;
    let diff = repo.diff_tree_to_tree(Some(&a.tree()?), Some(&b.tree()?), None)?;
    let deltas = collect_deltas(&diff);
    let files: Vec<&FileDelta> = deltas.iter().filter(|d| !d.internal).collect();
    let state: Vec<&FileDelta> = deltas.iter().filter(|d| d.internal).collect();

    let mut contents = Vec::new();
    let mut truncated = false;
    if content {
        for (idx, delta) in deltas.iter().enumerate() {
            if contents.len() >= max_files {
                truncated = true;
                break;
            }
            if delta.internal {
                continue; // state docs: names+status only in M2
            }
            let entry = if diff
                .get_delta(idx)
                .map(|d| d.flags().is_binary())
                .unwrap_or(false)
            {
                json!({"path": delta.path, "binary": true})
            } else if let Some(mut patch) = git2::Patch::from_diff(&diff, idx)? {
                let text = String::from_utf8_lossy(patch.to_buf()?.as_ref()).to_string();
                let lines: Vec<&str> = text.lines().collect();
                let (body, cut) = if lines.len() > max_lines_per_file {
                    (lines[..max_lines_per_file].join("\n"), true)
                } else {
                    (text.clone(), false)
                };
                json!({"path": delta.path, "diff": body, "truncated": cut})
            } else {
                json!({"path": delta.path, "content_available": false, "reason": "no patch"})
            };
            contents.push(entry);
        }
    }
    Ok(json!({
        "from_root": a.id().to_string(),
        "to_root": b.id().to_string(),
        "files": files.iter().map(|d| json!({"path": d.path, "status": d.status.to_string()})).collect::<Vec<_>>(),
        "state": state.iter().map(|d| json!({"path": d.path, "status": d.status.to_string()})).collect::<Vec<_>>(),
        "contents": contents,
        "truncated": truncated,
    }))
}

/// Append-only restoration of historical work and intelligence. Immutable
/// root/transition/handoff history is retained and explicitly declared.
fn retained_restoration_tree(
    repo: &Repository,
    project_dir: &Path,
    target: git2::Oid,
    live: git2::Oid,
) -> Result<git2::Oid, RootsError> {
    let mut index = git2::Index::new()?;
    index.read_tree(&repo.find_tree(target)?)?;
    // Current owner declarations remain the privacy authority. This policy
    // is deliberately isolated: historical roots remain immutable regardless.
    let privacy = crate::sync_engine::ignore::IgnoreRules::load(project_dir);
    let excluded: Vec<PathBuf> = index
        .iter()
        .filter_map(|entry| {
            let relative = String::from_utf8_lossy(&entry.path);
            (privacy.is_ignored(&relative, false)
                || matches!(relative.as_ref(), ".gitignore" | ".staterootignore"))
            .then(|| PathBuf::from(relative.as_ref()))
        })
        .collect();
    for path in excluded {
        index.remove_path(&path)?;
    }
    let mut live_index = git2::Index::new()?;
    live_index.read_tree(&repo.find_tree(live)?)?;
    for entry in live_index.iter() {
        let path = String::from_utf8_lossy(&entry.path);
        if matches!(path.as_ref(), ".gitignore" | ".staterootignore")
            || path.starts_with(".stateroot/roots/")
            || path.starts_with(".stateroot/transitions/")
            || path.starts_with(".stateroot/handoffs/history/")
            || retained_runtime_path(&path)
        {
            index.add(&entry)?;
        }
    }
    apply_receiver_records(
        repo,
        &mut index,
        &repo.find_tree(target)?,
        &repo.find_tree(live)?,
        &repo.find_tree(target)?,
        false,
    )?;
    Ok(index.write_tree_to(repo)?)
}

fn retained_runtime_path(path: &str) -> bool {
    if path == INGEST_GOV_PATH || device_runtime_path(path) {
        return true;
    }
    [
        ".stateroot/obligations/",
        ".stateroot/delegations/",
        ".stateroot/forks/",
        ".stateroot/todos/",
        ".stateroot/plan-bindings/",
        ".stateroot/spool/",
        ".stateroot/continuity/",
        ".stateroot/finalize-journal/",
    ]
    .iter()
    .any(|prefix| path.starts_with(prefix))
}

pub fn revert_to_root(
    project_dir: &Path,
    hash_prefix: &str,
    harness: &str,
) -> Result<(RootManifest, Transition), RootsError> {
    revert_to_root_expected(project_dir, hash_prefix, harness, None)
}

/// A guarded restore also requires a clean product checkout. The ordinary
/// explicit restore retains its existing dirty-workspace recovery contract.
pub fn revert_to_root_expected(
    project_dir: &Path,
    hash_prefix: &str,
    harness: &str,
    expected_root: Option<&str>,
) -> Result<(RootManifest, Transition), RootsError> {
    lineage_refname_checked(project_dir)?;
    let repo = ensure_repo(project_dir)?;
    let target = commit_for(&repo, project_dir, hash_prefix)?;
    let target_id = target.id().to_string();
    require_supported_root_metadata(project_dir, &target_id)?;
    // Capture the actual workspace for rollback, not merely the last root:
    // unpublished work and pooled intelligence may have arrived since it.
    let rollback_tree = build_tree(&repo, project_dir)?.tree;
    let recovery_parents: Vec<git2::Oid> =
        latest_oid_for(&repo, project_dir)?.into_iter().collect();
    if let Some(expected) = expected_root {
        let Some(&parent) = recovery_parents.first() else {
            return Err(RootsError::Merge(
                "restore refused: lineage is empty".into(),
            ));
        };
        if parent.to_string() != expected || !product_files_match(&repo, project_dir, parent)? {
            return Err(RootsError::Merge(
                "restore refused: expected tip or working files changed".into(),
            ));
        }
    }
    let recovery = commit_root(&repo, rollback_tree, &recovery_parents, "restore recovery")?;
    repo.reference(
        &format!("{}{recovery}", lineage_refs(&repo)?.roots),
        recovery,
        true,
        "restore recovery",
    )?;
    let target_tree =
        retained_restoration_tree(&repo, project_dir, target.tree()?.id(), rollback_tree)?;
    crate::fidelity::require_supported_declaration(&repo, &repo.find_tree(target_tree)?)?;
    let files_pinned = {
        let tree = repo.find_tree(target_tree)?;
        let mut files = 0;
        tree.walk(git2::TreeWalkMode::PreOrder, |dir, entry| {
            if entry.kind() == Some(git2::ObjectType::Blob)
                && !format!("{dir}{}", entry.name().unwrap_or_default()).starts_with(".stateroot/")
            {
                files += 1;
            }
            git2::TreeWalkResult::Ok
        })?;
        files
    };
    // Same CAS span as snap (Phase 4): re-read the tip and re-commit on a
    // Moved conflict; the target tree is parent-independent.
    const CAS_RETRIES: usize = 8;
    let mut attempt = 0;
    loop {
        let lock_dir = local_store::root(project_dir).join("local/locks");
        let lineage = lineage_refname_checked(project_dir)?;
        let guard = crate::safe_io::ResourceLock::acquire(crate::safe_io::ref_lock_path(
            &lock_dir, &lineage,
        ))
        .map_err(crate::safe_io::RefCasError::from)?;
        let _store_guards =
            materialization_guards(&repo, project_dir, rollback_tree, target_tree, false)?;
        if build_tree(&repo, project_dir)?.tree != rollback_tree {
            return Err(RootsError::Merge(format!("restore not applied: live workspace changed after recovery capture; recovery root {recovery}; retry from current state")));
        }
        let parent = latest_oid_for(&repo, project_dir)?;
        if expected_root
            .is_some_and(|expected| parent.map(|oid| oid.to_string()).as_deref() != Some(expected))
        {
            return Err(RootsError::Merge(
                "restore refused: expected tip moved before checkout".into(),
            ));
        }
        let parents: Vec<git2::Oid> = parent.into_iter().collect();
        let parent_hashes: Vec<String> = parents.iter().map(|o| o.to_string()).collect();
        let message = format!("revert to {} (by {harness})", &target_id[..12]);
        if let Err(error) = checkout_root_tree(&repo, project_dir, target_tree, Some(rollback_tree))
        {
            return match checkout_root_tree(&repo, project_dir, rollback_tree, None) {
                Ok(()) => Err(error),
                Err(rollback) => Err(RootsError::Merge(format!(
                    "restore incomplete: {error}; rollback also failed: {rollback}; lineage unchanged"
                ))),
            };
        }
        publication_observer(project_dir);
        let parent_for_recovery = parent.unwrap_or(target.id());
        let observed_tree =
            observed_materialized_tree(&repo, project_dir, target_tree, parent_for_recovery)?;
        let observed_tree = crate::fidelity::publication_tree(
            &repo,
            observed_tree,
            project_dir,
            None,
            "restore",
            Some(&target_id),
        )?;
        let oid = commit_root(&repo, observed_tree, &parents, &message)?;
        match persist_root(
            &repo,
            project_dir,
            oid,
            parent_hashes,
            harness,
            &format!("revert to {}", &target_id[..12]),
            files_pinned,
            tree_stats(&repo, observed_tree).1,
            "revert",
            json!({"revert_to": target_id,"recovery_root":recovery.to_string(),"restored":"historical eligible project work, memory, learnings and authored plan documents/lifecycle", "retained":"current declared privacy exclusions; append-only immutable history/raw evidence; operational obligations, delegations/forks, native todos/bindings, continuity requests; local/global excluded state unchanged. Retained native execution progress is not proof of restored code completion"}),
            Some(&guard),
        ) {
            Err(RootsError::RefCas(crate::safe_io::RefCasError::Moved { .. }))
                if expected_root.is_none() && attempt < CAS_RETRIES =>
            {
                checkout_root_tree(&repo, project_dir, rollback_tree, None)?;
                attempt += 1;
                continue;
            }
            Err(error) => {
                checkout_root_tree(&repo, project_dir, rollback_tree, None)?;
                return Err(error);
            }
            other => return other,
        }
    }
}

/// Fork names become BOTH a git refname component
/// (`refs/stateroot/forks/<name>`) and a filename (`<name>.json`): validate
/// once against the strictest consumer so a name that works on Linux never
/// fails cryptically on Windows or escapes the forks directory.
fn validate_fork_name(name: &str) -> Result<(), RootsError> {
    const MAX_LEN: usize = 64;
    let reject = || {
        RootsError::InvalidForkName(format!(
            "fork name '{name}' is not portable: use 1-{MAX_LEN} ASCII letters, digits, '-', '_' or '.', no leading/trailing '.' or '-', no '..', no '.lock' suffix, no DOS device names"
        ))
    };
    if name.is_empty() || name.chars().count() > MAX_LEN {
        return Err(reject());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(reject());
    }
    if name.starts_with(['.', '-']) || name.ends_with(['.', '-']) || name.contains("..") {
        return Err(reject());
    }
    if name.to_ascii_lowercase().ends_with(".lock") {
        return Err(reject());
    }
    const DOS_STEMS: [&str; 22] = [
        "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
        "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
    ];
    let first_stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if DOS_STEMS.contains(&first_stem.as_str()) {
        return Err(reject());
    }
    Ok(())
}

/// `fork <hash> --branch <name>`: fork ref + record at the root commit.
/// `fork_materialize` turns the ref into an isolated worktree on demand.
pub fn fork_root(
    project_dir: &Path,
    hash_prefix: &str,
    branch: Option<&str>,
    harness: &str,
) -> Result<(String, String), RootsError> {
    lineage_refname_checked(project_dir)?;
    let repo = ensure_repo(project_dir)?;
    let commit = commit_for(&repo, project_dir, hash_prefix)?;
    require_supported_root_metadata(project_dir, &commit.id().to_string())?;
    let name = branch
        .map(str::to_string)
        // UUIDv7's opening bytes are only time. Keep the complete UUID so
        // independent workers created in the same instant get distinct IDs.
        .unwrap_or_else(|| format!("f-{}", uuid::Uuid::now_v7().simple()));
    validate_fork_name(&name)?;
    let refname = lineage_refs(&repo)?.fork(&name);
    if fork_record_path(project_dir, &name).exists() {
        return Err(RootsError::Merge(format!("fork {name} already exists")));
    }
    repo.reference(&refname, commit.id(), false, "fork root")?;
    let record = json!({
        "schema_version": "stateroot.fork.local.v1",
        "name": name,
        "root": commit.id().to_string(),
        "ref": refname,
        "created_at": now_rfc3339(),
        "created_by_harness": harness,
    });
    write_json(
        &local_store::root(project_dir)
            .join(FORKS_DIR)
            .join(format!("{name}.json")),
        &record,
    )?;
    Ok((name, refname))
}

fn require_supported_root_metadata(project: &Path, id: &str) -> Result<(), RootsError> {
    let status = get_root(project, id)?.metadata_status;
    if !matches!(status.as_str(), "recorded" | "legacy_unknown") {
        return Err(RootsError::Merge(format!("unsupported or invalid root metadata ({status}); use a compatible writer; retained Git content remains inspectable")));
    }
    Ok(())
}

/// Materialize a fork ref into a real worktree (WS5 / repair Phase 6A):
/// TRANSACTIONAL — destination validated before any mutation, rollback on
/// every partial failure, and `--branch` is gone: no user branch is ever
/// created, moved, or pointed at a synthetic root.
///
/// Validated up front: the fork name is portable, the fork exists, the
/// destination does NOT exist and is NOT inside the project tree, and a
/// claimed plan exists and is not already claimed by another fork.
///
/// The checkout contains the root's full tree — including `.stateroot/`
/// (minus `local/`). A plan can have been recorded after that root, so a
/// claimed plan is copied into the new worktree before its fork context is
/// stamped. HEAD is detached at the root commit so plumbing ref writes never
/// move a checked-out branch under the worktree. Absolute paths live only in
/// the machine-local registry (`.stateroot/local/`); shared state carries the
/// opaque fork id.
pub fn fork_materialize(
    project_dir: &Path,
    name: &str,
    worktree_path: &Path,
    plan: Option<&str>,
) -> Result<(), RootsError> {
    lineage_refname_checked(project_dir)?;
    let _operation = lifecycle::operation_guard(&ensure_repo(project_dir)?, name)?;
    materialize_fork(project_dir, name, worktree_path, plan, false)
}

/// Materialize a fork whose claimed plan body must still be the exact
/// approved digest. Validation and the copied bytes are rechecked under the
/// materialization span, so a concurrent plan edit is refused before launch.
pub fn fork_materialize_bound(
    project_dir: &Path,
    name: &str,
    worktree_path: &Path,
    plan: Option<&str>,
    expected_plan_digest: Option<&str>,
) -> Result<(), RootsError> {
    lineage_refname_checked(project_dir)?;
    let _operation = lifecycle::operation_guard(&ensure_repo(project_dir)?, name)?;
    materialize_fork_bound(
        project_dir,
        name,
        worktree_path,
        plan,
        false,
        expected_plan_digest,
    )
}

/// Serialize fork admission/lifecycle publication, not execution authority.
/// Existing authorization remains required; release after publishing the
/// worker/command and output scopes, before long-running work.
pub fn fork_operation_guard(
    owner_project: &Path,
    fork: &str,
) -> Result<crate::safe_io::ResourceLock, RootsError> {
    lineage_refname_checked(owner_project)?;
    lifecycle::operation_guard(&ensure_repo(owner_project)?, fork)
}

/// Revalidate this exact live locator after acquiring its fork admission guard.
pub fn validate_fork_execution(
    owner_project: &Path,
    fork: &str,
    checkout: &Path,
) -> Result<(), RootsError> {
    lifecycle::validate_admission(owner_project, fork, checkout)
}

fn materialize_fork(
    project_dir: &Path,
    name: &str,
    worktree_path: &Path,
    plan: Option<&str>,
    reopening: bool,
) -> Result<(), RootsError> {
    materialize_fork_bound(project_dir, name, worktree_path, plan, reopening, None)
}

fn materialize_fork_bound(
    project_dir: &Path,
    name: &str,
    worktree_path: &Path,
    plan: Option<&str>,
    reopening: bool,
    expected_plan_digest: Option<&str>,
) -> Result<(), RootsError> {
    lineage_refname_checked(project_dir)?;
    validate_fork_name(name)?;
    let repo = ensure_repo(project_dir)?;
    let refname = lineage_refs(&repo)?.fork(name);
    let _path_guard = fork_worktree_path_guard(&repo, worktree_path)?;

    // -- Validation (before ANY mutation) ----------------------------------
    let tip = repo
        .refname_to_id(&refname)
        .map_err(|_| RootsError::NotFound(format!("no fork named {name}")))?;
    require_supported_root_metadata(project_dir, &tip.to_string())?;
    if repo.find_worktree(name).is_ok() || read_registry(project_dir)["entries"].get(name).is_some()
    {
        return Err(RootsError::Merge(format!(
            "fork {name} already has a worktree registration"
        )));
    }
    if worktree_path.exists() {
        return Err(RootsError::Merge(format!(
            "worktree destination {} already exists",
            worktree_path.display()
        )));
    }
    let project_canon = project_dir.canonicalize()?;
    let dest_canon = resolved_worktree_path(worktree_path)?;
    let managed = managed_worktree_path(project_dir, name)?;
    if (dest_canon.starts_with(&project_canon) || std::path::absolute(worktree_path)? == managed)
        && dest_canon != managed
    {
        return Err(RootsError::Merge(format!(
            "worktree destination {} is inside the project tree or redirects the managed area — use --worktree without a path or an external directory",
            worktree_path.display()
        )));
    }
    if let Some(plan_id) = plan {
        crate::plans::load(project_dir, plan_id)
            .ok_or_else(|| RootsError::NotFound(format!("no plan named {plan_id}")))?;
        if let Some(expected) = expected_plan_digest {
            let actual = crate::plans::body_digest(&crate::plans::body_path(project_dir, plan_id))
                .ok_or_else(|| RootsError::NotFound(format!("plan body unavailable: {plan_id}")))?;
            if actual != expected {
                return Err(RootsError::Merge(format!(
                    "plan {plan_id} body changed before fork materialization; requested version was not copied"
                )));
            }
        }
        // Duplicate-claim rejection: another fork already holds this plan.
        if let Some(holder) = fork_holding_plan(project_dir, plan_id) {
            if !reopening || holder != name {
                return Err(RootsError::Merge(format!(
                    "plan {plan_id} is already claimed by fork {holder}"
                )));
            }
        }
        let meta: Value = serde_json::from_slice(&std::fs::read(
            crate::plans::plans_dir(project_dir).join(format!("{plan_id}.json")),
        )?)?;
        if !(meta["claimed_by"].is_null() || reopening && meta["claimed_by"]["fork"] == name) {
            return Err(RootsError::Merge(format!(
                "plan {plan_id} already has a claim"
            )));
        }
    }

    // -- Execute with rollback ----------------------------------------------
    let tmp_branch = format!("refs/heads/stateroot-forktmp-{name}");
    // libgit2's worktree-add accepts only branch refs — check out via a
    // throwaway branch, then detach HEAD and delete it so no refs/heads
    // entry survives.
    let operation = uuid::Uuid::now_v7().to_string();
    let log_message = format!("stateroot fork temporary {operation}");
    let mut temporary_acquired = false;
    let mut worktree_created = false;
    let mut registered = None;
    let mut claimed = false;
    let mut expected_claim = Value::Null;
    let mut owned_files = Vec::new();
    let result = (|| -> Result<(), RootsError> {
        if let Some(plan_id) = plan {
            let reservation = claim_plan(project_dir, plan_id, name, &operation, reopening)?;
            expected_claim = reservation.0;
            claimed = reservation.1;
        }
        #[cfg(test)]
        if let Some(observer) = TEST_AFTER_FORK_CLAIM.with(|slot| slot.borrow_mut().take()) {
            observer(project_dir);
        }
        let mut transaction = repo.transaction()?;
        transaction.lock_ref(&tmp_branch)?;
        match repo.find_reference(&tmp_branch) {
            Ok(_) => {
                return Err(RootsError::Merge(
                    "temporary fork ref already exists; retained".into(),
                ))
            }
            Err(error) if error.code() == git2::ErrorCode::NotFound => (),
            Err(error) => return Err(error.into()),
        }
        // Ownership must remain checkable even when ordinary branch reflogs
        // are disabled in this repository.
        repo.reference_ensure_log(&tmp_branch)?;
        transaction.set_target(&tmp_branch, tip, Some(&signature()?), &log_message)?;
        transaction.commit()?;
        temporary_acquired = true;
        {
            let reference = repo.find_reference(&tmp_branch)?;
            let mut opts = git2::WorktreeAddOptions::new();
            opts.reference(Some(&reference));
            if dest_canon == managed {
                std::fs::create_dir_all(managed.parent().expect("managed worktree parent"))?;
            }
            repo.worktree(name, worktree_path, Some(&opts))?;
            worktree_created = true;
        }
        let wt_repo = git2::Repository::open(worktree_path)?;
        wt_repo.set_head_detached(tip)?;
        // A lost local context must never reclassify a managed fork as
        // an independent project, including forks owned by linked trunks.
        crate::safe_io::atomic_replace(&wt_repo.path().join("stateroot-managed"), name.as_bytes())?;
        // `worktree add` honors the host's autocrlf (smudge filters), which
        // would leave CRLF bytes on Windows and make every untouched file
        // differ from its root blob at the next snap. Rewrite the tip tree
        // byte-exact, same contract as trunk merge checkouts.
        rewrite_workdir_byte_exact(&wt_repo, tip, worktree_path)?;
        if reopening {
            lifecycle::apply_current_exclusions(project_dir, worktree_path, &repo, tip)?;
        }
        delete_temporary_fork_ref(project_dir, &repo, &tmp_branch, tip, &log_message)?;
        if let Some(plan_id) = plan {
            owned_files.extend(copy_plan_to_worktree_bound(
                project_dir,
                worktree_path,
                plan_id,
                reopening,
                expected_plan_digest,
            )?);
        }
        let context = local_store::ForkContext {
            schema: "stateroot.fork-context.v1".into(),
            fork: name.to_string(),
            owner_worktree: if repo.is_worktree() {
                Some(
                    git2::Worktree::open_from_repository(&repo)?
                        .name()
                        .ok_or_else(|| RootsError::Merge("missing Git worktree name".into()))?
                        .to_owned(),
                )
            } else {
                None
            },
            parent_root: tip.to_string(),
            plan: plan.map(str::to_string),
        };
        let context_bytes = format!("{}\n", serde_json::to_string_pretty(&context)?).into_bytes();
        local_store::write_fork_context(worktree_path, &context)?;
        owned_files.push((
            PathBuf::from(".stateroot/local/fork-context.json"),
            context_bytes,
        ));
        fork_materialization_fault(1)?;
        registered = Some(register_worktree(
            project_dir,
            name,
            worktree_path,
            &operation,
        )?);
        fork_materialization_fault(2)?;
        if let Some(plan_id) = plan {
            fork_materialization_fault(3)?;
            let _guard = crate::plans::write_guard(project_dir).map_err(RootsError::Merge)?;
            let meta: Value = serde_json::from_slice(&std::fs::read(
                crate::plans::plans_dir(project_dir).join(format!("{plan_id}.json")),
            )?)?;
            if meta["claimed_by"] != expected_claim {
                return Err(RootsError::Merge(
                    "plan claim changed during checkout; retained".into(),
                ));
            }
            let record_path = local_store::root(project_dir)
                .join(FORKS_DIR)
                .join(format!("{name}.json"));
            let mut record: Value = serde_json::from_slice(&std::fs::read(&record_path)?)?;
            record["plan"] = json!(plan_id);
            write_json(&record_path, &record)?;
        }
        Ok(())
    })();
    let Err(original) = result else {
        return Ok(());
    };
    let mut cleanup_errors = Vec::new();
    let mut retain_error = |result: Result<(), RootsError>| {
        if let Err(error) = result {
            cleanup_errors.push(error.to_string());
        }
    };
    let mut removed = !worktree_created;
    if worktree_created {
        #[cfg(test)]
        if let Some(observer) = TEST_BEFORE_FORK_ROLLBACK.with(|slot| slot.borrow_mut().take()) {
            observer(worktree_path);
        }
        let cleanup = (|| {
            let worktree = repo.find_worktree(name)?;
            let checkout = Repository::open_from_worktree(&worktree)?;
            let head = checkout.find_reference("HEAD")?;
            let unchanged_head = (checkout.head_detached()? && head.target() == Some(tip))
                || head.symbolic_target() == Some(tmp_branch.as_str());
            if worktree.path().canonicalize()? != worktree_path.canonicalize()? || !unchanged_head {
                return Err(RootsError::Merge(
                    "worktree registration or HEAD changed during rollback; retained".into(),
                ));
            }
            let mut options = git2::StatusOptions::new();
            options
                .include_untracked(true)
                .recurse_untracked_dirs(true)
                .include_ignored(true)
                .recurse_ignored_dirs(true);
            for status in checkout.statuses(Some(&mut options))?.iter() {
                let path = status.path().map(Path::new);
                let changed_index = status.status().intersects(
                    git2::Status::INDEX_NEW
                        | git2::Status::INDEX_MODIFIED
                        | git2::Status::INDEX_DELETED
                        | git2::Status::INDEX_RENAMED
                        | git2::Status::INDEX_TYPECHANGE,
                );
                let own_bytes = owned_files
                    .iter()
                    .find(|(owned, _)| path == Some(owned.as_path()));
                if changed_index
                    || !own_bytes.is_some_and(|(path, bytes)| {
                        std::fs::read(worktree_path.join(path)).ok().as_ref() == Some(bytes)
                    })
                {
                    return Err(RootsError::Merge(
                        "worktree has unowned changes; checkout and claims retained".into(),
                    ));
                }
            }
            std::fs::remove_dir_all(worktree_path)?;
            worktree.prune(None)?;
            Ok(())
        })();
        removed = cleanup.is_ok();
        retain_error(cleanup);
    } else if worktree_path.exists() {
        retain_error(Err(RootsError::Merge(
            "unacquired or incomplete worktree destination retained".into(),
        )));
    }
    if removed {
        if let Some(entry) = registered.as_ref() {
            retain_error(unregister_worktree(project_dir, name, Some(entry)));
        }
        if claimed {
            retain_error(release_plan_claim(
                project_dir,
                plan.unwrap(),
                name,
                &operation,
            ));
        }
    }
    if temporary_acquired {
        retain_error(delete_temporary_fork_ref(
            project_dir,
            &repo,
            &tmp_branch,
            tip,
            &log_message,
        ));
    }
    if cleanup_errors.is_empty() {
        Err(original)
    } else {
        Err(RootsError::Merge(format!(
            "{original}; rollback incomplete: {}",
            cleanup_errors.join("; ")
        )))
    }
}

fn fork_materialization_fault(_phase: u8) -> Result<(), RootsError> {
    #[cfg(test)]
    if TEST_FORK_FAILURE_PHASE.with(|value| value.get() == _phase) {
        TEST_FORK_FAILURE_PHASE.with(|value| value.set(0));
        return Err(RootsError::Merge(
            "injected fork materialization failure".into(),
        ));
    }
    Ok(())
}

fn temporary_fork_ref_unused(repo: &Repository, refname: &str) -> Result<(), RootsError> {
    let owner = Repository::open(repo.commondir())?;
    let check = |path: &Path| -> Result<(), RootsError> {
        // Git's administrative HEAD remains authoritative when a detached
        // worktree directory has disappeared. Opening its checkout would
        // incorrectly make an unrelated stale worktree block every fork.
        let head = std::fs::read_to_string(path)?;
        if let Some(target) = head.trim().strip_prefix("ref: ") {
            let resolved = owner
                .find_reference(target)
                .and_then(|reference| reference.resolve());
            if target == refname
                || resolved
                    .as_ref()
                    .ok()
                    .and_then(|reference| reference.name())
                    == Some(refname)
            {
                return Err(RootsError::Merge(
                    "temporary ref is checked out; retained".into(),
                ));
            }
            if let Err(error) = resolved {
                if error.code() != git2::ErrorCode::NotFound {
                    return Err(error.into());
                }
            }
        } else if git2::Oid::from_str(head.trim()).is_err() {
            return Err(RootsError::Merge(
                "worktree HEAD is unverifiable; temporary ref retained".into(),
            ));
        }
        Ok(())
    };
    check(&owner.path().join("HEAD"))?;
    for name in owner.worktrees()?.iter().flatten() {
        check(&owner.commondir().join("worktrees").join(name).join("HEAD"))?;
    }
    Ok(())
}

fn delete_temporary_fork_ref(
    project: &Path,
    repo: &Repository,
    refname: &str,
    expected: git2::Oid,
    message: &str,
) -> Result<(), RootsError> {
    #[cfg(test)]
    if let Some(observer) = TEST_BEFORE_FORK_TEMP_CLEANUP.with(|slot| slot.borrow_mut().take()) {
        observer(project);
    }
    #[cfg(not(test))]
    let _ = project;
    let mut transaction = repo.transaction()?;
    transaction.lock_ref(refname)?;
    let reference = match repo.find_reference(refname) {
        Ok(reference) => reference,
        Err(error) if error.code() == git2::ErrorCode::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if reference.target() != Some(expected) {
        return Err(RootsError::Merge(
            "temporary ref target changed; retained".into(),
        ));
    }
    let log = repo.reflog(refname)?;
    if (message == "fork tmp branch" && log.len() != 1)
        || !log.get(0).is_some_and(|entry| {
            entry.id_old().is_zero()
                && entry.id_new() == expected
                && entry.message() == Some(message)
        })
    {
        return Err(RootsError::Merge(
            "temporary ref ownership changed or is unavailable; retained".into(),
        ));
    }
    temporary_fork_ref_unused(repo, refname)?;
    transaction.remove(refname)?;
    transaction.commit()?;
    Ok(())
}

/// Inspection and conservative repair of historical temporary branch leaks.
/// This never deletes a worktree or changes a StateRoot lineage ref.
#[derive(Debug, Serialize)]
pub struct TemporaryForkRefCleanup {
    pub reference: String,
    pub target: Option<String>,
    pub state: String,
    pub detail: String,
}

pub fn cleanup_temporary_fork_refs(
    project: &Path,
    apply: bool,
) -> Result<Vec<TemporaryForkRefCleanup>, RootsError> {
    lineage_refname_checked(project)?;
    let repo = Repository::open(project)?;
    let refs = lineage_refs(&repo)?;
    let mut results = Vec::new();
    for reference in repo.references_glob("refs/heads/stateroot-forktmp-*")? {
        let reference = reference?;
        let refname = reference
            .name()
            .ok_or_else(|| RootsError::Merge("non-UTF-8 temporary ref retained".into()))?;
        let name = refname
            .strip_prefix("refs/heads/stateroot-forktmp-")
            .unwrap();
        let eligibility = (|| -> Result<(git2::Oid, String), RootsError> {
            validate_fork_name(name)?;
            let target = reference
                .target()
                .ok_or_else(|| RootsError::Merge("symbolic ref retained".into()))?;
            repo.find_commit(target)?;
            let record: Value =
                serde_json::from_slice(&std::fs::read(fork_record_path(project, name))?)?;
            if record["schema_version"] != "stateroot.fork.local.v1"
                || record["name"] != name
                || record["root"] != target.to_string()
                || record["ref"] != refs.fork(name)
                || repo.find_reference(&refs.fork(name)).is_err()
                || repo.refname_to_id(&format!("{}{target}", refs.roots)).ok() != Some(target)
            {
                return Err(RootsError::Merge(
                    "fork ownership or retained original root is unverified; retained".into(),
                ));
            }
            if let Some(path) = registered_worktree_path(project, name) {
                let worktree = repo.find_worktree(name)?;
                if worktree.path().canonicalize()? != path.canonicalize()? {
                    return Err(RootsError::Merge(
                        "fork registry and Git worktree disagree; retained".into(),
                    ));
                }
            } else if repo.find_worktree(name).is_ok() {
                return Err(RootsError::Merge(
                    "Git worktree has no matching local registration; retained".into(),
                ));
            }
            let log = repo.reflog(refname)?;
            let entry = log
                .get(0)
                .ok_or_else(|| RootsError::Merge("creation reflog unavailable; retained".into()))?;
            let message = entry.message().unwrap_or_default();
            let owned_message = message == "fork tmp branch"
                || message
                    .strip_prefix("stateroot fork temporary ")
                    .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok());
            if (message == "fork tmp branch" && log.len() != 1)
                || !entry.id_old().is_zero()
                || entry.id_new() != target
                || !owned_message
            {
                return Err(RootsError::Merge(
                    "creation reflog does not establish unchanged StateRoot ownership; retained"
                        .into(),
                ));
            }
            temporary_fork_ref_unused(&repo, refname)?;
            Ok((target, message.to_string()))
        })();
        let (state, detail) = match eligibility {
            Ok((target, message)) if apply => {
                match delete_temporary_fork_ref(project, &repo, refname, target, &message) {
                    Ok(()) => ("removed", "removed unchanged owned temporary ref".into()),
                    Err(error) => ("retained", error.to_string()),
                }
            }
            Ok(_) => (
                "eligible",
                "fork record, creation reflog, retained root and unused ref agree".into(),
            ),
            Err(error) => ("retained", error.to_string()),
        };
        results.push(TemporaryForkRefCleanup {
            reference: refname.into(),
            target: reference.target().map(|id| id.to_string()),
            state: state.into(),
            detail,
        });
    }
    results.sort_by(|a, b| a.reference.cmp(&b.reference));
    Ok(results)
}

/// Copy the authoritative plan body and sidecar into a newly materialized
/// fork. The root being forked may predate the plan, so relying on the Git
/// snapshot alone leaves the executor with a fork context that names a plan
/// it cannot read or activate.
/// Reopening restores the fork's terminal history; an older owner-side
/// assignment must not replace its completion or abandonment receipt.
fn copy_plan_to_worktree(
    project_dir: &Path,
    worktree_path: &Path,
    plan_id: &str,
    reopening: bool,
) -> Result<Vec<(PathBuf, Vec<u8>)>, RootsError> {
    copy_plan_to_worktree_bound(project_dir, worktree_path, plan_id, reopening, None)
}

fn copy_plan_to_worktree_bound(
    project_dir: &Path,
    worktree_path: &Path,
    plan_id: &str,
    reopening: bool,
    expected_plan_digest: Option<&str>,
) -> Result<Vec<(PathBuf, Vec<u8>)>, RootsError> {
    let (_meta, body_path) = crate::plans::load(project_dir, plan_id)
        .ok_or_else(|| RootsError::NotFound(format!("no plan named {plan_id}")))?;
    if reopening
        && crate::plans::load(worktree_path, plan_id).is_some_and(|(meta, _)| {
            matches!(
                meta.status(),
                crate::plans::PlanStatus::Done | crate::plans::PlanStatus::Abandoned
            )
        })
    {
        return Ok(Vec::new());
    }
    let body = std::fs::read(&body_path)?;
    if let Some(expected) = expected_plan_digest {
        use sha2::Digest as _;
        let actual = format!("{:x}", sha2::Sha256::digest(&body));
        if actual != expected {
            return Err(RootsError::Merge(format!(
                "plan {plan_id} body changed during fork materialization; requested version was not copied"
            )));
        }
    }
    let mut meta: Value = serde_json::from_slice(&std::fs::read(
        local_store::root(project_dir)
            .join("plans")
            .join(format!("{plan_id}.json")),
    )?)?;
    // The reservation belongs to the originating project. The child carries
    // its fork context; it must not inherit a parent-local execution claim.
    meta.as_object_mut()
        .ok_or_else(|| RootsError::Merge("plan metadata is not an object".into()))?
        .remove("claimed_by");
    let meta = serde_json::to_vec_pretty(&meta)?;
    let destination = local_store::root(worktree_path).join("plans");
    crate::safe_io::atomic_replace(&destination.join(format!("{plan_id}.md")), &body)?;
    crate::safe_io::atomic_replace(&destination.join(format!("{plan_id}.json")), &meta)?;
    Ok(vec![
        (
            PathBuf::from(format!(".stateroot/plans/{plan_id}.md")),
            body,
        ),
        (
            PathBuf::from(format!(".stateroot/plans/{plan_id}.json")),
            meta,
        ),
    ])
}

fn fork_holding_plan(project_dir: &Path, plan_id: &str) -> Option<String> {
    let dir = local_store::root(project_dir).join(FORKS_DIR);
    std::fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
        let text = std::fs::read_to_string(entry.path()).ok()?;
        let record: Value = serde_json::from_str(&text).ok()?;
        (record.get("plan").and_then(|p| p.as_str()) == Some(plan_id)).then(|| {
            record
                .get("name")
                .and_then(|n| n.as_str())
                .unwrap_or("?")
                .to_string()
        })
    })
}

fn registry_path(project_dir: &Path) -> PathBuf {
    local_store::root(project_dir).join("local/fork-worktrees.json")
}

fn read_registry(project_dir: &Path) -> Value {
    std::fs::read_to_string(registry_path(project_dir))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| json!({"schema": "stateroot.fork-worktrees.v1", "entries": {}}))
}

fn write_registry(project_dir: &Path, registry: &Value) -> Result<(), RootsError> {
    crate::safe_io::atomic_replace_json(&registry_path(project_dir), registry)?;
    Ok(())
}

/// Machine-local fork id → absolute worktree path (shared state carries
/// only the opaque fork id; paths never leave `local/`).
pub fn registered_worktree_path(project_dir: &Path, name: &str) -> Option<PathBuf> {
    let registry = read_registry(project_dir);
    registry
        .get("entries")
        .and_then(|e| e.get(name))
        .and_then(|v| v.get("path"))
        .and_then(|p| p.as_str())
        .map(PathBuf::from)
}

fn register_worktree(
    project_dir: &Path,
    name: &str,
    path: &Path,
    operation: &str,
) -> Result<Value, RootsError> {
    let _guard = crate::safe_io::ResourceLock::acquire(
        local_store::root(project_dir).join("local/locks/fork-worktrees.lock"),
    )
    .map_err(crate::safe_io::RefCasError::from)?;
    let mut registry = read_registry(project_dir);
    if registry["entries"].get(name).is_some() {
        return Err(RootsError::Merge(
            "fork worktree registration already exists; retained".into(),
        ));
    }
    let entry = json!({
        "path": path.to_string_lossy(),
        "created_at": now_rfc3339(),
        "operation": operation,
    });
    registry["entries"][name] = entry.clone();
    write_registry(project_dir, &registry)?;
    Ok(entry)
}

fn unregister_worktree(
    project_dir: &Path,
    name: &str,
    expected: Option<&Value>,
) -> Result<(), RootsError> {
    let _guard = crate::safe_io::ResourceLock::acquire(
        local_store::root(project_dir).join("local/locks/fork-worktrees.lock"),
    )
    .map_err(crate::safe_io::RefCasError::from)?;
    let mut registry = read_registry(project_dir);
    if expected.is_some_and(|expected| registry["entries"].get(name) != Some(expected)) {
        return Err(RootsError::Merge(
            "fork worktree registration changed; retained".into(),
        ));
    }
    if let Some(entries) = registry.get_mut("entries").and_then(|e| e.as_object_mut()) {
        entries.remove(name);
    }
    write_registry(project_dir, &registry)
}

fn claim_plan(
    project_dir: &Path,
    plan_id: &str,
    fork: &str,
    operation: &str,
    reuse: bool,
) -> Result<(Value, bool), RootsError> {
    let _guard = crate::plans::write_guard(project_dir).map_err(RootsError::Merge)?;
    let path = local_store::root(project_dir)
        .join("plans")
        .join(format!("{plan_id}.json"));
    let text = std::fs::read_to_string(&path)
        .map_err(|_| RootsError::NotFound(format!("no plan named {plan_id}")))?;
    let mut meta: Value = serde_json::from_str(&text)?;
    if reuse && meta["claimed_by"]["fork"] == fork {
        return Ok((meta["claimed_by"].clone(), false));
    }
    if !meta["claimed_by"].is_null() {
        return Err(RootsError::Merge(format!(
            "plan {plan_id} already has a claim"
        )));
    }
    meta["claimed_by"] = json!({"fork": fork, "at": now_rfc3339(), "operation": operation});
    crate::safe_io::atomic_replace_json(&path, &meta)?;
    local_store::report_written(project_dir, &format!("plans/{plan_id}.json"));
    Ok((meta["claimed_by"].clone(), true))
}

fn release_plan_claim(
    project_dir: &Path,
    plan_id: &str,
    fork: &str,
    operation: &str,
) -> Result<(), RootsError> {
    let _guard = crate::plans::write_guard(project_dir).map_err(RootsError::Merge)?;
    let path = local_store::root(project_dir)
        .join("plans")
        .join(format!("{plan_id}.json"));
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(());
    };
    let mut meta: Value = serde_json::from_str(&text)?;
    let ours = meta
        .get("claimed_by")
        .and_then(|c| c.get("fork"))
        .and_then(|f| f.as_str())
        == Some(fork)
        && meta["claimed_by"]["operation"] == operation;
    if ours {
        if let Some(obj) = meta.as_object_mut() {
            obj.remove("claimed_by");
        }
        crate::safe_io::atomic_replace_json(&path, &meta)?;
        local_store::report_written(project_dir, &format!("plans/{plan_id}.json"));
    } else if !meta["claimed_by"].is_null() {
        return Err(RootsError::Merge("plan claim changed; retained".into()));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Merge (WS5 batch B)
//
// Fold fork lineages back into the trunk with a git 3-way merge. Executions
// were never serialized; only this step is (the WS3 roots lock inside
// persist_root). Clean fold across all forks → ONE merge root with N
// parents [trunk, fork tips…]. Any conflict → per-path report, NO merge
// root — nothing is ever half-applied (immutability makes that free).
// ---------------------------------------------------------------------------

/// One fork's contribution to a merge: name + tip at merge time.
#[derive(Debug)]
pub struct MergedFork {
    /// Fork name.
    pub name: String,
    /// Tip root merged in (empty when the fork was already contained).
    pub tip: String,
}

/// Result of an explicit merged-worktree cleanup retry.
#[derive(Debug, Clone, Serialize)]
pub struct ForkCleanup {
    /// Fork name.
    pub name: String,
    /// True when the worktree is gone and registry/pending state was cleared.
    pub cleaned: bool,
    /// Retryable error when the worktree could not be removed this attempt.
    pub pending: Option<String>,
}

/// A frozen, local-only merge attempt prepared for a coordinating agent.
///
/// Preparing an attempt never moves the trunk, changes its worktree, or
/// deletes a fork worktree. It captures the exact refs used for conflict
/// analysis so a later `continue` can refuse a stale integration rather than
/// silently merging newer work.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeAttempt {
    pub schema_version: String,
    pub id: String,
    pub created_at: String,
    pub harness: String,
    pub trunk_tip: String,
    pub forks: Vec<MergeAttemptFork>,
    pub state: String,
    #[serde(default)]
    pub conflicts: Vec<MergeAttemptConflict>,
    /// State paths that lack a safe writer contract for the complete fold.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub publication_blockers: Vec<String>,
    /// Forks that folded cleanly before the first conflict, in fold order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folded_forks: Vec<MergeAttemptFork>,
    /// Forks not folded yet: the conflicted fork first, then every later
    /// selection in caller order. `continue` folds these after the agent's
    /// reconciliation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_forks: Vec<MergeAttemptFork>,
    /// Machine-local reconciliation workspace (absolute path). Present only
    /// while state is `attention`. Never copied into shared records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// Fully folded candidate sealed by explicit staging. Continue must
    /// publish these exact bytes, never silently refold after agent gates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged_tree: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resolved_conflicts: Vec<MergeAttemptConflict>,
    /// Explicit live operational records retained by staging. Source-file
    /// conflicts retain the accumulated input recorded at each fold.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retained_main_paths: Vec<RetainedMainPath>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetainedMainPath {
    pub path: String,
    /// None explicitly retains live absence instead of importing a child-only
    /// operational record. Blob and mode must both be present or both absent.
    pub blob: Option<String>,
    pub mode: Option<i32>,
}

fn retained_main_path_allowed(path: &str) -> bool {
    if device_runtime_path(path) {
        return true;
    }
    if path.contains('\\') {
        return false;
    }
    let parts: Vec<_> = path.split('/').collect();
    match parts.as_slice() {
        [".stateroot", "ingest-gov.json"] => true,
        [".stateroot", "plans", file] => file
            .strip_suffix(".json")
            .and_then(|id| id.strip_prefix("plan_"))
            .is_some_and(|id| {
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            }),
        [".stateroot", "plan-bindings", harness, file]
            if !harness.is_empty()
                && harness
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-') =>
        {
            file.strip_prefix("session_")
                .and_then(|file| file.strip_suffix(".json"))
                .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
        }
        [".stateroot", "spool", "acknowledgements", file] => file
            .strip_suffix(".json")
            .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok()),
        _ => false,
    }
}

fn verify_retained_main_paths(
    tree: &git2::Tree<'_>,
    selections: &[RetainedMainPath],
) -> Result<(), RootsError> {
    for selection in selections {
        let matches = retained_main_path_allowed(&selection.path)
            && match tree.get_path(Path::new(&selection.path)) {
                Ok(entry) => {
                    entry.kind() == Some(git2::ObjectType::Blob)
                        && Some(entry.id().to_string()) == selection.blob
                        && Some(entry.filemode()) == selection.mode
                }
                Err(error) if error.code() == git2::ErrorCode::NotFound => {
                    selection.blob.is_none() && selection.mode.is_none()
                }
                Err(_) => false,
            };
        if !matches {
            return Err(RootsError::Merge(format!(
                "retained main path `{}` changed; nothing overwritten or published; explicitly stage it again",
                selection.path
            )));
        }
    }
    Ok(())
}

fn apply_retained_main_paths(
    index: &mut git2::Index,
    selections: &[RetainedMainPath],
) -> Result<(), RootsError> {
    for selection in selections {
        let path = Path::new(&selection.path);
        if index.conflict_get(path).is_ok() {
            index.conflict_remove(path)?;
        }
        if let (Some(blob), Some(mode)) = (&selection.blob, selection.mode) {
            index.add(&git2::IndexEntry {
                ctime: git2::IndexTime::new(0, 0),
                mtime: git2::IndexTime::new(0, 0),
                dev: 0,
                ino: 0,
                mode: mode as u32,
                uid: 0,
                gid: 0,
                file_size: 0,
                id: blob.parse()?,
                flags: 0,
                flags_extended: 0,
                path: selection.path.as_bytes().to_vec(),
            })?;
        } else if index.get_path(path, 0).is_some() {
            index.remove_path(path)?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeAttemptFork {
    pub name: String,
    pub tip: String,
}

/// One unresolved path, including the fold at which it first appeared.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeAttemptConflict {
    pub fork: String,
    pub path: String,
    /// Conflict shape: both_modified, added_both, deleted_by_trunk,
    /// deleted_by_fork, or directory_file. Marker-based reconciliation is
    /// only possible for the first two; delete/file-shape conflicts are
    /// resolved by editing the worktree directly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ancestor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ours: Option<String>,
    /// Stage 2 of this particular fold, including prior reconciliations.
    /// Older v1 attempts stored normalized regular blobs only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ours_mode: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub selected_ours: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theirs: Option<String>,
}

const MERGE_ATTEMPTS_DIR: &str = "local/merge-attempts";
const MERGE_ATTEMPT_SCHEMA: &str = "stateroot.merge-attempt.v1";

fn merge_attempt_dir(project_dir: &Path) -> PathBuf {
    local_store::root(project_dir).join(MERGE_ATTEMPTS_DIR)
}

// Serialize sealing, validation, abort and publication for this attempt.
// Resolve a prefix before turning it into a lock filename.
fn attempt_lease(project: &Path, prefix: &str) -> Result<crate::safe_io::ResourceLock, RootsError> {
    let attempt = merge_attempt(project, prefix)?;
    if !attempt.id.starts_with("ma-")
        || !attempt
            .id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(RootsError::Merge("invalid attempt identifier".into()));
    }
    let path = local_store::root(project)
        .join("local/locks")
        .join(format!("merge-{}.lock", attempt.id));
    crate::safe_io::ResourceLock::acquire(path).map_err(|e| RootsError::Merge(e.to_string()))
}

fn merge_attempt_path(project_dir: &Path, id: &str) -> PathBuf {
    merge_attempt_dir(project_dir).join(format!("{id}.json"))
}

/// Only the existing attempt binding can lend a reconciliation candidate its
/// owner's ODB. Ordinary nested projects continue to own independent repos.
pub(crate) fn reconciliation_owner(
    project: &Path,
) -> Result<Option<(PathBuf, MergeAttempt)>, RootsError> {
    let canonical = match project.canonicalize() {
        Ok(path) => path,
        // Ordinary not-yet-created projects still support explicit init.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let project = canonical.as_path();
    if project.file_name().is_none_or(|name| name != "worktree") {
        return Ok(None);
    }
    let Some(attempt_dir) = project.parent() else {
        return Ok(None);
    };
    let Some(attempts) = attempt_dir.parent() else {
        return Ok(None);
    };
    let Some(local) = attempts.parent() else {
        return Ok(None);
    };
    let Some(store) = local.parent() else {
        return Ok(None);
    };
    if attempts
        .file_name()
        .is_none_or(|name| name != "merge-attempts")
        || local.file_name().is_none_or(|name| name != "local")
        || store.file_name().is_none_or(|name| name != ".stateroot")
    {
        return Ok(None);
    }
    let owner = store
        .parent()
        .ok_or_else(|| RootsError::Merge("candidate owner unavailable".into()))?;
    let id = attempt_dir
        .file_name()
        .and_then(|id| id.to_str())
        .ok_or_else(|| RootsError::Merge("candidate attempt identity unavailable".into()))?;
    let attempt = merge_attempt(owner, id)?;
    let bound = attempt_worktree(owner, &attempt)?;
    if bound.canonicalize()? != project.canonicalize()? {
        return Err(RootsError::Merge(
            "candidate does not match its recorded owner binding".into(),
        ));
    }
    if project.join(".git").exists() {
        return Err(RootsError::Merge("legacy reconciliation candidate has a private .git repository; its objects, observations and raw logs remain in this attempt. Preserve this attempt and prepare a new merge from the owning project, then rerun verification there; no private evidence was imported or deleted".into()));
    }
    let identity = |dir: &Path| -> Result<String, RootsError> {
        local_store::read_manifest(dir)?
            .and_then(|value| value["project_id"].as_str().map(str::to_owned))
            .filter(|id| !id.is_empty())
            .ok_or_else(|| {
                RootsError::Merge("candidate or owner project identity unavailable".into())
            })
    };
    let owner_identity = identity(owner)?;
    let candidate_identity = identity(project)?;
    if owner_identity != candidate_identity {
        return Err(RootsError::Merge(
            "candidate project identity differs from its owning project".into(),
        ));
    }
    Ok(Some((owner.to_path_buf(), attempt)))
}

pub(crate) fn repository_owner(project: &Path) -> Result<PathBuf, RootsError> {
    Ok(reconciliation_owner(project)?
        .map(|(owner, _)| owner)
        .unwrap_or_else(|| project.to_path_buf()))
}

/// Storage ownership only. Execution, intelligence writers and lineage keep
/// using their existing checkout/candidate authority.
pub fn retained_storage_owner(project: &Path) -> Result<PathBuf, RootsError> {
    if let Some((owner, _)) = reconciliation_owner(project)? {
        return Ok(owner);
    }
    let project = project.canonicalize()?;
    let repo = Repository::open(&project)?;
    let common = match local_store::fork_context(&project) {
        Some(ctx) => scope::owner_repo(&repo, &ctx)?,
        None => Repository::open(repo.commondir())?,
    };
    let owner = common
        .workdir()
        .ok_or_else(|| RootsError::Merge("retained storage owner has no checkout".into()))?
        .canonicalize()?;
    if crate::path_identity::same_directory(&owner, &project)? {
        return Ok(owner);
    }
    let identity = |path: &Path| -> Result<Option<String>, RootsError> {
        let Some(manifest) = local_store::read_manifest(path)? else {
            return Ok(None);
        };
        if manifest["schema_version"] != local_store::SCHEMA_MANIFEST_V1 {
            return Err(RootsError::Merge(
                "unsupported retained-storage project identity".into(),
            ));
        }
        Ok(manifest["project_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned))
    };
    let Some(context) = local_store::fork_context(&project) else {
        if identity(&owner)?.is_some() && identity(&owner)? == identity(&project)? {
            return Err(RootsError::Merge(
                "shared project worktree has no verified fork context".into(),
            ));
        }
        return Ok(project);
    };
    validate_fork_name(&context.fork)?;
    let registered = registered_worktree_path(&owner, &context.fork)
        .and_then(|path| crate::path_identity::resolve_existing_dir(&path))
        .ok_or_else(|| {
            RootsError::Merge("retained-storage fork registration unavailable".into())
        })?;
    let actual = git2::Worktree::open_from_repository(&repo)?;
    let record: Value =
        serde_json::from_slice(&std::fs::read(fork_record_path(&owner, &context.fork))?)?;
    let reference = scope::owner_refs(&common)?.fork(&context.fork);
    if context.schema != "stateroot.fork-context.v1"
        || actual.name() != Some(context.fork.as_str())
        || !crate::path_identity::same_directory(&registered, &project)?
        || identity(&owner)?.is_none()
        || identity(&owner)? != identity(&project)?
        || record["name"] != context.fork
        || record["ref"] != reference
        || repo.refname_to_id(&reference).is_err()
    {
        return Err(RootsError::Merge(
            "retained-storage fork/project/Git identity mismatch".into(),
        ));
    }
    Ok(owner)
}

/// Prepare a merge for an agent chosen by the user.
///
/// The merge calculation is performed against frozen refs and persisted in
/// machine-local state. A clean attempt continues immediately. A conflicted
/// attempt additionally materializes an isolated reconciliation worktree:
/// the accumulated clean fold plus the conflicted fork rendered with
/// conflict markers. The appointed agent edits and tests there, then
/// `continue` publishes exactly the reconciled tree — StateRoot never
/// chooses a resolver or silently picks a source-file side.
pub fn prepare_merge_attempt(
    project_dir: &Path,
    forks: &[String],
    harness: &str,
) -> Result<MergeAttempt, RootsError> {
    lineage_refname_checked(project_dir)?;
    if forks.is_empty() {
        return Err(RootsError::Merge(
            "no forks named — pass at least one fork to merge".into(),
        ));
    }
    if local_store::fork_context(project_dir).is_some() {
        return Err(RootsError::Merge(
            "merge must run from the trunk checkout (this directory is a fork worktree) — run it from the project trunk"
                .into(),
        ));
    }
    let repo = ensure_repo(project_dir)?;
    let trunk_tip = repo
        .refname_to_id(&lineage_refs(&repo)?.latest)
        .map_err(|_| RootsError::NotFound("no roots yet — nothing to merge into".into()))?;
    require_supported_root_metadata(project_dir, &trunk_tip.to_string())?;
    let mut seen_names = BTreeSet::new();
    let mut seen_tips = BTreeSet::new();
    let mut frozen = Vec::with_capacity(forks.len());
    for name in forks {
        if !seen_names.insert(name.clone()) {
            return Err(RootsError::Merge(format!(
                "fork `{name}` was named more than once"
            )));
        }
        let tip = repo
            .refname_to_id(&lineage_refs(&repo)?.fork(name))
            .map_err(|_| RootsError::NotFound(format!("no fork named {name}")))?;
        require_supported_root_metadata(project_dir, &tip.to_string())?;
        if !seen_tips.insert(tip) {
            return Err(RootsError::Merge(format!(
                "fork `{name}` duplicates another selected fork tip"
            )));
        }
        frozen.push(MergeAttemptFork {
            name: name.clone(),
            tip: tip.to_string(),
        });
    }

    let id = format!("ma-{}", uuid::Uuid::now_v7().simple());
    let analysis = analyze_merge_attempt(project_dir, &id, &repo, trunk_tip, &frozen)?;
    let attempt = MergeAttempt {
        schema_version: MERGE_ATTEMPT_SCHEMA.into(),
        id,
        created_at: now_rfc3339(),
        harness: harness.into(),
        trunk_tip: trunk_tip.to_string(),
        forks: frozen,
        state: if analysis.conflicts.is_empty() && analysis.publication_blockers.is_empty() {
            "ready".into()
        } else {
            "attention".into()
        },
        conflicts: analysis.conflicts,
        publication_blockers: analysis.publication_blockers,
        folded_forks: analysis.folded,
        pending_forks: analysis.pending,
        worktree: analysis.worktree,
        staged_tree: None,
        resolved_conflicts: Vec::new(),
        retained_main_paths: Vec::new(),
    };
    crate::safe_io::atomic_replace_json(
        &merge_attempt_path(project_dir, &attempt.id),
        &serde_json::to_value(&attempt)?,
    )?;
    Ok(attempt)
}

struct AttemptAnalysis {
    conflicts: Vec<MergeAttemptConflict>,
    publication_blockers: Vec<String>,
    folded: Vec<MergeAttemptFork>,
    pending: Vec<MergeAttemptFork>,
    worktree: Option<String>,
}

/// The shared deterministic fold. Callers own freezing, explicit resolution,
/// staging, recovery and publication; a contained tip contributes no fold.
fn fold_fork_index(
    repo: &Repository,
    head: git2::Oid,
    current: &git2::Tree,
    tip: git2::Oid,
) -> Result<Option<git2::Index>, RootsError> {
    let base = repo.merge_base(head, tip)?;
    if base == tip {
        return Ok(None);
    }
    let base = repo.find_commit(base)?.tree()?;
    let incoming = repo.find_commit(tip)?.tree()?;
    let mut index = repo.merge_trees(&base, current, &incoming, None)?;
    preserve_plan_declaration_conflicts(repo, &mut index, &base, current, &incoming)?;
    resolve_control_plane_conflicts(repo, &mut index)?;
    apply_receiver_records(repo, &mut index, &base, current, &incoming, true)?;
    Ok(Some(index))
}

/// Fold forks in caller order against the accumulated line, exactly as the
/// publisher does. The first conflict stops the fold: every earlier fork is
/// recorded as folded, the conflicted fork and every later selection become
/// pending, and the conflicted index is rendered into a reconciliation
/// worktree.
fn analyze_merge_attempt(
    project_dir: &Path,
    attempt_id: &str,
    repo: &Repository,
    trunk_tip: git2::Oid,
    forks: &[MergeAttemptFork],
) -> Result<AttemptAnalysis, RootsError> {
    let mut head_oid = trunk_tip;
    let mut current_tree = repo.find_commit(trunk_tip)?.tree()?;
    let mut folded = Vec::new();
    for (position, fork) in forks.iter().enumerate() {
        let tip = git2::Oid::from_str(&fork.tip)?;
        let Some(mut index) = fold_fork_index(repo, head_oid, &current_tree, tip)? else {
            continue;
        };
        if index.has_conflicts() {
            let conflicts = collect_attempt_conflicts(&index, fork)?;
            let tree = render_resolution_tree(repo, &index, fork, &conflicts)?;
            let worktree = materialize_resolution_worktree(project_dir, attempt_id, repo, tree)?;
            return Ok(AttemptAnalysis {
                conflicts,
                publication_blockers: Vec::new(),
                folded,
                pending: forks[position..].to_vec(),
                worktree: Some(worktree),
            });
        }
        current_tree = repo.find_tree(index.write_tree_to(repo)?)?;
        head_oid = tip;
        folded.push(fork.clone());
    }
    let (_, publication_blockers) = materialization_requirements(
        repo,
        project_dir,
        repo.find_commit(trunk_tip)?.tree_id(),
        current_tree.id(),
        true,
        &[],
    )?;
    let worktree = if publication_blockers.is_empty() {
        None
    } else {
        Some(materialize_resolution_worktree(
            project_dir,
            attempt_id,
            repo,
            current_tree.id(),
        )?)
    };
    Ok(AttemptAnalysis {
        conflicts: Vec::new(),
        publication_blockers,
        folded,
        pending: Vec::new(),
        worktree,
    })
}

fn collect_attempt_conflicts(
    index: &git2::Index,
    fork: &MergeAttemptFork,
) -> Result<Vec<MergeAttemptConflict>, RootsError> {
    let mut conflicts = Vec::new();
    for conflict in index.conflicts()? {
        let conflict = conflict?;
        let path = conflict
            .their
            .as_ref()
            .or(conflict.our.as_ref())
            .or(conflict.ancestor.as_ref())
            .and_then(|entry| String::from_utf8(entry.path.clone()).ok())
            .unwrap_or_else(|| "<unknown>".into());
        let kind = match (
            conflict.ancestor.is_some(),
            conflict.our.is_some(),
            conflict.their.is_some(),
        ) {
            (true, true, true) => "both_modified",
            (false, true, true) => "added_both",
            (true, false, true) => "deleted_by_trunk",
            (true, true, false) => "deleted_by_fork",
            _ => "other",
        };
        conflicts.push(MergeAttemptConflict {
            fork: fork.name.clone(),
            path,
            kind: Some(kind.into()),
            ancestor: conflict.ancestor.map(|entry| entry.id.to_string()),
            ours_mode: conflict.our.as_ref().map(|entry| entry.mode),
            selected_ours: false,
            ours: conflict.our.map(|entry| entry.id.to_string()),
            theirs: conflict.their.map(|entry| entry.id.to_string()),
        });
    }
    conflicts.sort_by(|a, b| a.fork.cmp(&b.fork).then(a.path.cmp(&b.path)));
    conflicts.dedup_by(|a, b| a.fork == b.fork && a.path == b.path);
    Ok(conflicts)
}

/// Conflict kinds rendered with marker files in the reconciliation
/// worktree. `continue` refuses while markers remain in these paths.
fn marker_gated(kind: Option<&str>) -> bool {
    matches!(kind, Some("both_modified") | Some("added_both"))
}

/// Build the tree the reconciliation worktree starts from: every cleanly
/// merged entry plus each conflicted path rendered for agent resolution.
/// Text conflicts get standard conflict markers (`merge_file`); binary and
/// delete/shape conflicts keep the surviving side's content — their JSON
/// stage identities tell the agent exactly what to compare.
fn render_resolution_tree(
    repo: &Repository,
    index: &git2::Index,
    fork: &MergeAttemptFork,
    conflicts: &[MergeAttemptConflict],
) -> Result<git2::Oid, RootsError> {
    let mut out = git2::Index::new()?;
    for entry in index.iter() {
        // Conflict entries occupy stages 1-3 (flags bits 12-13); clean
        // entries are stage 0 and pass through unchanged.
        if (entry.flags & 0x3000) == 0 {
            out.add(&entry)?;
        }
    }
    for conflict in conflicts {
        if conflict.fork != fork.name {
            continue;
        }
        let ours = conflict
            .ours
            .as_deref()
            .and_then(|id| git2::Oid::from_str(id).ok());
        let theirs = conflict
            .theirs
            .as_deref()
            .and_then(|id| git2::Oid::from_str(id).ok());
        let path_bytes = conflict.path.as_bytes().to_vec();
        let (blob, mode) = if marker_gated(conflict.kind.as_deref()) {
            let content = render_marker_file(repo, conflict, &fork.name)?;
            (repo.blob(&content)?, 0o100644)
        } else {
            // Delete/shape conflicts: the surviving side stays on disk so
            // the agent sees real content; deleting the file in the
            // worktree is how the other side wins.
            let surviving = ours.or(theirs).ok_or_else(|| {
                RootsError::Merge(format!(
                    "conflict `{}` has no surviving content to render",
                    conflict.path
                ))
            })?;
            (surviving, 0o100644)
        };
        out.add(&git2::IndexEntry {
            ctime: git2::IndexTime::new(0, 0),
            mtime: git2::IndexTime::new(0, 0),
            dev: 0,
            ino: 0,
            mode,
            uid: 0,
            gid: 0,
            file_size: 0,
            id: blob,
            flags: 0,
            flags_extended: 0,
            path: path_bytes,
        })?;
    }
    Ok(out.write_tree_to(repo)?)
}

/// Render one text conflict with standard markers. The labels name the
/// accumulated trunk line and the fork being folded so the agent never has
/// to guess which side is which. `merge_file_from_index` needs entries for
/// all three sides; an add/add conflict gets an empty fabricated ancestor.
fn render_marker_file(
    repo: &Repository,
    conflict: &MergeAttemptConflict,
    fork_name: &str,
) -> Result<Vec<u8>, RootsError> {
    let entry = |id: &Option<String>| -> Result<Option<git2::IndexEntry>, RootsError> {
        id.as_deref()
            .map(|id| {
                Ok(git2::IndexEntry {
                    ctime: git2::IndexTime::new(0, 0),
                    mtime: git2::IndexTime::new(0, 0),
                    dev: 0,
                    ino: 0,
                    mode: 0o100644,
                    uid: 0,
                    gid: 0,
                    file_size: 0,
                    id: git2::Oid::from_str(id)?,
                    flags: 0,
                    flags_extended: 0,
                    path: conflict.path.as_bytes().to_vec(),
                })
            })
            .transpose()
    };
    let fabricated_ancestor;
    let ancestor = match entry(&conflict.ancestor)? {
        Some(entry) => entry,
        None => {
            fabricated_ancestor = git2::IndexEntry {
                id: repo.blob(b"")?,
                ..entry(&conflict.ours)?.expect("marker render requires ours")
            };
            fabricated_ancestor
        }
    };
    let ours = entry(&conflict.ours)?.ok_or_else(|| {
        RootsError::Merge(format!("conflict `{}` lost its trunk stage", conflict.path))
    })?;
    let theirs = entry(&conflict.theirs)?.ok_or_else(|| {
        RootsError::Merge(format!("conflict `{}` lost its fork stage", conflict.path))
    })?;
    let mut options = git2::MergeFileOptions::new();
    options
        .ancestor_label("base")
        .our_label("trunk (accumulated fold)")
        .their_label(format!("fork {fork_name}"));
    let rendered = repo.merge_file_from_index(&ancestor, &ours, &theirs, Some(&mut options));
    match rendered {
        Ok(result) if !result.content().is_empty() => Ok(result.content().to_vec()),
        // Binary or otherwise unrenderable content: keep the trunk bytes so
        // the agent compares real content, not an empty file.
        _ => {
            let blob = repo.find_blob(ours.id)?;
            Ok(blob.content().to_vec())
        }
    }
}

/// Materialize the resolution tree into the attempt's machine-local
/// workspace. The directory lives under `.stateroot/local/`, so it never
/// enters roots, sync, or shared records.
fn materialize_resolution_worktree(
    project_dir: &Path,
    attempt_id: &str,
    repo: &Repository,
    tree: git2::Oid,
) -> Result<String, RootsError> {
    let dir = merge_attempt_dir(project_dir)
        .join(attempt_id)
        .join("worktree");
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    std::fs::create_dir_all(&dir)?;
    let object = repo.find_object(tree, Some(git2::ObjectType::Tree))?;
    let mut builder = git2::build::CheckoutBuilder::new();
    builder
        .force()
        .recreate_missing(true)
        .disable_filters(true)
        .update_index(false)
        .remove_untracked(true)
        .target_dir(&dir);
    repo.checkout_tree(&object, Some(&mut builder))?;
    Ok(dir.to_string_lossy().into_owned())
}

/// Read a prepared merge attempt by complete id or unique prefix.
pub fn merge_attempt(project_dir: &Path, id_prefix: &str) -> Result<MergeAttempt, RootsError> {
    let entries = std::fs::read_dir(merge_attempt_dir(project_dir))
        .map_err(|_| RootsError::NotFound(format!("no merge attempt matching `{id_prefix}`")))?
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .filter_map(|name| name.strip_suffix(".json").map(str::to_owned))
        .filter(|id| id.starts_with(id_prefix))
        .collect::<Vec<_>>();
    match entries.as_slice() {
        [] => Err(RootsError::NotFound(format!(
            "no merge attempt matching `{id_prefix}`"
        ))),
        [id] => read_merge_attempt(project_dir, id),
        _ => Err(RootsError::Merge(format!(
            "merge attempt prefix `{id_prefix}` is ambiguous"
        ))),
    }
}

// Internal callers pass a filename stem enumerated from the local directory.
fn read_merge_attempt(project_dir: &Path, id: &str) -> Result<MergeAttempt, RootsError> {
    let text = std::fs::read_to_string(merge_attempt_path(project_dir, id))?;
    let attempt: MergeAttempt = serde_json::from_str(&text)?;
    if attempt.schema_version != MERGE_ATTEMPT_SCHEMA || attempt.id != id {
        return Err(RootsError::Merge(
            "unsupported or mismatched merge-attempt schema/identity; no state or refs changed"
                .into(),
        ));
    }
    Ok(attempt)
}

/// Drop attempt-local state only; roots, refs, and worktrees remain intact.
pub fn abort_merge_attempt(
    project_dir: &Path,
    id_prefix: &str,
) -> Result<MergeAttempt, RootsError> {
    lineage_refname_checked(project_dir)?;
    let _lease = attempt_lease(project_dir, id_prefix)?;
    let attempt = merge_attempt(project_dir, id_prefix)?;
    let dir = merge_attempt_dir(project_dir).join(&attempt.id);
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    std::fs::remove_file(merge_attempt_path(project_dir, &attempt.id))?;
    Ok(attempt)
}

/// Publish a prepared attempt only while every frozen input still matches.
/// A clean (`ready`) attempt re-runs the deterministic fold. An `attention`
/// attempt publishes the agent-reconciled reconciliation worktree instead:
/// marker-gated paths must be free of conflict markers, and any forks after
/// the conflicted one are folded onto the reconciled tree. Nothing is
/// published while a frozen ref has moved — prepare again instead.
pub fn continue_merge_attempt(
    project_dir: &Path,
    id_prefix: &str,
    evidence: &[String],
) -> Result<(RootManifest, Transition, Vec<MergedFork>), RootsError> {
    continue_merge_attempt_verified(project_dir, id_prefix, evidence, &[])
}

/// Validate native observations and publish the same sealed candidate.
/// Free-form review notes remain separate from command receipts.
pub fn continue_merge_attempt_verified(
    project_dir: &Path,
    id_prefix: &str,
    evidence: &[String],
    verification: &[String],
) -> Result<(RootManifest, Transition, Vec<MergedFork>), RootsError> {
    lineage_refname_checked(project_dir)?;
    let _lease = attempt_lease(project_dir, id_prefix)?;
    let attempt = merge_attempt(project_dir, id_prefix)?;
    let repo = ensure_repo(project_dir)?;
    require_supported_root_metadata(project_dir, &attempt.trunk_tip)?;
    for fork in &attempt.forks {
        require_supported_root_metadata(project_dir, &fork.tip)?;
    }
    verify_attempt_inputs(&repo, &attempt)?;
    if !attempt.publication_blockers.is_empty() {
        return Err(unsupported_store_writes(&attempt.publication_blockers));
    }
    validate_merge_verification(project_dir, &attempt.id, verification)?;
    match attempt.state.as_str() {
        "staged" => continue_staged_attempt(project_dir, &repo, &attempt, evidence, verification),
        "ready" => {
            let names = attempt
                .forks
                .iter()
                .map(|fork| fork.name.clone())
                .collect::<Vec<_>>();
            // A prepared action must not silently refreeze a newer fork.
            let result =
                merge_forks_once(project_dir, &names, &attempt.harness, &[], Some(&attempt))?;
            remove_merge_attempt_state(project_dir, &attempt.id)?;
            Ok(result)
        }
        "attention" => continue_attention_attempt(project_dir, &repo, &attempt, evidence),
        other => Err(RootsError::Merge(format!(
            "merge attempt {} has unknown state `{other}`",
            attempt.id
        ))),
    }
}

// Only linear, metadata-only advances can carry a frozen source fold forward.
// An intervening merge, a source change (even if later reverted), or a
// rewritten ref requires a new preparation. Publication repeats this under CAS.
fn metadata_successor(
    repo: &Repository,
    frozen: git2::Oid,
    mut head: git2::Oid,
) -> Result<bool, RootsError> {
    while head != frozen {
        let commit = repo.find_commit(head)?;
        if commit.parent_count() != 1
            || project_files_changed(repo, commit.parent_id(0)?, commit.tree_id())?
        {
            return Ok(false);
        }
        head = commit.parent_id(0)?;
    }
    Ok(true)
}

fn verify_attempt_inputs(repo: &Repository, attempt: &MergeAttempt) -> Result<(), RootsError> {
    let refs = lineage_refs(repo)?;
    let actual_trunk = repo
        .refname_to_id(&refs.latest)
        .map_err(|_| RootsError::NotFound("no roots yet — nothing to merge into".into()))?;
    if !metadata_successor(repo, attempt.trunk_tip.parse()?, actual_trunk)? {
        return Err(RootsError::Merge(format!(
            "merge attempt {} is stale: trunk moved from {} to {}; prepare again",
            attempt.id, attempt.trunk_tip, actual_trunk
        )));
    }
    for fork in &attempt.forks {
        let actual = repo
            .refname_to_id(&refs.fork(&fork.name))
            .map_err(|_| RootsError::NotFound(format!("fork `{}` no longer exists", fork.name)))?;
        if actual.to_string() != fork.tip {
            return Err(RootsError::Merge(format!(
                "merge attempt {} is stale: fork `{}` moved from {} to {}; prepare again",
                attempt.id, fork.name, fork.tip, actual
            )));
        }
    }
    Ok(())
}

fn attempt_worktree(project: &Path, attempt: &MergeAttempt) -> Result<PathBuf, RootsError> {
    let expected = merge_attempt_dir(project)
        .join(&attempt.id)
        .join("worktree");
    let path = attempt
        .worktree
        .as_ref()
        .map(PathBuf::from)
        .ok_or_else(|| {
            RootsError::Merge(
                "attempt has no reconciliation worktree; stage or prepare again".into(),
            )
        })?;
    if !path.is_dir()
        || std::fs::symlink_metadata(&path)?.file_type().is_symlink()
        || path.canonicalize()? != expected.canonicalize()?
    {
        return Err(RootsError::Merge(
            "attempt reconciliation worktree is missing or has unexpected binding".into(),
        ));
    }
    Ok(path)
}

/// Advance ONLY machine-local reconciliation state. Explicit choices must
/// name already-reported conflicts. No latest/fork/HEAD/index publication.
pub fn stage_merge_attempt(
    project: &Path,
    prefix: &str,
    keep_trunk_paths: &[String],
) -> Result<MergeAttempt, RootsError> {
    stage_merge_attempt_retaining_main(project, prefix, keep_trunk_paths, &[])
}

/// Explicitly retain reviewed live operational records in a fully folded
/// candidate. This never changes the source-conflict selection contract.
pub fn stage_merge_attempt_retaining_main(
    project: &Path,
    prefix: &str,
    keep_trunk_paths: &[String],
    keep_main_paths: &[String],
) -> Result<MergeAttempt, RootsError> {
    lineage_refname_checked(project)?;
    if local_store::fork_context(project).is_some() {
        return Err(RootsError::Merge(
            "stage must run against the trunk project".into(),
        ));
    }
    let _lease = attempt_lease(project, prefix)?;
    let mut attempt = merge_attempt(project, prefix)?;
    let candidate_fully_folded = attempt.worktree.is_some()
        && attempt.conflicts.is_empty()
        && attempt.pending_forks.is_empty();
    if !keep_main_paths.is_empty() && !candidate_fully_folded {
        return Err(RootsError::Merge(
            "keep-main requires a fully folded candidate; stage and resolve reported source conflicts first"
                .into(),
        ));
    }
    let repo = ensure_repo(project)?;
    let names = lineage_refs(&repo)?;
    let mut refs = vec![names.latest.clone()];
    refs.extend(attempt.forks.iter().map(|f| names.fork(&f.name)));
    refs.sort();
    refs.dedup();
    let lock_dir = local_store::root(project).join("local/locks");
    let _guards = refs
        .iter()
        .map(|name| {
            crate::safe_io::ResourceLock::acquire(crate::safe_io::ref_lock_path(&lock_dir, name))
                .map_err(crate::safe_io::RefCasError::from)
        })
        .collect::<Result<Vec<_>, _>>()?;
    verify_attempt_inputs(&repo, &attempt)?;
    let requested: BTreeSet<&str> = keep_trunk_paths.iter().map(String::as_str).collect();
    for path in &requested {
        if !attempt.conflicts.iter().any(|c| c.path == *path)
            || Path::new(path)
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Err(RootsError::Merge(format!(
                "unreported or invalid conflict selection `{path}` — nothing staged"
            )));
        }
    }
    let trunk = git2::Oid::from_str(&attempt.trunk_tip)?;
    if attempt.state == "ready" && attempt.worktree.is_none() {
        // Legacy clean preparation stored no worktree. Reconstruct its
        // immutable clean fold once, before there is an editable candidate.
        let mut tree = repo.find_commit(trunk)?.tree()?;
        let mut head = trunk;
        for fork in &attempt.forks {
            let tip = git2::Oid::from_str(&fork.tip)?;
            let Some(mut index) = fold_fork_index(&repo, head, &tree, tip)? else {
                continue;
            };
            if index.has_conflicts() {
                return Err(RootsError::Merge(
                    "clean preparation no longer computes cleanly; prepare again".into(),
                ));
            }
            tree = repo.find_tree(index.write_tree_to(&repo)?)?;
            head = tip;
        }
        let dir = merge_attempt_dir(project)
            .join(&attempt.id)
            .join("worktree");
        if dir.exists() {
            return Err(RootsError::Merge(
                "unexpected candidate directory already exists; refusing overwrite".into(),
            ));
        }
        attempt.worktree = Some(materialize_resolution_worktree(
            project,
            &attempt.id,
            &repo,
            tree.id(),
        )?);
    }
    if !matches!(attempt.state.as_str(), "ready" | "attention" | "staged") {
        return Err(RootsError::Merge(format!(
            "cannot stage state {}",
            attempt.state
        )));
    }
    let dir = attempt_worktree(project, &attempt)?;
    let before = build_tree(&repo, &dir)?.tree;
    let mut index = git2::Index::new()?;
    index.read_tree(&repo.find_tree(before)?)?;
    let trunk_tree = repo.find_commit(trunk)?.tree()?;
    if !keep_main_paths.is_empty() || !attempt.retained_main_paths.is_empty() {
        let live_tree = repo.find_tree(build_tree(&repo, project)?.tree)?;
        let candidate_tree = repo.find_tree(before)?;
        let changed = repo.diff_tree_to_tree(Some(&trunk_tree), Some(&candidate_tree), None)?;
        let changed_paths: BTreeSet<_> = changed
            .deltas()
            .filter_map(|delta| {
                delta
                    .new_file()
                    .path()
                    .or_else(|| delta.old_file().path())
                    .map(Path::to_path_buf)
            })
            .collect();
        for path in keep_main_paths {
            if !retained_main_path_allowed(path)
                || (!changed_paths.contains(Path::new(path))
                    && !attempt
                        .retained_main_paths
                        .iter()
                        .any(|selection| selection.path == *path))
            {
                return Err(RootsError::Merge(format!(
                "unreported or invalid operational keep-main selection `{path}` — nothing staged"
            )));
            }
            let (blob, mode) = match live_tree.get_path(Path::new(path)) {
                Ok(entry) if entry.kind() == Some(git2::ObjectType::Blob) => {
                    (Some(entry.id().to_string()), Some(entry.filemode()))
                }
                Err(error) if error.code() == git2::ErrorCode::NotFound => (None, None),
                Err(error) => return Err(error.into()),
                _ => {
                    return Err(RootsError::Merge(format!(
                        "keep-main path `{path}` is not a file; nothing staged"
                    )))
                }
            };
            attempt
                .retained_main_paths
                .retain(|selection| selection.path != *path);
            attempt.retained_main_paths.push(RetainedMainPath {
                path: path.clone(),
                blob,
                mode,
            });
        }
        verify_retained_main_paths(&live_tree, &attempt.retained_main_paths)?;
        apply_retained_main_paths(&mut index, &attempt.retained_main_paths)?;
    }
    for conflict in &mut attempt.conflicts {
        if !requested.contains(conflict.path.as_str()) {
            continue;
        }
        let path = Path::new(&conflict.path);
        let child_prefix = format!("{}/", conflict.path);
        if index.get_path(path, 0).is_none()
            && (index
                .iter()
                .any(|entry| entry.path.starts_with(child_prefix.as_bytes()))
                || path
                    .ancestors()
                    .skip(1)
                    .take_while(|parent| !parent.as_os_str().is_empty())
                    .any(|parent| index.get_path(parent, 0).is_some()))
        {
            return Err(RootsError::Merge(format!(
                "file/directory collision at `{}`; reconcile the shape in the candidate",
                conflict.path
            )));
        }
        let mode = match conflict.ours.as_deref() {
            Some(id) => {
                repo.find_blob(id.parse()?)?;
                Some(conflict.ours_mode.unwrap_or(0o100644) as i32)
            }
            None if conflict.ours_mode.is_none() && conflict.theirs.is_some() => None,
            None => {
                return Err(RootsError::Merge(format!(
                    "missing conflict identity for `{}`",
                    conflict.path
                )))
            }
        };
        apply_retained_main_paths(
            &mut index,
            &[RetainedMainPath {
                path: conflict.path.clone(),
                blob: conflict.ours.clone(),
                mode,
            }],
        )?;
        conflict.selected_ours = true;
    }
    let mut current = repo.find_tree(index.write_tree_to(&repo)?)?;
    let mut remaining = Vec::new();
    for conflict in &attempt.conflicts {
        if requested.contains(conflict.path.as_str()) {
            attempt.resolved_conflicts.push(conflict.clone());
            continue;
        }
        let bytes = current
            .get_path(Path::new(&conflict.path))
            .ok()
            .and_then(|e| repo.find_blob(e.id()).ok())
            .map(|b| b.content().to_vec());
        let unresolved = if let Some(bytes) = bytes {
            let baseline = if marker_gated(conflict.kind.as_deref()) {
                render_marker_file(&repo, conflict, &conflict.fork)?
            } else {
                conflict
                    .ours
                    .as_ref()
                    .or(conflict.theirs.as_ref())
                    .and_then(|s| s.parse().ok())
                    .and_then(|id| repo.find_blob(id).ok())
                    .map(|b| b.content().to_vec())
                    .unwrap_or_default()
            };
            bytes.split(|b| *b == b'\n').any(is_conflict_marker_line) || bytes == baseline
        } else {
            false
        };
        if unresolved {
            remaining.push(conflict.clone());
        } else {
            attempt.resolved_conflicts.push(conflict.clone());
        }
    }
    if !attempt.conflicts.is_empty() && remaining.is_empty() {
        let fork =
            attempt.pending_forks.first().cloned().ok_or_else(|| {
                RootsError::Merge("conflicted attempt has no pending fork".into())
            })?;
        attempt.pending_forks.remove(0);
        attempt.folded_forks.push(fork);
    }
    attempt.conflicts = remaining;
    if attempt.conflicts.is_empty() {
        let mut head = attempt
            .folded_forks
            .last()
            .map(|f| git2::Oid::from_str(&f.tip))
            .transpose()?
            .unwrap_or(trunk);
        let pending = attempt.pending_forks.clone();
        attempt.pending_forks.clear();
        for (position, fork) in pending.iter().enumerate() {
            let tip = git2::Oid::from_str(&fork.tip)?;
            let Some(mut index) = fold_fork_index(&repo, head, &current, tip)? else {
                continue;
            };
            if index.has_conflicts() {
                attempt.conflicts = collect_attempt_conflicts(&index, fork)?;
                current = repo.find_tree(render_resolution_tree(
                    &repo,
                    &index,
                    fork,
                    &attempt.conflicts,
                )?)?;
                attempt.pending_forks = pending[position..].to_vec();
                break;
            }
            current = repo.find_tree(index.write_tree_to(&repo)?)?;
            head = tip;
            attempt.folded_forks.push(fork.clone());
        }
    }
    let fully_folded = attempt.conflicts.is_empty() && attempt.pending_forks.is_empty();
    attempt.publication_blockers = if fully_folded {
        materialization_requirements(
            &repo,
            project,
            trunk_tree.id(),
            current.id(),
            true,
            &attempt.retained_main_paths,
        )?
        .1
    } else {
        Vec::new()
    };
    verify_attempt_inputs(&repo, &attempt)?;
    if !attempt.retained_main_paths.is_empty() {
        let live_now = build_tree(&repo, project)?.tree;
        verify_retained_main_paths(&repo.find_tree(live_now)?, &attempt.retained_main_paths)?;
    }
    update_staged_worktree(&repo, &dir, before, current.id())?;
    attempt.state = if fully_folded && attempt.publication_blockers.is_empty() {
        "staged"
    } else {
        "attention"
    }
    .into();
    attempt.staged_tree = (attempt.state == "staged").then(|| current.id().to_string());
    crate::safe_io::atomic_replace_json(
        &merge_attempt_path(project, &attempt.id),
        &serde_json::to_value(&attempt)?,
    )?;
    Ok(attempt)
}

/// Apply only delta paths: no wholesale rematerialization that could erase
/// authored candidate edits or ignored build/native files.
fn update_staged_worktree(
    repo: &Repository,
    dir: &Path,
    before: git2::Oid,
    after: git2::Oid,
) -> Result<(), RootsError> {
    if before == after {
        if build_tree(repo, dir)?.tree != before {
            return Err(RootsError::Merge(
                "candidate changed during staging; retry after writers stop".into(),
            ));
        }
        return Ok(());
    }
    let a = repo.find_tree(before)?;
    let b = repo.find_tree(after)?;
    let diff = repo.diff_tree_to_tree(Some(&a), Some(&b), None)?;
    let mut paths = BTreeSet::new();
    let mut removed = Vec::new();
    for delta in diff.deltas() {
        if let Some(path) = delta.new_file().path().or(delta.old_file().path()) {
            let target = dir.join(path);
            let unchanged = match std::fs::symlink_metadata(&target) {
                Ok(meta) if meta.is_file() && delta.old_file().exists() => {
                    std::fs::read(&target)? == repo.find_blob(delta.old_file().id())?.content()
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    !delta.old_file().exists()
                }
                _ => false,
            };
            if !unchanged {
                return Err(RootsError::Merge(format!(
                    "candidate changed during staging at {}; retry after writers stop",
                    path.display()
                )));
            }
            paths.insert(path.to_path_buf());
            if delta.status() == git2::Delta::Deleted {
                removed.push(path.to_path_buf());
            }
        }
    }
    let object = repo.find_object(after, Some(git2::ObjectType::Tree))?;
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout
        .force()
        .recreate_missing(true)
        .disable_filters(true)
        .update_index(false)
        .disable_pathspec_match(true)
        .target_dir(dir);
    for path in &paths {
        checkout.path(path);
    }
    repo.checkout_tree(&object, Some(&mut checkout))?;
    for path in removed {
        let target = dir.join(path);
        if target.exists() {
            std::fs::remove_file(target)?;
        }
    }
    if build_tree(repo, dir)?.tree != after {
        return Err(RootsError::Merge(
            "staged candidate materialization incomplete; no refs published".into(),
        ));
    }
    Ok(())
}

fn continue_staged_attempt(
    project: &Path,
    repo: &Repository,
    attempt: &MergeAttempt,
    evidence: &[String],
    verification: &[String],
) -> Result<(RootManifest, Transition, Vec<MergedFork>), RootsError> {
    if !attempt.pending_forks.is_empty() || !attempt.conflicts.is_empty() {
        return Err(RootsError::Merge(
            "staged attempt still has pending/conflicted selections".into(),
        ));
    }
    let dir = attempt_worktree(project, attempt)?;
    let candidate_start = Instant::now();
    let built = build_tree(repo, &dir)?;
    if attempt.staged_tree.as_deref() != Some(built.tree.to_string().as_str()) {
        return Err(RootsError::Merge("candidate differs from sealed staged tree; stage again and rerun gates before continue".into()));
    }
    verify_attempt_inputs(repo, attempt)?;
    // publish_merge verifies retained records against the locked live capture.
    let trunk = git2::Oid::from_str(&attempt.trunk_tip)?;
    let mut parents = vec![trunk];
    let mut merged = Vec::new();
    for fork in &attempt.folded_forks {
        parents.push(git2::Oid::from_str(&fork.tip)?);
        merged.push(MergedFork {
            name: fork.name.clone(),
            tip: fork.tip.clone(),
        });
    }
    let skipped = attempt
        .forks
        .iter()
        .filter(|f| !attempt.folded_forks.iter().any(|m| m.name == f.name))
        .map(|f| f.name.clone())
        .collect();
    let mut phases = vec![(
        "staged_candidate".to_string(),
        candidate_start.elapsed().as_millis(),
    )];
    let result = publish_merge(
        repo,
        project,
        trunk,
        built.tree,
        parents,
        merged,
        skipped,
        &attempt.harness,
        Some(
            json!({"attempt":attempt.id,"staged_tree":attempt.staged_tree,"resolved_conflicts":attempt.resolved_conflicts,"retained_main_paths":attempt.retained_main_paths,"agent_evidence":evidence,"verification_ids": verification}),
        ),
        &attempt.retained_main_paths,
        &mut phases,
    )?;
    remove_merge_attempt_state(project, &attempt.id)?;
    Ok(result)
}

/// Validate exact IDs in the bound workspace. A plain review note never counts as a receipt.
pub fn validate_merge_verification(
    project: &Path,
    id: &str,
    observations: &[String],
) -> Result<(), RootsError> {
    if observations.is_empty() {
        return Ok(());
    }
    let attempt = merge_attempt(project, id)?;
    if attempt.id != id || attempt.state != "staged" || attempt.staged_tree.is_none() {
        return Err(RootsError::Merge(
            "stage the exact candidate before attaching verification IDs".into(),
        ));
    }
    let candidate = attempt_worktree(project, &attempt)?;
    let (owner, bound) = reconciliation_owner(&candidate)?.ok_or_else(|| {
        RootsError::Merge("verification has no qualified reconciliation workspace".into())
    })?;
    if owner.canonicalize()? != project.canonicalize()? || bound.id != id {
        return Err(RootsError::Merge(
            "verification candidate belongs to another merge attempt".into(),
        ));
    }
    let repo = ensure_repo(project)?;
    verify_attempt_inputs(&repo, &attempt)?;
    if Some(build_tree(&repo, &candidate)?.tree.to_string()) != attempt.staged_tree {
        return Err(RootsError::Merge(
            "candidate differs from its sealed staged tree; stage and verify again".into(),
        ));
    }
    for id in observations {
        let observation = crate::verification::load(&candidate, id).map_err(RootsError::Merge)?;
        if observation.merge_attempt.as_deref() != Some(attempt.id.as_str())
            || observation.source_root.as_deref() != Some(attempt.trunk_tip.as_str())
        {
            return Err(RootsError::Merge(
                "verification belongs to a different attempt or trunk checkpoint".into(),
            ));
        }
        crate::verification::validate(&candidate, &observation.plan_id, id)
            .map_err(RootsError::Merge)?;
    }
    Ok(())
}

fn remove_merge_attempt_state(project_dir: &Path, id: &str) -> Result<(), RootsError> {
    let dir = merge_attempt_dir(project_dir).join(id);
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    std::fs::remove_file(merge_attempt_path(project_dir, id))?;
    Ok(())
}

/// A line is a leftover conflict marker when it opens a conflict block,
/// closes one, or is the exact separator/base marker.
fn is_conflict_marker_line(line: &[u8]) -> bool {
    line.starts_with(b"<<<<<<<")
        || line.starts_with(b">>>>>>>")
        || line.starts_with(b"|||||||")
        || line == b"======="
}

/// Publish the agent-reconciled worktree of an `attention` attempt.
fn continue_attention_attempt(
    project_dir: &Path,
    repo: &Repository,
    attempt: &MergeAttempt,
    evidence: &[String],
) -> Result<(RootManifest, Transition, Vec<MergedFork>), RootsError> {
    let worktree = attempt.worktree.clone().ok_or_else(|| {
        RootsError::Merge(format!(
            "merge attempt {} records no reconciliation worktree; abort and prepare again",
            attempt.id
        ))
    })?;
    let worktree_dir = PathBuf::from(&worktree);
    if !worktree_dir.is_dir() {
        return Err(RootsError::Merge(format!(
            "reconciliation worktree for merge attempt {} is gone — abort {} and prepare again",
            attempt.id, attempt.id
        )));
    }
    let mut unresolved = Vec::new();
    for conflict in &attempt.conflicts {
        if !marker_gated(conflict.kind.as_deref()) {
            continue;
        }
        let file = worktree_dir.join(&conflict.path);
        // Deleting the file is a legitimate resolution.
        let Ok(bytes) = std::fs::read(&file) else {
            continue;
        };
        if bytes.split(|b| *b == b'\n').any(is_conflict_marker_line) {
            unresolved.push(conflict.path.clone());
        }
    }
    if !unresolved.is_empty() {
        unresolved.sort();
        return Err(RootsError::Merge(format!(
            "merge attempt {} is not fully resolved — conflict markers remain in: {}",
            attempt.id,
            unresolved.join(", ")
        )));
    }

    // The reconciled tree is captured exactly like a snapshot: same ignore
    // rules, same exclusions, no budget — this is a deliberate agent act.
    let built = build_tree(repo, &worktree_dir)?;
    let mut current_tree = repo.find_tree(built.tree)?;
    let trunk_oid = git2::Oid::from_str(&attempt.trunk_tip)?;
    let mut parents: Vec<git2::Oid> = vec![trunk_oid];
    let mut merged: Vec<MergedFork> = Vec::new();
    for fork in &attempt.folded_forks {
        parents.push(git2::Oid::from_str(&fork.tip)?);
        merged.push(MergedFork {
            name: fork.name.clone(),
            tip: fork.tip.clone(),
        });
    }
    // The conflicted fork heads the pending list; the agent's reconciliation
    // IS its fold.
    let conflicted = attempt.pending_forks.first().ok_or_else(|| {
        RootsError::Merge(format!(
            "merge attempt {} is attention without a pending fork",
            attempt.id
        ))
    })?;
    let mut head_oid = git2::Oid::from_str(&conflicted.tip)?;
    parents.push(head_oid);
    merged.push(MergedFork {
        name: conflicted.name.clone(),
        tip: conflicted.tip.clone(),
    });
    // Forks contained before the conflict were skipped silently at prepare;
    // name them in the evidence now.
    let mut skipped: Vec<String> = attempt
        .forks
        .iter()
        .filter(|fork| {
            !attempt.folded_forks.iter().any(|f| f.name == fork.name)
                && !attempt.pending_forks.iter().any(|f| f.name == fork.name)
        })
        .map(|fork| fork.name.clone())
        .collect();
    let fold_start = Instant::now();
    for fork in &attempt.pending_forks[1..] {
        let tip = git2::Oid::from_str(&fork.tip)?;
        let Some(mut index) = fold_fork_index(repo, head_oid, &current_tree, tip)? else {
            skipped.push(fork.name.clone());
            continue;
        };
        if index.has_conflicts() {
            let mut paths: Vec<String> = index
                .conflicts()?
                .filter_map(|c| {
                    let c = c.ok()?;
                    c.their
                        .or(c.our)
                        .or(c.ancestor)
                        .and_then(|f| String::from_utf8(f.path).ok())
                })
                .collect();
            paths.sort();
            paths.dedup();
            return Err(RootsError::Merge(format!(
                "fork `{}` conflicts with the reconciled tree — nothing published; adjust the worktree and `merge --continue {}` again, or abort and prepare again. Paths: {}",
                fork.name,
                attempt.id,
                paths.join(", ")
            )));
        }
        current_tree = repo.find_tree(index.write_tree_to(repo)?)?;
        head_oid = tip;
        parents.push(tip);
        merged.push(MergedFork {
            name: fork.name.clone(),
            tip: fork.tip.clone(),
        });
    }

    let evidence_json = json!({
        "kind_detail": "fork merge (agent-reconciled)",
        "attempt": attempt.id,
        "resolved_conflicts": attempt
            .conflicts
            .iter()
            .map(|conflict| json!({
                "fork": conflict.fork,
                "path": conflict.path,
                "kind": conflict.kind,
            }))
            .collect::<Vec<_>>(),
        "agent_evidence": evidence,
    });
    let reconcile_ms = chrono::DateTime::parse_from_rfc3339(&attempt.created_at)
        .map(|prepared| {
            chrono::Utc::now()
                .signed_duration_since(prepared.with_timezone(&chrono::Utc))
                .num_milliseconds()
        })
        .unwrap_or(0)
        .max(0) as u128;
    let mut phases = vec![
        ("agent_reconciliation".to_string(), reconcile_ms),
        (
            "fold_remaining".to_string(),
            fold_start.elapsed().as_millis(),
        ),
    ];
    let result = publish_merge(
        repo,
        project_dir,
        trunk_oid,
        current_tree.id(),
        parents,
        merged,
        skipped,
        &attempt.harness,
        Some(evidence_json),
        &[],
        &mut phases,
    )?;
    remove_merge_attempt_state(project_dir, &attempt.id)?;
    Ok(result)
}

/// `stateroot merge <fork>…` — fold fork tips into `refs/stateroot/latest`.
/// Returns the merge root and the forks that contributed.
///
/// 6C contract: runs ONLY from the trunk checkout (a fork worktree fails
/// closed with the exact recovery); the trunk ref transaction is CAS from
/// base selection through publication (a moved trunk recomputes the fold);
/// the merged tree is materialized into the trunk filesystem and verified
/// BEFORE the ref advances (dirty workspaces refuse; a failed
/// materialization restores the base); merged fork worktrees are cleaned up
/// automatically, with cleanup failures left as visible retryable state.
pub fn merge_forks(
    project_dir: &Path,
    forks: &[String],
    harness: &str,
) -> Result<(RootManifest, Transition, Vec<MergedFork>), RootsError> {
    merge_forks_resolving(project_dir, forks, harness, &[])
}

/// Fold forks while explicitly retaining the trunk version of named
/// source-file conflicts. This is intentionally opt-in: callers must inspect
/// a failed merge, reconcile the trunk file, then name each path. It never
/// turns normal source conflicts into an implicit strategy.
pub fn merge_forks_resolving(
    project_dir: &Path,
    forks: &[String],
    harness: &str,
    keep_trunk_paths: &[String],
) -> Result<(RootManifest, Transition, Vec<MergedFork>), RootsError> {
    lineage_refname_checked(project_dir)?;
    if forks.is_empty() {
        return Err(RootsError::Merge(
            "no forks named — pass at least one fork to merge".into(),
        ));
    }
    if local_store::fork_context(project_dir).is_some() {
        return Err(RootsError::Merge(
            "merge must run from the trunk checkout (this directory is a fork worktree) — run it from the project trunk"
                .into(),
        ));
    }
    const CAS_RETRIES: usize = 8;
    let mut attempt = 0;
    loop {
        match merge_forks_once(project_dir, forks, harness, keep_trunk_paths, None) {
            Err(RootsError::RefCas(crate::safe_io::RefCasError::Moved { .. }))
                if keep_trunk_paths.is_empty() && attempt < CAS_RETRIES =>
            {
                attempt += 1;
                continue;
            }
            other => return other,
        }
    }
}

fn merge_forks_once(
    project_dir: &Path,
    forks: &[String],
    harness: &str,
    keep_trunk_paths: &[String],
    prepared: Option<&MergeAttempt>,
) -> Result<(RootManifest, Transition, Vec<MergedFork>), RootsError> {
    let repo = ensure_repo(project_dir)?;
    let base_oid = repo
        .refname_to_id(&lineage_refs(&repo)?.latest)
        .map_err(|_| RootsError::NotFound("no roots yet — nothing to merge into".into()))?;
    require_supported_root_metadata(project_dir, &base_oid.to_string())?;
    if let Some(attempt) = prepared {
        if !metadata_successor(&repo, attempt.trunk_tip.parse()?, base_oid)? {
            return Err(RootsError::Merge(
                "prepared trunk changed; prepare again".into(),
            ));
        }
    }
    let analysis_start = Instant::now();
    // The accumulated fold: `current_tree` is the union so far, `head_oid`
    // is the line's head for the NEXT merge_base. After folding fork A the
    // union contains A's work, so B must merge against (A's tip) as the
    // base line — never against the original trunk, or A's edits are
    // silently dropped (and cross-fork conflicts go undetected).
    let mut head_oid = base_oid;
    let mut current_tree = repo.find_commit(base_oid)?.tree()?;
    let mut parents: Vec<git2::Oid> = vec![base_oid];
    let mut merged: Vec<MergedFork> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    let mut unresolved_trunk_paths: BTreeSet<String> = keep_trunk_paths.iter().cloned().collect();

    for name in forks {
        let refname = lineage_refs(&repo)?.fork(name);
        let tip = repo
            .refname_to_id(&refname)
            .map_err(|_| RootsError::NotFound(format!("no fork named {name}")))?;
        if let Some(attempt) = prepared {
            if !attempt
                .forks
                .iter()
                .any(|f| f.name == *name && f.tip == tip.to_string())
            {
                return Err(RootsError::Merge(format!(
                    "prepared fork {name} moved; prepare again"
                )));
            }
        }
        require_supported_root_metadata(project_dir, &tip.to_string())?;
        let Some(mut index) = fold_fork_index(&repo, head_oid, &current_tree, tip)? else {
            // The accumulated line already contains this fork entirely.
            skipped.push(name.clone());
            continue;
        };
        resolve_explicit_trunk_conflicts(&mut index, &mut unresolved_trunk_paths)?;
        if index.has_conflicts() {
            let mut paths: Vec<String> = index
                .conflicts()?
                .filter_map(|c| {
                    let c = c.ok()?;
                    c.their
                        .or(c.our)
                        .or(c.ancestor)
                        .and_then(|f| String::from_utf8(f.path).ok())
                })
                .collect();
            paths.sort();
            paths.dedup();
            return Err(RootsError::Merge(format!(
                "merge conflict in fork `{name}` — no merge root created; resolve and retry. Conflicting paths: {}",
                paths.join(", ")
            )));
        }
        let tree_oid = index.write_tree_to(&repo)?;
        current_tree = repo.find_tree(tree_oid)?;
        head_oid = tip;
        parents.push(tip);
        merged.push(MergedFork {
            name: name.clone(),
            tip: tip.to_string(),
        });
    }

    if merged.is_empty() {
        return Err(RootsError::Merge(format!(
            "nothing to merge — every named fork is already contained in the trunk ({})",
            skipped.join(", ")
        )));
    }
    if !unresolved_trunk_paths.is_empty() {
        return Err(RootsError::Merge(format!(
            "cannot keep trunk version of {}: not a merge conflict",
            unresolved_trunk_paths
                .iter()
                .map(|path| format!("`{path}`"))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }

    let mut phases = vec![("analysis".to_string(), analysis_start.elapsed().as_millis())];
    publish_merge(
        &repo,
        project_dir,
        base_oid,
        current_tree.id(),
        parents,
        merged,
        skipped,
        harness,
        prepared.map(|a| json!({"attempt":a.id})),
        &[],
        &mut phases,
    )
}

/// Fail-closed verdict when the trunk workspace moved after preparation.
const LIVE_DRIFT_MESSAGE: &str = "live workspace changed during merge preparation; nothing materialized or published; retry from current state";

/// Cap on reported drift names so the diagnostic stays bounded even when a
/// concurrent build rewrites thousands of paths.
const LIVE_DRIFT_PATH_LIMIT: usize = 20;

/// Names-only delta between the frozen live tree and its rebuild. Contents are
/// never read or reported; a delta that cannot be computed degrades to the
/// bare fail-closed message rather than masking the verdict.
fn live_drift_detail(repo: &Repository, frozen: git2::Oid, rebuilt: git2::Oid) -> Option<String> {
    let paths = (|| -> Result<BTreeSet<String>, git2::Error> {
        let frozen = repo.find_tree(frozen)?;
        let rebuilt = repo.find_tree(rebuilt)?;
        let diff = repo.diff_tree_to_tree(Some(&frozen), Some(&rebuilt), None)?;
        Ok(diff
            .deltas()
            .filter_map(|delta| {
                delta
                    .new_file()
                    .path()
                    .or_else(|| delta.old_file().path())
                    .map(|path| {
                        path.to_string_lossy()
                            .replace('\\', "/")
                            .escape_debug()
                            .to_string()
                    })
            })
            .collect())
    })()
    .unwrap_or_default();
    if paths.is_empty() {
        return None;
    }
    let total = paths.len();
    let shown = paths.iter().take(LIVE_DRIFT_PATH_LIMIT);
    let mut listed = shown.cloned().collect::<Vec<_>>().join(", ");
    if total > LIVE_DRIFT_PATH_LIMIT {
        listed.push_str(&format!(" (+{} more)", total - LIVE_DRIFT_PATH_LIMIT));
    }
    Some(format!("Changed paths ({total}): {listed}"))
}

/// A detached delegation worker's append-only log
/// (`.stateroot/delegations/<stamp>-<id>-d<depth>.log`). Delegation metadata
/// (`*.json`), locks and every other operational record are not covered.
fn receiver_delegation_log_path(path: &str) -> bool {
    let Some(name) = path.strip_prefix(".stateroot/delegations/") else {
        return false;
    };
    name.strip_suffix(".log").is_some_and(|stem| {
        !stem.is_empty()
            && stem
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    })
}

// Only receiver-owned writers can advance between the two scans. A
// generation is eligible only when neither checkout will write its path.
fn concurrent_record(path: &str) -> bool {
    receiver_delegation_log_path(path)
        || path
            .strip_prefix(".stateroot/delegations/")
            .is_some_and(|name| !name.contains('/') && name.ends_with(".json"))
        || path == SPOOL_CURRENT_PATH
        || path
            .strip_prefix(SPOOL_SEGMENTS_PREFIX)
            .is_some_and(|name| {
                name.contains("__")
                    && !name.contains('/')
                    && (name.ends_with(".jsonl")
                        || name.ends_with(".frontier.json")
                        || name.ends_with(".sealed.json"))
            })
}

fn valid_receiver_advance(path: &str, old: &[u8], new: &[u8]) -> bool {
    if receiver_delegation_log_path(path) {
        return new.len() > old.len() && new.starts_with(old);
    }
    if let Some(name) = path
        .strip_prefix(".stateroot/delegations/")
        .and_then(|name| name.strip_suffix(".json"))
    {
        return crate::delegation_status::valid_advance(name, old, new);
    }
    crate::observations::valid_capture_advance(path, old, new)
}

fn late_receiver_changes(
    repo: &Repository,
    frozen: git2::Oid,
    folded: git2::Oid,
    rebuilt: git2::Oid,
) -> Result<Option<Vec<String>>, RootsError> {
    let frozen = repo.find_tree(frozen)?;
    let folded = repo.find_tree(folded)?;
    let rebuilt = repo.find_tree(rebuilt)?;
    let delta = repo.diff_tree_to_tree(Some(&frozen), Some(&rebuilt), None)?;
    let mut paths = Vec::new();
    for change in delta.deltas() {
        let Some(path) = change.new_file().path().and_then(|p| p.to_str()) else {
            return Ok(None);
        };
        if !concurrent_record(path)
            || !matches!(change.status(), git2::Delta::Added | git2::Delta::Modified)
        {
            return Ok(None);
        }
        let entry = folded.get_path(Path::new(path));
        let old = match change.status() {
            git2::Delta::Added
                if entry
                    .as_ref()
                    .is_err_and(|e| e.code() == git2::ErrorCode::NotFound) =>
            {
                None
            }
            git2::Delta::Modified
                if entry.is_ok_and(|e| {
                    e.id() == change.old_file().id()
                        && e.filemode() == i32::from(change.new_file().mode())
                        && change.old_file().mode() == change.new_file().mode()
                }) =>
            {
                Some(repo.find_blob(change.old_file().id())?)
            }
            _ => return Ok(None),
        };
        let new = repo.find_blob(change.new_file().id())?;
        if !valid_receiver_advance(
            path,
            old.as_ref().map_or(&[], |blob| blob.content()),
            new.content(),
        ) {
            return Ok(None);
        }
        paths.push(path.to_owned());
    }
    Ok(Some(paths))
}

/// Materialize the merged tree into the trunk, verify it byte-for-byte, and
/// only then publish the N+1-parent merge root. A checkout failure or a
/// verification mismatch restores the pre-merge tree and publishes nothing.
/// Merged fork worktrees are marked `cleanup_pending` after publication —
/// deletion never delays or invalidates the merge. `phases` collects
/// structured per-phase timings into the transition evidence; only merge
/// internals are measured, never caller or build time.
#[allow(clippy::too_many_arguments)]
fn publish_merge(
    repo: &Repository,
    project_dir: &Path,
    base_oid: git2::Oid,
    merge_tree_oid: git2::Oid,
    parents: Vec<git2::Oid>,
    merged: Vec<MergedFork>,
    skipped: Vec<String>,
    harness: &str,
    evidence_extra: Option<Value>,
    keep_main: &[RetainedMainPath],
    phases: &mut Vec<(String, u128)>,
) -> Result<(RootManifest, Transition, Vec<MergedFork>), RootsError> {
    let lock_dir = local_store::root(project_dir).join("local/locks");
    let lineage = lineage_refname_checked(project_dir)?;
    let lock_start = Instant::now();
    let names = lineage_refs(repo)?;
    let mut fork_refs = merged
        .iter()
        .map(|fork| (names.fork(&fork.name), &fork.tip))
        .collect::<Vec<_>>();
    fork_refs.sort_unstable();
    let mut fork_guards = Vec::new();
    for (name, tip) in fork_refs {
        fork_guards.push(
            crate::safe_io::ResourceLock::acquire(crate::safe_io::ref_lock_path(&lock_dir, &name))
                .map_err(crate::safe_io::RefCasError::from)?,
        );
        if repo.refname_to_id(&name)?.to_string() != *tip {
            return Err(RootsError::Merge(format!(
                "fork `{name}` moved before publication; prepare again"
            )));
        }
    }
    let guard =
        crate::safe_io::ResourceLock::acquire(crate::safe_io::ref_lock_path(&lock_dir, &lineage))
            .map_err(crate::safe_io::RefCasError::from)?;
    phases.push(("lock_wait".into(), lock_start.elapsed().as_millis()));
    let published_base = repo.refname_to_id(&lineage)?;
    if published_base != base_oid
        && evidence_extra
            .as_ref()
            .and_then(|e| e["verification_ids"].as_array())
            .is_some_and(|v| !v.is_empty())
    {
        return Err(RootsError::Merge(
            "verified trunk tip moved before candidate publication; prepare again".into(),
        ));
    }
    // A direct merge has no prepared receipt to invalidate. Refold
    // against a genuinely newer trunk instead of publishing the old tree.
    // Prepared/explicit choices must never be replayed on different inputs.
    if published_base != base_oid
        && evidence_extra.is_none()
        && repo.graph_descendant_of(published_base, base_oid)?
        && !metadata_successor(repo, base_oid, published_base)?
    {
        return Err(crate::safe_io::RefCasError::Moved {
            refname: lineage,
            expected: base_oid.to_string(),
            current: published_base.to_string(),
        }
        .into());
    }
    if !metadata_successor(repo, base_oid, published_base)? {
        return Err(RootsError::Merge(
            "trunk moved before materialization; nothing applied; prepare again".into(),
        ));
    }
    let mut parents = parents;
    if published_base != base_oid {
        require_supported_root_metadata(project_dir, &published_base.to_string())?;
        parents[0] = published_base;
    }
    // Rebase unpinned live intelligence onto the frozen product fold. Clean
    // three-way additions (learning IDs, checkpoints, child receipts) survive;
    // unresolved competing intelligence fails closed rather than disappearing.
    let frozen = repo.find_commit(base_oid)?.tree()?;
    let _store_guards = materialization_guards_retaining_main(
        repo,
        project_dir,
        frozen.id(),
        merge_tree_oid,
        true,
        keep_main,
    )?;
    let live = build_tree(repo, project_dir)?;
    if evidence_extra
        .as_ref()
        .is_some_and(|v| v["staged_tree"].is_string())
        && project_files_changed(repo, base_oid, live.tree)?
    {
        return Err(RootsError::Merge(format!("source drift since preparation; sealed candidate retained; snapshot and prepare again. {}",live_drift_detail(repo, frozen.id(), live.tree).unwrap_or_default())));
    }
    let folded = repo.find_tree(merge_tree_oid)?;
    let live_tree = repo.find_tree(live.tree)?;
    verify_retained_main_paths(&live_tree, keep_main)?;
    let mut live_index = repo.merge_trees(&frozen, &folded, &live_tree, None)?;
    preserve_plan_declaration_conflicts(repo, &mut live_index, &frozen, &folded, &live_tree)?;
    apply_receiver_records(repo, &mut live_index, &frozen, &live_tree, &folded, true)?;
    apply_retained_main_paths(&mut live_index, keep_main)?;
    let conflicts: Vec<_> = live_index.conflicts()?.collect::<Result<Vec<_>, _>>()?;
    for conflict in conflicts {
        let Some(path) = conflict
            .their
            .as_ref()
            .or(conflict.our.as_ref())
            .and_then(|entry| std::str::from_utf8(&entry.path).ok())
            .map(str::to_owned)
        else {
            continue;
        };
        if path == crate::fidelity::MANIFEST_PATH
            && [
                conflict.ancestor.as_ref(),
                conflict.our.as_ref(),
                conflict.their.as_ref(),
            ]
            .into_iter()
            .flatten()
            .all(|entry| crate::fidelity::generated_declaration(repo, entry.id))
        {
            live_index.conflict_remove(Path::new(&path))?;
            if let Some(mut entry) = conflict.their {
                entry.flags &= !0x3000;
                live_index.add(&entry)?;
            }
        } else if matches!(
            path.as_str(),
            ".stateroot/project/state.json" | ".stateroot/handoffs/current.json"
        ) {
            let mut entry = conflict.their.ok_or_else(|| {
                RootsError::Merge("live control record deleted during merge".into())
            })?;
            live_index.conflict_remove(Path::new(&path))?;
            entry.flags &= !0x3000;
            live_index.add(&entry)?;
        } else if path.starts_with(".stateroot/plans/") && path.ends_with(".json") {
            let selected = newest_plan_entry(repo, conflict.our, conflict.their)?;
            if let Some(mut entry) = selected {
                live_index.conflict_remove(Path::new(&path))?;
                entry.flags &= !0x3000;
                live_index.add(&entry)?;
            }
        } else if path == ".stateroot/wiki/index.md" {
            if let Some(entry) = merge_wiki_index(repo, conflict)? {
                live_index.conflict_remove(Path::new(&path))?;
                live_index.add(&entry)?;
            }
        }
    }
    let mut live_entries = git2::Index::new()?;
    live_entries.read_tree(&live_tree)?;
    for entry in live_entries.iter() {
        let path = String::from_utf8_lossy(&entry.path);
        if matches!(
            path.as_ref(),
            ".stateroot/project/state.json"
                | ".stateroot/handoffs/current.json"
                | ".stateroot/spool/current.json"
        ) {
            live_index.add(&entry)?;
            continue;
        }
        if !path.starts_with(".stateroot/plans/") || !path.ends_with(".json") {
            continue;
        }
        // An active live plan does not override an unresolved execution
        // declaration conflict merely by being the receiver's current plan.
        if live_index.conflict_get(Path::new(path.as_ref())).is_ok() {
            continue;
        }
        let live_value: Value = serde_json::from_slice(repo.find_blob(entry.id)?.content())?;
        if live_value["status"] != "active" {
            continue;
        }
        let incoming_done = live_index
            .get_path(Path::new(path.as_ref()), 0)
            .and_then(|incoming| repo.find_blob(incoming.id).ok())
            .and_then(|blob| serde_json::from_slice::<Value>(blob.content()).ok())
            .is_some_and(|value| matches!(value["status"].as_str(), Some("done" | "abandoned")));
        if !incoming_done {
            live_index.add(&entry)?;
        }
    }
    if live_index.has_conflicts() {
        let paths: Vec<String> = live_index
            .conflicts()?
            .flatten()
            .filter_map(|conflict| {
                conflict
                    .their
                    .or(conflict.our)
                    .and_then(|entry| String::from_utf8(entry.path).ok())
            })
            .collect();
        return Err(RootsError::Merge(format!("live unpinned state conflicts with the prepared fold; nothing materialized or published; snapshot live state and prepare again. Paths: {}", paths.join(", "))));
    }
    let merge_tree_oid = live_index.write_tree_to(repo)?;
    // Materialize BEFORE publication (6C): the merged tree must land on
    // disk, verified, before the ref advances. The workspace protection is
    // content-based and covers EVERY base-tracked path (a force checkout
    // overwrites all of them, not just the merge's changed paths);
    // untracked extras and store bookkeeping never block — the next
    // checkpoint capturing them is honest new work, not a merge lie.
    let base_tree = repo.find_commit(base_oid)?.tree()?;
    let current_tree = repo.find_tree(merge_tree_oid)?;
    crate::fidelity::require_supported_declaration(repo, &current_tree)?;
    verify_retained_main_paths(&current_tree, keep_main)?;
    let dirty = workspace_conflicts(repo, project_dir, &base_tree, &current_tree)?;
    if !dirty.is_empty() {
        return Err(RootsError::Merge(format!(
            "trunk workspace has uncommitted change(s) the merge would overwrite — refusing: snap, revert, or clean first. Paths: {}",
            dirty.join(", ")
        )));
    }
    let base_tree_oid = live.tree;
    // The root stores normalized modes, so compare native permissions as well.
    // Untouched receiver logs stay out of both checkout passes.
    let mut receiver_logs = std::collections::BTreeMap::new();
    if let Ok(dir) = live_tree.get_path(Path::new(".stateroot/delegations")) {
        if dir.kind() == Some(git2::ObjectType::Tree) {
            for entry in repo.find_tree(dir.id())?.iter() {
                let path = format!(
                    ".stateroot/delegations/{}",
                    entry.name().unwrap_or_default()
                );
                if receiver_delegation_log_path(&path)
                    && current_tree.get_path(Path::new(&path)).is_ok_and(|target| {
                        target.id() == entry.id() && target.filemode() == entry.filemode()
                    })
                {
                    let mode = std::fs::symlink_metadata(project_dir.join(&path))
                        .ok()
                        .filter(|metadata| metadata.is_file())
                        .map(|metadata| metadata.permissions());
                    receiver_logs.insert(path, mode);
                }
            }
        }
    }
    let log_mode_matches = |path: &str, expected: &Option<std::fs::Permissions>| {
        let actual = std::fs::symlink_metadata(project_dir.join(path))
            .ok()
            .filter(|metadata| metadata.is_file())
            .map(|metadata| metadata.permissions());
        match (actual.as_ref(), expected.as_ref()) {
            (Some(actual), Some(expected)) => {
                crate::safe_io::same_file_permissions(actual, expected)
            }
            (None, None) => true,
            _ => false,
        }
    };
    live_rebuild_observer(project_dir);
    let rebuilt = build_tree(repo, project_dir)?.tree;
    if let Some((path, _)) = receiver_logs
        .iter()
        .find(|(path, permissions)| !log_mode_matches(path, permissions))
    {
        return Err(RootsError::Merge(format!(
            "{LIVE_DRIFT_MESSAGE} Changed permissions: {path}"
        )));
    }
    let mut late_changes = Vec::new();
    if rebuilt != live.tree {
        let Some(paths) = late_receiver_changes(repo, live.tree, merge_tree_oid, rebuilt)? else {
            return Err(RootsError::Merge(
                match live_drift_detail(repo, live.tree, rebuilt) {
                    Some(detail) => format!("{LIVE_DRIFT_MESSAGE} {detail}"),
                    None => LIVE_DRIFT_MESSAGE.into(),
                },
            ));
        };
        late_changes = paths;
    }
    // Verified late appends are not merge inputs and stay untouched by the
    // forward checkout (live and folded entries are identical). Retaining
    // them here keeps the rollback checkout from writing the frozen bytes
    // back over the appended suffix.
    let mut checkout_keep_main = keep_main.to_vec();
    checkout_keep_main.extend(receiver_logs.keys().map(|path| RetainedMainPath {
        path: path.clone(),
        blob: None,
        mode: None,
    }));
    let checkout = |tree: git2::Oid| -> Result<(), RootsError> {
        checkout_tree_delta(
            repo,
            project_dir,
            tree,
            // Roll back only the forward delta, including a partial checkout.
            // A fresh scan here would make unrelated concurrent arrivals deletions.
            Some(if tree == merge_tree_oid {
                live.tree
            } else {
                merge_tree_oid
            }),
            &checkout_keep_main,
            true,
        )
    };
    let phase_start = Instant::now();
    if let Err(err) = checkout(merge_tree_oid) {
        // libgit2 may have applied a subset of paths before discovering an
        // OS-level checkout failure. The published lineage must therefore
        // never depend on an assumed all-or-nothing checkout.
        let _ = checkout(base_tree_oid);
        return Err(err);
    }
    phases.push(("materialize".into(), phase_start.elapsed().as_millis()));
    let phase_start = Instant::now();
    let verified = tree_materialized(repo, project_dir, &base_tree, &current_tree)
        && receiver_logs
            .iter()
            .all(|(path, permissions)| log_mode_matches(path, permissions))
        && late_receiver_logs_preserved(repo, project_dir, rebuilt, receiver_logs.keys());
    phases.push(("verify".into(), phase_start.elapsed().as_millis()));
    if !verified {
        let _ = checkout(base_tree_oid);
        return Err(RootsError::Merge(
            "materialization verification failed — the workspace was restored to the pre-merge root; nothing was published"
                .into(),
        ));
    }

    /// The verified late delegation-log appends must still extend the frozen
    /// capture on disk; a checkout or a torn writer must never truncate them.
    fn late_receiver_logs_preserved<'a>(
        repo: &Repository,
        project_dir: &Path,
        frozen: git2::Oid,
        mut paths: impl Iterator<Item = &'a String>,
    ) -> bool {
        let frozen = match repo.find_tree(frozen) {
            Ok(tree) => tree,
            Err(_) => return false,
        };
        paths.all(|path| {
            let Some(entry) = frozen.get_path(Path::new(path)).ok() else {
                return false;
            };
            let Ok(blob) = repo.find_blob(entry.id()) else {
                return false;
            };
            std::fs::read(project_dir.join(path))
                .is_ok_and(|bytes| bytes.starts_with(blob.content()))
        })
    }

    /// Materialization verification: every merge-tree blob (outside
    /// `.stateroot/` bookkeeping and ignored paths) must exist on disk with
    /// identical bytes, and every base path the merge deleted must be gone.
    /// Direct content comparison — index-free and free of the mtime/stat-
    /// cache semantics that make a rebuild-and-diff check flaky on Windows.
    /// Pure untracked additions on disk are free to exist — "the next
    /// checkpoint is a no-op UNLESS new edits exist", and untracked new work
    /// is exactly that, not a merge lie.
    fn tree_materialized(
        repo: &Repository,
        project_dir: &Path,
        base_tree: &git2::Tree,
        merge_tree: &git2::Tree,
    ) -> bool {
        let ignore = crate::sync_engine::ignore::IgnoreRules::load(project_dir);
        let mut ok = true;
        let mut merge_paths = std::collections::HashSet::new();
        merge_tree
            .walk(git2::TreeWalkMode::PreOrder, |dir, entry| {
                if entry.kind() != Some(git2::ObjectType::Blob) {
                    return git2::TreeWalkResult::Ok;
                }
                let rel = format!("{}{}", dir, entry.name().unwrap_or(""));
                if rel.starts_with(".stateroot") || ignore.is_ignored(&rel, false) {
                    return git2::TreeWalkResult::Ok;
                }
                merge_paths.insert(rel.clone());
                let present = entry
                    .to_object(repo)
                    .and_then(|o| o.peel_to_blob())
                    .map(|blob| {
                        std::fs::read(project_dir.join(&rel))
                            .map(|bytes| bytes == blob.content())
                            .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if !present {
                    ok = false;
                }
                git2::TreeWalkResult::Ok
            })
            .expect("tree walk");
        base_tree
            .walk(git2::TreeWalkMode::PreOrder, |dir, entry| {
                if entry.kind() != Some(git2::ObjectType::Blob) {
                    return git2::TreeWalkResult::Ok;
                }
                let rel = format!("{}{}", dir, entry.name().unwrap_or(""));
                if rel.starts_with(".stateroot") || ignore.is_ignored(&rel, false) {
                    return git2::TreeWalkResult::Ok;
                }
                if !merge_paths.contains(&rel) && project_dir.join(&rel).exists() {
                    ok = false;
                }
                git2::TreeWalkResult::Ok
            })
            .expect("tree walk");
        ok
    }

    /// Base-tracked paths whose on-disk content differs from the BASE blob —
    /// uncommitted work a force checkout would silently overwrite. Content-
    /// based and index-free; covers every path in the base tree (the checkout
    /// overwrites all of them, not just the merge's changed paths). Ignored
    /// and `.stateroot/` bookkeeping paths never block. Additionally: a
    /// user-index (staged) file absent from the base tree whose path the
    /// MERGE tree also writes, with different content, refuses — the staged
    /// bytes would otherwise be lost without any merge record of them.
    fn workspace_conflicts(
        repo: &Repository,
        project_dir: &Path,
        base_tree: &git2::Tree,
        merge_tree: &git2::Tree,
    ) -> Result<Vec<String>, RootsError> {
        let ignore = crate::sync_engine::ignore::IgnoreRules::load(project_dir);
        let mut conflicts = Vec::new();
        base_tree
            .walk(git2::TreeWalkMode::PreOrder, |dir, entry| {
                if entry.kind() != Some(git2::ObjectType::Blob) {
                    return git2::TreeWalkResult::Ok;
                }
                let name = entry.name().unwrap_or("");
                let rel = format!("{dir}{name}");
                if rel.starts_with(".stateroot") || ignore.is_ignored(&rel, false) {
                    return git2::TreeWalkResult::Ok;
                }
                let Ok(blob) = entry.to_object(repo).and_then(|o| o.peel_to_blob()) else {
                    return git2::TreeWalkResult::Ok;
                };
                let disk_path = project_dir.join(&rel);
                match std::fs::read(&disk_path) {
                    Ok(bytes) if bytes == blob.content() => {}
                    Ok(_) => conflicts.push(rel.clone()),
                    Err(_) => conflicts.push(rel.clone()),
                }
                git2::TreeWalkResult::Ok
            })
            .expect("tree walk");
        let index = repo.index()?;
        for i in 0..index.len() {
            let Some(entry) = index.get(i) else {
                continue;
            };
            let rel = String::from_utf8_lossy(&entry.path).replace('\\', "/");
            if rel.is_empty()
                || rel.starts_with(".stateroot")
                || ignore.is_ignored(&rel, false)
                || base_tree.get_path(Path::new(&rel)).is_ok()
            {
                continue;
            }
            let Ok(target) = merge_tree.get_path(Path::new(&rel)) else {
                continue;
            };
            let Ok(blob) = target.to_object(repo).and_then(|o| o.peel_to_blob()) else {
                continue;
            };
            let staged = std::fs::read(project_dir.join(&rel))
                .map(|bytes| bytes != blob.content())
                .unwrap_or(false);
            if staged {
                conflicts.push(rel);
            }
        }
        Ok(conflicts)
    }

    let reason = format!(
        "merge {}{}",
        merged
            .iter()
            .map(|f| f.name.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        if skipped.is_empty() {
            String::new()
        } else {
            format!(" (skipped contained: {})", skipped.join(", "))
        }
    );
    let message = format!("{reason} (by {harness})");
    let phase_start = Instant::now();
    publication_observer(project_dir);
    let merge_tree_oid = observed_materialized_tree(repo, project_dir, merge_tree_oid, base_oid)?;
    let merge_tree_oid =
        crate::fidelity::publication_tree(repo, merge_tree_oid, project_dir, None, "merge", None)?;
    let oid = commit_root(repo, merge_tree_oid, &parents, &message)?;
    let parent_hashes: Vec<String> = parents.iter().map(|o| o.to_string()).collect();
    let (files_pinned, tree_bytes) = tree_stats(repo, merge_tree_oid);
    phases.push(("publish".into(), phase_start.elapsed().as_millis()));
    let mut evidence = json!({
        "kind_detail": "fork merge",
        "merged_forks": merged.iter().map(|f| json!({"name": f.name, "tip": f.tip})).collect::<Vec<_>>(),
        "skipped_contained": skipped,
        "base": base_oid.to_string(),
        "harness": harness,
        "phases": phases
            .iter()
            .map(|(name, ms)| json!({"phase": name, "ms": ms}))
            .collect::<Vec<_>>(),
    });
    if let (Some(extra), Some(base)) = (evidence_extra, evidence.as_object_mut()) {
        if let Some(extra) = extra.as_object() {
            for (key, value) in extra {
                base.insert(key.clone(), value.clone());
            }
        }
    }
    if published_base != base_oid {
        evidence["frozen_trunk"] = json!(base_oid.to_string());
        evidence["base"] = json!(published_base.to_string());
    }
    if !late_changes.is_empty() {
        let (logs, records): (Vec<_>, Vec<_>) = late_changes
            .iter()
            .partition(|p| receiver_delegation_log_path(p));
        if !logs.is_empty() {
            evidence["late_receiver_logs"] = json!(logs);
        }
        if !records.is_empty() {
            evidence["late_receiver_records"] = json!(records);
        }
    }
    let (manifest, transition) = persist_root(
        repo,
        project_dir,
        oid,
        parent_hashes,
        harness,
        &reason,
        files_pinned,
        tree_bytes,
        "merge",
        evidence,
        Some(&guard),
    )?;

    // Cleanup is deferred (6C): publishing the merge root must not wait on
    // worktree deletion. A registered worktree is retained and marked
    // `cleanup_pending` so `stateroot merge --cleanup` can retry later.
    for fork in &merged {
        if registered_worktree_path(project_dir, &fork.name).is_some() {
            let _ = record_cleanup_pending(
                project_dir,
                &fork.name,
                &cleanup_pending_message(&fork.name),
            );
        }
    }

    Ok((manifest, transition, merged))
}

/// Retry deferred worktree cleanup for named merged forks.
///
/// Missing paths count as already removed. Success prunes Git worktree
/// metadata, unregisters the path, and clears `cleanup_pending`. Failure
/// or timeout leaves retry state intact. The merge root is never moved.
pub fn cleanup_merged_forks(
    project_dir: &Path,
    forks: &[String],
) -> Result<Vec<ForkCleanup>, RootsError> {
    lineage_refname_checked(project_dir)?;
    if forks.is_empty() {
        return Err(RootsError::Merge(
            "no forks named — pass at least one fork to clean up".into(),
        ));
    }
    let repo = ensure_repo(project_dir)?;
    let mut results = Vec::new();
    for name in forks {
        let refname = lineage_refs(&repo)?.fork(name);
        if repo.refname_to_id(&refname).is_err() && !fork_record_path(project_dir, name).exists() {
            return Err(RootsError::NotFound(format!("no fork named {name}")));
        }
        results.push(cleanup_merged_fork_worktree(&repo, project_dir, name)?);
    }
    Ok(results)
}

fn fork_record_path(project_dir: &Path, name: &str) -> PathBuf {
    local_store::root(project_dir)
        .join(FORKS_DIR)
        .join(format!("{name}.json"))
}

fn cleanup_pending_message(name: &str) -> String {
    format!("worktree retained after merge — run `stateroot merge --cleanup {name}`")
}

fn record_cleanup_pending(project_dir: &Path, name: &str, message: &str) -> Result<(), RootsError> {
    update_fork_record(project_dir, name, |record| {
        record["cleanup_pending"] = json!(message);
    })
}

fn clear_cleanup_pending(project_dir: &Path, name: &str) -> Result<(), RootsError> {
    update_fork_record(project_dir, name, |record| {
        if let Some(obj) = record.as_object_mut() {
            obj.remove("cleanup_pending");
        }
    })
}

fn update_fork_record(
    project_dir: &Path,
    name: &str,
    edit: impl FnOnce(&mut Value),
) -> Result<(), RootsError> {
    let path = fork_record_path(project_dir, name);
    let mut record = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_else(|| json!({"name": name}));
    edit(&mut record);
    write_json(&path, &record)
}

fn merge_cleanup_budget() -> Duration {
    #[cfg(test)]
    {
        let ms = TEST_CLEANUP_BUDGET_MS.with(std::cell::Cell::get);
        if ms > 0 {
            return Duration::from_millis(ms);
        }
    }
    MERGE_CLEANUP_BUDGET
}

/// Default local-only location for an isolated agent checkout. Explicit external
/// paths remain supported; ordinary project directories are never worktrees.
pub fn managed_worktree_path(project_dir: &Path, name: &str) -> Result<PathBuf, RootsError> {
    validate_fork_name(name)?;
    Ok(project_dir
        .canonicalize()?
        .join(".stateroot/local/worktrees")
        .join(name))
}

fn resolved_worktree_path(path: &Path) -> Result<PathBuf, RootsError> {
    let absolute = std::path::absolute(path)?;
    let mut ancestor = absolute.as_path();
    let mut suffix = Vec::new();
    while !ancestor.exists() {
        suffix.push(
            ancestor
                .components()
                .next_back()
                .ok_or_else(|| RootsError::Merge("worktree path has no existing ancestor".into()))?
                .as_os_str()
                .to_os_string(),
        );
        ancestor = ancestor
            .parent()
            .ok_or_else(|| RootsError::Merge("worktree path has no existing ancestor".into()))?;
    }
    let mut resolved = ancestor.canonicalize()?;
    for component in suffix.into_iter().rev() {
        if component == ".." {
            resolved.pop();
        } else {
            resolved.push(component);
        }
    }
    Ok(resolved)
}

/// Creation and deletion share one destination owner, including across
/// Windows/WSL aliases. Independent worktree paths never share this lock.
fn fork_worktree_path_guard(
    repo: &Repository,
    path: &Path,
) -> Result<crate::safe_io::ResourceLock, RootsError> {
    use sha2::Digest;
    let resolved = resolved_worktree_path(path)?;
    let mut key = crate::path_identity::normalize_host_path(&resolved.to_string_lossy());
    if key.as_bytes().get(1) == Some(&b':') {
        key.make_ascii_lowercase();
    }
    let owner = Repository::open(repo.commondir())?;
    let project = owner
        .workdir()
        .ok_or_else(|| RootsError::Merge("worktree owner has no checkout".into()))?;
    let lock = local_store::root(project).join("local/locks").join(format!(
        "fork-path-{:x}.lock",
        sha2::Sha256::digest(key.as_bytes())
    ));
    crate::safe_io::ResourceLock::acquire(lock)
        .map_err(|error| crate::safe_io::RefCasError::from(error).into())
}

fn cleanup_merged_fork_worktree(
    _repo: &Repository,
    project_dir: &Path,
    name: &str,
) -> Result<ForkCleanup, RootsError> {
    lifecycle::cleanup(project_dir, name)
}

fn remove_worktree_bounded(
    path: &Path,
    guard: crate::safe_io::ResourceLock,
) -> Result<crate::safe_io::ResourceLock, RootsError> {
    #[cfg(test)]
    if TEST_CLEANUP_FORCE_ERR.with(std::cell::Cell::get) {
        return Err(RootsError::Merge("injected cleanup failure".into()));
    }
    #[cfg(test)]
    let extra_sleep_ms = TEST_CLEANUP_SLEEP_MS.with(std::cell::Cell::get);
    #[cfg(not(test))]
    let extra_sleep_ms = 0u64;

    if extra_sleep_ms == 0 && !path.exists() {
        return Ok(guard);
    }
    let path = path.to_path_buf();
    #[cfg(test)]
    let observer = TEST_CLEANUP_WORKER_PAUSE.with(|slot| slot.borrow_mut().take());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        #[cfg(test)]
        if let Some(observer) = observer {
            observer(&path);
        }
        if extra_sleep_ms > 0 {
            std::thread::sleep(Duration::from_millis(extra_sleep_ms));
        }
        let result = if path.exists() {
            std::fs::remove_dir_all(&path)
        } else {
            Ok(())
        };
        // A timeout drops the receiver, not ownership of a still-running
        // remover. On success the caller retains the guard through pruning
        // and conditional unregister; on timeout the worker releases it last.
        let _ = tx.send((result, guard));
    });
    match rx.recv_timeout(merge_cleanup_budget()) {
        Ok((Ok(()), guard)) => Ok(guard),
        Ok((Err(err), _guard)) => Err(err.into()),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(RootsError::Merge(format!(
            "cleanup timed out after {}ms",
            merge_cleanup_budget().as_millis()
        ))),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(RootsError::Merge(
            "cleanup worker exited without a result".into(),
        )),
    }
}

#[cfg(test)]
thread_local! {
    static TEST_BEFORE_CLEANUP_PATH_LOCK: std::cell::RefCell<Option<PublicationObserver>> = const { std::cell::RefCell::new(None) };
    static TEST_CLEANUP_WORKER_PAUSE: std::cell::RefCell<Option<CleanupObserver>> = const { std::cell::RefCell::new(None) };
    static TEST_CLEANUP_BUDGET_MS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static TEST_CLEANUP_SLEEP_MS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static TEST_CLEANUP_FORCE_ERR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Abort a checkout after this many file updates (0 = never). Consumed
    /// on firing so rollback checkouts run clean.
    static TEST_CHECKOUT_ABORT_AFTER_UPDATES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Write every blob of `tree` into `dir` as raw bytes — no filters, no
/// stat-cache shortcuts, no baseline semantics. Root trees never contain
/// symlinks (`build_tree` skips them), so every entry is a regular file.
/// Existing files are rewritten in place, preserving their permissions.
fn rewrite_workdir_byte_exact(
    repo: &Repository,
    tree_commit: git2::Oid,
    dir: &Path,
) -> Result<(), RootsError> {
    let tree = repo.find_commit(tree_commit)?.tree()?;
    let mut entries: Vec<(String, git2::Oid)> = Vec::new();
    tree.walk(git2::TreeWalkMode::PreOrder, |root, entry| {
        if entry.kind() == Some(git2::ObjectType::Blob) {
            let rel = format!("{}{}", root, entry.name().unwrap_or(""));
            entries.push((rel, entry.id()));
        }
        git2::TreeWalkResult::Ok
    })?;
    for (rel, oid) in entries {
        let blob = repo.find_blob(oid)?;
        let path = dir.join(&rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let needs_write = std::fs::read(&path)
            .map(|bytes| bytes != blob.content())
            .unwrap_or(true);
        if needs_write {
            std::fs::write(&path, blob.content())?;
        }
    }
    Ok(())
}

/// Checkout a root tree into the trunk working directory without rewriting
/// the user's Git index. User-index paths absent from both the target tree
/// and the current root tree (staged user work the merge/revert has no
/// authority over) are staged on disk (not in RAM) and restored after both
/// forward and rollback checkouts.
fn checkout_root_tree(
    repo: &Repository,
    project_dir: &Path,
    tree: git2::Oid,
    expected_before: Option<git2::Oid>,
) -> Result<(), RootsError> {
    checkout_root_tree_retaining_main(repo, project_dir, tree, expected_before, &[])
}

pub(crate) fn checkout_root_tree_retaining_main(
    repo: &Repository,
    project_dir: &Path,
    tree: git2::Oid,
    expected_before: Option<git2::Oid>,
    keep_main: &[RetainedMainPath],
) -> Result<(), RootsError> {
    checkout_tree_delta(repo, project_dir, tree, expected_before, keep_main, false)
}

fn checkout_tree_delta(
    repo: &Repository,
    project_dir: &Path,
    tree: git2::Oid,
    expected_before: Option<git2::Oid>,
    keep_main: &[RetainedMainPath],
    merge: bool,
) -> Result<(), RootsError> {
    let before = repo.find_tree(match expected_before {
        Some(tree) => tree,
        None => build_tree(repo, project_dir)?.tree,
    })?;
    let target = repo.find_tree(tree)?;
    let delta = repo.diff_tree_to_tree(Some(&before), Some(&target), None)?;
    let changed: Vec<PathBuf> = delta
        .deltas()
        .filter_map(|delta| {
            delta
                .new_file()
                .path()
                .or_else(|| delta.old_file().path())
                .filter(|path| {
                    !keep_main
                        .iter()
                        .any(|selection| *path == Path::new(&selection.path))
                })
                .map(Path::to_path_buf)
        })
        .collect();
    if changed.is_empty() {
        return Ok(());
    }
    // Git's index is independent of the root store. A staged addition
    // removed or edited on disk is invisible to a diff of the two trees.
    if expected_before.is_some() {
        let index = repo.index()?;
        for path in &changed {
            if path.starts_with(".stateroot") || before.get_path(path).is_ok() {
                continue;
            }
            if let Some(staged) = index.get_path(path, 0) {
                if let Ok(incoming) = target.get_path(path) {
                    if staged.id != incoming.id() || staged.mode != incoming.filemode() as u32 {
                        return Err(RootsError::Merge(format!("staged addition at {} overlaps incoming work; preserve it before applying",path.display())));
                    }
                }
            }
        }
    }
    let staged = stage_tracked_excluded(repo, project_dir, &target)?;
    let object = repo.find_object(tree, Some(git2::ObjectType::Tree))?;
    let conflicts = std::cell::RefCell::new(Vec::new());
    let mut builder = git2::build::CheckoutBuilder::new();
    // Test hook: abort the checkout mid-write after N file updates. The hook
    // is consumed on firing so the rollback checkout always runs clean.
    #[cfg(test)]
    let abort_after = std::cell::Cell::new(TEST_CHECKOUT_ABORT_AFTER_UPDATES.with(|c| c.get()));
    #[cfg(not(test))]
    let abort_after = std::cell::Cell::new(0u64);
    let abort_armed = abort_after.get() > 0;
    // Filters disabled: roots are a content-addressed byte store —
    // build_tree hashes raw disk bytes, so materialization must write
    // raw blob bytes too. A smudge filter (core.autocrlf on Windows)
    // would make every restored file differ from its blob and fail the
    // verification below — and silently corrupt byte-exact restoration
    // for real users.
    //
    // `force()` clears the low strategy bits, including RECREATE_MISSING.
    // Re-enable it afterwards: libgit2 still conflicts on index entries
    // whose workdir file is gone unless that bit is set.
    builder
        .force()
        .recreate_missing(true)
        .overwrite_ignored(true)
        .disable_filters(true)
        // Roots are plumbing state. Materializing one must never
        // rewrite the user's Git index or stage StateRoot files.
        .update_index(false)
        // Root trees include `.stateroot/` files that are typically
        // gitignored; refusing to overwrite them turns those writes
        // into checkout conflicts. Tracked excluded files are restored
        // from the staging dir.
        .remove_ignored(false)
        .remove_untracked(false)
        .notify_on(
            git2::CheckoutNotificationType::CONFLICT | git2::CheckoutNotificationType::UPDATED,
        )
        .notify(|kind, path, _baseline, _target, _workdir| {
            #[cfg(test)]
            if kind == git2::CheckoutNotificationType::UPDATED
                && path.is_some_and(|path| path.starts_with(".stateroot/learnings"))
            {
                if let Some(observer) =
                    TEST_BEFORE_STORE_OVERWRITE.with(|slot| slot.borrow_mut().take())
                {
                    observer(project_dir);
                }
            }
            if kind == git2::CheckoutNotificationType::CONFLICT {
                if let Some(path) = path {
                    conflicts
                        .borrow_mut()
                        .push(path.to_string_lossy().replace('\\', "/"));
                }
            }
            if abort_armed && kind == git2::CheckoutNotificationType::UPDATED {
                let remaining = abort_after.get();
                if remaining > 0 {
                    abort_after.set(remaining - 1);
                    if remaining == 1 {
                        #[cfg(test)]
                        TEST_CHECKOUT_ABORT_AFTER_UPDATES.with(|c| c.set(0));
                        return false;
                    }
                }
            }
            true
        });
    builder.disable_pathspec_match(true);
    for path in &changed {
        builder.path(path);
    }
    let result = repo.checkout_tree(&object, Some(&mut builder));
    let mut paths = conflicts.borrow().clone();
    drop(builder);
    if let Err(err) = result {
        let _ = restore_tracked_excluded(project_dir, &staged);
        paths.sort();
        paths.dedup();
        if err.code() == git2::ErrorCode::Conflict && !paths.is_empty() {
            return Err(RootsError::Merge(format!(
                "checkout conflict while materializing merge — refusing: {}",
                paths.join(", ")
            )));
        }
        return Err(err.into());
    }
    // The plumbing root is not HEAD/the user's index. libgit2 cannot infer
    // deletions for root-only paths absent from that unrelated baseline.
    let mut deleted = Vec::new();
    let ignore = crate::sync_engine::ignore::IgnoreRules::load(project_dir);
    before.walk(git2::TreeWalkMode::PreOrder, |dir, entry| {
        let relative = format!("{dir}{}", entry.name().unwrap_or_default());
        if entry.kind() == Some(git2::ObjectType::Blob)
            && !keep_main.iter().any(|selection| selection.path == relative)
            && !relative.starts_with(".stateroot/local/")
            && (relative.starts_with(".stateroot/") || !ignore.is_ignored(&relative, false))
            && target.get_path(Path::new(&relative)).is_err()
        {
            deleted.push(relative);
        }
        git2::TreeWalkResult::Ok
    })?;
    for relative in deleted {
        let path = project_dir.join(relative);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                restore_tracked_excluded(project_dir, &staged)?;
                return Err(error.into());
            }
        }
    }
    restore_tracked_excluded(project_dir, &staged)?;
    let mut mismatch = None;
    target.walk(git2::TreeWalkMode::PreOrder, |dir, entry| {
        if entry.kind() == Some(git2::ObjectType::Blob) {
            let relative = format!("{dir}{}", entry.name().unwrap_or_default());
            // In a merge the caller verifies every product byte separately.
            // This pass verifies the delta it actually wrote, plus immutable
            // store files. Restore still verifies its complete target.
            if relative.starts_with(".stateroot/local/")
                || keep_main.iter().any(|selection| selection.path == relative)
                || (merge
                    && (concurrent_record(&relative) || !relative.starts_with(".stateroot/"))
                    && before
                        .get_path(Path::new(&relative))
                        .is_ok_and(|e| e.id() == entry.id() && e.filemode() == entry.filemode()))
            {
                return git2::TreeWalkResult::Ok;
            }
            if repo.find_blob(entry.id()).ok().is_none_or(|blob| {
                std::fs::read(project_dir.join(&relative))
                    .ok()
                    .is_none_or(|bytes| bytes != blob.content())
            }) {
                mismatch = Some(relative);
            }
        }
        git2::TreeWalkResult::Ok
    })?;
    if let Some(path) = mismatch {
        return Err(RootsError::Merge(format!(
            "materialization mismatch at {path}"
        )));
    }
    Ok(())
}

struct StagedExcluded {
    _dir: tempfile::TempDir,
    entries: Vec<StagedExcludedEntry>,
}

enum StagedExcludedEntry {
    File {
        relative: PathBuf,
        staged: PathBuf,
        permissions: std::fs::Permissions,
    },
    Link {
        relative: PathBuf,
        target: PathBuf,
    },
}

/// User-index paths the root checkout must preserve on disk: entries that
/// are in the user's Git index but absent from BOTH the target tree and the
/// current root tree. Absent-from-target means the force checkout would
/// delete (or never write) them; absent-from-current-root means they are
/// user-private work a merge/revert has no authority over. Root-tracked
/// paths (in the current root tree) are never staged: the target tree is
/// their truth, including deletions. Ignore status no longer matters —
/// ignored tracked files were always covered, but a plain staged file was
/// silently deleted from the workdir before this rule.
fn tracked_excluded_disk_paths(
    repo: &Repository,
    project_dir: &Path,
    target_tree: Option<&git2::Tree>,
) -> Result<Vec<PathBuf>, RootsError> {
    let current_root_tree = repo
        .refname_to_id(&lineage_refname_checked(project_dir)?)
        .and_then(|oid| repo.find_commit(oid))
        .and_then(|commit| commit.tree())
        .ok();
    let index = repo.index()?;
    let mut paths = Vec::new();
    for i in 0..index.len() {
        let Some(entry) = index.get(i) else {
            continue;
        };
        let rel = String::from_utf8_lossy(&entry.path).replace('\\', "/");
        if rel.is_empty() {
            continue;
        }
        if let Some(tree) = target_tree {
            if tree.get_path(Path::new(&rel)).is_ok() {
                continue;
            }
        }
        if let Some(tree) = &current_root_tree {
            if tree.get_path(Path::new(&rel)).is_ok() {
                continue;
            }
        }
        let disk = project_dir.join(Path::new(&rel));
        let Ok(meta) = disk.symlink_metadata() else {
            continue;
        };
        if meta.file_type().is_file() || meta.file_type().is_symlink() {
            paths.push(PathBuf::from(&rel));
        }
    }
    Ok(paths)
}

fn stage_tracked_excluded(
    repo: &Repository,
    project_dir: &Path,
    target_tree: &git2::Tree,
) -> Result<StagedExcluded, RootsError> {
    let staging = tempfile::tempdir()?;
    let mut entries = Vec::new();
    for relative in tracked_excluded_disk_paths(repo, project_dir, Some(target_tree))? {
        let src = project_dir.join(&relative);
        let meta = src.symlink_metadata()?;
        if meta.file_type().is_symlink() {
            entries.push(StagedExcludedEntry::Link {
                relative,
                target: std::fs::read_link(&src)?,
            });
            continue;
        }
        let staged = staging.path().join(format!("{:06}", entries.len()));
        std::fs::copy(&src, &staged)?;
        entries.push(StagedExcludedEntry::File {
            relative,
            staged,
            permissions: meta.permissions(),
        });
    }
    Ok(StagedExcluded {
        _dir: staging,
        entries,
    })
}

fn restore_tracked_excluded(project_dir: &Path, staged: &StagedExcluded) -> Result<(), RootsError> {
    for entry in &staged.entries {
        match entry {
            StagedExcludedEntry::File {
                relative,
                staged,
                permissions,
            } => {
                let dest = project_dir.join(relative);
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                if !dest.exists() {
                    std::fs::copy(staged, &dest)?;
                    std::fs::set_permissions(&dest, permissions.clone())?;
                }
            }
            StagedExcludedEntry::Link { relative, target } => {
                let dest = project_dir.join(relative);
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                if dest.symlink_metadata().is_err() {
                    restore_symlink(&dest, target)?;
                }
            }
        }
    }
    Ok(())
}

fn restore_symlink(path: &Path, target: &Path) -> Result<(), RootsError> {
    match path.symlink_metadata() {
        Ok(meta) if meta.file_type().is_dir() && !meta.file_type().is_symlink() => {
            std::fs::remove_dir_all(path)?;
        }
        Ok(_) => {
            std::fs::remove_file(path)?;
        }
        Err(_) => {}
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, path)?;
    }
    #[cfg(windows)]
    {
        if target.is_dir() {
            std::os::windows::fs::symlink_dir(target, path)?;
        } else {
            std::os::windows::fs::symlink_file(target, path)?;
        }
    }
    Ok(())
}

fn resolve_explicit_trunk_conflicts(
    index: &mut git2::Index,
    unresolved_paths: &mut BTreeSet<String>,
) -> Result<(), RootsError> {
    let requested: Vec<String> = unresolved_paths.iter().cloned().collect();
    for requested in requested {
        let path = Path::new(&requested);
        let conflict = match index.conflict_get(path) {
            Ok(conflict) => conflict,
            // A conflict can arise only after an earlier fork was folded.
            // Leave this requested path pending for a later fold.
            Err(_) => continue,
        };
        let Some(mut entry) = conflict.our else {
            return Err(RootsError::Merge(format!(
                "cannot keep trunk version of `{requested}`: trunk deleted that path"
            )));
        };
        index.conflict_remove(path)?;
        entry.flags &= !0x3000;
        index.add(&entry)?;
        unresolved_paths.remove(&requested);
    }
    Ok(())
}

/// `.stateroot/wiki/pages/_inbox.md` — deterministic distill floor.
const WIKI_INBOX_PATH: &str = ".stateroot/wiki/pages/_inbox.md";
/// `.stateroot/wiki/log.md` — date-grouped update log, newest first.
const WIKI_LOG_PATH: &str = ".stateroot/wiki/log.md";
/// `.stateroot/spool/current.json` — small current observation projection.
const SPOOL_CURRENT_PATH: &str = ".stateroot/spool/current.json";
/// `.stateroot/ingest-gov.json` — wiki ingest compiler skip cache.
const INGEST_GOV_PATH: &str = ".stateroot/ingest-gov.json";

// These files belong to the receiving installation, even on first checkout.
// Preserve absence too, so another device's queued operations cannot run here.
fn device_runtime_path(path: &str) -> bool {
    matches!(
        path.strip_prefix(".stateroot/"),
        Some(
            local_store::FIRST_RUN_PATH
                | local_store::OUTBOX_PATH
                | local_store::OUTBOX_DRAINING_PATH
                | crate::memory_federation::FEDERATION_PATH
                | "tools/mcp.projections.json"
        )
    )
}

pub(crate) fn receiver_owned_path(path: &str, controls: bool) -> bool {
    device_runtime_path(path)
        || crate::todo_federation::current_binding_path(path)
        || matches!(
            path,
            INGEST_GOV_PATH | SPOOL_CURRENT_PATH | ".stateroot/synthesis-gov.json"
        )
        || (controls
            && (matches!(
                path,
                ".stateroot/project/state.json" | ".stateroot/handoffs/current.json"
            ) || path.starts_with(".stateroot/delegations/")))
}

fn immutable_evidence_path(path: &str) -> bool {
    path.starts_with(".stateroot/spool/acknowledgements/")
        || path.starts_with(".stateroot/plans/verification/")
        || path.starts_with(".stateroot/plan-bindings/history/")
}

const SPOOL_SEGMENTS_PREFIX: &str = ".stateroot/spool/segments/";

fn capture_frontier_stem(path: &str) -> Option<&str> {
    let stem = path
        .strip_prefix(SPOOL_SEGMENTS_PREFIX)?
        .strip_suffix(".frontier.json")?;
    (stem.contains("__") && !stem.contains(['/', '\\'])).then_some(stem)
}

fn reconcile_capture_frontier(
    repo: &Repository,
    index: &mut git2::Index,
    sources: &[git2::Index; 3],
    path: &Path,
    stem: &str,
) -> Result<(), RootsError> {
    let file = format!("{stem}.jsonl");
    let segment_path = format!("{SPOOL_SEGMENTS_PREFIX}{file}");
    let segment_path = Path::new(&segment_path);
    let Some(segment) = index.get_path(segment_path, 0) else {
        return Ok(());
    };
    let frontier = index.get_path(path, 0);
    let conflict = index.conflict_get(path).is_ok();
    if !conflict
        && sources.iter().any(|source| {
            source.get_path(segment_path, 0).map(|entry| entry.id) == Some(segment.id)
                && source.get_path(path, 0).map(|entry| entry.id)
                    == frontier.as_ref().map(|entry| entry.id)
        })
    {
        return Ok(());
    }
    // Prefer the receiver's exact representation if it describes this segment.
    let entries = [&sources[1], &sources[2], &sources[0]]
        .into_iter()
        .filter_map(|source| source.get_path(path, 0))
        .collect::<Vec<_>>();
    let blobs = entries
        .iter()
        .map(|entry| repo.find_blob(entry.id))
        .collect::<Result<Vec<_>, _>>()?;
    let versions = blobs.iter().map(|blob| blob.content()).collect::<Vec<_>>();
    let segment = repo.find_blob(segment.id)?;
    if let (Some(bytes), Some(mut entry)) = (
        crate::observations::merge_frontier(&file, segment.content(), &versions)?,
        entries.into_iter().next(),
    ) {
        if conflict {
            index.conflict_remove(path)?;
        }
        entry.id = repo.blob(&bytes)?;
        entry.flags &= !0x3000;
        index.add(&entry)?;
    }
    Ok(())
}

fn reconcile_segment(
    repo: &Repository,
    index: &mut git2::Index,
    sources: &[git2::Index; 3],
    path: &Path,
) -> Result<(), RootsError> {
    let file = path.file_name().unwrap().to_str().unwrap();
    let entries = sources.each_ref().map(|s| s.get_path(path, 0));
    let [base, Some(mut left), Some(right)] = entries else {
        return Ok(());
    };
    if left.id != right.id
        && base
            .as_ref()
            .is_none_or(|old| old.id != left.id && old.id != right.id)
    {
        let ancestor = base
            .as_ref()
            .map(|entry| repo.find_blob(entry.id))
            .transpose()?;
        let ours = repo.find_blob(left.id)?;
        let theirs = repo.find_blob(right.id)?;
        if let Some(merged) = crate::observations::merge_segment(
            file,
            ancestor.as_ref().map_or(&[], |b| b.content()),
            ours.content(),
            theirs.content(),
        ) {
            if index.conflict_get(path).is_ok() {
                index.conflict_remove(path)?;
            }
            left.id = repo.blob(&merged)?;
            index.add(&left)?;
        } else {
            // libgit2 can line-merge two rewrites of an immutable journal.
            // Preserve the original stages for explicit reconciliation.
            if index.get_path(path, 0).is_some() {
                index.remove_path(path)?;
            }
            if index.conflict_get(path).is_err() {
                for (stage, entry) in [base, Some(left), Some(right)].into_iter().enumerate() {
                    if let Some(mut entry) = entry {
                        entry.flags = (entry.flags & !0x3000) | (((stage + 1) as u16) << 12);
                        index.add(&entry)?;
                    }
                }
            }
            return Ok(());
        }
    }
    let seal_path = path.with_extension("sealed.json");
    if index.get_path(&seal_path, 0).is_none() && index.conflict_get(&seal_path).is_err() {
        return Ok(());
    }
    let Some(segment) = index.get_path(path, 0) else {
        return Ok(());
    };
    let segment = repo.find_blob(segment.id)?;
    let mut matching = None;
    for src in [&sources[1], &sources[2], &sources[0]] {
        if let Some(entry) = src.get_path(&seal_path, 0) {
            let bytes = repo.find_blob(entry.id)?;
            match crate::observations::seal_matches(file, segment.content(), bytes.content()) {
                Some(true) => {
                    matching.get_or_insert(entry);
                }
                Some(false) => {}
                None => return Ok(()),
            }
        }
    }
    if index.conflict_get(&seal_path).is_ok() {
        index.conflict_remove(&seal_path)?;
    }
    if let Some(entry) = matching {
        index.add(&entry)?;
    } else if index.get_path(&seal_path, 0).is_some() {
        index.remove_path(&seal_path)?;
    }
    Ok(())
}

// Validate both append streams even when Git would silently line-merge
// independent rewrites of the same immutable journal.
fn reconcile_episodic(
    repo: &Repository,
    index: &mut git2::Index,
    sources: &[git2::Index; 3],
) -> Result<(), RootsError> {
    let path = Path::new(".stateroot/memories/episodic.jsonl");
    let [base, our, their] = sources.each_ref().map(|src| src.get_path(path, 0));
    let key = |e: &git2::IndexEntry| (e.id, e.mode);
    let original = base.as_ref().map(key);
    let left = our.as_ref().map(key);
    let right = their.as_ref().map(key);
    if left == original || right == original || left == right {
        return Ok(());
    }
    let (Some(mut entry), Some(incoming)) = (our, their) else {
        return Err(RootsError::Merge(
            "episodic journal deleted during concurrent append; reconcile explicitly".into(),
        ));
    };
    if entry.mode != 0o100644
        || incoming.mode != entry.mode
        || base.as_ref().is_some_and(|e| e.mode != entry.mode)
    {
        return Err(RootsError::Merge("invalid episodic journal mode".into()));
    }
    let baseline = base.map(|e| repo.find_blob(e.id)).transpose()?;
    let baseline = baseline.as_ref().map_or(&[][..], |b| b.content());
    let mut merged = baseline.to_vec();
    for blob in [entry.id, incoming.id] {
        let blob = repo.find_blob(blob)?;
        let suffix =
            local_store::validated_episodic_suffix(baseline, blob.content()).map_err(|why| {
                RootsError::Merge(format!("episodic journal {why}; reconcile explicitly"))
            })?;
        merged.extend_from_slice(suffix);
    }
    entry.id = repo.blob(&merged)?;
    if index.conflict_get(path).is_ok() {
        index.conflict_remove(path)?;
    }
    index.add(&entry)?;
    Ok(())
}

/// Retention and execution ownership are independent. Preserve exact binding
/// versions as domain history, keep receiver routing/cursors (including
/// absence), and never three-way-edit an immutable evidence identity.
fn apply_receiver_records(
    repo: &Repository,
    index: &mut git2::Index,
    base: &git2::Tree,
    receiver: &git2::Tree,
    incoming: &git2::Tree,
    controls: bool,
) -> Result<(), RootsError> {
    let mut sources = [
        git2::Index::new()?,
        git2::Index::new()?,
        git2::Index::new()?,
    ];
    for (source, tree) in sources.iter_mut().zip([base, receiver, incoming]) {
        source.read_tree(tree)?;
    }
    // Resolve append-only segments before their frontiers, including
    reconcile_episodic(repo, index, &sources)?;
    // collisions introduced by the final live-tree rebase.
    if controls {
        for entry in sources[1].iter() {
            let Ok(path) = std::str::from_utf8(&entry.path) else {
                continue;
            };
            if path.starts_with(SPOOL_SEGMENTS_PREFIX)
                && path.ends_with(".jsonl")
                && concurrent_record(path)
            {
                reconcile_segment(repo, index, &sources, Path::new(path))?;
            }
        }
    }
    let paths: BTreeSet<String> = sources
        .iter()
        .flat_map(|source| source.iter())
        .filter_map(|entry| String::from_utf8(entry.path).ok())
        .filter(|path| {
            receiver_owned_path(path, controls)
                || immutable_evidence_path(path)
                || IgnoreRules::none().is_ignored(path, false)
                || (controls && capture_frontier_stem(path).is_some())
        })
        .collect();
    for path in paths {
        if IgnoreRules::none().is_ignored(&path, false) {
            if index.conflict_get(Path::new(&path)).is_ok() {
                index.conflict_remove(Path::new(&path))?;
            }
            if index.get_path(Path::new(&path), 0).is_some() {
                index.remove_path(Path::new(&path))?;
            }
            continue;
        }
        if let Some(stem) = capture_frontier_stem(&path) {
            reconcile_capture_frontier(repo, index, &sources, Path::new(&path), stem)?;
            continue;
        }
        if crate::todo_federation::current_binding_path(&path) {
            for source in &sources {
                if let Some(mut entry) = source.get_path(Path::new(&path), 0) {
                    let blob = repo.find_blob(entry.id)?;
                    entry.path =
                        crate::todo_federation::binding_history_path(blob.content()).into_bytes();
                    entry.flags = 0;
                    index.add(&entry)?;
                }
            }
        }
        let entries = sources
            .each_ref()
            .map(|source| source.get_path(Path::new(&path), 0));
        if immutable_evidence_path(&path) {
            let ids: BTreeSet<_> = entries.iter().flatten().map(|entry| entry.id).collect();
            if ids.len() > 1 {
                if index.get_path(Path::new(&path), 0).is_some() {
                    index.remove_path(Path::new(&path))?;
                }
                if index.conflict_get(Path::new(&path)).is_ok() {
                    index.conflict_remove(Path::new(&path))?;
                }
                for (stage, entry) in entries.into_iter().enumerate() {
                    if let Some(mut entry) = entry {
                        entry.flags = (entry.flags & !0x3000) | (((stage + 1) as u16) << 12);
                        index.add(&entry)?;
                    }
                }
                continue;
            }
        }
        if index.conflict_get(Path::new(&path)).is_ok() {
            index.conflict_remove(Path::new(&path))?;
        }
        let selected = if receiver_owned_path(&path, controls) {
            entries.into_iter().nth(1).flatten()
        } else {
            entries.into_iter().flatten().next()
        };
        if let Some(mut entry) = selected {
            entry.flags &= !0x3000;
            index.add(&entry)?;
        } else if index.get_path(Path::new(&path), 0).is_some() {
            index.remove_path(Path::new(&path))?;
        }
    }
    Ok(())
}

fn fork_records_differ_only_in_cleanup(
    repo: &Repository,
    ours: git2::Oid,
    theirs: git2::Oid,
) -> Result<bool, git2::Error> {
    let normalize = |id| -> Result<Option<Value>, git2::Error> {
        let blob = repo.find_blob(id)?;
        let Ok(Value::Object(mut record)) = serde_json::from_slice(blob.content()) else {
            return Ok(None);
        };
        if record.get("schema_version").and_then(Value::as_str) != Some("stateroot.fork.local.v1") {
            return Ok(None);
        }
        let marker = record.remove("cleanup_pending");
        let last_attempt = record
            .get_mut("lifecycle")
            .and_then(Value::as_object_mut)
            .and_then(|lifecycle| lifecycle.remove("last_attempt"));
        if !marker.as_ref().is_none_or(Value::is_string)
            || !last_attempt.as_ref().is_none_or(Value::is_string)
        {
            return Ok(None);
        }
        Ok(Some(Value::Object(record)))
    };
    let ours = normalize(ours)?;
    Ok(ours.is_some() && ours == normalize(theirs)?)
}

/// Resolve the coordination records which necessarily diverge while a fork
/// is being executed. They are control-plane state, not competing work: the
/// trunk owns its current handoff, a plan sidecar is a monotonic lifecycle
/// record whose most recently updated version wins, and StateRoot's own
/// generated records fold by the exact shapes their native writers produce.
/// Everything else remains a normal, fail-closed three-way merge.
///
/// Two mutable operational caches additionally keep the trunk version
/// (deterministic, never a generic main-wins):
///
/// - `spool/current.json` is the small current observation projection —
///   documented in `observations.rs` as "rebuildable from segments; never
///   the source of truth". A fork's captured events survive in its
///   identity-addressed `spool/segments/*.jsonl` and the append-only legacy
///   `spool/observations.jsonl`; `publish_merge` already re-pins the live
///   trunk projection at materialization, so keeping the trunk entry here
///   only removes a noise conflict.
/// - `ingest-gov.json` is the wiki ingest compiler's skip cache
///   (`last_input_sha256`/`last_run_at`), declared machine-local in
///   `local_store::COLLAB_LOCAL_PATHS`. A merged tree whose compile inputs
///   differ from the cached hash simply re-runs the next compile, so the
///   trunk cursor is preserved and self-heals.
fn resolve_control_plane_conflicts(
    repo: &git2::Repository,
    index: &mut git2::Index,
) -> Result<(), RootsError> {
    let paths: Vec<PathBuf> = index
        .conflicts()?
        .filter_map(|conflict| {
            let conflict = conflict.ok()?;
            conflict
                .their
                .as_ref()
                .or(conflict.our.as_ref())
                .or(conflict.ancestor.as_ref())
                .and_then(|entry| String::from_utf8(entry.path.clone()).ok())
                .map(PathBuf::from)
        })
        .collect();

    for path in paths {
        let path_text = path.to_string_lossy();
        let conflict = index.conflict_get(&path)?;
        let selected = if path_text == crate::fidelity::MANIFEST_PATH
            && [
                conflict.ancestor.as_ref(),
                conflict.our.as_ref(),
                conflict.their.as_ref(),
            ]
            .into_iter()
            .flatten()
            .all(|entry| crate::fidelity::generated_declaration(repo, entry.id))
        {
            conflict.our
        } else if path.parent() == Some(Path::new(".stateroot/forks"))
            && path.extension().is_some_and(|e| e == "json")
        {
            let (Some(left), Some(right)) = (&conflict.our, &conflict.their) else {
                continue;
            };
            if left.mode != 0o100644
                || right.mode != left.mode
                || !fork_records_differ_only_in_cleanup(repo, left.id, right.id)?
            {
                continue;
            }
            conflict.our
        } else if path_text == ".stateroot/handoffs/current.json" {
            // A fork's current handoff describes work inside that fork. It
            // must never displace the trunk's continuity packet on merge.
            conflict.our
        } else if path_text.starts_with(".stateroot/plans/") && path_text.ends_with(".json") {
            match newest_plan_entry(repo, conflict.our, conflict.their)? {
                Some(entry) => Some(entry),
                None => continue,
            }
        } else if path_text == ".stateroot/wiki/index.md" {
            let Some(entry) = merge_wiki_index(repo, conflict)? else {
                continue;
            };
            Some(entry)
        } else if path_text == WIKI_INBOX_PATH || path_text == WIKI_LOG_PATH {
            // StateRoot's own generated records merge by content, but only
            // when both sides changed the shared base in exactly the shape
            // the record's native writer produces. Anything unrecognized
            // stays a conflict (fail closed).
            match merge_native_record(repo, conflict, path_text == WIKI_INBOX_PATH)? {
                Some(entry) => Some(entry),
                None => continue,
            }
        } else if path_text == SPOOL_CURRENT_PATH || path_text == INGEST_GOV_PATH {
            // Mutable operational projections/caches (see the function
            // docs): the trunk version is preserved; immutable captures,
            // segments, receipts and history files are never touched here.
            conflict.our
        } else {
            continue;
        };

        index.conflict_remove(&path)?;
        if let Some(mut entry) = selected {
            // Conflict entries carry a non-zero stage. Adding a normal index
            // entry after removing the conflict produces the resolved stage.
            entry.flags &= !0x3000;
            index.add(&entry)?;
        }
    }
    Ok(())
}

fn merge_wiki_index(
    repo: &Repository,
    conflict: git2::IndexConflict,
) -> Result<Option<git2::IndexEntry>, RootsError> {
    let (Some(mut ours), Some(theirs)) = (conflict.our, conflict.their) else {
        return Ok(None);
    };
    let base = match conflict.ancestor {
        Some(ref ancestor) => conflict_blob_text(repo, ancestor),
        None => Some(String::new()),
    };
    let (Some(base), Some(a), Some(b)) = (
        base,
        conflict_blob_text(repo, &ours),
        conflict_blob_text(repo, &theirs),
    ) else {
        return Ok(None);
    };
    let Some(text) = crate::wiki::merge_index(&base, &a, &b) else {
        return Ok(None);
    };
    ours.id = repo.blob(text.as_bytes())?;
    ours.flags &= !0x3000;
    Ok(Some(ours))
}

fn conflict_blob_text(repo: &git2::Repository, entry: &git2::IndexEntry) -> Option<String> {
    let blob = repo.find_blob(entry.id).ok()?;
    String::from_utf8(blob.content().to_vec()).ok()
}

/// Merge one of StateRoot's own generated text records when — and only
/// when — both sides changed the shared base in exactly the shape the
/// record's native writer produces (`_inbox.md` bullet appends, `log.md`
/// date-grouped prepends). Returns the merged index entry, or None to leave
/// the conflict untouched (fail closed: authored pages, rewritten history
/// and unrecognized shapes never auto-merge).
fn merge_native_record(
    repo: &git2::Repository,
    conflict: git2::IndexConflict,
    inbox: bool,
) -> Result<Option<git2::IndexEntry>, RootsError> {
    let git2::IndexConflict {
        ancestor,
        our,
        their,
    } = conflict;
    let (Some(ancestor), Some(our), Some(their)) = (ancestor, our, their) else {
        return Ok(None);
    };
    let (Some(base), Some(ours), Some(theirs)) = (
        conflict_blob_text(repo, &ancestor),
        conflict_blob_text(repo, &our),
        conflict_blob_text(repo, &their),
    ) else {
        return Ok(None);
    };
    let merged = if inbox {
        merge_native_inbox(&base, &ours, &theirs)
    } else {
        merge_native_log(&base, &ours, &theirs)
    };
    let Some(merged) = merged else {
        return Ok(None);
    };
    let mut entry = our;
    entry.id = repo.blob(merged.as_bytes())?;
    Ok(Some(entry))
}

/// Fold two native inbox evolutions of one shared base: the base once, then
/// the trunk (ours) bullets, then the fork (theirs) bullets — the bytes the
/// writer itself would produce applying both sides' appends in that order,
/// including its normalized-uniqueness contract.
fn merge_native_inbox(base: &str, ours: &str, theirs: &str) -> Option<String> {
    // `ours` is validated and becomes the merged prefix verbatim.
    native_inbox_appended(base, ours)?;
    let theirs_added = native_inbox_appended(base, theirs)?;
    let mut seen: BTreeSet<String> = ours
        .lines()
        .filter_map(|line| line.strip_prefix("- "))
        .map(normalize_inbox_bullet)
        .collect();
    let mut merged = ours.to_string();
    for bullet in theirs_added {
        if seen.insert(normalize_inbox_bullet(&bullet)) {
            merged.push_str("- ");
            merged.push_str(&bullet);
            merged.push('\n');
        }
    }
    Some(merged)
}

/// The prepend-only evolution of a native log, when `text` is exactly the
/// shared `base` groups with entries prepended inside existing groups and/or
/// wholly new date groups inserted — the shape `wiki::append_log` writes.
/// Returns per-base-group prepended lines (aligned with `base`) and the new
/// groups, or None when a base group vanished, moved, or was edited.
fn native_log_evolution(
    base: &[NativeLogBlock],
    text: &str,
) -> Option<(Vec<Vec<String>>, Vec<NativeLogBlock>)> {
    let blocks = parse_native_log(text)?;
    // The native writer keeps existing groups in order, newest date first.
    if !base.windows(2).all(|pair| pair[0].date >= pair[1].date) {
        return None;
    }
    let mut prepended: Vec<Vec<String>> = Vec::with_capacity(base.len());
    let mut new_blocks = Vec::new();
    let mut next = 0;
    for block in blocks {
        if next < base.len() && block.date == base[next].date {
            // Prepend-only inside an existing group: the base lines stay a
            // suffix; nothing rewritten, reordered or deleted.
            if !block.lines.ends_with(base[next].lines.as_slice()) {
                return None;
            }
            let added = block.lines.len() - base[next].lines.len();
            prepended.push(block.lines[..added].to_vec());
            next += 1;
        } else {
            new_blocks.push(block);
        }
    }
    if next != base.len() {
        return None;
    }
    Some((prepended, new_blocks))
}

/// Fold two native log evolutions of one shared base into the union record:
/// shared groups keep base history with trunk (ours) prepends above fork
/// (theirs) prepends; wholly new date groups from both sides interleave
/// newest-first. Identical messages added by both sides are two recorded
/// events and both lines stay.
fn merge_native_log(base: &str, ours: &str, theirs: &str) -> Option<String> {
    let base_blocks = parse_native_log(base)?;
    let (ours_prepended, ours_new) = native_log_evolution(&base_blocks, ours)?;
    let (theirs_prepended, theirs_new) = native_log_evolution(&base_blocks, theirs)?;
    let mut blocks: Vec<NativeLogBlock> = base_blocks
        .iter()
        .enumerate()
        .map(|(i, block)| {
            let mut lines = ours_prepended[i].clone();
            lines.extend(theirs_prepended[i].iter().cloned());
            lines.extend(block.lines.iter().cloned());
            NativeLogBlock {
                date: block.date.clone(),
                lines,
            }
        })
        .collect();
    // Combine wholly new groups from both sides; a same-date pair is one
    // group (trunk entries above fork entries).
    let mut combined_new: Vec<NativeLogBlock> = Vec::new();
    for block in ours_new.into_iter().chain(theirs_new) {
        if let Some(existing) = combined_new.iter_mut().find(|b| b.date == block.date) {
            existing.lines.extend(block.lines);
        } else {
            combined_new.push(block);
        }
    }
    blocks.extend(combined_new);
    // Newest date first; stable, so shared base groups never reorder.
    blocks.sort_by(|a, b| b.date.cmp(&a.date));
    let mut out = format!("{}\n", crate::wiki::LOG_HEADER);
    for block in &blocks {
        out.push_str("\n## ");
        out.push_str(&block.date);
        out.push('\n');
        for line in &block.lines {
            out.push_str(line);
            out.push('\n');
        }
    }
    Some(out)
}

/// Execution edit provenance is not another execution decision. Identical
/// declarations from separate authors/times can merge; different constraints
/// must never be combined by JSON's incidental line layout.
fn plan_execution_declaration(value: &Value) -> Value {
    let mut declaration = value["execution"].clone();
    if let Some(object) = declaration.as_object_mut() {
        for field in ["revision", "edited_at", "edited_by"] {
            object.remove(field);
        }
    }
    declaration
}

fn preserve_plan_declaration_conflicts(
    repo: &Repository,
    index: &mut git2::Index,
    base: &git2::Tree,
    ours: &git2::Tree,
    theirs: &git2::Tree,
) -> Result<(), RootsError> {
    let mut sources = [
        git2::Index::new()?,
        git2::Index::new()?,
        git2::Index::new()?,
    ];
    for (source, tree) in sources.iter_mut().zip([base, ours, theirs]) {
        source.read_tree(tree)?;
    }
    let paths: BTreeSet<_> = sources
        .iter()
        .flat_map(|s| s.iter())
        .filter_map(|e| String::from_utf8(e.path).ok())
        .filter(|p| {
            p.strip_prefix(".stateroot/plans/")
                .is_some_and(|name| !name.contains('/') && name.ends_with(".json"))
        })
        .collect();
    for path in paths {
        let entries = sources.each_ref().map(|s| s.get_path(Path::new(&path), 0));
        let mut declarations = Vec::new();
        for entry in &entries {
            let value = entry
                .as_ref()
                .and_then(|e| repo.find_blob(e.id).ok())
                .and_then(|b| serde_json::from_slice::<Value>(b.content()).ok())
                .unwrap_or(Value::Null);
            declarations.push(plan_execution_declaration(&value));
        }
        if declarations[1] == declarations[0]
            || declarations[2] == declarations[0]
            || declarations[1] == declarations[2]
        {
            continue;
        }
        if index.conflict_get(Path::new(&path)).is_ok() {
            index.conflict_remove(Path::new(&path))?;
        }
        if index.get_path(Path::new(&path), 0).is_some() {
            index.remove_path(Path::new(&path))?;
        }
        for (stage, entry) in entries.into_iter().enumerate() {
            if let Some(mut entry) = entry {
                entry.flags = (entry.flags & !0x3000) | (((stage + 1) as u16) << 12);
                index.add(&entry)?;
            }
        }
    }
    Ok(())
}

fn newest_plan_entry(
    repo: &git2::Repository,
    ours: Option<git2::IndexEntry>,
    theirs: Option<git2::IndexEntry>,
) -> Result<Option<git2::IndexEntry>, RootsError> {
    let updated_at = |entry: &git2::IndexEntry| -> Result<Option<String>, RootsError> {
        let blob = repo.find_blob(entry.id)?;
        let value: Value = match serde_json::from_slice(blob.content()) {
            Ok(value) => value,
            Err(_) => return Ok(None),
        };
        Ok(value
            .get("updated_at")
            .and_then(Value::as_str)
            .filter(|timestamp| !timestamp.is_empty())
            .map(str::to_owned))
    };

    match (&ours, &theirs) {
        (Some(our), Some(their)) => {
            let our_value: Value = serde_json::from_slice(repo.find_blob(our.id)?.content())?;
            let their_value: Value = serde_json::from_slice(repo.find_blob(their.id)?.content())?;
            // Execution declarations carry dependency/assignment authority.
            // Timestamp or lifecycle precedence must not discard one fork's
            // constraints. Unchanged-side cases were already handled by the
            // three-way merge; divergent declarations require reconciliation.
            if plan_execution_declaration(&our_value) != plan_execution_declaration(&their_value)
                || ((our_value["schema_version"] == crate::plans::SCHEMA_PLAN_V2
                    || their_value["schema_version"] == crate::plans::SCHEMA_PLAN_V2)
                    && our_value["schema_version"] != their_value["schema_version"])
            {
                return Ok(None);
            }
            if their_value["status"] == "done" && their_value["completion_receipt"].is_object() {
                return Ok(theirs);
            }
            if our_value["status"] == "done" && our_value["completion_receipt"].is_object() {
                return Ok(ours);
            }
            if our_value["status"] == "active" && their_value["status"] == "approved" {
                return Ok(ours);
            }
            match (updated_at(our)?, updated_at(their)?) {
                // Equal timestamps deliberately retain the trunk record: this is
                // deterministic and never lets a fork replace trunk authority
                // without a causally later lifecycle transition.
                (Some(our_at), Some(their_at)) if their_at > our_at => Ok(theirs),
                (Some(_), Some(_)) => Ok(ours),
                _ => Ok(None),
            }
        }
        // Deletion is trunk authority; a fork-only plan record is preserved.
        (None, Some(_)) => Ok(theirs),
        (Some(_), None) | (None, None) => Ok(ours),
    }
}

/// Blob count + total bytes of a tree (metadata-only walk).
fn tree_stats(repo: &Repository, tree_oid: git2::Oid) -> (i64, u64) {
    let mut files: i64 = 0;
    let mut bytes: u64 = 0;
    let mut sizes = std::collections::HashMap::new();
    if let (Ok(tree), Ok(odb)) = (repo.find_tree(tree_oid), repo.odb()) {
        let _ = tree.walk(git2::TreeWalkMode::PreOrder, |directory, entry| {
            if entry.kind() == Some(git2::ObjectType::Blob) {
                if !format!("{directory}{}", entry.name().unwrap_or_default())
                    .starts_with(".stateroot/")
                {
                    files += 1;
                }
                bytes += *sizes.entry(entry.id()).or_insert_with(|| {
                    odb.read_header(entry.id())
                        .map_or(0, |(size, _)| size as u64)
                });
            }
            git2::TreeWalkResult::Ok
        });
    }
    (files, bytes)
}

/// Load a transition by id (prefix match allowed).
pub fn get_transition(project_dir: &Path, id_prefix: &str) -> Result<Transition, RootsError> {
    let dir = local_store::root(project_dir).join(TRANSITIONS_DIR);
    let entries: Vec<String> = std::fs::read_dir(&dir)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    e.file_name()
                        .to_str()
                        .and_then(|n| n.strip_suffix(".json").map(str::to_string))
                })
                .collect()
        })
        .unwrap_or_default();
    let matches: Vec<&String> = entries
        .iter()
        .filter(|id| id.starts_with(id_prefix))
        .collect();
    match matches.len() {
        0 => {
            let root = get_root(project_dir, id_prefix)?;
            for entry in entries {
                if let Ok(bytes) = std::fs::read(dir.join(format!("{entry}.json"))) {
                    if let Ok(transition) = serde_json::from_slice::<Transition>(&bytes) {
                        if transition.to_root == root.id {
                            if !transition.schema_version.is_empty()
                                && transition.schema_version != TRANSITION_SCHEMA
                            {
                                return Err(RootsError::NotFound("unsupported transition schema; retained root content remains inspectable".into()));
                            }
                            return Ok(transition);
                        }
                    }
                }
            }
            Ok(Transition {
                from_root: root.parents.first().cloned().unwrap_or_default(),
                to_root: root.id,
                kind: "unknown".into(),
                evidence: json!({"unavailable":"transition metadata unavailable; roots independently resolved from retained objects"}),
                ..Default::default()
            })
        }
        1 => {
            let text = std::fs::read_to_string(dir.join(format!("{}.json", matches[0])))?;
            let transition: Transition = serde_json::from_str(&text)?;
            if !transition.schema_version.is_empty()
                && transition.schema_version != TRANSITION_SCHEMA
            {
                return Err(RootsError::NotFound(
                    "unsupported transition schema; retained root content remains inspectable"
                        .into(),
                ));
            }
            Ok(transition)
        }
        _ => Err(RootsError::NotFound(format!(
            "ambiguous transition prefix '{id_prefix}'"
        ))),
    }
}

/// `receipt <transition>`: markdown from the transition + the git delta
/// (verified tier = `git diff from to`).
pub fn receipt_projection(project_dir: &Path, id_prefix: &str) -> Result<Value, RootsError> {
    let transition = get_transition(project_dir, id_prefix)?;
    let destination = get_root(project_dir, &transition.to_root)?;
    let repo = ensure_repo(project_dir)?;
    let target = git2::Oid::from_str(&destination.id)?;
    let refs = lineage_refs(&repo)?;
    let published = repo
        .references()?
        .flatten()
        .filter(|reference| {
            reference
                .name()
                .is_some_and(|name| name == refs.latest || name.starts_with(&refs.forks))
        })
        .filter_map(|reference| reference.target())
        .any(|tip| tip == target || repo.graph_descendant_of(tip, target).unwrap_or(false));
    let delta = if transition.from_root.is_empty() {
        json!({"files":[],"state":[],"genesis":true})
    } else {
        diff_roots(
            project_dir,
            &transition.from_root,
            &transition.to_root,
            false,
            0,
            0,
        )?
    };
    let claim = |name: &str| {
        let body = transition
            .evidence
            .get(name)
            .cloned()
            .unwrap_or(Value::Null);
        let provenance = body
            .get("provenance")
            .and_then(Value::as_str)
            .filter(|label| {
                matches!(
                    *label,
                    "native_observation" | "author_statement" | "synthesized_interpretation"
                )
            })
            .unwrap_or("unknown");
        json!({"provenance":provenance,"body":body,"available":!body.is_null()})
    };
    let activity = &transition.evidence["activity"];
    let native = activity["session_id"].as_str().and_then(|id| {
        crate::harness_install::home_dir().ok().and_then(|home| {
            crate::handoff_continuity::verified_session(
                &home,
                project_dir,
                &transition.harness,
                id,
                None,
            )
        })
    });
    let source = json!({
        "session_id":activity["session_id"],
        "event_id":activity["capture_watermark"]["watermark"]["last_capture_id"],
        "native_status":if native.is_some() { "available on this host" } else { "unavailable; exact native history is not pinned" },
        "native_locator":native.as_ref().map(|session| &session.source_path),
        "native_integrity": native.as_ref().map(|session| {
            let current=crate::snap_context::transcript_fingerprint(Path::new(&session.source_path));
            let recorded=&activity["source_fingerprint"];
            let status=if current["status"] != "complete" {current["status"].as_str().unwrap_or("unknown")}
                else if recorded["status"] != "complete" {"unknown; no complete captured digest"}
                else if current["digest"]==recorded["digest"] {"matches complete captured transcript digest"}
                else {"current native bytes changed since boundary; open-current is not historical reproduction"};
            json!({"status":status,"current_fingerprint":current})
        }),
        "scope":"read-only machine-local locator; not part of pinned shared reproducibility manifest"
    });
    Ok(
        json!({"schema_version":"stateroot.receipt.v1", "transition":transition,
        "parents":destination.parents,"coverage":destination.coverage,"metadata_status":destination.metadata_status,
        "publication_status":if published { "reachable in published lineage" } else { "retained only; publication in latest/fork lineage not confirmed" },
        "git":{"provenance":"verified_git_objects","delta":delta},
        "activity":claim("activity"),"context":claim("context"),"source":source,
        "correctness":"Git verifies content changes, not correctness or use of supplied context"}),
    )
}

pub fn render_receipt(project_dir: &Path, id_prefix: &str) -> Result<String, RootsError> {
    let model = receipt_projection(project_dir, id_prefix)?;
    let transition: Transition = serde_json::from_value(model["transition"].clone())?;
    let mut out = String::new();
    out.push_str(&format!("# Transition receipt — {}\n\n", transition.id));
    out.push_str(&format!("kind: {}\n", transition.kind));
    out.push_str(&format!(
        "roots: {} -> {}\n",
        short(&transition.from_root),
        short(&transition.to_root)
    ));
    out.push_str(&format!(
        "full roots: {} -> {}\n",
        transition.from_root, transition.to_root
    ));
    out.push_str(&format!("harness: {}\n", transition.harness));
    if !transition.objective.is_empty() {
        out.push_str(&format!("objective: {}\n", transition.objective));
    }
    out.push_str(&format!("created_at: {}\n", transition.created_at));
    out.push_str(&format!(
        "metadata: {}\n",
        model["metadata_status"].as_str().unwrap_or("unknown")
    ));
    out.push_str(&format!(
        "publication: {}\n",
        model["publication_status"].as_str().unwrap_or("unknown")
    ));
    if model["activity"]["available"] == false {
        out.push_str("\n## Activity (unknown)\nNo captured activity metadata; this is not evidence of no activity.\n");
    }
    if model["context"]["available"] == false {
        out.push_str("\n## Context available (unknown)\nNo captured context metadata; delivery and use are unknown.\n");
    }
    if let Some(revert_to) = transition
        .evidence
        .get("revert_to")
        .and_then(|v| v.as_str())
    {
        out.push_str(&format!("revert_to: {}\n", revert_to));
    }
    if let Some(retained) = transition.evidence["retained"].as_str() {
        out.push_str(&format!("retained scope: {retained}\n"));
    }
    if let Some(reason) = transition.evidence.get("reason").and_then(|v| v.as_str()) {
        if !reason.is_empty() {
            out.push_str(&format!("reason: {reason}\n"));
        }
    }
    if let Some(seq) = transition
        .evidence
        .get("handoff_seq")
        .and_then(Value::as_u64)
    {
        out.push_str(&format!("handoff_seq: {seq}\n"));
    }

    if let Some(context) = transition.evidence.get("context") {
        out.push_str(&format!(
            "\n## Context available ({})\nAvailability is not delivery or use.\n",
            model["context"]["provenance"].as_str().unwrap_or("unknown")
        ));
        let learning_ids = context
            .get("learning_ids")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let skill_slugs = context
            .get("skill_slugs")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if learning_ids.is_empty() && skill_slugs.is_empty() {
            out.push_str("_none recorded_\n");
        } else {
            if !learning_ids.is_empty() {
                out.push_str(&format!("learnings: {}\n", learning_ids.len()));
                for id in learning_ids.iter().take(20) {
                    out.push_str(&format!("  - {}\n", id.as_str().unwrap_or("?")));
                }
            }
            if !skill_slugs.is_empty() {
                out.push_str(&format!("skills: {}\n", skill_slugs.len()));
                for slug in skill_slugs.iter().take(20) {
                    out.push_str(&format!("  - {}\n", slug.as_str().unwrap_or("?")));
                }
            }
        }
    }

    if let Some(activity) = transition.evidence.get("activity") {
        out.push_str(&format!(
            "\n## Activity ({})\nExecution observations are not proof of correctness.\n",
            model["activity"]["provenance"]
                .as_str()
                .unwrap_or("unknown")
        ));
        if let Some(reference) = activity.get("transcript_ref").and_then(Value::as_str) {
            out.push_str(&format!("transcript_ref: {reference}\n"));
        }
        if let Some(outcome) = activity.get("outcome").and_then(Value::as_str) {
            out.push_str(&format!("outcome: {outcome}\n"));
        }
        if let Some(count) = activity.get("tool_events").and_then(Value::as_u64) {
            out.push_str(&format!("tool_events: {count}\n"));
        }
        if let Some(files) = activity.get("files_touched").and_then(Value::as_array) {
            if !files.is_empty() {
                out.push_str(&format!("files_touched: {}\n", files.len()));
            }
        }
        if let Some(failures) = activity.get("failed_approaches").and_then(Value::as_array) {
            if !failures.is_empty() {
                out.push_str(&format!("failed_approaches: {}\n", failures.len()));
            }
        }
    }

    out.push_str(&format!(
        "\ncoverage: {}\n",
        model["coverage"].as_str().unwrap_or("unknown")
    ));

    if !transition.from_root.is_empty() {
        let delta = &model["git"]["delta"];
        out.push_str("\n## Verified (git diff)\n");
        for section in ["files", "state"] {
            let items = delta[section].as_array().cloned().unwrap_or_default();
            if items.is_empty() {
                continue;
            }
            let title = if section == "files" {
                "files"
            } else {
                "state (.stateroot/)"
            };
            out.push_str(&format!("\n### {title} ({})\n", items.len()));
            for item in items.iter().take(40) {
                let status = item.get("status").and_then(|v| v.as_str()).unwrap_or("?");
                let path = item.get("path").and_then(|v| v.as_str()).unwrap_or("?");
                out.push_str(&format!("  {status} {path}\n"));
            }
            if items.len() > 40 {
                out.push_str(&format!("  … {} more\n", items.len() - 40));
            }
        }
    } else {
        out.push_str("\n## Verified (git diff)\n\n_(genesis root — no predecessor)_\n");
    }
    Ok(out)
}

fn transition_into_root(project_dir: &Path, root_hash: &str) -> Option<Transition> {
    let dir = local_store::root(project_dir).join(TRANSITIONS_DIR);
    let entries = std::fs::read_dir(&dir).ok()?;
    let mut matches = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(transition) = serde_json::from_str::<Transition>(&text) else {
            continue;
        };
        if transition.to_root == root_hash || transition.to_root.starts_with(root_hash) {
            matches.push(transition);
        }
    }
    matches
        .into_iter()
        .max_by(|left, right| left.created_at.cmp(&right.created_at))
}

/// Markdown lineage block for resume/handoff digests (verified facts only).
pub fn compose_digest_section(project_dir: &Path) -> String {
    let Ok(Some(latest)) = latest_root(project_dir) else {
        return String::new();
    };
    let mut out = String::from("## Work State Lineage\n\n");
    out.push_str(&format!("Current root: `{}`\n", short(&latest)));

    if let Ok(manifest) = get_root(project_dir, &latest) {
        if !manifest.created_by_harness.is_empty() {
            let reason = if manifest.created_reason.is_empty() {
                "snap".to_string()
            } else {
                manifest.created_reason.clone()
            };
            out.push_str(&format!(
                "Last actor: {} ({reason})\n",
                manifest.created_by_harness
            ));
        }
        if !manifest.coverage.is_empty() && manifest.coverage != "unknown" {
            out.push_str(&format!("Coverage: {}\n", manifest.coverage));
        }
    }

    if let Some(transition) = transition_into_root(project_dir, &latest) {
        if !transition.from_root.is_empty() {
            out.push_str(&format!(
                "Prior transition: `{}` → `{}` ({}) by {}\n",
                short(&transition.from_root),
                short(&transition.to_root),
                transition.kind,
                transition.harness
            ));
        }
        if let Some(count) = transition
            .evidence
            .get("verified")
            .and_then(|v| v.get("files_changed"))
            .and_then(|v| v.as_u64())
        {
            out.push_str(&format!("Verified tree delta at snap: {count} file(s)\n"));
        }
        if !transition.from_root.is_empty() {
            if let Ok(delta) = diff_roots(
                project_dir,
                &transition.from_root,
                &transition.to_root,
                false,
                0,
                0,
            ) {
                let files = delta["files"].as_array().cloned().unwrap_or_default();
                if !files.is_empty() {
                    out.push_str("Verified project-file changes since the prior root (review the source; older records stay historical, not false):\n");
                    const MAX_PATHS: usize = 12;
                    for item in files.iter().take(MAX_PATHS) {
                        let status = item.get("status").and_then(|v| v.as_str()).unwrap_or("?");
                        let path = item.get("path").and_then(|v| v.as_str()).unwrap_or("?");
                        out.push_str(&format!("  {status} {path}\n"));
                    }
                    if files.len() > MAX_PATHS {
                        out.push_str(&format!("  … {} more\n", files.len() - MAX_PATHS));
                    }
                    out.push_str(&format!(
                        "Exact bytes: `stateroot diff {} {} --content`\n",
                        short(&transition.from_root),
                        short(&transition.to_root)
                    ));
                }
            }
        }
    }

    out.push_str(
        "\nLineage is automatic: checkpoints and finished turns snap the working tree whenever project files actually changed (bookkeeping never does). `stateroot snap` remains for explicit milestones. Use `stateroot revert` for verified restoration and `stateroot fork` for divergent work. Handoff carries continuity — it does not replace lineage.\n\n",
    );
    out
}

/// Compare two roots for experiment semantics (markdown report).
pub fn compare_roots(project_dir: &Path, a: &str, b: &str) -> Result<String, RootsError> {
    let manifest_a = get_root(project_dir, a)?;
    let manifest_b = get_root(project_dir, b)?;
    let delta = diff_roots(project_dir, &manifest_a.id, &manifest_b.id, false, 0, 0)?;

    let mut out = String::new();
    out.push_str("# Root compare\n\n");
    out.push_str(&format!(
        "A: {} (harness: {}; coverage: {})\n",
        short(&manifest_a.id),
        manifest_a.created_by_harness,
        manifest_a.coverage
    ));
    out.push_str(&format!(
        "B: {} (harness: {}; coverage: {})\n",
        short(&manifest_b.id),
        manifest_b.created_by_harness,
        manifest_b.coverage
    ));

    for (label, manifest_id) in [("A", manifest_a.id.as_str()), ("B", manifest_b.id.as_str())] {
        if let Some(transition) = transition_into_root(project_dir, manifest_id) {
            out.push_str(&format!(
                "\n## Transition into {label} (observed)\n\nharness: {}\nobjective: {}\n",
                transition.harness,
                if transition.objective.is_empty() {
                    "_(empty)_"
                } else {
                    transition.objective.as_str()
                }
            ));
            if let Some(activity) = transition.evidence.get("activity") {
                if let Some(reference) = activity.get("transcript_ref").and_then(Value::as_str) {
                    out.push_str(&format!("transcript_ref: {reference}\n"));
                }
                if let Some(outcome) = activity.get("outcome").and_then(Value::as_str) {
                    out.push_str(&format!("outcome: {outcome}\n"));
                }
            }
            if let Some(context) = transition.evidence.get("context") {
                let learning_count = context
                    .get("learning_ids")
                    .and_then(Value::as_array)
                    .map(|items| items.len())
                    .unwrap_or(0);
                let skill_count = context
                    .get("skill_slugs")
                    .and_then(Value::as_array)
                    .map(|items| items.len())
                    .unwrap_or(0);
                if learning_count > 0 || skill_count > 0 {
                    out.push_str(&format!(
                        "context: {learning_count} learning(s), {skill_count} skill(s)\n"
                    ));
                }
            }
        }
    }

    out.push_str("\n## Verified diff (files)\n\n");
    let files = delta["files"].as_array().cloned().unwrap_or_default();
    if files.is_empty() {
        out.push_str("_no project file changes_\n");
    } else {
        for item in files.iter().take(40) {
            out.push_str(&format!(
                "  {} {}\n",
                item.get("status").and_then(Value::as_str).unwrap_or("?"),
                item.get("path").and_then(Value::as_str).unwrap_or("?")
            ));
        }
        if files.len() > 40 {
            out.push_str(&format!("  … {} more\n", files.len() - 40));
        }
    }

    out.push_str("\n## Verified diff (state / .stateroot)\n\n");
    let state = delta["state"].as_array().cloned().unwrap_or_default();
    if state.is_empty() {
        out.push_str("_no state changes_\n");
    } else {
        for item in state.iter().take(40) {
            let path = item.get("path").and_then(Value::as_str).unwrap_or("?");
            out.push_str(&format!(
                "  {} {}\n",
                item.get("status").and_then(Value::as_str).unwrap_or("?"),
                path
            ));
        }
        if state.len() > 40 {
            out.push_str(&format!("  … {} more\n", state.len() - 40));
        }
    }

    Ok(out)
}

fn short(hash: &str) -> String {
    if hash.is_empty() {
        return "∅".into();
    }
    hash.chars().take(12).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_capture_exclusion_keeps_full_raw_local_and_other_observations_shared() {
        let (_tmp, dir) = project();
        write(&dir, ".staterootignore", "private/\n");
        write(&dir, ".staterootcaptureignore", "private/\n");
        write(
            &dir,
            "private/ignored.txt",
            "read-private-canary shell-private-canary",
        );
        write(&dir, "visible.txt", "public-canary");

        for (tool, canary, local_only) in [
            ("Read", "read-private-canary", true),
            ("Bash", "shell-private-canary", false),
            ("Read", "public-canary", false),
        ] {
            let payload = if tool == "Bash" {
                json!({"tool_name": tool, "tool_input": {"command": "cat private/ignored.txt"}, "tool_response": {"content": canary}})
            } else {
                let file = if local_only {
                    "private/ignored.txt"
                } else {
                    "visible.txt"
                };
                json!({"tool_name": tool, "tool_input": {"path": dir.join(file)}, "tool_response": {"content": canary}})
            };
            crate::observations::capture(
                &dir,
                crate::observations::CaptureRequest {
                    ts: "2026-10-15T00:00:00Z".into(),
                    event: "post_tool_use".into(),
                    harness: "cursor".into(),
                    session_id: Some("privacy-fixture".into()),
                    session_identity: "native".into(),
                    event_identity: None,
                    text: format!("{tool}: {canary}"),
                    kind_hint: None,
                    tool: Some(tool.into()),
                    excerpt: None,
                    source: if local_only {
                        None
                    } else {
                        Some(payload.clone())
                    },
                    local_payload: if local_only { Some(payload) } else { None },
                    source_status: if local_only {
                        "local_excluded"
                    } else {
                        "complete"
                    }
                    .into(),
                    meta: None,
                },
            )
            .unwrap();
        }

        let (root, _) = create_root(&dir, "cursor", "privacy fixture", None).unwrap();
        let repo = ensure_repo(&dir).unwrap();
        let tree = repo
            .find_commit(root.id.parse().unwrap())
            .unwrap()
            .tree()
            .unwrap();
        assert!(tree.get_path(Path::new("private/ignored.txt")).is_err());
        assert!(tree.get_path(Path::new("visible.txt")).is_ok());
        let segment = std::fs::read_dir(crate::observations::segments_dir(&dir))
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
            .unwrap();
        let relative = segment.strip_prefix(&dir).unwrap();
        let entry = tree.get_path(relative).unwrap();
        let blob = repo.find_blob(entry.id()).unwrap();
        let retained = std::str::from_utf8(blob.content()).unwrap();
        assert!(
            !retained.contains("read-private-canary"),
            "explicitly excluded file-tool content entered the shared root"
        );
        assert!(retained.contains("shell-private-canary"));
        assert!(retained.contains("public-canary"));
        assert!(retained.contains("local_excluded"));
        let local = std::fs::read_dir(dir.join(".stateroot/local/captured-tool-output"))
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| path.extension().is_some_and(|ext| ext == "json"))
            .unwrap();
        assert!(std::fs::read_to_string(&local)
            .unwrap()
            .contains("read-private-canary"));
        assert!(tree.get_path(local.strip_prefix(&dir).unwrap()).is_err());
    }

    #[test]
    fn verification_fingerprint_reads_bytes_even_when_stat_cache_matches() {
        let (_tmp, dir) = project();
        write(&dir, "code.txt", "before");
        std::fs::write(dir.join("demo.bin"), vec![b'x'; 9 * 1024 * 1024]).unwrap();
        let path = dir.join("code.txt");
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        let old_time = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000);
        file.set_times(std::fs::FileTimes::new().set_modified(old_time))
            .unwrap();
        let first = current_product_tree(&dir).unwrap();
        assert!(product_tree_matches(&dir, &first).unwrap());
        write(&dir, "code.txt", "after!");
        file.set_times(std::fs::FileTimes::new().set_modified(old_time))
            .unwrap();
        assert_ne!(current_product_tree(&dir).unwrap(), first);
        assert!(!product_tree_matches(&dir, &first).unwrap());
    }

    #[test]
    fn verification_fingerprint_skips_store_and_preserves_snapshot_cache() {
        let (_tmp, dir) = project();
        write(&dir, "code.txt", "source");
        write(
            &dir,
            ".stateroot/large/history.jsonl",
            &"retained history\n".repeat(100_000),
        );
        let repo = ensure_repo(&dir).unwrap();
        build_tree(&repo, &dir).unwrap();
        let cache = std::fs::read(blob_index_path(&dir)).unwrap();
        let measured =
            build_tree_with_budget(&repo, &dir, None, TreeScope::ProductVerification).unwrap();
        assert_eq!(
            measured.index_misses, 1,
            "only eligible source bytes were read"
        );
        let first = current_product_tree(&dir).unwrap();
        assert_eq!(std::fs::read(blob_index_path(&dir)).unwrap(), cache);
        write(
            &dir,
            ".stateroot/large/history.jsonl",
            "changed retained history",
        );
        assert_eq!(current_product_tree(&dir).unwrap(), first);
        assert_eq!(std::fs::read(blob_index_path(&dir)).unwrap(), cache);
    }

    #[test]
    fn future_root_inspection_is_unknown_and_downgrade_mutation_preserves_later_work() {
        let (_tmp, dir) = project();
        write(&dir, "code.txt", "old work");
        let (old, _) = create_root(&dir, "codex", "old", None).unwrap();
        fork_root(&dir, &old.id, Some("existing-fork"), "codex").unwrap();
        write(&dir, "code.txt", "new later work");
        let (latest, _) = create_root(&dir, "codex", "later", None).unwrap();
        let path = local_store::root(&dir)
            .join(ROOTS_DIR)
            .join(format!("{}.json", old.id));
        let mut metadata = serde_json::to_value(&old).unwrap();
        metadata["schema_version"] = json!("stateroot.root.local.v99");
        let bytes = serde_json::to_vec(&metadata).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(
            get_root(&dir, &old.id).unwrap().metadata_status,
            "unsupported"
        );
        let repo = ensure_repo(&dir).unwrap();
        let before_index = std::fs::read(repo.path().join("index")).ok();
        assert!(repo.find_commit(old.id.parse().unwrap()).is_ok());
        assert!(revert_to_root(&dir, &old.id, "codex").is_err());
        assert!(fork_root(&dir, &old.id, Some("future-root"), "codex").is_err());
        let destination = dir.parent().unwrap().join("future-materialization");
        assert!(fork_materialize(&dir, "existing-fork", &destination, None).is_err());
        assert!(!destination.exists());
        assert!(repo
            .find_reference("refs/heads/stateroot-forktmp-existing-fork")
            .is_err());
        assert_eq!(latest_root(&dir).unwrap(), Some(latest.id.clone()));
        assert_eq!(
            std::fs::read(dir.join("code.txt")).unwrap(),
            b"new later work"
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(std::fs::read(repo.path().join("index")).ok(), before_index);
        metadata["schema_version"] = json!(ROOT_SCHEMA);
        metadata["id"] = json!("foreign-root");
        std::fs::write(&path, serde_json::to_vec(&metadata).unwrap()).unwrap();
        assert!(revert_to_root(&dir, &old.id, "codex").is_err());
        assert!(fork_root(&dir, &old.id, Some("mismatched-root"), "codex").is_err());
        std::fs::write(&path, b"corrupt metadata").unwrap();
        assert!(revert_to_root(&dir, &old.id, "codex").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"corrupt metadata");
        assert_eq!(latest_root(&dir).unwrap(), Some(latest.id));
        assert_eq!(std::fs::read(repo.path().join("index")).ok(), before_index);
        metadata["id"] = json!(old.id);
        metadata.as_object_mut().unwrap().remove("schema_version");
        std::fs::write(&path, serde_json::to_vec(&metadata).unwrap()).unwrap();
        assert_eq!(
            get_root(&dir, &old.id).unwrap().metadata_status,
            "legacy_unknown"
        );
        assert!(fork_root(&dir, &old.id, Some("legacy-root"), "codex").is_ok());
    }

    #[test]
    fn future_merge_attempt_cannot_continue_or_delete_its_original_records() {
        let (_tmp, dir) = project();
        write(&dir, "base.txt", "base");
        let (base, _) = create_root(&dir, "codex", "base", None).unwrap();
        let (_fork, _) = fork_with_change(&dir, &base.id, "schema-fork", "new.txt", "child");
        let attempt = prepare_merge_attempt(&dir, &["schema-fork".into()], "codex").unwrap();
        let path = merge_attempt_path(&dir, &attempt.id);
        let mut value = serde_json::to_value(attempt).unwrap();
        value["schema_version"] = json!("stateroot.merge-attempt.v99");
        let bytes = serde_json::to_vec(&value).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let id = value["id"].as_str().unwrap();
        assert!(continue_merge_attempt(&dir, id, &[]).is_err());
        assert!(abort_merge_attempt(&dir, id).is_err());
        assert_eq!(std::fs::read(path).unwrap(), bytes);
        assert_eq!(latest_root(&dir).unwrap(), Some(base.id));
    }

    #[test]
    fn staged_addition_with_missing_live_bytes_cannot_be_clobbered() {
        let (_temp, dir) = project();
        write(&dir, "base", "common");
        let (base, _) = create_root(&dir, "cli", "base", None).unwrap();
        let (_branch, tip) = fork_with_change(&dir, &base.id, "add", "next.rs", "other");
        write(&dir, "next.rs", "prepared");
        let repo = ensure_repo(&dir).unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("next.rs")).unwrap();
        index.write().unwrap();
        drop(index);
        let before = std::fs::read(repo.path().join("index")).unwrap();
        std::fs::remove_file(dir.join("next.rs")).unwrap();
        assert!(merge_forks(&dir, &["add".into()], "cli").is_err());
        assert!(!dir.join("next.rs").exists());
        assert_eq!(std::fs::read(repo.path().join("index")).unwrap(), before);
        assert_eq!(latest_root(&dir).unwrap().unwrap(), base.id);
        assert_eq!(
            repo.refname_to_id(&format!("{FORKS_REF_PREFIX}add"))
                .unwrap()
                .to_string(),
            tip
        );
    }

    #[test]
    fn guarded_restore_preserves_a_late_editor_save_and_blocks_lineage() {
        let _hooks = TestCleanupHooks;
        let (_temp, dir) = project();
        write(&dir, "draft", "old");
        let (old, _) = create_root(&dir, "cli", "old", None).unwrap();
        write(&dir, "draft", "next");
        let (next, _) = create_root(&dir, "cli", "next", None).unwrap();
        TEST_BEFORE_ROOT_PUBLICATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(|path| write(path, "draft", "late save")));
        });
        let error = revert_to_root_expected(&dir, &old.id, "cli", Some(&next.id)).unwrap_err();
        assert!(error.to_string().contains("late project write"), "{error}");
        assert_eq!(
            std::fs::read_to_string(dir.join("draft")).unwrap(),
            "late save"
        );
        assert_eq!(latest_root(&dir).unwrap().unwrap(), next.id);
    }

    #[test]
    fn expected_checkpoint_capture_preserves_work_and_rejects_stale_input() {
        let (_temp, dir) = project();
        write(&dir, "src/main.rs", "one\n");
        let (one, _) = create_root_expected(&dir, "cli", "one", None, None).unwrap();
        let repo = ensure_repo(&dir).unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("src/main.rs")).unwrap();
        index.write().unwrap();
        let staged = std::fs::read(repo.path().join("index")).unwrap();
        write(&dir, "src/main.rs", "two\n");
        let (two, _) = create_root_expected(&dir, "cli", "two", None, Some(&one.id)).unwrap();
        assert!(working_files_match_checkpoint(&dir, &two.id).unwrap());
        assert!(create_root_expected(&dir, "cli", "stale", None, Some(&one.id)).is_err());
        assert!(create_root_expected(&dir, "cli", "not genesis", None, None).is_err());
        assert!(revert_to_root_expected(&dir, &one.id, "cli", Some(&one.id)).is_err());
        write(&dir, "src/main.rs", "late save\n");
        assert!(!working_files_match_checkpoint(&dir, &two.id).unwrap());
        assert!(revert_to_root_expected(&dir, &one.id, "cli", Some(&two.id)).is_err());
        assert_eq!(
            std::fs::read_to_string(dir.join("src/main.rs")).unwrap(),
            "late save\n"
        );
        assert_eq!(latest_root(&dir).unwrap(), Some(two.id.clone()));
        write(&dir, "src/main.rs", "two\n");
        let (restored, _) = revert_to_root_expected(&dir, &one.id, "cli", Some(&two.id)).unwrap();
        assert_eq!(restored.parents, [two.id]);
        assert_eq!(std::fs::read(repo.path().join("index")).unwrap(), staged);
    }

    #[test]
    fn offline_parallel_forks_retain_both_histories_across_retry() {
        let (_tmp, dir) = project();
        write(&dir, "common", "base");
        let (base, _) = create_root(&dir, "cli", "base", None).unwrap();
        let (_a, left) = fork_with_change(&dir, &base.id, "offline-a", "a.txt", "left");
        let (_b, right) = fork_with_change(&dir, &base.id, "offline-b", "b.txt", "right");
        let old = prepare_merge_attempt(&dir, &["offline-b".into()], "cli").unwrap();
        let (first, _, _) = merge_forks(&dir, &["offline-a".into()], "cli").unwrap();
        assert!(continue_merge_attempt(&dir, &old.id, &[]).is_err());
        assert!(!dir.join("b.txt").exists());
        let retry = prepare_merge_attempt(&dir, &["offline-b".into()], "cli").unwrap();
        let (result, _, _) = continue_merge_attempt(&dir, &retry.id, &[]).unwrap();
        assert_eq!(result.parents, [first.id, right.clone()]);
        for ancestor in [&left, &right, &base.id] {
            assert!(lineage_contains(&dir, &result.id, ancestor).unwrap());
        }
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "left");
        assert_eq!(std::fs::read_to_string(dir.join("b.txt")).unwrap(), "right");
        assert!(!working_files_match_checkpoint(&dir, &base.id).unwrap());
        assert!(working_files_match_checkpoint(&dir, &result.id).unwrap());
    }

    #[test]
    fn offline_conflict_review_claim_is_checkout_wide_and_stale_safe() {
        let (_temp, dir) = project();
        write(&dir, "shared.rs", "original\n");
        let (base, _) = create_root(&dir, "cli", "base", None).unwrap();
        let (_a, _) = fork_with_change(&dir, &base.id, "first", "shared.rs", "private bytes a\n");
        let (_b, _) = fork_with_change(&dir, &base.id, "second", "shared.rs", "private bytes b\n");
        let (main, _) = create_root(&dir, "cli", "bookkeeping", None).unwrap();
        let prepared =
            prepare_merge_attempt(&dir, &["first".into(), "second".into()], "cli").unwrap();
        assert_eq!(prepared.state, "attention");
        let review = pending_merge_brief(&dir).unwrap();
        assert!(
            review.text.contains("shared.rs")
                && review.text.contains("first@")
                && review.text.contains("second@")
        );
        assert!(!review.text.contains("private bytes"));
        std::thread::scope(|scope| {
            let contender = scope.spawn(|| pending_merge_brief(&dir).is_none());
            assert!(contender.join().unwrap());
        });
        drop(review);
        let restart = pending_merge_brief(&dir).unwrap();
        restart.record().unwrap();
        drop(restart);
        assert!(pending_merge_brief(&dir).is_none());
        abort_merge_attempt(&dir, &prepared.id).unwrap();
        write(&dir, "shared.rs", "new trunk\n");
        let (next, _) = create_root(&dir, "cli", "changed", None).unwrap();
        let stale = prepare_merge_attempt(&dir, &["second".into()], "cli").unwrap();
        let hold = pending_merge_brief(&dir).unwrap();
        let repo = ensure_repo(&dir).unwrap();
        let fork_ref = format!("{FORKS_REF_PREFIX}second");
        repo.reference(&fork_ref, main.id.parse().unwrap(), true, "test")
            .unwrap();
        assert!(!hold.current());
        assert!(pending_merge_brief(&dir).is_none());
        drop(hold);
        repo.reference(&fork_ref, stale.forks[0].tip.parse().unwrap(), true, "test")
            .unwrap();
        let review = pending_merge_brief(&dir).unwrap();
        write(&dir, "new.txt", "live");
        create_root(&dir, "cli", "new tip", None).unwrap();
        assert!(!review.current());
        assert!(pending_merge_brief(&dir).is_none());
        assert_eq!(get_root(&dir, &next.id).unwrap().parents, [main.id]);
        assert_eq!(
            std::fs::read_to_string(dir.join("shared.rs")).unwrap(),
            "new trunk\n"
        );
    }

    #[test]
    fn local_records_merge_cleanup_and_validate_both_journal_appends() {
        let (_tmp, dir) = project();
        let file = ".stateroot/forks/notices.json";
        let journal = ".stateroot/memories/episodic.jsonl";
        let mut record = json!({"schema_version":"stateroot.fork.local.v1","name":"notices","root":"origin","lifecycle":{"phase":"active"}});
        write(&dir, "src/a", "base");
        write(&dir, file, &record.to_string());
        write(&dir, journal, "{\"start\":true}\n");
        let (base, _) = create_root(&dir, "cli", "base", None).unwrap();
        let (_fork, _) = fork_with_work(&dir, &base.id, "local-history", |path| {
            let mut incoming = record.clone();
            incoming["cleanup_pending"] = json!("later");
            incoming["lifecycle"]["last_attempt"] = json!("unavailable");
            write(path, file, &incoming.to_string());
            write(path, journal, "{\"start\":true}\n{\"side\":2}\n");
        });
        record["cleanup_pending"] = json!("active");
        write(&dir, file, &record.to_string());
        write(&dir, journal, "{\"start\":true}\n{\"side\":1}\n");
        create_root(&dir, "cli", "primary", None).unwrap();
        let attempt = prepare_merge_attempt(&dir, &["local-history".into()], "cli").unwrap();
        assert!(attempt.conflicts.is_empty(), "{:?}", attempt.conflicts);
        continue_merge_attempt(&dir, &attempt.id, &[]).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join(journal)).unwrap(),
            "{\"start\":true}\n{\"side\":1}\n{\"side\":2}\n"
        );
        let repo = ensure_repo(&dir).unwrap();
        let current = repo.blob(record.to_string().as_bytes()).unwrap();
        record["lifecycle"]["phase"] = json!("retired");
        let other = repo.blob(record.to_string().as_bytes()).unwrap();
        assert!(!fork_records_differ_only_in_cleanup(&repo, current, other).unwrap());
        assert!(local_store::validated_episodic_suffix(b"{}\n", b"{}\n{").is_err());
        assert!(local_store::validated_episodic_suffix(b"{}\n", b"[]\n").is_err());
    }

    #[test]
    fn local_merge_verification_is_bound_to_the_sealed_attempt() {
        let (_temp, dir) = project();
        local_store::init_skeleton(&dir, "local-sealed", "Offline", "owner").unwrap();
        write(&dir, "src/main.rs", "base\n");
        let (base, _) = create_root(&dir, "cli", "base", None).unwrap();
        let (_fork, tip) = fork_with_change(&dir, &base.id, "sealed", "feature", "work\n");
        let stage = || {
            let attempt = prepare_merge_attempt(&dir, &["sealed".into()], "cli").unwrap();
            stage_merge_attempt(&dir, &attempt.id, &[]).unwrap()
        };
        let first = stage();
        let other = stage();
        let candidate = PathBuf::from(first.worktree.as_ref().unwrap());
        let plan = crate::plans::record(
            &candidate,
            "Candidate test",
            "cli",
            None,
            "# Check changes\n",
        )
        .unwrap();
        let observe = |exit| {
            let observation =
                crate::verification::start(&candidate, &plan.id, "cli", &["fixture".into()])
                    .unwrap();
            crate::verification::finish(&candidate, observation, Some(exit), None, vec![])
                .unwrap()
                .id
        };
        let failed = observe(1);
        stage_merge_attempt(&dir, &first.id, &[]).unwrap();
        assert!(validate_merge_verification(&dir, &first.id, &[failed])
            .unwrap_err()
            .to_string()
            .contains("successful"));
        assert!(
            continue_merge_attempt_verified(&dir, &first.id, &[], &["v_unknown".into()]).is_err()
        );
        let ids = [observe(0)];
        // Copying even a successful pair of started/finished records into
        // an identical checkout must not change its original attempt binding.
        let wrong = PathBuf::from(other.worktree.as_ref().unwrap());
        let file = |root: &Path, phase: &str| {
            local_store::root(root).join(format!("plans/verification/{}.{phase}.json", ids[0]))
        };
        std::fs::create_dir_all(file(&wrong, "started").parent().unwrap()).unwrap();
        for phase in ["started", "finished"] {
            std::fs::copy(file(&candidate, phase), file(&wrong, phase)).unwrap();
        }
        stage_merge_attempt(&dir, &other.id, &[]).unwrap();
        let rejected = validate_merge_verification(&dir, &other.id, &ids).unwrap_err();
        assert!(
            rejected.to_string().contains("different attempt"),
            "{rejected}"
        );
        // Seal the gate records together with the tested source before publish.
        let first = stage_merge_attempt(&dir, &first.id, &[]).unwrap();
        validate_merge_verification(&dir, &first.id, &ids).unwrap();
        write(&candidate, "feature", "late edit\n");
        assert!(continue_merge_attempt_verified(&dir, &first.id, &[], &ids).is_err());
        assert_eq!(latest_root(&dir).unwrap(), Some(base.id.clone()));
        assert!(!dir.join("feature").exists());
        write(&candidate, "feature", "work\n");
        let (merged, transition, _) =
            continue_merge_attempt_verified(&dir, &first.id, &[], &ids).unwrap();
        assert_eq!(transition.evidence["verification_ids"], json!(ids));
        assert_eq!(merged.parents, [base.id, tip]);
    }

    fn project() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().expect("tmp");
        let dir = tmp.path().join("proj");
        std::fs::create_dir_all(dir.join(".stateroot")).expect("stateroot");
        (tmp, dir)
    }

    fn write(dir: &Path, rel: &str, content: &str) {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn retained_objects_resolve_without_checkout_sidecars() {
        let (_tmp, dir) = project();
        write(&dir, "a.txt", "A");
        let (a, _) = create_root(&dir, "cli", "A", None).unwrap();
        write(&dir, "a.txt", "B");
        let (b, _) = create_root(&dir, "cli", "B", None).unwrap();
        let (fork, c) = fork_with_change(&dir, &a.id, "historical", "a.txt", "C");
        let branch = fork.path().join("checkout");
        std::fs::remove_file(dir.join(format!(".stateroot/roots/{}.json", c))).ok();
        std::fs::remove_file(branch.join(format!(".stateroot/roots/{}.json", a.id))).ok();
        assert!(compare_roots(&dir, &b.id, &c).unwrap().contains("a.txt"));
        assert!(compare_roots(&branch, &a.id, &c).unwrap().contains("a.txt"));
        assert_eq!(get_root(&dir, &c).unwrap().coverage, "unknown");
        assert_eq!(get_root(&branch, &a.id).unwrap().parents, a.parents);
    }

    #[test]
    fn restore_materializes_historical_intelligence_preserves_index_and_private_files() {
        let (_tmp, dir) = project();
        write(&dir, ".gitignore", "private.txt\n");
        write(&dir, "private.txt", "private");
        write(&dir, "a.txt", "A");
        write(
            &dir,
            ".stateroot/memories/MEMORY.md",
            "historical intelligence",
        );
        let (a, _) = create_root(&dir, "cli", "A", None).unwrap();
        git_force_track(&dir, "private.txt");
        let repo = ensure_repo(&dir).unwrap();
        let original_index = std::fs::read(repo.path().join("index")).unwrap();
        write(&dir, "a.txt", "B");
        write(&dir, "new.txt", "new work");
        write(&dir, ".stateroot/memories/MEMORY.md", "new intelligence");
        let (b, _) = create_root(&dir, "cli", "B", None).unwrap();
        let (restored, transition) = revert_to_root(&dir, &a.id, "codex").unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "A");
        assert_eq!(
            std::fs::read_to_string(dir.join(".stateroot/memories/MEMORY.md")).unwrap(),
            "historical intelligence"
        );
        assert!(
            !dir.join("new.txt").exists(),
            "historical deletion materialized"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("private.txt")).unwrap(),
            "private"
        );
        assert_eq!(
            std::fs::read(repo.path().join("index")).unwrap(),
            original_index
        );
        assert_eq!(restored.parents, vec![b.id]);
        assert!(transition.evidence["retained"]
            .as_str()
            .unwrap()
            .contains("append-only"));
        assert!(get_root(&dir, &a.id).is_ok());
    }

    #[test]
    fn restore_interruption_rolls_back_actual_live_workspace_and_refs() {
        let (_tmp, dir) = project();
        let _hooks = TestCleanupHooks;
        write(&dir, "a.txt", "A");
        let (a, _) = create_root(&dir, "cli", "A", None).unwrap();
        write(&dir, "a.txt", "B");
        let (b, _) = create_root(&dir, "cli", "B", None).unwrap();
        write(&dir, "a.txt", "unpinned live bytes");
        TEST_CHECKOUT_ABORT_AFTER_UPDATES.with(|value| value.set(1));
        assert!(revert_to_root(&dir, &a.id, "cli").is_err());
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "unpinned live bytes"
        );
        assert_eq!(latest_root(&dir).unwrap(), Some(b.id));
    }

    #[test]
    fn prepared_merge_preserves_unpinned_learning_and_parent_control() {
        let (_tmp, dir) = project();
        let home = tempfile::tempdir().unwrap();
        write(&dir, "a.txt", "A");
        let (a, _) = create_root(&dir, "cli", "A", None).unwrap();
        let (_fork, child) = fork_with_change(&dir, &a.id, "child", "b.txt", "child work");
        let attempt = prepare_merge_attempt(&dir, &["child".into()], "coordinator").unwrap();
        let (learning, _, _) = crate::learnings::record_note(&dir, home.path(), "Prefer preserving live learning IDs across merges. Never discard unpinned intelligence.", "project", "test").unwrap();
        write(
            &dir,
            ".stateroot/project/state.json",
            "{\"objective\":\"parent still owns control\"}",
        );
        write(
            &dir,
            ".stateroot/memories/episodic.jsonl",
            "{\"note\":\"live checkpoint\"}\n",
        );
        let (merged, _, _) = continue_merge_attempt(&dir, &attempt.id, &[]).unwrap();
        assert!(crate::learnings::read_scope(&dir, home.path(), "project")
            .iter()
            .any(|item| item.id == learning));
        assert!(
            std::fs::read_to_string(dir.join(".stateroot/project/state.json"))
                .unwrap()
                .contains("parent still owns control")
        );
        assert!(
            std::fs::read_to_string(dir.join(".stateroot/memories/episodic.jsonl"))
                .unwrap()
                .contains("live checkpoint")
        );
        assert!(merged.parents.contains(&child));
        assert_eq!(
            std::fs::read_to_string(dir.join("b.txt")).unwrap(),
            "child work"
        );
    }

    #[test]
    fn receipt_never_verifies_author_claims() {
        let (_tmp, dir) = project();
        write(&dir, "a.txt", "A");
        let (_, first) = create_root(&dir, "cli", "A", None).unwrap();
        let mut transition = first;
        transition.evidence = json!({"activity":{"provenance":"author_statement","tests":"all green"},"verified":{"files_changed":999}});
        write_json(
            &local_store::root(&dir)
                .join(TRANSITIONS_DIR)
                .join(format!("{}.json", transition.id)),
            &transition,
        )
        .unwrap();
        let receipt = receipt_projection(&dir, &transition.id).unwrap();
        assert_eq!(receipt["activity"]["provenance"], "author_statement");
        assert_eq!(receipt["git"]["provenance"], "verified_git_objects");
        assert!(!render_receipt(&dir, &transition.id)
            .unwrap()
            .contains("verified.files_changed: 999"));
    }

    #[test]
    fn completed_child_receipt_does_not_demote_parent_coordinator() {
        let (_tmp, dir) = project();
        let parent = crate::plans::record(
            &dir,
            "coordinator",
            "codex",
            None,
            "# Coordinator\n\n- [ ] integration",
        )
        .unwrap();
        crate::plans::transition(&dir, &parent.id, crate::plans::PlanStatus::Approved).unwrap();
        crate::plans::transition(&dir, &parent.id, crate::plans::PlanStatus::Active).unwrap();
        write(&dir, "a.txt", "A");
        let (a, _) = create_root(&dir, "cli", "A", None).unwrap();
        let (fork, _) = fork_root(&dir, &a.id, Some("receipt-child"), "cli").unwrap();
        let temp = tempfile::tempdir().unwrap();
        let child_dir = temp.path().join("child");
        fork_materialize(&dir, &fork, &child_dir, None).unwrap();
        let child = crate::plans::record(
            &child_dir,
            "child work",
            "kimi",
            None,
            "# Child\n\n- [x] implementation",
        )
        .unwrap();
        crate::plans::transition(&child_dir, &child.id, crate::plans::PlanStatus::Approved)
            .unwrap();
        crate::plans::transition(&child_dir, &child.id, crate::plans::PlanStatus::Active).unwrap();
        crate::plans::complete(
            &child_dir,
            &child.id,
            "fixture implementation verified",
            "kimi",
            Some(a.id.clone()),
        )
        .unwrap();
        write(&child_dir, "b.txt", "child finished");
        let (tip, _) = create_root(&child_dir, "kimi", "finished", None).unwrap();
        let attempt = prepare_merge_attempt(&dir, &[fork], "codex").unwrap();
        continue_merge_attempt(&dir, &attempt.id, &[]).unwrap();
        assert_eq!(
            crate::plans::load(&dir, &parent.id).unwrap().0.status,
            "active"
        );
        let done = crate::plans::load(&dir, &child.id).unwrap().0;
        assert_eq!(done.status, "done");
        assert!(done.completion_receipt.is_some());
        assert!(get_root(&dir, &tip.id).is_ok());
        assert_eq!(
            std::fs::read_to_string(dir.join("b.txt")).unwrap(),
            "child finished"
        );
    }

    #[test]
    fn bad_sidecars_do_not_hide_retained_git_content() {
        let (_tmp, dir) = project();
        write(&dir, "a.txt", "A");
        let (a, _) = create_root(&dir, "cli", "A", None).unwrap();
        let path = local_store::root(&dir)
            .join(ROOTS_DIR)
            .join(format!("{}.json", a.id));
        std::fs::write(&path, "{broken").unwrap();
        assert_eq!(get_root(&dir, &a.id).unwrap().metadata_status, "corrupt");
        assert!(diff_roots(&dir, &a.id, &a.id, false, 0, 0).is_ok());
        let mut wrong = a.clone();
        wrong.id = "0".repeat(40);
        write_json(&path, &wrong).unwrap();
        assert_eq!(get_root(&dir, &a.id).unwrap().metadata_status, "mismatched");
        assert_eq!(get_root(&dir, &a.id).unwrap().coverage, "unknown");
    }

    #[test]
    fn restore_obeys_current_declared_privacy_and_keeps_unpublished_recovery_reachable() {
        let (_tmp, dir) = project();
        write(&dir, "a.txt", "A");
        write(&dir, "private.txt", "old eligible bytes");
        let (a, _) = create_root(&dir, "cli", "A", None).unwrap();
        write(&dir, "a.txt", "B");
        write(&dir, ".staterootignore", "private.txt\n");
        write(&dir, "private.txt", "current private bytes");
        let (b, _) = create_root(&dir, "cli", "B", None).unwrap();
        write(&dir, "a.txt", "unpublished work");
        write(&dir, "unpublished.txt", "unpublished addition");
        let (restored, receipt) = revert_to_root(&dir, &a.id, "cli").unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("private.txt")).unwrap(),
            "current private bytes"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join(".staterootignore")).unwrap(),
            "private.txt\n"
        );
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "A");
        assert!(!dir.join("unpublished.txt").exists());
        let repo = ensure_repo(&dir).unwrap();
        let recovery = receipt.evidence["recovery_root"].as_str().unwrap();
        assert_eq!(
            repo.refname_to_id(&format!("{ROOTS_REF_PREFIX}{recovery}"))
                .unwrap()
                .to_string(),
            recovery
        );
        let recovery_tree = repo
            .find_commit(recovery.parse().unwrap())
            .unwrap()
            .tree()
            .unwrap();
        assert_eq!(
            repo.find_blob(recovery_tree.get_path(Path::new("a.txt")).unwrap().id())
                .unwrap()
                .content(),
            b"unpublished work"
        );
        assert!(recovery_tree.get_path(Path::new("unpublished.txt")).is_ok());
        let restored_tree = repo
            .find_commit(restored.id.parse().unwrap())
            .unwrap()
            .tree()
            .unwrap();
        assert!(restored_tree.get_path(Path::new("private.txt")).is_err());
        assert_eq!(restored.parents, vec![b.id]);
    }

    #[test]
    fn restore_and_merge_publication_seam_excludes_competing_root_advance() {
        for merge in [false, true] {
            let (_tmp, dir) = project();
            let _hooks = TestCleanupHooks;
            write(&dir, "a.txt", "A");
            let (a, _) = create_root(&dir, "cli", "A", None).unwrap();
            write(&dir, "a.txt", "B");
            let (b, _) = create_root(&dir, "cli", "B", None).unwrap();
            let (_fork, _tip) = fork_with_change(&dir, &b.id, "child", "b.txt", "child work");
            let attempted = std::rc::Rc::new(std::cell::RefCell::new(None));
            let result = attempted.clone();
            let expected = b.id.clone();
            TEST_BEFORE_ROOT_PUBLICATION.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move |project| {
                    let contender = create_root(project, "other", "competing publication", None);
                    assert!(
                        contender.is_err(),
                        "materialization must hold the lineage guard"
                    );
                    assert_eq!(latest_root(project).unwrap(), Some(expected));
                    *result.borrow_mut() = Some(contender.unwrap_err().to_string());
                }))
            });
            TEST_FAIL_PUBLICATION_PHASE.with(|value| value.set(0));
            TEST_BEFORE_STORE_OVERWRITE.with(|slot| {
                slot.borrow_mut().take();
            });
            let final_root = if merge {
                merge_forks(&dir, &["child".into()], "cli").unwrap().0
            } else {
                revert_to_root(&dir, &a.id, "cli").unwrap().0
            };
            assert!(attempted
                .borrow()
                .as_ref()
                .unwrap()
                .contains("resource lock"));
            assert_eq!(latest_root(&dir).unwrap(), Some(final_root.id));
            assert_eq!(
                std::fs::read_to_string(dir.join("a.txt")).unwrap(),
                if merge { "B" } else { "A" }
            );
        }
    }

    #[test]
    fn late_learning_writer_is_serialized_at_the_actual_checkout_seam() {
        let (_tmp, dir) = project();
        let _hooks = TestCleanupHooks;
        let home = tempfile::tempdir().unwrap();
        crate::learnings::record_note(
            &dir,
            home.path(),
            "Prefer baseline fixtures.",
            "project",
            "test",
        )
        .unwrap();
        write(&dir, "a.txt", "A");
        let (a, _) = create_root(&dir, "cli", "A", None).unwrap();
        let (fork, _) = fork_root(&dir, &a.id, Some("learning-child"), "cli").unwrap();
        let temp = tempfile::tempdir().unwrap();
        let child = temp.path().join("child");
        fork_materialize(&dir, &fork, &child, None).unwrap();
        let (child_id, _, _) = crate::learnings::record_note(
            &child,
            home.path(),
            "Prefer child source retention.",
            "project",
            "test",
        )
        .unwrap();
        write(&child, "b.txt", "child");
        create_root(&child, "cli", "child", None).unwrap();
        let observation = std::rc::Rc::new(std::cell::RefCell::new(None));
        let observed = observation.clone();
        let actor_home = home.path().to_path_buf();
        TEST_BEFORE_STORE_OVERWRITE.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |project| {
                let late = crate::learnings::record_note(
                    project,
                    &actor_home,
                    "Prefer late actor retention.",
                    "project",
                    "late",
                );
                assert!(
                    late.is_err(),
                    "the actual RMW writer must not pass between compare and overwrite"
                );
                *observed.borrow_mut() = Some(late.unwrap_err().to_string());
            }))
        });
        merge_forks(&dir, &[fork], "coordinator").unwrap();
        assert!(observation
            .borrow()
            .as_ref()
            .unwrap()
            .contains("resource lock"));
        let (late_id, _, _) = crate::learnings::record_note(
            &dir,
            home.path(),
            "Prefer late actor retention.",
            "project",
            "late",
        )
        .unwrap();
        let retained = crate::learnings::read_scope(&dir, home.path(), "project");
        assert!(retained.iter().any(|item| item.id == child_id));
        assert!(retained.iter().any(|item| item.id == late_id));
    }

    #[test]
    fn failed_publication_metadata_is_retained_but_never_claimed_as_latest() {
        for phase in [1, 2, 3] {
            let (_tmp, dir) = project();
            let _hooks = TestCleanupHooks;
            write(&dir, "a.txt", "A");
            let (a, _) = create_root(&dir, "cli", "A", None).unwrap();
            write(&dir, "a.txt", "B");
            TEST_FAIL_PUBLICATION_PHASE.with(|value| value.set(phase));
            assert!(create_root(&dir, "cli", "failed candidate", None).is_err());
            assert_eq!(latest_root(&dir).unwrap(), Some(a.id.clone()));
            let candidates: Vec<_> = lineage(&dir)
                .unwrap()
                .into_iter()
                .filter(|entry| entry.manifest.id != a.id)
                .collect();
            assert_eq!(
                candidates.len(),
                1,
                "failed candidate must remain reachable for recovery"
            );
            let receipt = receipt_projection(&dir, &candidates[0].manifest.id).unwrap();
            assert_eq!(
                receipt["publication_status"],
                "retained only; publication in latest/fork lineage not confirmed"
            );
            assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "B");
        }
    }

    #[test]
    fn local_sidecar_cannot_turn_a_public_git_commit_into_a_retained_root() {
        let (_tmp, dir) = project();
        write(&dir, "a.txt", "A");
        let (a, _) = create_root(&dir, "cli", "A", None).unwrap();
        let repo = ensure_repo(&dir).unwrap();
        let normal = commit_root(
            &repo,
            build_tree(&repo, &dir).unwrap().tree,
            &[a.id.parse().unwrap()],
            "normal commit",
        )
        .unwrap();
        let forged = RootManifest {
            id: normal.to_string(),
            parents: vec![a.id],
            ..Default::default()
        };
        write_json(
            &local_store::root(&dir)
                .join(ROOTS_DIR)
                .join(format!("{normal}.json")),
            &forged,
        )
        .unwrap();
        assert!(get_root(&dir, &normal.to_string()).is_err());
    }

    #[test]
    fn restore_retains_operational_requests_but_restores_historical_memory() {
        let (_tmp, dir) = project();
        write(&dir, "a.txt", "A");
        write(&dir, ".stateroot/outbox.draining", "already delivered");
        write(&dir, ".stateroot/first-run.json", r#"{"pending":true}"#);
        write(
            &dir,
            ".stateroot/memories/MEMORY.md",
            "historical knowledge",
        );
        let (a, _) = create_root(&dir, "cli", "A", None).unwrap();
        write(&dir, "a.txt", "B");
        std::fs::remove_file(dir.join(".stateroot/outbox.draining")).unwrap();
        write(&dir, ".stateroot/first-run.json", r#"{"pending":false}"#);
        write(&dir, ".stateroot/memories/MEMORY.md", "current knowledge");
        for path in [
            ".stateroot/obligations/owned.json",
            ".stateroot/delegations/owned.json",
            ".stateroot/plan-bindings/owned.json",
        ] {
            write(&dir, path, "{\"state\":\"open\",\"id\":\"original-id\"}");
        }
        create_root(&dir, "cli", "B", None).unwrap();
        let (_, receipt) = revert_to_root(&dir, &a.id, "cli").unwrap();
        assert!(!dir.join(".stateroot/outbox.draining").exists());
        assert_eq!(
            std::fs::read_to_string(dir.join(".stateroot/first-run.json")).unwrap(),
            r#"{"pending":false}"#
        );
        assert_eq!(
            std::fs::read_to_string(dir.join(".stateroot/memories/MEMORY.md")).unwrap(),
            "historical knowledge"
        );
        assert!(
            std::fs::read_to_string(dir.join(".stateroot/obligations/owned.json"))
                .unwrap()
                .contains("original-id")
        );
        assert!(receipt.evidence["retained"]
            .as_str()
            .unwrap()
            .contains("operational obligations"));
    }

    #[test]
    fn late_store_arrivals_are_pinned_and_late_project_edits_are_not_erased() {
        for project_edit in [false, true] {
            let (_tmp, dir) = project();
            let _hooks = TestCleanupHooks;
            write(&dir, "a.txt", "A");
            let (a, _) = create_root(&dir, "cli", "A", None).unwrap();
            let (_child, _tip) = fork_with_change(&dir, &a.id, "child", "b.txt", "child");
            TEST_BEFORE_ROOT_PUBLICATION.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move |project| {
                    if project_edit {
                        write(project, "a.txt", "newer live work");
                    } else {
                        write(
                            project,
                            ".stateroot/project/state.json",
                            "{\"objective\":\"late parent authority\"}",
                        );
                    }
                }))
            });
            let result = merge_forks(&dir, &["child".into()], "coordinator");
            let repo = ensure_repo(&dir).unwrap();
            if project_edit {
                assert!(result.unwrap_err().to_string().contains("recovery root"));
                assert_eq!(latest_root(&dir).unwrap(), Some(a.id));
                assert_eq!(
                    std::fs::read_to_string(dir.join("a.txt")).unwrap(),
                    "newer live work"
                );
            } else {
                let root = result.unwrap().0;
                let tree = repo
                    .find_commit(root.id.parse().unwrap())
                    .unwrap()
                    .tree()
                    .unwrap();
                let state = repo
                    .find_blob(
                        tree.get_path(Path::new(".stateroot/project/state.json"))
                            .unwrap()
                            .id(),
                    )
                    .unwrap();
                assert!(std::str::from_utf8(state.content())
                    .unwrap()
                    .contains("late parent authority"));
            }
        }
    }

    #[test]
    fn root_creation_non_git_auto_init_and_coverage() {
        let (_tmp, dir) = project();
        let (manifest, transition) = create_root(&dir, "cli", "first", None).expect("snap");
        assert!(dir.join(".git").is_dir(), "auto git init");
        assert_eq!(manifest.coverage, "state_only");
        assert_eq!(manifest.files_pinned, 0);
        assert!(manifest.parents.is_empty());
        assert!(transition.from_root.is_empty());
        assert_eq!(transition.kind, "snapshot");
        // Refs written.
        let repo = git2::Repository::open(&dir).unwrap();
        assert!(repo.refname_to_id(LATEST_REF).is_ok());
        assert!(repo
            .refname_to_id(&format!("{ROOTS_REF_PREFIX}{}", manifest.id))
            .is_ok());

        // Files change coverage. Root `.gitignore` and `.staterootignore`
        // are both honored (+ hardcoded `.git/` / `.stateroot/local/`).
        write(&dir, "src/main.rs", "fn main() {}\n");
        write(&dir, "node_modules/junk/index.js", "junk");
        write(&dir, ".venv/lib/foo.py", "venv");
        write(&dir, ".gitignore", ".venv/\n");
        write(&dir, ".staterootignore", "node_modules/\nsecret.txt\n");
        write(&dir, "secret.txt", "nope");
        let (m2, t2) = create_root(&dir, "cli", "second", None).expect("snap2");
        assert_eq!(m2.coverage, "full");
        assert_eq!(
            m2.files_pinned, 3,
            "src/main.rs + .gitignore + .staterootignore pinned; ignored files are not"
        );
        assert_eq!(m2.parents, vec![manifest.id.clone()]);
        assert_eq!(t2.from_root, manifest.id);
        // Ignored content is not in the tree.
        let commit = repo
            .find_commit(git2::Oid::from_str(&m2.id).unwrap())
            .unwrap();
        let tree = commit.tree().unwrap();
        assert!(tree.get_path(Path::new("secret.txt")).is_err());
        assert!(tree.get_path(Path::new("node_modules")).is_err());
        assert!(tree.get_path(Path::new(".venv")).is_err());
        assert!(tree.get_path(Path::new("src/main.rs")).is_ok());
        assert!(tree.get_path(Path::new(".stateroot")).is_ok());
    }

    #[test]
    fn revert_is_append_only_and_history_untouched() {
        let (_tmp, dir) = project();
        write(&dir, "a.txt", "v1");
        let (a, _) = create_root(&dir, "cli", "v1", None).expect("a");
        write(&dir, "a.txt", "v2");
        let (b, _) = create_root(&dir, "cli", "v2", None).expect("b");
        let (c, tc) = revert_to_root(&dir, &a.id[..12], "cli").expect("revert");
        assert_eq!(tc.kind, "revert");
        assert_eq!(tc.evidence["revert_to"], json!(a.id));
        assert_eq!(c.parents, vec![b.id.clone()]);
        // Tree equality with the target; both originals still exist.
        let repo = git2::Repository::open(&dir).unwrap();
        let tree_a = repo
            .find_commit(git2::Oid::from_str(&a.id).unwrap())
            .unwrap()
            .tree()
            .unwrap();
        let tree_c = repo
            .find_commit(git2::Oid::from_str(&c.id).unwrap())
            .unwrap()
            .tree()
            .unwrap();
        assert_eq!(
            tree_a.get_path(Path::new("a.txt")).unwrap().id(),
            tree_c.get_path(Path::new("a.txt")).unwrap().id()
        );
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "v1");
        assert!(dir
            .join(format!(".stateroot/roots/{}.json", b.id))
            .is_file());
        assert!(repo
            .refname_to_id(&format!("{ROOTS_REF_PREFIX}{}", b.id))
            .is_ok());
        assert_eq!(latest_root(&dir).unwrap(), Some(c.id));
    }

    #[test]
    fn fork_creates_branch_ref_and_record() {
        let (_tmp, dir) = project();
        write(&dir, "a.txt", "v1");
        let (a, _) = create_root(&dir, "cli", "v1", None).expect("a");
        let (name, refname) = fork_root(&dir, &a.id, Some("claude-line"), "cli").expect("fork");
        assert_eq!(name, "claude-line");
        let repo = git2::Repository::open(&dir).unwrap();
        let oid = repo.refname_to_id(&refname).expect("fork ref");
        assert_eq!(oid.to_string(), a.id);
        assert!(dir.join(".stateroot/forks/claude-line.json").is_file());

        write(&dir, "a.txt", "v2");
        let (b, _) = create_root(&dir, "cli", "v2", None).expect("b");
        let mut names = BTreeSet::new();
        let mut automatic = Vec::new();
        // No delay: default parallel forks must not collide within a shared
        // UUIDv7 timestamp prefix, and later allocations must retain earlier
        // forks and their original selected roots.
        for root in [&a.id, &b.id, &a.id, &b.id] {
            let (name, reference) = fork_root(&dir, root, None, "cli").expect("automatic fork");
            assert!(
                names.insert(name.clone()),
                "default fork names must be unique"
            );
            automatic.push((name, reference, root));
        }
        for (name, reference, root) in automatic {
            assert_eq!(repo.refname_to_id(&reference).unwrap().to_string(), *root);
            let record: Value =
                serde_json::from_slice(&std::fs::read(fork_record_path(&dir, &name)).unwrap())
                    .unwrap();
            assert_eq!(record["name"], name);
            assert_eq!(record["ref"], reference);
            assert_eq!(record["root"], *root);
        }
        assert_eq!(repo.refname_to_id(&refname).unwrap().to_string(), a.id);
        assert_eq!(latest_root(&dir).unwrap(), Some(b.id));
    }

    #[test]
    fn fork_names_are_validated_for_portability() {
        for good in ["fork-a", "f-1234abcd", "left", "line.v2", "a_b-c"] {
            assert!(validate_fork_name(good).is_ok(), "rejected {good:?}");
        }
        let too_long = "x".repeat(65);
        for bad in [
            "con",
            "COM1",
            "aux.json",
            "a..b",
            ".x",
            "x.",
            "-x",
            "x-",
            "x.lock",
            "a/b",
            "../escape",
            "a b",
            "a:b",
            "",
            too_long.as_str(),
        ] {
            assert!(validate_fork_name(bad).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn fork_root_rejects_an_unportable_name_before_any_ref() {
        let (_tmp, dir) = project();
        write(&dir, "a.txt", "v1");
        let (a, _) = create_root(&dir, "cli", "v1", None).expect("a");
        let err = fork_root(&dir, &a.id, Some("con"), "cli").expect_err("must reject");
        assert!(
            matches!(err, RootsError::InvalidForkName(_)),
            "wrong error: {err}"
        );
        let repo = git2::Repository::open(&dir).unwrap();
        assert!(repo.refname_to_id("refs/stateroot/forks/con").is_err());
        assert!(!dir.join(".stateroot/forks/con.json").exists());
    }

    #[test]
    fn fork_materialize_rejects_a_traversal_name() {
        let (_tmp, dir) = project();
        let dest = dir.parent().unwrap().join("never-created-worktree");
        let err = fork_materialize(&dir, "../escape", &dest, None).expect_err("must reject");
        assert!(
            matches!(err, RootsError::InvalidForkName(_)),
            "wrong error: {err}"
        );
        assert!(!dest.exists());
    }

    #[test]
    fn receipt_renders_verified_git_delta() {
        let (_tmp, dir) = project();
        write(&dir, "a.txt", "v1");
        let (a, _) = create_root(&dir, "cli", "v1", None).expect("a");
        write(&dir, "a.txt", "v2");
        write(&dir, "b.txt", "new");
        let (_b, t2) = create_root(&dir, "codex", "v2", None).expect("b");
        let receipt = render_receipt(&dir, &t2.id).expect("receipt");
        assert!(receipt.contains("# Transition receipt"), "{receipt}");
        assert!(receipt.contains("harness: codex"), "{receipt}");
        assert!(receipt.contains("## Verified (git diff)"), "{receipt}");
        assert!(receipt.contains("M a.txt"), "{receipt}");
        assert!(receipt.contains("A b.txt"), "{receipt}");
        assert!(
            receipt.contains(&format!("{} -> {}", &a.id[..12], &_b.id[..12])),
            "{receipt}"
        );
    }

    #[test]
    fn diff_names_status_and_content_with_caps() {
        let (_tmp, dir) = project();
        write(&dir, "a.txt", "one\ntwo\nthree\n");
        let (a, _) = create_root(&dir, "cli", "v1", None).expect("a");
        write(&dir, "a.txt", "one\nTWO\nthree\nfour\nfive\nsix\n");
        let (b, _) = create_root(&dir, "cli", "v2", None).expect("b");
        let names = diff_roots(&dir, &a.id, &b.id, false, 20, 200).expect("diff");
        assert_eq!(names["files"][0]["path"], json!("a.txt"));
        assert_eq!(names["files"][0]["status"], json!("M"));
        let content = diff_roots(&dir, &a.id, &b.id, true, 20, 7).expect("content");
        let first = &content["contents"][0];
        assert_eq!(first["path"], json!("a.txt"));
        assert!(first["diff"].as_str().unwrap().contains("-two"));
        assert_eq!(first["truncated"], json!(true));
    }

    #[test]
    fn live_drift_detail_names_paths_sorted_capped_and_content_free() {
        let (_tmp, dir) = project();
        let repo = ensure_repo(&dir).expect("repo");
        let tree = |rev: u8| -> git2::Oid {
            let mut builder = repo.treebuilder(None).expect("builder");
            for i in 0..25 {
                let blob = repo
                    .blob(format!("rev{rev}-body-{i}").as_bytes())
                    .expect("blob");
                builder
                    .insert(format!("f{i:02}.txt"), blob, 0o100644)
                    .expect("insert");
            }
            builder.write().expect("tree")
        };
        let frozen = tree(1);
        let rebuilt = tree(2);
        let detail = live_drift_detail(&repo, frozen, rebuilt).expect("detail");
        assert_eq!(
            detail,
            format!(
                "Changed paths (25): {} (+5 more)",
                (0..20)
                    .map(|i| format!("f{i:02}.txt"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        );
        assert!(!detail.contains("rev"), "content leaked: {detail}");
        assert_eq!(live_drift_detail(&repo, frozen, frozen), None);
    }

    #[test]
    fn live_drift_detail_reports_the_changed_workspace_path() {
        let (_tmp, dir) = project();
        write(&dir, "draft.txt", "before");
        write(&dir, "stable.txt", "same");
        let repo = ensure_repo(&dir).expect("repo");
        let frozen = build_tree(&repo, &dir).expect("frozen").tree;
        write(&dir, "draft.txt", "after");
        let rebuilt = build_tree(&repo, &dir).expect("rebuilt").tree;
        assert_ne!(frozen, rebuilt);
        assert_eq!(
            live_drift_detail(&repo, frozen, rebuilt).as_deref(),
            Some("Changed paths (1): draft.txt")
        );
    }

    #[test]
    fn snap_if_changed_first_call_behaves_like_snap() {
        let (_tmp, dir) = project();
        write(&dir, "a.txt", "v1");
        let outcome = snap_if_changed(&dir, "cli", "auto: checkpoint", None).expect("auto");
        match outcome {
            SnapOutcome::Created(m, _) => assert!(m.parents.is_empty()),
            SnapOutcome::Unchanged { .. } => panic!("first snap must create a root"),
        }
    }

    #[test]
    fn snap_if_changed_skips_unchanged_and_bookkeeping() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");

        // Nothing moved -> unchanged, same root, no new manifest.
        let outcome = snap_if_changed(&dir, "cli", "auto: checkpoint", None).expect("auto");
        match outcome {
            SnapOutcome::Unchanged { root } => assert_eq!(root, first.id),
            SnapOutcome::Created(m, _) => panic!("expected unchanged, created {}", m.id),
        }

        // `.stateroot/` bookkeeping (outside local/) is pinned into trees but
        // is NOT work — it must not fabricate a root.
        write(&dir, ".stateroot/plans/plan-x.md", "# plan\n");
        let segment = ".stateroot/spool/segments/codex__fixture.jsonl";
        let repo = ensure_repo(&dir).unwrap();
        for text in [
            "first captured event\n",
            "first captured event\nsecond captured event\n",
        ] {
            write(&dir, segment, text);
            let abandoned_blob =
                git2::Oid::hash_object(git2::ObjectType::Blob, text.as_bytes()).unwrap();
            assert!(matches!(
                snap_if_changed(&dir, "cli", "capture only", None).unwrap(),
                SnapOutcome::Unchanged { root } if root == first.id
            ));
            assert!(!repo.odb().unwrap().exists(abandoned_blob));
        }
        let outcome = snap_if_changed(&dir, "cli", "auto: stop", None).expect("auto2");
        assert!(
            matches!(outcome, SnapOutcome::Unchanged { .. }),
            "store bookkeeping created a root"
        );

        // Real work moves the tree -> new root chained on the first.
        write(&dir, "src/main.rs", "fn main() { println!(\"hi\"); }\n");
        write(
            &dir,
            ".stateroot/plans/.plan-x.md.123.4.tmp",
            "pending write\n",
        );
        write(&dir, "src/.plan-x.md.123.4.tmp", "project file\n");
        let outcome = snap_if_changed(&dir, "cli", "auto: checkpoint", None).expect("auto3");
        match outcome {
            SnapOutcome::Created(m, t) => {
                assert_eq!(m.parents, vec![first.id.clone()]);
                assert_eq!(t.from_root, first.id);
                let repo = ensure_repo(&dir).unwrap();
                let tree = repo
                    .find_commit(git2::Oid::from_str(&m.id).unwrap())
                    .unwrap()
                    .tree()
                    .unwrap();
                assert!(tree
                    .get_path(Path::new(".stateroot/plans/plan-x.md"))
                    .is_ok());
                assert!(tree
                    .get_path(Path::new(".stateroot/plans/.plan-x.md.123.4.tmp"))
                    .is_err());
                assert!(tree.get_path(Path::new("src/.plan-x.md.123.4.tmp")).is_ok());
                let captured = tree.get_path(Path::new(segment)).unwrap();
                assert_eq!(
                    repo.find_blob(captured.id()).unwrap().content(),
                    b"first captured event\nsecond captured event\n"
                );
                assert_eq!(latest_root(&dir).unwrap(), Some(m.id));
            }
            SnapOutcome::Unchanged { .. } => panic!("expected a new root for real work"),
        }
    }

    #[test]
    fn automatic_snap_stops_at_the_entry_budget_but_explicit_snap_remains_available() {
        let _limits = TestCleanupHooks;
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (base, _) = create_root(&dir, "cli", "base", None).expect("base root");
        write(&dir, ".00-early.txt", "new blob from a partial scan\n");
        write(&dir, "generated/one.txt", "one\n");
        write(&dir, "generated/two.txt", "two\n");
        TEST_AUTO_SNAPSHOT_ENTRY_LIMIT.with(|c| c.set(2));
        let err = snap_if_changed(&dir, "cli", "automatic", None).expect_err("budget");
        assert!(
            err.to_string().contains("automatic snapshot skipped"),
            "{err}"
        );
        assert!(err.to_string().contains("visited entries"), "{err}");
        let skip_record = local_store::root(&dir).join("local/automatic-snapshot-skip.json");
        assert!(skip_record.is_file(), "skip is retained for doctor");
        assert_eq!(latest_root(&dir).unwrap(), Some(base.id));
        let repo = ensure_repo(&dir).unwrap();
        let index = load_blob_index(&dir, &repo.commondir().canonicalize().unwrap());
        let (_, _, cached) = index
            .entries
            .get(".00-early.txt")
            .expect("partial blob saved");
        assert_eq!(
            repo.find_blob(cached.parse().unwrap()).unwrap().content(),
            b"new blob from a partial scan\n"
        );
        // Explicit completion captures the pending changes even though they
        // exceeded the foreground budget.
        let outcome = snap_if_changed_explicit(&dir, "cli", "completion", None)
            .expect("explicit completion snap");
        assert!(matches!(outcome, SnapOutcome::Created(..)));
        assert!(
            !skip_record.exists(),
            "successful explicit snapshot clears the observed skip record"
        );
    }

    #[test]
    fn successful_capture_cannot_clear_a_newer_pending_record() {
        let _limits = TestCleanupHooks;
        let (_tmp, dir) = project();
        write(&dir, "changes.txt", "fixture");
        TEST_AUTO_SNAPSHOT_ENTRY_LIMIT.with(|c| c.set(1));
        snap_if_changed(&dir, "cli", "first", None).unwrap_err();
        let first = pending_snapshot(&dir).unwrap().unwrap();
        snap_if_changed(&dir, "cli", "second", None).unwrap_err();
        let second = pending_snapshot(&dir).unwrap().unwrap();
        assert_ne!(first, second);
        clear_observed_snapshot(&dir, Some(&first));
        assert_eq!(pending_snapshot(&dir).unwrap(), Some(second));
        assert!(retry_pending_snapshot(&dir).is_err());
        assert!(!has_due_snapshot_retry(&dir));
        let cooling_down = pending_snapshot(&dir).unwrap().unwrap();
        retry_pending_snapshot(&dir).unwrap();
        assert_eq!(pending_snapshot(&dir).unwrap(), Some(cooling_down));
    }

    #[test]
    fn stat_index_reuses_unchanged_blobs_and_rehashes_on_change() {
        let (_tmp, dir) = project();
        write(&dir, "a.txt", "alpha");
        write(&dir, "b.txt", "beta");
        write(&dir, "c.txt", "gamma");
        let repo = ensure_repo(&dir).expect("repo");

        let first = build_tree(&repo, &dir).expect("first build");
        assert_eq!(first.index_hits, 0, "first build hashes everything");
        assert_eq!(first.index_misses, 3);

        let second = build_tree(&repo, &dir).expect("second build");
        assert_eq!(second.index_hits, 3, "unchanged files reuse the index");
        assert_eq!(second.index_misses, 0);
        assert_eq!(first.tree, second.tree, "same content, same tree");

        // One changed file: only that file is re-hashed.
        write(&dir, "a.txt", "alpha v2");
        let third = build_tree(&repo, &dir).expect("third build");
        assert_eq!(third.index_hits, 2, "b and c reuse");
        assert_eq!(third.index_misses, 1, "only a.txt re-hashed");
        assert_ne!(first.tree, third.tree);
    }

    #[test]
    fn stat_index_never_reuses_entries_newer_than_the_index_write() {
        let (_tmp, dir) = project();
        write(&dir, "a.txt", "alpha");
        write(&dir, "b.txt", "beta");
        let repo = ensure_repo(&dir).expect("repo");
        build_tree(&repo, &dir).expect("first build");

        // Poison the index's write time into the past: every stored entry is
        // now "newer-or-equal" to it, so the racy-clean rule must re-hash
        // everything instead of trusting possibly-stale stats.
        let index_path = blob_index_path(&dir);
        let mut index: BlobIndex =
            serde_json::from_str(&std::fs::read_to_string(&index_path).unwrap()).unwrap();
        index.written_at = (0, 0);
        std::fs::write(&index_path, serde_json::to_string(&index).unwrap()).unwrap();

        let build = build_tree(&repo, &dir).expect("second build");
        assert_eq!(build.index_hits, 0, "racy entries are never reused");
        assert_eq!(build.index_misses, 2);
    }

    #[test]
    fn stat_index_recomputes_blobs_for_a_different_object_database() {
        let (_tmp, dir) = project();
        write(&dir, "a.txt", "alpha");
        let repo = ensure_repo(&dir).unwrap();
        build_tree(&repo, &dir).unwrap();
        let other = tempfile::tempdir().unwrap();
        let other_repo = Repository::init(other.path()).unwrap();
        let rebuilt = build_tree(&other_repo, &dir).unwrap();
        assert_eq!(rebuilt.index_hits, 0);
        assert_eq!(rebuilt.index_misses, 1);
        let tree = other_repo.find_tree(rebuilt.tree).unwrap();
        let blob = other_repo
            .find_blob(tree.get_name("a.txt").unwrap().id())
            .unwrap();
        assert_eq!(blob.content(), b"alpha");
        // An owner-matching derived cache can also lose or corrupt an OID.
        // A tree object is not a reusable blob even though it exists here.
        let mut cache = load_blob_index(&dir, &other_repo.commondir().canonicalize().unwrap());
        cache.entries.get_mut("a.txt").unwrap().2 = rebuilt.tree.to_string();
        write_blob_index(&dir, &cache);
        let repaired = build_tree(&other_repo, &dir).unwrap();
        assert_eq!(repaired.index_misses, 1);
        assert_eq!(repaired.tree, rebuilt.tree);
    }

    #[test]
    fn storage_amplification_is_bounded_by_changes_not_by_snaps() {
        let (_tmp, dir) = project();
        for i in 0..20 {
            write(&dir, &format!("file-{i}.txt"), &format!("content {i}"));
        }
        let repo = ensure_repo(&dir).expect("repo");

        let mut misses_total = 0u64;
        let mut hits_total = 0u64;
        build_tree(&repo, &dir).expect("initial");
        for i in 0..100 {
            // One changed file per snap; the other 19 must come from the index.
            write(
                &dir,
                &format!("file-{}.txt", i % 20),
                &format!("content {i} v{i}"),
            );
            let build = build_tree(&repo, &dir).expect("snap");
            misses_total += build.index_misses;
            hits_total += build.index_hits;
        }
        assert!(
            misses_total <= 100 + 20,
            "misses must track changes, not files x snaps: {misses_total}"
        );
        assert!(
            hits_total >= 99 * 19,
            "the index must dominate at steady state: {hits_total}"
        );

        // The index itself stays machine-local and small — never a
        // per-snap copy, never inside roots.
        let index_size = std::fs::metadata(blob_index_path(&dir))
            .expect("index")
            .len();
        assert!(
            index_size < 20 * 1024,
            "index is a few KB for 20 files: {index_size}"
        );
        let (m, _) = create_root(&dir, "cli", "final", None).expect("final root");
        let repo_read = git2::Repository::open(&dir).expect("open");
        let tip = repo_read
            .find_commit(git2::Oid::from_str(&m.id).unwrap())
            .unwrap()
            .tree()
            .unwrap();
        assert!(
            tip.get_path(std::path::Path::new(".stateroot/local"))
                .is_err(),
            "local/ must never enter roots"
        );
    }

    #[test]
    fn concurrent_snaps_never_fork_the_lineage_silently() {
        // Phase 1 CAS contract: racing same-ref snaps either chain (the
        // second reads the new tip) or one wins and the loser gets a
        // retryable Moved conflict. Whatever the interleave, every created
        // root stays reachable from latest — no silent siblings.
        let (_tmp, dir) = project();
        write(&dir, "base.txt", "base");
        create_root(&dir, "cli", "base", None).expect("base");
        let dir_one = dir.clone();
        let dir_two = dir.clone();
        let t1 = std::thread::spawn(move || {
            write(&dir_one, "t1.txt", "one");
            create_root(&dir_one, "cli", "t1", None)
        });
        let t2 = std::thread::spawn(move || {
            write(&dir_two, "t2.txt", "two");
            create_root(&dir_two, "cli", "t2", None)
        });
        let results = vec![t1.join().expect("join1"), t2.join().expect("join2")];
        let repo = git2::Repository::open(&dir).unwrap();
        let latest = repo.refname_to_id(LATEST_REF).expect("latest").to_string();
        let mut reachable = std::collections::BTreeSet::new();
        let mut current: Option<git2::Oid> = Some(latest.parse().expect("oid"));
        while let Some(oid) = current {
            reachable.insert(oid.to_string());
            let commit = repo.find_commit(oid).expect("commit");
            current = (0..commit.parent_count()).find_map(|i| commit.parent_id(i).ok());
        }
        let mut wins = 0;
        let mut conflicts = 0;
        for result in results {
            match result {
                Ok((manifest, _)) => {
                    wins += 1;
                    assert!(
                        reachable.contains(&manifest.id),
                        "root {} created but unreachable from latest — a silent sibling",
                        manifest.id
                    );
                }
                Err(RootsError::RefCas(crate::safe_io::RefCasError::Moved { .. })) => {
                    conflicts += 1
                }
                // Same legitimate loss as a CAS move: the ref lock stayed
                // with a live winner past the bounded budget (loaded/slow
                // runners). The winner's chain is what's under test.
                Err(RootsError::RefCas(crate::safe_io::RefCasError::Lock(
                    crate::safe_io::LockError::Timeout { .. },
                ))) => conflicts += 1,
                Err(other) => panic!("unexpected snap error: {other}"),
            }
        }
        assert!(wins >= 1, "at least one snap must succeed");
        assert!(wins + conflicts == 2);
    }

    #[test]
    fn blob_index_survives_a_partial_tmp_write() {
        let (_tmp, dir) = project();
        write(&dir, "a.txt", "alpha");
        let repo = ensure_repo(&dir).expect("repo");
        build_tree(&repo, &dir).expect("first");
        let path = blob_index_path(&dir);
        let before = std::fs::read_to_string(&path).expect("before");
        std::fs::write(path.with_extension("json.tmp"), "{").expect("torn tmp");
        let after = std::fs::read_to_string(&path).expect("after");
        assert_eq!(before, after);
        let _: BlobIndex = serde_json::from_str(&after).expect("valid json");
    }

    #[test]
    fn write_audit_names_an_unreported_stateroot_write() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        create_root(&dir, "cli", "first", None).expect("snap");
        // Bypass the funnel with a bare write (what the audit must catch),
        // then move a project file so a root is created.
        write(&dir, ".stateroot/custom.md", "unreported\n");
        write(&dir, "src/main.rs", "fn main() { println!(\"hi\"); }\n");
        let outcome = snap_if_changed(&dir, "cli", "auto: checkpoint", None).expect("snap2");
        let SnapOutcome::Created(_, transition) = outcome else {
            panic!("expected a new root");
        };
        let audit = &transition.evidence["write_audit"];
        let unreported = audit["unreported_writes"]
            .as_array()
            .expect("unreported_writes array");
        assert!(
            unreported
                .iter()
                .any(|p| p.as_str() == Some(".stateroot/custom.md")),
            "audit must name the bypassed write: {audit}"
        );
    }

    #[test]
    fn write_audit_lets_funnel_reported_writes_pass() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        create_root(&dir, "cli", "first", None).expect("snap");
        // Routed write (append_episodic reports to the ledger) + real work.
        local_store::append_episodic(
            &dir,
            &serde_json::json!({"ts": local_store::now_rfc3339(), "harness": "cli", "note": "n", "files": []}),
        )
        .expect("episodic");
        write(&dir, "src/main.rs", "fn main() { println!(\"hi\"); }\n");
        let outcome = snap_if_changed(&dir, "cli", "auto: checkpoint", None).expect("snap2");
        let SnapOutcome::Created(_, transition) = outcome else {
            panic!("expected a new root");
        };
        let unreported = transition.evidence["write_audit"]["unreported_writes"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(
            !unreported
                .iter()
                .any(|p| p.as_str() == Some(".stateroot/memories/episodic.jsonl")),
            "funnel-reported write flagged: {:?}",
            transition.evidence["write_audit"]
        );
    }

    #[test]
    fn a_fully_routed_flow_audits_completely_clean() {
        // Phase 4 clean-audit contract: episodic + handoff + plan + root
        // manifest/transition all flow through the funnel, so the next
        // snap's audit is entirely empty.
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        create_root(&dir, "cli", "first", None).expect("snap");
        local_store::append_episodic(
            &dir,
            &serde_json::json!({"ts": local_store::now_rfc3339(), "harness": "cli", "note": "n", "files": []}),
        )
        .expect("episodic");
        crate::plans::record(&dir, "demo plan", "cli", None, "# body\n").expect("plan");
        write(&dir, "src/main.rs", "fn main() { println!(\"hi\"); }\n");
        let outcome = snap_if_changed(&dir, "cli", "auto: checkpoint", None).expect("snap2");
        let SnapOutcome::Created(_, transition) = outcome else {
            panic!("expected a new root");
        };
        assert!(
            transition.evidence.get("write_audit").is_none(),
            "a fully routed flow must audit clean: {:?}",
            transition.evidence["write_audit"]
        );
    }

    #[test]
    fn tree_violations_flags_a_path_the_rules_forbid() {
        let (_tmp, dir) = project();
        let repo = ensure_repo(&dir).expect("repo");
        // Hand-build a tree the walk would never produce: `.stateroot/local/`
        // is hardcoded-ignored and must never appear in any root.
        let blob = repo.blob(b"nope").expect("blob");
        let mut builder = repo.treebuilder(None).expect("treebuilder");
        let mut stateroot = repo.treebuilder(None).expect("treebuilder");
        let mut local = repo.treebuilder(None).expect("treebuilder");
        local
            .insert("secret.txt", blob, git2::FileMode::Blob.into())
            .expect("insert");
        let local_oid = repo
            .find_tree(local.write().expect("local tree"))
            .expect("t")
            .id();
        stateroot
            .insert("local", local_oid, git2::FileMode::Tree.into())
            .expect("insert");
        let stateroot_oid = repo
            .find_tree(stateroot.write().expect("stateroot tree"))
            .expect("t")
            .id();
        builder
            .insert(".stateroot", stateroot_oid, git2::FileMode::Tree.into())
            .expect("insert");
        let tree_oid = builder.write().expect("tree");
        let violations = tree_violations(&repo, &dir, tree_oid);
        assert!(
            violations
                .iter()
                .any(|p| p == ".stateroot/local/secret.txt"),
            "violation not flagged: {violations:?}"
        );
    }

    #[test]
    fn written_log_rotation_bounds_its_size() {
        let (_tmp, dir) = project();
        for i in 0..3000 {
            local_store::report_written(&dir, &format!("memories/fill-{i}.md"));
        }
        let len = std::fs::metadata(dir.join(".stateroot/local/written-log.jsonl"))
            .expect("log")
            .len();
        assert!(len <= 128 * 1024 + 4096, "log grew unbounded: {len}");
    }

    // -- WS5: fork worktrees + per-fork lineage ------------------------------

    /// Materialize a fork with a claimed plan into a detached worktree.
    fn forked_worktree(dir: &Path) -> (tempfile::TempDir, PathBuf, String, RootManifest, String) {
        write(dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(dir, "cli", "first", None).expect("snap");
        // Deliberately record after the root: this is the normal plan-first,
        // parallel-execution flow that used to leave the new fork planless.
        let plan = crate::plans::record(dir, "plan x", "cli", None, "# plan x\n").expect("plan");
        let plan_id = plan.id.clone();
        let (name, _) = fork_root(dir, &first.id, Some("fork-x"), "cli").expect("fork");
        let wt_tmp = tempfile::tempdir().expect("wt tmp");
        let wt = wt_tmp.path().join("checkout");
        fork_materialize(dir, &name, &wt, Some(&plan_id)).expect("materialize");
        (wt_tmp, wt, name, first, plan_id)
    }

    #[test]
    fn fork_materialize_detaches_head_and_carries_the_plan() {
        let (_tmp, dir) = project();
        let repo = ensure_repo(&dir).expect("repo");
        let branches = |repo: &Repository| {
            repo.references_glob("refs/heads/*")
                .unwrap()
                .map(|reference| {
                    let reference = reference.unwrap();
                    (reference.name().unwrap().to_string(), reference.target())
                })
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let before = branches(&repo);
        let head_before = std::fs::read(repo.path().join("HEAD")).unwrap();
        let index_before = std::fs::read(repo.path().join("index")).ok();
        let (_wt_tmp, wt, name, first, plan_id) = forked_worktree(&dir);
        assert_eq!(
            branches(&repo),
            before,
            "fork leaves ordinary branches unchanged"
        );
        assert_eq!(
            std::fs::read(repo.path().join("HEAD")).unwrap(),
            head_before
        );
        assert_eq!(std::fs::read(repo.path().join("index")).ok(), index_before);
        // The worktree physically carries the snapshot's .stateroot state.
        let carried = std::fs::read_dir(wt.join(".stateroot/plans"))
            .expect("plans dir")
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "md"))
            .count();
        assert!(carried >= 1, "the claimed plan must travel with the fork");
        assert!(wt.join("src/main.rs").is_file());
        // HEAD detached at the fork root commit (user branches untouched).
        let wt_repo = git2::Repository::open(&wt).expect("wt repo");
        assert!(wt_repo.head_detached().expect("detached"));
        assert_eq!(
            wt_repo
                .head()
                .expect("head")
                .target()
                .expect("oid")
                .to_string(),
            first.id
        );
        // Machine-local fork context stamped with the claimed plan.
        let ctx = local_store::fork_context(&wt).expect("fork context");
        assert_eq!(ctx.fork, name);
        assert_eq!(ctx.plan.as_deref(), Some(plan_id.as_str()));
        assert_eq!(ctx.parent_root, first.id);
        // The fork record carries the plan id (absolute paths stay in
        // the machine-local registry, never in shared state).
        let record =
            std::fs::read_to_string(dir.join(".stateroot/forks").join(format!("{name}.json")))
                .expect("fork record");
        assert!(record.contains(&plan_id), "{record}");
        assert!(
            !record.contains("\"worktree\""),
            "paths stay local: {record}"
        );
        // The plan meta records the claim.
        let meta_text =
            std::fs::read_to_string(dir.join(".stateroot/plans").join(format!("{plan_id}.json")))
                .expect("plan meta");
        assert!(meta_text.contains("claimed_by"), "{meta_text}");
        assert!(meta_text.contains(&name), "{meta_text}");
        // Regression: the plan can be recorded after the fork root. It must
        // still be readable and independently activatable in the worktree.
        let (carried_plan, carried_body) = crate::plans::load(&wt, &plan_id).expect("carried plan");
        assert_eq!(carried_plan.status(), crate::plans::PlanStatus::Draft);
        assert!(std::fs::read_to_string(carried_body)
            .expect("carried body")
            .contains("# plan x"));
        crate::plans::transition(&wt, &plan_id, crate::plans::PlanStatus::Approved)
            .expect("approve inside fork");
        let (active, _) = crate::plans::transition(&wt, &plan_id, crate::plans::PlanStatus::Active)
            .expect("activate inside fork");
        assert_eq!(active.status(), crate::plans::PlanStatus::Active);
    }

    #[test]
    fn fork_materialize_validates_before_mutating_and_rolls_back() {
        let (_tmp, dir) = project();
        let (_wt_tmp, _wt, name, first, plan_id) = forked_worktree(&dir);

        // Existing destination: refused.
        let occupied = tempfile::tempdir().expect("occupied");
        let (name2, _) = fork_root(&dir, &first.id, Some("fork-y"), "cli").expect("fork2");
        let err = fork_materialize(&dir, &name2, occupied.path(), None)
            .expect_err("existing destination must refuse");
        assert!(err.to_string().contains("already exists"), "{err}");

        // Destination inside the project tree: refused.
        let inside = dir.join("nested-checkout");
        let err = fork_materialize(&dir, &name2, &inside, None)
            .expect_err("nested destination must refuse");
        assert!(err.to_string().contains("inside the project tree"), "{err}");

        // A plan already claimed elsewhere: refused, and the claim stays.
        let err = fork_materialize(&dir, &name2, &occupied.path().join("new"), Some(&plan_id))
            .expect_err("duplicate claim must refuse");
        assert!(err.to_string().contains("already claimed"), "{err}");
        let meta_text =
            std::fs::read_to_string(dir.join(".stateroot/plans").join(format!("{plan_id}.json")))
                .expect("meta");
        assert!(
            meta_text.contains(&name),
            "the original claim must survive the rejected attempt"
        );

        // A nonexistent plan: refused before any mutation.
        let err = fork_materialize(
            &dir,
            &name2,
            &occupied.path().join("new"),
            Some("plan-ghost"),
        )
        .expect_err("ghost plan must refuse");
        assert!(err.to_string().contains("no plan named"), "{err}");
    }

    #[test]
    fn managed_fork_worktrees_keep_lineage_local_and_preserve_the_trunk() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "base\n");
        let (base, _) = create_root(&dir, "cli", "base", None).unwrap();
        let (name, _) = fork_root(&dir, &base.id, Some("managed"), "cli").unwrap();
        let path = managed_worktree_path(&dir, &name).unwrap();
        fork_materialize(&dir, &name, &path, None).unwrap();
        let repo = Repository::open(&path).unwrap();
        assert!(repo.head_detached().unwrap());
        assert_eq!(registered_worktree_path(&dir, &name).unwrap(), path);
        write(&path, "src/main.rs", "fork\n");
        let (child, _) = create_root(&path, "cli", "fork change", None).unwrap();
        assert_eq!(
            latest_root(&dir).unwrap().as_deref(),
            Some(base.id.as_str())
        );
        assert_eq!(std::fs::read(dir.join("src/main.rs")).unwrap(), b"base\n");
        let (trunk, _) = create_root(&dir, "cli", "local worktree excluded", None).unwrap();
        let owner = Repository::open(&dir).unwrap();
        let commit = owner.find_commit(trunk.id.parse().unwrap()).unwrap();
        assert!(commit
            .tree()
            .unwrap()
            .get_path(Path::new(".stateroot/local"))
            .is_err());
        assert_eq!(
            owner
                .refname_to_id(&format!("{FORKS_REF_PREFIX}{name}"))
                .unwrap()
                .to_string(),
            child.id
        );
        assert!(fork_materialize(&dir, &name, &path, None).is_err());
        assert!(managed_worktree_path(&dir, "../escape").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn managed_worktree_destination_cannot_redirect_through_a_symlink() {
        let (_tmp, dir) = project();
        let outside = tempfile::tempdir().unwrap();
        let (base, _) = create_root(&dir, "cli", "base", None).unwrap();
        let (name, _) = fork_root(&dir, &base.id, Some("redirect"), "cli").unwrap();
        std::fs::create_dir_all(dir.join(".stateroot/local")).unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.join(".stateroot/local/worktrees")).unwrap();
        let path = managed_worktree_path(&dir, &name).unwrap();
        assert!(fork_materialize(&dir, &name, &path, None).is_err());
        assert!(!outside.path().join(name).exists());
    }

    #[test]
    fn fork_materialize_preserves_collisions_and_unwinds_only_acquired_resources() {
        for phase in 0..=3 {
            let (_tmp, dir) = project();
            write(&dir, "work.txt", "base");
            let (base, _) = create_root(&dir, "cli", "base", None).unwrap();
            let plan = crate::plans::record(&dir, "work", "cli", None, "# Work\n").unwrap();
            let (name, _) = fork_root(&dir, &base.id, Some("rollback"), "cli").unwrap();
            let repo = Repository::open(&dir).unwrap();
            let branch = format!("refs/heads/stateroot-forktmp-{name}");
            let wt_tmp = tempfile::tempdir().unwrap();
            let wt = wt_tmp.path().join("checkout");
            let before_plan: Value = serde_json::from_slice(
                &std::fs::read(crate::plans::plans_dir(&dir).join(format!("{}.json", plan.id)))
                    .unwrap(),
            )
            .unwrap();
            if phase == 0 {
                repo.reference(
                    &branch,
                    git2::Oid::from_str(&base.id).unwrap(),
                    false,
                    "human branch",
                )
                .unwrap();
            } else {
                TEST_FORK_FAILURE_PHASE.with(|value| value.set(phase));
            }
            let err = fork_materialize(&dir, &name, &wt, Some(&plan.id)).unwrap_err();
            assert!(
                !wt.exists(),
                "failed creation leaves no owned checkout: {err}"
            );
            assert!(repo.find_worktree(&name).is_err());
            assert!(registered_worktree_path(&dir, &name).is_none());
            let after_plan: Value = serde_json::from_slice(
                &std::fs::read(crate::plans::plans_dir(&dir).join(format!("{}.json", plan.id)))
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(after_plan, before_plan, "pre-existing plan remains intact");
            if phase == 0 {
                assert_eq!(repo.refname_to_id(&branch).unwrap().to_string(), base.id);
                assert_eq!(
                    repo.reflog(&branch).unwrap().get(0).unwrap().message(),
                    Some("human branch")
                );
            } else {
                assert!(err
                    .to_string()
                    .contains("injected fork materialization failure"));
                assert!(repo.find_reference(&branch).is_err());
                fork_materialize(&dir, &name, &wt, Some(&plan.id))
                    .expect("retry after owned rollback");
            }
        }
    }

    #[test]
    fn fork_materialize_keeps_a_changed_temp_ref_and_preexisting_registration() {
        let (_tmp, dir) = project();
        write(&dir, "work.txt", "A");
        let (a, _) = create_root(&dir, "cli", "A", None).unwrap();
        write(&dir, "work.txt", "B");
        let (b, _) = create_root(&dir, "cli", "B", None).unwrap();
        let (name, _) = fork_root(&dir, &a.id, Some("changed"), "cli").unwrap();
        let branch = format!("refs/heads/stateroot-forktmp-{name}");
        let moved_branch = branch.clone();
        let moved_target = git2::Oid::from_str(&b.id).unwrap();
        TEST_BEFORE_FORK_TEMP_CLEANUP.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |project| {
                Repository::open(project)
                    .unwrap()
                    .find_reference(&moved_branch)
                    .unwrap()
                    .set_target(moved_target, "human moved branch")
                    .unwrap();
            }))
        });
        let wt_tmp = tempfile::tempdir().unwrap();
        let wt = wt_tmp.path().join("checkout");
        let error = fork_materialize(&dir, &name, &wt, None).unwrap_err();
        assert!(error.to_string().contains("target changed"));
        assert!(error.to_string().contains("rollback incomplete"));
        assert!(!wt.exists());
        let repo = Repository::open(&dir).unwrap();
        assert_eq!(repo.refname_to_id(&branch).unwrap(), moved_target);
        assert!(fork_root(&dir, &b.id, Some(&name), "cli").is_err());
        assert_eq!(
            repo.refname_to_id(&format!("{FORKS_REF_PREFIX}{name}"))
                .unwrap()
                .to_string(),
            a.id
        );

        let (registered, _) = fork_root(&dir, &a.id, Some("registered"), "cli").unwrap();
        register_worktree(&dir, &registered, wt_tmp.path(), "fixture").unwrap();
        write(wt_tmp.path(), "human.txt", "keep");
        assert!(fork_materialize(&dir, &registered, &wt, None).is_err());
        assert_eq!(
            registered_worktree_path(&dir, &registered).unwrap(),
            wt_tmp.path()
        );
        assert_eq!(
            std::fs::read_to_string(wt_tmp.path().join("human.txt")).unwrap(),
            "keep"
        );

        for (suffix, path, contents) in [
            ("tracked", "work.txt", "concurrent edit"),
            ("untracked", "new.txt", "unique work"),
            ("ignored", "local.log", "ignored work"),
        ] {
            let name = format!("keep-{suffix}");
            fork_root(&dir, &a.id, Some(&name), "cli").unwrap();
            let plan = crate::plans::record(&dir, &name, "cli", None, "# Keep work\n").unwrap();
            let checkout = wt_tmp.path().join(&name);
            TEST_FORK_FAILURE_PHASE.with(|value| value.set(2));
            TEST_BEFORE_FORK_ROLLBACK.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move |checkout| {
                    if path == "local.log" {
                        write(
                            Repository::open(checkout).unwrap().commondir(),
                            "info/exclude",
                            "*.log\n",
                        );
                    }
                    write(checkout, path, contents);
                }))
            });
            let error = fork_materialize(&dir, &name, &checkout, Some(&plan.id)).unwrap_err();
            assert!(error.to_string().contains("unowned changes"), "{error}");
            assert_eq!(
                std::fs::read_to_string(checkout.join(path)).unwrap(),
                contents
            );
            assert_eq!(
                registered_worktree_path(&dir, &name).as_deref(),
                Some(checkout.as_path())
            );
            let meta: Value = serde_json::from_slice(
                &std::fs::read(crate::plans::plans_dir(&dir).join(format!("{}.json", plan.id)))
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(meta["claimed_by"]["fork"], name);
        }
    }

    #[test]
    fn fork_slow_checkout_does_not_hold_plan_or_registry_locks() {
        let (_tmp, dir) = project();
        write(&dir, "work.txt", "base");
        let (base, _) = create_root(&dir, "cli", "base", None).unwrap();
        let a = crate::plans::record(&dir, "slow", "cli", None, "# Slow\n").unwrap();
        let b = crate::plans::record(&dir, "parallel", "cli", None, "# Parallel\n").unwrap();
        let c = crate::plans::record(&dir, "ordinary", "cli", None, "# Ordinary\n").unwrap();
        for name in ["slow", "parallel", "duplicate"] {
            fork_root(&dir, &base.id, Some(name), "cli").unwrap();
        }
        let checkouts = tempfile::tempdir().unwrap();
        let slow_path = checkouts.path().join("slow");
        let parallel_path = checkouts.path().join("parallel");
        let duplicate_path = checkouts.path().join("duplicate");
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        let source = dir.clone();
        let plan_id = a.id.clone();
        let first_path = slow_path.clone();
        let slow = std::thread::spawn(move || {
            TEST_AFTER_FORK_CLAIM.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move |_| {
                    entered_tx.send(()).unwrap();
                    resume_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                }))
            });
            fork_materialize(&source, "slow", &first_path, Some(&plan_id))
        });
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let parallel = fork_materialize(&dir, "parallel", &parallel_path, Some(&b.id));
        let duplicate = fork_materialize(&dir, "duplicate", &duplicate_path, Some(&a.id));
        let ordinary = crate::plans::transition(&dir, &c.id, crate::plans::PlanStatus::Approved);
        resume_tx.send(()).unwrap();
        slow.join()
            .unwrap()
            .expect("slow fork completes after release");
        parallel.expect("different plan provisions while first checkout waits");
        assert!(duplicate.unwrap_err().to_string().contains("claim"));
        ordinary.expect("ordinary plan mutation is not held by checkout");
        assert!(!duplicate_path.exists());
        assert_eq!(fork_holding_plan(&dir, &a.id).as_deref(), Some("slow"));
        assert_eq!(
            registered_worktree_path(&dir, "slow").as_deref(),
            Some(slow_path.as_path())
        );
        assert_eq!(
            registered_worktree_path(&dir, "parallel").as_deref(),
            Some(parallel_path.as_path())
        );
    }

    #[test]
    fn temporary_fork_cleanup_proves_ownership_preserves_active_refs_and_revalidates() {
        let (_tmp, dir) = project();
        write(&dir, "work.txt", "A");
        let (a, _) = create_root(&dir, "cli", "A", None).unwrap();
        let repo = Repository::open(&dir).unwrap();
        let target = git2::Oid::from_str(&a.id).unwrap();
        for name in [
            "owned",
            "removable",
            "ambiguous",
            "modified",
            "checked-out",
            "orphan",
        ] {
            if name != "orphan" {
                fork_root(&dir, &a.id, Some(name), "cli").unwrap();
            }
            let reference = format!("refs/heads/stateroot-forktmp-{name}");
            repo.reference(
                &reference,
                target,
                false,
                if name == "ambiguous" {
                    "human branch"
                } else {
                    "fork tmp branch"
                },
            )
            .unwrap();
            if name == "modified" {
                let mut log = repo.reflog(&reference).unwrap();
                log.append(target, &signature().unwrap(), Some("human touched branch"))
                    .unwrap();
                log.write().unwrap();
            }
        }
        let active_tmp = tempfile::tempdir().unwrap();
        let active = active_tmp.path().join("active");
        let reference = repo
            .find_reference("refs/heads/stateroot-forktmp-checked-out")
            .unwrap();
        let mut options = git2::WorktreeAddOptions::new();
        options.reference(Some(&reference));
        repo.worktree("checked-out", &active, Some(&options))
            .unwrap();
        register_worktree(&dir, "checked-out", &active, "fixture").unwrap();
        let inspection = cleanup_temporary_fork_refs(&dir, false).unwrap();
        assert_eq!(
            inspection.iter().filter(|r| r.state == "eligible").count(),
            2
        );
        assert!(inspection
            .iter()
            .any(|r| r.reference.ends_with("checked-out")
                && r.state == "retained"
                && r.detail.contains("checked out")));
        write(&dir, "work.txt", "B");
        let (b, _) = create_root(&dir, "cli", "B", None).unwrap();
        let moved = git2::Oid::from_str(&b.id).unwrap();
        TEST_BEFORE_FORK_TEMP_CLEANUP.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |project| {
                Repository::open(project)
                    .unwrap()
                    .find_reference("refs/heads/stateroot-forktmp-owned")
                    .unwrap()
                    .set_target(moved, "concurrent human update")
                    .unwrap();
            }))
        });
        let applied = cleanup_temporary_fork_refs(&dir, true).unwrap();
        assert_eq!(applied.iter().filter(|r| r.state == "removed").count(), 1);
        assert!(applied.iter().any(|r| r.reference.ends_with("owned")
            && r.state == "retained"
            && r.detail.contains("target changed")));
        assert!(active.exists());
        assert_eq!(
            repo.refname_to_id("refs/heads/stateroot-forktmp-owned")
                .unwrap(),
            moved
        );
        for name in ["ambiguous", "modified", "checked-out", "orphan"] {
            assert_eq!(
                repo.refname_to_id(&format!("refs/heads/stateroot-forktmp-{name}"))
                    .unwrap(),
                target
            );
        }
        assert!(cleanup_temporary_fork_refs(&dir, true)
            .unwrap()
            .iter()
            .all(|r| r.state == "retained"));
        assert_eq!(latest_root(&dir).unwrap(), Some(b.id));
    }

    #[test]
    fn fork_worktree_snaps_chain_on_the_fork_ref_not_latest() {
        let (_tmp, dir) = project();
        let (_wt_tmp, wt, name, first, _plan) = forked_worktree(&dir);
        write(&wt, "src/lib.rs", "pub fn work() {}\n");
        let outcome = snap_if_changed(&wt, "codex", "auto: fork work", None).expect("fork snap");
        let SnapOutcome::Created(m, t) = outcome else {
            panic!("expected a root in the fork worktree");
        };
        // Parent is the fork tip (the original root), lineage is on the fork.
        assert_eq!(m.parents, vec![first.id.clone()]);
        assert_eq!(t.from_root, first.id);
        let repo = git2::Repository::open(&dir).expect("repo");
        let fork_tip = repo
            .refname_to_id(&format!("{FORKS_REF_PREFIX}{name}"))
            .expect("fork ref")
            .to_string();
        assert_eq!(fork_tip, m.id, "fork ref advanced to the fork snap");
        let latest = repo.refname_to_id(LATEST_REF).expect("latest").to_string();
        assert_eq!(latest, first.id, "trunk latest untouched by fork work");
        // And the trunk's next snap still chains on the trunk's latest.
        write(&dir, "src/other.rs", "fn other() {}\n");
        let outcome = snap_if_changed(&dir, "kimi", "auto: trunk work", None).expect("trunk snap");
        let SnapOutcome::Created(tm, _) = outcome else {
            panic!("expected a root on the trunk");
        };
        assert_eq!(tm.parents, vec![first.id.clone()]);
    }

    #[test]
    fn fork_lifecycle_parks_and_reopens_same_identity_with_evidence_and_current_exclusions() {
        let (_tmp, dir) = project();
        write_json(&dir.join(".stateroot/manifest.json"),&json!({"schema_version":local_store::SCHEMA_MANIFEST_V1,"project_id":"lifecycle-fixture"})).unwrap();
        write(&dir, "work.txt", "base");
        write(&dir, "secret.txt", "historical bytes");
        let (base, _) = create_root(&dir, "cli", "base", None).unwrap();
        let plan =
            crate::plans::record(&dir, "retained work", "cli", None, "# Retained work\n").unwrap();
        crate::plans::transition(&dir, &plan.id, crate::plans::PlanStatus::Approved).unwrap();
        let (name, _) = fork_root(&dir, &base.id, Some("recoverable"), "cli").unwrap();
        let path = managed_worktree_path(&dir, &name).unwrap();
        fork_materialize(&dir, &name, &path, Some(&plan.id)).unwrap();
        let owner = Repository::open(&dir).unwrap();
        let index = std::fs::read(owner.path().join("index")).ok();
        let branches = owner.references_glob("refs/heads/*").unwrap().count();
        write(&path, "work.txt", "late unsnapped work");
        write(&path, ".stateroot/memories/MEMORY.md", "retained decision");
        write(
            &path,
            ".stateroot/skills/example/SKILL.md",
            "---\nname: example\ndescription: Retained procedure\n---\nUse checked results.\n",
        );
        write(
            &path,
            ".stateroot/local/sessions/fixture.jsonl",
            "native evidence with original cwd\n",
        );
        write(
            &path,
            ".stateroot/local/private-note.txt",
            "local bytes survive retirement",
        );
        assert_eq!(
            retained_storage_owner(&path).unwrap(),
            dir.canonicalize().unwrap()
        );
        assert_eq!(
            repository_owner(&path).unwrap(),
            path,
            "storage must not redirect execution authority"
        );
        let observation =
            crate::verification::start(&path, &plan.id, "cli", &["fixture".into()]).unwrap();
        let output = crate::verification::output_directory(&path).unwrap();
        let expected_output = dir.join(".stateroot/local/verification");
        std::fs::create_dir_all(&expected_output).unwrap();
        assert_eq!(
            output.canonicalize().unwrap(),
            expected_output.canonicalize().unwrap()
        );
        let stdout = output.join(format!("{}.stdout", observation.id));
        let stderr = output.join(format!("{}.stderr", observation.id));
        let legacy = path.join(".stateroot/local/verification");
        std::fs::create_dir_all(&legacy).unwrap();
        let legacy_stdout = legacy.join(format!("{}.stdout", observation.id));
        let legacy_stderr = legacy.join(format!("{}.stderr", observation.id));
        std::fs::write(&legacy_stdout, "actual fixture output").unwrap();
        std::fs::write(&legacy_stderr, "").unwrap();
        let digests = [&legacy_stdout, &legacy_stderr]
            .map(|path| crate::verification::output_digest(path).unwrap())
            .to_vec();
        let observation =
            crate::verification::finish(&path, observation, Some(0), None, digests).unwrap();
        let parked = park_fork(&dir, &name).unwrap();
        assert_eq!(parked["state"], "parked");
        assert!(!path.exists());
        assert_eq!(
            std::fs::read_to_string(&stdout).unwrap(),
            "actual fixture output"
        );
        assert!(std::fs::read(&stderr).unwrap().is_empty());
        let retained = PathBuf::from(parked["retention"]["directory"].as_str().unwrap());
        assert_eq!(
            get_root(&dir, parked["root"].as_str().unwrap())
                .unwrap()
                .metadata_status,
            "recorded"
        );
        assert!(get_transition(
            &dir,
            parked["retention"]["manifest"]["transition"]
                .as_str()
                .unwrap()
        )
        .is_ok());
        assert_eq!(
            std::fs::read_to_string(retained.join("local/private-note.txt")).unwrap(),
            "local bytes survive retirement"
        );
        // Crash cut: directory/registration removal committed, but the final
        // lifecycle annotation did not. Retry must finish the same closure.
        update_fork_record(&dir, &name, |value| {
            value["lifecycle"]["state"] = json!("closing")
        })
        .unwrap();
        assert_eq!(
            park_fork(&dir, &name).unwrap()["root"],
            parked["root"],
            "park retry is idempotent"
        );
        merge_forks(&dir, std::slice::from_ref(&name), "cli").unwrap();
        assert!(cleanup_merged_forks(&dir, std::slice::from_ref(&name)).unwrap()[0].cleaned);
        assert_eq!(
            fork_lifecycle(&dir, &name).unwrap()["state"],
            "retired",
            "a parked fork can integrate and retire without reopening"
        );
        let meta_path = crate::plans::plans_dir(&dir).join(format!("{}.json", plan.id));
        let original_meta: Value =
            serde_json::from_slice(&std::fs::read(&meta_path).unwrap()).unwrap();
        let mut conflicting = original_meta.clone();
        conflicting["claimed_by"]["fork"] = json!("another-owner");
        write_json(&meta_path, &conflicting).unwrap();
        assert!(reopen_fork(&dir, &name, None, Some(&plan.id)).is_err());
        assert!(!path.exists());
        write_json(&meta_path, &original_meta).unwrap();
        let reopened = reopen_fork(&dir, &name, None, Some(&plan.id)).unwrap();
        assert_eq!(reopened["fork"], name);
        assert_eq!(reopened["state"], "active");
        assert_eq!(
            local_store::fork_context(&path).unwrap().plan.as_deref(),
            Some(plan.id.as_str())
        );
        assert_eq!(
            std::fs::read_to_string(path.join("work.txt")).unwrap(),
            "late unsnapped work"
        );
        assert_eq!(
            std::fs::read_to_string(path.join(".stateroot/memories/MEMORY.md")).unwrap(),
            "retained decision"
        );
        assert!(path.join(".stateroot/skills/example/SKILL.md").is_file());
        assert_eq!(
            std::fs::read_to_string(path.join(".stateroot/local/sessions/fixture.jsonl")).unwrap(),
            "native evidence with original cwd\n"
        );
        crate::verification::load(&path, &observation.id).unwrap();
        assert!(reopen_fork(&dir, &name, None, Some("other-plan")).is_err());
        crate::plans::complete(
            &dir,
            &plan.id,
            "fixture history complete",
            "cli",
            parked["root"].as_str().map(str::to_owned),
        )
        .unwrap();
        park_fork(&dir, &name).unwrap();
        write(&dir, ".gitignore", "secret.txt\n");
        let historical = reopen_fork(&dir, &name, None, None).unwrap();
        assert_eq!(historical["fork"], name);
        assert!(!path.join("secret.txt").exists());
        assert_eq!(
            crate::plans::load(&path, &plan.id).unwrap().0.status(),
            crate::plans::PlanStatus::Done
        );
        assert!(get_root(&dir, &base.id).is_ok());
        assert!(
            crate::verification::validate(&path, &plan.id, &observation.id).is_err(),
            "historical observation must not authorize reopened changed inputs"
        );
        assert_eq!(
            owner.references_glob("refs/heads/*").unwrap().count(),
            branches
        );
        assert_eq!(std::fs::read(owner.path().join("index")).ok(), index);
    }

    #[test]
    fn fork_reopen_preserves_unmerged_completion_and_partial_reopen_history() {
        let (_tmp, dir) = project();
        write_json(
            &dir.join(".stateroot/manifest.json"),
            &json!({
                "schema_version": local_store::SCHEMA_MANIFEST_V1,
                "project_id": "reopen-completion"
            }),
        )
        .unwrap();
        write(&dir, "work.txt", "base");
        let plan = crate::plans::record(&dir, "fork work", "cli", None, "# Fork work\n").unwrap();
        crate::plans::transition(&dir, &plan.id, crate::plans::PlanStatus::Approved).unwrap();
        let (base, _) = create_root(&dir, "cli", "base", None).unwrap();
        let (name, _) = fork_root(&dir, &base.id, Some("completed-unmerged"), "cli").unwrap();
        let path = managed_worktree_path(&dir, &name).unwrap();
        fork_materialize(&dir, &name, &path, Some(&plan.id)).unwrap();
        let completed =
            crate::plans::complete(&path, &plan.id, "fork work checked", "cli", None).unwrap();
        park_fork(&dir, &name).unwrap();
        assert_eq!(
            crate::plans::load(&dir, &plan.id).unwrap().0.status(),
            crate::plans::PlanStatus::Approved
        );
        reopen_fork(&dir, &name, None, None).unwrap();
        let restored = crate::plans::load(&path, &plan.id).unwrap().0;
        assert_eq!(
            serde_json::to_value(restored).unwrap(),
            serde_json::to_value(&completed).unwrap()
        );
        // Retry the recovery branch after checkout creation committed.
        update_fork_record(&dir, &name, |value| {
            value["lifecycle"]["state"] = json!("opening")
        })
        .unwrap();
        reopen_fork(&dir, &name, None, None).unwrap();
        let restored = crate::plans::load(&path, &plan.id).unwrap().0;
        assert_eq!(
            serde_json::to_value(restored).unwrap(),
            serde_json::to_value(completed).unwrap()
        );
    }

    #[test]
    fn fork_lifecycle_preserves_unmerged_ignored_active_and_interrupted_work() {
        if std::env::var("STATEROOT_TEST_VERIFY_LEASE_CHILD").as_deref() == Ok("wait") {
            use std::io::Read;
            let mut input = Vec::new();
            std::io::stdin().read_to_end(&mut input).unwrap();
            return;
        }
        let _hooks = TestCleanupHooks;
        let (_tmp, dir) = project();
        write_json(&dir.join(".stateroot/manifest.json"),&json!({"schema_version":local_store::SCHEMA_MANIFEST_V1,"project_id":"retirement-failures"})).unwrap();
        write(&dir, "work.txt", "base");
        let (base, _) = create_root(&dir, "cli", "base", None).unwrap();
        let (name, _) = fork_root(&dir, &base.id, Some("preserved"), "cli").unwrap();
        let path = managed_worktree_path(&dir, &name).unwrap();
        fork_materialize(&dir, &name, &path, None).unwrap();
        write(&path, "work.txt", "unmerged");
        create_root(&path, "cli", "fork work", None).unwrap();
        let unmerged = cleanup_merged_forks(&dir, std::slice::from_ref(&name)).unwrap();
        assert!(!unmerged[0].cleaned);
        assert!(unmerged[0]
            .pending
            .as_deref()
            .unwrap()
            .contains("not merged"));
        merge_forks(&dir, std::slice::from_ref(&name), "cli").unwrap();
        write(&path, "work.txt", "late source after integration");
        let edited = cleanup_merged_forks(&dir, std::slice::from_ref(&name)).unwrap();
        assert!(!edited[0].cleaned);
        assert_eq!(
            std::fs::read_to_string(path.join("work.txt")).unwrap(),
            "late source after integration"
        );
        let live_bytes = std::fs::read(path.join("work.txt")).unwrap();
        TEST_BEFORE_FORK_CLOSE_GUARDS.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |checkout| {
                write(checkout, "work.txt", "staged-only value");
                let repo = Repository::open(checkout).unwrap();
                let mut index = repo.index().unwrap();
                index.add_path(Path::new("work.txt")).unwrap();
                index.write().unwrap();
                std::fs::write(checkout.join("work.txt"), live_bytes).unwrap();
            }))
        });
        assert!(park_fork(&dir, &name)
            .unwrap_err()
            .to_string()
            .contains("staged"));
        let repo = Repository::open(&path).unwrap();
        let mut staged = repo.index().unwrap();
        assert_eq!(
            repo.find_blob(staged.get_path(Path::new("work.txt"), 0).unwrap().id)
                .unwrap()
                .content(),
            b"staged-only value"
        );
        staged
            .read_tree(&repo.head().unwrap().peel_to_tree().unwrap())
            .unwrap();
        staged.write().unwrap();
        drop(staged);
        drop(repo);
        for relative in [
            ".stateroot/spool/segments/orphan.lock",
            ".stateroot/spool/current.lock.guard",
        ] {
            write(&path, relative, "unowned lock-shaped valuable bytes");
            assert!(park_fork(&dir, &name).is_err());
            assert_eq!(
                std::fs::read_to_string(path.join(relative)).unwrap(),
                "unowned lock-shaped valuable bytes"
            );
            std::fs::remove_file(path.join(relative)).unwrap();
        }
        write(&path, ".gitignore", "valuable.local\n");
        write(&path, "valuable.local", "private valuable work");
        assert!(park_fork(&dir, &name)
            .unwrap_err()
            .to_string()
            .contains("ignored"));
        assert_eq!(
            std::fs::read_to_string(path.join("valuable.local")).unwrap(),
            "private valuable work"
        );
        std::fs::remove_file(path.join("valuable.local")).unwrap();
        let worker = dir.join(".stateroot/delegations/worker.json");
        std::fs::create_dir_all(worker.parent().unwrap()).unwrap();
        for namespace in [
            "foreign-unknown".to_string(),
            crate::delegation_status::process_namespace().unwrap(),
        ] {
            let mut activity = json!({"schema_version":crate::delegation_status::SCHEMA_V2,"id":"worker","fork_id":name,"status":"running","pid":std::process::id(),"process_namespace":namespace});
            if namespace == "foreign-unknown" {
                activity.as_object_mut().unwrap().remove("fork_id");
                let key = crate::path_identity::normalize_host_path(&path.to_string_lossy());
                activity["worktree"] = json!(if key.as_bytes().get(1) == Some(&b':') {
                    key.to_ascii_uppercase()
                } else {
                    format!("\\\\wsl$\\Fixture{}", key.replace('/', "\\"))
                });
            }
            write_json(&worker, &activity).unwrap();
            assert!(park_fork(&dir, &name)
                .unwrap_err()
                .to_string()
                .contains("worker"));
            assert!(path.exists());
        }
        std::fs::remove_file(worker).unwrap();
        // Real unmanaged commands remain protected even while preparing an
        // observation, before started JSON exists; independent IDs coexist.
        let command_plan = crate::plans::record(
            &path,
            "unmanaged verification",
            "cli",
            None,
            "# Command lease\n",
        )
        .unwrap();
        let executable = std::env::current_exe().unwrap();
        let argv = vec![
            executable.to_string_lossy().into_owned(),
            "--exact".into(),
            "roots::tests::fork_lifecycle_preserves_unmerged_ignored_active_and_interrupted_work"
                .into(),
        ];
        let mut commands = Vec::new();
        for _ in 0..2 {
            let admission = fork_operation_guard(&dir, &name).unwrap();
            validate_fork_execution(&dir, &name, &path).unwrap();
            let (id, lease) =
                crate::verification::reserve_command(&path, &command_plan.id, &argv).unwrap();
            let output = crate::build_storage::prepare_execution(&dir, &path, &id);
            assert!(
                output.environment().is_empty(),
                "fixture has no Cargo manifest; cache is unmanaged"
            );
            drop(admission);
            let child = std::process::Command::new(&executable)
                .args(&argv[1..])
                .env("STATEROOT_TEST_VERIFY_LEASE_CHILD", "wait")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            commands.push((id, lease, output, child));
        }
        while let Some((id, lease, output, mut child)) = commands.pop() {
            assert!(
                child.try_wait().unwrap().is_none(),
                "real non-Cargo command is still running"
            );
            assert!(park_fork(&dir, &name)
                .unwrap_err()
                .to_string()
                .contains("verification command"));
            assert_eq!(
                std::fs::read_to_string(path.join("work.txt")).unwrap(),
                "late source after integration"
            );
            let observed =
                crate::verification::start_reserved(&path, &command_plan.id, "cli", &argv, &id)
                    .unwrap();
            drop(child.stdin.take());
            let status = child.wait().unwrap();
            assert!(status.success());
            crate::verification::finish(&path, observed, status.code(), None, Vec::new()).unwrap();
            output.finish();
            drop(lease);
        }
        let unknown = format!("v_{}", uuid::Uuid::now_v7());
        let unknown_lease = path
            .join(".stateroot/local/locks")
            .join(format!("verification-command-{unknown}.lock"));
        write_json(&unknown_lease,&json!({"pid":std::process::id(),"token":"foreign-command","acquired_at":local_store::now_rfc3339(),"namespace":"foreign-unknown"})).unwrap();
        let held = std::fs::read(&unknown_lease).unwrap();
        assert!(park_fork(&dir, &name).is_err());
        assert_eq!(std::fs::read(&unknown_lease).unwrap(), held);
        std::fs::remove_file(unknown_lease).unwrap();
        TEST_BEFORE_FORK_RETIREMENT.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(|checkout| {
                write(checkout, "work.txt", "write at deletion boundary")
            }))
        });
        assert!(park_fork(&dir, &name)
            .unwrap_err()
            .to_string()
            .contains("late write"));
        assert_eq!(
            std::fs::read_to_string(path.join("work.txt")).unwrap(),
            "write at deletion boundary"
        );
        write(
            &path,
            ".stateroot/local/sessions/evidence.jsonl",
            "raw evidence",
        );
        TEST_CLEANUP_FORCE_ERR.with(|value| value.set(true));
        assert!(park_fork(&dir, &name).is_err());
        let interrupted = fork_lifecycle(&dir, &name).unwrap();
        assert_eq!(interrupted["state"], "closing");
        let retained = PathBuf::from(interrupted["retention"]["directory"].as_str().unwrap());
        assert_eq!(
            std::fs::read_to_string(retained.join("local/sessions/evidence.jsonl")).unwrap(),
            "raw evidence"
        );
        TEST_CLEANUP_FORCE_ERR.with(|value| value.set(false));
        reopen_fork(&dir, &name, None, None).unwrap();
        assert_eq!(
            std::fs::read_to_string(path.join("work.txt")).unwrap(),
            "write at deletion boundary"
        );
        assert_eq!(
            std::fs::read_to_string(path.join(".stateroot/local/sessions/evidence.jsonl")).unwrap(),
            "raw evidence"
        );
        let checkout = Repository::open(&path).unwrap();
        checkout
            .set_head_detached(base.id.parse().unwrap())
            .unwrap();
        drop(checkout);
        std::fs::remove_dir_all(&path).unwrap();
        assert!(park_fork(&dir, &name)
            .unwrap_err()
            .to_string()
            .contains("Git HEAD"));
        assert!(
            Repository::open(&dir).unwrap().find_worktree(&name).is_ok(),
            "missing-cwd cleanup must retain independently moved Git history"
        );
        assert!(get_root(&dir, &base.id).is_ok());
    }

    #[test]
    fn stateroot_worktrees_dir_never_enters_a_tree() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        create_root(&dir, "cli", "first", None).expect("snap");
        write(&dir, ".stateroot/worktrees/nested-checkout.txt", "bloat\n");
        write(
            &dir,
            ".stateroot/local/worktrees/fork/nested-checkout.txt",
            "bloat\n",
        );
        write(&dir, "src/main.rs", "fn main() { println!(\"hi\"); }\n");
        let outcome = snap_if_changed(&dir, "cli", "auto", None).expect("snap2");
        let SnapOutcome::Created(m, _) = outcome else {
            panic!("expected a new root");
        };
        let repo = git2::Repository::open(&dir).expect("repo");
        let tree = repo
            .find_commit(m.id.parse().expect("oid"))
            .expect("commit")
            .tree()
            .expect("tree");
        assert!(
            tree.get_path(Path::new(".stateroot/worktrees")).is_err(),
            "nested worktree content entered the tree"
        );
        assert!(tree.get_path(Path::new(".stateroot/local")).is_err());
    }

    // -- WS5 batch B: merge -------------------------------------------------

    fn git_force_track(dir: &Path, rel: &str) {
        let repo = git2::Repository::open(dir).expect("repo");
        let mut index = repo.index().expect("index");
        index
            .add_path(Path::new(rel))
            .unwrap_or_else(|err| panic!("stage {}: {err}", rel));
        index.write().expect("write index");
    }

    fn index_entries(dir: &Path) -> Vec<(String, git2::Oid, u16)> {
        let repo = git2::Repository::open(dir).expect("repo");
        let index = repo.index().expect("index");
        (0..index.len())
            .filter_map(|i| {
                let entry = index.get(i)?;
                Some((
                    String::from_utf8_lossy(&entry.path).into_owned(),
                    entry.id,
                    entry.flags,
                ))
            })
            .collect()
    }

    fn fork_cleanup_pending(dir: &Path, name: &str) -> Option<String> {
        let text = std::fs::read_to_string(fork_record_path(dir, name)).ok()?;
        let value: Value = serde_json::from_str(&text).ok()?;
        value
            .get("cleanup_pending")
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    /// Resets this test thread's injected cleanup/snapshot hooks on drop.
    /// The hooks are thread-locals precisely so parallel tests can never
    /// observe each other's injected budgets or failures.
    struct TestCleanupHooks;
    impl Drop for TestCleanupHooks {
        fn drop(&mut self) {
            TEST_CLEANUP_BUDGET_MS.with(|c| c.set(0));
            TEST_CLEANUP_SLEEP_MS.with(|c| c.set(0));
            TEST_CLEANUP_FORCE_ERR.with(|c| c.set(false));
            TEST_BEFORE_CLEANUP_PATH_LOCK.with(|slot| {
                slot.borrow_mut().take();
            });
            TEST_CLEANUP_WORKER_PAUSE.with(|slot| {
                slot.borrow_mut().take();
            });
            TEST_AUTO_SNAPSHOT_ENTRY_LIMIT.with(|c| c.set(0));
            TEST_CHECKOUT_ABORT_AFTER_UPDATES.with(|c| c.set(0));
            TEST_BEFORE_ROOT_PUBLICATION.with(|slot| {
                slot.borrow_mut().take();
            });
            TEST_BEFORE_LIVE_REBUILD.with(|slot| {
                slot.borrow_mut().take();
            });
        }
    }

    /// Fork from `root_id`, materialize, write `file`, snap, return the fork tip.
    fn fork_with_change(
        dir: &Path,
        root_id: &str,
        name: &str,
        file: &str,
        content: &str,
    ) -> (tempfile::TempDir, String) {
        let (fork_name, _) = fork_root(dir, root_id, Some(name), "cli").expect("fork");
        let wt_tmp = tempfile::tempdir().expect("wt tmp");
        let wt = wt_tmp.path().join("checkout");
        fork_materialize(dir, &fork_name, &wt, None).expect("materialize");
        write(&wt, file, content);
        let outcome = snap_if_changed(&wt, "codex", "auto: fork work", None).expect("fork snap");
        let SnapOutcome::Created(m, _) = outcome else {
            panic!("expected a root in fork {name}");
        };
        (wt_tmp, m.id)
    }

    #[test]
    fn merge_folds_two_forks_into_one_multi_parent_root() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        let (_wa, tip_a) =
            fork_with_change(&dir, &first.id, "fork-a", "src/lib_a.rs", "pub fn a() {}\n");
        let (_wb, tip_b) =
            fork_with_change(&dir, &first.id, "fork-b", "src/lib_b.rs", "pub fn b() {}\n");

        let (manifest, transition, merged) =
            merge_forks(&dir, &["fork-a".to_string(), "fork-b".to_string()], "kimi")
                .expect("merge");
        assert_eq!(merged.len(), 2);
        assert_eq!(
            manifest.parents,
            vec![first.id.clone(), tip_a.clone(), tip_b.clone()],
            "one merge root with trunk + both fork tips as parents"
        );
        assert_eq!(transition.kind, "merge");
        let repo = git2::Repository::open(&dir).expect("repo");
        let tree = repo
            .find_commit(manifest.id.parse().expect("oid"))
            .expect("commit")
            .tree()
            .expect("tree");
        assert!(
            tree.get_path(Path::new("src/lib_a.rs")).is_ok(),
            "fork-a work missing"
        );
        assert!(
            tree.get_path(Path::new("src/lib_b.rs")).is_ok(),
            "fork-b work missing"
        );
        assert!(
            tree.get_path(Path::new("src/main.rs")).is_ok(),
            "trunk file lost"
        );
        let latest = repo.refname_to_id(LATEST_REF).expect("latest").to_string();
        assert_eq!(latest, manifest.id, "trunk advanced to the merge root");
        // Fork refs stay as history.
        assert_eq!(
            repo.refname_to_id(&format!("{FORKS_REF_PREFIX}fork-a"))
                .expect("fork-a ref")
                .to_string(),
            tip_a
        );
    }

    #[test]
    fn stage_reviewed_state_then_source_conflict_without_publication_and_seal() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "base\n");
        write(
            &dir,
            ".stateroot/rules/index.json",
            "{\"value\":\"base\"}\n",
        );
        let (base, _) = create_root(&dir, "cli", "base", None).unwrap();
        let (left, _) = fork_with_change(&dir, &base.id, "stage-left", "src/left.rs", "left\n");
        let left_dir = left.path().join("checkout");
        write(
            &left_dir,
            ".stateroot/rules/index.json",
            "{\"value\":\"child\"}\n",
        );
        let (left_tip, _) = create_root(&left_dir, "cli", "left state", None).unwrap();
        let (_right, right_tip) =
            fork_with_change(&dir, &base.id, "stage-right", "src/main.rs", "right\n");
        write(&dir, "src/main.rs", "parent\n");
        write(
            &dir,
            ".stateroot/rules/index.json",
            "{\"value\":\"parent\"}\n",
        );
        let (trunk, _) = create_root(&dir, "cli", "parent", None).unwrap();
        let attempt =
            prepare_merge_attempt(&dir, &["stage-left".into(), "stage-right".into()], "codex")
                .unwrap();
        assert_eq!(attempt.conflicts[0].path, ".stateroot/rules/index.json");
        let candidate = PathBuf::from(attempt.worktree.as_ref().unwrap());
        write(
            &candidate,
            "src/agent-added.rs",
            "authored before staging\n",
        );
        let repo = ensure_repo(&dir).unwrap();
        let index_before = index_entries(&dir);
        let head_before = repo
            .find_reference("HEAD")
            .unwrap()
            .symbolic_target()
            .map(str::to_owned);
        let unknown =
            stage_merge_attempt(&dir, &attempt.id, &["src/not-reported.rs".into()]).unwrap_err();
        assert!(unknown.to_string().contains("unreported"));
        let staged =
            stage_merge_attempt(&dir, &attempt.id, &[".stateroot/rules/index.json".into()])
                .unwrap();
        assert_eq!(staged.state, "attention");
        assert_eq!(staged.pending_forks[0].name, "stage-right");
        assert_eq!(staged.conflicts[0].path, "src/main.rs");
        assert_eq!(
            std::fs::read_to_string(candidate.join(".stateroot/rules/index.json")).unwrap(),
            "{\"value\":\"parent\"}\n"
        );
        assert_eq!(
            std::fs::read_to_string(candidate.join("src/agent-added.rs")).unwrap(),
            "authored before staging\n"
        );
        assert_eq!(
            repo.refname_to_id(LATEST_REF).unwrap().to_string(),
            trunk.id
        );
        assert_eq!(
            repo.refname_to_id(&format!("{FORKS_REF_PREFIX}stage-left"))
                .unwrap()
                .to_string(),
            left_tip.id
        );
        assert_eq!(
            repo.refname_to_id(&format!("{FORKS_REF_PREFIX}stage-right"))
                .unwrap()
                .to_string(),
            right_tip
        );
        assert_eq!(index_entries(&dir), index_before);
        assert_eq!(
            repo.find_reference("HEAD")
                .unwrap()
                .symbolic_target()
                .map(str::to_owned),
            head_before
        );
        let unresolved = stage_merge_attempt(&dir, &attempt.id, &[]).unwrap();
        assert_eq!(unresolved.state, "attention");
        assert_eq!(unresolved.conflicts.len(), 1);
        write(&candidate, "src/main.rs", "parent and right reviewed\n");
        let sealed = stage_merge_attempt(&dir, &attempt.id, &[]).unwrap();
        assert_eq!(sealed.state, "staged");
        assert!(sealed.pending_forks.is_empty());
        assert!(sealed.staged_tree.is_some());
        write(
            &candidate,
            "src/agent-added.rs",
            "intentional later integration\n",
        );
        let error = continue_merge_attempt(&dir, &attempt.id, &[]).unwrap_err();
        assert!(error.to_string().contains("sealed"));
        assert_eq!(
            repo.refname_to_id(LATEST_REF).unwrap().to_string(),
            trunk.id
        );
        let resealed = stage_merge_attempt(&dir, &attempt.id, &[]).unwrap();
        assert_ne!(sealed.staged_tree, resealed.staged_tree);
        let (root, transition, merged) =
            continue_merge_attempt(&dir, &attempt.id, &["actual candidate gates".into()]).unwrap();
        assert_eq!(merged.len(), 2);
        assert_eq!(
            transition.evidence["staged_tree"],
            resealed.staged_tree.unwrap()
        );
        let tree = repo
            .find_commit(root.id.parse().unwrap())
            .unwrap()
            .tree()
            .unwrap();
        let blob = repo
            .find_blob(tree.get_path(Path::new("src/agent-added.rs")).unwrap().id())
            .unwrap();
        assert_eq!(blob.content(), b"intentional later integration\n");
        assert_eq!(
            std::fs::read_to_string(dir.join("src/main.rs")).unwrap(),
            "parent and right reviewed\n"
        );
    }

    #[test]
    fn stage_frozen_ref_drift_fails_before_candidate_changes() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "base\n");
        let (base, _) = create_root(&dir, "cli", "base", None).unwrap();
        let (_left, left_tip) =
            fork_with_change(&dir, &base.id, "stage-a", "src/main.rs", "left\n");
        let (_right, _) = fork_with_change(&dir, &base.id, "stage-b", "src/main.rs", "right\n");
        let attempt =
            prepare_merge_attempt(&dir, &["stage-a".into(), "stage-b".into()], "codex").unwrap();
        let candidate = PathBuf::from(attempt.worktree.as_ref().unwrap());
        let before = std::fs::read(candidate.join("src/main.rs")).unwrap();
        let repo = ensure_repo(&dir).unwrap();
        repo.reference(
            &format!("{FORKS_REF_PREFIX}stage-b"),
            left_tip.parse().unwrap(),
            true,
            "test drift",
        )
        .unwrap();
        let error = stage_merge_attempt(&dir, &attempt.id, &["src/main.rs".into()]).unwrap_err();
        assert!(error.to_string().contains("stale"));
        assert_eq!(
            std::fs::read(candidate.join("src/main.rs")).unwrap(),
            before
        );
        assert_eq!(repo.refname_to_id(LATEST_REF).unwrap().to_string(), base.id);
    }

    #[test]
    fn stage_keep_main_retains_live_operational_bytes_and_rejects_drift() {
        let (_tmp, dir) = project();
        let paths = [
            ".stateroot/ingest-gov.json",
            ".stateroot/plan-bindings/kimi-code/session_31160a87-5565-42b3-9133-1c00c498e94b.json",
            ".stateroot/plan-bindings/kimi-code/session_6df31719-083c-4da6-8717-60071b236a77.json",
            ".stateroot/plan-bindings/kimi-code/session_6e0c7220-6465-4205-8fb4-2fe028a4427a.json",
            ".stateroot/spool/acknowledgements/01a11f59-3060-7cf1-9afd-adc8c5f00502.json",
            ".stateroot/spool/acknowledgements/01a11f59-3cbd-7fa3-80b2-0c44fa71d71c.json",
            ".stateroot/plans/plan_2026-11-08T03-51-24Z_n6a-recoverable-fork-lifecycle.json",
            ".stateroot/outbox.jsonl",
            ".stateroot/first-run.json",
        ];
        write(&dir, "src/main.rs", "base\n");
        for path in paths {
            write(&dir, path, "{\"fixture\":\"base\"}\n");
        }
        let (base, _) = create_root(&dir, "cli", "base", None).unwrap();
        let (fork, _) = fork_with_change(&dir, &base.id, "keep-main", "src/new.rs", "child\n");
        let branch = fork.path().join("checkout");
        for path in paths {
            write(&branch, path, "{\"fixture\":\"child\"}\n");
        }
        let (child, _) = create_root(&branch, "cli", "child controls", None).unwrap();
        let attempt = prepare_merge_attempt(&dir, &["keep-main".into()], "codex").unwrap();
        assert!(
            attempt
                .conflicts
                .iter()
                .all(|entry| paths[4..7].contains(&entry.path.as_str())),
            "only altered immutable identities require a decision"
        );
        let selections: Vec<_> = paths[4..6].iter().map(|path| path.to_string()).collect();
        let staged = stage_merge_attempt(&dir, &attempt.id, &selections).unwrap();
        let candidate = PathBuf::from(staged.worktree.as_ref().unwrap());
        for path in &paths[7..] {
            assert_eq!(
                std::fs::read_to_string(candidate.join(path)).unwrap(),
                "{\"fixture\":\"base\"}\n"
            );
        }
        // Normal ownership needs no keep-main choices. This legacy escape
        // hatch is exercised only for an explicitly edited candidate.
        for path in paths {
            write(&candidate, path, "{\"fixture\":\"operator candidate\"}\n");
        }
        let blocked = stage_merge_attempt(&dir, &attempt.id, &[]).unwrap();
        assert_eq!(
            blocked.publication_blockers,
            [paths[4].to_string(), paths[5].to_string()]
        );
        assert_eq!(blocked.state, "attention");
        let repo = ensure_repo(&dir).unwrap();
        let initial_candidate = build_tree(&repo, &candidate).unwrap().tree;
        for invalid in [
            "src/new.rs",
            ".stateroot/outbox.jsonl.backup",
            ".stateroot/first-run.json/../other.json",
            ".stateroot/project/state.json",
            ".stateroot/ingest-gov.json/../other.json",
            ".stateroot/spool/acknowledgements/*.json",
            ".stateroot/plan-bindings/kimi-code/session_not-a-uuid.json",
            ".stateroot/spool/acknowledgements/00000000-0000-0000-0000-000000000000.json",
            ".stateroot/plans/MEMORY.json",
            ".stateroot/plans/plan_.json",
            ".stateroot/plans/plan_*.json",
            ".stateroot/plans/plan_unsafe.json.json",
            ".stateroot/plans/plan_unsafe.md",
            ".stateroot/plans/plan_unsafe/other.json",
            ".stateroot/plans/plan_../other.json",
            ".stateroot/plans/verification/v_31160a87-5565-42b3-9133-1c00c498e94b.started.json",
        ] {
            assert!(
                stage_merge_attempt_retaining_main(&dir, &attempt.id, &[], &[invalid.into()])
                    .is_err(),
                "invalid selection: {invalid}"
            );
            assert_eq!(
                build_tree(&repo, &candidate).unwrap().tree,
                initial_candidate
            );
        }
        assert!(continue_merge_attempt(&dir, &attempt.id, &[]).is_err());
        assert!(!dir.join("src/new.rs").exists());
        for path in paths {
            write(&dir, path, "{\"fixture\":\"live main\"}\n");
        }
        std::fs::remove_file(dir.join(paths[2])).unwrap();
        let selections = paths.map(String::from).to_vec();
        let retained =
            stage_merge_attempt_retaining_main(&dir, &attempt.id, &[], &selections).unwrap();
        assert_eq!(retained.retained_main_paths.len(), paths.len());
        for path in paths {
            assert_eq!(
                std::fs::read(candidate.join(path)).ok(),
                std::fs::read(dir.join(path)).ok()
            );
        }
        assert!(retained
            .retained_main_paths
            .iter()
            .any(|selection| selection.path == paths[2]
                && selection.blob.is_none()
                && selection.mode.is_none()));
        write(&dir, paths[2], "{\"fixture\":\"late creation\"}\n");
        assert!(continue_merge_attempt(&dir, &attempt.id, &[])
            .unwrap_err()
            .to_string()
            .contains("retained main path"));
        assert!(!dir.join("src/new.rs").exists());
        std::fs::remove_file(dir.join(paths[2])).unwrap();
        write(&dir, paths[0], "{\"fixture\":\"late main\"}\n");
        let error = continue_merge_attempt(&dir, &attempt.id, &[]).unwrap_err();
        assert!(error.to_string().contains("retained main path"), "{error}");
        assert_eq!(repo.refname_to_id(LATEST_REF).unwrap().to_string(), base.id);
        assert!(!dir.join("src/new.rs").exists());
        assert!(stage_merge_attempt(&dir, &attempt.id, &[]).is_err());
        let sealed =
            stage_merge_attempt_retaining_main(&dir, &attempt.id, &[], &[paths[0].into()]).unwrap();
        let before_index = std::fs::read(repo.path().join("index")).ok();
        TEST_BEFORE_ROOT_PUBLICATION.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |project| {
                write(project, paths[1], "{\"fixture\":\"during publication\"}\n");
                write(
                    project,
                    paths[2],
                    "{\"fixture\":\"created during publication\"}\n",
                );
            }));
        });
        let (merged, receipt, _) = continue_merge_attempt(&dir, &attempt.id, &[]).unwrap();
        assert!(merged.parents.contains(&child.id));
        assert_eq!(receipt.evidence["staged_tree"], sealed.staged_tree.unwrap());
        assert_eq!(
            receipt.evidence["retained_main_paths"]
                .as_array()
                .unwrap()
                .len(),
            paths.len()
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("src/new.rs")).unwrap(),
            "child\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join(paths[0])).unwrap(),
            "{\"fixture\":\"late main\"}\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join(paths[1])).unwrap(),
            "{\"fixture\":\"during publication\"}\n"
        );
        let published = repo
            .find_commit(merged.id.parse().unwrap())
            .unwrap()
            .tree()
            .unwrap();
        assert_eq!(
            repo.find_blob(published.get_path(Path::new(paths[1])).unwrap().id())
                .unwrap()
                .content(),
            b"{\"fixture\":\"during publication\"}\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join(paths[2])).unwrap(),
            "{\"fixture\":\"created during publication\"}\n"
        );
        assert_eq!(
            repo.find_blob(published.get_path(Path::new(paths[2])).unwrap().id())
                .unwrap()
                .content(),
            b"{\"fixture\":\"created during publication\"}\n"
        );
        for path in &paths[3..] {
            assert_eq!(
                std::fs::read_to_string(dir.join(path)).unwrap(),
                "{\"fixture\":\"live main\"}\n"
            );
        }
        assert_eq!(std::fs::read(repo.path().join("index")).ok(), before_index);
        assert_eq!(
            repo.refname_to_id(&format!("{FORKS_REF_PREFIX}keep-main"))
                .unwrap()
                .to_string(),
            child.id
        );
        let child_tree = repo
            .find_commit(child.id.parse().unwrap())
            .unwrap()
            .tree()
            .unwrap();
        assert_eq!(
            repo.find_blob(child_tree.get_path(Path::new(paths[0])).unwrap().id())
                .unwrap()
                .content(),
            b"{\"fixture\":\"child\"}\n"
        );
    }

    #[test]
    fn keep_main_checkout_and_rollback_never_write_selected_live_paths() {
        let (_tmp, dir) = project();
        let path = ".stateroot/ingest-gov.json";
        write(&dir, path, "{\"fixture\":\"selected\"}\n");
        write(&dir, "src/main.rs", "base\n");
        let repo = ensure_repo(&dir).unwrap();
        let base = build_tree(&repo, &dir).unwrap().tree;
        let entry = repo
            .find_tree(base)
            .unwrap()
            .get_path(Path::new(path))
            .unwrap();
        let retained = [RetainedMainPath {
            path: path.into(),
            blob: Some(entry.id().to_string()),
            mode: Some(entry.filemode()),
        }];
        write(&dir, path, "{\"fixture\":\"concurrent arrival\"}\n");
        write(&dir, "src/main.rs", "partial checkout\n");
        checkout_root_tree_retaining_main(&repo, &dir, base, None, &retained).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join(path)).unwrap(),
            "{\"fixture\":\"concurrent arrival\"}\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("src/main.rs")).unwrap(),
            "base\n"
        );
        let mut index = git2::Index::new().unwrap();
        index.read_tree(&repo.find_tree(base).unwrap()).unwrap();
        index.remove_path(Path::new(path)).unwrap();
        let absent = index.write_tree_to(&repo).unwrap();
        write(&dir, "src/main.rs", "partial checkout again\n");
        checkout_root_tree_retaining_main(&repo, &dir, absent, None, &retained).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join(path)).unwrap(),
            "{\"fixture\":\"concurrent arrival\"}\n"
        );
    }

    #[test]
    fn stage_clean_preparation_creates_editable_candidate_without_refold_on_continue() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "base\n");
        let (base, _) = create_root(&dir, "cli", "base", None).unwrap();
        let (_fork, _) = fork_with_change(&dir, &base.id, "stage-clean", "src/new.rs", "new\n");
        let attempt = prepare_merge_attempt(&dir, &["stage-clean".into()], "codex").unwrap();
        assert_eq!(attempt.state, "ready");
        let staged = stage_merge_attempt(&dir, &attempt.id, &[]).unwrap();
        assert_eq!(staged.state, "staged");
        assert_eq!(
            ensure_repo(&dir)
                .unwrap()
                .refname_to_id(LATEST_REF)
                .unwrap()
                .to_string(),
            base.id
        );
        let candidate = PathBuf::from(staged.worktree.as_ref().unwrap());
        write(&candidate, "src/new.rs", "agent reviewed new\n");
        let sealed = stage_merge_attempt(&dir, &attempt.id, &[]).unwrap();
        let (root, transition, _) = continue_merge_attempt(&dir, &attempt.id, &[]).unwrap();
        let repo = ensure_repo(&dir).unwrap();
        let tree = repo
            .find_commit(root.id.parse().unwrap())
            .unwrap()
            .tree()
            .unwrap();
        let sealed_tree = repo
            .find_tree(sealed.staged_tree.as_ref().unwrap().parse().unwrap())
            .unwrap();
        let delta = repo
            .diff_tree_to_tree(Some(&sealed_tree), Some(&tree), None)
            .unwrap();
        let paths: Vec<_> = delta
            .deltas()
            .map(|entry| {
                entry
                    .new_file()
                    .path()
                    .or_else(|| entry.old_file().path())
                    .unwrap()
                    .to_path_buf()
            })
            .collect();
        // Publication preserves live root/transition metadata and the current
        // manifest. The sealed product must remain exact despite that overlay.
        assert!(
            paths.iter().all(|path| {
                path == Path::new(".stateroot/forks/stage-clean.json")
                    || path == Path::new(".stateroot/reproducibility.json")
                    || path.starts_with(".stateroot/roots")
                    || path.starts_with(".stateroot/transitions")
            }),
            "unexpected sealed/published tree differences: {paths:?}"
        );
        assert_eq!(
            transition.evidence["staged_tree"].as_str().unwrap(),
            sealed.staged_tree.unwrap(),
            "publication must retain the exact sealed candidate identity"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("src/new.rs")).unwrap(),
            "agent reviewed new\n"
        );
    }

    #[test]
    fn candidate_owner_binding_prevents_lineage_writes_and_preserves_legacy_evidence() {
        let (_tmp, dir) = project();
        write(
            &dir,
            ".stateroot/manifest.json",
            "{\"project_id\":\"candidate-owner\"}",
        );
        write(&dir, "src/main.rs", "base\n");
        let (base, _) = create_root(&dir, "cli", "base", None).unwrap();
        let (_fork, _) = fork_with_change(&dir, &base.id, "owner-check", "src/new.rs", "new\n");
        let attempt = prepare_merge_attempt(&dir, &["owner-check".into()], "codex").unwrap();
        let attempt = stage_merge_attempt(&dir, &attempt.id, &[]).unwrap();
        let candidate = PathBuf::from(attempt.worktree.as_ref().unwrap());
        let repo = ensure_repo(&dir).unwrap();
        let refs = || {
            let mut refs = repo
                .references()
                .unwrap()
                .map(|entry| {
                    let entry = entry.unwrap();
                    (entry.name().unwrap().to_owned(), entry.target())
                })
                .collect::<Vec<_>>();
            refs.sort();
            refs
        };
        let before = refs();
        assert_eq!(
            ensure_repo(&candidate).unwrap().commondir(),
            repo.commondir()
        );
        assert_eq!(
            latest_root(&candidate).unwrap().as_deref(),
            Some(base.id.as_str())
        );
        let fingerprint = current_product_tree(&candidate).unwrap();
        assert!(product_tree_matches(&candidate, &fingerprint).unwrap());
        assert!(!candidate.join(".git").exists());
        #[cfg(unix)]
        {
            let alias = dir.parent().unwrap().join("candidate-alias");
            std::os::unix::fs::symlink(&candidate, &alias).unwrap();
            assert_eq!(ensure_repo(&alias).unwrap().commondir(), repo.commondir());
            assert!(create_root(&alias, "codex", "forbidden alias snap", None).is_err());
            assert!(!candidate.join(".git").exists());
        }
        let destination = dir.parent().unwrap().join("must-not-materialize");
        let rejected = [
            (
                "snap",
                create_root(&candidate, "codex", "forbidden", None).is_err(),
            ),
            (
                "automatic snap",
                snap_if_changed(&candidate, "codex", "forbidden", None).is_err(),
            ),
            (
                "restore",
                revert_to_root(&candidate, &base.id, "codex").is_err(),
            ),
            (
                "fork",
                fork_root(&candidate, &base.id, Some("forbidden"), "codex").is_err(),
            ),
            (
                "fork materialization",
                fork_materialize(&candidate, "owner-check", &destination, None).is_err(),
            ),
            (
                "prepare",
                prepare_merge_attempt(&candidate, &["owner-check".into()], "codex").is_err(),
            ),
            (
                "stage",
                stage_merge_attempt(&candidate, &attempt.id, &[]).is_err(),
            ),
            (
                "continue",
                continue_merge_attempt(&candidate, &attempt.id, &[]).is_err(),
            ),
            (
                "abort",
                abort_merge_attempt(&candidate, &attempt.id).is_err(),
            ),
            (
                "one-shot merge",
                merge_forks(&candidate, &["owner-check".into()], "codex").is_err(),
            ),
            (
                "cleanup",
                cleanup_merged_forks(&candidate, &["owner-check".into()]).is_err(),
            ),
        ];
        for (operation, rejected) in rejected {
            assert!(rejected, "candidate unexpectedly allowed {operation}");
        }
        assert_eq!(refs(), before);
        assert!(!destination.exists());

        let original = std::fs::read(merge_attempt_path(&dir, &attempt.id)).unwrap();
        let mut wrong_binding = attempt.clone();
        wrong_binding.worktree = Some(dir.to_string_lossy().into_owned());
        write_json(&merge_attempt_path(&dir, &attempt.id), &wrong_binding).unwrap();
        assert!(current_product_tree(&candidate)
            .unwrap_err()
            .to_string()
            .contains("unexpected binding"));
        assert!(!candidate.join(".git").exists());
        assert_eq!(refs(), before);
        std::fs::write(merge_attempt_path(&dir, &attempt.id), &original).unwrap();
        write(&candidate, ".stateroot/manifest.json", "{}");
        assert!(current_product_tree(&candidate)
            .unwrap_err()
            .to_string()
            .contains("identity unavailable"));
        write(
            &candidate,
            ".stateroot/manifest.json",
            "{\"project_id\":\"candidate-owner\"}",
        );
        std::fs::write(merge_attempt_path(&dir, &attempt.id), b"{}").unwrap();
        assert!(current_product_tree(&candidate).is_err());
        assert!(!candidate.join(".git").exists());
        std::fs::write(merge_attempt_path(&dir, &attempt.id), original).unwrap();

        Repository::init(&candidate).unwrap();
        write(
            &candidate,
            ".stateroot/local/verification/old.stdout",
            "original evidence",
        );
        let error = current_product_tree(&candidate).unwrap_err().to_string();
        assert!(
            error.contains("Preserve this attempt and prepare a new merge"),
            "{error}"
        );
        assert_eq!(
            std::fs::read(candidate.join(".stateroot/local/verification/old.stdout")).unwrap(),
            b"original evidence"
        );
        assert!(candidate.join(".git").exists());
        assert_eq!(refs(), before);

        // Merely being nested under another repository never lends its ODB.
        let ordinary = dir.join("ordinary/worktree");
        std::fs::create_dir_all(&ordinary).unwrap();
        assert_ne!(
            ensure_repo(&ordinary).unwrap().commondir(),
            repo.commondir()
        );
    }

    #[test]
    fn merge_attempt_freezes_clean_inputs_then_continues() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        let (_wt, tip) =
            fork_with_change(&dir, &first.id, "fork-a", "src/lib.rs", "pub fn a() {}\n");

        let attempt =
            prepare_merge_attempt(&dir, &["fork-a".to_string()], "coordinator").expect("prepare");
        assert_eq!(attempt.schema_version, MERGE_ATTEMPT_SCHEMA);
        assert_eq!(attempt.state, "ready");
        assert!(attempt.conflicts.is_empty());
        assert_eq!(
            merge_attempt(&dir, &attempt.id).expect("status").trunk_tip,
            first.id
        );

        let (merged, _transition, forks) =
            continue_merge_attempt(&dir, &attempt.id, &[]).expect("continue");
        assert_eq!(forks.len(), 1);
        assert_eq!(forks[0].tip, tip);
        assert_eq!(
            ensure_repo(&dir)
                .expect("repo")
                .refname_to_id(LATEST_REF)
                .expect("latest")
                .to_string(),
            merged.id
        );
        assert!(
            merge_attempt(&dir, &attempt.id).is_err(),
            "attempt consumed"
        );
    }

    #[test]
    fn publication_provenance_describes_snapshot_merge_and_restoration_result() {
        let (_tmp, dir) = project();
        write(&dir, "Cargo.lock", "base locks");
        let (base, _) = create_root(&dir, "codex", "base", None).unwrap();
        let (_left, _) =
            fork_with_change(&dir, &base.id, "provenance-left", "Cargo.lock", "new locks");
        let (_right, _) =
            fork_with_change(&dir, &base.id, "provenance-right", "new.txt", "new source");
        let attempt = prepare_merge_attempt(
            &dir,
            &["provenance-left".into(), "provenance-right".into()],
            "codex",
        )
        .unwrap();
        assert!(
            attempt.conflicts.is_empty(),
            "generated declarations must not compete: {:?}",
            attempt.conflicts
        );
        let (merged, _, _) = continue_merge_attempt(&dir, &attempt.id, &[]).unwrap();
        let repo = ensure_repo(&dir).unwrap();
        let declaration = |id: &str| {
            let tree = repo
                .find_commit(id.parse().unwrap())
                .unwrap()
                .tree()
                .unwrap();
            let entry = tree
                .get_path(Path::new(crate::fidelity::MANIFEST_PATH))
                .unwrap();
            serde_json::from_slice::<Value>(repo.find_blob(entry.id()).unwrap().content()).unwrap()
        };
        assert_eq!(
            declaration(&base.id)["publication"]["operation"],
            "snapshot"
        );
        let value = declaration(&merged.id);
        assert_eq!(value["publication"]["operation"], "merge");
        assert_eq!(
            value["lockfiles"]["Cargo.lock"],
            blake3::hash(b"new locks").to_hex().as_str()
        );
        // Retain the actual pre-publication-field native v1 shape used by
        // v0.2.9, rather than testing compatibility only with new roots.
        let base_tree = repo
            .find_commit(base.id.parse().unwrap())
            .unwrap()
            .tree()
            .unwrap();
        let legacy = crate::fidelity::capture(&repo, &base_tree, &dir, None);
        assert!(legacy.get("publication").is_none());
        let mut legacy_index = git2::Index::new().unwrap();
        legacy_index.read_tree(&base_tree).unwrap();
        let mut entry = legacy_index
            .get_path(Path::new(crate::fidelity::MANIFEST_PATH), 0)
            .unwrap();
        entry.id = repo.blob(&serde_json::to_vec(&legacy).unwrap()).unwrap();
        legacy_index.add(&entry).unwrap();
        let legacy_tree = legacy_index.write_tree_to(&repo).unwrap();
        let legacy_root = commit_root(
            &repo,
            legacy_tree,
            &[base.id.parse().unwrap()],
            "legacy v1 fixture",
        )
        .unwrap()
        .to_string();
        repo.reference(
            &format!("{ROOTS_REF_PREFIX}{legacy_root}"),
            legacy_root.parse().unwrap(),
            false,
            "retain legacy fixture",
        )
        .unwrap();
        assert_eq!(declaration(&legacy_root), legacy);
        let (restored, _) = revert_to_root(&dir, &legacy_root, "codex").unwrap();
        let value = declaration(&restored.id);
        assert_eq!(value["publication"]["operation"], "restore");
        assert_eq!(value["publication"]["historical_root"], legacy_root);
        assert_eq!(
            value["lockfiles"]["Cargo.lock"],
            blake3::hash(b"base locks").to_hex().as_str()
        );
        assert_eq!(value["execution_reproduction"], "not guaranteed");
        assert_eq!(
            declaration(&legacy_root),
            legacy,
            "historical declaration remains immutable"
        );
    }

    #[test]
    fn receiver_routing_keeps_exact_binding_history_and_acknowledgement_identity() {
        let (_tmp, dir) = project();
        write(&dir, "source.txt", "base");
        let plan = crate::plans::record(&dir, "Routing", "codex", None, "# Routing\n").unwrap();
        crate::plans::transition(&dir, &plan.id, crate::plans::PlanStatus::Approved).unwrap();
        let (historical, _) = create_root(&dir, "codex", "before routing", None).unwrap();
        let legacy = json!({"schema_version":"stateroot.plan-binding.v1","harness":"codex","session_id":"shared-session","plan_id":plan.id,"bound_at":"2026-01-01T00:00:00Z","source":"legacy"}).to_string().into_bytes();
        write(
            &dir,
            ".stateroot/plan-bindings/codex/shared-session.json",
            std::str::from_utf8(&legacy).unwrap(),
        );
        crate::todo_federation::record_binding(
            &dir,
            "codex",
            "shared-session",
            &plan.id,
            "receiver",
        )
        .unwrap();
        write(
            &dir,
            INGEST_GOV_PATH,
            "{\"last_input_sha256\":\"receiver\"}",
        );
        let routing =
            std::fs::read(dir.join(".stateroot/plan-bindings/codex/shared-session.json")).unwrap();
        let (base, _) = create_root(&dir, "codex", "receiver routing", None).unwrap();
        let mut checkouts = Vec::new();
        let mut binding_versions = vec![routing.clone(), legacy];
        let acknowledgement = |name: &str, capture: &str| {
            json!({"schema":"stateroot.observations.ack.v1","ingest_key":name,"harness":"codex","session_id":name,"watermark":{"segment":format!("codex__{name}.jsonl"),"records":1,"last_capture_id":capture}}).to_string()
        };
        for name in ["ownership-left", "ownership-right"] {
            let (checkout, _) =
                fork_with_change(&dir, &base.id, name, &format!("{name}.txt"), name);
            let child = checkout.path().join("checkout");
            assert_eq!(
                crate::todo_federation::bound_plan_id(&child, "codex", "shared-session"),
                None,
                "inherited receiver binding must not activate in child"
            );
            crate::todo_federation::record_binding(
                &child,
                "codex",
                "shared-session",
                &plan.id,
                name,
            )
            .unwrap();
            let context_path = child.join(".stateroot/local/fork-context.json");
            let context = std::fs::read(&context_path).unwrap();
            for corrupt in [Some(b"{}".as_slice()), None] {
                match corrupt {
                    Some(bytes) => std::fs::write(&context_path, bytes).unwrap(),
                    None => std::fs::remove_file(&context_path).unwrap(),
                }
                assert_eq!(
                    crate::todo_federation::bound_plan_id(&child, "codex", "shared-session"),
                    None
                );
                assert!(crate::todo_federation::record_binding(
                    &child,
                    "codex",
                    "shared-session",
                    &plan.id,
                    "unavailable"
                )
                .is_err());
            }
            std::fs::write(&context_path, context).unwrap();
            binding_versions.push(
                std::fs::read(child.join(".stateroot/plan-bindings/codex/shared-session.json"))
                    .unwrap(),
            );
            write(
                &child,
                INGEST_GOV_PATH,
                &format!("{{\"last_input_sha256\":\"{name}\"}}"),
            );
            write(
                &child,
                SPOOL_CURRENT_PATH,
                &format!("{{\"fork_projection\":\"{name}\"}}"),
            );
            write(
                &child,
                &format!(".stateroot/spool/acknowledgements/{name}.json"),
                &acknowledgement(name, name),
            );
            create_root(&child, "codex", "owned records", None).unwrap();
            checkouts.push(checkout);
        }
        let attempt = prepare_merge_attempt(
            &dir,
            &["ownership-left".into(), "ownership-right".into()],
            "codex",
        )
        .unwrap();
        assert!(
            attempt.conflicts.is_empty(),
            "owned records need no UUID selections: {:?}",
            attempt.conflicts
        );
        let (merged, _, _) = continue_merge_attempt(&dir, &attempt.id, &[]).unwrap();
        assert_eq!(
            std::fs::read(dir.join(".stateroot/plan-bindings/codex/shared-session.json")).unwrap(),
            routing
        );
        assert!(
            !dir.join(SPOOL_CURRENT_PATH).exists(),
            "receiver absence is owned too"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join(INGEST_GOV_PATH)).unwrap(),
            "{\"last_input_sha256\":\"receiver\"}"
        );
        for bytes in binding_versions {
            assert_eq!(
                std::fs::read(dir.join(crate::todo_federation::binding_history_path(&bytes)))
                    .unwrap(),
                bytes
            );
        }
        for name in ["ownership-left", "ownership-right"] {
            assert_eq!(
                std::fs::read_to_string(
                    dir.join(format!(".stateroot/spool/acknowledgements/{name}.json"))
                )
                .unwrap(),
                acknowledgement(name, name)
            );
        }
        let (bad, _) = fork_with_change(
            &dir,
            &merged.id,
            "changed-identity",
            "changed-product.txt",
            "new work",
        );
        let bad_dir = bad.path().join("checkout");
        write(
            &bad_dir,
            ".stateroot/spool/acknowledgements/ownership-left.json",
            &acknowledgement("ownership-left", "different frontier"),
        );
        create_root(&bad_dir, "codex", "different immutable body", None).unwrap();
        let conflict = prepare_merge_attempt(&dir, &["changed-identity".into()], "codex").unwrap();
        assert!(conflict
            .conflicts
            .iter()
            .any(|entry| entry.path == ".stateroot/spool/acknowledgements/ownership-left.json"));
        abort_merge_attempt(&dir, &conflict.id).unwrap();
        drop(bad);
        revert_to_root(&dir, &historical.id, "codex").unwrap();
        assert_eq!(
            crate::todo_federation::bound_plan_id(&dir, "codex", "shared-session"),
            Some(plan.id)
        );
        assert_eq!(
            std::fs::read(dir.join(".stateroot/plan-bindings/codex/shared-session.json")).unwrap(),
            routing
        );
    }

    #[test]
    fn merge_attempt_conflict_materializes_reconciliation_worktree() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        let (_left, left_tip) = fork_with_change(
            &dir,
            &first.id,
            "left",
            "src/main.rs",
            "fn main() { left(); }\n",
        );
        let (_right, right_tip) = fork_with_change(
            &dir,
            &first.id,
            "right",
            "src/main.rs",
            "fn main() { right(); }\n",
        );

        let attempt = prepare_merge_attempt(
            &dir,
            &["left".to_string(), "right".to_string()],
            "coordinator",
        )
        .expect("prepare");
        assert_eq!(attempt.state, "attention");
        assert_eq!(attempt.conflicts.len(), 1);
        assert_eq!(attempt.conflicts[0].fork, "right");
        assert_eq!(attempt.conflicts[0].path, "src/main.rs");
        assert_eq!(attempt.conflicts[0].kind.as_deref(), Some("both_modified"));
        // `left` folded cleanly before the conflict; `right` heads pending.
        assert_eq!(attempt.folded_forks.len(), 1);
        assert_eq!(attempt.folded_forks[0].name, "left");
        assert_eq!(attempt.pending_forks.len(), 1);
        assert_eq!(attempt.pending_forks[0].name, "right");
        assert_eq!(
            ensure_repo(&dir)
                .expect("repo")
                .refname_to_id(LATEST_REF)
                .expect("latest")
                .to_string(),
            first.id,
            "prepare never advances trunk"
        );

        // The worktree holds the accumulated fold with marker-rendered
        // conflicts, inside machine-local state.
        let worktree = attempt.worktree.clone().expect("reconciliation worktree");
        let worktree_dir = PathBuf::from(&worktree);
        assert!(worktree_dir.is_dir(), "worktree materialized");
        assert!(
            worktree.contains(".stateroot"),
            "worktree lives under machine-local state: {worktree}"
        );
        let rendered = std::fs::read_to_string(worktree_dir.join("src/main.rs")).expect("file");
        assert!(rendered.contains("<<<<<<<"), "markers rendered: {rendered}");
        assert!(rendered.contains("left();"), "trunk side present");
        assert!(rendered.contains("right();"), "fork side present");

        // Continue refuses while markers remain; nothing is published and
        // the attempt survives for the agent.
        let error = continue_merge_attempt(&dir, &attempt.id, &[]).expect_err("markers must gate");
        assert!(
            error.to_string().contains("conflict markers remain"),
            "{error}"
        );
        assert!(merge_attempt(&dir, &attempt.id).is_ok(), "attempt retained");
        assert_eq!(
            ensure_repo(&dir)
                .expect("repo")
                .refname_to_id(LATEST_REF)
                .expect("latest")
                .to_string(),
            first.id,
            "refused continue never advances trunk"
        );

        // The agent resolves the file in the worktree and continues with
        // evidence; the reconciled tree is published as one N+1-parent root.
        write(
            &worktree_dir,
            "src/main.rs",
            "fn main() { left(); right(); }\n",
        );
        let (manifest, transition, merged) =
            continue_merge_attempt(&dir, &attempt.id, &["cargo test -p app".to_string()])
                .expect("reconciled continue");
        assert_eq!(merged.len(), 2);
        assert_eq!(
            manifest.parents,
            vec![first.id.clone(), left_tip, right_tip],
            "trunk + folded + reconciled fork tips"
        );
        assert_eq!(
            transition.evidence["attempt"].as_str().expect("attempt id"),
            attempt.id
        );
        assert_eq!(
            transition.evidence["agent_evidence"][0].as_str().unwrap(),
            "cargo test -p app"
        );
        let merged_src = std::fs::read_to_string(dir.join("src/main.rs")).expect("trunk file");
        assert_eq!(merged_src, "fn main() { left(); right(); }\n");
        assert!(
            merge_attempt(&dir, &attempt.id).is_err(),
            "attempt consumed"
        );
        assert!(!worktree_dir.exists(), "worktree removed after publication");
    }

    #[test]
    fn merge_attempt_abort_removes_only_attempt_state() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        let (_left, _) = fork_with_change(
            &dir,
            &first.id,
            "left",
            "src/main.rs",
            "fn main() { left(); }\n",
        );
        let (_right, _) = fork_with_change(
            &dir,
            &first.id,
            "right",
            "src/main.rs",
            "fn main() { right(); }\n",
        );
        let attempt = prepare_merge_attempt(
            &dir,
            &["left".to_string(), "right".to_string()],
            "coordinator",
        )
        .expect("prepare");
        let worktree = PathBuf::from(attempt.worktree.clone().expect("worktree"));
        abort_merge_attempt(&dir, &attempt.id).expect("abort");
        assert!(merge_attempt(&dir, &attempt.id).is_err(), "attempt removed");
        assert!(!worktree.exists(), "worktree removed on abort");
        assert_eq!(
            ensure_repo(&dir)
                .expect("repo")
                .refname_to_id(LATEST_REF)
                .expect("latest")
                .to_string(),
            first.id,
            "abort never touches the trunk"
        );
        // Both fork refs survive an abort.
        let repo = ensure_repo(&dir).expect("repo");
        assert!(repo
            .refname_to_id(&format!("{FORKS_REF_PREFIX}left"))
            .is_ok());
        assert!(repo
            .refname_to_id(&format!("{FORKS_REF_PREFIX}right"))
            .is_ok());
    }

    /// Fold N independent forks and assert the N+1-parent root and full
    /// materialization. The arbitrary-N contract (1, 3, 32 here; 2 and 8
    /// have dedicated tests).
    fn merge_independent_forks(n: usize) {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        let mut names = Vec::new();
        for i in 0..n {
            let name = format!("fork-{i}");
            let file = format!("src/mod_{i}.rs");
            let body = format!("pub const M: usize = {i};\n");
            let (_wt, _) = fork_with_change(&dir, &first.id, &name, &file, &body);
            names.push(name);
        }
        let (manifest, _, merged) = merge_forks(&dir, &names, "kimi").expect("merge");
        assert_eq!(merged.len(), n);
        assert_eq!(manifest.parents.len(), n + 1, "trunk plus every fork tip");
        for i in 0..n {
            let file = format!("src/mod_{i}.rs");
            assert!(
                dir.join(&file).is_file(),
                "fork-{i} work not materialized: {file}"
            );
        }
    }

    #[test]
    fn merge_folds_one_fork() {
        merge_independent_forks(1);
    }

    #[test]
    fn merge_folds_three_forks() {
        merge_independent_forks(3);
    }

    #[test]
    fn merge_folds_thirty_two_forks() {
        merge_independent_forks(32);
    }

    #[test]
    fn merge_forks_from_different_trunk_generations() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        let (_wa, tip_a) =
            fork_with_change(&dir, &first.id, "fork-a", "src/a.rs", "pub fn a() {}\n");
        // The trunk advances before fork-b branches off the newer root.
        write(&dir, "src/main.rs", "fn main() { trunk(); }\n");
        let (second, _) = create_root(&dir, "cli", "second", None).expect("snap 2");
        let (_wb, tip_b) =
            fork_with_change(&dir, &second.id, "fork-b", "src/b.rs", "pub fn b() {}\n");

        let (manifest, _, merged) =
            merge_forks(&dir, &["fork-a".to_string(), "fork-b".to_string()], "kimi")
                .expect("cross-generation merge");
        assert_eq!(merged.len(), 2);
        assert_eq!(manifest.parents, vec![second.id, tip_a, tip_b]);
        assert_eq!(
            std::fs::read_to_string(dir.join("src/main.rs")).expect("main"),
            "fn main() { trunk(); }\n",
            "the newer trunk generation must survive the fold"
        );
        assert!(dir.join("src/a.rs").is_file());
        assert!(dir.join("src/b.rs").is_file());
    }

    #[test]
    fn merge_is_byte_exact_under_autocrlf() {
        // A Windows host commonly runs with core.autocrlf=true. Roots are a
        // content-addressed byte store: fork materialization and merge
        // materialization must write raw blob bytes, never smudged ones.
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        {
            let repo = ensure_repo(&dir).expect("repo");
            let mut config = repo.config().expect("config");
            config.set_str("core.autocrlf", "true").expect("autocrlf");
        }
        let (wt_a, _tip_a) =
            fork_with_change(&dir, &first.id, "fork-a", "src/a.rs", "pub fn a() {}\n");
        // The untouched file in the fork worktree must be byte-identical to
        // the base blob — CRLF smudge here is the regression.
        let forked_main = std::fs::read(wt_a.path().join("checkout/src/main.rs")).expect("main");
        assert_eq!(
            forked_main, b"fn main() {}\n",
            "fork materialization smudged line endings"
        );
        write(&dir, "src/main.rs", "fn main() { trunk(); }\n");
        let (second, _) = create_root(&dir, "cli", "second", None).expect("snap 2");
        let (_wb, _tip_b) =
            fork_with_change(&dir, &second.id, "fork-b", "src/b.rs", "pub fn b() {}\n");

        merge_forks(&dir, &["fork-a".to_string(), "fork-b".to_string()], "kimi")
            .expect("merge under autocrlf must not phantom-conflict");
        assert_eq!(
            std::fs::read(dir.join("src/main.rs")).expect("main"),
            b"fn main() { trunk(); }\n",
            "merge materialization must stay byte-exact under autocrlf"
        );
    }

    #[test]
    fn merge_dependency_chain_folds_regardless_of_selection_order() {
        // fork-b's tip descends from fork-a's tip (dependent work); caller
        // order must not change the outcome.
        for order in ["forward", "reverse"] {
            let (_tmp, dir) = project();
            write(&dir, "src/main.rs", "fn main() {}\n");
            let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
            let wt_tmp = tempfile::tempdir().expect("wt");
            let (fork_a, _) = fork_root(&dir, &first.id, Some("fork-a"), "cli").expect("fork");
            let wt = wt_tmp.path().join("checkout");
            fork_materialize(&dir, &fork_a, &wt, None).expect("materialize");
            write(&wt, "src/a.rs", "pub fn a() {}\n");
            let SnapOutcome::Created(tip_a, _) =
                snap_if_changed(&wt, "codex", "stage a", None).expect("snap a")
            else {
                panic!("fork-a snap");
            };
            // Dependent stage: b.rs lands on top of fork-a's tip.
            write(&wt, "src/b.rs", "pub fn b() {}\n");
            let SnapOutcome::Created(tip_b, _) =
                snap_if_changed(&wt, "codex", "stage b", None).expect("snap b")
            else {
                panic!("fork-b snap");
            };
            // Re-pin the refs: fork-a stays at its own stage; the dependent
            // line becomes fork-b.
            let repo = ensure_repo(&dir).expect("repo");
            repo.reference(
                &format!("{FORKS_REF_PREFIX}fork-a"),
                tip_a.id.parse().expect("oid"),
                true,
                "fork-a tip",
            )
            .expect("pin fork-a");
            repo.reference(
                &format!("{FORKS_REF_PREFIX}fork-b"),
                tip_b.id.parse().expect("oid"),
                true,
                "fork-b tip",
            )
            .expect("pin fork-b");

            let names = if order == "forward" {
                vec!["fork-a".to_string(), "fork-b".to_string()]
            } else {
                vec!["fork-b".to_string(), "fork-a".to_string()]
            };
            let (manifest, _, merged) = merge_forks(&dir, &names, "kimi").expect("chain merge");
            assert!(
                dir.join("src/a.rs").is_file() && dir.join("src/b.rs").is_file(),
                "{order}: both chain stages materialize"
            );
            if order == "forward" {
                assert_eq!(manifest.parents, vec![first.id.clone(), tip_a.id, tip_b.id]);
                assert_eq!(merged.len(), 2);
            } else {
                // Reverse order: folding fork-b first already contains fork-a.
                assert_eq!(manifest.parents, vec![first.id.clone(), tip_b.id]);
                assert_eq!(merged.len(), 1);
                assert_eq!(merged[0].name, "fork-b");
            }
        }
    }

    #[test]
    fn merge_prepare_rejects_duplicate_selections() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        let (_wt, _) = fork_with_change(&dir, &first.id, "fork-a", "src/a.rs", "pub fn a() {}\n");
        let dup = prepare_merge_attempt(
            &dir,
            &["fork-a".to_string(), "fork-a".to_string()],
            "coordinator",
        )
        .expect_err("duplicate name must refuse");
        assert!(dup.to_string().contains("more than once"), "{dup}");

        // Two fork names pinned at the same tip are one input twice.
        fork_root(&dir, &first.id, Some("twin-a"), "cli").expect("twin-a");
        fork_root(&dir, &first.id, Some("twin-b"), "cli").expect("twin-b");
        let dup_tip = prepare_merge_attempt(
            &dir,
            &["twin-a".to_string(), "twin-b".to_string()],
            "coordinator",
        )
        .expect_err("duplicate tip must refuse");
        assert!(
            dup_tip.to_string().contains("duplicates another"),
            "{dup_tip}"
        );
    }

    #[test]
    fn staged_ours_binds_accumulated_fold_with_deletion_and_newer_metadata() {
        let (_tmp, dir) = project();
        write(&dir, "x", "X\n");
        write(&dir, "gone", "base");
        let (base, _) = create_root(&dir, "cli", "base", None).unwrap();
        let (_a, a) = fork_with_work(&dir, &base.id, "first", |wt| {
            write(wt, "x", "Y\n");
            std::fs::remove_file(wt.join("gone")).unwrap();
        });
        let (_b, b) = fork_with_work(&dir, &base.id, "second", |wt| {
            write(wt, "x", "Z\n");
            write(wt, "gone", "fork change");
        });
        let attempt =
            prepare_merge_attempt(&dir, &["first".into(), "second".into()], "cli").unwrap();
        assert_eq!(attempt.conflicts.len(), 2);
        let staged = stage_merge_attempt(&dir, &attempt.id, &["x".into(), "gone".into()]).unwrap();
        assert_eq!(staged.state, "staged");
        let candidate = PathBuf::from(staged.worktree.unwrap());
        assert_eq!(std::fs::read(candidate.join("x")).unwrap(), b"Y\n");
        assert!(!candidate.join("gone").exists());
        let repo = ensure_repo(&dir).unwrap();
        let expected = repo
            .find_commit(a.parse().unwrap())
            .unwrap()
            .tree()
            .unwrap()
            .get_path(Path::new("x"))
            .unwrap();
        let sealed = repo
            .find_tree(staged.staged_tree.unwrap().parse().unwrap())
            .unwrap();
        let selected = sealed.get_path(Path::new("x")).unwrap();
        assert_eq!(
            (selected.id(), selected.filemode()),
            (expected.id(), expected.filemode())
        );
        drop(sealed);
        drop(repo);
        write(&dir, ".stateroot/delegations/worker.log", "started\n");
        let (metadata, _) = create_root(&dir, "cli", "metadata only", None).unwrap();
        let (root, transition, _) = continue_merge_attempt(&dir, &attempt.id, &[]).unwrap();
        assert_eq!(root.parents, [metadata.id, a, b]);
        assert_eq!(transition.evidence["frozen_trunk"], base.id);
        assert_eq!(
            transition.evidence["resolved_conflicts"][0]["selected_ours"],
            true
        );
        assert_eq!(std::fs::read(dir.join("x")).unwrap(), b"Y\n");
        assert!(!dir.join("gone").exists());
        let repo = ensure_repo(&dir).unwrap();
        let tree = repo
            .find_commit(root.id.parse().unwrap())
            .unwrap()
            .tree()
            .unwrap();
        let entry = tree.get_path(Path::new("x")).unwrap();
        assert_eq!(
            (entry.id(), entry.filemode()),
            (expected.id(), expected.filemode())
        );
        assert!(tree.get_path(Path::new("gone")).is_err());
    }

    #[test]
    fn staged_ours_carries_a_manual_resolution_across_a_later_fold() {
        let (_tmp, dir) = project();
        write(&dir, "item", "base\n");
        let (base, _) = create_root(&dir, "cli", "base", None).unwrap();
        let (_a, a) = fork_with_change(&dir, &base.id, "a", "item", "A\n");
        let (_b, b) = fork_with_change(&dir, &base.id, "b", "item", "B\n");
        let (_c, c) = fork_with_change(&dir, &base.id, "c", "item", "C\n");
        let attempt =
            prepare_merge_attempt(&dir, &["a".into(), "b".into(), "c".into()], "cli").unwrap();
        let candidate = PathBuf::from(attempt.worktree.unwrap());
        write(&candidate, "item", "accepted A+B\n");
        let next = stage_merge_attempt(&dir, &attempt.id, &[]).unwrap();
        assert_eq!(next.conflicts[0].fork, "c");
        std::fs::remove_file(candidate.join("item")).unwrap();
        write(&candidate, "item/child", "preserve this edit");
        assert!(stage_merge_attempt(&dir, &attempt.id, &["item".into()]).is_err());
        assert_eq!(
            std::fs::read(candidate.join("item/child")).unwrap(),
            b"preserve this edit"
        );
        std::fs::remove_dir_all(candidate.join("item")).unwrap();
        let staged = stage_merge_attempt(&dir, &attempt.id, &["item".into()]).unwrap();
        assert_eq!(staged.state, "staged");
        write(&dir, "drift", "unreviewed");
        assert!(continue_merge_attempt(&dir, &attempt.id, &[])
            .unwrap_err()
            .to_string()
            .contains("source drift"));
        assert_eq!(
            merge_attempt(&dir, &attempt.id).unwrap().staged_tree,
            staged.staged_tree
        );
        std::fs::remove_file(dir.join("drift")).unwrap();
        let (root, _, _) = continue_merge_attempt(&dir, &attempt.id, &[]).unwrap();
        assert_eq!(root.parents, [base.id, a, b, c]);
        assert_eq!(std::fs::read(dir.join("item")).unwrap(), b"accepted A+B\n");
    }

    #[test]
    fn merge_attempt_reports_conflict_at_every_fold_position() {
        for position in 0..3usize {
            let (_tmp, dir) = project();
            write(&dir, "src/main.rs", "fn main() {}\n");
            let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
            // All three forks branch from the same base. Exactly one edits
            // src/main.rs: the one meant to conflict at `position`.
            let files = ["src/p0.rs", "src/p1.rs", "src/main.rs"];
            for (i, file) in files.iter().enumerate() {
                let name = format!("fork-{i}");
                let target = if i == position { "src/main.rs" } else { *file };
                let body = format!("pub const P: usize = {i};\n");
                let (_wt, _) = fork_with_change(&dir, &first.id, &name, target, &body);
            }
            // The trunk moves src/main.rs after the forks branched, so the
            // fork that edited it conflicts at its fold position.
            write(&dir, "src/main.rs", "fn main() { trunk(); }\n");
            create_root(&dir, "cli", "trunk moved", None).expect("snap 2");

            let names: Vec<String> = (0..3).map(|i| format!("fork-{i}")).collect();
            let attempt = prepare_merge_attempt(&dir, &names, "coordinator").expect("prepare");
            assert_eq!(attempt.state, "attention", "position {position}");
            assert_eq!(
                attempt.conflicts[0].fork,
                format!("fork-{position}"),
                "conflict must surface at fold position {position}"
            );
            let folded: Vec<&str> = attempt
                .folded_forks
                .iter()
                .map(|f| f.name.as_str())
                .collect();
            assert_eq!(folded, names[..position].to_vec(), "position {position}");
            let pending: Vec<&str> = attempt
                .pending_forks
                .iter()
                .map(|f| f.name.as_str())
                .collect();
            assert_eq!(pending, names[position..].to_vec(), "position {position}");
            abort_merge_attempt(&dir, &attempt.id).expect("abort");
        }
    }

    #[test]
    fn continue_refuses_stale_trunk_and_moved_fork() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        let (wt, _) = fork_with_change(&dir, &first.id, "fork-a", "src/a.rs", "pub fn a() {}\n");
        let fork_wt = wt.path().join("checkout");

        let attempt =
            prepare_merge_attempt(&dir, &["fork-a".to_string()], "coordinator").expect("prepare");
        // Trunk moves after prepare.
        write(&dir, "src/trunk.rs", "pub fn t() {}\n");
        create_root(&dir, "cli", "trunk moved", None).expect("snap 2");
        let stale = continue_merge_attempt(&dir, &attempt.id, &[]).expect_err("stale trunk");
        assert!(stale.to_string().contains("stale: trunk moved"), "{stale}");
        abort_merge_attempt(&dir, &attempt.id).expect("abort stale");

        // Re-prepare against the new trunk, then move the fork ref.
        let attempt = prepare_merge_attempt(&dir, &["fork-a".to_string()], "coordinator")
            .expect("re-prepare");
        write(&fork_wt, "src/a2.rs", "pub fn a2() {}\n");
        let moved = snap_if_changed(&fork_wt, "codex", "more fork work", None).expect("fork snap");
        assert!(matches!(moved, SnapOutcome::Created(..)));
        let stale = continue_merge_attempt(&dir, &attempt.id, &[]).expect_err("stale fork");
        assert!(
            stale.to_string().contains("stale: fork `fork-a` moved"),
            "{stale}"
        );
        abort_merge_attempt(&dir, &attempt.id).expect("abort");
    }

    #[test]
    fn checkout_abort_restores_pre_merge_tree() {
        let _hooks = TestCleanupHooks;
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        write(&dir, "staged.txt", "keep-me-staged\n");
        git_force_track(&dir, "staged.txt");
        let index_before = index_entries(&dir);
        // The fork adds two files; the checkout dies after the first write.
        let wt_tmp = tempfile::tempdir().expect("wt");
        let (fork_name, _) = fork_root(&dir, &first.id, Some("fork-a"), "cli").expect("fork");
        let wt = wt_tmp.path().join("checkout");
        fork_materialize(&dir, &fork_name, &wt, None).expect("materialize");
        write(&wt, "src/a.rs", "pub fn a() {}\n");
        write(&wt, "src/z.rs", "pub fn z() {}\n");
        let snap = snap_if_changed(&wt, "codex", "fork work", None).expect("fork snap");
        assert!(matches!(snap, SnapOutcome::Created(..)));

        TEST_CHECKOUT_ABORT_AFTER_UPDATES.with(|c| c.set(1));
        let err = merge_forks(&dir, &["fork-a".to_string()], "kimi")
            .expect_err("aborted checkout must fail the merge");
        let text = err.to_string();
        assert!(!text.is_empty());
        let repo = ensure_repo(&dir).expect("repo");
        assert_eq!(
            repo.refname_to_id(LATEST_REF).expect("latest").to_string(),
            first.id,
            "a checkout failure must never advance the trunk"
        );
        assert!(
            !dir.join("src/a.rs").exists() && !dir.join("src/z.rs").exists(),
            "rollback must remove the partially materialized merge"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("src/main.rs")).expect("main"),
            "fn main() {}\n",
            "base file restored byte-for-byte"
        );
        assert_eq!(index_entries(&dir), index_before, "git index untouched");
        // The hook consumed itself, so a retry merges cleanly.
        merge_forks(&dir, &["fork-a".to_string()], "kimi").expect("retry after rollback");
        assert!(dir.join("src/a.rs").is_file());
    }

    const RECEIVER_LOG: &str = ".stateroot/delegations/2026-12-14T16-00-00-000Z-cli-d1.log";
    const RECEIVER_METADATA: &str = ".stateroot/delegations/portraits.json";

    /// Base root with one live receiver delegation record and log, then a
    /// staged single-fork merge. Both are receiver-owned, never merge inputs.
    fn staged_merge_with_receiver_log(
    ) -> (tempfile::TempDir, PathBuf, tempfile::TempDir, MergeAttempt) {
        let (tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        write(&dir, RECEIVER_METADATA, "{\"status\":\"starting\"}\n");
        write(&dir, RECEIVER_LOG, "worker started\n");
        let (base, _) = create_root(&dir, "cli", "base", None).expect("snap");
        let (wt, _) = fork_with_change(&dir, &base.id, "fork-a", "src/a.rs", "pub fn a() {}\n");
        let attempt =
            prepare_merge_attempt(&dir, &["fork-a".to_string()], "coordinator").expect("prepare");
        let attempt = stage_merge_attempt(&dir, &attempt.id, &[]).expect("stage");
        assert_eq!(attempt.state, "staged");
        (tmp, dir, wt, attempt)
    }

    /// Append `suffix` to `rel` after the live tree is frozen and before its
    /// confirming rebuild — the exact window detached workers race in.
    fn append_on_live_rebuild(rel: &str, suffix: &'static str) {
        let rel = rel.to_string();
        TEST_BEFORE_LIVE_REBUILD.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |project: &Path| {
                use std::io::Write;
                let mut file = std::fs::OpenOptions::new()
                    .append(true)
                    .open(project.join(&rel))
                    .expect("open late writer");
                file.write_all(suffix.as_bytes()).expect("append");
            }));
        });
    }

    #[test]
    fn worker_lifecycle_and_capture_advance_during_staged_publication() {
        let _hooks = TestCleanupHooks;
        let (_tmp, dir, _wt, attempt) = staged_merge_with_receiver_log();
        let mut record = json!({"schema_version":"stateroot.delegation.v2","id":"portraits",
            "attempt":1,"fingerprint":{"task":"test"},"status":"running","pid":23,
            "events":[{"seq":1,"event":"spawn"}]});
        write(&dir, RECEIVER_METADATA, &record.to_string());
        record.as_object_mut().unwrap().remove("status");
        record["outcome"] = json!("completed");
        record["events"]
            .as_array_mut()
            .unwrap()
            .push(json!({"seq":2,"event":"finalize"}));
        let settled = record.to_string();
        let snapshot = settled.clone();
        TEST_BEFORE_LIVE_REBUILD.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |root| {
                write(root, RECEIVER_METADATA, &snapshot);
                write(root, RECEIVER_LOG, "worker started\nsettled\n");
                crate::observations::capture(
                    root,
                    crate::observations::CaptureRequest {
                        ts: "2026-12-22T15:00:00Z".into(),
                        event: "post_tool_use".into(),
                        harness: "codex".into(),
                        session_id: Some("concurrent".into()),
                        session_identity: "native".into(),
                        text: "worker reported".into(),
                        event_identity: None,
                        kind_hint: None,
                        tool: None,
                        excerpt: None,
                        source: None,
                        local_payload: None,
                        source_status: "complete".into(),
                        meta: None,
                    },
                )
                .unwrap();
            }))
        });
        let (root, transition, _) = continue_merge_attempt(&dir, &attempt.id, &[]).unwrap();
        let repo = ensure_repo(&dir).unwrap();
        assert_eq!(tree_text(&repo, &root.id, RECEIVER_METADATA), settled);
        assert_eq!(
            tree_text(&repo, &root.id, RECEIVER_LOG),
            "worker started\nsettled\n"
        );
        assert!(tree_text(
            &repo,
            &root.id,
            ".stateroot/spool/segments/codex__concurrent.jsonl"
        )
        .contains("worker reported"));
        assert!(transition.evidence["late_receiver_records"].is_array());
    }

    #[test]
    fn late_receiver_delegation_log_appends_survive_publication() {
        let _hooks = TestCleanupHooks;
        let (_tmp, dir, _wt, attempt) = staged_merge_with_receiver_log();
        append_on_live_rebuild(RECEIVER_LOG, "worker continued\n");
        let (root, transition, _) = continue_merge_attempt(&dir, &attempt.id, &[])
            .expect("a late receiver log append must not block publication");
        assert_eq!(
            std::fs::read_to_string(dir.join(RECEIVER_LOG)).expect("log"),
            "worker started\nworker continued\n",
            "the live log keeps its appended suffix"
        );
        let repo = ensure_repo(&dir).expect("repo");
        let tree = repo
            .find_commit(root.id.parse().expect("root oid"))
            .expect("root")
            .tree()
            .expect("tree");
        let published = tree
            .get_path(Path::new(RECEIVER_LOG))
            .expect("published log");
        assert_eq!(
            repo.find_blob(published.id()).expect("blob").content(),
            b"worker started\nworker continued\n",
            "the root snapshot includes the appended suffix"
        );
        assert_eq!(
            transition.evidence["late_receiver_logs"],
            json!([RECEIVER_LOG])
        );
        assert!(dir.join("src/a.rs").is_file(), "fork work materialized");
    }

    #[test]
    fn late_product_write_still_rejects_publication() {
        let _hooks = TestCleanupHooks;
        let (_tmp, dir, _wt, attempt) = staged_merge_with_receiver_log();
        append_on_live_rebuild("src/main.rs", "late\n");
        let error = continue_merge_attempt(&dir, &attempt.id, &[])
            .expect_err("ordinary product drift must fail closed");
        let text = error.to_string();
        assert!(
            text.contains("live workspace changed during merge preparation"),
            "{text}"
        );
        assert!(text.contains("Changed paths (1): src/main.rs"), "{text}");
        assert_eq!(
            latest_root(&dir).unwrap().as_deref(),
            Some(attempt.trunk_tip.as_str())
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("src/main.rs")).expect("main"),
            "fn main() {}\nlate\n",
            "the rejected product write is left intact"
        );
        assert!(!dir.join("src/a.rs").exists(), "nothing materialized");
    }

    #[test]
    fn aborted_checkout_rollback_keeps_a_newer_delegation_log() {
        let _hooks = TestCleanupHooks;
        let (_tmp, dir, _wt, attempt) = staged_merge_with_receiver_log();
        append_on_live_rebuild(RECEIVER_LOG, "worker continued\n");
        TEST_CHECKOUT_ABORT_AFTER_UPDATES.with(|c| c.set(1));
        let error = continue_merge_attempt(&dir, &attempt.id, &[])
            .expect_err("aborted checkout must fail the merge");
        assert!(!error.to_string().is_empty());
        assert_eq!(
            latest_root(&dir).unwrap().as_deref(),
            Some(attempt.trunk_tip.as_str())
        );
        assert_eq!(
            std::fs::read_to_string(dir.join(RECEIVER_LOG)).expect("log"),
            "worker started\nworker continued\n",
            "rollback must not write the frozen bytes back over the newer log"
        );
        assert!(
            !dir.join("src/a.rs").exists(),
            "rollback removed the partial merge"
        );
    }

    #[test]
    fn late_delegation_metadata_still_rejects_publication() {
        let _hooks = TestCleanupHooks;
        let (_tmp, dir, _wt, attempt) = staged_merge_with_receiver_log();
        append_on_live_rebuild(RECEIVER_METADATA, " ");
        let error = continue_merge_attempt(&dir, &attempt.id, &[])
            .expect_err("delegation metadata drift must fail closed");
        let text = error.to_string();
        assert!(
            text.contains("live workspace changed during merge preparation"),
            "{text}"
        );
        assert!(text.contains(RECEIVER_METADATA), "{text}");
        assert_eq!(
            latest_root(&dir).unwrap().as_deref(),
            Some(attempt.trunk_tip.as_str())
        );
    }

    #[test]
    fn a_rewritten_receiver_log_is_not_an_append() {
        let _hooks = TestCleanupHooks;
        let (_tmp, dir, _wt, attempt) = staged_merge_with_receiver_log();
        TEST_BEFORE_LIVE_REBUILD.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(|project| {
                write(project, RECEIVER_LOG, "replacement with a longer log");
            }));
        });
        let error = continue_merge_attempt(&dir, &attempt.id, &[]).unwrap_err();
        assert!(error.to_string().contains(RECEIVER_LOG), "{error}");
        assert_eq!(
            latest_root(&dir).unwrap().as_deref(),
            Some(attempt.trunk_tip.as_str())
        );
        assert!(!dir.join("src/a.rs").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_late_receiver_log_permission_change_stops_publication() {
        use std::os::unix::fs::PermissionsExt;
        let _hooks = TestCleanupHooks;
        let (_tmp, dir, _wt, attempt) = staged_merge_with_receiver_log();
        TEST_BEFORE_LIVE_REBUILD.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(|project| {
                let path = project.join(RECEIVER_LOG);
                let mode = std::fs::metadata(&path).unwrap().permissions().mode();
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode ^ 0o100))
                    .unwrap();
            }));
        });
        let error = continue_merge_attempt(&dir, &attempt.id, &[]).unwrap_err();
        assert!(error.to_string().contains(RECEIVER_LOG), "{error}");
        assert_eq!(
            latest_root(&dir).unwrap().as_deref(),
            Some(attempt.trunk_tip.as_str())
        );
    }

    #[test]
    fn merge_attempt_flow_preserves_git_index() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        write(&dir, "staged.txt", "keep-me-staged\n");
        git_force_track(&dir, "staged.txt");
        let before = index_entries(&dir);
        let (_l, _) = fork_with_change(
            &dir,
            &first.id,
            "left",
            "src/main.rs",
            "fn main() { left(); }\n",
        );
        let (_r, _) = fork_with_change(
            &dir,
            &first.id,
            "right",
            "src/main.rs",
            "fn main() { right(); }\n",
        );
        let attempt = prepare_merge_attempt(
            &dir,
            &["left".to_string(), "right".to_string()],
            "coordinator",
        )
        .expect("prepare");
        assert_eq!(
            index_entries(&dir),
            before,
            "prepare must not touch the index"
        );
        let worktree = PathBuf::from(attempt.worktree.clone().expect("worktree"));
        write(&worktree, "src/main.rs", "fn main() { left(); right(); }\n");
        continue_merge_attempt(&dir, &attempt.id, &[]).expect("continue");
        assert_eq!(
            index_entries(&dir),
            before,
            "agent-reconciled continue must not touch the index"
        );

        // Abort path: a fresh conflicted pair, prepared then aborted.
        let (_c, _) = fork_with_change(&dir, &first.id, "c", "src/main.rs", "fn c() {}\n");
        let (_d, _) = fork_with_change(&dir, &first.id, "d", "src/main.rs", "fn d() {}\n");
        let attempt =
            prepare_merge_attempt(&dir, &["c".to_string(), "d".to_string()], "coordinator")
                .expect("prepare 2");
        abort_merge_attempt(&dir, &attempt.id).expect("abort");
        assert_eq!(
            index_entries(&dir),
            before,
            "abort must not touch the index"
        );
    }

    #[cfg(unix)]
    #[test]
    fn merge_preserves_tracked_excluded_executable_bit() {
        use std::os::unix::fs::PermissionsExt;
        let (_tmp, dir) = project();
        write(&dir, ".gitignore", "tool.sh\n");
        write(&dir, "tool.sh", "#!/bin/sh\necho ok\n");
        std::fs::set_permissions(dir.join("tool.sh"), std::fs::Permissions::from_mode(0o755))
            .expect("chmod");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        git_force_track(&dir, "tool.sh");
        let (_wt, _) = fork_with_change(&dir, &first.id, "fork-a", "src/lib.rs", "pub fn a() {}\n");
        merge_forks(&dir, &["fork-a".to_string()], "kimi").expect("merge");
        let mode = std::fs::metadata(dir.join("tool.sh"))
            .expect("meta")
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111, "executable bit survives: {mode:o}");
    }

    #[test]
    fn merge_cleanup_bounded_and_idempotent_for_three_forks() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        let mut names = Vec::new();
        for i in 0..3 {
            let name = format!("fork-{i}");
            let file = format!("src/f{i}.rs");
            let (_wt, _) = fork_with_change(&dir, &first.id, &name, &file, "pub fn f() {}\n");
            names.push(name);
        }
        merge_forks(&dir, &names, "kimi").expect("merge");
        for name in &names {
            assert!(
                fork_cleanup_pending(&dir, name).is_some(),
                "{name} marked cleanup_pending"
            );
        }
        let first = cleanup_merged_forks(&dir, &names).expect("cleanup");
        assert!(
            first.iter().all(|r| r.cleaned),
            "all three cleaned: {first:?}"
        );
        let again = cleanup_merged_forks(&dir, &names).expect("idempotent");
        assert!(again.iter().all(|r| r.cleaned));
        for name in &names {
            assert!(fork_cleanup_pending(&dir, name).is_none());
        }
    }

    #[test]
    fn merge_preparation_handles_eight_independent_forks() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        let mut names = Vec::new();
        for n in 0..8 {
            let name = format!("fork-{n}");
            let file = format!("src/fork_{n}.rs");
            let body = format!("pub const N: usize = {n};\n");
            let (_worktree, _) = fork_with_change(&dir, &first.id, &name, &file, &body);
            names.push(name);
        }
        let attempt = prepare_merge_attempt(&dir, &names, "coordinator").expect("prepare");
        assert_eq!(attempt.state, "ready");
        let (manifest, _, merged) =
            continue_merge_attempt(&dir, &attempt.id, &[]).expect("continue eight forks");
        assert_eq!(merged.len(), 8);
        assert_eq!(manifest.parents.len(), 9, "trunk plus every fork tip");
        let repo = ensure_repo(&dir).expect("repo");
        let tree = repo
            .find_commit(manifest.id.parse().expect("oid"))
            .expect("commit")
            .tree()
            .expect("tree");
        for n in 0..8 {
            assert!(tree
                .get_path(Path::new(&format!("src/fork_{n}.rs")))
                .is_ok());
        }
    }

    #[test]
    fn merge_conflict_reports_paths_and_creates_no_root() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        let (_wa, _ta) = fork_with_change(
            &dir,
            &first.id,
            "fork-a",
            "src/main.rs",
            "fn main() { println!(\"a\"); }\n",
        );
        let (_wb, _tb) = fork_with_change(
            &dir,
            &first.id,
            "fork-b",
            "src/main.rs",
            "fn main() { println!(\"b\"); }\n",
        );

        write(&dir, "staged.txt", "keep-me-staged\n");
        git_force_track(&dir, "staged.txt");
        let index_before = index_entries(&dir);
        let err = merge_forks(&dir, &["fork-a".to_string(), "fork-b".to_string()], "kimi")
            .expect_err("conflicting forks must not merge");
        let text = err.to_string();
        assert!(
            text.contains("src/main.rs"),
            "conflict path not reported: {text}"
        );
        assert!(text.contains("no merge root created"), "{text}");
        assert_eq!(
            index_entries(&dir),
            index_before,
            "a conflicted merge must leave the git index untouched"
        );
        let repo = git2::Repository::open(&dir).expect("repo");
        assert_eq!(
            repo.refname_to_id(LATEST_REF).expect("latest").to_string(),
            first.id,
            "trunk moved despite the conflict"
        );
    }

    #[test]
    fn merge_keeps_an_explicitly_reconciled_trunk_source_path() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        let (_wa, _ta) = fork_with_change(
            &dir,
            &first.id,
            "fork-a",
            "src/main.rs",
            "fn main() { println!(\"a\"); }\n",
        );
        let (_wb, _tb) = fork_with_change(
            &dir,
            &first.id,
            "fork-b",
            "src/main.rs",
            "fn main() { println!(\"b\"); }\n",
        );

        let (manifest, _, _) = merge_forks_resolving(
            &dir,
            &["fork-a".to_string(), "fork-b".to_string()],
            "kimi",
            &["src/main.rs".to_string()],
        )
        .expect("explicit resolution merge");
        let repo = git2::Repository::open(&dir).expect("repo");
        let tree = repo
            .find_commit(manifest.id.parse().expect("oid"))
            .expect("commit")
            .tree()
            .expect("tree");
        let source = tree
            .get_path(Path::new("src/main.rs"))
            .expect("source")
            .to_object(&repo)
            .expect("object")
            .peel_to_blob()
            .expect("blob");
        assert_eq!(source.content(), b"fn main() { println!(\"a\"); }\n");
    }

    #[test]
    fn merge_resolves_fork_control_plane_records_without_masking_work_conflicts() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let plan = ".stateroot/plans/plan-parallel.json";
        let handoff = ".stateroot/handoffs/current.json";
        write(
            &dir,
            plan,
            &json!({"id":"plan-parallel","status":"approved","updated_at":"2026-09-17T10:00:00Z"})
                .to_string(),
        );
        write(&dir, handoff, &json!({"task":"trunk base"}).to_string());
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");

        let (fork_name, _) = fork_root(&dir, &first.id, Some("fork-control"), "cli").expect("fork");
        let wt_tmp = tempfile::tempdir().expect("wt tmp");
        let wt = wt_tmp.path().join("checkout");
        fork_materialize(&dir, &fork_name, &wt, None).expect("materialize");
        write(
            &wt,
            plan,
            &json!({"id":"plan-parallel","status":"done","updated_at":"2026-09-17T11:00:00Z"})
                .to_string(),
        );
        write(&wt, handoff, &json!({"task":"fork execution"}).to_string());
        write(&wt, "src/fork.rs", "pub fn fork_work() {}\n");
        snap_if_changed(&wt, "cursor", "fork completed", None).expect("fork snap");

        write(
            &dir,
            plan,
            &json!({"id":"plan-parallel","status":"active","updated_at":"2026-09-17T10:30:00Z"})
                .to_string(),
        );
        write(
            &dir,
            handoff,
            &json!({"task":"trunk continuity"}).to_string(),
        );
        write(&dir, "src/trunk.rs", "pub fn trunk_work() {}\n");
        snap_if_changed(&dir, "codex", "trunk continued", None).expect("trunk snap");

        let (manifest, _, _) = merge_forks(&dir, &[fork_name], "codex").expect("merge");
        let repo = git2::Repository::open(&dir).expect("repo");
        let tree = repo
            .find_commit(manifest.id.parse().expect("oid"))
            .expect("commit")
            .tree()
            .expect("tree");
        let plan_blob = tree
            .get_path(Path::new(plan))
            .expect("plan")
            .to_object(&repo)
            .expect("object")
            .peel_to_blob()
            .expect("blob");
        let merged_plan: Value = serde_json::from_slice(plan_blob.content()).expect("plan json");
        assert_eq!(merged_plan["status"], "done");
        let handoff_blob = tree
            .get_path(Path::new(handoff))
            .expect("handoff")
            .to_object(&repo)
            .expect("object")
            .peel_to_blob()
            .expect("blob");
        let merged_handoff: Value =
            serde_json::from_slice(handoff_blob.content()).expect("handoff json");
        assert_eq!(merged_handoff["task"], "trunk continuity");
    }

    #[test]
    fn merge_reports_nothing_when_forks_are_contained() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        let (_name, _) = fork_root(&dir, &first.id, Some("fork-still"), "cli").expect("fork");
        let err = merge_forks(&dir, &["fork-still".to_string()], "kimi")
            .expect_err("a fork that never moved contributes nothing");
        assert!(err.to_string().contains("nothing to merge"), "{err}");
    }

    // -- Repair-plan failing fixtures (Phase 0): red until their phase lands --

    #[test]
    fn merge_materializes_after_init_skeleton_and_convenience_files() {
        // CLI `stateroot init` writes the skeleton + convenience layer before
        // the first snap. Those files are gitignored in nested rules and
        // must not turn merge checkout into a conflict.
        let (_tmp, dir) = project();
        crate::local_store::init_skeleton(&dir, "ws-merge", "merge", "local").expect("skeleton");
        write(&dir, "AGENTS.md", "# agents\n");
        write(&dir, ".claude/commands/stateroot.md", "# cmd\n");
        write(&dir, ".cursor/rules/stateroot.mdc", "# rule\n");
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        let (_wt, _) = fork_with_change(
            &dir,
            &first.id,
            "fork-a",
            "src/lib.rs",
            "pub fn merged() {}\n",
        );
        merge_forks(&dir, &["fork-a".to_string()], "kimi").expect("merge");
        assert_eq!(
            std::fs::read_to_string(dir.join("src/lib.rs")).expect("merged file"),
            "pub fn merged() {}\n"
        );
    }

    #[test]
    fn merge_materializes_the_trunk_working_tree() {
        // Audit F2: a successful merge must leave the trunk filesystem equal
        // to the merge root — advancing the ref alone is a false success.
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        let (_wt, _tip) =
            fork_with_change(&dir, &first.id, "fork-a", "src/lib_a.rs", "pub fn a() {}\n");
        let (manifest, _t, _merged) =
            merge_forks(&dir, &["fork-a".to_string()], "kimi").expect("merge");
        let _ = manifest;
        assert!(
            dir.join("src/lib_a.rs").is_file(),
            "merge advanced the ref but left the trunk working tree without the merged file"
        );
        let repo = git2::Repository::open(&dir).expect("repo");
        let statuses = repo.statuses(None).expect("statuses");
        assert!(
            statuses.iter().all(|entry| !entry.status().intersects(
                git2::Status::INDEX_NEW
                    | git2::Status::INDEX_MODIFIED
                    | git2::Status::INDEX_DELETED
                    | git2::Status::INDEX_RENAMED
                    | git2::Status::INDEX_TYPECHANGE
            )),
            "root materialization must not change Git staging state"
        );
    }

    #[test]
    fn merge_preserves_git_tracked_files_excluded_from_roots() {
        let (_tmp, dir) = project();
        write(&dir, ".gitignore", ".github/\n");
        write(&dir, ".github/workflows/ci.yml", "name: CI\n");
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        let repo = git2::Repository::open(&dir).expect("repo");
        let mut index = repo.index().expect("index");
        index
            .add_path(Path::new(".github/workflows/ci.yml"))
            .expect("stage ignored tracked path");
        index.write().expect("write index");
        let tree_id = index.write_tree().expect("tree id");
        let tree = repo.find_tree(tree_id).expect("git tree");
        let signature = git2::Signature::now("test", "test@example.com").expect("signature");
        repo.commit(Some("HEAD"), &signature, &signature, "track CI", &tree, &[])
            .expect("commit tracked CI");
        assert!(
            repo.find_commit(first.id.parse().expect("oid"))
                .expect("root")
                .tree()
                .expect("tree")
                .get_path(Path::new(".github/workflows/ci.yml"))
                .is_err(),
            "ignored paths must stay outside the root tree"
        );
        let (_wt, _) = fork_with_change(
            &dir,
            &first.id,
            "fork-a",
            "src/lib.rs",
            "pub fn merged() {}\n",
        );

        merge_forks(&dir, &["fork-a".to_string()], "kimi").expect("merge");
        assert_eq!(
            std::fs::read_to_string(dir.join(".github/workflows/ci.yml")).expect("ci file"),
            "name: CI\n",
            "a root merge must not delete a Git-tracked path excluded by privacy rules"
        );
    }

    #[test]
    fn merge_preserves_staterootignore_tracked_files() {
        let (_tmp, dir) = project();
        write(&dir, ".staterootignore", "assets/keep.bin\n");
        write(&dir, "assets/keep.bin", "private-bytes");
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        git_force_track(&dir, "assets/keep.bin");
        assert!(
            git2::Repository::open(&dir)
                .expect("repo")
                .find_commit(first.id.parse().expect("oid"))
                .expect("root")
                .tree()
                .expect("tree")
                .get_path(Path::new("assets/keep.bin"))
                .is_err(),
            "staterootignore paths must stay outside the root tree"
        );
        let (_wt, _) = fork_with_change(
            &dir,
            &first.id,
            "fork-a",
            "src/lib.rs",
            "pub fn merged() {}\n",
        );
        merge_forks(&dir, &["fork-a".to_string()], "kimi").expect("merge");
        assert_eq!(
            std::fs::read(dir.join("assets/keep.bin")).expect("kept"),
            b"private-bytes"
        );
    }

    #[cfg(unix)]
    #[test]
    fn merge_preserves_ignored_tracked_symlinks() {
        let (_tmp, dir) = project();
        write(&dir, ".gitignore", "link-dir/\n");
        write(&dir, "link-dir/target.txt", "hello\n");
        write(&dir, "src/main.rs", "fn main() {}\n");
        std::os::unix::fs::symlink("target.txt", dir.join("link-dir/the-link")).expect("symlink");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        git_force_track(&dir, "link-dir/the-link");
        let (_wt, _) = fork_with_change(
            &dir,
            &first.id,
            "fork-a",
            "src/lib.rs",
            "pub fn merged() {}\n",
        );
        merge_forks(&dir, &["fork-a".to_string()], "kimi").expect("merge");
        let link = dir.join("link-dir/the-link");
        let meta = std::fs::symlink_metadata(&link).expect("link meta");
        assert!(
            meta.file_type().is_symlink(),
            "ignored symlink must survive"
        );
        assert_eq!(
            std::fs::read_link(&link).expect("read link"),
            Path::new("target.txt")
        );
    }

    #[test]
    fn merge_backup_skips_untracked_ignored_caches() {
        let (_tmp, dir) = project();
        write(&dir, ".gitignore", "target/\n");
        write(&dir, "src/main.rs", "fn main() {}\n");
        write(&dir, "target/debug/huge.bin", &"x".repeat(1024 * 1024));
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        let repo = git2::Repository::open(&dir).expect("repo");
        let tracked = tracked_excluded_disk_paths(&repo, &dir, None).expect("paths");
        assert!(
            tracked
                .iter()
                .all(|path| !path.components().any(|c| c.as_os_str() == "target")),
            "untracked ignored caches must not enter the backup set: {tracked:?}"
        );
        let (_wt, _) = fork_with_change(
            &dir,
            &first.id,
            "fork-a",
            "src/lib.rs",
            "pub fn merged() {}\n",
        );
        merge_forks(&dir, &["fork-a".to_string()], "kimi").expect("merge");
        assert_eq!(
            std::fs::read(dir.join("target/debug/huge.bin"))
                .expect("cache")
                .len(),
            1024 * 1024
        );
    }

    #[test]
    fn merge_leaves_preexisting_git_index_untouched() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        write(&dir, "staged.txt", "keep-me-staged\n");
        git_force_track(&dir, "staged.txt");
        let (_wt, _) = fork_with_change(
            &dir,
            &first.id,
            "fork-a",
            "src/lib.rs",
            "pub fn merged() {}\n",
        );
        let before = index_entries(&dir);
        assert!(
            before
                .iter()
                .any(|(path, _, _)| Path::new(path) == Path::new("staged.txt")),
            "precondition: staged.txt is in the Git index"
        );
        merge_forks(&dir, &["fork-a".to_string()], "kimi").expect("merge");
        assert_eq!(index_entries(&dir), before);
        assert_eq!(
            std::fs::read_to_string(dir.join("staged.txt")).expect("staged file on disk"),
            "keep-me-staged\n",
            "a staged file outside the merge must survive on disk, not just in the index"
        );
    }

    #[test]
    fn merge_refuses_to_overwrite_a_staged_collision() {
        // The user staged a brand-new file at a path the merge also adds,
        // with different content. That is uncommitted work the checkout
        // would silently overwrite — refuse, change nothing.
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        write(&dir, "src/new.rs", "user staged version\n");
        git_force_track(&dir, "src/new.rs");
        let before = index_entries(&dir);
        let (_wt, _) = fork_with_change(
            &dir,
            &first.id,
            "fork-a",
            "src/new.rs",
            "pub fn fork_version() {}\n",
        );
        let err = merge_forks(&dir, &["fork-a".to_string()], "kimi")
            .expect_err("staged collision must refuse");
        assert!(err.to_string().contains("src/new.rs"), "{err}");
        assert_eq!(index_entries(&dir), before, "index untouched");
        assert_eq!(
            std::fs::read_to_string(dir.join("src/new.rs")).expect("staged file"),
            "user staged version\n",
            "staged bytes survive the refusal"
        );
        let repo = ensure_repo(&dir).expect("repo");
        assert_eq!(
            repo.refname_to_id(LATEST_REF).expect("latest").to_string(),
            first.id,
            "trunk unchanged"
        );
    }

    #[test]
    fn a_dirty_trunk_workspace_refuses_and_nothing_changes() {
        // 6C: uncommitted trunk work is never overwritten by a merge.
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        let (_wt, _tip) =
            fork_with_change(&dir, &first.id, "fork-a", "src/lib_a.rs", "pub fn a() {}\n");
        write(&dir, "src/main.rs", "fn main() { println!(\"dirty\"); }\n");
        let err = merge_forks(&dir, &["fork-a".to_string()], "kimi")
            .expect_err("dirty workspace must refuse");
        assert!(err.to_string().contains("uncommitted"), "{err}");
        assert!(
            !dir.join("src/lib_a.rs").exists(),
            "the merged file must NOT appear after a refusal"
        );
        let repo = git2::Repository::open(&dir).expect("repo");
        assert_eq!(
            repo.refname_to_id(LATEST_REF).expect("latest").to_string(),
            first.id
        );
    }

    #[test]
    fn next_checkpoint_after_a_merge_is_a_noop() {
        // 6C exit invariant: the trunk filesystem equals the merge root, so
        // the next automatic snap is Unchanged.
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        let (_wt, _tip) =
            fork_with_change(&dir, &first.id, "fork-a", "src/lib_a.rs", "pub fn a() {}\n");
        merge_forks(&dir, &["fork-a".to_string()], "kimi").expect("merge");
        match snap_if_changed(&dir, "cli", "auto: checkpoint", None).expect("snap") {
            SnapOutcome::Unchanged { .. } => {}
            SnapOutcome::Created(m, _) => panic!("merge left a dirty workspace; new root {}", m.id),
        }
    }

    #[test]
    fn merge_fails_closed_from_a_fork_worktree() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        let (_wt, _tip) =
            fork_with_change(&dir, &first.id, "fork-a", "src/lib_a.rs", "pub fn a() {}\n");
        let (_wt2, _tip2) =
            fork_with_change(&dir, &first.id, "fork-b", "src/lib_b.rs", "pub fn b() {}\n");
        // Run the merge FROM fork-a's worktree: must refuse with the exact
        // recovery, never redirect the trunk merge into the fork ref.
        let wt_path = registered_worktree_path(&dir, "fork-a").expect("registered");
        let err = merge_forks(&wt_path, &["fork-b".to_string()], "kimi")
            .expect_err("merge from a fork worktree must fail closed");
        assert!(err.to_string().contains("trunk checkout"), "{err}");
    }

    #[test]
    fn a_merged_fork_worktree_is_cleaned_up_but_history_stays() {
        let (_tmp, dir) = project();
        write_json(&dir.join(".stateroot/manifest.json"), &json!({"schema_version":local_store::SCHEMA_MANIFEST_V1,"project_id":"cleanup-fixture"})).unwrap();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        fork_root(&dir, &first.id, Some("fork-a"), "cli").expect("fork");
        let wt_path = managed_worktree_path(&dir, "fork-a").unwrap();
        fork_materialize(&dir, "fork-a", &wt_path, None).expect("managed checkout");
        write(&wt_path, "src/lib_a.rs", "pub fn a() {}\n");
        create_root(&wt_path, "cli", "fork change", None).expect("fork snap");
        merge_forks(&dir, &["fork-a".to_string()], "kimi").expect("merge");
        assert!(
            wt_path.exists(),
            "merge must retain the worktree until explicit cleanup"
        );
        assert!(
            registered_worktree_path(&dir, "fork-a").is_some(),
            "registry entry stays until cleanup"
        );
        assert!(
            fork_cleanup_pending(&dir, "fork-a").is_some(),
            "merge records cleanup_pending instead of blocking on deletion"
        );
        let results = cleanup_merged_forks(&dir, &["fork-a".to_string()]).expect("cleanup");
        assert_eq!(results.len(), 1);
        assert!(
            results[0].cleaned,
            "explicit cleanup should succeed: {results:?}"
        );
        assert!(
            !wt_path.exists(),
            "merged fork worktree must be removed: {}",
            wt_path.display()
        );
        assert!(
            registered_worktree_path(&dir, "fork-a").is_none(),
            "registry entry must go"
        );
        assert!(
            fork_cleanup_pending(&dir, "fork-a").is_none(),
            "successful cleanup clears pending"
        );
        // History stays: the fork ref and record survive the cleanup.
        let repo = git2::Repository::open(&dir).expect("repo");
        assert!(
            repo.refname_to_id(&format!("{FORKS_REF_PREFIX}fork-a"))
                .is_ok(),
            "fork ref must stay as history"
        );
        assert!(
            dir.join(".stateroot/forks/fork-a.json").is_file(),
            "fork record must stay as history"
        );
    }

    #[test]
    fn merge_returns_with_pending_cleanup_and_published_root() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        let (_wt, _tip) =
            fork_with_change(&dir, &first.id, "fork-a", "src/lib_a.rs", "pub fn a() {}\n");
        let start = std::time::Instant::now();
        let (manifest, _, merged) =
            merge_forks(&dir, &["fork-a".to_string()], "kimi").expect("merge");
        assert!(
            start.elapsed() < std::time::Duration::from_secs(5),
            "merge must not wait on worktree deletion"
        );
        assert_eq!(merged[0].name, "fork-a");
        let repo = git2::Repository::open(&dir).expect("repo");
        assert_eq!(
            repo.refname_to_id(LATEST_REF).expect("latest").to_string(),
            manifest.id
        );
        assert!(fork_cleanup_pending(&dir, "fork-a")
            .expect("pending")
            .contains("stateroot merge --cleanup fork-a"));
    }

    #[test]
    fn merge_cleanup_timeout_stays_retryable_then_succeeds_idempotently() {
        let _hooks = TestCleanupHooks;
        TEST_CLEANUP_BUDGET_MS.with(|c| c.set(80));
        TEST_CLEANUP_SLEEP_MS.with(|c| c.set(800));
        let (_tmp, dir) = project();
        write_json(&dir.join(".stateroot/manifest.json"), &json!({"schema_version":local_store::SCHEMA_MANIFEST_V1,"project_id":"cleanup-fixture"})).unwrap();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        let (_wt, _tip) =
            fork_with_change(&dir, &first.id, "fork-a", "src/lib_a.rs", "pub fn a() {}\n");
        merge_forks(&dir, &["fork-a".to_string()], "kimi").expect("merge");
        let wt_path = registered_worktree_path(&dir, "fork-a").expect("registered");
        // Snapshot/evidence retention is separate from the configured deletion
        // wait. Assert that budget and the retained in-flight state directly.
        let first_try =
            cleanup_merged_forks(&dir, &["fork-a".to_string()]).expect("timeout result");
        assert!(!first_try[0].cleaned);
        assert!(
            first_try[0]
                .pending
                .as_deref()
                .unwrap_or("")
                .contains("timed out after 80ms"),
            "timeout is recorded as pending: {:?}",
            first_try[0].pending
        );
        let pending = fork_lifecycle(&dir, "fork-a").unwrap();
        let retained = PathBuf::from(pending["retention"]["directory"].as_str().unwrap());
        assert!(
            retained.join("checkout").exists(),
            "timeout preserves the sealed checkout at its retained locator"
        );
        assert!(get_root(&dir, pending["root"].as_str().unwrap()).is_ok());

        TEST_CLEANUP_SLEEP_MS.with(|c| c.set(0));
        TEST_CLEANUP_BUDGET_MS.with(|c| c.set(0));
        let second = cleanup_merged_forks(&dir, &["fork-a".to_string()]).expect("retry");
        if !second[0].cleaned {
            // The original remover may still own the path after its caller
            // timed out. A retry must not start a second remover against it.
            assert!(second[0].pending.is_some());
            let after_worker = cleanup_merged_forks(&dir, &["fork-a".to_string()]).unwrap();
            assert!(after_worker[0].cleaned);
        }
        assert!(!wt_path.exists());
        let third = cleanup_merged_forks(&dir, &["fork-a".to_string()]).expect("idempotent");
        assert!(third[0].cleaned, "missing path counts as already removed");
        assert!(fork_cleanup_pending(&dir, "fork-a").is_none());
    }

    #[test]
    fn merge_cleanup_cannot_delete_a_reused_path_or_release_a_running_remover() {
        let _hooks = TestCleanupHooks;
        let (_tmp, dir) = project();
        write_json(&dir.join(".stateroot/manifest.json"), &json!({"schema_version":local_store::SCHEMA_MANIFEST_V1,"project_id":"cleanup-fixture"})).unwrap();
        write(&dir, "work.txt", "base");
        let (base, _) = create_root(&dir, "cli", "base", None).unwrap();
        let worktrees = tempfile::tempdir().unwrap();
        let reused = worktrees.path().join("reused");
        fork_root(&dir, &base.id, Some("old-a"), "cli").unwrap();
        fork_materialize(&dir, "old-a", &reused, None).unwrap();
        let (captured_tx, captured_rx) = std::sync::mpsc::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        let source = dir.clone();
        let delayed = std::thread::spawn(move || {
            TEST_BEFORE_CLEANUP_PATH_LOCK.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move |_| {
                    captured_tx.send(()).unwrap();
                    resume_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                }))
            });
            cleanup_merged_forks(&source, &["old-a".into()]).unwrap()
        });
        captured_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            !cleanup_merged_forks(&dir, &["old-a".into()]).unwrap()[0].cleaned,
            "same-fork transitions share operation ownership"
        );
        resume_tx.send(()).unwrap();
        assert!(delayed.join().unwrap()[0].cleaned);
        fork_root(&dir, &base.id, Some("new-b"), "cli").unwrap();
        fork_materialize(&dir, "new-b", &reused, None).unwrap();
        write(&reused, "new-work.txt", "B owns this path");
        assert!(cleanup_merged_forks(&dir, &["old-a".into()]).unwrap()[0].cleaned);
        assert_eq!(
            std::fs::read_to_string(reused.join("new-work.txt")).unwrap(),
            "B owns this path"
        );
        assert_eq!(local_store::fork_context(&reused).unwrap().fork, "new-b");

        let timed = worktrees.path().join("timed");
        fork_root(&dir, &base.id, Some("timed-c"), "cli").unwrap();
        fork_materialize(&dir, "timed-c", &timed, None).unwrap();
        let (running_tx, running_rx) = std::sync::mpsc::channel();
        let (finish_tx, finish_rx) = std::sync::mpsc::channel();
        TEST_CLEANUP_BUDGET_MS.with(|value| value.set(20));
        TEST_CLEANUP_WORKER_PAUSE.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |_| {
                running_tx.send(()).unwrap();
                finish_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            }))
        });
        let timed_out = cleanup_merged_forks(&dir, &["timed-c".into()]).unwrap();
        assert!(timed_out[0]
            .pending
            .as_deref()
            .unwrap()
            .contains("timed out"));
        running_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        // Simulate external disappearance while the delayed remover is still
        // running. The normal materializer must not reuse its destination.
        assert!(
            !timed.exists(),
            "retirement already moved the sealed checkout"
        );
        fork_root(&dir, &base.id, Some("later-d"), "cli").unwrap();
        let blocked = fork_materialize(&dir, "later-d", &timed, None);
        assert!(blocked.is_err());
        assert!(!timed.exists());
        finish_tx.send(()).unwrap();
        // Wait for worker ownership to end without clearing C's registry,
        // then exercise that stale entry against a genuinely new D.
        drop(fork_worktree_path_guard(&Repository::open(&dir).unwrap(), &timed).unwrap());
        fork_materialize(&dir, "later-d", &timed, None).unwrap();
        write(&timed, "later-work.txt", "D owns this path");
        let stale = cleanup_merged_forks(&dir, &["timed-c".into()]).unwrap();
        assert!(
            stale[0].cleaned,
            "retained C closure can finish without touching D"
        );
        assert_eq!(
            std::fs::read_to_string(timed.join("later-work.txt")).unwrap(),
            "D owns this path"
        );
        assert_eq!(local_store::fork_context(&timed).unwrap().fork, "later-d");
        assert!(reused.join("new-work.txt").is_file());
    }

    #[test]
    fn merge_cleanup_failure_stays_retryable() {
        let _hooks = TestCleanupHooks;
        TEST_CLEANUP_FORCE_ERR.with(|c| c.set(true));
        let (_tmp, dir) = project();
        write_json(&dir.join(".stateroot/manifest.json"), &json!({"schema_version":local_store::SCHEMA_MANIFEST_V1,"project_id":"cleanup-fixture"})).unwrap();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        let (_wt, _tip) =
            fork_with_change(&dir, &first.id, "fork-a", "src/lib_a.rs", "pub fn a() {}\n");
        merge_forks(&dir, &["fork-a".to_string()], "kimi").expect("merge");
        let failed = cleanup_merged_forks(&dir, &["fork-a".to_string()]).expect("forced fail");
        assert!(!failed[0].cleaned);
        assert!(failed[0]
            .pending
            .as_deref()
            .unwrap_or("")
            .contains("injected cleanup failure"));
        TEST_CLEANUP_FORCE_ERR.with(|c| c.set(false));
        let recovered = cleanup_merged_forks(&dir, &["fork-a".to_string()]).expect("recover");
        assert!(recovered[0].cleaned);
    }

    #[test]
    fn concurrent_trunk_snaps_form_one_chain_not_orphaned_siblings() {
        // Audit F6 (Phase 4): concurrent same-ref snaps must serialize into
        // ONE causal chain. Note the invariant is NOT "every racer produces
        // a root" — a snap may legitimately capture several racers' files,
        // leaving later racers Unchanged. The invariants are: every created
        // root is reachable from latest, the chain is unbroken, and the
        // final tree carries every racer's file.
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        let (first, _) = create_root(&dir, "cli", "first", None).expect("snap");
        let mut handles = Vec::new();
        for i in 0..8 {
            let d = dir.clone();
            handles.push(std::thread::spawn(move || {
                write(
                    &d,
                    &format!("src/f{i}.rs"),
                    &format!("pub fn f{i}() {{}}\n"),
                );
                match snap_if_changed(&d, "cli", "race", None) {
                    Ok(outcome) => Some(outcome),
                    // Losing the CAS race after every retry is legitimate
                    // under real contention (slow runners) — the invariant
                    // is the unbroken chain below, not that THIS racer
                    // landed a root.
                    Err(RootsError::RefCas(crate::safe_io::RefCasError::Moved { .. })) => None,
                    // Same class: the ref lock stayed with a live winner past
                    // the bounded budget. Production degrades honestly here
                    // (the caller reports the skip; the next mutation
                    // retries) — the chain invariant is what's under test.
                    Err(RootsError::RefCas(crate::safe_io::RefCasError::Lock(
                        crate::safe_io::LockError::Timeout { .. },
                    ))) => None,
                    Err(e) => panic!("snap: {e}"),
                }
            }));
        }
        let mut created = std::collections::BTreeSet::new();
        for h in handles {
            if let Some(SnapOutcome::Created(m, _)) = h.join().expect("join") {
                created.insert(m.id);
            }
        }
        assert!(!created.is_empty(), "at least one snap must land");
        let repo = ensure_repo(&dir).expect("repo");
        let mut chain = Vec::new();
        let mut current = repo.refname_to_id(LATEST_REF).ok();
        while let Some(oid) = current {
            chain.push(oid.to_string());
            let commit = repo.find_commit(oid).expect("commit");
            // Single-parent line only: any merge-shaped commit here means a
            // broken chain in this scenario.
            assert!(
                commit.parent_count() <= 1,
                "chain broke into a merge shape: {oid}"
            );
            current = commit.parent_id(0).ok();
        }
        assert_eq!(
            chain.last().map(String::as_str),
            Some(first.id.as_str()),
            "the chain must reach back to the first root"
        );
        let reachable: std::collections::BTreeSet<_> = chain.iter().cloned().collect();
        let orphaned: Vec<_> = created.difference(&reachable).collect();
        assert!(
            orphaned.is_empty(),
            "{} roots were created but are unreachable from latest — same-ref writes formed siblings, not a chain",
            orphaned.len()
        );
        let tip_tree = repo
            .find_commit(repo.refname_to_id(LATEST_REF).expect("latest"))
            .expect("commit")
            .tree()
            .expect("tree");
        for i in 0..8 {
            assert!(
                tip_tree
                    .get_path(Path::new(&format!("src/f{i}.rs")))
                    .is_ok(),
                "racer {i}'s file lost despite the chain"
            );
        }
    }

    // -- Native wiki record merges (inbox append / log prepend) and the
    //    documented trunk-preserving policy for mutable operational caches --

    fn tree_text(repo: &git2::Repository, root_id: &str, path: &str) -> String {
        let tree = repo
            .find_commit(root_id.parse().expect("oid"))
            .expect("commit")
            .tree()
            .expect("tree");
        let blob = repo
            .find_blob(tree.get_path(Path::new(path)).expect("path").id())
            .expect("blob");
        String::from_utf8(blob.content().to_vec()).expect("utf8")
    }

    /// Fork from `root_id`, materialize, run `work` on the checkout, then pin
    /// the fork lineage (store-only changes never trigger an automatic snap,
    /// so this uses an explicit root).
    fn fork_with_work(
        dir: &Path,
        root_id: &str,
        name: &str,
        work: impl FnOnce(&Path),
    ) -> (tempfile::TempDir, String) {
        let (fork_name, _) = fork_root(dir, root_id, Some(name), "cli").expect("fork");
        let wt_tmp = tempfile::tempdir().expect("wt tmp");
        let wt = wt_tmp.path().join("checkout");
        fork_materialize(dir, &fork_name, &wt, None).expect("materialize");
        work(&wt);
        let (manifest, _) = create_root(&wt, "kimi", "fork work", None).expect("fork snap");
        (wt_tmp, manifest.id)
    }

    #[test]
    fn merge_preserves_native_wiki_inbox_appends_from_three_forks() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        crate::wiki::ensure_layout(&dir).expect("layout");
        crate::wiki::append_inbox_bullets(&dir, &["shared base observation about merges".into()])
            .expect("base bullet");
        let (base, _) = create_root(&dir, "cli", "base", None).expect("snap");

        let (_wa, _) = fork_with_work(&dir, &base.id, "fork-alpha", |wt| {
            crate::wiki::append_inbox_bullets(wt, &["alpha note about durable segments".into()])
                .expect("alpha");
        });
        let (_wb, _) = fork_with_work(&dir, &base.id, "fork-beta", |wt| {
            crate::wiki::append_inbox_bullets(wt, &["beta note about compiler caches".into()])
                .expect("beta");
        });
        let (_wg, _) = fork_with_work(&dir, &base.id, "fork-gamma", |wt| {
            crate::wiki::append_inbox_bullets(wt, &["gamma note about lineage proofs".into()])
                .expect("gamma");
        });
        crate::wiki::append_inbox_bullets(&dir, &["trunk note about shared intelligence".into()])
            .expect("trunk");
        create_root(&dir, "cli", "trunk continued", None).expect("trunk snap");

        let (manifest, _, merged) = merge_forks(
            &dir,
            &[
                "fork-alpha".to_string(),
                "fork-beta".to_string(),
                "fork-gamma".to_string(),
            ],
            "kimi",
        )
        .expect("native inbox appends merge cleanly");
        assert_eq!(merged.len(), 3);
        let repo = git2::Repository::open(&dir).expect("repo");
        let inbox = tree_text(&repo, &manifest.id, WIKI_INBOX_PATH);
        assert!(
            inbox.starts_with("---\ntype: Inbox\nstatus: draft\n---\n"),
            "single native frontmatter preserved: {inbox}"
        );
        assert_eq!(
            inbox.matches("---").count(),
            2,
            "exactly one frontmatter block: {inbox}"
        );
        let bullets = [
            "shared base observation about merges",
            "trunk note about shared intelligence",
            "alpha note about durable segments",
            "beta note about compiler caches",
            "gamma note about lineage proofs",
        ];
        for bullet in bullets {
            assert_eq!(
                inbox.matches(&format!("- {bullet}\n")).count(),
                1,
                "bullet appears exactly once: {bullet}\n{inbox}"
            );
        }
        assert_eq!(
            inbox.lines().filter(|line| line.starts_with("- ")).count(),
            5,
            "base once plus trunk and three fork contributions: {inbox}"
        );
        let positions: Vec<usize> = [
            "shared base observation",
            "trunk note",
            "alpha note",
            "beta note",
            "gamma note",
        ]
        .iter()
        .map(|needle| inbox.find(needle).expect("present"))
        .collect();
        assert!(
            positions.windows(2).all(|pair| pair[0] < pair[1]),
            "base first, trunk next, forks in fold order: {inbox}"
        );
        let live = std::fs::read_to_string(dir.join(WIKI_INBOX_PATH)).expect("live inbox");
        assert_eq!(live, inbox, "materialized trunk matches the merged root");
    }

    #[test]
    fn merge_preserves_native_wiki_log_prepends_same_day_and_new_day() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        crate::wiki::ensure_layout(&dir).expect("layout");
        let base_log = "# Directory Update Log\n\n## 2020-01-01\n* **Update**: base historical event\n  with a continuation line\n";
        write(&dir, WIKI_LOG_PATH, base_log);
        let (base, _) = create_root(&dir, "cli", "base", None).expect("snap");
        let today = now_rfc3339()[..10].to_string();

        let (_wa, _) = fork_with_work(&dir, &base.id, "fork-alpha", |wt| {
            crate::wiki::append_log(wt, "fork alpha same-day event").expect("alpha log");
        });
        // A new-day prepend rendered exactly as append_log writes it.
        let (_wb, _) = fork_with_work(&dir, &base.id, "fork-beta", |wt| {
            write(
                wt,
                WIKI_LOG_PATH,
                "# Directory Update Log\n\n## 2020-06-15\n* **Update**: fork beta new-day event\n\n## 2020-01-01\n* **Update**: base historical event\n  with a continuation line\n",
            );
        });
        crate::wiki::append_log(&dir, "trunk same-day event").expect("trunk log");
        create_root(&dir, "cli", "trunk continued", None).expect("trunk snap");

        let (manifest, _, _) = merge_forks(
            &dir,
            &["fork-alpha".to_string(), "fork-beta".to_string()],
            "kimi",
        )
        .expect("native log prepends merge cleanly");
        let repo = git2::Repository::open(&dir).expect("repo");
        let log = tree_text(&repo, &manifest.id, WIKI_LOG_PATH);
        assert!(log.starts_with("# Directory Update Log\n"), "{log}");
        assert_eq!(
            log.matches(&format!("## {today}")).count(),
            1,
            "one shared same-day group: {log}"
        );
        let today_pos = log.find(&format!("## {today}")).expect("today group");
        let beta_pos = log.find("## 2020-06-15").expect("new-day group");
        let base_pos = log.find("## 2020-01-01").expect("base group");
        assert!(
            today_pos < beta_pos && beta_pos < base_pos,
            "date groups stay newest-first: {log}"
        );
        let trunk_event = log
            .find("* **Update**: trunk same-day event")
            .expect("trunk event");
        let alpha_event = log
            .find("* **Update**: fork alpha same-day event")
            .expect("alpha event");
        assert!(
            today_pos < trunk_event && trunk_event < alpha_event && alpha_event < beta_pos,
            "trunk entry first inside the shared day group: {log}"
        );
        assert!(
            log.contains("* **Update**: fork beta new-day event"),
            "{log}"
        );
        assert!(
            log.ends_with(
                "## 2020-01-01\n* **Update**: base historical event\n  with a continuation line\n"
            ),
            "base group intact with multiline content: {log}"
        );
    }

    #[test]
    fn prepare_merge_attempt_folds_native_records_without_conflicts() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        crate::wiki::ensure_layout(&dir).expect("layout");
        crate::wiki::append_inbox_bullets(&dir, &["shared base observation about merges".into()])
            .expect("base bullet");
        write(
            &dir,
            WIKI_LOG_PATH,
            "# Directory Update Log\n\n## 2020-01-01\n* **Update**: base historical event\n",
        );
        write(
            &dir,
            SPOOL_CURRENT_PATH,
            "{\"schema_version\":\"stateroot.observations.projection.v1\",\"updated_at\":\"base\"}\n",
        );
        write(
            &dir,
            INGEST_GOV_PATH,
            "{\"last_input_sha256\":\"basehash\",\"last_run_at\":\"2020-01-01T00:00:00Z\"}\n",
        );
        let (base, _) = create_root(&dir, "cli", "base", None).expect("snap");

        let (_wa, _) = fork_with_work(&dir, &base.id, "fork-alpha", |wt| {
            crate::wiki::append_inbox_bullets(wt, &["alpha note about durable segments".into()])
                .expect("alpha");
            crate::wiki::append_log(wt, "fork alpha ingest event").expect("alpha log");
            write(
                wt,
                SPOOL_CURRENT_PATH,
                "{\"schema_version\":\"stateroot.observations.projection.v1\",\"updated_at\":\"fork\"}\n",
            );
            write(
                wt,
                INGEST_GOV_PATH,
                "{\"last_input_sha256\":\"forkhash\",\"last_run_at\":\"2020-06-15T00:00:00Z\"}\n",
            );
        });
        crate::wiki::append_inbox_bullets(&dir, &["trunk note about shared intelligence".into()])
            .expect("trunk");
        crate::wiki::append_log(&dir, "trunk ingest event").expect("trunk log");
        write(
            &dir,
            SPOOL_CURRENT_PATH,
            "{\"schema_version\":\"stateroot.observations.projection.v1\",\"updated_at\":\"trunk\"}\n",
        );
        write(
            &dir,
            INGEST_GOV_PATH,
            "{\"last_input_sha256\":\"trunkhash\",\"last_run_at\":\"2020-03-01T00:00:00Z\"}\n",
        );
        create_root(&dir, "cli", "trunk continued", None).expect("trunk snap");

        let attempt =
            prepare_merge_attempt(&dir, &["fork-alpha".to_string()], "kimi").expect("prepare");
        assert_eq!(
            attempt.state, "ready",
            "native records fold without attention: {:?}",
            attempt.conflicts
        );
        assert!(attempt.conflicts.is_empty(), "{:?}", attempt.conflicts);
        assert!(attempt.worktree.is_none());
        abort_merge_attempt(&dir, &attempt.id).expect("abort");
    }

    #[test]
    fn prepared_merge_rebuilds_capture_frontiers_and_retains_delegation_owners() {
        use crate::observations::{capture, session_watermark, CaptureRequest, SessionWatermark};

        let (_tmp, dir) = project();
        crate::local_store::ensure_collab_files(&dir.join(".stateroot"), &mut Vec::new()).unwrap();
        write(&dir, "starter.txt", "shared base");

        let observe = |path: &Path, id: &str| {
            capture(
                path,
                CaptureRequest {
                    ts: "2026-11-25T11:02:02Z".into(),
                    event: "post_tool_use".into(),
                    harness: "cursor".into(),
                    session_id: Some("shared".into()),
                    session_identity: "native".into(),
                    event_identity: Some(("tool_use_id".into(), id.into())),
                    text: id.into(),
                    kind_hint: None,
                    tool: None,
                    excerpt: None,
                    source: None,
                    local_payload: None,
                    source_status: "complete".into(),
                    meta: None,
                },
            )
            .unwrap();
        };
        crate::wiki::ensure_layout(&dir).unwrap();
        observe(&dir, "baseline");
        let (base, _) = create_root(&dir, "cli", "base", None).unwrap();
        let delegation = ".stateroot/delegations/portraits.json";
        let log = ".stateroot/delegations/portraits.log";
        let lock = ".stateroot/delegations/locks/portraits.lock.guard";
        let (frontend, frontend_tip) = fork_with_work(&dir, &base.id, "frontend", |worktree| {
            observe(worktree, "fork-event");
            crate::observations::seal_session(worktree, "cursor", Some("shared")).unwrap();
            crate::wiki::write_page(worktree, "child", "# child", "child page", "note", None)
                .unwrap();
            write(
                worktree,
                ".stateroot/synthesis-gov.json",
                r#"{"runs_today":1}"#,
            );
            write(worktree, "frontend.txt", "portrait works");
            write(worktree, delegation, "retained fork outcome");
            write(worktree, log, "retained worker log");
            write(worktree, lock, "local worker guard");
        });
        observe(&dir, "trunk-event");
        // A capture that advanced since the walker took its stat must
        // produce a complete generation and leave the writer's file intact.
        let segment = ".stateroot/spool/segments/cursor__shared.jsonl";
        let file = dir.join(segment);
        let (generation, cacheable) = read_validated(&file, 1, (0, 0), segment).unwrap();
        assert!(!cacheable);
        assert_eq!(generation, std::fs::read(&file).unwrap());
        assert!(generation.ends_with(b"\n"));
        crate::observations::seal_session(&dir, "cursor", Some("shared")).unwrap();
        crate::wiki::write_page(&dir, "main", "# main", "main page", "note", None).unwrap();
        write(&dir, ".stateroot/synthesis-gov.json", r#"{"runs_today":2}"#);
        write(&dir, delegation, "trunk worker state");
        let (trunk, _) = create_root(&dir, "cli", "trunk observation", None).unwrap();

        let attempt = prepare_merge_attempt(&dir, &["frontend".into()], "cli").unwrap();
        assert_eq!(attempt.state, "ready", "{attempt:?}");
        let staged = stage_merge_attempt(&dir, &attempt.id, &[]).unwrap();
        let candidate = PathBuf::from(staged.worktree.unwrap());
        let SessionWatermark::Present(staged_frontier) =
            session_watermark(&candidate, "cursor", "shared")
        else {
            panic!("the candidate must have the merged frontier");
        };
        assert_eq!(staged_frontier.records, 3);
        assert!(!candidate
            .join(".stateroot/spool/segments/cursor__shared.sealed.json")
            .exists());
        let index = crate::wiki::read_index(&candidate);
        assert!(
            index.contains("pages/main.md") && index.contains("pages/child.md"),
            "{index}"
        );
        assert_eq!(
            std::fs::read_to_string(candidate.join(".stateroot/synthesis-gov.json")).unwrap(),
            r#"{"runs_today":2}"#
        );
        assert_eq!(
            std::fs::read_to_string(candidate.join(delegation)).unwrap(),
            "trunk worker state"
        );
        assert!(!candidate.join(log).exists());
        assert!(!candidate.join(lock).exists());

        // A live capture and a worker update must both survive publication.
        observe(&dir, "late-trunk-event");
        write(&dir, delegation, "new live trunk worker state");
        let (merged, _, _) = continue_merge_attempt(&dir, &attempt.id, &[]).unwrap();
        assert_eq!(merged.parents, vec![trunk.id, frontend_tip.clone()]);
        let SessionWatermark::Present(published) = session_watermark(&dir, "cursor", "shared")
        else {
            panic!("the published frontier must be readable");
        };
        assert_eq!(published.records, 4);
        assert_eq!(
            std::fs::read_to_string(dir.join(delegation)).unwrap(),
            "new live trunk worker state"
        );
        assert!(!dir.join(log).exists());
        assert!(!dir.join(lock).exists());
        let repo = Repository::open(&dir).unwrap();
        let retained = repo
            .find_commit(frontend_tip.parse().unwrap())
            .unwrap()
            .tree()
            .unwrap();
        assert!(retained.get_path(Path::new(delegation)).is_ok());
        assert!(retained.get_path(Path::new(log)).is_ok());
        assert!(retained.get_path(Path::new(lock)).is_err());
        assert!(frontend.path().join("checkout").join(lock).is_file());
    }

    #[test]
    fn prepare_and_stage_report_unsupported_operational_writes_before_publish() {
        let (_tmp, dir) = project();
        write(&dir, "starter.txt", "base");
        let (base, _) = create_root(&dir, "cli", "base", None).unwrap();
        let unsupported = ".stateroot/unknown-runtime/state.json";
        let (_fork, tip) = fork_with_work(&dir, &base.id, "backend", |worktree| {
            write(worktree, "backend.txt", "accepted work");
            write(worktree, unsupported, r#"{"owner":"foreign"}"#);
        });

        let attempt = prepare_merge_attempt(&dir, &["backend".into()], "cli").unwrap();
        assert_eq!(attempt.state, "attention");
        assert!(attempt.conflicts.is_empty());
        assert_eq!(attempt.publication_blockers, [unsupported]);
        let candidate = PathBuf::from(attempt.worktree.unwrap());
        let staged = stage_merge_attempt(&dir, &attempt.id, &[]).unwrap();
        assert_eq!(staged.publication_blockers, [unsupported]);
        assert!(staged.staged_tree.is_none());
        assert!(continue_merge_attempt(&dir, &attempt.id, &[])
            .unwrap_err()
            .to_string()
            .contains(unsupported));
        assert_eq!(
            latest_root(&dir).unwrap().as_deref(),
            Some(base.id.as_str())
        );
        assert!(!dir.join("backend.txt").exists());

        std::fs::remove_file(candidate.join(unsupported)).unwrap();
        let staged = stage_merge_attempt(&dir, &attempt.id, &[]).unwrap();
        assert_eq!(staged.state, "staged");
        assert!(staged.publication_blockers.is_empty());
        let (merged, _, _) = continue_merge_attempt(&dir, &attempt.id, &[]).unwrap();
        assert_eq!(merged.parents, vec![base.id, tip]);
        assert_eq!(
            std::fs::read_to_string(dir.join("backend.txt")).unwrap(),
            "accepted work"
        );
    }

    #[test]
    fn merge_keeps_trunk_operational_projections_and_preserves_immutable_spool() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        write(
            &dir,
            ".stateroot/spool/observations.jsonl",
            "{\"legacy\":\"row1\"}\n",
        );
        write(&dir, SPOOL_CURRENT_PATH, "{\"updated_at\":\"base\"}\n");
        write(
            &dir,
            INGEST_GOV_PATH,
            "{\"last_input_sha256\":\"basehash\",\"last_run_at\":\"2020-01-01T00:00:00Z\"}\n",
        );
        let (base, _) = create_root(&dir, "cli", "base", None).expect("snap");

        let segment =
            ".stateroot/spool/segments/kimi__session-00000000-1111-2222-3333-444444444444.jsonl";
        let history = ".stateroot/handoffs/history/2020-06-15T00-00-00Z-kimi.json";
        let (_wa, _) = fork_with_work(&dir, &base.id, "fork-alpha", |wt| {
            write(wt, SPOOL_CURRENT_PATH, "{\"updated_at\":\"fork\"}\n");
            write(
                wt,
                INGEST_GOV_PATH,
                "{\"last_input_sha256\":\"forkhash\",\"last_run_at\":\"2020-06-15T00:00:00Z\"}\n",
            );
            write(
                wt,
                segment,
                "{\"id\":\"cap_fork\",\"event\":\"fork capture\"}\n",
            );
            write(wt, history, "{\"id\":\"h-fork\"}\n");
        });
        write(&dir, SPOOL_CURRENT_PATH, "{\"updated_at\":\"trunk\"}\n");
        write(
            &dir,
            INGEST_GOV_PATH,
            "{\"last_input_sha256\":\"trunkhash\",\"last_run_at\":\"2020-03-01T00:00:00Z\"}\n",
        );
        create_root(&dir, "cli", "trunk continued", None).expect("trunk snap");

        let (manifest, _, _) =
            merge_forks(&dir, &["fork-alpha".to_string()], "kimi").expect("merge");
        let repo = git2::Repository::open(&dir).expect("repo");
        assert_eq!(
            tree_text(&repo, &manifest.id, SPOOL_CURRENT_PATH),
            "{\"updated_at\":\"trunk\"}\n",
            "mutable projection: trunk preserved"
        );
        assert_eq!(
            tree_text(&repo, &manifest.id, INGEST_GOV_PATH),
            "{\"last_input_sha256\":\"trunkhash\",\"last_run_at\":\"2020-03-01T00:00:00Z\"}\n",
            "compiler cache: trunk preserved"
        );
        assert_eq!(
            tree_text(&repo, &manifest.id, ".stateroot/spool/observations.jsonl"),
            "{\"legacy\":\"row1\"}\n",
            "legacy spool untouched"
        );
        assert_eq!(
            tree_text(&repo, &manifest.id, segment),
            "{\"id\":\"cap_fork\",\"event\":\"fork capture\"}\n",
            "immutable fork segment retained"
        );
        assert_eq!(
            tree_text(&repo, &manifest.id, history),
            "{\"id\":\"h-fork\"}\n",
            "handoff history retained"
        );
    }

    #[test]
    fn merge_fails_closed_on_non_native_wiki_changes() {
        // An authored wiki page edited on both sides never auto-merges.
        {
            let (_tmp, dir) = project();
            write(&dir, "src/main.rs", "fn main() {}\n");
            crate::wiki::ensure_layout(&dir).expect("layout");
            write(&dir, ".stateroot/wiki/pages/guide.md", "guide v1\n");
            let (base, _) = create_root(&dir, "cli", "base", None).expect("snap");
            let (_wa, _) = fork_with_work(&dir, &base.id, "fork-alpha", |wt| {
                write(wt, ".stateroot/wiki/pages/guide.md", "guide fork\n");
            });
            write(&dir, ".stateroot/wiki/pages/guide.md", "guide trunk\n");
            let (trunk, _) = create_root(&dir, "cli", "trunk", None).expect("trunk");
            let err = merge_forks(&dir, &["fork-alpha".to_string()], "kimi")
                .expect_err("authored page conflict must not auto-merge");
            assert!(
                err.to_string().contains(".stateroot/wiki/pages/guide.md"),
                "{err}"
            );
            let repo = git2::Repository::open(&dir).expect("repo");
            assert_eq!(
                repo.refname_to_id(LATEST_REF).expect("latest").to_string(),
                trunk.id,
                "trunk unmoved by the failed merge"
            );
        }
        // Inbox frontmatter rewritten: not a pure native append.
        {
            let (_tmp, dir) = project();
            write(&dir, "src/main.rs", "fn main() {}\n");
            crate::wiki::ensure_layout(&dir).expect("layout");
            crate::wiki::append_inbox_bullets(
                &dir,
                &["shared base observation about merges".into()],
            )
            .expect("base bullet");
            let (base, _) = create_root(&dir, "cli", "base", None).expect("snap");
            let (_wa, _) = fork_with_work(&dir, &base.id, "fork-alpha", |wt| {
                let path = wt.join(WIKI_INBOX_PATH);
                let text = std::fs::read_to_string(&path).expect("inbox");
                let rewritten = text.replacen("status: draft", "status: published", 1);
                std::fs::write(
                    &path,
                    format!("{rewritten}- alpha note about durable segments\n"),
                )
                .expect("write");
            });
            crate::wiki::append_inbox_bullets(
                &dir,
                &["trunk note about shared intelligence".into()],
            )
            .expect("trunk");
            create_root(&dir, "cli", "trunk", None).expect("trunk");
            let err = merge_forks(&dir, &["fork-alpha".to_string()], "kimi")
                .expect_err("frontmatter rewrite must fail closed");
            assert!(err.to_string().contains(WIKI_INBOX_PATH), "{err}");
        }
        // A shared base bullet rewritten mid-file: not a pure native append.
        {
            let (_tmp, dir) = project();
            write(&dir, "src/main.rs", "fn main() {}\n");
            crate::wiki::ensure_layout(&dir).expect("layout");
            crate::wiki::append_inbox_bullets(
                &dir,
                &["shared base observation about merges".into()],
            )
            .expect("base bullet");
            let (base, _) = create_root(&dir, "cli", "base", None).expect("snap");
            let (_wa, _) = fork_with_work(&dir, &base.id, "fork-alpha", |wt| {
                let path = wt.join(WIKI_INBOX_PATH);
                let text = std::fs::read_to_string(&path).expect("inbox");
                let rewritten = text.replacen(
                    "shared base observation about merges",
                    "rewritten base observation",
                    1,
                );
                std::fs::write(
                    &path,
                    format!("{rewritten}- alpha note about durable segments\n"),
                )
                .expect("write");
            });
            crate::wiki::append_inbox_bullets(
                &dir,
                &["trunk note about shared intelligence".into()],
            )
            .expect("trunk");
            create_root(&dir, "cli", "trunk", None).expect("trunk");
            let err = merge_forks(&dir, &["fork-alpha".to_string()], "kimi")
                .expect_err("base rewrite must fail closed");
            assert!(err.to_string().contains(WIKI_INBOX_PATH), "{err}");
        }
        // A log rewritten with a non-date heading: unrecognized shape.
        {
            let (_tmp, dir) = project();
            write(&dir, "src/main.rs", "fn main() {}\n");
            crate::wiki::ensure_layout(&dir).expect("layout");
            write(
                &dir,
                WIKI_LOG_PATH,
                "# Directory Update Log\n\n## 2020-01-01\n* **Update**: base historical event\n",
            );
            let (base, _) = create_root(&dir, "cli", "base", None).expect("snap");
            let (_wa, _) = fork_with_work(&dir, &base.id, "fork-alpha", |wt| {
                write(
                    wt,
                    WIKI_LOG_PATH,
                    "# Directory Update Log\n\n## Notes\n* fork authored note\n",
                );
            });
            crate::wiki::append_log(&dir, "trunk ingest event").expect("trunk log");
            create_root(&dir, "cli", "trunk", None).expect("trunk");
            let err = merge_forks(&dir, &["fork-alpha".to_string()], "kimi")
                .expect_err("non-date log headings must fail closed");
            assert!(err.to_string().contains(WIKI_LOG_PATH), "{err}");
        }
    }

    #[test]
    fn merge_reports_source_conflicts_without_masking_by_native_wiki_merges() {
        let (_tmp, dir) = project();
        write(&dir, "src/main.rs", "fn main() {}\n");
        crate::wiki::ensure_layout(&dir).expect("layout");
        crate::wiki::append_inbox_bullets(&dir, &["shared base observation about merges".into()])
            .expect("base bullet");
        let (base, _) = create_root(&dir, "cli", "base", None).expect("snap");
        let (_wa, _) = fork_with_work(&dir, &base.id, "fork-alpha", |wt| {
            crate::wiki::append_inbox_bullets(wt, &["alpha note about durable segments".into()])
                .expect("alpha");
            crate::wiki::append_log(wt, "fork alpha ingest event").expect("alpha log");
            write(wt, "src/main.rs", "fn main() { println!(\"fork\"); }\n");
        });
        crate::wiki::append_inbox_bullets(&dir, &["trunk note about shared intelligence".into()])
            .expect("trunk");
        crate::wiki::append_log(&dir, "trunk ingest event").expect("trunk log");
        write(&dir, "src/main.rs", "fn main() { println!(\"trunk\"); }\n");
        let (trunk, _) = create_root(&dir, "cli", "trunk", None).expect("trunk");
        let err = merge_forks(&dir, &["fork-alpha".to_string()], "kimi")
            .expect_err("source conflict stays fail-closed");
        let text = err.to_string();
        assert!(text.contains("src/main.rs"), "{text}");
        assert!(
            !text.contains(WIKI_INBOX_PATH) && !text.contains(WIKI_LOG_PATH),
            "native wiki records folded away from the conflict report: {text}"
        );
        let repo = git2::Repository::open(&dir).expect("repo");
        assert_eq!(
            repo.refname_to_id(LATEST_REF).expect("latest").to_string(),
            trunk.id,
            "trunk unmoved by the failed merge"
        );
    }

    #[test]
    fn native_record_merge_is_idempotent_and_keeps_parallel_identical_events() {
        let base_inbox = "---\ntype: Inbox\nstatus: draft\n---\n\n# Inbox\n\nDeterministic distill floor — unique mined notes awaiting compile.\n- shared base observation about merges\n";
        let ours = format!("{base_inbox}- trunk note about shared intelligence\n");
        let theirs = format!("{base_inbox}- alpha note about durable segments\n");
        let merged = merge_native_inbox(base_inbox, &ours, &theirs).expect("inbox merge");
        // Replays never multiply the shared base or remove an entry.
        assert_eq!(
            merge_native_inbox(base_inbox, &merged, &theirs).as_deref(),
            Some(merged.as_str())
        );
        assert_eq!(
            merge_native_inbox(base_inbox, &ours, &merged).as_deref(),
            Some(merged.as_str())
        );
        // A normalized duplicate collapses exactly like the writer's dedup.
        let dup = format!("{base_inbox}- Trunk   note about shared intelligence\n");
        assert_eq!(
            merge_native_inbox(base_inbox, &ours, &dup).as_deref(),
            Some(ours.as_str())
        );
        // Anything but pure appends is not recognized.
        assert!(merge_native_inbox(
            base_inbox,
            &ours,
            &base_inbox.replace("status: draft", "status: published")
        )
        .is_none());
        assert!(merge_native_inbox(base_inbox, &ours, &format!("{base_inbox}- tiny\n")).is_none());

        let base_log =
            "# Directory Update Log\n\n## 2020-01-01\n* **Update**: base historical event\n";
        let ours_log = "# Directory Update Log\n\n## 2020-06-15\n* **Update**: shared event\n* **Update**: trunk event\n\n## 2020-01-01\n* **Update**: base historical event\n";
        let theirs_log = "# Directory Update Log\n\n## 2020-06-15\n* **Update**: shared event\n\n## 2020-01-01\n* **Update**: base historical event\n";
        let merged_log = merge_native_log(base_log, ours_log, theirs_log).expect("log merge");
        // Identical messages added by both sides are two recorded events.
        assert_eq!(
            merged_log.matches("* **Update**: shared event\n").count(),
            2
        );
        assert_eq!(
            merged_log
                .matches("* **Update**: base historical event\n")
                .count(),
            1
        );
        // Folding an unchanged side is the identity — no multiplication.
        assert_eq!(
            merge_native_log(base_log, &merged_log, base_log).as_deref(),
            Some(merged_log.as_str())
        );
        // A base group that vanished or a non-date heading fails closed.
        assert!(merge_native_log(base_log, ours_log, "# Directory Update Log\n").is_none());
        assert!(merge_native_log(
            base_log,
            ours_log,
            "# Directory Update Log\n\n## Notes\n* authored\n"
        )
        .is_none());
        assert!(
            merge_native_log(base_log, ours_log, "# Other Log\n\n## 2020-06-15\n* x\n").is_none()
        );
    }
}

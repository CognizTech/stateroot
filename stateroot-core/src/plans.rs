//! Central plan artifacts + lifecycle — the store behind `stateroot plan`.
//!
//! StateRoot owns the plan ARTIFACT and its lifecycle (strings above the
//! runtime); each harness keeps its own plan mode. A plan is full-fidelity
//! markdown on disk (`.stateroot/plans/<id>.md`) plus a `stateroot.plan.v1`
//! sidecar (`.stateroot/plans/<id>.json`); the digest carries only a pointer
//! plus a directive, never the body (token razor).
//!
//! Lifecycle: `draft → approved → active → done`, `abandoned` from any
//! non-terminal state. Each checkout has at most ONE active plan: activating
//! another plan in that same checkout demotes the previous one to `approved`
//! (recorded in its notes — never silent). Fork worktrees carry their own
//! plan sidecars and therefore activate independently. Wrong-state
//! transitions are clear errors. Transition writes bump `updated_at` and
//! re-stamp `root_ref` from `refs/stateroot/latest`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::Digest as _;

use crate::local_store::{self, now_rfc3339};

/// Schema tag on the sidecar.
pub const SCHEMA_PLAN_V1: &str = "stateroot.plan.v1";
/// Explicit dependency declarations require a writer that understands them.
/// v1 writers refuse this tag instead of silently losing execution constraints.
pub const SCHEMA_PLAN_V2: &str = "stateroot.plan.v2";
mod graph;
pub use graph::*;
/// Plans dir, relative to `.stateroot/`.
pub const PLANS_REL: &str = "plans";

/// Plan lifecycle states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanStatus {
    /// Being authored — planner directive in the digest.
    Draft,
    /// Approved by the user/delegator — executor directive in the digest.
    Approved,
    /// The one plan being executed (at most one).
    Active,
    /// Finished (terminal).
    Done,
    /// Dropped from any non-terminal state (terminal).
    Abandoned,
}

impl PlanStatus {
    /// Stable label used in sidecars and output.
    pub fn as_str(&self) -> &'static str {
        match self {
            PlanStatus::Draft => "draft",
            PlanStatus::Approved => "approved",
            PlanStatus::Active => "active",
            PlanStatus::Done => "done",
            PlanStatus::Abandoned => "abandoned",
        }
    }

    /// Parse a sidecar status string.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "draft" => Some(PlanStatus::Draft),
            "approved" => Some(PlanStatus::Approved),
            "active" => Some(PlanStatus::Active),
            "done" => Some(PlanStatus::Done),
            "abandoned" => Some(PlanStatus::Abandoned),
            _ => None,
        }
    }

    fn terminal(&self) -> bool {
        matches!(self, PlanStatus::Done | PlanStatus::Abandoned)
    }

    /// The legal move `self → to` per the lifecycle (abandoned is reachable
    /// from any non-terminal state; same-state is NOT a legal no-op).
    pub fn can_transition_to(self, to: PlanStatus) -> bool {
        use PlanStatus::*;
        if self.terminal() || self == to {
            return false;
        }
        matches!(
            (self, to),
            (Draft, Approved)
                | (Approved, Active)
                | (Active, Done)
                | (Approved, Done)
                | (_, Abandoned)
        )
    }
}

/// Additive evidence-bearing completion receipt, captured by
/// `stateroot plan done --evidence`. Plans completed before receipts existed
/// carry `None` and make no claim.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CompletionReceipt {
    pub completed_at: String,
    /// Harness/actor that recorded the completion.
    pub completed_by: String,
    /// What proves the work is done (tests green, release root, …).
    pub evidence: String,
    /// sha256 (hex) of the exact plan body at completion.
    pub body_digest: String,
    /// The root captured by the completion snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_root: Option<String>,
    /// Optional command observations; absence means declared evidence only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verification_ids: Vec<String>,
}

/// The `stateroot.plan.v1` sidecar.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanMeta {
    pub schema_version: String,
    pub id: String,
    pub title: String,
    pub status: String,
    pub created_by_harness: String,
    pub created_at: String,
    pub updated_at: String,
    /// Provenance: `refs/stateroot/latest` at record/transition time.
    pub root_ref: Option<String>,
    /// The original file the plan was recorded from, when any.
    pub source_path: Option<String>,
    /// sha256 of the plan body captured at approve time. `None` for plans
    /// approved before this field existed — they make no drift claim.
    #[serde(default)]
    pub approved_digest: Option<String>,
    /// Evidence-bearing completion receipt (additive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_receipt: Option<CompletionReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<PlanExecution>,
    /// Lifecycle notes (demotions are recorded here).
    pub notes: String,
}

impl PlanMeta {
    fn supported(&self) -> bool {
        match self.schema_version.as_str() {
            SCHEMA_PLAN_V1 => self.execution.is_none(),
            SCHEMA_PLAN_V2 => self.execution.is_some(),
            _ => false,
        }
    }
    /// Typed status (unknown strings are treated as draft — honest default
    /// for a hand-edited sidecar).
    pub fn status(&self) -> PlanStatus {
        PlanStatus::parse(&self.status).unwrap_or(PlanStatus::Draft)
    }
}

/// The plans directory for one project.
pub fn plans_dir(project_dir: &Path) -> PathBuf {
    local_store::root(project_dir).join(PLANS_REL)
}

/// One checkout's plan RMW span, including activation demotions/receipts.
pub fn write_guard(project_dir: &Path) -> Result<crate::safe_io::ResourceLock, String> {
    crate::safe_io::ResourceLock::acquire(
        local_store::root(project_dir).join("local/locks/plans.lock"),
    )
    .map_err(|error| error.to_string())
}

/// A plan's markdown path.
pub fn body_path(project_dir: &Path, id: &str) -> PathBuf {
    plans_dir(project_dir).join(format!("{id}.md"))
}

fn meta_path(project_dir: &Path, id: &str) -> PathBuf {
    plans_dir(project_dir).join(format!("{id}.json"))
}

/// `plan_<ts>_<slug>` — timestamp compacted like handoff history names.
fn plan_id(title: &str) -> String {
    let ts = now_rfc3339().replace([':', '.'], "-");
    let mut slug = String::new();
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-').chars().take(48).collect::<String>();
    let slug = if slug.is_empty() { "plan".into() } else { slug };
    format!("plan_{ts}_{slug}")
}

/// The latest root hash for provenance (empty/absent → None).
fn latest_root_ref(project_dir: &Path) -> Option<String> {
    crate::roots::latest_root(project_dir)
        .ok()
        .flatten()
        .filter(|r| !r.is_empty())
}

fn write_meta(project_dir: &Path, meta: &PlanMeta) -> Result<(), String> {
    let path = meta_path(project_dir, &meta.id);
    let mut value = serde_json::to_value(meta).map_err(|e| e.to_string())?;
    if path.exists() {
        let previous: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
        if !serde_json::from_value::<PlanMeta>(previous.clone()).is_ok_and(|m| m.supported())
            || previous["id"] != meta.id
            || (previous["schema_version"] == SCHEMA_PLAN_V2
                && meta.schema_version != SCHEMA_PLAN_V2)
        {
            return Err("unsupported or mismatched plan metadata; nothing overwritten".into());
        }
        if let (Some(old), Some(new)) = (previous.as_object(), value.as_object_mut()) {
            for (key, value) in old {
                if !new.contains_key(key) {
                    new.insert(key.clone(), value.clone());
                }
            }
        }
    }
    crate::safe_io::atomic_replace_json(&path, &value)
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    report_plan_path(project_dir, &path);
    Ok(())
}

/// Report a written plan file to the WS3.4 write-audit ledger.
fn report_plan_path(project_dir: &Path, abs: &Path) {
    if let Ok(rel) = abs.strip_prefix(crate::local_store::root(project_dir)) {
        crate::local_store::report_written(project_dir, &rel.to_string_lossy());
    }
}

/// Record a plan body as a new DRAFT (verbatim markdown + sidecar).
pub fn record(
    project_dir: &Path,
    title: &str,
    harness: &str,
    source_path: Option<&str>,
    body: &str,
) -> Result<PlanMeta, String> {
    let _guard = write_guard(project_dir)?;
    if body.trim().is_empty() {
        return Err("plan body is empty — nothing to record".into());
    }
    let title = title.trim();
    if title.is_empty() {
        return Err("plan title is empty — pass --title or start the body with a heading".into());
    }
    std::fs::create_dir_all(plans_dir(project_dir))
        .map_err(|e| format!("create plans dir: {e}"))?;
    let mut id = plan_id(title);
    // Same title in the same second must never silently overwrite.
    for n in 2.. {
        if !meta_path(project_dir, &id).exists() {
            break;
        }
        id = format!("{}-{n}", plan_id(title));
    }
    let now = now_rfc3339();
    let meta = PlanMeta {
        schema_version: SCHEMA_PLAN_V1.into(),
        id: id.clone(),
        title: title.to_string(),
        status: PlanStatus::Draft.as_str().into(),
        created_by_harness: harness.to_string(),
        created_at: now.clone(),
        updated_at: now,
        root_ref: latest_root_ref(project_dir),
        source_path: source_path.map(str::to_string),
        approved_digest: None,
        completion_receipt: None,
        execution: None,
        notes: String::new(),
    };
    let body_file = body_path(project_dir, &id);
    std::fs::write(&body_file, body).map_err(|e| format!("write plan body: {e}"))?;
    report_plan_path(project_dir, &body_file);
    write_meta(project_dir, &meta)?;
    Ok(meta)
}

/// Every plan sidecar, newest first.
pub fn list(project_dir: &Path) -> Vec<PlanMeta> {
    scan_plans(project_dir, false)
}

pub fn diagnostic_plans(project_dir: &Path) -> Vec<PlanMeta> {
    scan_plans(project_dir, true)
}

fn scan_plans(project_dir: &Path, bounded: bool) -> Vec<PlanMeta> {
    let Ok(entries) = std::fs::read_dir(plans_dir(project_dir)) else {
        return Vec::new();
    };
    let mut out: Vec<PlanMeta> = entries
        .take(if bounded { 512 } else { usize::MAX })
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| {
            use std::io::Read;
            let mut bytes = Vec::new();
            std::fs::File::open(e.path())
                .ok()?
                .take(if bounded { 256 * 1024 + 1 } else { u64::MAX })
                .read_to_end(&mut bytes)
                .ok()?;
            if bounded && bytes.len() > 256 * 1024 {
                return None;
            }
            let meta: PlanMeta = serde_json::from_slice(&bytes).ok()?;
            (e.path().file_stem().and_then(|stem| stem.to_str()) == Some(meta.id.as_str()))
                .then_some(meta)
        })
        .filter(PlanMeta::supported)
        .filter(|m| {
            matches!(
                m.status.as_str(),
                "draft" | "approved" | "active" | "done" | "abandoned"
            )
        })
        .collect();
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
    out
}

pub fn diagnostic_body_digest(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > 1024 * 1024 {
        return None;
    }
    Some(format!("{:x}", sha2::Sha256::digest(&bytes)))
}

#[cfg(test)]
mod compatibility_tests {
    use super::*;
    #[test]
    fn supported_updates_preserve_annotations_and_future_records_stay_visible() {
        let dir = tempfile::tempdir().unwrap();
        let plan = record(dir.path(), "current", "codex", None, "# Requirement").unwrap();
        let path = meta_path(dir.path(), &plan.id);
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        value["future_annotation"] = serde_json::json!({"retained":true});
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        transition(dir.path(), &plan.id, PlanStatus::Approved).unwrap();
        let updated: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(updated["future_annotation"], value["future_annotation"]);
        assert!(complete(
            dir.path(),
            &plan.id,
            "explicit author declaration",
            "codex",
            None
        )
        .unwrap()
        .completion_receipt
        .unwrap()
        .verification_ids
        .is_empty());
        let mut future = updated;
        future["schema_version"] = serde_json::json!("stateroot.plan.v99");
        let bytes = serde_json::to_vec(&future).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        assert!(load(dir.path(), &plan.id).is_none());
        assert!(transition(dir.path(), &plan.id, PlanStatus::Active).is_err());
        assert_eq!(compatibility_report(dir.path())["unsupported"], 1);
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }
}

/// Bounded read-only visibility of records the supported plan reader cannot
/// interpret. Their bytes are retained, never migrated or treated as absent.
pub fn compatibility_report(project: &Path) -> serde_json::Value {
    use std::io::Read;
    let mut supported = 0usize;
    let mut unsupported = 0usize;
    let mut unreadable = 0usize;
    let mut incomplete = false;
    let mut problems = Vec::new();
    match std::fs::read_dir(plans_dir(project)) {
        Ok(entries) => {
            for (index, entry) in entries.enumerate() {
                if index >= 512 {
                    incomplete = true;
                    break;
                }
                let path = match entry {
                    Ok(entry) => entry.path(),
                    Err(_) => {
                        unreadable += 1;
                        continue;
                    }
                };
                if path.extension().is_none_or(|ext| ext != "json") {
                    continue;
                }
                let record = (|| -> Option<serde_json::Value> {
                    let mut bytes = Vec::new();
                    std::fs::File::open(&path)
                        .ok()?
                        .take(256 * 1024 + 1)
                        .read_to_end(&mut bytes)
                        .ok()?;
                    if bytes.len() > 256 * 1024 {
                        return None;
                    }
                    serde_json::from_slice(&bytes).ok()
                })();
                let reason = match record {
                    Some(value)
                        if !matches!(
                            value["schema_version"].as_str(),
                            Some(SCHEMA_PLAN_V1 | SCHEMA_PLAN_V2)
                        ) =>
                    {
                        unsupported += 1;
                        Some("unsupported schema")
                    }
                    Some(value)
                        if serde_json::from_value::<PlanMeta>(value.clone())
                            .is_ok_and(|m| m.supported())
                            && path.file_stem().and_then(|stem| stem.to_str())
                                == value["id"].as_str()
                            && matches!(
                                value["status"].as_str(),
                                Some("draft" | "approved" | "active" | "done" | "abandoned")
                            ) =>
                    {
                        supported += 1;
                        None
                    }
                    Some(_) => {
                        unsupported += 1;
                        Some("unsupported or invalid plan state")
                    }
                    None => {
                        unreadable += 1;
                        Some("unreadable, corrupt or oversized metadata")
                    }
                };
                if let Some(reason) = reason {
                    if problems.len() < 20 {
                        problems.push(serde_json::json!({"file":path.file_name().map(|name|name.to_string_lossy()),"reason":reason}));
                    }
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {
            unreadable += 1;
            incomplete = true;
        }
    }
    serde_json::json!({"supported":supported,"unsupported":unsupported,"unreadable":unreadable,"incomplete":incomplete,"problems":problems})
}

/// Load one plan by id (exact, or a unique prefix) — meta + markdown path.
pub fn load(project_dir: &Path, id: &str) -> Option<(PlanMeta, PathBuf)> {
    let all = list(project_dir);
    if let Some(meta) = all.iter().find(|m| m.id == id) {
        return Some((meta.clone(), body_path(project_dir, &meta.id)));
    }
    let matches: Vec<&PlanMeta> = all.iter().filter(|m| m.id.starts_with(id)).collect();
    if matches.len() == 1 {
        let meta = matches[0];
        return Some((meta.clone(), body_path(project_dir, &meta.id)));
    }
    None
}

/// The currently ACTIVE plan, when any.
pub fn active(project_dir: &Path) -> Option<(PlanMeta, PathBuf)> {
    list(project_dir)
        .into_iter()
        .find(|m| m.status() == PlanStatus::Active)
        .map(|m| {
            let path = body_path(project_dir, &m.id);
            (m, path)
        })
}

/// The active-or-approved plan (the executor-directive tier; handoff
/// `plan_ref` attaches exactly this).
pub fn active_or_approved(project_dir: &Path) -> Option<(PlanMeta, PathBuf)> {
    let all = list(project_dir);
    let pick = all
        .iter()
        .find(|m| m.status() == PlanStatus::Active)
        .or_else(|| {
            // Several approved plans: the most recently updated one leads.
            all.iter()
                .filter(|m| m.status() == PlanStatus::Approved)
                .max_by(|a, b| a.updated_at.cmp(&b.updated_at).then(a.id.cmp(&b.id)))
        })?;
    Some((pick.clone(), body_path(project_dir, &pick.id)))
}

/// The plan the digest points at: active, else newest approved, else the
/// newest draft (planner directive). Terminal plans never surface.
pub fn current(project_dir: &Path) -> Option<(PlanMeta, PathBuf)> {
    if let Some(found) = active_or_approved(project_dir) {
        return Some(found);
    }
    let all = list(project_dir);
    let draft = all
        .iter()
        .filter(|m| m.status() == PlanStatus::Draft)
        .max_by(|a, b| a.updated_at.cmp(&b.updated_at).then(a.id.cmp(&b.id)))?;
    Some((draft.clone(), body_path(project_dir, &draft.id)))
}

/// Update a plan's body while it is still a draft (plan federation refresh:
/// the native file changed under us). Refuses past draft — once a human or
/// harness approves, the plan is owned, not synced. Returns the meta.
pub fn update_draft_body(
    project_dir: &Path,
    id: &str,
    body: &str,
    note: &str,
) -> Result<PlanMeta, String> {
    let _guard = write_guard(project_dir)?;
    let Some((mut meta, path)) = load(project_dir, id) else {
        return Err(format!("unknown plan `{id}`"));
    };
    if meta.status() != PlanStatus::Draft {
        return Err(format!(
            "plan {} is {} — not syncing native edits past draft",
            meta.id, meta.status
        ));
    }
    if body.trim().is_empty() {
        return Err("plan body is empty — refusing to blank a draft".into());
    }
    std::fs::write(&path, body).map_err(|e| format!("write plan body: {e}"))?;
    report_plan_path(project_dir, &path);
    meta.updated_at = now_rfc3339();
    if !note.is_empty() {
        meta.notes = note.to_string();
    }
    write_meta(project_dir, &meta)?;
    Ok(meta)
}

/// Move one plan to a new status. Returns the updated meta plus the id of a
/// plan that was demoted by this transition (activate demoting the previous
/// active). Wrong-state transitions are clear errors.
pub fn transition(
    project_dir: &Path,
    id: &str,
    to: PlanStatus,
) -> Result<(PlanMeta, Option<String>), String> {
    let _guard = write_guard(project_dir)?;
    let Some((mut meta, _)) = load(project_dir, id) else {
        return Err(format!("unknown plan `{id}` — run `stateroot plan list`"));
    };
    let from = meta.status();
    if !from.can_transition_to(to) {
        return Err(format!(
            "plan {} is {} — cannot move to {} (lifecycle: draft → approved → active → done; approved → done for plans finished while approved; abandoned from any open state)",
            meta.id,
            from.as_str(),
            to.as_str()
        ));
    }
    let mut demoted = None;
    if to == PlanStatus::Active {
        if let Some((current, _)) = active(project_dir) {
            if current.id != meta.id {
                // One active at most: the previous active drops to approved,
                // recorded in its own notes — never silent.
                let mut previous = current;
                previous.status = PlanStatus::Approved.as_str().into();
                previous.updated_at = now_rfc3339();
                previous.root_ref = latest_root_ref(project_dir);
                previous.notes = format!(
                    "{}\ndemoted to approved when {} was activated",
                    previous.notes.trim_end(),
                    meta.id
                )
                .trim()
                .to_string();
                write_meta(project_dir, &previous)?;
                demoted = Some(previous.id);
            }
        }
    }
    meta.status = to.as_str().into();
    if to == PlanStatus::Approved {
        // Pin the exact body that was approved: a later edit is detectable
        // drift, never a silent substitution of what was signed off.
        let digest = body_digest(&body_path(project_dir, &meta.id))
            .ok_or_else(|| format!("cannot approve {}: plan body is unreadable", meta.id))?;
        meta.approved_digest = Some(digest);
    }
    meta.updated_at = now_rfc3339();
    meta.root_ref = latest_root_ref(project_dir);
    write_meta(project_dir, &meta)?;
    Ok((meta, demoted))
}

/// sha256 (hex) of a plan body file; `None` when unreadable.
pub fn body_digest(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    Some(format!("{:x}", sha2::Sha256::digest(&bytes)))
}

/// Complete a plan with an explicit evidence-bearing receipt.
///
/// The caller creates/verifies the completion snapshot first and passes its
/// root; any failure here leaves the plan in its prior state. Draft plans
/// cannot complete — approve first (`can_transition_to` is the source of
/// truth). Completion never resolves the plan-closure obligation implicitly;
/// the CLI layer does that as a separate recorded step.
pub fn complete(
    project_dir: &Path,
    id: &str,
    evidence: &str,
    actor: &str,
    completion_root: Option<String>,
) -> Result<PlanMeta, String> {
    complete_with_verification(project_dir, id, evidence, actor, completion_root, &[])
}

pub fn complete_with_verification(
    project_dir: &Path,
    id: &str,
    evidence: &str,
    actor: &str,
    completion_root: Option<String>,
    verification_ids: &[String],
) -> Result<PlanMeta, String> {
    complete_at_revision(
        project_dir,
        id,
        evidence,
        actor,
        completion_root,
        verification_ids,
        None,
    )
}

/// Cross-project work must still own the reviewed declaration when the
/// completion receipt is committed, even if snapshotting took a long time.
pub fn complete_at_revision(
    project_dir: &Path,
    id: &str,
    evidence: &str,
    actor: &str,
    completion_root: Option<String>,
    verification_ids: &[String],
    revision: Option<&str>,
) -> Result<PlanMeta, String> {
    let _guard = write_guard(project_dir)?;
    if let Some(expected) = revision {
        if graph::revision(project_dir, id)? != expected {
            return Err("plan changed since work was authorized".into());
        }
    }
    if evidence.trim().is_empty() {
        return Err(
            "completion evidence is empty — record what proves the work (`stateroot plan done <id> --evidence \"…\"`)"
                .into(),
        );
    }
    let Some((mut meta, _)) = load(project_dir, id) else {
        return Err(format!("unknown plan `{id}` — run `stateroot plan list`"));
    };
    let from = meta.status();
    if !from.can_transition_to(PlanStatus::Done) {
        return Err(format!(
            "plan {} is {} — cannot move to done (lifecycle: draft → approved → active → done; approved → done for plans finished while approved)",
            meta.id,
            from.as_str(),
        ));
    }
    let digest = body_digest(&body_path(project_dir, &meta.id))
        .ok_or_else(|| format!("cannot complete {}: plan body is unreadable", meta.id))?;
    for verification in verification_ids {
        crate::verification::validate(project_dir, &meta.id, verification)?;
    }
    let now = now_rfc3339();
    meta.status = PlanStatus::Done.as_str().into();
    meta.updated_at = now.clone();
    meta.root_ref = completion_root
        .clone()
        .or_else(|| latest_root_ref(project_dir));
    meta.completion_receipt = Some(CompletionReceipt {
        completed_at: now,
        completed_by: actor.to_string(),
        evidence: evidence.trim().to_string(),
        body_digest: digest,
        completion_root,
        verification_ids: verification_ids.to_vec(),
    });
    write_meta(project_dir, &meta)?;
    Ok(meta)
}

/// True when the plan carries an `approved_digest` and the current body no
/// longer matches it (an unreadable body after approval IS drift). Plans
/// approved before the field existed make no drift claim.
pub fn drifted_since_approval(project_dir: &Path, meta: &PlanMeta) -> bool {
    let Some(approved) = &meta.approved_digest else {
        return false;
    };
    body_digest(&body_path(project_dir, &meta.id)).as_ref() != Some(approved)
}

/// Append a lineage note without changing status.
pub fn append_notes(project_dir: &Path, id: &str, note: &str) -> Result<PlanMeta, String> {
    let _guard = write_guard(project_dir)?;
    let Some((mut meta, _)) = load(project_dir, id) else {
        return Err(format!("unknown plan `{id}` — run `stateroot plan list`"));
    };
    if !note.is_empty() {
        meta.notes = format!("{}\n{note}", meta.notes.trim_end())
            .trim()
            .to_string();
        meta.updated_at = now_rfc3339();
        write_meta(project_dir, &meta)?;
    }
    Ok(meta)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record_plan(dir: &Path, title: &str) -> PlanMeta {
        record(
            dir,
            title,
            "claude",
            None,
            &format!("# {title}\n\nDo the thing.\n"),
        )
        .expect("record")
    }

    #[test]
    fn lifecycle_walk_and_wrong_state_errors() {
        let dir = tempfile::tempdir().expect("dir");
        let plan = record_plan(dir.path(), "Ship the parser");
        assert!(plan.id.starts_with("plan_"));
        assert_eq!(plan.status(), PlanStatus::Draft);
        assert_eq!(plan.created_by_harness, "claude");
        assert!(body_path(dir.path(), &plan.id).is_file());

        // draft → done is illegal; approve first.
        let err = transition(dir.path(), &plan.id, PlanStatus::Done).unwrap_err();
        assert!(err.contains("cannot move to done"), "{err}");
        // Same-state is a clear error too, not a silent no-op.
        let err = transition(dir.path(), &plan.id, PlanStatus::Draft).unwrap_err();
        assert!(err.contains("cannot move to draft"), "{err}");

        let (plan, demoted) =
            transition(dir.path(), &plan.id, PlanStatus::Approved).expect("approve");
        assert_eq!(plan.status(), PlanStatus::Approved);
        assert!(demoted.is_none());
        let (plan, _) = transition(dir.path(), &plan.id, PlanStatus::Active).expect("activate");
        assert_eq!(plan.status(), PlanStatus::Active);
        // approved → done is legal: a plan finished while approved completes
        // without a pointless activate-then-done dance.
        let second = record_plan(dir.path(), "Second plan");
        transition(dir.path(), &second.id, PlanStatus::Approved).expect("approve 2");
        let (second, _) = transition(dir.path(), &second.id, PlanStatus::Done).expect("done 2");
        assert_eq!(second.status(), PlanStatus::Done);
        let (plan, _) = transition(dir.path(), &plan.id, PlanStatus::Done).expect("done");
        assert_eq!(plan.status(), PlanStatus::Done);
        // Terminal states reject everything, including abandon.
        let err = transition(dir.path(), &plan.id, PlanStatus::Abandoned).unwrap_err();
        assert!(err.contains("cannot move to abandoned"), "{err}");

        // Unknown id errors.
        assert!(transition(dir.path(), "nope", PlanStatus::Approved).is_err());
    }

    #[test]
    fn at_most_one_active_with_recorded_demotion() {
        let dir = tempfile::tempdir().expect("dir");
        let first = record_plan(dir.path(), "First");
        let second = record_plan(dir.path(), "Second");
        for plan in [&first, &second] {
            transition(dir.path(), &plan.id, PlanStatus::Approved).expect("approve");
        }
        transition(dir.path(), &first.id, PlanStatus::Active).expect("activate 1");
        let (_, demoted) =
            transition(dir.path(), &second.id, PlanStatus::Active).expect("activate 2");
        assert_eq!(demoted.as_deref(), Some(first.id.as_str()));

        let (first_meta, _) = load(dir.path(), &first.id).expect("load first");
        assert_eq!(first_meta.status(), PlanStatus::Approved);
        assert!(
            first_meta.notes.contains("demoted to approved"),
            "notes: {}",
            first_meta.notes
        );
        let (current, _) = active(dir.path()).expect("an active plan");
        assert_eq!(current.id, second.id);

        // Prefix load resolves uniquely.
        let prefix = &second.id[..second.id.len() - 2];
        assert!(load(dir.path(), prefix).is_some());
    }

    #[test]
    fn current_prefers_active_then_approved_then_draft() {
        let dir = tempfile::tempdir().expect("dir");
        assert!(active(dir.path()).is_none());
        assert!(current(dir.path()).is_none());

        let draft = record_plan(dir.path(), "Only a draft");
        let (current_meta, _) = current(dir.path()).expect("draft surfaces");
        assert_eq!(current_meta.id, draft.id);
        assert!(active_or_approved(dir.path()).is_none());

        transition(dir.path(), &draft.id, PlanStatus::Approved).expect("approve");
        let (meta, _) = active_or_approved(dir.path()).expect("approved surfaces");
        assert_eq!(meta.status(), PlanStatus::Approved);

        // Done/abandoned never surface.
        transition(dir.path(), &draft.id, PlanStatus::Active).expect("activate");
        transition(dir.path(), &draft.id, PlanStatus::Done).expect("done");
        assert!(current(dir.path()).is_none());
        let other = record_plan(dir.path(), "Abandoned one");
        transition(dir.path(), &other.id, PlanStatus::Abandoned).expect("abandon");
        assert!(current(dir.path()).is_none());
    }

    #[test]
    fn record_rejects_empty_body_and_title() {
        let dir = tempfile::tempdir().expect("dir");
        assert!(record(dir.path(), "T", "cli", None, "  \n").is_err());
        assert!(record(dir.path(), "  ", "cli", None, "# T\n").is_err());
    }

    #[test]
    fn approve_pins_body_digest_and_drift_is_detected() {
        let dir = tempfile::tempdir().expect("dir");
        let plan = record_plan(dir.path(), "Pinned plan");
        assert_eq!(plan.approved_digest, None, "drafts carry no digest");

        let (approved, _) =
            transition(dir.path(), &plan.id, PlanStatus::Approved).expect("approve");
        let digest = approved
            .approved_digest
            .expect("approved pins the body digest");
        let body = std::fs::read(body_path(dir.path(), &plan.id)).expect("body");
        assert_eq!(
            digest,
            format!("{:x}", sha2::Sha256::digest(&body)),
            "digest is sha256 of the canonical body"
        );
        let (loaded, _) = load(dir.path(), &plan.id).expect("load");
        assert!(
            !drifted_since_approval(dir.path(), &loaded),
            "untouched body"
        );

        // An edit after approval is drift; re-approval re-pins.
        std::fs::write(
            body_path(dir.path(), &plan.id),
            "# Pinned plan\n\nEdited after approval.\n",
        )
        .expect("edit");
        let (loaded, _) = load(dir.path(), &plan.id).expect("load");
        assert!(drifted_since_approval(dir.path(), &loaded), "edited body");
        transition(dir.path(), &plan.id, PlanStatus::Active).expect("activate");
        transition(dir.path(), &plan.id, PlanStatus::Done).expect("done");

        // A pre-existing sidecar without the field parses and makes no claim.
        let legacy = record_plan(dir.path(), "Legacy plan");
        let meta_file = plans_dir(dir.path()).join(format!("{}.json", legacy.id));
        let mut sidecar: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&meta_file).expect("sidecar"))
                .expect("sidecar json");
        sidecar
            .as_object_mut()
            .expect("object")
            .remove("approved_digest");
        std::fs::write(&meta_file, sidecar.to_string()).expect("rewrite");
        let (loaded, _) = load(dir.path(), &legacy.id).expect("load legacy");
        assert_eq!(loaded.approved_digest, None);
        assert!(
            !drifted_since_approval(dir.path(), &loaded),
            "no claim without digest"
        );
        // Approving a legacy plan pins it from now on.
        let (approved, _) =
            transition(dir.path(), &legacy.id, PlanStatus::Approved).expect("approve legacy");
        assert!(approved.approved_digest.is_some());
    }

    #[test]
    fn list_is_newest_first() {
        let dir = tempfile::tempdir().expect("dir");
        let first = record_plan(dir.path(), "aaa-first");
        let second = record_plan(dir.path(), "zzz-second");
        let all = list(dir.path());
        assert_eq!(all.len(), 2);
        // Distinct timestamps: newest first. Same-second tie: id desc puts
        // the zzz slug first. Both branches agree for these titles.
        assert_eq!(all[0].id, second.id);
        assert_eq!(all[1].id, first.id);
    }
}

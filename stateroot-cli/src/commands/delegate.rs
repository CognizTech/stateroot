//! `stateroot delegate` — spawn another harness CLI as a DETACHED subagent.
//!
//! Async-only by design: the spawn path writes a `stateroot.delegation.v1`
//! record with `status: "running"` and a pid, launches a detached worker
//! (this same binary with hidden `--_worker`), prints the delegation id and
//! exits 0 immediately. Nothing is ever killed and nothing blocks — the
//! harness runs to its natural end; status is available on demand
//! (`delegate list` / `delegate status <id>`) and completions surface in the
//! digest's `## Recent Delegations` section. The originating peer can also
//! receive a one-way notice in its original conversation.

use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Stdio;

use anyhow::Result;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use stateroot_core::local_store::{self, now_rfc3339};
use stateroot_core::skill_federation::{
    binary_probe, load_registry, normalize_harness, resolve_delegation_command,
};

use super::{harness, harness_cli, truncate, Ctx};
use crate::cli::{DelegateAction, DelegateArgs};

pub(super) mod notifications;
mod runtime;
mod tree;
pub(super) mod worker;

const DEFAULT_MAX_DEPTH: u32 = 4;
const DEPTH_ENV: &str = "STATEROOT_DELEGATION_DEPTH";
const LIMIT_ENV: &str = "STATEROOT_DELEGATION_MAX_DEPTH";
/// Log-tail cap for `delegate status <id>` (chars, from the end).
const STATUS_TAIL_CAP: usize = 8000;
/// Prompt prefix: the minimal subagent contract (strings only, per doctrine).
const SUBAGENT_CONTRACT: &str = "You are a subagent delegated via StateRoot. Do the task in this project; project context is available via the stateroot digest. End with a concise final conclusion — the caller receives only your final output.";

#[derive(Clone, Copy)]
struct Depth {
    current: u32,
    limit: u32,
}

impl Depth {
    fn read(requested: Option<u32>) -> Result<Self> {
        let number = |key: &str| -> Result<Option<u32>> {
            std::env::var_os(key)
                .map(|v| {
                    v.to_string_lossy()
                        .trim()
                        .parse::<u32>()
                        .map_err(|_| anyhow::anyhow!("invalid delegation setting {key}"))
                })
                .transpose()
        };
        let current = number(DEPTH_ENV)?.unwrap_or(0);
        let inherited = number(LIMIT_ENV)?;
        let limit = requested.or(inherited).unwrap_or(DEFAULT_MAX_DEPTH);
        if let Some(parent) = inherited {
            anyhow::ensure!(
                limit <= parent,
                "cannot raise inherited delegation limit {parent} to {limit}"
            );
        }
        Ok(Self { current, limit })
    }

    fn child(self) -> Result<Self> {
        anyhow::ensure!(self.current < self.limit,
            "delegation depth cap reached (depth {}, limit {}). Complete this work here or report it to the parent.", self.current,self.limit);
        Ok(Self {
            current: self.current + 1,
            ..self
        })
    }

    fn remaining(self) -> u32 {
        self.limit.saturating_sub(self.current)
    }

    fn summary(self) -> String {
        format!(
            "StateRoot delegation depth {}/{} (coordinator 0). Remaining generations: {}.",
            self.current,
            self.limit,
            self.remaining()
        )
    }
}

/// Exact plan/source identity captured before a plan-bound launch. It is
/// recorded on the reservation and revalidated under the key/fork guards.
#[derive(Clone, Debug)]
struct PlanLaunchBinding {
    plan_id: String,
    plan_digest: String,
    plan_revision: String,
    intended_root: Option<String>,
}

fn plan_body_digest(root: &Path, plan_id: &str) -> Result<String> {
    stateroot_core::plans::body_digest(&stateroot_core::plans::body_path(root, plan_id))
        .ok_or_else(|| anyhow::anyhow!("plan {plan_id} body is unreadable in {}", root.display()))
}

/// Verify an approved plan is still exactly the body that was approved.
fn approved_plan_digest(project: &Path, plan_id: &str) -> Result<String> {
    let (meta, body_path) = stateroot_core::plans::load(project, plan_id)
        .ok_or_else(|| anyhow::anyhow!("unknown plan `{plan_id}` — run `stateroot plan list`"))?;
    let digest = stateroot_core::plans::body_digest(&body_path)
        .ok_or_else(|| anyhow::anyhow!("plan {plan_id} body is unreadable"))?;
    if let Some(approved) = &meta.approved_digest {
        if approved != &digest {
            anyhow::bail!(
                "plan {plan_id} body changed since approval — review and re-approve or restore the approved body"
            );
        }
    }
    Ok(digest)
}

fn validate_plan_launch_binding(
    work_dir: &Path,
    binding: &PlanLaunchBinding,
    allow_descendant_root: bool,
) -> Result<()> {
    let body_digest = plan_body_digest(work_dir, &binding.plan_id).map_err(|_| {
        anyhow::anyhow!(
            "bound plan {} is unavailable in execution checkout {}",
            binding.plan_id,
            work_dir.display()
        )
    })?;
    if body_digest != binding.plan_digest {
        anyhow::bail!(
            "bound plan {} body changed in the execution checkout before launch",
            binding.plan_id
        );
    }
    if let Some(fork) = local_store::fork_context(work_dir) {
        anyhow::ensure!(
            fork.plan.as_deref() == Some(binding.plan_id.as_str()),
            "execution fork `{}` is not bound to plan {}; reconcile before launch",
            fork.fork,
            binding.plan_id
        );
    }
    if let Some(expected_root) = &binding.intended_root {
        let actual = stateroot_core::roots::latest_root(work_dir)?
            .ok_or_else(|| anyhow::anyhow!("execution checkout has no published intended root"))?;
        if &actual != expected_root
            && !(allow_descendant_root
                && stateroot_core::roots::lineage_contains(work_dir, &actual, expected_root)?)
        {
            anyhow::bail!(
                "intended root changed before launch: expected {expected_root}, found {actual}"
            );
        }
    }
    Ok(())
}

fn validate_existing_plan_binding(
    record: &Value,
    binding: Option<&PlanLaunchBinding>,
    allow_revision_drift: bool,
) -> Result<()> {
    let Some(binding) = binding else {
        return Ok(());
    };
    anyhow::ensure!(
        record.get("plan_id").and_then(Value::as_str) == Some(binding.plan_id.as_str()),
        "delegation key belongs to a different or unbound plan; reconcile the original attempt before retrying"
    );
    if let Some(digest) = record.get("plan_digest").and_then(Value::as_str) {
        anyhow::ensure!(
            digest == binding.plan_digest,
            "delegation key belongs to a different plan digest; reconcile the original attempt before retrying"
        );
    }
    if !allow_revision_drift {
        if let Some(revision) = record.get("plan_revision").and_then(Value::as_str) {
            anyhow::ensure!(
                revision == binding.plan_revision,
                "delegation key belongs to a different plan revision; reconcile the original attempt before retrying"
            );
        }
    }
    if let Some(root) = record.get("intended_root").and_then(Value::as_str) {
        anyhow::ensure!(
            binding.intended_root.as_deref() == Some(root),
            "delegation key belongs to a different intended root; reconcile the original attempt before retrying"
        );
    }
    Ok(())
}

fn plan_binding_from_record(record: &Value, work_dir: &Path) -> Result<Option<PlanLaunchBinding>> {
    let Some(plan_id) = record.get("plan_id").and_then(Value::as_str) else {
        return Ok(None);
    };
    let plan_digest = match record.get("plan_digest").and_then(Value::as_str) {
        Some(digest) => digest.to_string(),
        None => plan_body_digest(work_dir, plan_id)?,
    };
    let plan_revision = record
        .get("plan_revision")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| stateroot_core::plans::revision(work_dir, plan_id).unwrap_or_default());
    let intended_root = record
        .get("intended_root")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| local_store::fork_context(work_dir).map(|context| context.parent_root));
    Ok(Some(PlanLaunchBinding {
        plan_id: plan_id.to_string(),
        plan_digest,
        plan_revision,
        intended_root,
    }))
}

/// Last `max` chars of `text` — the bounded tail shown to observers.
fn tail(text: &str, max: usize) -> String {
    let len = text.chars().count();
    if len <= max {
        text.to_string()
    } else {
        text.chars().skip(len - max).collect()
    }
}

/// The delegations store directory for one project.
fn delegations_dir(project_dir: &Path) -> PathBuf {
    local_store::root(project_dir).join("delegations")
}

/// Append one event to a record's bounded history (64 events / 32 KiB of
/// JSON — honest, lossy observability: drops are counted, never silent).
fn append_event(record: &mut Value, event: &str, detail: &str) {
    const MAX_EVENTS: usize = 64;
    const MAX_BYTES: usize = 32 * 1024;
    let obj = record.as_object_mut().expect("record object");
    let mut dropped = obj
        .get("dropped_events")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    {
        let events = obj.entry("events").or_insert_with(|| json!([]));
        let arr = events.as_array_mut().expect("events array");
        let seq = dropped + arr.len() as u64 + 1;
        arr.push(json!({"seq": seq, "ts": now_rfc3339(), "event": event, "detail": detail}));
        while arr.len() > MAX_EVENTS {
            arr.remove(0);
            dropped += 1;
        }
        while arr.len() > 1
            && serde_json::to_string(&*arr).map(|s| s.len()).unwrap_or(0) > MAX_BYTES
        {
            arr.remove(0);
            dropped += 1;
        }
    }
    if dropped > 0 {
        obj.insert("dropped_events".into(), json!(dropped));
    }
}

fn save_record(path: &Path, record: &Value) -> Result<()> {
    stateroot_core::safe_io::atomic_replace_json(path, record)?;
    Ok(())
}

/// Run `stateroot delegate` (spawn by default; `list` / `status` observe).
pub async fn run(ctx: &Ctx, args: &DelegateArgs) -> Result<i32> {
    if !args._worker && matches!(args.action, None | Some(DelegateAction::Reassign { .. })) {
        if let Some(address) = &args.parent {
            stateroot_core::peers::Mailbox::open(&ctx.cwd)?.own(address, None)?;
        }
    }
    match &args.action {
        Some(DelegateAction::Depth { json }) => {
            let depth = Depth::read(args.max_depth)?;
            if *json || args.json {
                println!(
                    "{}",
                    json!({"depth":depth.current,"max_depth":depth.limit,"remaining":depth.remaining(),"can_delegate":depth.remaining()>0})
                );
            } else {
                println!("{}", depth.summary());
            }
            Ok(0)
        }
        Some(DelegateAction::Targets { json }) => {
            targets(*json)?;
            Ok(0)
        }
        Some(DelegateAction::Reassign { id, to, json }) => reassign(ctx, args, id, to, *json),
        Some(DelegateAction::List { json }) => {
            ctx.require_project()?;
            let entries = stateroot_core::delegation_status::read_entries(&ctx.cwd);
            if *json || args.json {
                println!("{}", tree::report(&ctx.cwd, &entries));
            } else {
                list(&entries)?;
            }
            // A dashboard, health probe or unscoped list is never proof of review.
            if args.parent.is_some() {
                let rows: Vec<_> = entries
                    .iter()
                    .filter_map(|entry| match entry {
                        stateroot_core::delegation_status::DelegationEntry::Record(_, record) => {
                            Some(record)
                        }
                        _ => None,
                    })
                    .collect();
                notifications::reviewed(&ctx.cwd, args.parent.as_deref(), &rows, true).await?;
            }
            Ok(0)
        }
        Some(DelegateAction::Status { id, json }) => {
            let record = status(ctx, id, *json)?;
            if args.parent.is_some() {
                notifications::reviewed(&ctx.cwd, args.parent.as_deref(), &[&record], false)
                    .await?;
            } else if !*json && !args.json {
                if let Err(err) = notifications::reviewed(&ctx.cwd, None, &[&record], false).await {
                    tracing::debug!("delegation review could not be bound: {err:#}");
                }
            }
            Ok(0)
        }
        Some(DelegateAction::Cancel { id }) => {
            cancel(ctx, id)?;
            Ok(0)
        }
        None if args._worker => {
            let result = worker(ctx, args);
            if let Some(id) = &args.record_id {
                let caller = args.record_in.as_deref().map(Path::new).unwrap_or(&ctx.cwd);
                if let Err(err) = notifications::worker_finished(caller, id).await {
                    tracing::debug!("delegation notification deferred: {err:#}");
                }
            }
            result
        }
        None if args.plan.is_some() => spawn_plan(ctx, args),
        None => spawn(ctx, args),
    }
}

/// Provision one isolated lineage for an approved plan, then reuse the normal
/// idempotent detached-worker path.  The plan is activated only in its fork
/// checkout, so simultaneous plans never demote each other on the trunk.
fn spawn_plan(ctx: &Ctx, args: &DelegateArgs) -> Result<i32> {
    ctx.require_project()?;
    if args.task.is_some() || args.worktree.is_some() {
        anyhow::bail!(
            "--plan owns the task and worktree; do not combine it with --task or --worktree"
        );
    }
    Depth::read(args.max_depth)?.child()?; // Refuse before provisioning a fork.
    let plan_id = args.plan.as_deref().expect("guarded");
    let (plan, _) = stateroot_core::plans::load(&ctx.cwd, plan_id)
        .ok_or_else(|| anyhow::anyhow!("unknown plan `{plan_id}` — run `stateroot plan list`"))?;
    if plan.status != "approved" {
        anyhow::bail!(
            "plan {} is {} — approve it before running in parallel",
            plan.id,
            plan.status
        );
    }
    let plan_digest = approved_plan_digest(&ctx.cwd, &plan.id)?;
    let to = args
        .to
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("delegate --plan requires --to <harness>"))?;
    let (target_id, _, _) = resolve(to)?;
    let early_request = runtime::RuntimeRequest::from_args(args)?;
    runtime::validate_capabilities(&target_id, &early_request)?;
    let digest = Sha256::digest(plan.id.as_bytes());
    let key = format!(
        "plan-{}",
        digest[..12]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    );
    if let Some((_path, existing)) = load_record(&ctx.cwd, &key) {
        let mut retry = args.clone();
        // Keep the original approved binding on retry; a mutated body or
        // different root is a reconciliation decision, never a silent swap.
        retry.key = Some(key.clone());
        retry.task = existing
            .get("task")
            .and_then(Value::as_str)
            .map(str::to_string);
        retry.worktree = existing
            .get("worktree")
            .and_then(Value::as_str)
            .map(str::to_string);
        let worktree = retry.worktree.clone().ok_or_else(|| {
            anyhow::anyhow!(
                "parallel delegation {key} is incomplete — inspect its record before retrying"
            )
        })?;
        if retry.task.is_none() {
            anyhow::bail!(
                "parallel delegation {key} is incomplete — inspect its record before retrying"
            );
        }
        let intended_root = existing
            .get("intended_root")
            .and_then(Value::as_str)
            .or_else(|| existing.pointer("/fork_binding/parent_root").and_then(Value::as_str))
            .map(str::to_string)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "parallel delegation {key} has no bound intended root — reconcile its original attempt"
                )
            })?;
        let current_revision =
            stateroot_core::plans::revision(&ctx.cwd, &plan.id).map_err(anyhow::Error::msg)?;
        let plan_revision = match existing.get("plan_revision").and_then(Value::as_str) {
            Some(revision) if revision != current_revision => {
                anyhow::bail!(
                    "parallel delegation {key} plan revision changed since reservation — reconcile before retrying"
                );
            }
            Some(revision) => revision.to_string(),
            None => current_revision,
        };
        let binding = PlanLaunchBinding {
            plan_id: plan.id.clone(),
            plan_digest: plan_digest.clone(),
            plan_revision,
            intended_root: Some(intended_root),
        };
        validate_existing_plan_binding(&existing, Some(&binding), false)?;
        let path = Path::new(&worktree);
        if plan_body_digest(path, &plan.id).ok().as_deref() != Some(plan_digest.as_str()) {
            anyhow::bail!(
                "parallel delegation {key} checkout plan body differs from the approved version — reconcile before retrying"
            );
        }
        return spawn_observed(ctx, &retry, None, None, Some(binding));
    }
    let base = match stateroot_core::roots::snap_if_changed_explicit(
        &ctx.cwd,
        "cli",
        "delegate plan launch source",
        None,
    )
    .map_err(anyhow::Error::msg)?
    {
        stateroot_core::roots::SnapOutcome::Created(manifest, _) => manifest.id,
        stateroot_core::roots::SnapOutcome::Unchanged { root } => root,
    };
    let (plan, _) = stateroot_core::plans::load(&ctx.cwd, &plan.id)
        .ok_or_else(|| anyhow::anyhow!("plan {} disappeared during launch preparation", plan.id))?;
    if plan.status != "approved" {
        anyhow::bail!(
            "plan {} is {} — approve it before running in parallel",
            plan.id,
            plan.status
        );
    }
    if approved_plan_digest(&ctx.cwd, &plan.id)? != plan_digest {
        anyhow::bail!(
            "plan {} body changed during launch preparation; nothing launched",
            plan.id
        );
    }
    let (fork_id, _) = stateroot_core::roots::fork_root(&ctx.cwd, &base, None, "cli")?;
    let worktree = stateroot_core::roots::managed_worktree_path(&ctx.cwd, &fork_id)?;
    stateroot_core::roots::fork_materialize_bound(
        &ctx.cwd,
        &fork_id,
        &worktree,
        Some(&plan.id),
        Some(&plan_digest),
    )
    .map_err(anyhow::Error::msg)?;
    let context = local_store::fork_context(&worktree).ok_or_else(|| {
        anyhow::anyhow!("materialized fork context is unavailable after checkout")
    })?;
    if context.plan.as_deref() != Some(plan.id.as_str()) || context.parent_root != base {
        anyhow::bail!(
            "materialized fork does not match the bound plan/source (fork {}, root {})",
            context.fork,
            context.parent_root
        );
    }
    let plan_revision =
        stateroot_core::plans::revision(&ctx.cwd, &plan.id).map_err(anyhow::Error::msg)?;
    let binding = PlanLaunchBinding {
        plan_id: plan.id.clone(),
        plan_digest: plan_digest.clone(),
        plan_revision,
        intended_root: Some(base),
    };
    validate_plan_launch_binding(&worktree, &binding, false)?;
    stateroot_core::plans::transition(
        &worktree,
        &plan.id,
        stateroot_core::plans::PlanStatus::Active,
    )
    .map_err(|e| anyhow::anyhow!(e))?;
    let mut launch = args.clone();
    launch.plan = Some(plan.id.clone());
    launch.key = Some(key);
    launch.worktree = Some(worktree.to_string_lossy().to_string());
    launch.task = Some(format!(
        "Execute the plan at .stateroot/plans/{}.md. Read it first. Do not re-plan.",
        plan.id
    ));
    spawn_observed(ctx, &launch, None, None, Some(binding))
}

pub fn targets(json_out: bool) -> Result<()> {
    let registry = load_registry().map_err(anyhow::Error::msg)?;
    let home = stateroot_core::harness_install::home_dir().ok();
    let mut rows = Vec::new();
    for entry in registry
        .harnesses
        .iter()
        .filter(|entry| entry.delegation.mode == "cli")
    {
        let resolved =
            resolve_delegation_command(&entry.delegation, binary_probe(None), cfg!(windows));
        let audit = runtime::audit_report(entry, home.as_deref());
        if json_out {
            rows.push(json!({
                "id": entry.id, "display": entry.display, "available": resolved.is_ok(),
                "reason": resolved.err().map(|error| error.to_string()),
                "runtime": audit,
            }));
        } else {
            let runtime_status = audit["status"].as_str().unwrap_or("unknown");
            match resolved {
                Ok(_) => println!(
                    "{} · {} · available · runtime {}",
                    entry.id, entry.display, runtime_status
                ),
                Err(error) => println!(
                    "{} · {} · {error} · runtime {}",
                    entry.id, entry.display, runtime_status
                ),
            }
        }
    }
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema_version": "stateroot.delegation-targets.v1", "targets": rows,
            }))?
        );
    }
    Ok(())
}

fn reassign(ctx: &Ctx, args: &DelegateArgs, id: &str, to: &str, json_out: bool) -> Result<i32> {
    ctx.require_project()?;
    let (_, record) = load_record(&ctx.cwd, id)
        .ok_or_else(|| anyhow::anyhow!("unknown or ambiguous delegation `{id}`"))?;
    let mut launch = args.clone();
    launch.plan = None;
    launch.to = Some(to.to_string());
    launch.task = record["task"].as_str().map(str::to_string);
    launch.key = record["id"].as_str().map(str::to_string);
    launch.worktree = record["worktree"].as_str().map(str::to_string);
    launch.json = json_out;
    anyhow::ensure!(launch.key.is_some(), "delegation has no record identity");
    let prior_fork = ForkAdmission::from_record(&ctx.cwd, &record)?;
    anyhow::ensure!(
        prior_fork.is_none() || launch.worktree.is_some(),
        "delegation's execution checkout is unavailable; inspect its original fork"
    );
    let work_dir = launch
        .worktree
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.cwd.clone());
    let plan_binding = plan_binding_from_record(&record, &work_dir)?;
    validate_existing_plan_binding(&record, plan_binding.as_ref(), false)?;
    spawn_observed(ctx, &launch, None, Some(&record), plan_binding)
}

fn skill_prerequisites(
    ctx: &Ctx,
    home: &Path,
    slugs: &[String],
) -> Result<Vec<runtime::SkillPrerequisite>> {
    slugs
        .iter()
        .map(|slug| {
            let path = harness::canonical_skill_path(ctx, home, slug)?;
            Ok(runtime::SkillPrerequisite {
                slug: slug.clone(),
                path,
            })
        })
        .collect()
}

/// Resolve the named harness to (id, command, delegation spec) or a loud
/// error listing the cli-mode harnesses (delegate fails loudly, unlike init).
pub(super) fn resolve(
    name: &str,
) -> Result<(
    String,
    String,
    stateroot_core::skill_federation::DelegationSpec,
)> {
    let registry = load_registry().map_err(|e| anyhow::anyhow!(e))?;
    let cli_mode: Vec<String> = registry
        .harnesses
        .iter()
        .filter(|e| e.delegation.mode == "cli" && e.delegation.command.is_some())
        .map(|e| e.id.clone())
        .collect();
    let id = normalize_harness(name);
    let Some(entry) = registry.harnesses.iter().find(|e| e.id == id) else {
        anyhow::bail!(
            "unknown harness '{name}' — cli-mode harnesses: {}",
            cli_mode.join(", ")
        );
    };
    let spec = &entry.delegation;
    if spec.mode != "cli" || spec.command.is_none() {
        anyhow::bail!(
            "harness '{id}' has no CLI delegation (mode '{}') — cli-mode harnesses: {}",
            spec.mode,
            cli_mode.join(", ")
        );
    }
    // Resolve the executable, not the bare contract name: a harness whose
    // primary name is also a system shell (`cmd` on Windows) must launch its
    // real binary, and a host with only the shell must read as unavailable.
    let command =
        resolve_delegation_command(spec, binary_probe(None), cfg!(windows)).map_err(|error| {
            anyhow::anyhow!(
                "harness '{id}' is unavailable: {error} — cli-mode harnesses: {}",
                cli_mode.join(", ")
            )
        })?;
    let mut resolved = spec.clone();
    resolved.command = Some(command.clone());
    Ok((id, command, resolved))
}

/// Idempotency-key validation (repair Phase 6B): a strict charset makes
/// traversal and reserved names impossible by construction — keys stay
/// readable and filenames stay safe on every OS.
fn validate_key(key: &str) -> Result<()> {
    let ok = !key.is_empty()
        && key.len() <= 64
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-');
    if ok {
        Ok(())
    } else {
        anyhow::bail!(
            "delegation key `{key}` is not a safe id (1–64 chars of A–Z a–z 0–9 . _ -; anything else risks traversal or reserved names)"
        )
    }
}

/// Per-key lock for spawn/cancel/finalize transitions (repair Phase 6B):
/// one state machine per key, fail-closed acquisition.
fn key_lock(dir: &Path, record_id: &str) -> Result<stateroot_core::safe_io::ResourceLock> {
    let path = dir.join("locks").join(format!("{record_id}.lock"));
    stateroot_core::safe_io::ResourceLock::acquire(path)
        .map_err(|e| anyhow::anyhow!("delegation lock for {record_id}: {e}"))
}

/// The spawn path: reserve `starting` with the request fingerprint under
/// the key lock, launch the detached worker, transition to `running`.
fn spawn(ctx: &Ctx, args: &DelegateArgs) -> Result<i32> {
    spawn_observed(ctx, args, None, None, None)
}

/// Automatic observations use the SAME key reservation as manual delegation.
/// They never carry retry intent; deliberate manual failed/lost retries retain
/// their existing attempt history and ergonomics.
pub(crate) fn spawn_ready(
    ctx: &Ctx,
    args: &DelegateArgs,
    observed: &stateroot_core::plans::PlanReadiness,
) -> Result<i32> {
    let owner = stateroot_core::plans::automatic_dispatch_authority(&ctx.cwd, &observed.id)
        .map_err(anyhow::Error::msg)?;
    let target = stateroot_core::plans::execution_target(&ctx.cwd, observed.target_fork.as_deref())
        .ok_or_else(|| anyhow::anyhow!("automatic dispatch target unavailable"))?
        .canonicalize()?;
    let mut owner_ctx = ctx.clone();
    owner_ctx.cwd = owner;
    let mut launch = args.clone();
    // Equivalent trunk/fork entrypoints must fingerprint the same execution
    // directory and reserve under the same existing delegation key lock.
    launch.worktree = (target != owner_ctx.cwd).then(|| target.to_string_lossy().into_owned());
    let plan_binding = PlanLaunchBinding {
        plan_id: observed.id.clone(),
        plan_digest: observed.body_digest.clone().ok_or_else(|| {
            anyhow::anyhow!(
                "plan {} body digest is unavailable for automatic launch",
                observed.id
            )
        })?,
        plan_revision: observed.revision.clone(),
        intended_root: observed.target_root.clone(),
    };
    spawn_observed(
        &owner_ctx,
        &launch,
        Some(AutomaticLaunch {
            project: &ctx.cwd,
            observed,
        }),
        None,
        Some(plan_binding),
    )
}

struct AutomaticLaunch<'a> {
    project: &'a Path,
    observed: &'a stateroot_core::plans::PlanReadiness,
}

/// Captured intent, not a reusable locator lookup. Recheck the same logical
/// fork/context after acquiring its existing lifecycle operation guard.
struct ForkAdmission {
    owner: PathBuf,
    context: local_store::ForkContext,
}

impl ForkAdmission {
    fn capture(checkout: &Path, required: bool) -> Result<Option<Self>> {
        let context = local_store::fork_context(checkout);
        match context {
            Some(context) => Ok(Some(Self {
                owner: stateroot_core::roots::retained_storage_owner(checkout)?,
                context,
            })),
            None if required => anyhow::bail!(
                "worktree has no fork context; materialize a registered fork before delegation"
            ),
            None => Ok(None),
        }
    }

    fn from_record(record_root: &Path, record: &Value) -> Result<Option<Self>> {
        match record.get("fork_binding") {
            Some(binding) => Ok(Some(Self {
                owner: stateroot_core::roots::retained_storage_owner(record_root)?,
                context: serde_json::from_value(binding.clone())?,
            })),
            None if record["fork_id"].is_string() || record["worktree"].is_string() => {
                anyhow::bail!("fork execution binding is unavailable; reconcile and dispatch a fresh qualified attempt")
            }
            None => Ok(None),
        }
    }

    fn acquire(&self, checkout: &Path) -> Result<stateroot_core::safe_io::ResourceLock> {
        let guard = stateroot_core::roots::fork_operation_guard(&self.owner, &self.context.fork)?;
        self.validate(checkout)?;
        Ok(guard)
    }

    fn validate(&self, checkout: &Path) -> Result<()> {
        let current = local_store::fork_context(checkout).ok_or_else(|| {
            anyhow::anyhow!("fork context disappeared before execution admission")
        })?;
        if current.schema != self.context.schema
            || current.fork != self.context.fork
            || current.parent_root != self.context.parent_root
            || current.plan != self.context.plan
        {
            anyhow::bail!("fork execution binding changed before admission; locator is not execution identity");
        }
        let owner = stateroot_core::roots::retained_storage_owner(checkout)?;
        if !stateroot_core::path_identity::same_directory(&owner, &self.owner)? {
            anyhow::bail!("fork storage ownership changed before admission");
        }
        stateroot_core::roots::validate_fork_execution(&self.owner, &self.context.fork, checkout)?;
        Ok(())
    }
}

fn validate_request_fork_binding(record: &Value, expected: Option<&ForkAdmission>) -> Result<()> {
    let binding = expected
        .map(|fork| serde_json::to_value(&fork.context))
        .transpose()?;
    if record.get("fork_binding") != binding.as_ref() {
        anyhow::bail!("delegation key belongs to a different or unqualified fork binding; reconcile the original attempt before dispatching a fresh key");
    }
    Ok(())
}

fn spawn_observed(
    ctx: &Ctx,
    args: &DelegateArgs,
    automatic: Option<AutomaticLaunch<'_>>,
    reassignment: Option<&Value>,
    plan_binding: Option<PlanLaunchBinding>,
) -> Result<i32> {
    ctx.require_project()?;
    let to = args
        .to
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("delegate spawn requires --to <harness>"))?;
    let task = args
        .task
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("delegate spawn requires --task <text>"))?;
    let (id, command, _spec) = resolve(to)?;
    let caller_request = runtime::RuntimeRequest::from_args(args)?;

    let caller = Depth::read(args.max_depth)?;
    let depth = caller.current;
    let mut child_depth = caller.child()?;

    let work_dir = args
        .worktree
        .as_ref()
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.cwd.clone());
    let work_dir = stateroot_core::path_identity::native_launch_directory(&work_dir);
    let expected_fork = ForkAdmission::capture(&work_dir, args.worktree.is_some())?;
    if let Some(fork) = &expected_fork {
        let caller = stateroot_core::roots::retained_storage_owner(&ctx.cwd)?;
        if !stateroot_core::path_identity::same_directory(&caller, &fork.owner)? {
            anyhow::bail!("requested fork does not belong to the calling project");
        }
    }

    let ts = now_rfc3339();
    let stamp = ts.replace([':', '.'], "-");
    // Idempotency key (WS5): a caller-supplied key IS the record id, so a
    // replayed spawn re-attaches (live) or resubmits (failed/lost) instead of
    // blind double-spawning — OpenViking's Idempotency-Key pattern.
    if let Some(key) = &args.key {
        validate_key(key)?;
    }
    let launch = uuid::Uuid::new_v4();
    let record_id = args
        .key
        .clone()
        .unwrap_or_else(|| format!("{stamp}-{id}-{}", &launch.simple().to_string()[..12]));
    let dir = delegations_dir(&ctx.cwd);
    std::fs::create_dir_all(&dir)?;

    // Per-key state machine under the key lock (repair Phase 6B).
    let _guard = key_lock(&dir, &record_id)?;

    // Idempotency gate: an existing record with the same key decides.
    // Failed and lost workers are deliberately retryable under that same
    // identity.  A corrected runner or a transient harness failure must not
    // force a human to mint a new key, but terminal success/cancellation stay
    // immutable.  Keep a compact attempt history on the replacement record.
    let mut attempt = 1_u64;
    let mut retries = Vec::new();
    // A terminal record's pid is dead by definition — a live pid at that
    // number can only be the OS recycling it for an unrelated process, which
    // once misread a retry as "already running" and silently no-opped it.
    // Terminal retries skip the pid check entirely.
    let existing = load_record(&ctx.cwd, &record_id);
    let prior_request = existing
        .as_ref()
        .and_then(|(_, row)| runtime::recorded_request(row));
    let request = caller_request.with_defaults_from(prior_request.as_ref());
    // The request fingerprint: a same-key request that differs is a
    // different task — rejected, never silently re-keyed.
    let fingerprint = runtime::request_fingerprint(&id, task, args.worktree.as_deref(), &request);
    let reassigned_outcome = if let Some(prior) = reassignment {
        let identity = [
            "id",
            "attempt",
            "harness",
            "task",
            "worktree",
            "plan_id",
            "fork_binding",
        ];
        let current = existing
            .as_ref()
            .map(|(_, row)| row)
            .filter(|row| {
                identity
                    .iter()
                    .all(|field| row.get(*field) == prior.get(*field))
            })
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "delegation changed before reassignment; refresh and inspect its current state"
                )
            })?;
        match stateroot_core::delegation_status::interpret(current) {
            stateroot_core::delegation_status::DelegationStatus::Terminal(outcome)
                if matches!(outcome.as_str(), "failed" | "lost" | "timed_out") =>
            {
                Some(outcome)
            }
            stateroot_core::delegation_status::DelegationStatus::Lost => Some("lost".into()),
            _ => anyhow::bail!("only a failed, lost or timed-out delegation can be reassigned"),
        }
    } else {
        None
    };
    let had_existing = existing.is_some();
    if existing.is_none() && dir.join(format!("{record_id}.json")).exists() {
        anyhow::bail!("delegation {record_id} has unreadable or unsupported evidence; preserve and reconcile it before launch");
    }
    if let Some((_path, existing)) = existing {
        if let Some(limit) = existing["max_depth"].as_u64() {
            let limit = u32::try_from(limit)?;
            anyhow::ensure!(
                args.max_depth.is_none_or(|n| n <= limit),
                "cannot raise the depth limit on an existing delegation"
            );
            let prior = u32::try_from(
                existing["worker_depth"]
                    .as_u64()
                    .ok_or_else(|| anyhow::anyhow!("missing worker depth"))?,
            )?;
            child_depth.current = child_depth.current.max(prior);
            child_depth.limit = if args.max_depth.is_none() && std::env::var_os(LIMIT_ENV).is_none()
            {
                limit
            } else {
                child_depth.limit.min(limit)
            };
            anyhow::ensure!(
                child_depth.current <= child_depth.limit,
                "delegation depth cap reached on retry"
            );
        }
        let prior = existing.get("fingerprint").cloned().unwrap_or(json!(null));
        if reassignment.is_none() && prior != json!(null) && prior != fingerprint {
            anyhow::bail!(
                "delegation key `{record_id}` exists with a different request — pick a new key"
            );
        }
        validate_request_fork_binding(&existing, expected_fork.as_ref())?;
        validate_existing_plan_binding(&existing, plan_binding.as_ref(), automatic.is_some())?;
        if automatic.is_some() {
            // Includes failed/lost, starting and unknown: a periodic observation
            // never authorizes another attempt, even after service restart.
            if let Some(binding) = &plan_binding {
                validate_plan_launch_binding(&work_dir, binding, true)?;
            }
            return Ok(0);
        }
        let live = stateroot_core::delegation_status::interpret(&existing);
        let outcome = reassigned_outcome
            .as_deref()
            .unwrap_or_else(|| live.as_str());
        if reassigned_outcome.is_none() {
            match outcome {
                "failed" | "lost" => {}
                "running" if live.is_running() => {
                    if !args._quiet {
                        println!("delegation {record_id} already running (pid {}) — same key, no double-spawn", existing["pid"]);
                    }
                    return Ok(0);
                }
                "unknown" => anyhow::bail!(
                    "delegation {record_id} has an uncertain starting/unknown attempt; reconcile its original runtime before retrying"
                ),
                _ => anyhow::bail!("delegation key `{record_id}` already finished ({outcome}) — pick a new key"),
            }
        }
        attempt = existing.get("attempt").and_then(Value::as_u64).unwrap_or(1) + 1;
        retries = existing
            .get("retries")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        retries.push(json!({
            "attempt": attempt - 1,
            "worker_launch": existing.get("worker_launch"),
            "parent_launch": existing.get("parent_launch"),
            "parent_harness": existing.get("parent_harness"),
            "worker_depth": existing["worker_depth"],
            "max_depth": existing["max_depth"],
            "reserved_at": existing.get("ts"),
            "harness": existing.get("harness"),
            "command": existing.get("command"),
            "readiness_observation": existing.get("readiness_observation"),
            "plan_revision": existing.get("plan_revision"),
            "plan_digest": existing.get("plan_digest"),
            "intended_root": existing.get("intended_root"),
            "runtime": existing.get("runtime").cloned().unwrap_or(Value::Null),
            "outcome": outcome,
            "exit_code": existing.get("exit_code").cloned().unwrap_or(Value::Null),
            "duration_ms": existing.get("duration_ms").cloned().unwrap_or(Value::Null),
            "ended_at": existing.get("ended_at").cloned().unwrap_or(Value::Null),
            "outcome_root": existing.get("outcome_root").cloned().unwrap_or(Value::Null),
            "log": existing.get("log").cloned().unwrap_or(Value::Null),
        }));
    }

    // Lock order is delegation key -> logical fork, also used by the worker.
    // A retiring/reused locator cannot change the captured execution intent.
    let _fork_admission = expected_fork
        .as_ref()
        .map(|fork| fork.acquire(&work_dir))
        .transpose()?;
    let fork_plan = expected_fork
        .as_ref()
        .and_then(|fork| fork.context.plan.as_deref());
    let prior_plan = reassignment.and_then(|row| row["plan_id"].as_str());
    if let Some(plan) = prior_plan {
        anyhow::ensure!(
            fork_plan.is_none_or(|id| id == plan),
            "the original fork claims a different plan"
        );
        let (current, _) = stateroot_core::plans::load(&work_dir, plan).ok_or_else(|| {
            anyhow::anyhow!("bound plan {plan} is unavailable in the original checkout")
        })?;
        let closed = matches!(current.status.as_str(), "done" | "abandoned")
            || stateroot_core::plans::load(&ctx.cwd, plan)
                .is_some_and(|(trunk, _)| matches!(trunk.status.as_str(), "done" | "abandoned"));
        anyhow::ensure!(
            !closed,
            "plan {plan} is closed; its delegation cannot be reassigned"
        );
    }
    if let Some(binding) = &plan_binding {
        validate_plan_launch_binding(&work_dir, binding, had_existing)?;
    }

    // Recheck the exact graph/source/assignment observation while owning the
    // existing delegation key, immediately before reserving a new attempt.
    // This path never provisions another fork or infers an authorization.
    if let Some(launch) = &automatic {
        let expected = launch.observed;
        let authority =
            stateroot_core::plans::automatic_dispatch_authority(launch.project, &expected.id)
                .map_err(anyhow::Error::msg)?;
        if authority != ctx.cwd {
            anyhow::bail!("automatic dispatch owner changed before launch");
        }
        let current = stateroot_core::plans::graph(launch.project)
            .nodes
            .into_iter()
            .find(|node| node.id == expected.id)
            .ok_or_else(|| anyhow::anyhow!("plan disappeared before dispatch"))?;
        let target =
            stateroot_core::plans::execution_target(launch.project, current.target_fork.as_deref())
                .and_then(|p| p.canonicalize().ok());
        let requested_target = args
            .worktree
            .as_ref()
            .map(PathBuf::from)
            .unwrap_or_else(|| ctx.cwd.clone());
        if target.as_ref() != Some(&requested_target)
            || &current != expected
            || current.readiness != "ready"
            || current.dispatch_key.as_deref() != Some(record_id.as_str())
            || current.assignment.as_ref().is_none_or(|a| {
                a.harness != to || a.dispatch.as_ref().is_none_or(|d| d.task != task)
            })
        {
            anyhow::bail!(
                "plan readiness/source/assignment changed before launch; reconcile again"
            );
        }
    }

    let log_name = format!("{stamp}-{id}-d{depth}-{launch}.log");
    let log_path = dir.join(&log_name);
    let log_rel = format!(".stateroot/delegations/{log_name}");

    let home = stateroot_core::harness_install::home_dir().map_err(|e| anyhow::anyhow!(e))?;
    let skills = skill_prerequisites(ctx, &home, &args.skills)?;
    let prepared = runtime::prepare(&id, &command, &request, &skills, Some(&home))?;

    let parent_peer = if automatic.is_none() {
        notifications::parent_peer(&ctx.cwd, args.parent.as_deref()).unwrap_or_else(|err| {
            tracing::warn!("delegation caller unavailable: {err:#}");
            None
        })
    } else {
        None
    };
    // Reserve `starting` with the request fingerprint BEFORE spawning
    // (repair Phase 6B): a crash between reservation and spawn leaves a
    // resumable state, and a same-key replay with a different request is
    // rejected against this fingerprint.
    let mut record = json!({
        "schema_version": "stateroot.delegation.v2",
        "id": record_id,
        "worker_launch": launch.to_string(),
        "worker_depth": child_depth.current,
        "max_depth": child_depth.limit,
        "remaining": child_depth.remaining(),
        "ts": ts,
        "depth": depth,
        "harness": id,
        "task": task,
        "command": command,
        "status": "starting",
        "attempt": attempt,
        "fingerprint": fingerprint,
        "runtime": prepared.record,
        "log": log_rel,
        "process_namespace": stateroot_core::delegation_status::process_namespace(),
    });
    if let Some(caller) = local_store::fork_context(&ctx.cwd) {
        record["caller_fork"] = json!(caller.fork);
    }
    if let Some((parent, harness)) = worker::parent_launch(&ctx.cwd).filter(|_| depth > 0) {
        record["parent_launch"] = json!(parent.to_string());
        record["parent_harness"] = json!(harness);
    } else if let Some(peer) = &parent_peer {
        record["parent_harness"] = json!(peer.harness);
    }
    if let Some(launch) = &automatic {
        let observed = launch.observed;
        record["plan_id"] = json!(observed.id);
        record["plan_revision"] = json!(observed.revision);
        record["readiness_observation"] = serde_json::to_value(observed)?;
        record["fork_id"] = json!(observed.target_fork);
    }
    if let Some(fork) = &expected_fork {
        record["fork_id"] = json!(fork.context.fork);
        record["fork_binding"] = serde_json::to_value(&fork.context)?;
    }
    if let Some(plan) = prior_plan.or(args.plan.as_deref()) {
        record["plan_id"] = json!(plan);
    }
    if let Some(binding) = &plan_binding {
        record["plan_id"] = json!(binding.plan_id);
        record["plan_digest"] = json!(binding.plan_digest);
        record["plan_revision"] = json!(binding.plan_revision);
        if let Some(root) = &binding.intended_root {
            record["intended_root"] = json!(root);
        }
        record["execution_binding"] = json!({
            "schema_version": "stateroot.plan-execution-binding.v1",
            "plan_id": binding.plan_id,
            "plan_digest": binding.plan_digest,
            "plan_revision": binding.plan_revision,
            "intended_root": binding.intended_root,
            "target_checkout": work_dir.to_string_lossy(),
            "fork": expected_fork.as_ref().map(|fork| fork.context.fork.clone()),
            "fork_parent_root": expected_fork.as_ref().map(|fork| fork.context.parent_root.clone()),
            "attempt": attempt,
        });
    }
    if !retries.is_empty() {
        record["retries"] = Value::Array(retries);
    }
    if let Some(w) = &args.worktree {
        record["worktree"] = json!(w);
    }
    append_event(&mut record, "reserve", "starting reserved under key lock");
    if attempt > 1 {
        append_event(
            &mut record,
            "retry",
            &format!("retrying failed/lost delegation as attempt {attempt}"),
        );
    }
    write_record(&dir, &record)?;
    let launch_receipt = if automatic.is_none() {
        notifications::reserve(&ctx.cwd, &record, parent_peer).unwrap_or_else(|err| {
            tracing::warn!("delegation parent notification unavailable: {err:#}");
            None
        })
    } else {
        None
    };

    // Detached worker = this binary in hidden worker mode; its stdout/stderr
    // redirect into the delegation log (diagnostics + worker header line).
    // The fds MUST be O_APPEND: the worker keeps writing after finalize()
    // appends the outcome sections (e.g. the auto-update's tracing WARN at
    // process exit), and a stale shared offset would overwrite that content.
    let (log_file, log_err) = super::detached::open_log_append(&log_path)?;
    let mut worker_args = vec![
        "delegate".to_string(),
        "--to".to_string(),
        to.to_string(),
        "--task".to_string(),
        task.to_string(),
        "--_worker".to_string(),
        "--record-id".to_string(),
        record_id.clone(),
        "--record-in".to_string(),
        ctx.cwd.to_string_lossy().to_string(),
    ];
    if let Some(w) = &args.worktree {
        worker_args.push("--worktree".to_string());
        worker_args.push(w.clone());
    }
    for skill in &args.skills {
        worker_args.push("--skill".to_string());
        worker_args.push(skill.clone());
    }
    if args.ambient_skills {
        worker_args.push("--ambient-skills".to_string());
    }
    request.push_cli_flags(&mut worker_args);
    let child = {
        let mut cmd = std::process::Command::new(
            std::env::current_exe().map_err(|e| anyhow::anyhow!("resolve own binary: {e}"))?,
        );
        cmd.args(&worker_args)
            .current_dir(&work_dir)
            .env(DEPTH_ENV, child_depth.current.to_string())
            .env(LIMIT_ENV, child_depth.limit.to_string())
            .env_remove("CODEX_THREAD_ID")
            .stdout(log_file)
            .stderr(log_err);
        let plan = super::detached::DetachPlan {
            args: worker_args.clone(),
            setsid: cfg!(unix),
            breakaway: cfg!(windows),
            stdin_null: true,
        };
        debug_assert!(!super::detached::argv_looks_like_secret(&plan.args));
        super::detached::apply_detach_flags(&mut cmd, &plan);
        cmd.spawn()?
    };
    let pid = child.id();
    drop(child); // detached: no wait, no kill, ever.

    // Transition starting → running with the pid (the reservation already
    // exists; update it in place under the key lock we still hold).
    {
        let obj = record.as_object_mut().expect("record object");
        obj.insert("status".into(), json!("running"));
        obj.insert("pid".into(), json!(pid));
    }
    append_event(&mut record, "spawn", &format!("pid {pid}"));
    write_record(&dir, &record)?;
    if !args._quiet && args.json {
        if let Some(receipt) = launch_receipt {
            record["launch_receipt"] = json!(receipt);
        }
        println!("{}", serde_json::to_string_pretty(&record)?);
    } else if !args._quiet {
        println!(
            "delegated to {id} · delegation {} · running in background (pid {pid})",
            record["id"].as_str().unwrap_or("")
        );
        println!(
            "  log: {log_rel} · observe: `stateroot delegate status {}`",
            record["id"].as_str().unwrap_or("")
        );
        if let Some(receipt) = launch_receipt {
            println!("{}{receipt}", notifications::RECEIPT_LABEL);
        }
    }
    Ok(0)
}

/// The worker: run the delegation to its natural end and finalize the record.
/// Every failure mode lands IN the record — never silently.
fn worker(ctx: &Ctx, args: &DelegateArgs) -> Result<i32> {
    ctx.require_project()?;
    let record_id = args
        .record_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("worker requires --record-id <id>"))?;
    let to = args
        .to
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("worker requires --to <harness>"))?;
    let task = args
        .task
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("worker requires --task <text>"))?;
    // The record and the lineage note belong to the CALLING project even
    // when the work runs in a fork worktree (WS5 --worktree).
    let record_root: PathBuf = args
        .record_in
        .clone()
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.cwd.clone());
    let started = std::time::Instant::now();
    // The attempt this worker is serving, read from the reservation that
    // spawned it. A same-key retry re-reserves the record with a higher
    // attempt while a slow capture from an earlier attempt may still be
    // in flight — the guard below stops that late write from clobbering
    // the newer reservation.
    let reservation = load_record(&record_root, record_id).map(|(_, record)| record);
    let my_attempt = reservation
        .as_ref()
        .and_then(|record| record.get("attempt").and_then(Value::as_u64))
        .unwrap_or(1);
    let bound_task = reservation
        .as_ref()
        .and_then(|record| record["plan_id"].as_str())
        .map(|id| {
            format!("Execute recorded plan {id}. Read .stateroot/plans/{id}.md first.\n\n{task}")
        });
    let result = worker_run(
        ctx,
        args,
        to,
        bound_task.as_deref().unwrap_or(task),
        my_attempt,
    );
    // Terminal outcome is only one part of completion: retain the same fork
    // ownership through late root/intelligence capture and finalization writes.
    // Match parent/worker admission lock order and never hold this over the run.
    let captured = reservation
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("worker reservation unavailable before finalization"))?;
    let final_admission = ForkAdmission::from_record(&record_root, captured)?;
    let final_key = key_lock(&delegations_dir(&record_root), record_id)?;
    validate_worker_reservation(&record_root, record_id, args, my_attempt, captured)?;
    let _final_fork = final_admission
        .as_ref()
        .map(|fork| fork.acquire(&ctx.cwd))
        .transpose()?;
    validate_worker_checkout(&record_root, &ctx.cwd, final_admission.as_ref())?;
    validate_worker_plan_binding(&record_root, &ctx.cwd, captured)?;
    match result {
        Ok((id, output)) => {
            let outcome = if output.status.success() {
                "completed"
            } else {
                "failed"
            };
            // Publish terminal state last. Same-key callers may retry as soon
            // as they observe it; slow capture/lineage writes must already be
            // finished while the admission and key guards still protect them.
            episodic_lineage(
                &record_root,
                &id,
                task,
                outcome,
                started.elapsed().as_secs(),
            )?;
            capture_outcome_root_with_guard(
                &ctx.cwd,
                &record_root,
                record_id,
                &id,
                my_attempt,
                Some(&final_key),
            );
            finalize_locked(
                &record_root,
                record_id,
                my_attempt,
                outcome,
                output.status.code(),
                started.elapsed().as_millis(),
                &format!(
                    "\noutcome: {outcome} · exit_code: {:?} · duration_ms: {}\n\n--- stdout ---\n{}\n\n--- stderr ---\n{}\n",
                    output.status.code(),
                    started.elapsed().as_millis(),
                    output.stdout,
                    output.stderr
                ),
            )?;
            Ok(output.status.code().unwrap_or(1))
        }
        Err(err) => {
            let _ = finalize_locked(
                &record_root,
                record_id,
                my_attempt,
                "failed",
                None,
                started.elapsed().as_millis(),
                &format!("\noutcome: failed · worker error: {err:#}\n"),
            );
            Err(err)
        }
    }
}

/// Snapshot the delegated worktree into the fork lineage and record the
/// root — completion/cancellation is not terminal until this lands
/// (best-effort: the error is recorded in the record's events, never
/// silently dropped on the floor).
#[cfg(test)]
fn capture_outcome_root(
    work_dir: &Path,
    record_root: &Path,
    record_id: &str,
    harness: &str,
    attempt: u64,
) {
    capture_outcome_root_with_guard(work_dir, record_root, record_id, harness, attempt, None);
}

#[cfg(test)]
thread_local! {
    static TEST_AFTER_OUTCOME_SNAPSHOT: std::cell::RefCell<Option<OutcomeCaptureObserver>> = const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
type OutcomeCaptureObserver = Box<dyn FnOnce(&Path)>;

fn capture_outcome_root_with_guard(
    work_dir: &Path,
    record_root: &Path,
    record_id: &str,
    harness: &str,
    attempt: u64,
    held_key_guard: Option<&stateroot_core::safe_io::ResourceLock>,
) {
    let Some((_, captured)) = load_record(record_root, record_id) else {
        return;
    };
    // Attempt guard (see finalize): a re-reserved record belongs to a newer
    // attempt; the older attempt's root pointer must not clobber it.
    if captured.get("attempt").and_then(Value::as_u64) != Some(attempt) {
        return;
    }
    // Terminal delegation capture is an explicit semantic milestone, not
    // ordinary changed-project-file detection: the outcome root must seal
    // the final live store (closed plan, return handoff, late captured
    // intelligence) even when no product file moved since the code root.
    // `snap_if_changed` intentionally ignores `.stateroot/` deltas and
    // would reuse the pre-intelligence root here.
    let result = stateroot_core::roots::create_root(
        work_dir,
        harness,
        "milestone: delegation outcome",
        None,
    );
    #[cfg(test)]
    if let Some(observer) = TEST_AFTER_OUTCOME_SNAPSHOT.with(|slot| slot.borrow_mut().take()) {
        observer(record_root);
    }
    // Snapshotting can be slow. Serialize only the final read/check/save with
    // retry reservations; cancellation already owns this same key guard.
    let _guard = if held_key_guard.is_none() {
        match key_lock(&delegations_dir(record_root), record_id) {
            Ok(guard) => Some(guard),
            Err(error) => {
                tracing::warn!("delegation {record_id} outcome capture was not attached: {error}");
                return;
            }
        }
    } else {
        None
    };
    let Some((path, mut record)) = load_record(record_root, record_id) else {
        return;
    };
    if [
        "id",
        "attempt",
        "pid",
        "process_namespace",
        "fingerprint",
        "ts",
        "log",
        "harness",
        "command",
        "outcome",
        "status",
    ]
    .iter()
    .any(|field| record.get(*field) != captured.get(*field))
    {
        return;
    }
    match result {
        Ok((manifest, _transition)) => {
            record["outcome_root"] = json!(manifest.id);
            append_event(&mut record, "capture", "worktree captured to fork lineage");
        }
        Err(err) => {
            append_event(&mut record, "capture-error", &format!("{err}"));
        }
    }
    let _ = save_record(&path, &record);
}

/// The worker's run path (today's flow, minus any kill condition).
fn worker_run(
    ctx: &Ctx,
    args: &DelegateArgs,
    to: &str,
    task: &str,
    attempt: u64,
) -> Result<(String, harness_cli::HarnessOutput)> {
    let (id, command, spec) = resolve(to)?;
    // The launcher and its native harness represent the same agent.
    let level = Depth::read(None)?;
    let depth = level.current;
    anyhow::ensure!(
        depth <= level.limit,
        "delegation depth cap reached in worker"
    );
    // Header line lands in the log via the spawn-time redirect.
    println!(
        "delegation to {id} · depth {depth} · {} · running (pid {})",
        now_rfc3339(),
        std::process::id()
    );

    let record_id = args.record_id.as_deref().unwrap_or("unrecorded");
    let record_root = args.record_in.as_deref().map(Path::new).unwrap_or(&ctx.cwd);
    let captured = load_record(record_root, record_id)
        .ok_or_else(|| anyhow::anyhow!("worker reservation unavailable before output admission"))?
        .1;
    let request = runtime::RuntimeRequest::from_args(args)?;
    anyhow::ensure!(
        request.json() == captured["runtime"]["requested"],
        "worker runtime request differs from launch reservation"
    );
    if captured.get("worker_depth").is_some() {
        anyhow::ensure!(
            captured["worker_depth"] == depth && captured["max_depth"] == level.limit,
            "worker depth differs from launch reservation"
        );
    }
    let admission = ForkAdmission::from_record(record_root, &captured)?;
    let storage = {
        let _key = key_lock(&delegations_dir(record_root), record_id)?;
        validate_worker_reservation(record_root, record_id, args, attempt, &captured)?;
        let _fork = admission
            .as_ref()
            .map(|fork| fork.acquire(&ctx.cwd))
            .transpose()?;
        let owner = validate_worker_checkout(record_root, &ctx.cwd, admission.as_ref())?;
        validate_worker_plan_binding(record_root, &ctx.cwd, &captured)?;
        let storage = stateroot_core::build_storage::prepare_delegate_execution(
            &owner,
            &ctx.cwd,
            &format!("delegate:{record_id}:{attempt}"),
        );
        attach_build_storage_locked(record_root, record_id, attempt, storage.disposition())?;
        storage
    };
    let build_contract = if storage.disposition().state == "active" {
        "\nThe supplied CARGO_TARGET_DIR is an exclusively leased, rebuildable output lane. Keep source and required deliverables outside it, or retain the lane with a .stateroot-retain marker beside its target directory. Background consumers keep its ownership unresolved until closure is proven."
    } else {
        ""
    };
    let guidance = if level.remaining() == 0 {
        "Finish directly. Further delegation is disabled."
    } else {
        "You can delegate independent subtasks within this limit. Verify their results before finishing."
    };
    let checkout = stateroot_core::path_identity::native_launch_directory(
        &stateroot_core::path_identity::resolve_existing_dir(&ctx.cwd)
            .unwrap_or_else(|| ctx.cwd.clone()),
    );
    let workspace_note = if local_store::fork_context(&ctx.cwd).is_some() {
        format!(
            "\nExecution checkout (read, edit, and validate here): {}.\nInterpret project-relative paths and absolute paths under the plan's source checkout ({}) as belonging to this execution checkout; deliberate external references and literal fixture paths stay as written.\n",
            checkout.display(),
            record_root.display()
        )
    } else {
        format!(
            "\nExecution checkout (read, edit, and validate here): {}.\n",
            checkout.display()
        )
    };
    let prompt = format!(
        "{SUBAGENT_CONTRACT}{build_contract}\n{} {guidance}{workspace_note}\n{task}",
        level.summary()
    );
    let home = stateroot_core::harness_install::home_dir().map_err(|e| anyhow::anyhow!(e))?;
    let skills = skill_prerequisites(ctx, &home, &args.skills)?;
    let prepared = runtime::prepare(&id, &command, &request, &skills, Some(&home))?;
    anyhow::ensure!(
        prepared.record["observed"]["applied"] == captured["runtime"]["observed"]["applied"],
        "worker runtime observation differs from launch reservation"
    );
    let skill_paths = skills
        .iter()
        .map(|skill| skill.path.display().to_string())
        .collect::<Vec<_>>();
    let mut environment = vec![
        (DEPTH_ENV.to_string(), depth.to_string()),
        (LIMIT_ENV.to_string(), level.limit.to_string()),
    ];
    if let Some(launch) = captured["worker_launch"].as_str() {
        environment.push((
            worker::ENV.into(),
            serde_json::to_string(&(launch, &id, &ctx.cwd))?,
        ));
    }
    environment.extend(storage.environment());
    let policy = harness_cli::LaunchPolicy {
        skill_paths,
        ambient_skills: args.ambient_skills,
        runtime_args: prepared.argv_args,
        env: environment,
    };
    // NO cap: the harness runs to its natural end. Its own internal limits
    // belong to the harness, not to us.
    let result = harness_cli::run_capture_streaming(&ctx.cwd, &id, &spec, &prompt, &policy, None);
    let disposition = storage.finish();
    let attached = (|| -> Result<()> {
        let _key = key_lock(&delegations_dir(record_root), record_id)?;
        validate_worker_reservation(record_root, record_id, args, attempt, &captured)?;
        let _fork = admission
            .as_ref()
            .map(|fork| fork.acquire(&ctx.cwd))
            .transpose()?;
        validate_worker_checkout(record_root, &ctx.cwd, admission.as_ref())?;
        validate_worker_plan_binding(record_root, &ctx.cwd, &captured)?;
        attach_build_storage_locked(record_root, record_id, attempt, &disposition)
    })();
    if let Err(error) = attached {
        tracing::warn!("delegation build-storage completion observation unavailable: {error}");
    }
    let output = result?;
    Ok((id, output))
}

fn validate_worker_reservation(
    root: &Path,
    id: &str,
    args: &DelegateArgs,
    attempt: u64,
    captured: &Value,
) -> Result<()> {
    let current = load_record(root, id)
        .ok_or_else(|| anyhow::anyhow!("worker reservation disappeared"))?
        .1;
    if current["attempt"].as_u64() != Some(attempt)
        || current["harness"].as_str() != args.to.as_deref().map(normalize_harness).as_deref()
        || current["task"].as_str() != args.task.as_deref()
        || current["fork_binding"] != captured["fork_binding"]
        || current["plan_id"] != captured["plan_id"]
        || current["plan_digest"] != captured["plan_digest"]
        || current["plan_revision"] != captured["plan_revision"]
        || current["intended_root"] != captured["intended_root"]
        || current["execution_binding"] != captured["execution_binding"]
        || current["runtime"]["requested"] != captured["runtime"]["requested"]
        || current["pid"]
            .as_u64()
            .is_some_and(|pid| pid != u64::from(std::process::id()))
    {
        anyhow::bail!("worker reservation changed before execution/output admission");
    }
    Ok(())
}

fn validate_worker_checkout(
    record_root: &Path,
    checkout: &Path,
    admission: Option<&ForkAdmission>,
) -> Result<PathBuf> {
    if admission.is_none() && local_store::fork_context(checkout).is_some() {
        anyhow::bail!("unbound worker cannot execute in a fork checkout");
    }
    let owner = stateroot_core::roots::retained_storage_owner(checkout)?;
    let caller = stateroot_core::roots::retained_storage_owner(record_root)?;
    if !stateroot_core::path_identity::same_directory(&owner, &caller)? {
        anyhow::bail!("worker checkout no longer belongs to its calling project");
    }
    Ok(owner)
}

fn validate_worker_plan_binding(record_root: &Path, checkout: &Path, record: &Value) -> Result<()> {
    if let Some(worktree) = record["worktree"].as_str() {
        let recorded = Path::new(worktree);
        let recorded = if recorded.is_absolute() {
            recorded.to_path_buf()
        } else {
            record_root.join(recorded)
        };
        anyhow::ensure!(
            stateroot_core::path_identity::same_directory(&recorded, checkout)?,
            "worker execution checkout differs from its bound target checkout"
        );
    }
    let Some(plan_id) = record["plan_id"].as_str() else {
        return Ok(());
    };
    let expected_digest = record["plan_digest"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("worker plan reservation has no bound plan digest"))?;
    let actual_digest = plan_body_digest(checkout, plan_id).map_err(|_| {
        anyhow::anyhow!(
            "bound plan {plan_id} is unavailable in worker checkout {}",
            checkout.display()
        )
    })?;
    anyhow::ensure!(
        actual_digest == expected_digest,
        "worker plan body no longer matches its reservation"
    );
    if let Some(fork) = local_store::fork_context(checkout) {
        anyhow::ensure!(
            fork.plan.as_deref() == Some(plan_id),
            "worker fork `{}` is not bound to plan {plan_id}",
            fork.fork
        );
    }
    if let Some(expected_root) = record["intended_root"].as_str() {
        let actual_root = stateroot_core::roots::latest_root(checkout)?
            .ok_or_else(|| anyhow::anyhow!("worker checkout has no bound intended root"))?;
        if actual_root != expected_root {
            anyhow::ensure!(
                stateroot_core::roots::lineage_contains(checkout, &actual_root, expected_root)?,
                "worker intended root changed since reservation"
            );
        }
    }
    if let Some(binding) = record.get("execution_binding") {
        anyhow::ensure!(
            binding["schema_version"] == "stateroot.plan-execution-binding.v1"
                && binding["plan_id"] == record["plan_id"]
                && binding["plan_digest"] == record["plan_digest"]
                && binding["plan_revision"] == record["plan_revision"]
                && record["plan_revision"].is_string()
                && !record["plan_revision"]
                    .as_str()
                    .unwrap_or_default()
                    .is_empty()
                && binding["intended_root"] == record["intended_root"]
                && binding["attempt"] == record["attempt"],
            "worker execution binding differs from its reservation"
        );
        if let Some(target) = binding["target_checkout"].as_str() {
            let target = Path::new(target);
            let target = if target.is_absolute() {
                target.to_path_buf()
            } else {
                record_root.join(target)
            };
            anyhow::ensure!(
                stateroot_core::path_identity::same_directory(&target, checkout)?,
                "worker checkout differs from its execution binding target"
            );
        }
    }
    Ok(())
}

// Caller owns the existing delegation key and, for forks, operation guard.
fn attach_build_storage_locked(
    root: &Path,
    id: &str,
    attempt: u64,
    disposition: &stateroot_core::build_storage::OutputDisposition,
) -> Result<()> {
    let Some((path, mut record)) = load_record(root, id) else {
        anyhow::bail!("worker record unavailable during output publication");
    };
    if record["attempt"].as_u64() != Some(attempt) {
        anyhow::bail!("worker attempt changed during output publication");
    }
    record["build_storage"] = disposition.shared_observation();
    save_record(&path, &record)
}

/// Rewrite a record file with final fields (status → outcome).
#[cfg(test)]
fn finalize(
    record_root: &Path,
    record_id: &str,
    attempt: u64,
    outcome: &str,
    exit_code: Option<i32>,
    duration_ms: u128,
    log_append: &str,
) -> Result<()> {
    let _guard = key_lock(&delegations_dir(record_root), record_id)?;
    finalize_locked(
        record_root,
        record_id,
        attempt,
        outcome,
        exit_code,
        duration_ms,
        log_append,
    )
}

fn finalize_locked(
    record_root: &Path,
    record_id: &str,
    attempt: u64,
    outcome: &str,
    exit_code: Option<i32>,
    duration_ms: u128,
    log_append: &str,
) -> Result<()> {
    let Some((path, mut record)) = load_record(record_root, record_id) else {
        anyhow::bail!("worker record `{record_id}` is gone — cannot finalize");
    };
    // Attempt guard: a same-key retry may have re-reserved the record while
    // this worker was finishing. A late write from the older attempt must
    // never overwrite the newer reservation.
    if record.get("attempt").and_then(Value::as_u64) != Some(attempt) {
        return Ok(());
    }
    if let Some(log_rel) = record.get("log").and_then(Value::as_str) {
        let log_path = record_root.join(log_rel);
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)?;
        file.write_all(log_append.as_bytes())?;
    }
    let obj = record.as_object_mut().unwrap();
    obj.remove("status");
    obj.insert("outcome".into(), json!(outcome));
    obj.insert("exit_code".into(), json!(exit_code));
    obj.insert("duration_ms".into(), json!(duration_ms));
    obj.insert("ended_at".into(), json!(now_rfc3339()));
    append_event(&mut record, "finalize", outcome);
    save_record(&path, &record)?;
    Ok(())
}

fn write_record(dir: &Path, record: &Value) -> Result<()> {
    let id = record
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("record without id"))?;
    stateroot_core::safe_io::atomic_replace_json(&dir.join(format!("{id}.json")), record)?;
    Ok(())
}

/// Load one record by id (exact, or a unique prefix).
fn load_record(project_dir: &Path, id: &str) -> Option<(PathBuf, Value)> {
    let all = read_records(project_dir);
    if let Some(found) = all
        .iter()
        .find(|(_, r)| r.get("id").and_then(Value::as_str) == Some(id))
    {
        return Some(found.clone());
    }
    let matches: Vec<&(PathBuf, Value)> = all
        .iter()
        .filter(|(_, r)| {
            r.get("id")
                .and_then(Value::as_str)
                .is_some_and(|rid| rid.starts_with(id))
        })
        .collect();
    if matches.len() == 1 {
        Some(matches[0].clone())
    } else {
        None
    }
}

/// Every delegation record file, newest first — parsed records only
/// (id-keyed lookups); degraded entries stay visible through
/// `delegation_status::read_entries` in the observational surfaces.
pub(crate) fn read_records(project_dir: &Path) -> Vec<(PathBuf, Value)> {
    stateroot_core::delegation_status::read_records(project_dir)
}

/// pid liveness on Windows: `tasklist` filter probe (no new deps).
#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map(|out| {
            let text = String::from_utf8_lossy(&out.stdout);
            out.status.success()
                && text.lines().any(|line| {
                    let Some(rest) = line.trim().strip_prefix('"') else {
                        return false;
                    };
                    let Some((_, columns)) = rest.split_once("\",") else {
                        return false;
                    };
                    columns
                        .split(',')
                        .next()
                        .and_then(|value| value.trim_matches('"').parse::<u32>().ok())
                        == Some(pid)
                })
        })
        .unwrap_or(false)
}

/// Run `stateroot delegate list`.
fn list(entries: &[stateroot_core::delegation_status::DelegationEntry]) -> Result<()> {
    if entries.is_empty() {
        println!("no delegations recorded");
        return Ok(());
    }
    for entry in entries {
        match entry {
            stateroot_core::delegation_status::DelegationEntry::Record(_, record) => {
                let status = stateroot_core::delegation_status::interpret(record);
                let id = record.get("id").and_then(Value::as_str).unwrap_or("");
                let harness = record.get("harness").and_then(Value::as_str).unwrap_or("");
                let task = record.get("task").and_then(Value::as_str).unwrap_or("");
                println!(
                    "{} · {} · {} · {}",
                    id,
                    harness,
                    status.as_str(),
                    truncate(task, 60)
                );
            }
            stateroot_core::delegation_status::DelegationEntry::Degraded { path, reason } => {
                let file = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                println!("{file} · degraded · {reason} (bytes preserved)");
            }
        }
    }
    Ok(())
}

/// Run `stateroot delegate status <id>` — the record plus a bounded log tail.
fn status(ctx: &Ctx, id: &str, json_out: bool) -> Result<Value> {
    ctx.require_project()?;
    let Some((_path, record)) = load_record(&ctx.cwd, id) else {
        anyhow::bail!("no delegation matches `{id}` — run `stateroot delegate list`");
    };
    let live = stateroot_core::delegation_status::interpret(&record);
    let live = live.as_str();
    let harness = record.get("harness").and_then(Value::as_str).unwrap_or("");
    let task = record.get("task").and_then(Value::as_str).unwrap_or("");
    let identity = worker::describe(&ctx.cwd, &record);
    let runtime_inspection = runtime::inspect_record(&record);
    let coordination = runtime::coordination(&record, &identity);
    if json_out {
        println!(
            "{}",
            json!({"id":record["id"], "attempt":record["attempt"],"status":live,
            "harness":harness,"plan_id":record["plan_id"],
            "worker_launch":record["worker_launch"],"parent_launch":record["parent_launch"],
            "parent_harness":record["parent_harness"],"caller_fork":record["caller_fork"],
            "worker_depth":record["worker_depth"],"max_depth":record["max_depth"],"remaining":record["remaining"],"fork_id":record["fork_id"],
            "worktree":record["worktree"],"worker":identity,"runtime":runtime_inspection,
            "coordination":coordination})
        );
        return Ok(record);
    }
    println!(
        "delegation {} · {} · {live}",
        record["id"].as_str().unwrap_or(""),
        harness
    );
    if let (Some(worker), Some(limit)) = (
        record["worker_depth"].as_u64(),
        record["max_depth"].as_u64(),
    ) {
        println!(
            "  worker depth: {worker}/{limit} · remaining generations: {}",
            limit.saturating_sub(worker)
        );
    } else {
        println!("  worker depth: unknown (record predates depth fields)");
    }
    if let Some(address) = identity["address"].as_str() {
        println!(
            "  peer: {address} · session {} · {} · delegate:{}",
            identity["session"].as_str().unwrap_or_default(),
            identity["route"].as_str().unwrap_or_default(),
            record["id"].as_str().unwrap_or_default()
        );
    } else {
        println!(
            "  peer unavailable: {}",
            identity["reason"].as_str().unwrap_or_default()
        );
    }
    if live == "cancelling" {
        println!(
            "  cancellation in flight — if the canceller died, `stateroot delegate cancel {id}` resumes it (never a permanent terminal lie)",
            id = record["id"].as_str().unwrap_or("")
        );
    }
    println!("  task: {}", truncate(task, 200));
    println!("  runtime: {}", runtime::summary_line(&runtime_inspection));
    if let Some(pid) = record.get("pid").and_then(Value::as_u64) {
        println!("  pid: {pid}");
    }
    if let (Some(code), Some(ms)) = (record.get("exit_code"), record.get("duration_ms")) {
        println!("  exit_code: {code} · duration_ms: {ms}");
    }
    let log_rel = record.get("log").and_then(Value::as_str).unwrap_or("");
    let log_body = std::fs::read_to_string(ctx.cwd.join(log_rel)).unwrap_or_default();
    println!("  log: {log_rel}");
    if log_body.trim().is_empty() {
        println!("  (log is empty so far — the worker writes it at completion)");
    } else {
        println!("\n{}", tail(&log_body, STATUS_TAIL_CAP));
    }
    Ok(record)
}

/// Episodic lineage note (written by the worker at completion).
fn episodic_lineage(
    record_root: &Path,
    harness_id: &str,
    task: &str,
    outcome: &str,
    secs: u64,
) -> Result<()> {
    let record = json!({
        "ts": now_rfc3339(),
        "harness": "cli",
        "note": format!(
            "delegated to {harness_id}: {} → {outcome} ({secs}s)",
            truncate(task, 160)
        ),
        "files": [],
    });
    local_store::append_episodic(record_root, &record)?;
    Ok(())
}

/// Two-phase cancel with a full process-tree stop and a partial capture
/// (repair Phase 6B — owner-ratified contract): persist `cancelling`,
/// signal the worker's whole process GROUP (the detached worker is a group
/// leader via setsid/breakaway, so its harness children are covered),
/// escalate TERM → KILL, verify the group is gone, snapshot the partial
/// worktree into the fork lineage, and only then record
/// `cancelled_with_root`. A crash after `cancelling` is resumed by the
/// next read of the record — never a permanent terminal lie.
fn cancel(ctx: &Ctx, id: &str) -> Result<()> {
    ctx.require_project()?;
    let Some((_path, record)) = load_record(&ctx.cwd, id) else {
        anyhow::bail!("no delegation matches `{id}` — run `stateroot delegate list`");
    };
    if let Some(outcome) = record.get("outcome").and_then(Value::as_str) {
        if outcome != "cancelling" {
            println!("delegation {id} is already {outcome}");
            return Ok(());
        }
    }
    let record_id = record
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or(id)
        .to_string();
    let dir = delegations_dir(&ctx.cwd);
    let _guard = key_lock(&dir, &record_id)?;
    // Re-read under the lock (cancel and worker finalize serialize).
    let Some((path, mut record)) = load_record(&ctx.cwd, &record_id) else {
        anyhow::bail!("delegation record `{record_id}` vanished mid-cancel");
    };
    if let Some(outcome) = record.get("outcome").and_then(Value::as_str) {
        if outcome != "cancelling" {
            println!("delegation {record_id} is already {outcome}");
            return Ok(());
        }
    }
    let pid = record.get("pid").and_then(Value::as_u64).unwrap_or(0) as u32;

    if !stateroot_core::delegation_status::owns_namespace(&record) {
        anyhow::bail!("cannot cancel delegation {record_id}: its process ownership is unverified on this host; use the original runtime");
    }

    // Phase 1: persisted cancelling — observers see it immediately.
    {
        let obj = record.as_object_mut().unwrap();
        obj.remove("status");
        obj.insert("outcome".into(), json!("cancelling"));
    }
    append_event(&mut record, "cancel-requested", &format!("pid {pid}"));
    save_record(&path, &record)?;

    // Stop the process tree: TERM the group, wait, escalate to KILL.
    if pid != 0 && group_alive(pid) {
        signal_group(pid, Signal::Term);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while group_alive(pid) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if group_alive(pid) {
            append_event(
                &mut record,
                "cancel-escalate",
                "TERM ignored; sending KILL to the group",
            );
            signal_group(pid, Signal::Kill);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while group_alive(pid) && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    }
    let confirmed = pid == 0 || !group_alive(pid);
    append_event(
        &mut record,
        if confirmed {
            "cancel-confirmed"
        } else {
            "cancel-unconfirmed"
        },
        if confirmed {
            "process tree verified stopped"
        } else {
            "process tree remains active or unverified"
        },
    );
    save_record(&path, &record)?;

    if !confirmed {
        record["cancel_confirmed"] = json!(false);
        save_record(&path, &record)?;
        println!("delegation {record_id} cancellation pending — process tree remains active or unverified");
        return Ok(());
    }

    // Phase 2: partial capture BEFORE the terminal record — cancellation
    // is not terminal until the partial work is a root in the fork lineage.
    let harness = record
        .get("harness")
        .and_then(Value::as_str)
        .unwrap_or("cli")
        .to_string();
    let work_dir = record
        .get("worktree")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.cwd.clone());
    let cancel_attempt = record.get("attempt").and_then(Value::as_u64).unwrap_or(1);
    let admission = ForkAdmission::from_record(&ctx.cwd, &record)?;
    let _fork = admission
        .as_ref()
        .map(|fork| fork.acquire(&work_dir))
        .transpose()?;
    validate_worker_checkout(&ctx.cwd, &work_dir, admission.as_ref())?;
    capture_outcome_root_with_guard(
        &work_dir,
        &ctx.cwd,
        &record_id,
        &harness,
        cancel_attempt,
        Some(&_guard),
    );
    let Some((path, mut record)) = load_record(&ctx.cwd, &record_id) else {
        anyhow::bail!("delegation record `{record_id}` vanished mid-cancel");
    };
    anyhow::ensure!(record.get("outcome_root").and_then(Value::as_str).is_some()
            && record["events"].as_array().and_then(|events| events.last()).and_then(|event| event["event"].as_str()) == Some("capture"),
        "delegation {record_id} stopped but partial capture is unavailable; cancellation remains pending");
    {
        let obj = record.as_object_mut().unwrap();
        obj.insert("outcome".into(), json!("cancelled_with_root"));
        obj.insert("cancel_confirmed".into(), json!(confirmed));
        obj.insert("ended_at".into(), json!(now_rfc3339()));
    }
    append_event(
        &mut record,
        "cancel-finalized",
        "partial work captured; recorded",
    );
    save_record(&path, &record)?;
    let log_rel = record.get("log").and_then(Value::as_str).unwrap_or("");
    println!(
        "delegation {record_id} cancelled_with_root{} — partial work kept (log: {log_rel})",
        if confirmed {
            ""
        } else {
            " (process tree NOT confirmed dead)"
        }
    );
    Ok(())
}

enum Signal {
    Term,
    Kill,
}

#[cfg(unix)]
fn signal_group(pgid: u32, signal: Signal) {
    let sig = match signal {
        Signal::Term => libc::SIGTERM,
        Signal::Kill => libc::SIGKILL,
    };
    // kill(2) with a negative pid signals the whole process group — direct
    // syscall, no /bin/kill arg-parsing variance across distros/procps
    // versions (the CI ubuntu runner silently rejected the CLI form while
    // WSL accepted it).
    unsafe {
        libc::kill(-(pgid as i32), sig);
    }
}

#[cfg(windows)]
fn signal_group(pid: u32, signal: Signal) {
    let _ = signal;
    // taskkill /T covers the process tree rooted at the worker.
    let _ = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(target_os = "linux")]
fn group_alive(pgid: u32) -> bool {
    if unsafe { libc::kill(-(pgid as i32), 0) } != 0 {
        return std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH);
    }
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return true;
    };
    let mut observed = false;
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<i32>().ok())
        else {
            continue;
        };
        if unsafe { libc::getpgid(pid) } != pgid as i32 {
            continue;
        }
        observed = true;
        match std::fs::read_to_string(entry.path().join("stat")) {
            Ok(stat) => match stat
                .rsplit_once(") ")
                .and_then(|(_, fields)| fields.chars().next())
            {
                Some('Z' | 'X') => {}
                _ => return true,
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return true,
        }
    }
    // Unobservable membership is uncertainty, not confirmed termination.
    !observed
}

#[cfg(all(unix, not(target_os = "linux")))]
fn group_alive(pgid: u32) -> bool {
    // kill(2) with a negative pid and signal 0 probes the process group.
    (unsafe { libc::kill(-(pgid as i32), 0) == 0 })
        || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(windows)]
fn group_alive(pid: u32) -> bool {
    pid_alive(pid)
}

/// The last N delegation entries for the digest section. Records render
/// with the shared status interpretation; degraded entries stay visible as
/// concise preserved-record notes (never silently omitted).
pub(crate) fn recent_delegations(
    project_dir: &Path,
    count: usize,
) -> Vec<(String, String, String)> {
    stateroot_core::delegation_status::read_entries(project_dir)
        .iter()
        .take(count)
        .map(|entry| match entry {
            stateroot_core::delegation_status::DelegationEntry::Record(_, record) => {
                let ts = record.get("ts").and_then(Value::as_str).unwrap_or("");
                let short_ts: String = ts.chars().take(16).collect();
                let harness = record.get("harness").and_then(Value::as_str).unwrap_or("");
                let task = record.get("task").and_then(Value::as_str).unwrap_or("");
                let status = stateroot_core::delegation_status::interpret(record);
                (
                    short_ts,
                    format!("{harness} · {}", status.as_str()),
                    truncate(task, 120),
                )
            }
            stateroot_core::delegation_status::DelegationEntry::Degraded { path, reason } => {
                let file = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                (
                    "undated".to_string(),
                    "record · degraded".to_string(),
                    truncate(&format!("{file} ({reason}, bytes preserved)"), 120),
                )
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use stateroot_core::skill_federation::build_launch_argv_from_spec;

    #[test]
    fn fork_admission_rejects_a_reused_locator_and_terminal_capture_excludes_park() {
        let caller = tempfile::tempdir().unwrap();
        local_store::init_skeleton(
            caller.path(),
            "admission-fixture",
            "Admission fixture",
            "default",
        )
        .unwrap();
        std::fs::write(caller.path().join("work.txt"), "retained source").unwrap();
        let (base, _) =
            stateroot_core::roots::create_root(caller.path(), "test", "admission base", None)
                .unwrap();
        let parent = tempfile::tempdir().unwrap();
        let checkout = parent.path().join("checkout");
        stateroot_core::roots::fork_root(caller.path(), &base.id, Some("admission-a"), "test")
            .unwrap();
        stateroot_core::roots::fork_materialize(caller.path(), "admission-a", &checkout, None)
            .unwrap();
        let intent = ForkAdmission::capture(&checkout, true).unwrap().unwrap();
        let dir = delegations_dir(caller.path());
        std::fs::create_dir_all(&dir).unwrap();
        let record = json!({"schema_version":"stateroot.delegation.v2","id":"terminal-admission","ts":now_rfc3339(),"harness":"codex","task":"fixture","command":"codex","attempt":1,"pid":std::process::id(),"process_namespace":stateroot_core::delegation_status::process_namespace(),"outcome":"completed","fork_id":"admission-a","fork_binding":intent.context,"worktree":checkout,"events":[]});
        validate_request_fork_binding(&record, Some(&intent)).unwrap();
        {
            let key = key_lock(&dir, "terminal-admission").unwrap();
            let _fork = intent.acquire(&checkout).unwrap();
            write_record(&dir, &record).unwrap();
            let owner = caller.path().to_owned();
            let location = checkout.clone();
            TEST_AFTER_OUTCOME_SNAPSHOT.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move |_| {
                    assert!(
                        stateroot_core::roots::park_fork(&owner, "admission-a").is_err(),
                        "terminal outcome alone cannot allow park during late capture"
                    );
                    assert!(location.is_dir());
                }))
            });
            capture_outcome_root_with_guard(
                &checkout,
                caller.path(),
                "terminal-admission",
                "codex",
                1,
                Some(&key),
            );
            assert!(
                load_record(caller.path(), "terminal-admission").unwrap().1["outcome_root"]
                    .is_string()
            );
        }
        stateroot_core::roots::park_fork(caller.path(), "admission-a").unwrap();
        assert!(!checkout.exists());
        stateroot_core::roots::fork_root(caller.path(), &base.id, Some("admission-b"), "test")
            .unwrap();
        stateroot_core::roots::fork_materialize(caller.path(), "admission-b", &checkout, None)
            .unwrap();
        assert!(
            intent.acquire(&checkout).is_err(),
            "an old task cannot follow a locator into another fork"
        );
        let replacement = ForkAdmission::capture(&checkout, true).unwrap().unwrap();
        assert!(
            validate_request_fork_binding(&record, Some(&replacement)).is_err(),
            "a same-key retry cannot reinterpret the old task in a replacement fork"
        );
        assert_eq!(
            local_store::fork_context(&checkout).unwrap().fork,
            "admission-b"
        );
    }

    #[test]
    fn outcome_capture_never_overwrites_a_replaced_attempt_or_worker() {
        for replacement in [
            json!({"attempt": 2, "pid": 202, "outcome": "failed"}),
            json!({"attempt": 1, "pid": 202, "outcome": "failed"}),
            json!({"attempt": 1, "pid": 101, "process_namespace": "another-host", "outcome": "failed"}),
        ] {
            let project = tempfile::tempdir().unwrap();
            let dir = delegations_dir(project.path());
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(project.path().join("work.txt"), "captured work").unwrap();
            let record = json!({"id":"capture-race","attempt":1,"pid":101,"process_namespace":"fixture-host","fingerprint":{"task":"fixture"},"ts":"first","log":"old.log","harness":"codex","command":"codex","outcome":"failed","events":[]});
            write_record(&dir, &record).unwrap();
            let mut newer = record.clone();
            for (key, value) in replacement.as_object().unwrap() {
                newer[key] = value.clone();
            }
            append_event(&mut newer, "reserve", "newer record must survive");
            let expected = newer.clone();
            TEST_AFTER_OUTCOME_SNAPSHOT.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move |project| {
                    let dir = delegations_dir(project);
                    let _guard = key_lock(&dir, "capture-race").unwrap();
                    write_record(&dir, &newer).unwrap();
                }));
            });
            capture_outcome_root(project.path(), project.path(), "capture-race", "codex", 1);
            assert_eq!(
                load_record(project.path(), "capture-race").unwrap().1,
                expected
            );
            if expected["attempt"] == 2 {
                finalize(
                    project.path(),
                    "capture-race",
                    1,
                    "failed",
                    Some(1),
                    0,
                    "old completion\n",
                )
                .unwrap();
                assert_eq!(
                    load_record(project.path(), "capture-race").unwrap().1,
                    expected
                );
                assert!(
                    !project.path().join("old.log").exists(),
                    "superseded completion must not append to the old log"
                );
            }
            assert!(stateroot_core::roots::latest_root(project.path()).unwrap().is_some(), "captured work must remain in immutable lineage even when its old record was superseded");
        }
    }

    #[test]
    fn outcome_capture_appends_to_fresh_history_for_the_same_worker() {
        let project = tempfile::tempdir().unwrap();
        let dir = delegations_dir(project.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(project.path().join("work.txt"), "captured work").unwrap();
        let record = json!({"id":"capture-history","attempt":1,"pid":101,"process_namespace":"fixture-host","outcome":"failed","events":[]});
        write_record(&dir, &record).unwrap();
        TEST_AFTER_OUTCOME_SNAPSHOT.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |project| {
                let dir = delegations_dir(project);
                let _guard = key_lock(&dir, "capture-history").unwrap();
                let (_, mut fresh) = load_record(project, "capture-history").unwrap();
                append_event(&mut fresh, "observation", "arrived while capturing");
                fresh["retained_context"] = json!("preserve this");
                write_record(&dir, &fresh).unwrap();
            }));
        });
        capture_outcome_root(
            project.path(),
            project.path(),
            "capture-history",
            "codex",
            1,
        );
        let (_, captured) = load_record(project.path(), "capture-history").unwrap();
        assert_eq!(captured["outcome"], "failed");
        assert_eq!(captured["retained_context"], "preserve this");
        assert_eq!(captured["events"][0]["event"], "observation");
        assert_eq!(captured["events"][1]["event"], "capture");
        assert_eq!(
            captured["outcome_root"].as_str(),
            stateroot_core::roots::latest_root(project.path())
                .unwrap()
                .as_deref()
        );
        capture_outcome_root(
            &project.path().join("work.txt"),
            project.path(),
            "capture-history",
            "codex",
            1,
        );
        let (_, failed_capture) = load_record(project.path(), "capture-history").unwrap();
        assert_eq!(failed_capture["outcome"], "failed");
        assert_eq!(failed_capture["outcome_root"], captured["outcome_root"]);
        assert_eq!(
            failed_capture["events"].as_array().unwrap().last().unwrap()["event"],
            "capture-error"
        );
    }

    #[test]
    fn outcome_capture_reuses_cancel_guard_and_does_not_save_when_unlocked_capture_cannot_lock() {
        let project = tempfile::tempdir().unwrap();
        let dir = delegations_dir(project.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(project.path().join("work.txt"), "cancelled work").unwrap();
        let record = json!({"id":"capture-locked","attempt":1,"pid":101,"process_namespace":"fixture-host","outcome":"cancelling","events":[]});
        write_record(&dir, &record).unwrap();
        let guard = key_lock(&dir, "capture-locked").unwrap();
        assert!(finalize(
            project.path(),
            "capture-locked",
            1,
            "failed",
            Some(1),
            0,
            "must not append\n"
        )
        .is_err());
        assert_eq!(
            load_record(project.path(), "capture-locked").unwrap().1,
            record
        );
        capture_outcome_root(project.path(), project.path(), "capture-locked", "codex", 1);
        assert_eq!(
            load_record(project.path(), "capture-locked").unwrap().1,
            record,
            "lock failure must never save the stale record"
        );
        capture_outcome_root_with_guard(
            project.path(),
            project.path(),
            "capture-locked",
            "codex",
            1,
            Some(&guard),
        );
        let (_, captured) = load_record(project.path(), "capture-locked").unwrap();
        assert_eq!(captured["outcome"], "cancelling");
        assert!(captured["outcome_root"].is_string());
    }

    /// Terminal outcome capture is an explicit semantic milestone: the
    /// product work was already snapshotted, then ONLY StateRoot working
    /// intelligence moves (plan closed, return handoff authored) before the
    /// worker's outcome lands. The reported outcome root must seal that
    /// final store state — reusing the pre-intelligence code root strands
    /// the closed-plan/handoff history outside the fork lineage (real corpus
    /// merge lost 124 inbox notes + 1 log entry to exactly this).
    #[test]
    fn outcome_capture_seals_store_only_terminal_intelligence() {
        let project = tempfile::tempdir().unwrap();
        let dir = delegations_dir(project.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(project.path().join("work.txt"), "captured work").unwrap();
        let record = json!({"id":"capture-store-only","attempt":1,"pid":101,"process_namespace":"fixture-host","fingerprint":{"task":"fixture"},"ts":"first","log":"old.log","harness":"codex","command":"codex","outcome":"completed","events":[]});
        write_record(&dir, &record).unwrap();
        let (code_root, _) = stateroot_core::roots::create_root(
            project.path(),
            "codex",
            "test: product work already immutable",
            None,
        )
        .unwrap();
        // After the code root, only working intelligence changes.
        std::fs::create_dir_all(project.path().join(".stateroot/handoffs")).unwrap();
        std::fs::write(
            project.path().join(".stateroot/handoffs/7-return.md"),
            "final worker intelligence: plan closed, handoff authored",
        )
        .unwrap();
        capture_outcome_root(
            project.path(),
            project.path(),
            "capture-store-only",
            "codex",
            1,
        );
        let (_, captured) = load_record(project.path(), "capture-store-only").unwrap();
        let outcome_root = captured["outcome_root"]
            .as_str()
            .expect("outcome root recorded");
        assert_ne!(
            outcome_root, code_root.id,
            "terminal capture must not reuse a code root that predates final store intelligence"
        );
        let sealed = stateroot_core::roots::get_root(project.path(), outcome_root).unwrap();
        assert_eq!(
            sealed.parents,
            vec![code_root.id.clone()],
            "the closure root descends from the code root"
        );
        let repo = git2::Repository::open(project.path()).unwrap();
        let tree = repo
            .find_commit(git2::Oid::from_str(outcome_root).unwrap())
            .unwrap()
            .tree()
            .unwrap();
        let blob = repo
            .find_blob(
                tree.get_path(Path::new(".stateroot/handoffs/7-return.md"))
                    .expect("final intelligence sealed into the outcome root")
                    .id(),
            )
            .unwrap();
        assert_eq!(
            std::str::from_utf8(blob.content()).unwrap(),
            "final worker intelligence: plan closed, handoff authored"
        );
        // Truthful scope: no eligible product file moved between the code
        // root and the closure root — the delta is exactly the store state.
        let diff = stateroot_core::roots::diff_roots(
            project.path(),
            &code_root.id,
            outcome_root,
            false,
            10,
            10,
        )
        .unwrap();
        assert_eq!(diff["files"], json!([]), "no product file moves");
        assert!(
            diff["state"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["path"] == ".stateroot/handoffs/7-return.md"),
            "store-only delta is the sealed intelligence: {diff}"
        );
    }

    /// Fork-bound form: the worker runs in a fork worktree while the caller
    /// owns the record store. The outcome root must seal the fork's final
    /// store-only intelligence and be readable from the caller's record.
    #[test]
    fn outcome_capture_seals_store_only_intelligence_for_a_fork_worktree() {
        let caller = tempfile::tempdir().unwrap();
        let fork = tempfile::tempdir().unwrap();
        let dir = delegations_dir(caller.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(fork.path().join("work.txt"), "fork work").unwrap();
        let record = json!({"id":"capture-fork-store-only","attempt":1,"pid":101,"process_namespace":"fixture-host","fingerprint":{"task":"fixture"},"ts":"first","log":"fork.log","harness":"codex","command":"codex","outcome":"completed","worktree":fork.path().to_string_lossy(),"events":[]});
        write_record(&dir, &record).unwrap();
        let (code_root, _) = stateroot_core::roots::create_root(
            fork.path(),
            "codex",
            "test: fork product work already immutable",
            None,
        )
        .unwrap();
        std::fs::create_dir_all(fork.path().join(".stateroot/plans")).unwrap();
        std::fs::write(
            fork.path().join(".stateroot/plans/plan_done.md"),
            "status: done at terminal capture",
        )
        .unwrap();
        capture_outcome_root(
            fork.path(),
            caller.path(),
            "capture-fork-store-only",
            "codex",
            1,
        );
        let (_, captured) = load_record(caller.path(), "capture-fork-store-only").unwrap();
        let outcome_root = captured["outcome_root"]
            .as_str()
            .expect("outcome root recorded in the caller store");
        assert_ne!(
            outcome_root, code_root.id,
            "fork terminal capture must seal the fork's final store intelligence"
        );
        let repo = git2::Repository::open(fork.path()).unwrap();
        let tree = repo
            .find_commit(git2::Oid::from_str(outcome_root).unwrap())
            .unwrap()
            .tree()
            .unwrap();
        let blob = repo
            .find_blob(
                tree.get_path(Path::new(".stateroot/plans/plan_done.md"))
                    .expect("fork final intelligence sealed into the outcome root")
                    .id(),
            )
            .unwrap();
        assert_eq!(
            std::str::from_utf8(blob.content()).unwrap(),
            "status: done at terminal capture"
        );
        let product = stateroot_core::roots::current_product_tree(fork.path()).unwrap();
        let code_product = {
            let code_tree = repo
                .find_commit(git2::Oid::from_str(&code_root.id).unwrap())
                .unwrap()
                .tree()
                .unwrap();
            let mut builder = repo.treebuilder(Some(&code_tree)).unwrap();
            builder.remove(".stateroot").unwrap();
            builder.write().unwrap().to_string()
        };
        assert_eq!(
            product, code_product,
            "eligible product source is unchanged between code root and closure root"
        );
    }

    #[test]
    fn delegation_depth_counts_only_agents() {
        let mut d = Depth {
            current: 0,
            limit: DEFAULT_MAX_DEPTH,
        };
        for n in 1..=DEFAULT_MAX_DEPTH {
            d = d.child().unwrap();
            assert_eq!(d.current, n);
            assert_eq!(d.remaining(), DEFAULT_MAX_DEPTH - n);
        }
        assert!(d.child().is_err());
    }

    #[test]
    fn append_event_caps_count_and_bytes_with_a_dropped_counter() {
        let mut record = json!({"id": "r1"});
        for i in 0..70 {
            append_event(&mut record, "tick", &format!("event {i}"));
        }
        let events = record["events"].as_array().expect("events");
        assert_eq!(events.len(), 64, "count-capped");
        assert_eq!(record["dropped_events"], json!(6));
        assert_eq!(events[0]["event"], "tick");
        // Monotonic seq continues across the drop boundary.
        assert_eq!(events[0]["seq"], json!(7));
        // Byte cap: a huge detail drops ALL older history but never the
        // newest entry, even when that entry alone exceeds the budget.
        let big = "x".repeat(40 * 1024);
        append_event(&mut record, "big", &big);
        let events = record["events"].as_array().expect("events");
        assert_eq!(events.len(), 1, "older history must be dropped");
        assert_eq!(events.last().expect("last")["event"], "big");
    }

    #[test]
    fn tail_bounds_by_chars_from_the_end() {
        assert_eq!(tail("hello", 10), "hello");
        let big: String = "x".repeat(20 * 1024);
        assert_eq!(tail(&big, 8000).chars().count(), 8000);
        // Multibyte content must split on char boundaries, never mid-char.
        assert_eq!(tail("héllo wörld", 4), "örld");
    }

    #[test]
    fn delegate_prompt_renders_through_the_registry_spec() {
        let registry = load_registry().expect("registry");
        let claude = registry
            .harnesses
            .iter()
            .find(|e| e.id == "claude")
            .expect("claude entry");
        let prompt = format!("{SUBAGENT_CONTRACT}\n\ndo it");
        assert_eq!(
            build_launch_argv_from_spec(&claude.delegation, Some(&prompt), &[], false),
            Some(vec![
                "claude".into(),
                "--print".into(),
                "--permission-mode".into(),
                "bypassPermissions".into(),
                prompt,
            ])
        );
    }

    /// Consumer composition: the CLI's digest surface renders the shared
    /// status decision, degraded records stay visible, and reads never
    /// rewrite worker evidence. (The status cases themselves live in the
    /// core contract matrix — this pins the CLI to it.)
    #[test]
    fn recent_delegations_render_shared_status_and_preserve_all_records() {
        let dir = tempfile::tempdir().expect("dir");
        let project = dir.path().join("proj");
        let delegations = project.join(".stateroot/delegations");
        std::fs::create_dir_all(&delegations).expect("mkdir");
        // Owned, running, live pid → running.
        write_record(
            &delegations,
            &json!({
                "schema_version": "stateroot.delegation.v2",
                "id": "d-live", "ts": "2026-10-22T00:00:02Z", "harness": "codex", "task": "live work",
                "status": "running", "pid": std::process::id(),
                "process_namespace": stateroot_core::delegation_status::process_namespace(),
                "log": ".stateroot/delegations/d-live.log",
            }),
        )
        .expect("write");
        // Foreign namespace with a dead-pid coincidence → unknown, never lost.
        write_record(
            &delegations,
            &json!({
                "schema_version": "stateroot.delegation.v2",
                "id": "d-foreign", "ts": "2026-10-22T00:00:01Z", "harness": "kimi", "task": "foreign work",
                "status": "running", "pid": 4_000_000u32,
                "process_namespace": "another-host",
                "log": ".stateroot/delegations/d-foreign.log",
            }),
        )
        .expect("write");
        // Malformed bytes → degraded observation, bytes preserved.
        std::fs::write(delegations.join("broken.json"), b"{not json".as_slice()).expect("broken");

        let rows = recent_delegations(&project, 5);
        let rendered: Vec<String> = rows
            .iter()
            .map(|(ts, who, task)| format!("{ts}|{who}|{task}"))
            .collect();
        assert!(
            rendered.iter().any(|row| row.contains("codex · running")),
            "{rendered:?}"
        );
        assert!(
            rendered.iter().any(|row| row.contains("kimi · unknown")),
            "{rendered:?}"
        );
        assert!(
            rendered
                .iter()
                .any(|row| row.contains("degraded") && row.contains("broken.json")),
            "{rendered:?}"
        );
        assert_eq!(
            std::fs::read(delegations.join("broken.json")).expect("bytes"),
            b"{not json".as_slice()
        );
        let (_, retained) = load_record(&project, "d-foreign").expect("record");
        assert_eq!(retained["status"], "running");
        assert!(
            retained.get("outcome").is_none(),
            "status reads never reap a record"
        );
    }

    /// The delegation log's fds must be O_APPEND end-to-end: a late worker
    /// write (auto-update WARN at process exit) must never overwrite the
    /// sections finalize() appended. Pre-fix this exact interleave ate the
    /// outcome line and the head of the child stdout under load.
    #[cfg(unix)]
    #[test]
    fn delegation_log_fds_are_append_only_so_late_writes_cannot_overwrite() {
        use std::io::Write as _;
        let dir = tempfile::tempdir().expect("dir");
        let log = dir.path().join("d.log");
        let (mut out, mut err) = crate::commands::detached::open_log_append(&log).expect("open");
        writeln!(out, "delegation header").expect("header");
        // finalize() appends via its own fd.
        let mut fin = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .expect("finalize open");
        fin.write_all(b"\noutcome: completed\n\n--- stdout ---\ncopilot argv: --allow-all-tools --prompt=the contract\nconclusion\n\n--- stderr ---\n")
            .expect("append");
        // The worker's late write via the ORIGINAL (shared-offset) fds.
        writeln!(err, "WARN late write").expect("late");
        drop((out, err, fin));
        let text = std::fs::read_to_string(&log).expect("read");
        let header_at = text.find("delegation header").unwrap_or(usize::MAX);
        let outcome_at = text.find("outcome: completed").unwrap_or(usize::MAX);
        let argv_at = text.find("copilot argv").unwrap_or(usize::MAX);
        let warn_at = text.find("WARN late write").unwrap_or(usize::MAX);
        assert!(
            header_at < outcome_at && outcome_at < argv_at && argv_at < warn_at,
            "ordering destroyed: {text}"
        );
    }
}

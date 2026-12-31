//! `stateroot plan` — central plan artifacts + lifecycle.
//!
//! A strong model in one harness authors a plan; the store keeps it with
//! provenance; approval/activation moves it through the lifecycle; another
//! harness's digest points at the file with an executor directive. No
//! runtime enforcement in v1 — strings above the runtime.

use serde_json::json;
use stateroot_core::local_store::{self, now_rfc3339};
use stateroot_core::plans::{self, PlanStatus};

use super::{note, Ctx};

/// Resolve the harness id for lineage: `--from`, else the active local
/// marker, else `cli`.
fn harness(ctx: &Ctx, from: Option<&str>) -> String {
    from.map(str::to_string)
        .or_else(|| super::active_harness::read(&ctx.cwd).ok().flatten())
        .unwrap_or_else(|| "cli".to_string())
}

/// Episodic lineage note for one plan lifecycle event.
fn episodic(ctx: &Ctx, note_text: &str) -> anyhow::Result<()> {
    let record = json!({
        "ts": now_rfc3339(),
        "harness": "cli",
        "note": note_text,
        "files": [],
    });
    local_store::append_episodic(&ctx.cwd, &record)?;
    Ok(())
}

pub fn graph(ctx: &Ctx, ready_only: bool, json_output: bool) -> anyhow::Result<()> {
    ctx.require_project()?;
    let graph = plans::graph(&ctx.cwd);
    if json_output {
        // Both endpoints return the same projection: consumers never reconstruct
        // blockers or assignment semantics from a lossy ready-only list.
        println!("{}", serde_json::to_string_pretty(&graph)?);
        return Ok(());
    }
    for node in &graph.nodes {
        if ready_only && node.readiness != "ready" {
            continue;
        }
        println!(
            "{} · {} · {} · worker {}{}",
            node.id,
            node.title,
            node.readiness,
            node.worker_state,
            node.target_fork
                .as_ref()
                .map(|f| format!(" · fork {f}"))
                .unwrap_or_default()
        );
        for blocker in &node.blockers {
            println!("  {}: {}", blocker.code, blocker.detail);
        }
    }
    if ready_only && graph.ready.is_empty() {
        println!("no plans ready; `stateroot plan graph` explains blockers");
    }
    for overlap in &graph.ownership_overlaps {
        println!(
            "ownership overlap: {} · {}",
            overlap.plans.join(", "),
            overlap.paths.join(", ")
        );
    }
    Ok(())
}

pub fn declare(ctx: &Ctx, id: &str, revision: &str, from: Option<&str>) -> anyhow::Result<()> {
    use std::io::Read;
    ctx.require_project()?;
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let declaration: plans::ExecutionDeclaration = serde_json::from_str(&input)?;
    let actor = harness(ctx, from);
    let meta = plans::declare_execution(&ctx.cwd, id, revision, declaration, &actor)
        .map_err(anyhow::Error::msg)?;
    episodic(
        ctx,
        &format!("plan {} execution declaration revised by {actor}", meta.id),
    )?;
    super::reconcile_quiet(ctx);
    println!("{}", serde_json::to_string(&meta)?);
    Ok(())
}

pub fn accept_source(
    ctx: &Ctx,
    id: &str,
    prerequisite: &str,
    revision: &str,
    evidence: &str,
    from: Option<&str>,
) -> anyhow::Result<()> {
    ctx.require_project()?;
    let actor = harness(ctx, from);
    let meta = plans::accept_source(&ctx.cwd, id, prerequisite, revision, &actor, evidence)
        .map_err(anyhow::Error::msg)?;
    episodic(
        ctx,
        &format!("plan {id} source compatibility accepted by {actor}: {prerequisite}"),
    )?;
    super::reconcile_quiet(ctx);
    println!("{}", serde_json::to_string(&meta)?);
    Ok(())
}

/// Title fallback: the body's first markdown heading, then the file stem.
fn derive_title(body: &str, file: Option<&str>) -> Option<String> {
    for line in body.lines() {
        let heading = line.trim().strip_prefix("# ").map(str::trim);
        if let Some(heading) = heading {
            if !heading.is_empty() {
                return Some(heading.to_string());
            }
        }
    }
    file.and_then(|f| {
        std::path::Path::new(f)
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_string)
    })
}

/// Run `stateroot plan record`.
pub fn record(
    ctx: &Ctx,
    file: Option<&str>,
    stdin: bool,
    title: Option<&str>,
    from: Option<&str>,
) -> anyhow::Result<()> {
    ctx.require_project()?;
    let (body, source_path) = if stdin {
        let mut body = String::new();
        use std::io::Read as _;
        std::io::stdin().read_to_string(&mut body)?;
        (body, None)
    } else {
        let Some(file) = file else {
            anyhow::bail!("pass --file <path> or --stdin");
        };
        let body = std::fs::read_to_string(file)
            .map_err(|e| anyhow::anyhow!("read plan file {file}: {e}"))?;
        (body, Some(file.to_string()))
    };
    let title = title
        .map(str::to_string)
        .or_else(|| derive_title(&body, source_path.as_deref()))
        .unwrap_or_default();
    let author = harness(ctx, from);
    let meta = plans::record(&ctx.cwd, &title, &author, source_path.as_deref(), &body)
        .map_err(|e| anyhow::anyhow!(e))?;
    println!(
        "recorded plan {} (draft) — .stateroot/plans/{}.md",
        meta.id, meta.id
    );
    episodic(
        ctx,
        &format!("plan {} recorded: {} ({author})", meta.id, meta.title),
    )?;
    Ok(())
}

/// Run `stateroot plan list`.
pub fn list(ctx: &Ctx) -> anyhow::Result<()> {
    ctx.require_project()?;
    let mut all = plans::list(&ctx.cwd);
    let compatibility = plans::compatibility_report(&ctx.cwd);
    if compatibility["unsupported"].as_u64().unwrap_or(0) > 0
        || compatibility["unreadable"].as_u64().unwrap_or(0) > 0
        || compatibility["incomplete"] == true
    {
        note!("plan compatibility: {compatibility} — unsupported records remain on disk; use a compatible reader before changing them");
    }
    if all.is_empty() {
        if compatibility["unsupported"].as_u64().unwrap_or(0) > 0
            || compatibility["unreadable"].as_u64().unwrap_or(0) > 0
        {
            println!("no supported plans available; incompatible records remain on disk");
        } else {
            println!("no plans recorded — `stateroot plan record --file <path>`");
        }
        return Ok(());
    }
    // The active plan stays pinned to the top even when it is not the
    // newest — "what am I executing?" outranks "what is latest?".
    if let Some((active_meta, _)) = plans::active(&ctx.cwd) {
        if let Some(position) = all.iter().position(|m| m.id == active_meta.id) {
            let meta = all.remove(position);
            all.insert(0, meta);
        }
    }
    for meta in &all {
        let todos = stateroot_core::todo_federation::plan_todo_progress(&ctx.cwd, &meta.id)
            .map(|(done, total)| format!(" · todos {done}/{total}"))
            .unwrap_or_default();
        println!(
            "{} · {} · {} · {} · {}{todos}",
            meta.id,
            meta.title,
            meta.status,
            meta.created_by_harness,
            meta.updated_at.get(..10).unwrap_or(&meta.updated_at)
        );
    }
    Ok(())
}

/// Run `stateroot plan show <id>` — the verbatim markdown to stdout.
pub fn show(ctx: &Ctx, id: &str) -> anyhow::Result<()> {
    ctx.require_project()?;
    let Some((meta, path)) = plans::load(&ctx.cwd, id) else {
        anyhow::bail!("unknown plan `{id}` — run `stateroot plan list`");
    };
    let body = std::fs::read_to_string(&path)
        .map_err(|e| anyhow::anyhow!("read {}: {e}", path.display()))?;
    print!("{body}");
    if !body.ends_with('\n') {
        println!();
    }
    if plans::drifted_since_approval(&ctx.cwd, &meta) {
        note!(
            "warning: plan body changed since approval — review, then re-approve or restore the approved body"
        );
    }
    note!(
        "({} · {} · by {}{})",
        meta.id,
        meta.status,
        meta.created_by_harness,
        stateroot_core::todo_federation::plan_todo_progress(&ctx.cwd, &meta.id)
            .map(|(done, total)| format!(" · todos {done}/{total}"))
            .unwrap_or_default()
    );
    Ok(())
}

/// One lifecycle transition (approve/activate/done/abandon) + lineage.
fn transition(ctx: &Ctx, id: &str, to: PlanStatus) -> anyhow::Result<()> {
    ctx.require_project()?;
    let (meta, demoted) = plans::transition(&ctx.cwd, id, to).map_err(|e| anyhow::anyhow!(e))?;
    let status = to.as_str();
    if let Some(demoted) = demoted {
        println!(
            "plan {} → {status} ({demoted} demoted to approved)",
            meta.id
        );
    } else {
        println!("plan {} → {status}", meta.id);
    }
    let actor = harness(ctx, None);
    episodic(ctx, &format!("plan {} {status} by {actor}", meta.id))?;
    super::reconcile_quiet(ctx);
    Ok(())
}

/// Run `stateroot plan approve <id>`.
pub fn approve(ctx: &Ctx, id: &str) -> anyhow::Result<()> {
    transition(ctx, id, PlanStatus::Approved)
}

/// Run `stateroot plan activate <id>`.
pub fn activate(ctx: &Ctx, id: &str) -> anyhow::Result<()> {
    transition(ctx, id, PlanStatus::Active)
}

/// Run `stateroot plan done <id> --evidence "…"` — the evidence-bearing
/// completion transaction: completion snapshot first, then receipt +
/// lifecycle transition in one command; any failure leaves the plan active.
pub fn done(ctx: &Ctx, id: &str, evidence: &str, from: Option<&str>) -> anyhow::Result<()> {
    done_with_verification(ctx, id, evidence, from, &[])
}

pub fn done_with_verification(
    ctx: &Ctx,
    id: &str,
    evidence: &str,
    from: Option<&str>,
    verification: &[String],
) -> anyhow::Result<()> {
    ctx.require_project()?;
    let actor = harness(ctx, from);
    // Reject unsupported/mismatched supplied evidence before creating a root.
    let (meta, _) = plans::load(&ctx.cwd, id)
        .ok_or_else(|| anyhow::anyhow!("unknown or unsupported plan `{id}`"))?;
    if !meta.status().can_transition_to(PlanStatus::Done) {
        anyhow::bail!("plan {} is {} — cannot move to done", meta.id, meta.status);
    }
    if evidence.trim().is_empty() {
        anyhow::bail!("completion evidence is empty");
    }
    for record in verification {
        stateroot_core::verification::validate(&ctx.cwd, &meta.id, record)
            .map_err(anyhow::Error::msg)?;
    }
    // 1. Completion snapshot: capture the state of the work being closed.
    //    Failure here (or an unreadable plan body later) aborts before any
    //    lifecycle mutation.
    let snap = stateroot_core::roots::snap_if_changed_explicit(
        &ctx.cwd,
        &actor,
        "plan completion snapshot",
        None,
    );
    let completion_root = match snap {
        Ok(stateroot_core::roots::SnapOutcome::Unchanged { root }) => Some(root),
        Ok(stateroot_core::roots::SnapOutcome::Created(manifest, _)) => {
            (!manifest.id.is_empty()).then_some(manifest.id)
        }
        Err(err) => {
            note!("completion snapshot failed ({err}) — aborting; plan stays unchanged");
            return Err(anyhow::anyhow!("completion snapshot failed: {err}"));
        }
    };
    // 2. Receipt + transition.
    let meta = plans::complete_with_verification(
        &ctx.cwd,
        id,
        evidence,
        &actor,
        completion_root,
        verification,
    )
    .map_err(|e| anyhow::anyhow!(e))?;
    println!("plan {} → done", meta.id);
    if let Some(receipt) = &meta.completion_receipt {
        println!(
            "  receipt: {} by {} · body {}",
            receipt.completed_at,
            receipt.completed_by,
            &receipt.body_digest[..12.min(receipt.body_digest.len())]
        );
        if let Some(root) = &receipt.completion_root {
            println!("  root:    {}", &root[..12.min(root.len())]);
        }
    }
    // 3. The plan-closure obligation resolves with the same evidence.
    stateroot_core::obligations::resolve_plan_closure(&ctx.cwd, &meta.id, evidence, &actor);
    episodic(ctx, &format!("plan {} done by {actor}", meta.id))?;
    super::reconcile_quiet(ctx);
    Ok(())
}

pub fn verify(ctx: &Ctx, id: &str, command: &[String], from: Option<&str>) -> anyhow::Result<i32> {
    use stateroot_core::{build_storage, local_store, roots, verification};
    ctx.require_project()?;
    let owner = roots::retained_storage_owner(&ctx.cwd)?;
    let admission = if let Some(fork) = local_store::fork_context(&ctx.cwd) {
        let guard = roots::fork_operation_guard(&owner, &fork.fork)?;
        roots::validate_fork_execution(&owner, &fork.fork, &ctx.cwd)?;
        Some(guard)
    } else {
        None
    };
    let (observation_id, _command_lease) =
        verification::reserve_command(&ctx.cwd, id, command).map_err(anyhow::Error::msg)?;
    // Verification is a general entrypoint: preserve Windows breakaway
    // behavior just like delegation. The command lease is independent of
    // whether output storage can be qualified as managed on this runtime.
    let execution = build_storage::prepare_delegate_execution(&owner, &ctx.cwd, &observation_id);
    let environment = execution.environment();
    drop(admission);
    let record =
        verification::start_reserved(&ctx.cwd, id, &harness(ctx, from), command, &observation_id)
            .map_err(anyhow::Error::msg)?;
    let logs = verification::output_directory(&ctx.cwd).map_err(anyhow::Error::msg)?;
    std::fs::create_dir_all(&logs)?;
    let stdout = logs.join(format!("{}.stdout", record.id));
    let stderr = logs.join(format!("{}.stderr", record.id));
    let open = |path: &std::path::Path| {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
    };
    let result = std::process::Command::new(&command[0])
        .args(&command[1..])
        .envs(environment)
        .current_dir(&ctx.cwd)
        .stdin(std::process::Stdio::inherit())
        .stdout(open(&stdout)?)
        .stderr(open(&stderr)?)
        .status();
    let (code, error) = match result {
        Ok(status) => (status.code(), None),
        Err(error) => (None, Some(error.to_string())),
    };
    let digests = [&stdout, &stderr]
        .into_iter()
        .map(|path| verification::output_digest(path))
        .collect::<Result<Vec<_>, _>>()
        .map_err(anyhow::Error::msg)?;
    let record =
        verification::finish(&ctx.cwd, record, code, error, digests).map_err(anyhow::Error::msg)?;
    let _storage_disposition = execution.finish();
    println!("verification {}: {}", record.id, record.status);
    println!("local command output: {}", logs.display());
    println!("Eligible project bytes and plan body only; environment reproduction and semantic acceptance are not established.");
    Ok(
        if record.status == "observed exit zero; semantic acceptance not established" {
            0
        } else {
            code.filter(|code| *code != 0).unwrap_or(1)
        },
    )
}

/// Run `stateroot plan abandon <id>`.
pub fn abandon(ctx: &Ctx, id: &str) -> anyhow::Result<()> {
    transition(ctx, id, PlanStatus::Abandoned)
}

/// Run `stateroot plan sync` — pull harness-native plans (Cursor, Claude,
/// Kimi, CodeBuddy, Command Code) into the store as drafts. The explicit
/// pass; session boundaries also run it per harness on an interval.
pub fn sync(ctx: &Ctx) -> anyhow::Result<()> {
    ctx.require_project()?;
    let home = stateroot_core::harness_install::home_dir().map_err(|e| anyhow::anyhow!(e))?;
    let mut any = false;
    for harness in [
        "cursor",
        "claude-code",
        "kimi-code",
        "codebuddy",
        "commandcode",
    ] {
        let report = stateroot_core::plan_federation::sync_from(&home, &ctx.cwd, harness);
        for line in &report.ingested {
            any = true;
            println!("ingested {line}");
        }
        for line in &report.updated {
            any = true;
            println!("updated {line}");
        }
        for line in &report.closure_obligations {
            any = true;
            println!("closure-obligation {line}");
        }
        for line in &report.notes {
            super::note!("plan sync: {line}");
        }
    }
    if !any {
        println!("no new harness-native plans");
    }
    Ok(())
}

/// Advance only bindings already authorized by the native coordinator. This
/// observes and launches detached workers; it never waits for model execution.
pub(crate) fn advance_authorized(ctx: &Ctx) -> Vec<serde_json::Value> {
    // A service sweep with no executable binding has nothing to admit.
    // Actual admission below still obtains the complete fresh graph.
    if !plans::list(&ctx.cwd).iter().any(|plan| {
        matches!(plan.status(), PlanStatus::Approved | PlanStatus::Active)
            && plan
                .execution
                .as_ref()
                .and_then(|execution| execution.declaration.assignment.as_ref())
                .is_some_and(|assignment| assignment.dispatch.is_some())
    }) {
        return Vec::new();
    }
    let graph = plans::graph(&ctx.cwd);
    let mut outcomes = Vec::new();
    for node in graph.nodes.iter().filter(|n| n.readiness == "ready") {
        let Some(assignment) = &node.assignment else {
            continue;
        };
        let Some(dispatch) = &assignment.dispatch else {
            continue;
        };
        let Some(key) = &node.dispatch_key else {
            continue;
        };
        // Ownership is visible to the coordinator. No independent schedule or
        // automatic conflict-resolution policy is invented here.
        let target = plans::execution_target(&ctx.cwd, node.target_fork.as_deref());
        let worktree = target
            .filter(|p| p != &ctx.cwd)
            .map(|p| p.to_string_lossy().into_owned());
        let args = crate::cli::DelegateArgs {
            max_depth: None,
            action: None,
            to: Some(assignment.harness.clone()),
            task: Some(dispatch.task.clone()),
            plan: None,
            skills: Vec::new(),
            ambient_skills: false,
            model: None,
            provider: None,
            reasoning: None,
            json: false,
            worktree,
            key: Some(key.clone()),
            parent: None,
            _worker: false,
            record_id: None,
            record_in: None,
            _quiet: true,
        };
        let result = super::delegate::spawn_ready(ctx, &args, node);
        outcomes.push(match result {
            Ok(_) => json!({"plan_id": node.id, "operation_key": key, "status": "observed_or_launched"}),
            Err(error) => json!({"plan_id": node.id, "operation_key": key, "status": "unavailable", "detail": error.to_string()}),
        });
    }
    outcomes
}

pub async fn advance(ctx: &Ctx) -> anyhow::Result<()> {
    ctx.require_project()?;
    super::peer::work::sweep(ctx, true).await;
    println!(
        "{}",
        serde_json::to_string_pretty(&advance_authorized(ctx))?
    );
    super::reconcile_quiet(ctx);
    Ok(())
}

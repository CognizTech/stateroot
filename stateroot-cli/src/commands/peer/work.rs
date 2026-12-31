//! Local cross-project work. Only the owner's private profile can issue a
//! grant. Mail carries pointers. No incoming text is parsed as an instruction
//! to create a grant, approve a plan, choose a worker or run a command.
use super::{Ctx, DeliveryMode, Mailbox, Message, Peer};
use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use stateroot_core::{config, local_store, plans, roots, safe_io, verification};
use std::{
    collections::BTreeMap,
    fs,
    io::IsTerminal,
    path::{Path, PathBuf},
};
use uuid::Uuid;

mod authority;
mod progress;
use authority::{confirm_owner, grant, pin, verify_caller};
use progress::finish;

#[derive(Debug, clap::Subcommand)]
pub enum Action {
    /// Review an exact scope from the destination. Only the owner may confirm.
    Grant {
        #[arg(long)]
        from_project: PathBuf,
        /// Exact requesting peer in the source project
        #[arg(long)]
        source: String,
        /// Exact approved destination plan IDs, one per --plan
        #[arg(long = "plan", required = true)]
        plans: Vec<String>,
        /// Owner's instructions and limits, carried through every step
        #[arg(long)]
        scope: String,
        #[arg(long,default_value_t=30,value_parser=clap::value_parser!(u32).range(1..))]
        stall_minutes: u32,
        /// Display the proposed binding without authorizing anything
        #[arg(long)]
        preview: bool,
    },
    /// Submit a previously authorized request from its exact source peer
    Request { id: String },
    /// Inspect the grant, delivery receipt, progress and blockers
    Status { id: String },
    /// Accept responsibility in the addressed session
    Accept { id: String },
    /// Claim the ready plan once. A replay returns the existing attempt
    Start { id: String, plan: String },
    /// Record the completed plan with its fresh successful command observation
    Finish {
        id: String,
        plan: String,
        #[arg(long)]
        verification: String,
        #[arg(long)]
        evidence: String,
    },
    /// Report a blocker to the original lead without discarding the attempt
    Block { id: String, reason: String },
    /// Continue the original attempt after an explicitly reported blocker clears
    Resume { id: String },
    /// Withdraw future authority without erasing already observed results
    Revoke { id: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Endpoint {
    project: String,
    checkout: PathBuf,
    owner: String,
    address: String,
    harness: String,
    session: String,
    registered_at: String,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Pin {
    revision: String,
    body: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Grant {
    source: Endpoint,
    target: Endpoint,
    scope: String,
    plans: BTreeMap<String, Pin>,
    stall_minutes: u32,
}

fn digest(value: &impl Serialize) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(value)?)))
}

#[derive(Debug, Serialize, Deserialize)]
struct Step {
    offered_at: DateTime<Utc>,
    started_at: Option<DateTime<Utc>>,
    // Persist before plan completion so a crash after the receipt is recoverable.
    finishing: Option<Proof>,
    completed: Option<Proof>,
    completion_revision: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Proof {
    root: String,
    verification: String,
    evidence: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Work {
    grant: Grant,
    authorized_at: DateTime<Utc>,
    requested_at: Option<DateTime<Utc>>,
    accepted_at: Option<DateTime<Utc>>,
    revoked_at: Option<DateTime<Utc>>,
    steps: BTreeMap<String, Step>,
    blocker: Option<String>,
    waiting: Option<String>,
    // Persist notice intent before publishing. A replay uses the same UUID.
    pending: BTreeMap<String, String>,
    sent: BTreeMap<String, String>,
}

fn directory(ctx: &Ctx) -> PathBuf {
    ctx.config_dir.join("peer-work-v1")
}

fn path(ctx: &Ctx, id: &str) -> Result<PathBuf> {
    ensure!(
        id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid work identity"
    );
    Ok(directory(ctx).join(format!("{id}.json")))
}

fn load(ctx: &Ctx, id: &str) -> Result<Work> {
    let job: Work = serde_json::from_slice(
        &fs::read(path(ctx, id)?).context("no local grant for this work ID")?,
    )?;
    ensure!(digest(&job.grant)? == id, "grant scope or identity changed");
    let actual = path(ctx, id)?.canonicalize()?;
    ensure!(
        actual.parent() == Some(directory(ctx).canonicalize()?.as_path())
            && !actual.starts_with(&job.grant.source.checkout)
            && !actual.starts_with(&job.grant.target.checkout),
        "work authority must be stored in the local profile outside both projects"
    );
    Ok(job)
}

fn store(ctx: &Ctx, id: &str, job: &Work) -> Result<()> {
    let path = path(ctx, id)?;
    // The service scans active IDs only. Publish the index entry first,
    // so a crash cannot strand a durable request outside its recovery pass.
    let index = directory(ctx).join("active").join(id);
    let active = !job.pending.is_empty()
        || (job.requested_at.is_some() && !job.terminal() && job.blocker.is_none());
    if active && !index.try_exists()? {
        safe_io::atomic_replace(&index, b"")?;
    }
    safe_io::atomic_replace_json(&path, &serde_json::to_value(job)?)?;
    if !active && index.try_exists()? {
        fs::remove_file(index)?;
    }
    Ok(())
}

type Wake = (Mailbox, Message);

// Write intent first. A crash between mailbox append and receipt persistence
// reuses the same request UUID. Wake recovery is the ordinary peer mechanism.
fn flush(ctx: &Ctx, id: &str, job: &mut Work) -> Result<Vec<Wake>> {
    let mut wakes = Vec::new();
    for (key, body) in job.pending.clone() {
        let grant = &job.grant;
        let to_target = key == "request" || key == "revoked/target" || key.starts_with("ready/");
        let to = if to_target {
            &grant.target
        } else {
            &grant.source
        };
        // A vanished destination must not prevent a local escalation in
        // the origin mailbox. Never substitute another source session.
        to.check(ctx)?;
        let to_mail = Mailbox::open(&to.checkout)?;
        let uuid = Uuid::parse_str(&digest(&(id, &key))?[..32])?;
        let msg = if key == "request" {
            grant.source.check(ctx)?;
            let from_mail = Mailbox::open(&grant.source.checkout)?;
            let sender = from_mail.own(&grant.source.address, Some(&grant.source.harness))?;
            to_mail.project_notice(
                &from_mail,
                &sender,
                &to.address,
                &body,
                uuid,
                DeliveryMode::Followup,
                Some(id),
            )?
        } else {
            to_mail.system_notice(&to.address, &body, uuid, Some(id))?
        };
        job.sent.insert(key.clone(), msg.thread.clone());
        job.pending.remove(&key);
        store(ctx, id, job)?;
        if to_mail.delivery(&msg)?.state == "queued" {
            wakes.push((to_mail, msg));
        }
    }
    Ok(wakes)
}

fn change(
    ctx: &Ctx,
    id: &str,
    caller: Option<(&Peer, &Action)>,
    now: DateTime<Utc>,
) -> Result<(Value, Vec<Wake>)> {
    let root = if let Some((
        peer,
        Action::Finish {
            plan,
            verification,
            evidence,
            ..
        },
    )) = caller
    {
        progress::prepare_finish(ctx, id, peer, plan, verification, evidence)?
    } else {
        None
    };
    publish(ctx, id, caller, now, root)
}

fn publish(
    ctx: &Ctx,
    id: &str,
    caller: Option<(&Peer, &Action)>,
    now: DateTime<Utc>,
    root: Option<String>,
) -> Result<(Value, Vec<Wake>)> {
    let file = path(ctx, id)?;
    let _guard = safe_io::ResourceLock::acquire(file.with_extension("lock"))?;
    let mut job = load(ctx, id)?;
    let before = serde_json::to_vec(&job)?;
    let mut claimed = false;
    if let Some((peer, action)) = caller {
        verify_caller(peer)?;
        let source = job.grant.source.caller(ctx, peer);
        let target = job.grant.target.caller(ctx, peer);
        ensure!(
            match action {
                Action::Request { .. } => source,
                Action::Status { .. } | Action::Revoke { .. } => source || target,
                _ => target,
            },
            "wrong project or session for this work grant"
        );
        if source {
            job.grant.source.check(ctx)?;
        } else {
            job.grant.target.check(ctx)?;
        }
        if let Action::Finish {
            plan,
            verification,
            evidence,
            ..
        } = action
        {
            if let Some(proof) = job.steps.get(plan).and_then(|step| step.completed.as_ref()) {
                ensure!(
                    proof.verification == *verification && proof.evidence == *evidence,
                    "completion retry differs from original"
                );
            }
        }
        if matches!(action, Action::Status { .. }) {
            let mut report = job.report(id)?;
            if !job.terminal() {
                if let Err(error) = job.validate(ctx) {
                    report["state"] = json!("blocked");
                    report["reason"] = json!(format!("{error:#}"));
                }
            }
            return Ok((report, vec![]));
        }
        if matches!(action, Action::Revoke { .. }) && !job.terminal() {
            job.revoked_at = Some(now);
            job.pending.clear();
            job.queue(
                "revoked",
                format!(
                    "Work {id} revoked. Stop at the next safe boundary and retain prior results."
                ),
            );
            job.queue(
                "revoked/target",
                format!("Work {id} revoked. Do not start or continue work under it."),
            );
        }
    }
    if !job.terminal() {
        if let Err(e) = job.validate(ctx) {
            job.blocked(id, format!("{e:#}"));
        } else if job.blocker.is_none() || matches!(caller, Some((_, Action::Resume { .. }))) {
            if matches!(caller, Some((_, Action::Resume { .. }))) {
                ensure!(job.accepted_at.is_some(), "work was never accepted");
                job.blocker = None;
            }
            if let Some((_, action)) = caller {
                match action {
                    Action::Request { .. } => {
                        if job.requested_at.is_none() {
                            job.pending.remove("authorized");
                            job.requested_at = Some(now);
                            job.queue("request",format!(
                                "Owner-scoped work request {id}. Inspect stateroot peer work status {id} --as {0} --json. If the verified grant matches, run stateroot peer work accept {id} --as {0}. Acknowledgement alone does not accept work. Report a blocker with peer work block.",
                                job.grant.target.address));
                        }
                    }
                    Action::Accept { .. } => {
                        ensure!(
                            job.requested_at.is_some(),
                            "the source has not submitted this request"
                        );
                        let thread = job
                            .sent
                            .get("request")
                            .context("request delivery is pending")?;
                        let mail = Mailbox::open(&ctx.cwd)?;
                        let message = mail.thread(thread)?.question.message;
                        ensure!(
                            message.one_way
                                && message.work_id.as_deref() == Some(id)
                                && message.to == job.grant.target.address
                                && message
                                    .from_project
                                    .is_some_and(|s| s.id == job.grant.source.project
                                        && s.sender.address == job.grant.source.address),
                            "request delivery identity changed"
                        );
                        if job.accepted_at.is_none() {
                            mail.acknowledge(&mail.own(&job.grant.target.address, None)?, thread)?;
                            job.accepted_at = Some(now);
                            job.queue(
                                "accepted",
                                format!(
                                    "Work {id} accepted by {}. Execution is tracked separately.",
                                    job.grant.target.address
                                ),
                            );
                        }
                    }
                    Action::Start { plan, .. } => {
                        ensure!(
                            job.accepted_at.is_some(),
                            "assignee has not accepted this request"
                        );
                        let step = job
                            .steps
                            .get(plan)
                            .context("plan is not ready or outside the grant")?;
                        if step.started_at.is_none() {
                            ensure!(
                                job.ready(Some(plan))? == *plan,
                                "plan is not the current ready step"
                            );
                            let _plans =
                                plans::write_guard(&ctx.cwd).map_err(anyhow::Error::msg)?;
                            job.validate(ctx)?;
                            job.steps
                                .get_mut(plan)
                                .context("plan not offered")?
                                .started_at = Some(now);
                            claimed = true;
                        }
                    }
                    Action::Finish {
                        plan,
                        verification,
                        evidence,
                        ..
                    } => finish(ctx, id, &mut job, plan, verification, evidence, root)?,
                    Action::Block { reason, .. } => {
                        ensure!(
                            job.requested_at.is_some() && !reason.trim().is_empty(),
                            "provide a blocker for a submitted request"
                        );
                        job.blocked(id, reason.clone());
                    }
                    _ => {}
                }
            }
            if job.blocker.is_none() {
                if let Err(e) = job.advance(id, now) {
                    job.blocked(id, format!("{e:#}"));
                }
            }
        }
    }
    if serde_json::to_vec(&job)? != before {
        store(ctx, id, &job)?;
    }
    let wakes = flush(ctx, id, &mut job)?;
    if caller.is_none() {
        return Ok((Value::Null, wakes));
    }
    let mut report = job.report(id)?;
    report["new_execution_claim"] = json!(claimed);
    if let Some((_, Action::Start { plan, .. })) = caller {
        if claimed {
            report["instruction"]=json!(format!("Execute the approved plan {plan} in this session only, within grant.scope. Use stateroot plan show {plan}. Verify with stateroot plan verify {plan} --actor {} -- <command>. Finish with stateroot peer work finish {id} {plan} --as {} --verification <id> --evidence <result>. Report blockers via peer work block.",job.grant.target.harness,job.grant.target.address));
        } else {
            report["instruction"]=json!("No new claim. Inspect existing progress and restrictions. Never repeat an uncertain effect.");
        }
    }
    Ok((report, wakes))
}

async fn wake_all(wakes: Vec<Wake>) {
    for (mail, message) in wakes {
        super::wake_receipt(&mail, &message, false).await;
    }
}

pub(super) async fn run(ctx: &Ctx, peer: Peer, action: Action) -> Result<Value> {
    let id = match &action {
        Action::Grant {
            from_project,
            source,
            plans,
            scope,
            stall_minutes,
            preview,
        } => {
            ensure!(
                *preview || std::env::var_os("STATEROOT_WORKER_LAUNCH").is_none(),
                "delegated workers cannot issue cross-project authority"
            );
            let source = Endpoint::read(ctx, from_project, source)?;
            let target = Endpoint::read(ctx, &ctx.cwd, &peer.address)?;
            let pins = plans
                .iter()
                .map(|id| Ok((id.clone(), pin(&ctx.cwd, id, &peer.harness)?)))
                .collect::<Result<BTreeMap<_, _>>>()?;
            ensure!(pins.len() == plans.len(), "duplicate plan");
            let report = grant(
                ctx,
                Grant {
                    source,
                    target,
                    plans: pins,
                    scope: scope.clone(),
                    stall_minutes: *stall_minutes,
                },
                *preview,
                confirm_owner,
            )?;
            if *preview {
                return Ok(report);
            }
            let id = report["id"].as_str().context("missing grant identity")?;
            let (_, wakes) = change(ctx, id, None, Utc::now())?;
            wake_all(wakes).await;
            return load(ctx, id)?.report(id);
        }
        Action::Request { id }
        | Action::Accept { id }
        | Action::Start { id, .. }
        | Action::Finish { id, .. }
        | Action::Status { id }
        | Action::Block { id, .. }
        | Action::Revoke { id }
        | Action::Resume { id } => id,
    };
    let (result, wakes) = change(ctx, id, Some((&peer, &action)), Utc::now())?;
    wake_all(wakes).await;
    Ok(result)
}

/// The service and explicit plan advancement share the same per-grant
/// transaction. A scan can deliver a pending pointer, never authorize work.
pub(crate) async fn sweep(ctx: &Ctx, project_only: bool) {
    let Ok(files) = fs::read_dir(directory(ctx).join("active")) else {
        return;
    };
    for file in files.flatten() {
        let path = file.path();
        let Some(id) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let work = (|| -> Result<Vec<Wake>> {
            let job = load(ctx, id)?;
            if (job.terminal() || job.blocker.is_some() || job.requested_at.is_none())
                && job.pending.is_empty()
            {
                // A crash may have left the index entry after the final write.
                let _guard =
                    safe_io::ResourceLock::acquire(self::path(ctx, id)?.with_extension("lock"))?;
                let current = load(ctx, id)?;
                if current.pending.is_empty()
                    && (current.terminal()
                        || current.blocker.is_some()
                        || current.requested_at.is_none())
                {
                    let _ = fs::remove_file(&path);
                }
                return Ok(vec![]);
            }
            if project_only && ctx.cwd.canonicalize()? != job.grant.target.checkout {
                return Ok(vec![]);
            }
            change(ctx, id, None, Utc::now()).map(|(_, wakes)| wakes)
        })();
        match work {
            Ok(wakes) => wake_all(wakes).await,
            Err(e) => tracing::warn!("work {id} unavailable: {e:#}"),
        }
    }
}

#[cfg(test)]
mod tests;

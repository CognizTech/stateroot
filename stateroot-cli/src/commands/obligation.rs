//! `stateroot obligation` — durable, federated future-work items.

use crate::cli::{ObligationAction, ObligationAdd, ObligationArgs};
use anyhow::{anyhow, ensure};
use stateroot_core::{obligations::schedule, roots};
pub(super) mod dispatch;
mod native;

use stateroot_core::local_store::now_rfc3339;
use stateroot_core::obligations::{self, NewObligation, Obligation};

use super::{note, reconcile_quiet, truncate, Ctx};

pub async fn run(
    mut ctx: Ctx,
    args: ObligationArgs,
    scheduled: bool,
    caller: Option<&str>,
) -> anyhow::Result<()> {
    if scheduled
        && !matches!(
            &args.action,
            ObligationAction::Add(_)
                | ObligationAction::Move { .. }
                | ObligationAction::Native { .. }
        )
    {
        ctx.cwd = stateroot_core::roots::retained_storage_owner(&ctx.cwd)?;
    }
    match args.action {
        ObligationAction::Native { source, json } => native::list(source, json).await?,
        ObligationAction::Move {
            source,
            id,
            target,
            timezone,
            preview,
            json,
        } => native::transfer(&ctx, source, &id, target, timezone, preview, json).await?,
        ObligationAction::Add(params) => add(&ctx, params, scheduled, caller)?,
        ObligationAction::List { all, json } => list(&ctx, all, json, scheduled)?,
        ObligationAction::Show { id, json } => show(&ctx, &id, json)?,
        ObligationAction::Done {
            id,
            run,
            evidence,
            operation_id,
        } => done(
            &ctx,
            &id,
            run.as_deref(),
            &evidence,
            operation_id.as_deref(),
        )?,
        ObligationAction::Snooze {
            id,
            until,
            operation_id,
        } => snooze(&ctx, &id, &until, operation_id.as_deref())?,
        ObligationAction::Cancel {
            id,
            reason,
            operation_id,
        } => cancel(&ctx, &id, &reason, operation_id.as_deref())?,
    }

    Ok(())
}

fn actor(ctx: &Ctx) -> String {
    super::active_harness::read(&ctx.cwd)
        .ok()
        .flatten()
        .unwrap_or_else(|| "cli".to_string())
}

fn service_coverage(owner: &Ctx) -> anyhow::Result<()> {
    if stateroot_core::config::lookup_project(&owner.config_dir, &owner.cwd)?.is_none() {
        stateroot_core::config::register_project(
            &owner.config_dir,
            &owner.cwd,
            owner.require_project()?,
        )?;
    }
    if !owner.config.continuity.enabled
        || !super::service::service_live_for(
            &owner.config_dir,
            owner.config.continuity.poll_interval_seconds,
        )
        .0
    {
        note!("background execution is not confirmed. Check stateroot service status and start the service if stopped");
    }
    Ok(())
}

pub fn add(
    ctx: &Ctx,
    args: ObligationAdd,
    scheduled: bool,
    caller: Option<&str>,
) -> anyhow::Result<()> {
    ctx.require_project()?;
    let automatic = scheduled
        || args.wake
        || args.target.peer.is_some()
        || args.target.session.is_some()
        || args.target.fresh
        || args.cron.is_some()
        || args.every.is_some()
        || args.target.fork.is_some();
    let mut owner = ctx.clone();
    let (assign, schedule, due_at) = if automatic {
        owner.cwd = roots::retained_storage_owner(&ctx.cwd)?;
        let (assign, schedule) = dispatch::resolve(ctx, &owner, &args)?;
        let now = now_rfc3339();
        let due = schedule.first(&now).map_err(anyhow::Error::msg)?;
        schedule.next(&due, &due).map_err(anyhow::Error::msg)?;
        service_coverage(&owner)?;
        (Some(assign), Some(schedule), Some(due))
    } else {
        let due = match (&args.due, &args.in_duration) {
            (Some(raw), _) => {
                Some(obligations::normalize_rfc3339(raw).map_err(anyhow::Error::msg)?)
            }
            (_, Some(raw)) => Some(
                obligations::in_duration(
                    &now_rfc3339(),
                    obligations::parse_duration_secs(raw).map_err(anyhow::Error::msg)?,
                )
                .map_err(anyhow::Error::msg)?,
            ),
            _ => None,
        };
        (args.target.assign, None, due)
    };
    let (obligation, created) = obligations::add_with_schedule(
        &owner.cwd,
        NewObligation {
            task: args.task,
            due_at,
            assign,
            plan_id: args.plan,
            operation_id: args
                .operation_id
                .unwrap_or_else(obligations::mint_operation_id),
            actor: caller.map(String::from).unwrap_or_else(|| actor(ctx)),
        },
        schedule,
    )
    .map_err(anyhow::Error::msg)?;
    if automatic {
        if created {
            schedule::arm(&owner.cwd, &ctx.config_dir, &obligation).map_err(anyhow::Error::msg)?;
        }
        ensure!(
            schedule::armed(&owner.cwd, &ctx.config_dir, &obligation),
            "this schedule is not armed here"
        );
    }
    if args.json {
        println!("{}", serde_json::to_string(&obligation)?);
    } else if automatic {
        println!("{}", row(&owner, &obligation, &now_rfc3339()));
        println!("stateroot schedule show {}", obligation.id);
    } else if created {
        println!(
            "recorded obligation {} ({})",
            obligation.id,
            obligation
                .due_at
                .as_ref()
                .map(|d| format!("due {d}"))
                .unwrap_or_else(|| "no due date".into())
        );
    } else {
        println!(
            "obligation {} already recorded (idempotent operation {})",
            obligation.id, obligation.operation_id
        );
    }
    reconcile_quiet(&owner);
    Ok(())
}

fn row(ctx: &Ctx, obligation: &Obligation, now: &str) -> String {
    let state = if obligation.due(now) {
        "due".to_string()
    } else {
        obligation.state().as_str().to_string()
    };
    let mut line = format!(
        "{}  {:<9} {}",
        &obligation.id[..8.min(obligation.id.len())],
        state,
        truncate(&obligation.task, 80)
    );
    if let Some(due) = &obligation.due_at {
        line.push_str(&format!("  · due {due}"));
    }
    if let Some(assign) = &obligation.assign {
        line.push_str(&format!("  · → {assign}"));
    }
    if let Some(plan) = &obligation.plan_id {
        line.push_str(&format!("  · plan {}", truncate(plan, 40)));
    }
    if let Some(s) = &obligation.schedule {
        line.push_str(&format!(" · {}", s.describe()));
        if !schedule::armed(&ctx.cwd, &ctx.config_dir, obligation) {
            line.push_str(" · not armed here");
        }
        if let Some(run) = &obligation.last_run {
            line.push_str(&format!(" · last {}", run.state));
        }
    }
    line
}

pub fn list(ctx: &Ctx, all: bool, json: bool, scheduled: bool) -> anyhow::Result<()> {
    ctx.require_project()?;
    let now = now_rfc3339();
    let obligations = obligations::list(&ctx.cwd);
    let (_, corrupt_events) = obligations::read_events(&ctx.cwd);
    let shown: Vec<&Obligation> = obligations
        .iter()
        .filter(|o| !scheduled || o.schedule.is_some())
        .filter(|o| all || !o.state().is_terminal())
        .collect();
    if json {
        let payload = serde_json::json!({
            "schema_version": "stateroot.obligations.v1",
            "corrupt_events": corrupt_events,
            "obligations": shown,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }
    if shown.is_empty() {
        println!("no obligations");
        return Ok(());
    }
    let mut open: Vec<&&Obligation> = shown.iter().filter(|o| !o.state().is_terminal()).collect();
    open.sort_by_key(|o| o.due_at.clone().unwrap_or_else(|| "9999".into()));
    for obligation in open {
        println!("{}", row(ctx, obligation, &now));
    }
    if all {
        for obligation in shown.iter().filter(|o| o.state().is_terminal()) {
            println!("{}", row(ctx, obligation, &now));
        }
    }
    if corrupt_events > 0 {
        note!(
            "warning: {corrupt_events} corrupt obligation event line(s) preserved in events.jsonl"
        );
    }
    Ok(())
}

pub fn show(ctx: &Ctx, id: &str, json: bool) -> anyhow::Result<()> {
    ctx.require_project()?;
    let obligation = obligations::load(&ctx.cwd, id)
        .ok_or_else(|| anyhow!("unknown obligation `{id}` — run `stateroot obligation list`"))?;
    let (events, corrupt) = obligations::read_events(&ctx.cwd);
    let events: Vec<_> = events
        .into_iter()
        .filter(|e| e.obligation_id == obligation.id)
        .collect();
    let armed =
        obligation.schedule.is_some() && schedule::armed(&ctx.cwd, &ctx.config_dir, &obligation);
    let delivery = dispatch::inspect(ctx, &obligation);
    if json {
        println!(
            "{}",
            serde_json::json!({"obligation":obligation,"events":events,"corrupt_events":corrupt,"armed_here":armed,"delivery":delivery})
        );
        return Ok(());
    }
    println!("obligation {}", obligation.id);
    if let Some(s) = &obligation.schedule {
        println!("  schedule:  {} (armed here: {armed})", s.describe());
        if let Some(run) = &obligation.last_run {
            println!("  last run:  {} due {} ({})", run.id, run.due, run.state);
            if let Some(detail) = &run.detail {
                println!("  detail:    {detail}");
            }
            if let Some(evidence) = &run.evidence {
                println!("  evidence:  {evidence}");
            }
            if let Some(info) = &delivery {
                println!("  delivery:  {info}");
            }
        }
    }
    println!("  task:      {}", obligation.task);
    println!("  state:     {}", obligation.state().as_str());
    if let Some(due) = &obligation.due_at {
        println!("  due:       {due}");
    }
    if let Some(assign) = &obligation.assign {
        println!("  assign:    {assign}");
    }
    if let Some(plan) = &obligation.plan_id {
        println!("  plan:      {plan}");
    }
    println!(
        "  created:   {} by {}",
        obligation.created_at, obligation.created_by
    );
    if let Some(until) = &obligation.snoozed_until {
        println!("  snoozed:   until {until}");
    }
    if let (Some(at), Some(by)) = (&obligation.completed_at, &obligation.completed_by) {
        println!("  completed: {at} by {by}");
    }
    if let Some(evidence) = &obligation.evidence {
        println!("  evidence:  {evidence}");
    }
    if let (Some(at), Some(reason)) = (&obligation.cancelled_at, &obligation.cancel_reason) {
        println!("  cancelled: {at} — {reason}");
    }
    println!("  operation: {}", obligation.operation_id);
    let count = events.len();
    println!("  events:    {count} recorded");
    if corrupt > 0 {
        note!("warning: {corrupt} corrupt obligation event line(s) preserved in events.jsonl");
    }
    Ok(())
}

pub fn done(
    ctx: &Ctx,
    id: &str,
    run: Option<&str>,
    evidence: &str,
    operation_id: Option<&str>,
) -> anyhow::Result<()> {
    ctx.require_project()?;
    let obligation = obligations::finish(
        &ctx.cwd,
        id,
        run,
        evidence,
        &actor(ctx),
        operation_id
            .map(str::to_string)
            .unwrap_or_else(obligations::mint_operation_id)
            .as_str(),
    )
    .map_err(|e| anyhow!(e))?;
    println!(
        "{} done — {}",
        run.map(|id| format!("occurrence {id}"))
            .unwrap_or_else(|| format!("obligation {}", obligation.id)),
        truncate(evidence, 80)
    );
    reconcile_quiet(ctx);
    Ok(())
}

pub fn snooze(ctx: &Ctx, id: &str, until: &str, operation_id: Option<&str>) -> anyhow::Result<()> {
    ctx.require_project()?;
    let obligation = obligations::snooze(
        &ctx.cwd,
        id,
        until,
        &actor(ctx),
        operation_id
            .map(str::to_string)
            .unwrap_or_else(obligations::mint_operation_id)
            .as_str(),
    )
    .map_err(|e| anyhow!(e))?;
    println!(
        "obligation {} snoozed until {}",
        obligation.id,
        obligation.snoozed_until.as_deref().unwrap_or(until)
    );
    reconcile_quiet(ctx);
    Ok(())
}

pub fn cancel(ctx: &Ctx, id: &str, reason: &str, operation_id: Option<&str>) -> anyhow::Result<()> {
    ctx.require_project()?;
    let obligation = obligations::cancel(
        &ctx.cwd,
        id,
        reason,
        &actor(ctx),
        operation_id
            .map(str::to_string)
            .unwrap_or_else(obligations::mint_operation_id)
            .as_str(),
    )
    .map_err(|e| anyhow!(e))?;
    println!(
        "obligation {} cancelled — {}",
        obligation.id,
        truncate(reason, 80)
    );
    reconcile_quiet(ctx);
    Ok(())
}

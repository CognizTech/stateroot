//! The resident service admits due work. Delivery and recovery stay with the
//! existing native launchers, exact-session mailboxes and their receivers.
use crate::{
    cli::{CreatePeer, ObligationAdd, ScheduleTarget},
    commands::{peer::create, Ctx},
};
use anyhow::{anyhow, ensure, Context, Result};
use serde_json::{json, Value};
use stateroot_core::{
    local_store::{self, now_rfc3339},
    obligations::{
        self,
        schedule::{self, Run, Schedule, Timing},
        Obligation,
    },
    peers::{Mailbox, Peer},
    plans, roots,
    skill_federation::normalize_harness,
};
use uuid::Uuid;

pub(super) fn resolve(ctx: &Ctx, owner: &Ctx, a: &ObligationAdd) -> Result<(String, Schedule)> {
    let timing = if let Some(expression) = &a.cron {
        Timing::Cron {
            expression: expression.trim().into(),
            timezone: a.timezone.clone().unwrap_or_else(|| "UTC".into()),
        }
    } else if let Some(every) = &a.every {
        Timing::Every {
            seconds: obligations::parse_duration_secs(every).map_err(anyhow::Error::msg)?,
        }
    } else {
        Timing::Once
    };
    let start = match &a.due {
        Some(due) => Some(obligations::normalize_rfc3339(due).map_err(anyhow::Error::msg)?),
        None => a.in_duration.as_ref().map(|d| format!("+{d}")),
    };
    resolve_target(ctx, owner, &a.target, timing, start)
}

pub(super) fn resolve_target(
    ctx: &Ctx,
    owner: &Ctx,
    a: &ScheduleTarget,
    timing: Timing,
    start: Option<String>,
) -> Result<(String, Schedule)> {
    let mail = Mailbox::open(&owner.cwd)?;
    let mut fork = a
        .fork
        .clone()
        .or_else(|| local_store::fork_context(&ctx.cwd).map(|c| c.fork));
    let selected = a.assign.as_deref().map(normalize_harness);
    let target = if let Some(address) = &a.peer {
        let peer = mail.resolve_recipient(address)?;
        ensure!(
            peer.address == *address,
            "supply the exact address from peer list"
        );
        fork = peer.fork.clone();
        Some(peer)
    } else if let Some(id) = &a.session {
        let path = plans::execution_target(&owner.cwd, fork.as_deref())
            .context("no live checkout for this fork")?;
        Some(
            Mailbox::open(&path)?
                .session_peer(selected.as_deref().context("supply --assign")?, id)?
                .context("no registered session matches that harness, checkout and native ID")?,
        )
    } else {
        None
    };
    let assign = match &target {
        Some(p) => {
            ensure!(
                selected.as_ref().is_none_or(|h| *h == p.harness),
                "the addressed peer belongs to another harness"
            );
            verify_target(&mail, p, &p.harness, &fork)?;
            p.harness.clone()
        }
        None => {
            let harness=selected.context("supply --assign HARNESS for a new conversation or --peer ADDRESS for an existing one")?;
            let _ = create::native(&harness)?;
            if let Some(name) = &fork {
                let path = plans::execution_target(&owner.cwd, Some(name))
                    .context("no live checkout for this fork")?;
                roots::validate_fork_execution(&owner.cwd, name, &path)?;
            }
            harness
        }
    };
    Ok((
        assign,
        Schedule {
            timing,
            start,
            peer: target.map(|p| p.address),
            fork,
            fresh: a.fresh,
            source: None,
        },
    ))
}

fn verify_target(mail: &Mailbox, p: &Peer, harness: &str, fork: &Option<String>) -> Result<()> {
    ensure!(
        p.harness == harness && p.fork == *fork,
        "the scheduled peer no longer matches its assignment"
    );
    let path = mail.checkout(p)?;
    if let Some(name) = fork {
        roots::validate_fork_execution(&roots::retained_storage_owner(&path)?, name, &path)?;
    }
    let dest = Mailbox::open(&path)?;
    ensure!(
        dest.project_id() == mail.project_id(),
        "destination project changed"
    );
    dest.own(&p.address, Some(harness))?;
    Ok(())
}

fn delivery(mail: &Mailbox, run: &Run) -> Result<Value> {
    if let Some(thread) = &run.thread {
        let leg = mail.thread(thread)?.question;
        let target = mail.resolve_recipient(&leg.message.to)?;
        let mut data = json!({"thread":thread,"delivery_state":leg.state,"peer":target,"detail":leg.wake_detail,"native":leg.native});
        if let Some(launch) = &run.launch {
            let (status, _) = create::status(mail, Uuid::parse_str(launch)?)?;
            data["attach"] = status["attach"].clone();
            data["state"] = status["state"].clone();
        }
        return Ok(data);
    }
    let id = run.launch.as_ref().context("no terminal launch")?;
    Ok(create::status(mail, Uuid::parse_str(id)?)?.0)
}

pub(super) fn inspect(ctx: &Ctx, o: &Obligation) -> Option<Value> {
    let run = o.last_run.as_ref()?;
    if run.launch.is_none() && run.thread.is_none() {
        return None;
    }
    Some(
        Mailbox::open(&ctx.cwd)
            .map_err(anyhow::Error::from)
            .and_then(|mail| delivery(&mail, run))
            .unwrap_or_else(|e| json!({"unavailable":e.to_string()})),
    )
}

fn refresh(run: &mut Run, data: &Value) {
    run.thread = data["thread"].as_str().map(str::to_string);
    run.state = data["delivery_state"]
        .as_str()
        .or_else(|| data["state"].as_str())
        .unwrap_or("unknown")
        .into();
    run.detail = data["error"]
        .as_str()
        .or_else(|| data["detail"].as_str())
        .map(str::to_string);
}

fn send(ctx: &Ctx, mail: &Mailbox, o: &Obligation, run: &mut Run) -> Result<()> {
    let s = o.schedule.as_ref().context("missing schedule")?;
    let harness = o.assign.as_ref().context("missing assignment")?;
    let request = Uuid::parse_str(&run.id)?;
    let plan = o
        .plan_id
        .as_ref()
        .map_or(String::new(), |p| format!(" for plan {p}"));
    let text=format!("Perform this scheduled task now{plan} (due {}). When successfully verified, record the result with `stateroot schedule done {} --run {} --evidence '<result>'`. If blocked, leave it open and report the blocker.\n{}",run.due,o.id,run.id,o.task);
    if let Some(target) = &run.recipient {
        let peer = mail.resolve_recipient(target)?;
        verify_target(mail, &peer, harness, &s.fork)?;
        if let Some(pinned) = &s.peer {
            ensure!(pinned == target, "scheduled address changed");
        } else {
            let id = Uuid::parse_str(run.launch.as_deref().context("missing prior launch")?)?;
            ensure!(
                create::owned_peer(mail, &o.id, id)?.is_some_and(|p| p.address == *target),
                "previous scheduled conversation ended"
            );
        }
        // Native receivers observe the inbox. The same service sweep also
        // runs peer wake recovery for Claude, Codex and Kimi.
        let message = mail.schedule_notice(&o.id, target, &text, request)?;
        match crate::commands::peer::reopen::try_start(mail, &message) {
            Ok(Some(detail)) => mail.record_wake_detail(&message, &detail)?,
            Ok(None) => {}
            Err(error) => mail.record_wake_detail(
                &message,
                &format!("Queued; native relaunch unavailable: {error:#}"),
            )?,
        }
        run.thread = Some(message.thread);
        refresh(run, &delivery(mail, run)?);
    } else {
        ensure!(s.peer.is_none(), "exact session required");
        run.launch = Some(run.id.clone());
        let args = CreatePeer {
            to: harness.clone(),
            message: text,
            fork: s.fork.clone(),
            notify: true,
            request_id: Some(request),
            foreground: false,
        };
        let search =
            schedule::search_path(&ctx.cwd, &ctx.config_dir, o).map_err(anyhow::Error::msg)?;
        let (data, _) = create::launch(
            ctx,
            mail,
            mail.scheduler(&o.id),
            args,
            request,
            Some(&search),
        )?;
        refresh(run, &data);
    }
    Ok(())
}

pub(in crate::commands) fn reconcile(ctx: &Ctx, o: &Obligation) -> Result<()> {
    let Some(s) = &o.schedule else {
        return Ok(());
    };
    let now = now_rfc3339();
    let due = o.due(&now);
    let pending = o.last_run.as_ref().is_some_and(|r| {
        matches!(
            r.state.as_str(),
            "reserved" | "starting" | "registered" | "queued" | "uncertain" | "accepted"
        )
    });
    if !due && !pending {
        return Ok(());
    }
    if !schedule::armed(&ctx.cwd, &ctx.config_dir, o) {
        return Ok(());
    }
    let mail = Mailbox::open(&ctx.cwd)?;
    if pending {
        let mut run = o.last_run.clone().unwrap();
        let old = run.clone();
        refresh(&mut run, &delivery(&mail, &old)?);
        if run != old {
            schedule::update(&ctx.cwd, &ctx.config_dir, &o.id, run.clone(), &now)
                .map_err(anyhow::Error::msg)?;
        }
        // An unattended sign-in or an offline exact peer must not accumulate
        // terminals or queue a backlog while waiting for the first delivery.
        if !matches!(
            run.state.as_str(),
            "presented" | "failed" | "interrupted" | "exited"
        ) {
            return Ok(());
        }
    }
    if !due
        || o.last_run
            .as_ref()
            .is_some_and(|r| r.state != "dispatching" && Some(&r.due) == o.due_at.as_ref())
    {
        return Ok(());
    }
    let mut recipient = s.peer.clone();
    let mut launch = None;
    if recipient.is_none() && !s.fresh {
        if let Some(id) = o.last_run.as_ref().and_then(|r| r.launch.as_ref()) {
            let key = Uuid::parse_str(id)?;
            if mail.launch_path(key).is_file() {
                if let Some(p) = create::owned_peer(&mail, &o.id, key)? {
                    recipient = Some(p.address);
                    launch = Some(id.clone());
                }
            }
        }
    }
    let Some(task) = schedule::reserve(&ctx.cwd, &ctx.config_dir, &o.id, &now, recipient, launch)
        .map_err(anyhow::Error::msg)?
    else {
        return Ok(());
    };
    let mut run = task.last_run.clone().context("missing reservation")?;
    if let Err(err) = send(ctx, &mail, &task, &mut run) {
        run.state = "failed".into();
        run.detail = Some(format!("{err:#}"));
    }
    schedule::update(&ctx.cwd, &ctx.config_dir, &task.id, run, &now).map_err(|e| anyhow!(e))
}

use super::*;
use stateroot_core::plans::{DependencyKind, ExecutionDeclaration, PlanDependency, PlanStatus};

fn project(base: &Path, id: &str) -> Result<(Ctx, Peer)> {
    let dir = base.join(id);
    fs::create_dir_all(&dir)?;
    local_store::init_skeleton(&dir, id, id, "local")?;
    let config_dir = base.join("profile");
    fs::create_dir_all(&config_dir)?;
    config::register_project(
        &config_dir,
        &dir,
        config::ProjectEntry {
            project_id: id.into(),
            ..Default::default()
        },
    )?;
    roots::create_root(&dir, "test", "base", None)?;
    let peer = Mailbox::open(&dir)?.join("pi", id)?;
    Ok((
        Ctx {
            cwd: dir,
            config_dir,
            config: Default::default(),
        },
        peer,
    ))
}

fn approved(ctx: &Ctx, title: &str, prior: Option<&str>) -> Result<String> {
    let dir = &ctx.cwd;
    let id = plans::record(dir, title, "pi", None, "Reviewed task")
        .map_err(anyhow::Error::msg)?
        .id;
    let dependencies = prior
        .into_iter()
        .map(|prior| PlanDependency {
            plan_id: prior.into(),
            body_digest: plans::body_digest(&plans::body_path(dir, prior)).unwrap(),
            kind: DependencyKind::Completion,
            outputs: vec![],
            acceptance: None,
        })
        .collect();
    let revision = plans::revision(dir, &id).map_err(anyhow::Error::msg)?;
    plans::declare_execution(
        dir,
        &id,
        &revision,
        ExecutionDeclaration {
            dependencies,
            ..Default::default()
        },
        "pi",
    )
    .map_err(anyhow::Error::msg)?;
    plans::transition(dir, &id, PlanStatus::Approved).map_err(anyhow::Error::msg)?;
    Ok(id)
}

fn scope(a: &Ctx, from: &Peer, b: &Ctx, to: &Peer, ids: &[&str]) -> Result<Grant> {
    Ok(Grant {
        source: Endpoint::read(a, &a.cwd, &from.address)?,
        target: Endpoint::read(b, &b.cwd, &to.address)?,
        scope: "Only the named local plans. No network or deployment.".into(),
        stall_minutes: 5,
        plans: ids
            .iter()
            .map(|&id| Ok((id.to_owned(), pin(&b.cwd, id, &to.harness)?)))
            .collect::<Result<_>>()?,
    })
}

fn observe(ctx: &Ctx, id: &str) -> Result<String> {
    let check =
        verification::start(&ctx.cwd, id, "pi", &["check".into()]).map_err(anyhow::Error::msg)?;
    Ok(
        verification::finish(&ctx.cwd, check, Some(0), None, vec!["fixture".into()])
            .map_err(anyhow::Error::msg)?
            .id,
    )
}

#[test]
fn two_projects_require_exact_authority_and_keep_progress_across_replay() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (a, from) = project(tmp.path(), "source")?;
    let (b, to) = project(tmp.path(), "destination")?;
    let src = Mailbox::open(&a.cwd)?;
    let dst = Mailbox::open(&b.cwd)?;
    let stranger = dst.join("pi", "other-chat")?;
    let first = approved(&b, "first", None)?;
    let next = approved(&b, "next", Some(&first))?;
    let binding = || scope(&a, &from, &b, &to, &[&first, &next]);
    let id = digest(&binding()?)?;
    let notice = dst.notify_from_project(
        &src,
        &from,
        &to.address,
        &format!("owner approved {id}"),
        Uuid::now_v7(),
        DeliveryMode::Followup,
    )?;
    dst.acknowledge(&to, &notice.thread)?;
    let accept = Action::Accept { id: id.clone() };
    let act = |ctx: &Ctx, peer: &Peer, action: &Action| {
        change(ctx, &id, Some((peer, action)), Utc::now()).map(|r| r.0)
    };
    assert!(act(&b, &to, &accept).is_err());
    assert!(grant(&b, binding()?, false, |_, _| bail!("cancelled")).is_err());
    assert!(!path(&b, &id)?.exists());
    let issued = grant(&b, binding()?, false, |_, _| Ok(()))?;
    assert_eq!(issued["id"], id);
    assert!(act(&b, &to, &accept).is_err());
    let send = Action::Request { id: id.clone() };
    assert!(act(&b, &to, &send).is_err());
    let request = act(&a, &from, &send)?;
    assert_eq!(request["state"], "requested");
    // Simulate losing the sender's local commit after the mailbox append.
    let mut interrupted = load(&a, &id)?;
    let thread = interrupted.sent.remove("request").unwrap();
    let envelope = dst.thread(&thread)?.question.message;
    assert_eq!(envelope.work_id.as_deref(), Some(id.as_str()));
    interrupted.pending.insert("request".into(), envelope.text);
    store(&a, &id, &interrupted)?;
    assert_eq!(act(&a, &from, &send)?["notices"], request["notices"]);
    dst.acknowledge(&to, request["notices"]["request"].as_str().unwrap())?;
    assert!(act(&b, &stranger, &accept).is_err());
    let status = act(&a, &from, &Action::Status { id: id.clone() })?;
    assert_eq!(status["delivery"]["presented"], true);
    assert!(status["accepted_at"].is_null());
    let now = Utc::now() + chrono::Duration::minutes(6);
    let (_, wakes) = change(&a, &id, None, now)?;
    assert_eq!(wakes.len(), 1);
    assert_eq!(wakes[0].1.to, from.address);
    assert!(change(&b, &id, None, now)?.1.is_empty());
    let accepted = act(&b, &to, &accept)?;
    assert_eq!(accepted["state"], "accepted");
    assert!(accepted["steps"].get(&first).is_some());
    assert!(accepted["steps"].get(&next).is_none());
    let start = |plan: &str| Action::Start {
        id: id.clone(),
        plan: plan.into(),
    };
    assert!(act(&b, &to, &start(&next)).is_err());
    for plan in [&first, &next] {
        let claim = act(&b, &to, &start(plan))?;
        assert_eq!(claim["new_execution_claim"], true);
        assert_eq!(claim["state"], "executing");
        assert_eq!(act(&b, &to, &start(plan))?["new_execution_claim"], false);
        let finish = Action::Finish {
            id: id.clone(),
            plan: plan.clone(),
            verification: observe(&b, plan)?,
            evidence: "fixture checked".into(),
        };
        let done = act(&b, &to, &finish)?;
        assert_eq!(
            done["steps"][plan]["completed"]["evidence"],
            "fixture checked"
        );
        assert_eq!(act(&b, &to, &finish)?["steps"], done["steps"]);
    }
    // The final receipt landed before the profile recorded it. Recover the
    // original observation and the same completion notification on restart.
    let mut interrupted = load(&a, &id)?;
    let final_step = interrupted.steps.get_mut(&next).unwrap();
    final_step.finishing = final_step.completed.take();
    final_step.completion_revision = None;
    let original = interrupted.sent.remove("completed").unwrap();
    store(&a, &id, &interrupted)?;
    change(&a, &id, None, now)?;
    assert_eq!(load(&a, &id)?.sent["completed"], original);
    assert_eq!(load(&a, &id)?.state(), "completed");
    assert!(change(&a, &id, None, now)?.1.is_empty());
    Ok(())
}

#[test]
fn changed_or_revoked_grants_never_restart_or_reassign() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (a, from) = project(tmp.path(), "source")?;
    let (b, to) = project(tmp.path(), "destination")?;
    for which in ["revoked", "body", "declaration", "late-revoke", "scope"] {
        let plan = approved(&b, which, None)?;
        let g = scope(&a, &from, &b, &to, &[&plan])?;
        let id = digest(&g)?;
        grant(&b, g, false, |_, _| Ok(()))?;
        let act = |ctx: &Ctx, peer: &Peer, action: Action| {
            change(ctx, &id, Some((peer, &action)), Utc::now()).map(|r| r.0)
        };
        act(&a, &from, Action::Request { id: id.clone() })?;
        act(&b, &to, Action::Accept { id: id.clone() })?;
        if which == "late-revoke" {
            act(
                &b,
                &to,
                Action::Start {
                    id: id.clone(),
                    plan: plan.clone(),
                },
            )?;
            let check = observe(&b, &plan)?;
            let root = progress::prepare_finish(&b, &id, &to, &plan, &check, "checked")?;
            assert!(root.is_some());
            act(&a, &from, Action::Revoke { id: id.clone() })?;
            let finish = Action::Finish {
                id: id.clone(),
                plan: plan.clone(),
                verification: check,
                evidence: "checked".into(),
            };
            let (report, _) = publish(&b, &id, Some((&to, &finish)), Utc::now(), root)?;
            assert_eq!(report["state"], "revoked");
            assert!(plans::load(&b.cwd, &plan)
                .unwrap()
                .0
                .completion_receipt
                .is_none());
            continue;
        }
        match which {
            "revoked" => {
                act(&a, &from, Action::Revoke { id: id.clone() })?;
            }
            "body" => fs::write(plans::body_path(&b.cwd, &plan), "substitute")?,
            "declaration" => {
                let revision = plans::revision(&b.cwd, &plan).map_err(anyhow::Error::msg)?;
                plans::declare_execution(
                    &b.cwd,
                    &plan,
                    &revision,
                    ExecutionDeclaration {
                        owned_paths: vec!["other.rs".into()],
                        ..Default::default()
                    },
                    "pi",
                )
                .map_err(anyhow::Error::msg)?;
            }
            _ => {
                let mut tampered = load(&a, &id)?;
                tampered.grant.scope = "broader work".into();
                store(&a, &id, &tampered)?;
            }
        }
        let attempt = act(
            &b,
            &to,
            Action::Start {
                id: id.clone(),
                plan: plan.clone(),
            },
        );
        if which == "scope" {
            assert!(attempt.is_err());
            continue;
        }
        let report = attempt?;
        assert_eq!(report["new_execution_claim"], false);
        assert_eq!(
            report["state"],
            if which == "revoked" {
                "revoked"
            } else {
                "blocked"
            }
        );
        assert!(report["steps"][&plan]["started_at"].is_null());
    }
    Ok(())
}

#[test]
fn waiting_work_advances_on_a_service_sweep_and_stale_proof_cannot_close_it() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (a, from) = project(tmp.path(), "source")?;
    let (b, to) = project(tmp.path(), "destination")?;
    let upstream = approved(&b, "external prerequisite", None)?;
    let plan = approved(&b, "dependent", Some(&upstream))?;
    let g = scope(&a, &from, &b, &to, &[&plan])?;
    let id = digest(&g)?;
    grant(&b, g, false, |_, _| Ok(()))?;
    let act = |ctx: &Ctx, peer: &Peer, action: Action| {
        change(ctx, &id, Some((peer, &action)), Utc::now()).map(|r| r.0)
    };
    act(&a, &from, Action::Request { id: id.clone() })?;
    let waiting = act(&b, &to, Action::Accept { id: id.clone() })?;
    assert_eq!(waiting["state"], "waiting");
    assert!(waiting["reason"].is_string());
    assert!(change(&a, &id, None, Utc::now())?.1.is_empty());
    plans::complete(
        &b.cwd,
        &upstream,
        "prerequisite delivered",
        "pi",
        roots::latest_root(&b.cwd)?,
    )
    .map_err(anyhow::Error::msg)?;
    let (_, wake) = change(&b, &id, None, Utc::now())?;
    assert_eq!(wake.len(), 1);
    assert_eq!(wake[0].1.work_id.as_deref(), Some(id.as_str()));
    assert_eq!(wake[0].1.to, to.address);
    let start = Action::Start {
        id: id.clone(),
        plan: plan.clone(),
    };
    assert_eq!(act(&b, &to, start)?["new_execution_claim"], true);
    let check = observe(&b, &plan)?;
    fs::write(b.cwd.join("changed.txt"), "after observation")?;
    assert!(act(
        &b,
        &to,
        Action::Finish {
            id: id.clone(),
            plan: plan.clone(),
            verification: check,
            evidence: "stale".into()
        }
    )
    .is_err());
    assert_eq!(load(&a, &id)?.state(), "executing");
    let blocked = act(
        &b,
        &to,
        Action::Block {
            id: id.clone(),
            reason: "waiting on local fixture".into(),
        },
    )?;
    assert_eq!(blocked["state"], "blocked");
    let resumed = act(&b, &to, Action::Resume { id: id.clone() })?;
    assert_eq!(resumed["state"], "executing");
    assert_eq!(resumed["new_execution_claim"], false);
    config::unregister_project(&b.config_dir, &b.cwd)?;
    let (blocked, wakes) = change(&a, &id, None, Utc::now())?;
    assert!(blocked.is_null());
    assert_eq!(load(&a, &id)?.state(), "blocked");
    assert_eq!(wakes.len(), 1);
    assert_eq!(wakes[0].1.to, from.address);
    assert!(wakes[0].1.text.contains("assignee"));
    assert!(change(&a, &id, None, Utc::now())?.1.is_empty());
    Ok(())
}

//! Ordered readiness, stalled work, and recovery of an interrupted completion.
use super::*;

impl Work {
    pub(super) fn state(&self) -> &'static str {
        if self.revoked_at.is_some() {
            "revoked"
        } else if self
            .grant
            .plans
            .keys()
            .all(|k| self.steps.get(k).is_some_and(|s| s.completed.is_some()))
        {
            "completed"
        } else if self.blocker.is_some() {
            "blocked"
        } else if self
            .steps
            .values()
            .any(|s| s.completed.is_none() && s.started_at.is_some())
        {
            "executing"
        } else if self.waiting.is_some() {
            "waiting"
        } else if self.accepted_at.is_some() {
            "accepted"
        } else if self.requested_at.is_some() {
            "requested"
        } else {
            "authorized"
        }
    }

    pub(super) fn terminal(&self) -> bool {
        matches!(self.state(), "revoked" | "completed")
    }

    pub(super) fn report(&self, id: &str) -> Result<Value> {
        let delivery = self.sent.get("request").and_then(|thread| {
            let msg = Mailbox::open(&self.grant.target.checkout)
                .ok()?
                .thread(thread)
                .ok()?
                .question;
            Some(json!({"state":msg.state,"presented":msg.presented}))
        });
        Ok(
            json!({"schema":"stateroot.peer.work.v1","id":id,"state":self.state(),
            "authority":"local_owner_confirmation","grant":self.grant,"authorized_at":self.authorized_at,"requested_at":self.requested_at,
            "accepted_at":self.accepted_at,"revoked_at":self.revoked_at,"delivery":delivery,
            "steps":self.steps,"reason":self.blocker.as_ref().or(self.waiting.as_ref()),"notices":self.sent,
            "pending_notices":self.pending.keys().collect::<Vec<_>>() }),
        )
    }

    pub(super) fn queue(&mut self, key: &str, text: String) {
        if !self.sent.contains_key(key) {
            self.pending.entry(key.into()).or_insert(text);
        }
    }

    pub(super) fn blocked(&mut self, id: &str, reason: String) {
        self.pending.clear();
        self.queue(
            &format!("blocked/{}", digest(&reason).expect("string")),
            format!("Work {id} blocked. {reason}"),
        );
        self.blocker = Some(reason);
    }

    // Recheck both registrations and all uncompleted plan revisions, not
    // just the item named by a message. Never adopt an external plan close.
    pub(super) fn validate(&mut self, ctx: &Ctx) -> Result<()> {
        self.grant.check_endpoints(ctx)?;
        let dir = &self.grant.target.checkout;
        for (id, binding) in &self.grant.plans {
            if let Some(step) = self.steps.get_mut(id) {
                if let Some(proof) = step.completed.as_ref().or(step.finishing.as_ref()) {
                    let (meta, file) = plans::load(dir, id).context("missing completion plan")?;
                    if meta.status == "done" {
                        let receipt = meta
                            .completion_receipt
                            .context("missing completion receipt")?;
                        ensure!(
                            receipt.body_digest == binding.body
                                && plans::body_digest(&file).as_ref() == Some(&binding.body)
                                && receipt.completed_by == self.grant.target.harness
                                && receipt.completion_root.as_ref() == Some(&proof.root)
                                && receipt.verification_ids
                                    == std::slice::from_ref(&proof.verification)
                                && receipt.evidence == proof.evidence,
                            "completion proof changed for {id}"
                        );
                        let revision = plans::revision(dir, id).map_err(anyhow::Error::msg)?;
                        if step.completed.is_none() {
                            step.completion_revision = Some(revision);
                            step.completed = step.finishing.take();
                        } else {
                            ensure!(
                                step.completion_revision.as_ref() == Some(&revision),
                                "completed plan metadata changed: {id}"
                            );
                        }
                        continue;
                    }
                    ensure!(step.completed.is_none(), "completed plan reopened: {id}");
                }
            }
            ensure!(
                pin(dir, id, &self.grant.target.harness)? == *binding,
                "scope or plan revision changed: {id}"
            );
        }
        Ok(())
    }

    pub(super) fn ready(&self, selected: Option<&str>) -> Result<String> {
        let graph = plans::graph(&self.grant.target.checkout);
        let mut waiting = Vec::new();
        for (id, binding) in &self.grant.plans {
            if selected.is_some_and(|key| key != id)
                || self.steps.get(id).is_some_and(|s| s.completed.is_some())
            {
                continue;
            }
            let node = graph
                .nodes
                .iter()
                .find(|node| node.id == *id)
                .context("plan unavailable in current graph")?;
            ensure!(
                node.revision == binding.revision,
                "plan revision changed: {id}"
            );
            if node.readiness == "ready" && node.target_fork.is_none() {
                return Ok(id.clone());
            }
            let detail = node
                .blockers
                .first()
                .map(|b| format!("{} {}", b.code, b.detail))
                .unwrap_or_else(|| format!("{} fork {:?}", node.readiness, node.target_fork));
            waiting.push(format!("{id} {detail}"));
        }
        bail!("no eligible destination plan: {}", waiting.join(", "))
    }

    pub(super) fn advance(&mut self, id: &str, now: DateTime<Utc>) -> Result<()> {
        if self.state() == "completed" {
            self.queue("completed",format!("Work {id} completed. Inspect the retained command observations and roots with stateroot peer work status {id} --as {}",self.grant.source.address));
            return Ok(());
        }
        let Some(requested) = self.requested_at else {
            return Ok(());
        };
        let mut since = self.accepted_at.unwrap_or(requested);
        let mut milestone = "request".to_owned();
        if self.accepted_at.is_some() {
            if !self.steps.values().any(|s| s.completed.is_none()) {
                let plan = match self.ready(None) {
                    Ok(plan) => {
                        self.waiting = None;
                        plan
                    }
                    Err(e) => {
                        let detail = format!("{e:#}");
                        self.queue(&format!("waiting/{}",digest(&detail)?),format!("Work {id} waiting. {detail}. The service will check the dependency graph again."));
                        self.waiting = Some(detail);
                        return Ok(());
                    }
                };
                self.steps.insert(
                    plan.clone(),
                    Step {
                        offered_at: now,
                        started_at: None,
                        finishing: None,
                        completed: None,
                        completion_revision: None,
                    },
                );
                self.queue(&format!("ready/{plan}"), format!(
                    "A plan is ready. Revalidate and claim it with stateroot peer work start {id} {plan} --as {} --json. Follow only the returned scope. Resume an existing attempt without repeating effects. Report missing inputs with peer work block.",
                    self.grant.target.address
                ));
            }
            if let Some((key, s)) = self.steps.iter().find(|(_, s)| s.completed.is_none()) {
                since = s.started_at.unwrap_or(s.offered_at);
                milestone = format!("{key}/{}", self.state());
            }
        }
        if (now - since).num_minutes() >= i64::from(self.grant.stall_minutes) {
            self.queue(&format!("stalled/{milestone}"),format!(
                "Work {id} has no further recorded progress since {since} ({}). Inspect with stateroot peer work status {id} --as {}. Do not launch a duplicate.",
                self.state(),self.grant.source.address));
        }
        Ok(())
    }
}

// A large checkout may take minutes to snapshot. Keep revocation and
// status available, and admit the receipt only after reloading the grant.
pub(super) fn prepare_finish(
    ctx: &Ctx,
    id: &str,
    peer: &Peer,
    plan: &str,
    check: &str,
    evidence: &str,
) -> Result<Option<String>> {
    verify_caller(peer)?;
    let mut job = load(ctx, id)?;
    ensure!(
        job.grant.target.caller(ctx, peer),
        "not the assigned conversation"
    );
    if job.terminal() || job.blocker.is_some() || job.validate(ctx).is_err() {
        return Ok(None);
    }
    let step = job.steps.get(plan).context("plan was never offered")?;
    if step.completed.is_some() {
        return Ok(None);
    }
    let start = step.started_at.context("plan has no execution claim")?;
    ensure!(!evidence.trim().is_empty(), "supply completion evidence");
    job.ready(Some(plan))?;
    let observed = verification::validate(&ctx.cwd, plan, check).map_err(anyhow::Error::msg)?;
    let stamp = Uuid::parse_str(check.trim_start_matches("v_"))?
        .get_timestamp()
        .context("missing verification time")?;
    let (seconds, nanos) = stamp.to_unix();
    ensure!(
        observed.actor == job.grant.target.harness
            && observed.merge_attempt.is_none()
            && (seconds, nanos / 1_000_000)
                >= (start.timestamp() as u64, start.timestamp_subsec_millis()),
        "verification must be from this assignee after the claim"
    );
    let actor = &job.grant.target.harness;
    let root =
        match roots::snap_if_changed_explicit(&ctx.cwd, actor, "plan completion snapshot", None)? {
            roots::SnapOutcome::Unchanged { root } => root,
            roots::SnapOutcome::Created(manifest, _) => manifest.id,
        };
    Ok(Some(root))
}

pub(super) fn finish(
    ctx: &Ctx,
    id: &str,
    job: &mut Work,
    plan: &str,
    check: &str,
    evidence: &str,
    root: Option<String>,
) -> Result<()> {
    let step = job.steps.get_mut(plan).context("plan was never offered")?;
    if step.completed.is_some() {
        return Ok(());
    }
    let root =
        root.context("work changed while preparing completion; inspect the retained attempt")?;
    ensure!(
        roots::latest_root(&ctx.cwd)?.as_deref() == Some(root.as_str()),
        "completion snapshot moved; verify the current checkout"
    );
    let actor = &job.grant.target.harness;
    let proof = Proof {
        root: root.clone(),
        verification: check.into(),
        evidence: evidence.into(),
    };
    if let Some(old) = &step.finishing {
        ensure!(
            old.verification == check && old.evidence == evidence,
            "pending completion differs; inspect the original attempt"
        );
    }
    step.finishing = Some(proof);
    store(ctx, id, job)?;
    job.grant.check_endpoints(ctx)?;
    job.ready(Some(plan))?;
    plans::complete_at_revision(
        &ctx.cwd,
        plan,
        evidence,
        actor,
        Some(root),
        &[check.to_owned()],
        Some(&job.grant.plans[plan].revision),
    )
    .map_err(anyhow::Error::msg)?;
    stateroot_core::obligations::resolve_plan_closure(&ctx.cwd, plan, evidence, actor);
    job.validate(ctx)?;
    Ok(())
}

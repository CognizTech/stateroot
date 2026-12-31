//! Owner review and validation of the two registered endpoints and exact plan scopes.
use super::*;

impl Endpoint {
    pub(super) fn read(ctx: &Ctx, dir: &Path, address: &str) -> Result<Self> {
        let checkout = dir.canonicalize()?;
        let entry = config::lookup_project(&ctx.config_dir, &checkout)?
            .context("project is not registered in this profile")?;
        let mail = Mailbox::open(&checkout)?;
        ensure!(
            mail.project_id() == entry.project_id,
            "registered project identity changed"
        );
        let peer = mail.own(address, None)?;
        ensure!(
            peer.fork.is_none(),
            "use the registered project lead checkout"
        );
        let manifest =
            local_store::read_manifest(&checkout)?.context("project manifest missing")?;
        let owner = manifest["owner_user_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("project owner missing")?;
        Ok(Self {
            project: entry.project_id,
            checkout,
            owner: owner.into(),
            address: peer.address,
            session: peer.session,
            harness: peer.harness,
            registered_at: peer.registered_at,
        })
    }

    pub(super) fn check(&self, ctx: &Ctx) -> Result<()> {
        ensure!(
            &Self::read(ctx, &self.checkout, &self.address)? == self,
            "project or peer registration changed"
        );
        Ok(())
    }

    pub(super) fn caller(&self, ctx: &Ctx, peer: &Peer) -> bool {
        self.address == peer.address
            && self.session == peer.session
            && self.harness == peer.harness
            && ctx
                .cwd
                .canonicalize()
                .is_ok_and(|path| path == self.checkout)
    }
}

pub(super) fn pin(dir: &Path, id: &str, assignee: &str) -> Result<Pin> {
    let revision = plans::revision(dir, id).map_err(anyhow::Error::msg)?;
    let (meta, path) = plans::load(dir, id)
        .filter(|(p, _)| p.id == id)
        .context("exact plan unavailable")?;
    ensure!(
        matches!(meta.status.as_str(), "approved" | "active"),
        "plan {id} is {}. Destination approval required",
        meta.status
    );
    let body = plans::body_digest(&path).context("plan body unavailable")?;
    ensure!(
        meta.approved_digest.as_ref() == Some(&body),
        "plan {id} lacks current approval"
    );
    let exec = &meta
        .execution
        .context("declare the plan dependencies first")?
        .declaration;
    ensure!(exec.superseded_by.is_none(), "plan {id} superseded");
    if let Some(a) = &exec.assignment {
        ensure!(
            a.harness == assignee && a.fork.is_none() && a.dispatch.is_none(),
            "plan {id} already has an incompatible assignment or automatic dispatch"
        );
    }
    Ok(Pin { revision, body })
}

pub(super) fn grant(
    ctx: &Ctx,
    g: Grant,
    preview: bool,
    confirm: impl FnOnce(&str, &Value) -> Result<()>,
) -> Result<Value> {
    ensure!(
        g.source.project != g.target.project && g.source.owner == g.target.owner,
        "requires different projects of the same local owner"
    );
    ensure!(
        (&g.source.harness, &g.source.session) != (&g.target.harness, &g.target.session),
        "source and assignee are the same native conversation"
    );
    ensure!(
        !g.plans.is_empty() && !g.scope.trim().is_empty() && g.stall_minutes > 0,
        "missing approved plans, scope or stall interval"
    );
    let id = digest(&g)?;
    let mut bodies = BTreeMap::new();
    for (key, pinned) in &g.plans {
        let (meta, file) =
            plans::load(&g.target.checkout, key).context("destination plan missing")?;
        let bytes = fs::read(&file)?;
        ensure!(
            format!("{:x}", Sha256::digest(&bytes)) == pinned.body,
            "plan changed during review"
        );
        ensure!(
            pin(&g.target.checkout, key, &g.target.harness)? == *pinned,
            "plan changed during review: {key}"
        );
        bodies.insert(key.clone(),json!({"title":meta.title,"body":String::from_utf8(bytes)?,"declaration":meta.execution}));
    }
    let review = json!({"id":id,"binding":g,"approved_plans":bodies});
    if preview {
        return Ok(json!({"state":"preview","review":review}));
    }
    confirm(&id, &review)?;
    let dir = directory(ctx);
    fs::create_dir_all(&dir)?;
    let private = dir.canonicalize()?;
    ensure!(
        !private.starts_with(&g.source.checkout) && !private.starts_with(&g.target.checkout),
        "the grant store must be outside both project trees"
    );
    let _lock = safe_io::ResourceLock::acquire(dir.join("issue.lock"))?;
    g.check_endpoints(ctx)?;
    for (plan, p) in &g.plans {
        ensure!(
            pin(&g.target.checkout, plan, &g.target.harness)? == *p,
            "plan changed during confirmation: {plan}"
        );
    }
    for entry in fs::read_dir(&dir)? {
        let file = entry?.path();
        if file.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let key = file
            .file_stem()
            .and_then(|s| s.to_str())
            .context("invalid grant path")?;
        let old = load(ctx, key)?;
        if key == id {
            return old.report(&id);
        }
        if old.grant.target.project == g.target.project && !old.terminal() {
            ensure!(
                !old.grant.plans.keys().any(|p| g.plans.contains_key(p)),
                "an existing grant already covers this plan: {key}"
            );
        }
    }
    let mut work = Work {
        grant: g,
        authorized_at: Utc::now(),
        requested_at: None,
        accepted_at: None,
        revoked_at: None,
        steps: BTreeMap::new(),
        blocker: None,
        waiting: None,
        pending: BTreeMap::new(),
        sent: BTreeMap::new(),
    };
    work.queue("authorized",format!(
        "A local owner authorized work {id}. Inspect stateroot peer work status {id} --as {0} --json. Submit the exact request with stateroot peer work request {id} --as {0} if it matches your assignment.",
        work.grant.source.address));
    store(ctx, &id, &work)?;
    work.report(&id)
}

pub(super) fn confirm_owner(id: &str, review: &Value) -> Result<()> {
    use std::io::Write;
    ensure!(
        std::io::stdin().is_terminal() && std::io::stderr().is_terminal(),
        "owner confirmation requires a local terminal; use --preview for review"
    );
    eprintln!(
        "Review both projects, exact sessions, scope and approved plan text.\n{}",
        serde_json::to_string_pretty(review)?
    );
    eprint!(
        "Authorize this scope once by entering {} (empty cancels): ",
        &id[..12]
    );
    std::io::stderr().flush()?;
    let mut input = String::new();
    std::io::stdin().read_line(&mut input)?;
    ensure!(
        input.trim() == &id[..12],
        "owner did not confirm this binding"
    );
    Ok(())
}

impl Grant {
    pub(super) fn check_endpoints(&self, ctx: &Ctx) -> Result<()> {
        self.source.check(ctx).context("source no longer matches")?;
        self.target.check(ctx).context("assignee no longer matches")
    }
}

pub(super) fn verify_caller(peer: &Peer) -> Result<()> {
    // Reject an explicitly different native session even if it knows --as.
    let key = match peer.harness.as_str() {
        "codex" | "chatgpt-work" => "CODEX_THREAD_ID",
        "claude" => "CLAUDE_CODE_SESSION_ID",
        "cursor" => "CURSOR_CONVERSATION_ID",
        "codebuddy" | "workbuddy" => "CODEBUDDY_SESSION_ID",
        _ => return Ok(()),
    };
    if let Some(session) = std::env::var(key).ok().filter(|s| !s.is_empty()) {
        ensure!(
            peer.session == session,
            "native session does not match the peer"
        );
    }
    Ok(())
}

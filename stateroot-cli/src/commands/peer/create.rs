//! An interactive peer has a native conversation and no delegation outcome.
//! The opening message stays local until a hook from this launch supplies a
//! fresh native ID. Never pick the newest registration or resume a prior chat.
use crate::commands::{delegate, harness, Ctx};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use stateroot_core::{
    local_store, path_identity,
    peers::{DeliveryMode, Mailbox, Peer},
    roots, safe_io,
    skill_federation::{build_launch_argv_from_spec, normalize_harness},
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use uuid::Uuid;

const START: &str = "STATEROOT_PEER_START";
const RESUME_PROMPT: &str = "Continue this conversation and respond to the waiting StateRoot peer message from the session context. If missing, check your exact peer inbox once. Stay available for follow-ups.";
const PROMPT: &str = "Start an independent StateRoot conversation. Handle the opening peer message from your project context once. If missing, check your own StateRoot peer inbox once. Stay available for follow-ups.";

#[derive(Serialize, Deserialize)]
struct Launch {
    from: Peer,
    harness: String,
    checkout: PathBuf,
    fork: Option<String>,
    notify: bool,
    foreground: bool,
    message: String,
    state: String,
    reserved_at: Option<i64>,
    #[serde(default)]
    reopen: bool,
    // The public retry key alone must never select the receiving conversation.
    ticket: Option<String>,
    session: Option<String>,
    thread: Option<String>,
    socket: Option<PathBuf>,
    error: Option<String>,
}

impl Launch {
    // A terminal that never started cannot record failure itself. This
    // deadline covers host startup only, never sign-in or a running client.
    fn expired(&self) -> bool {
        self.state == "reserved"
            && self
                .reserved_at
                .is_some_and(|ts| chrono::Utc::now().timestamp().saturating_sub(ts) > 60)
    }

    fn read(mail: &Mailbox, id: Uuid) -> Result<Self> {
        let bytes = fs::read(mail.launch_path(id))
            .with_context(|| format!("no readable peer launch {id} in this project"))?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    fn save(&self, mail: &Mailbox, id: Uuid) -> Result<()> {
        safe_io::atomic_replace_json(&mail.launch_path(id), &serde_json::to_value(self)?)?;
        Ok(())
    }

    fn validate(&self, cwd: &Path) -> Result<()> {
        ensure!(
            path_identity::same_directory(&self.checkout, cwd)?
                && local_store::fork_context(cwd).map(|f| f.fork) == self.fork,
            "peer launch belongs to a different checkout"
        );
        if let Some(fork) = &self.fork {
            roots::validate_fork_execution(&roots::retained_storage_owner(cwd)?, fork, cwd)?;
        }
        Ok(())
    }
}

fn lock(mail: &Mailbox, id: Uuid) -> Result<safe_io::ResourceLock> {
    Ok(safe_io::ResourceLock::acquire(
        mail.launch_path(id).with_extension("lock"),
    )?)
}

fn host_guard(
    mail: &Mailbox,
    id: Uuid,
    item: &Launch,
) -> Result<Option<safe_io::ResourceMutationGuard>> {
    // Use the launch's own path for the lifetime guard. On DrvFs two
    // differently spelled dentries for the same file can have distinct
    // advisory-lock ownership. The host and all readers need one locator.
    let launch_mail = Mailbox::open(&item.checkout)?;
    ensure!(
        launch_mail.project_id() == mail.project_id(),
        "peer host guard belongs to another project"
    );
    Ok(safe_io::ResourceMutationGuard::acquire(
        launch_mail.launch_path(id).with_extension("host"),
    )?)
}

// Use the registry's executable resolution and interactive skill policy.
// Keep an interactive conversation with non-interactive tool approval.
// A delegation's print mode and exit contract do not apply.
pub(in crate::commands) fn native(id: &str) -> Result<Command> {
    let (access_args, prompt_flag): (&[&str], Option<&str>) = match id {
        // The same overrides apply to the private app server and its TUI.
        "codex" => (
            &[
                "-c",
                "approval_policy=\"never\"",
                "-c",
                "sandbox_mode=\"danger-full-access\"",
            ],
            None,
        ),
        "claude" | "codebuddy" => (&["--permission-mode", "bypassPermissions"], None),
        "pi" => (&["--approve"], None),
        "commandcode" => (&["--yolo", "--trust"], None),
        "gemini" => (
            &["--approval-mode", "yolo", "--sandbox=false"],
            Some("--prompt-interactive"),
        ),
        "opencode" => (&[], Some("--prompt")),
        _ => anyhow::bail!(
            "no independent launch adapter for {id}. Use peer ask for an existing session."
        ),
    };
    let (_, _, spec) = delegate::resolve(id)?;
    let argv =
        build_launch_argv_from_spec(&spec, None, &[], false).context("no interactive launcher")?;
    let mut command = Command::new(crate::commands::harness_cli::program(argv[0].as_ref()));
    crate::commands::harness_cli::configure_native(&mut command, id, false)?;
    command.args(&argv[1..]).args(access_args).args(prompt_flag);
    Ok(command)
}

pub(super) fn resume_supported(harness: &str) -> bool {
    matches!(
        harness,
        "codex" | "claude" | "commandcode" | "pi" | "codebuddy"
    )
}

fn resume_args(cmd: &mut Command, item: &Launch) -> Result<()> {
    if !item.reopen {
        return Ok(());
    }
    let session = item.session.as_deref().context("missing resume session")?;
    ensure!(
        resume_supported(&item.harness),
        "no exact native resume adapter"
    );
    ensure!(
        uuid::Uuid::parse_str(session).is_ok(),
        "no qualified exact native session id"
    );
    match item.harness.as_str() {
        "codex" => {
            cmd.args(["resume", session]);
        }
        "claude" | "codebuddy" => {
            cmd.args(["--resume", session]);
        }
        _ => {
            cmd.args(["--session", session]);
        }
    }
    Ok(())
}

fn terminal(id: Uuid, dir: &Path, search: Option<&std::ffi::OsStr>) -> Result<()> {
    let exe = std::env::current_exe()?;
    ensure!(
        exe.is_file(),
        "the running StateRoot executable was replaced. Restart the service"
    );
    #[cfg(unix)]
    let mut terminal = Command::new("tmux");
    #[cfg(windows)]
    let mut terminal = Command::new(exe);
    if let Some(path) = search {
        terminal.env("PATH", path);
    }
    #[cfg(unix)]
    {
        // Multiple argv entries select direct exec in tmux. A private server
        // also prevents inheriting a different session's launch environment.
        let status = terminal
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .current_dir(dir)
            .args([
                "-L",
                &socket(id),
                "-f",
                "/dev/null",
                "new-session",
                "-d",
                "-s",
                "peer",
                "--",
            ])
            .arg(exe)
            .args(["peer", "host-conversation", &id.to_string()])
            .status()
            .context("starting an independent terminal requires tmux or --foreground")?;
        ensure!(
            status.success(),
            "tmux could not open the peer terminal ({status})"
        );
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        terminal
            .current_dir(dir)
            .args(["peer", "host-conversation", &id.to_string()])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x00000010) // CREATE_NEW_CONSOLE
            .spawn()
            .context("opening independent peer console")?;
    }
    Ok(())
}

#[cfg(unix)]
fn socket(id: Uuid) -> String {
    format!("sr-{}", id.simple())
}

/// Runs in the new terminal. The ordinary harness launcher owns admission,
/// build storage and the checkout execution lease for the entire session.
pub(super) fn host(ctx: &Ctx, mail: &Mailbox, id: Uuid) -> Result<()> {
    let ticket = Uuid::new_v4().simple().to_string();
    let (mut item, _live) = {
        let _guard = lock(mail, id)?;
        let mut item = Launch::read(mail, id)?;
        ensure!(item.state == "reserved", "peer launch already started");
        ensure!(!item.expired(), "terminal launch reservation expired");
        if !item.reopen {
            item.checkout = path_identity::native_launch_directory(&item.checkout);
        }
        item.validate(&ctx.cwd)?;
        let live = host_guard(mail, id, &item)?
            .context("this conversation already has a terminal host")?;
        item.state = "starting".into();
        item.ticket = Some(ticket.clone());
        item.save(mail, id)?;
        (item, live)
    };
    let run = item.validate(&ctx.cwd).and_then(|()| {
        // The launcher can be invoked through a different spelling of this
        // same checkout. Resume from the recorded native path verbatim.
        let mut native_ctx = ctx.clone();
        native_ctx.cwd = item.checkout.clone();
        let ctx = &native_ctx;
        harness::with_execution(ctx, |env| {
            if item.harness == "codebuddy" && !item.reopen && native("codebuddy").is_err() {
                let launcher =
                    super::codebuddy::editor().context("CodeBuddy IDE 5+ launcher unavailable")?;
                return tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(async {
                        let mut client = super::codebuddy::Client::open(
                            &launcher,
                            super::codebuddy::workspace(&ctx.cwd),
                            env,
                        )
                        .await?;
                        let session = client
                            .new_session(super::codebuddy::workspace(&ctx.cwd))
                            .await?;
                        let peer = bind_launch(mail, &ctx.cwd, "codebuddy", &session, id, &ticket)?;
                        let launch = Launch::read(mail, id)?;
                        let thread = launch.thread.context("opening message unavailable")?;
                        let message = mail.thread(&thread)?.question.message;
                        client.deliver(mail, &peer, &message).await
                    })
                });
            }
            let mut cmd = native(&item.harness)?;
            let prompt = if item.reopen { RESUME_PROMPT } else { PROMPT };
            cmd.env(START, format!("{id}:{ticket}")).envs(env);
            // Native agents launched by another agent must not inherit its
            // thread identity. Keep user-configured settings and credentials.
            for key in ["CODEX_THREAD_ID", "CLAUDE_CODE_SESSION_ID", "CLAUDECODE"] {
                cmd.env_remove(key);
            }
            #[cfg(windows)]
            if !item.foreground {
                cmd.stdin(fs::File::open("CONIN$")?)
                    .stdout(fs::OpenOptions::new().write(true).open("CONOUT$")?)
                    .stderr(fs::OpenOptions::new().write(true).open("CONOUT$")?);
            }
            #[cfg(unix)]
            if item.harness == "codex" {
                // One private native server per new conversation. A pre-existing
                // daemon would inherit the wrong environment and session owner.
                cmd.arg("app-server")
                    .current_dir(&ctx.cwd)
                    .env("PWD", &ctx.cwd);
                // Several due conversations may cold-start together. Only
                // this new host waits for startup, never the service sweep.
                let (_dir, socket, mut server) = tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(
                        crate::commands::peer_codex::start_server(
                            cmd.into(),
                            Duration::from_secs(30),
                        ),
                    )
                })?;
                {
                    let _guard = lock(mail, id)?;
                    item.socket = Some(socket.clone());
                    item.save(mail, id)?;
                }
                let mut tui = native("codex")?;
                tui.env_remove("CODEX_THREAD_ID")
                    .arg("--remote")
                    .arg(format!("unix://{}", socket.display()));
                resume_args(&mut tui, &item)?;
                tui.arg(prompt);
                let result = harness::launch(ctx, &item.harness, &mut tui);
                let _ = server.start_kill();
                return result;
            }
            #[cfg(windows)]
            if item.harness == "codex" {
                cmd.arg("--no-daemon");
            }
            resume_args(&mut cmd, &item)?;
            harness::launch(ctx, &item.harness, cmd.arg(prompt))
        })
    });
    let _guard = lock(mail, id)?;
    item = Launch::read(mail, id)?;
    item.ticket = None;
    let registered = item.state == "registered";
    item.state = if run.is_ok() && registered {
        "exited"
    } else {
        "failed"
    }
    .into();
    item.error = run.as_ref().err().map(|e| format!("{e:#}"));
    if !registered && item.error.is_none() {
        item.error =
            Some("harness exited before registration; check StateRoot hook installation".into());
    }
    item.save(mail, id)?;
    run?;
    ensure!(registered, "harness exited before registration");
    Ok(())
}

/// Invoked by a real hook or the managed receiver's own peer join.
pub(crate) fn register(mail: &Mailbox, dir: &Path, harness: &str, session: &str) -> Result<Peer> {
    let launch = std::env::var(START).ok();
    let Some((id, ticket)) = launch
        .as_deref()
        .and_then(|v| v.split_once(':'))
        .and_then(|(key, ticket)| Some((Uuid::parse_str(key).ok()?, ticket)))
    else {
        return Ok(mail.join(harness, session)?);
    };
    bind_launch(mail, dir, harness, session, id, ticket)
}

fn bind_launch(
    mail: &Mailbox,
    dir: &Path,
    harness: &str,
    session: &str,
    id: Uuid,
    ticket: &str,
) -> Result<Peer> {
    // Once bound, subsequent hooks only need the ordinary peer registration.
    if !mail.launch_path(id).is_file() || Launch::read(mail, id)?.state != "starting" {
        return Ok(mail.join(harness, session)?);
    }
    let _guard = lock(mail, id)?;
    let mut item = Launch::read(mail, id)?;
    if item.state != "starting"
        || item.ticket.as_deref() != Some(ticket)
        || item.harness != normalize_harness(harness)
    {
        return Ok(mail.join(harness, session)?);
    }
    item.validate(dir)?;
    ensure!(
        host_guard(mail, id, &item)?.is_none(),
        "this launch no longer has a terminal host"
    );
    if let Some(expected) = &item.session {
        ensure!(
            expected == session,
            "launch already bound to another native conversation"
        );
    } else {
        ensure!(
            !mail
                .peers()?
                .iter()
                .any(|p| p.harness == item.harness && p.session == session),
            "refusing to deliver a new conversation to an existing session"
        );
        item.session = Some(session.into());
        item.save(mail, id)?;
    }
    let target = mail.join(harness, session)?;
    if let Some(socket) = &item.socket {
        mail.bind_codex_socket(&target.address, socket)?;
    }
    if item.reopen {
        let thread = item
            .thread
            .as_deref()
            .context("missing retained exchange")?;
        let exchange = mail.thread(thread)?;
        ensure!(
            exchange.question.message.to == target.address
                || exchange
                    .reply
                    .as_ref()
                    .is_some_and(|r| r.message.to == target.address),
            "retained exchange targets another conversation"
        );
        item.ticket = None;
        item.state = "registered".into();
        item.save(mail, id)?;
        if let Err(error) = super::reopen::managed(mail, &target, id, dir) {
            tracing::debug!("resume route unavailable: {error:#}");
        }
        return Ok(target);
    }
    let source = Mailbox::open(&mail.checkout(&item.from)?)?;
    let msg = if let Some(schedule) = item
        .from
        .session
        .strip_prefix("schedule/")
        .filter(|_| item.from.harness == "stateroot" && item.notify)
    {
        source.schedule_notice(schedule, &target.address, &item.message, id)?
    } else {
        source.start(
            &item.from,
            &target.address,
            &item.message,
            id,
            DeliveryMode::Followup,
            item.notify,
        )?
    };
    item.thread = Some(msg.thread);
    // The exchange now owns the only copy of the opening text.
    item.message.clear();
    item.ticket = None;
    item.state = "registered".into();
    item.save(mail, id)?;
    if let Err(error) = super::reopen::managed(mail, &target, id, dir) {
        tracing::debug!("resume route unavailable: {error:#}");
    }
    Ok(target)
}

pub(in crate::commands) fn status(mail: &Mailbox, id: Uuid) -> Result<(Value, String)> {
    let mut item = Launch::read(mail, id)?;
    if item.expired() {
        item.state = "interrupted".into();
        item.error =
            Some("The terminal host never started. Check the launcher and service.".into());
    } else if matches!(item.state.as_str(), "starting" | "registered")
        && host_guard(mail, id, &item)?.is_some()
    {
        item = Launch::read(mail, id)?;
        if matches!(item.state.as_str(), "starting" | "registered") {
            item.state = "interrupted".into();
            item.error = Some("The terminal host exited without recording a final status. Check the native conversation before creating another.".into());
        }
    }
    let mut data = json!({"request_id":id.to_string(),"state":item.state,"harness":item.harness,
        "fork":item.fork,"checkout":item.checkout,"thread":item.thread,"error":item.error});
    let mut text = format!("Peer launch {id} {} ({})", item.state, item.harness);
    if let Some(thread) = &item.thread {
        let exchange = mail.thread(thread)?;
        let peer = if item.reopen {
            let dest = exchange
                .reply
                .as_ref()
                .filter(|r| r.message.from.address == item.from.address)
                .map(|r| r.message.to.as_str())
                .unwrap_or(&exchange.question.message.to);
            mail.resolve_recipient(dest)?
        } else {
            mail.resolve_recipient(&exchange.question.message.to)?
        };
        let delivery = if item.reopen {
            exchange
                .reply
                .as_ref()
                .filter(|r| r.message.to == peer.address)
                .map_or(exchange.question.state, |r| r.state)
        } else if exchange.reply.is_some() {
            "answered"
        } else {
            exchange.question.state
        };
        text.push_str(&format!(
            "\nPeer {} · session {}\nExchange {} ({})",
            peer.address, peer.session, thread, delivery
        ));
        data["peer"] = json!(peer);
        data["delivery_state"] = json!(delivery);
    }
    if let Some(err) = item.error {
        text.push_str(&format!("\n{err}"));
    } else if item.thread.is_none() {
        text.push_str(&format!(
            "\nWaiting for native registration. Inspect with stateroot peer status {id}"
        ));
    }
    #[cfg(unix)]
    if !item.foreground && matches!(item.state.as_str(), "reserved" | "starting" | "registered") {
        let attach = format!("tmux -L {} attach -t peer", socket(id));
        text.push_str(&format!("\nJoin the terminal with {attach}"));
        data["attach"] = json!(attach);
    }
    Ok((data, text))
}

pub(super) async fn start(
    ctx: &Ctx,
    mail: &Mailbox,
    from: Peer,
    args: crate::cli::CreatePeer,
) -> Result<(Value, String)> {
    let id = args.request_id.unwrap_or_else(Uuid::now_v7);
    let foreground = args.foreground;
    let result = launch(ctx, mail, from, args, id, None)?;
    if foreground || result.0["thread"].is_string() {
        return Ok(result);
    }
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let current = Launch::read(mail, id)?;
        if current.thread.is_some() || current.state == "failed" {
            break;
        }
    }
    status(mail, id)
}

/// The service returns immediately after terminal admission so that a slow
/// native sign-in cannot hold up other projects or service heartbeats.
pub(in crate::commands) fn launch(
    ctx: &Ctx,
    mail: &Mailbox,
    from: Peer,
    args: crate::cli::CreatePeer,
    id: Uuid,
    search: Option<&std::ffi::OsStr>,
) -> Result<(Value, String)> {
    ensure!(!args.message.trim().is_empty(), "a peer message needs text");
    let target = normalize_harness(&args.to);
    let fork = args.fork.or_else(|| from.fork.clone());
    let path = mail.launch_path(id);
    let checkout = {
        let _guard = lock(mail, id)?;
        if path.try_exists()? {
            let prior = Launch::read(mail, id)?;
            let original = match &prior.thread {
                Some(thread) => mail.thread(thread)?.question.message.text,
                None => prior.message,
            };
            ensure!(
                prior.from.address == from.address
                    && prior.harness == target
                    && original == args.message
                    && prior.notify == args.notify
                    && prior.fork == fork
                    && prior.foreground == args.foreground,
                "this request id belongs to another peer launch"
            );
            return status(mail, id);
        }
        if search.is_none() && !(target == "codebuddy" && super::codebuddy::editor().is_some()) {
            native(&target).with_context(|| if target=="codebuddy" {
                "Install CodeBuddy Code CLI or CodeBuddy IDE 5+ with ACP, or open this project and receive the handoff in an existing conversation".to_owned()
            } else {format!("launching {target}")})?;
        }
        let dir = if fork == from.fork {
            ctx.cwd.clone()
        } else {
            let owner = roots::retained_storage_owner(&ctx.cwd)?;
            roots::registered_worktree_path(&owner, fork.as_deref().unwrap())
                .context("unknown fork or no live worktree")?
        };
        let item = Launch {
            from,
            harness: target,
            checkout: dir.clone(),
            fork,
            notify: args.notify,
            foreground: args.foreground,
            message: args.message,
            state: "reserved".into(),
            reserved_at: Some(chrono::Utc::now().timestamp()),
            reopen: false,
            ticket: None,
            session: None,
            thread: None,
            socket: None,
            error: None,
        };
        item.validate(&dir)?;
        ensure!(
            Mailbox::open(&dir)?.project_id() == mail.project_id(),
            "peer launch crosses project boundary"
        );
        item.save(mail, id)?;
        dir
    };
    if args.foreground {
        let mut target = ctx.clone();
        target.cwd = checkout;
        host(&target, mail, id)?;
    } else {
        if let Err(error) = terminal(id, &checkout, search) {
            let _guard = lock(mail, id)?;
            let mut item = Launch::read(mail, id)?;
            if item.state == "reserved" {
                item.error = Some(format!("{error:#}"));
                item.state = "failed".into();
                item.save(mail, id)?;
            }
            return Err(error.context(format!("launch {id}")));
        }
    }
    status(mail, id)
}

/// Reuse only a live conversation previously opened by this very schedule.
pub(in crate::commands) fn owned_peer(
    mail: &Mailbox,
    schedule: &str,
    launch: Uuid,
) -> Result<Option<Peer>> {
    let item = Launch::read(mail, launch)?;
    ensure!(
        item.from.address == mail.scheduler(schedule).address,
        "foreign scheduled launch"
    );
    let live = item.state == "registered" && host_guard(mail, launch, &item)?.is_none();
    let Some(thread) = item.thread.as_deref() else {
        return Ok(None);
    };
    let exchange = mail.thread(thread)?;
    let peer = mail.resolve_recipient(&exchange.question.message.to)?;
    Ok((live || super::reopen::retained(mail, &peer)?).then_some(peer))
}

// Retain the original exchange and expect its registered receiving session.
pub(super) fn reserve_reopen(
    mail: &Mailbox,
    peer: &Peer,
    msg: &stateroot_core::peers::Message,
    id: Uuid,
    checkout: &Path,
) -> Result<()> {
    let item = Launch {
        from: msg.from.clone(),
        harness: peer.harness.clone(),
        checkout: checkout.to_owned(),
        fork: peer.fork.clone(),
        notify: msg.one_way,
        foreground: false,
        message: String::new(),
        state: "reserved".into(),
        reserved_at: Some(chrono::Utc::now().timestamp()),
        reopen: true,
        ticket: None,
        session: Some(peer.session.clone()),
        thread: Some(msg.thread.clone()),
        socket: None,
        error: None,
    };
    item.validate(checkout)?;
    item.save(mail, id)
}

pub(super) fn start_reopen(
    mail: &Mailbox,
    id: Uuid,
    checkout: &Path,
    search: Option<&std::ffi::OsStr>,
) -> Result<()> {
    if let Err(error) = terminal(id, checkout, search) {
        let _guard = lock(mail, id)?;
        let mut item = Launch::read(mail, id)?;
        if item.state == "reserved" {
            item.state = "failed".into();
            item.error = Some(format!("{error:#}"));
            item.save(mail, id)?;
        }
        return Err(error);
    }
    Ok(())
}

/// Only a normally exited host establishes a closed managed conversation.
/// An interrupted host may have left its native child running.
pub(super) fn ended(mail: &Mailbox, id: Uuid, peer: &Peer) -> Result<bool> {
    let item = Launch::read(mail, id)?;
    Ok(
        (item.state == "exited" || (item.reopen && (item.state == "failed" || item.expired())))
            && item.harness == peer.harness
            && item.session.as_deref() == Some(&peer.session)
            && item.fork == peer.fork
            && host_guard(mail, id, &item)?.is_some(),
    )
}

// A cold startup may have older pending mail. Present the exchange that
// caused the relaunch first, leaving the other messages in the same inbox.
pub(in crate::commands) fn opening_exchange(mail: &Mailbox, peer: &Peer) -> Option<String> {
    let start = std::env::var(START).ok()?;
    let (id, _) = start.split_once(':')?;
    let item = Launch::read(mail, Uuid::parse_str(id).ok()?).ok()?;
    (item.reopen
        && item.state == "registered"
        && item.session.as_deref() == Some(&peer.session)
        && item.harness == peer.harness
        && item.fork == peer.fork)
        .then_some(item.thread)
        .flatten()
}

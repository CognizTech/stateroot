//! `stateroot` — the local-first StateRoot binary.
//!
//! Every command runs offline against the local `.stateroot/` store, the
//! harnesses on the machine, and the lifted federation engines. There is no
//! server anywhere in this variant.

mod cli;
mod commands;
mod telemetry;
#[cfg(test)]
mod test_env;

use clap::Parser;
use tracing_subscriber::EnvFilter;

use cli::{
    Command, EditorAction, ExtAction, HandoffAction, HarnessAction, LearnAction, LearningsAction,
    McpAction, MemoryAction, ObservationsAction, PlanAction, ProposalsAction, RulesAction,
    ServiceAction, SessionAction, SkillAction, SoulAction, TodoAction, WikiAction,
};
use commands::Ctx;

fn main() -> anyhow::Result<()> {
    // One bridge per stdio server. Do not multiply the machine's CPU count
    // by the number of connected servers in idle Tokio worker threads.
    let bridge = std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "mcp-proxy" || arg == "mcp-stdio");
    let mut runtime = if bridge {
        tokio::runtime::Builder::new_current_thread()
    } else {
        tokio::runtime::Builder::new_multi_thread()
    };
    runtime.enable_all().build()?.block_on(Box::pin(dispatch()))
}

async fn dispatch() -> anyhow::Result<()> {
    let default_level = if cfg!(debug_assertions) {
        "stateroot=info,warn"
    } else {
        "warn"
    };
    let filter =
        EnvFilter::try_from_env("STATEROOT_LOG").unwrap_or_else(|_| EnvFilter::new(default_level));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();

    let dot_request = std::env::args_os().nth(1).is_some_and(|arg| arg == "dot");
    let cli = match cli::Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            // `--version` / `--help` short-circuit here before any command
            // dispatch — and for a fresh manual install `--version` is often
            // the first (and only) command run, so the install acquisition
            // event must be spooled on this path too or those installs never
            // count. The detached drain delivers it (durable, retried).
            if !dot_request
                && matches!(
                    err.kind(),
                    clap::error::ErrorKind::DisplayVersion | clap::error::ErrorKind::DisplayHelp
                )
            {
                if let Ok(ctx) = Ctx::load() {
                    telemetry::observe_install(&ctx.config_dir, cli::BUILD_VERSION);
                    telemetry::kick_drain(&ctx);
                }
            }
            err.exit();
        }
    };
    // Dot selects its project before dispatch; the native integration uses the
    // ordinary workflow, while explicit portable mode remains isolated.
    if let Command::Dot(args) = &cli.command {
        return commands::dot::run(args);
    }
    #[cfg(unix)]
    if let Command::Peer(cli::PeerArgs {
        action: cli::PeerAction::CodexHost { codex, args },
        ..
    }) = &cli.command
    {
        return commands::peer_codex::host(codex, args).await;
    }
    if let Command::Delegate(args) = &cli.command {
        if let Some(cli::DelegateAction::Targets { json }) = args.action {
            return commands::delegate::targets(json);
        }
    }
    // Plugin processes start inside the package, not in the user's project.
    // Resolve the bound checkout before any active-harness or update effects.
    if let Command::Plugin(action) = &cli.command {
        return commands::plugin::run(action, cli.project.as_deref()).await;
    }
    if let Some(project) = &cli.project {
        std::env::set_current_dir(project)
            .map_err(|err| anyhow::anyhow!("cannot select project {}: {err}", project.display()))?;
    }
    let mut ctx = Ctx::load()?;
    if cli.project.is_some() {
        ctx.cwd = std::env::current_dir()?;
    }
    if let Command::Resume(args) = &cli.command {
        if let Some(id) = args.continuation.as_deref() {
            return commands::hook_context::read_page(&ctx, id, args.page.unwrap_or(1) as usize);
        }
    }
    if let Command::McpProxy {
        server, command, ..
    } = &cli.command
    {
        return commands::mcp_proxy::run(&ctx, server, command).await;
    }
    let scheduled = matches!(&cli.command, Command::Schedule(_));
    let actor = cli
        .actor
        .as_deref()
        .map(commands::active_harness::canonical_id)
        .transpose()?;
    // A conversation lookup may run from another checkout of the project.
    // Reading its inbox is not evidence that the target harness is active here.
    let lookup = matches!(
        &cli.command,
        Command::Peer(cli::PeerArgs {
            action: cli::PeerAction::Inbox {
                session: Some(_),
                ..
            },
            ..
        })
    );
    if let Some(actor) = actor.as_ref().filter(|_| !lookup) {
        if stateroot_core::local_store::is_stateroot_dir(&ctx.cwd) {
            commands::active_harness::record(&ctx.cwd, actor)?;
        }
    }

    // Anonymous acquisition telemetry: one `install_observed` spooled per
    // version change per machine — local-only append, detached drain kicks
    // after the command completes (never on hooks). Opt out with
    // STATEROOT_NO_PING=1; dev builds never emit.
    telemetry::observe_install(&ctx.config_dir, cli::BUILD_VERSION);

    // The updater runs only on user-facing entrypoints — never on hook or
    // mcp-stdio (harness event flows must stay fast) and never on
    // self-update itself.
    let update_allowed = !matches!(
        &cli.command,
        cli::Command::Hook(_)
            | cli::Command::Peer(_)
            | cli::Command::McpStdio
            | cli::Command::SelfUpdate { .. }
            | cli::Command::Synthesize { .. }
            | cli::Command::Uninstall { .. }
            | cli::Command::Editor(_)
            | cli::Command::External(_)
            | cli::Command::Service(_)
            | cli::Command::DrainFinalize
            | cli::Command::DrainTelemetry
            | cli::Command::TelemetryIdentity { .. }
    );

    let polled_view = match &cli.command {
        Command::Delegate(args) => matches!(
            args.action,
            Some(cli::DelegateAction::List { .. } | cli::DelegateAction::Status { .. })
        ),
        Command::Log(_) | Command::Resume(_) => true,
        _ => false,
    };

    match cli.command {
        Command::Plugin(_) | Command::Dot(_) => unreachable!("dot dispatched before host context"),
        Command::Init(args) => commands::init::run(&ctx, args).await?,
        Command::Remove(args) => {
            commands::remove::run(&ctx, args.yes, args.dry_run, args.full).await?
        }
        Command::Import(args) => {
            commands::import::run(
                &ctx,
                &commands::import::ImportOptions {
                    harness: args.harness,
                    since: args.since,
                    dry_run: args.dry_run,
                    quiet: false,
                },
            )
            .await?;
        }
        Command::Peer(args) => commands::peer::run(&ctx, args, actor.as_deref()).await?,
        Command::Session(args) => match args.action {
            SessionAction::Sync { harness } => commands::session::sync(&ctx, harness.as_deref())?,
            SessionAction::List { harness } => commands::session::list(&ctx, harness.as_deref())?,
            SessionAction::Show { id, operation_id } => {
                commands::session::show(&ctx, &id, operation_id.as_deref())?
            }
            SessionAction::Transfer {
                id,
                to,
                dry_run,
                archive,
                operation_id,
            } => commands::session::transfer(
                &ctx,
                &id,
                &to,
                dry_run,
                archive.as_deref(),
                operation_id.as_deref(),
            )?,
            SessionAction::Restore {
                archive,
                operation_id,
                home,
            } => commands::session::restore(&ctx, &archive, &operation_id, home.as_deref())?,
            SessionAction::Purge { id, harness, yes } => {
                commands::session::purge(&ctx, &id, harness.as_deref(), yes)?
            }
        },
        Command::Plan(args) => match args.action {
            PlanAction::Advance => commands::plan::advance(&ctx).await?,
            PlanAction::Graph { json } => commands::plan::graph(&ctx, false, json)?,
            PlanAction::Ready { json } => commands::plan::graph(&ctx, true, json)?,
            PlanAction::Declare { id, revision } => {
                commands::plan::declare(&ctx, &id, &revision, actor.as_deref())?
            }
            PlanAction::AcceptSource {
                id,
                prerequisite,
                revision,
                evidence,
            } => commands::plan::accept_source(
                &ctx,
                &id,
                &prerequisite,
                &revision,
                &evidence,
                actor.as_deref(),
            )?,
            PlanAction::Record {
                file,
                stdin,
                title,
                from,
            } => commands::plan::record(
                &ctx,
                file.as_deref(),
                stdin,
                title.as_deref(),
                from.as_deref().or(actor.as_deref()),
            )?,
            PlanAction::List => commands::plan::list(&ctx)?,
            PlanAction::Show { id } => commands::plan::show(&ctx, &id)?,
            PlanAction::Approve { id } => commands::plan::approve(&ctx, &id)?,
            PlanAction::Activate { id } => commands::plan::activate(&ctx, &id)?,
            PlanAction::Verify { id, command } => {
                let code = commands::plan::verify(&ctx, &id, &command, actor.as_deref())?;
                if code != 0 {
                    std::process::exit(code);
                }
            }
            PlanAction::Done {
                id,
                evidence,
                from,
                verification,
            } => {
                if verification.is_empty() {
                    commands::plan::done(
                        &ctx,
                        &id,
                        &evidence,
                        from.as_deref().or(actor.as_deref()),
                    )?
                } else {
                    commands::plan::done_with_verification(
                        &ctx,
                        &id,
                        &evidence,
                        from.as_deref().or(actor.as_deref()),
                        &verification,
                    )?
                }
            }
            PlanAction::Abandon { id } => commands::plan::abandon(&ctx, &id)?,
            PlanAction::Sync => commands::plan::sync(&ctx)?,
        },
        Command::Todo(args) => match args.action {
            TodoAction::List { harness } => commands::todo::list(&ctx, harness.as_deref())?,
        },
        Command::Resume(args) => {
            commands::resume::run(
                &ctx,
                args.harness.as_deref().or(actor.as_deref()),
                args.no_accept,
                args.force,
                args.deterministic,
                args.session.as_deref(),
                args.prompt_stdin,
            )
            .await?
        }
        Command::Checkpoint(args) => commands::checkpoint::run_with_actor(
            &ctx,
            &args.note,
            &args.files,
            actor.as_deref().unwrap_or_else(|| {
                if stateroot_core::harness_install::registry::codex_work() {
                    "chatgpt-work"
                } else {
                    commands::checkpoint::LOCAL_HARNESS
                }
            }),
        )?,
        Command::Handoff(args) => match args.action {
            HandoffAction::Inspect {
                job,
                summary,
                worker_recovery,
                write_lock,
            } => {
                commands::handoff::inspect(
                    &ctx,
                    job.as_deref(),
                    summary,
                    worker_recovery.as_deref(),
                    write_lock,
                )?;
            }
            HandoffAction::Write(args) => {
                let flags = commands::handoff::HandoffWriteFlags {
                    plan: args.plan.as_deref(),
                    no_plan: args.no_plan,
                    objective: args.objective.as_deref(),
                    task: args.task.as_deref(),
                    context_summary: args.context_summary.as_deref(),
                    next: &args.next,
                    decisions: &args.decision,
                    failures: &args.failure,
                    failed_approaches: &args.failed_approach,
                    context_only: &args.context_only,
                    worktree: args.worktree.as_deref(),
                };
                commands::handoff::write(
                    &ctx,
                    args.from.as_deref().or(actor.as_deref()),
                    args.to.as_deref(),
                    args.note.as_deref(),
                    args.input.as_deref(),
                    &flags,
                )
                .await?
            }
            HandoffAction::List => commands::handoff::list(&ctx).await?,
            HandoffAction::Show { seq, id } => {
                commands::handoff::show(&ctx, seq, id.as_deref()).await?
            }
            HandoffAction::Accept {
                by,
                operation_id,
                force,
            } => commands::handoff::accept(&ctx, &by, operation_id.as_deref(), force).await?,
            HandoffAction::Finalize { from } => {
                commands::handoff::finalize(&ctx, from.as_deref().or(actor.as_deref())).await?
            }
            HandoffAction::Repair {
                write_lock,
                writers_stopped,
            } => commands::handoff::repair(&ctx, write_lock.as_deref(), writers_stopped).await?,
            HandoffAction::RecoverWorker {
                expected_owner,
                writers_stopped,
                reason,
            } => {
                anyhow::ensure!(
                    writers_stopped,
                    "all writers must be stopped before explicit worker recovery"
                );
                commands::handoff::recover_worker(
                    &ctx,
                    &expected_owner,
                    &reason,
                    actor.as_deref().unwrap_or("cli"),
                )?;
            }
            HandoffAction::Retire { job, reason } => commands::handoff::retire_job(
                &ctx,
                &job,
                &reason,
                actor.as_deref().unwrap_or("cli"),
            )?,
            HandoffAction::Recover { job, transcript } => {
                commands::handoff::recover(&ctx, &job, transcript.as_deref()).await?
            }
        },
        Command::Snap(args) => commands::roots::snap(
            &ctx,
            args.reason.as_deref(),
            args.harness.as_deref().or(actor.as_deref()),
            args.expected_tip.as_deref(),
        )?,
        Command::Log(args) => commands::roots::log(
            &ctx,
            args.json,
            args.limit.map(usize::from),
            args.offset,
            args.roots_only,
        )?,
        Command::Show {
            hash,
            fidelity,
            json,
        } => commands::roots::show(&ctx, &hash, fidelity, json)?,
        Command::Diff(args) => commands::roots::diff(&ctx, &args.from, &args.to, args.content)?,
        Command::Compare(args) => commands::roots::compare(&ctx, &args.a, &args.b)?,
        Command::Revert(args) => {
            commands::roots::revert(&ctx, &args.root, args.yes, args.expected_tip.as_deref())?
        }
        Command::Fork(args) => {
            if let Some(name) = &args.migrate_output {
                commands::roots::migrate_output(
                    &ctx,
                    name,
                    args.migration_relative.as_deref(),
                    args.migration_input.as_deref(),
                    args.json,
                )?;
            } else if args.park.is_some() || args.reopen.is_some() || args.inspect.is_some() {
                commands::roots::fork_lifecycle(
                    &ctx,
                    args.park.as_deref(),
                    args.reopen.as_deref(),
                    args.inspect.as_deref(),
                    args.worktree.as_deref(),
                    args.plan.as_deref(),
                    args.json,
                )
                .await?;
            } else if args.cleanup {
                commands::roots::cleanup_fork_refs(&ctx, args.apply, args.json)?;
            } else {
                anyhow::ensure!(
                    !args.json,
                    "fork --json requires --cleanup, --park, --reopen or --inspect"
                );
                commands::roots::fork(
                    &ctx,
                    args.root
                        .as_deref()
                        .expect("clap requires root unless cleanup"),
                    args.name.as_deref().or(args.branch.as_deref()),
                    args.worktree.as_deref(),
                    args.plan.as_deref(),
                )?;
            }
        }
        Command::Exchange(args) => commands::state_exchange::run(&ctx, args).await?,
        Command::Merge(args) => {
            if args.cleanup {
                commands::roots::prepare_retirements(&ctx, &args.forks).await?;
            }
            commands::roots::merge(
                &ctx,
                &args.forks,
                args.json,
                &args.resolve_ours,
                &args.keep_main,
                args.cleanup,
                args.prepare,
                args.continue_attempt.as_deref(),
                args.stage.as_deref(),
                args.status.as_deref(),
                args.abort.as_deref(),
                &args.evidence,
                &args.verification,
            )?;
        }
        Command::Receipt { id, json } => commands::roots::receipt(&ctx, &id, json)?,
        Command::Status { json } => commands::status::run(&ctx, json)?,
        Command::Usage(args) => commands::usage::run(
            &ctx,
            stateroot_core::usage::UsageQuery {
                harness: args.harness,
                session: args.session,
                plan: args.plan,
                delegation: args.delegation,
                exchange: args.exchange,
                limit: args.limit,
                offset: args.offset,
                input_rate: args.input_rate,
                cached_input_rate: args.cached_input_rate,
                output_rate: args.output_rate,
            },
            args.json,
        )?,
        Command::Schedule(args) | Command::Obligation(args) => {
            Box::pin(commands::obligation::run(
                ctx.clone(),
                *args,
                scheduled,
                actor.as_deref(),
            ))
            .await?
        }
        Command::Service(args) => match args.action {
            ServiceAction::Install => commands::service::install(&ctx)?,
            ServiceAction::Remove => commands::service::remove(&ctx)?,
            ServiceAction::Start => commands::service::start(&ctx)?,
            ServiceAction::Stop => commands::service::stop(&ctx)?,
            ServiceAction::Restart => commands::service::restart(&ctx)?,
            ServiceAction::Status { json } => commands::service::status(&ctx, json)?,
            ServiceAction::Run => commands::service::run_resident(&ctx).await?,
        },
        Command::Projects { json, prune } => commands::projects::run(&ctx, json, prune)?,
        Command::Doctor {
            json,
            harness,
            session,
        } => {
            let code =
                commands::doctor::run(&ctx, json, harness.as_deref(), session.as_deref()).await?;
            if code != 0 {
                std::process::exit(code);
            }
        }
        Command::Hook(args) => {
            let code = commands::hook::run(&ctx, &args.event, &args.harness).await?;
            if code != 0 {
                std::process::exit(code as i32);
            }
        }
        Command::Install { json } => commands::install::install(&ctx, json).await?,
        Command::Editor(args) => match args.action {
            EditorAction::Status => commands::editor_extensions::status(&ctx).await?,
            EditorAction::Reconcile => {
                let code = commands::editor_extensions::reconcile(&ctx).await?;
                if code != 0 {
                    std::process::exit(code);
                }
            }
        },
        Command::Harness(args) => match args.action {
            HarnessAction::Run {
                harness,
                objective,
                skills,
                ambient_skills,
                dry_run,
            } => commands::harness::run(
                &ctx,
                &harness,
                objective.as_deref(),
                &skills,
                ambient_skills,
                dry_run,
            )?,
        },
        Command::Uninstall {
            purge,
            yes,
            msi_cleanup,
        } => commands::uninstall::run(&ctx, purge, yes, msi_cleanup)?,
        Command::Delegate(args) => {
            let code = commands::delegate::run(&ctx, &args).await?;
            if code != 0 {
                std::process::exit(code);
            }
        }
        Command::Setup(args) => {
            commands::setup::run(
                ctx.clone(),
                commands::setup::WizardOptions {
                    only: args.only,
                    depth: commands::setup::DepthChoice::Full,
                    dry_run: args.dry_run,
                    yes: args.yes,
                    config_file: args.config,
                },
            )
            .await?
        }
        Command::Soul(args) => match args.action {
            SoulAction::Show { harness } => commands::soul::show(&ctx, harness.as_deref())?,
            SoulAction::Edit => commands::soul::edit(&ctx)?,
            SoulAction::Import { from } => commands::soul::import(&ctx, &from)?,
            SoulAction::Generate { apply, yes } => commands::soul::generate(&ctx, yes, apply)?,
            SoulAction::Propose {
                file,
                stdin,
                rationale,
            } => commands::soul::propose(
                &ctx,
                file.as_deref().map(|p| p.to_str().unwrap_or("")),
                stdin,
                rationale.as_deref(),
            )?,
            SoulAction::Sync {
                dry_run,
                accept_theirs,
                accept_mine,
            } => commands::soul::sync(
                &ctx,
                dry_run,
                accept_theirs.as_deref(),
                accept_mine.as_deref(),
            )?,
        },
        Command::Proposals(args) => match args.action {
            ProposalsAction::List { status } => commands::proposals::list(&ctx, status.as_deref())?,
            ProposalsAction::Show { id } => commands::proposals::show(&ctx, &id)?,
            ProposalsAction::Approve { id, edit } => {
                commands::proposals::approve(&ctx, &id, edit.as_deref())?
            }
            ProposalsAction::Reject { id } => commands::proposals::reject(&ctx, &id)?,
        },
        Command::Learnings(args) => match args.action {
            LearningsAction::Show {
                id,
                user,
                workspace,
                domain,
                json,
            } => commands::learnings::show(&ctx, &id, user, workspace, domain.as_deref(), json)?,
            LearningsAction::List {
                user,
                workspace,
                domain,
                status,
                json,
            } => commands::learnings::list(
                &ctx,
                user,
                workspace,
                domain.as_deref(),
                status.as_deref(),
                json,
            )?,
            LearningsAction::Accept {
                id,
                user,
                workspace,
                domain,
            } => commands::learnings::accept(&ctx, &id, user, workspace, domain.as_deref())?,
            LearningsAction::Reject {
                id,
                user,
                workspace,
                domain,
            } => commands::learnings::reject(&ctx, &id, user, workspace, domain.as_deref())?,
            LearningsAction::Edit {
                id,
                statement,
                user,
                workspace,
                domain,
            } => commands::learnings::edit(
                &ctx,
                &id,
                &statement,
                user,
                workspace,
                domain.as_deref(),
            )?,
            LearningsAction::Distill => commands::learnings::distill(&ctx)?,
            LearningsAction::ImportTaste { dry_run, json } => {
                commands::learnings::import_taste(&ctx, dry_run, json)?
            }
        },
        Command::Learn(args) => match args.action {
            LearnAction::Record {
                note,
                user,
                workspace,
                domain,
            } => commands::learn::record(&ctx, &note, user, workspace, domain.as_deref())?,
        },
        Command::Synthesize { force } => commands::synthesize::run(&ctx, force).await?,
        Command::Memory(args) => match args.action {
            MemoryAction::Add {
                content,
                target,
                private,
            } => commands::memory::add(&ctx, &target, &content, private)?,
            MemoryAction::Replace {
                content,
                old,
                target,
                private,
            } => commands::memory::replace(&ctx, &target, &old, &content, private)?,
            MemoryAction::Remove { old, target } => commands::memory::remove(&ctx, &target, &old)?,
            MemoryAction::Show { target } => commands::memory::show(&ctx, &target)?,
            MemoryAction::Recall { query, limit } => commands::memory::recall(&ctx, &query, limit)?,
            MemoryAction::Compact {
                target,
                dry_run,
                synthesis,
                to,
            } => commands::memory::compact(&ctx, &target, dry_run, synthesis, to).await?,
            MemoryAction::Sync {
                harness,
                dry_run,
                push,
            } => commands::memory::sync(&ctx, harness.as_deref(), dry_run, push)?,
        },
        Command::Observations(args) => match args.action {
            ObservationsAction::List {
                kind,
                harness,
                since,
                until,
                limit,
            } => commands::observations::list(
                &ctx,
                kind.as_deref(),
                harness.as_deref(),
                since.as_deref(),
                until.as_deref(),
                limit,
            )?,
            ObservationsAction::Show { id } => commands::observations::show(&ctx, &id)?,
            ObservationsAction::Health => commands::observations::health(&ctx)?,
            ObservationsAction::Search {
                query,
                kind,
                harness,
                limit,
            } => commands::observations::search(
                &ctx,
                &query,
                kind.as_deref(),
                harness.as_deref(),
                limit,
            )?,
        },
        Command::Transplant(args) => commands::transplant::run(
            &ctx,
            &args.from,
            &args.to,
            args.dry_run,
            args.confirm,
            args.harness.as_deref(),
            args.reason.as_deref(),
        )?,
        Command::Wiki(args) => match args.action {
            WikiAction::Show { path } => commands::wiki::show(&ctx, &path)?,
            WikiAction::Lint => commands::wiki::lint(&ctx)?,
            WikiAction::Compile {
                force,
                dependencies,
            } => commands::wiki::compile(&ctx, force, dependencies.as_deref()).await?,
        },
        Command::McpProxy { .. } => unreachable!("stdio proxy dispatched before telemetry"),
        Command::McpStdio => commands::mcp_stdio::run(&ctx).await?,
        Command::Skill(args) => match args.action {
            SkillAction::Install => commands::skill::install(&ctx)?,
            SkillAction::List => commands::skill::list(&ctx).await?,
            SkillAction::Show {
                slug,
                json,
                digest,
                file,
                harness,
            } => {
                commands::skill::show(
                    &ctx,
                    &slug,
                    json,
                    digest.as_deref(),
                    file.as_deref(),
                    harness.as_deref(),
                )?;
            }
            SkillAction::Write { input, from } => commands::skill::write(&ctx, &input, &from)?,
            SkillAction::Scan { json } => commands::skill::scan(&ctx, json)?,
            SkillAction::Sync {
                dry_run,
                pull,
                push,
            } => commands::skill::sync(&ctx, dry_run, pull, push).await?,
            SkillAction::Status { json } => commands::skill::status(&ctx, json)?,
            SkillAction::Promote { slug, rationale } => {
                commands::skill::promote(&ctx, &slug, rationale.as_deref()).await?
            }
            SkillAction::Doctor => commands::skill::doctor(&ctx)?,
        },
        Command::Rules(args) => match args.action {
            RulesAction::List { json } => commands::rules::list(&ctx, json)?,
            RulesAction::Show { slug } => commands::rules::show(&ctx, &slug)?,
            RulesAction::Sync => commands::rules::sync(&ctx)?,
        },
        Command::Mcp(args) => match args.action {
            McpAction::Run {
                save,
                reuse,
                data,
                servers,
            } => {
                commands::mcp_code::run(&ctx, actor.as_deref(), save, reuse, data, &servers).await?
            }
            McpAction::Procedures { name } => {
                commands::mcp_code::procedures(&ctx, name.as_deref())?
            }
            McpAction::Scan { json } => commands::mcp::scan(&ctx, json)?,
            McpAction::Sync {
                dry_run,
                pull,
                push,
            } => commands::mcp::sync(&ctx, dry_run, pull, push)?,
            McpAction::Status { json } => commands::mcp::status(&ctx, json)?,
            McpAction::Doctor { json } => commands::mcp::doctor(&ctx, json)?,
            McpAction::Tools { json, server, tool } => {
                commands::mcp::tools(actor.as_deref(), json, server, tool).await?
            }
            McpAction::Remove { name } => commands::mcp::remove(&ctx, &name)?,
            McpAction::AcceptTheirs { name, from } => {
                commands::mcp::accept_theirs(&ctx, &name, from.as_deref())?
            }
        },
        Command::Ext(args) => match args.action {
            ExtAction::List => commands::ext::list()?,
        },
        Command::DrainFinalize => commands::drain_finalize::run(&ctx).await?,
        Command::DrainTelemetry => commands::telemetry_drain::run(&ctx).await?,
        Command::TelemetryIdentity { json } => {
            commands::telemetry_drain::print_identity(&ctx, json)?;
        }
        Command::External(argv) => {
            let code = commands::ext::run_external(&ctx, &argv)?;
            std::process::exit(code);
        }
        Command::SelfUpdate {
            check,
            tag,
            schedule,
        } => {
            if let Some(action) = schedule {
                commands::update_schedule::manage(&ctx, action)?;
            } else {
                commands::update::self_update(&ctx, check, tag.as_deref()).await?
            }
        }
    }
    if update_allowed {
        if polled_view {
            // Editor refreshes must exit after producing their local result.
            // Keep automatic maintenance, but run it in the detached worker.
            if !commands::update::disabled(&ctx) {
                commands::update::maybe_spawn_scheduled_update(
                    &ctx.config_dir,
                    ctx.config.update.check_interval_hours,
                );
            }
        } else {
            commands::update::maybe_auto_update(&ctx).await;
        }
        // Telemetry: hooks append to the spool only; user-facing entrypoints
        // kick the detached single-flight drain (never blocks, never fails
        // the command).
        telemetry::kick_drain(&ctx);
    }
    Ok(())
}

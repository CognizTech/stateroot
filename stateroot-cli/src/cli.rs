//! Command-line surface for the local-first `stateroot` binary.
//!
//! Only offline commands exist here — anything that fundamentally needed the
//! StateSmith server (packs, proposals, soul service, goals, reviews, roots)
//! is left out of M1 entirely, not stubbed.

use clap::{Args, Parser, Subcommand};
use std::{ffi::OsString, path::PathBuf};

/// Exact version embedded in this binary. Rolling CI previews append an
/// automatically increasing `-dev.<run>` suffix without mutating Cargo.toml;
/// release (tag) CI stamps the bare semver explicitly. A local build — one
/// with no CI stamp at all — reports `-dev.local` so channel logic never
/// mistakes it for a production install.
pub const BUILD_VERSION: &str = match option_env!("STATEROOT_BUILD_VERSION") {
    Some(version) => version,
    None => concat!(env!("CARGO_PKG_VERSION"), "-dev.local"),
};

/// StateRoot — local-first continuity for every harness.
#[derive(Debug, Parser)]
#[command(name = "stateroot", version = BUILD_VERSION, about, long_about = None)]
#[command(
    after_help = "External commands: any `stateroot-<name>` executable on PATH runs as `stateroot <name>`; see `stateroot ext list`."
)]
pub struct Cli {
    /// Select a project explicitly (also useful for assistants with a fixed cwd).
    #[arg(long, value_name = "DIR")]
    pub project: Option<std::path::PathBuf>,
    /// Explicit provenance for the calling harness; aliases use the shared registry.
    #[arg(long, global = true)]
    pub actor: Option<String>,
    #[command(subcommand)]
    pub command: Command,
}

/// Builtin subcommand names (for extension shadowing and did-you-mean tips).
pub fn subcommand_names() -> Vec<String> {
    use clap::CommandFactory;
    Cli::command()
        .get_subcommands()
        .map(|c| c.get_name().to_string())
        .filter(|n| !n.is_empty())
        .collect()
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Initialize a project (creates `.stateroot/`, product skill, projections).
    Init(InitArgs),
    /// ChatGPT dot harness integration and the full StateRoot workflow.
    Dot(DotArgs),
    /// Remove a project (`.stateroot/`, registry entry, convenience layer,
    /// our git refs) — plan preview + confirmation.
    Remove(RemoveArgs),
    /// Import sessions from native harness transcripts (all six readers).
    Import(ImportArgs),
    /// Canonical session store (sync/list/show/purge) and cross-harness transfer.
    Session(SessionArgs),
    /// Start an independent conversation or exchange messages with an existing peer
    Peer(PeerArgs),
    /// Central plan artifacts + lifecycle (record/list/show/approve/activate/done/abandon).
    Plan(PlanArgs),
    /// Federated harness todo lists (plan-bound and standalone).
    Todo(TodoArgs),
    /// Print the compact resume digest for the current project.
    Resume(ResumeArgs),
    /// Append an episodic checkpoint to the local log.
    Checkpoint(CheckpointArgs),
    /// Handoff packets (write/read/list/accept) — local store.
    Handoff(HandoffArgs),
    /// Create a root snapshot of the working state (git plumbing).
    Snap(SnapArgs),
    /// Root lineage with coverage lines and fork markers.
    Log(LogArgs),
    /// Show one root by hash (prefix allowed).
    Show {
        /// Root hash or prefix.
        hash: String,
        /// Read-only destination compatibility report.
        #[arg(long)]
        fidelity: bool,
        #[arg(long)]
        json: bool,
    },
    /// Diff two roots (names+status; --content for unified diffs).
    Diff(DiffArgs),
    /// Compare two roots for experiment semantics (files, state, transitions, activity).
    Compare(CompareArgs),
    /// Append-only revert to a root's tree (NEW root; confirm required).
    Revert(RevertArgs),
    /// Branch-materialize a root under refs/stateroot/forks/<name>.
    Fork(ForkArgs),
    /// Export, inspect, import and materialize portable project-state bundles.
    Exchange(ExchangeArgs),
    /// Fold fork lineages back into the trunk (3-way merge, N-parent root).
    Merge(MergeArgs),
    /// Render a transition receipt (verified tier = git delta).
    Receipt {
        /// Transition id or prefix.
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Project status — the single decision-ready brief: checkout/root state,
    /// handoff freshness, plan state, due obligations, unresolved attention,
    /// service health, boundary-journal health.
    Status {
        /// Machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Local usage intelligence for this project (on demand; human or JSON).
    Usage(UsageArgs),
    /// List every initialized project on this machine (the global registry
    /// window) with live state hints. For fixed-workspace agents and
    /// cross-project work: discover here, then move into the project.
    Projects {
        /// Machine-readable JSON.
        #[arg(long)]
        json: bool,
        /// Unregister entries whose directories no longer exist (temp dirs,
        /// deleted repos). Prints what was dropped; never touches real state.
        #[arg(long)]
        prune: bool,
    },
    /// Diagnose the local setup (config, store, registry, hooks, federation).
    Doctor {
        /// Inspect the exact runtime and conversation alongside overall health.
        #[arg(long, requires = "session")]
        harness: Option<String>,
        #[arg(long, requires = "harness")]
        session: Option<String>,
        /// Machine-readable JSON (typed checks + integration health).
        #[arg(long)]
        json: bool,
    },
    /// Harness session hook (SessionStart/UserPromptSubmit/PreCompact/Stop).
    Hook(HookArgs),
    /// Build or run a checkout-bound Agent Plugins 1.1 integration.
    #[command(subcommand)]
    Plugin(crate::commands::plugin::Action),
    /// Install stateroot integration for detected harnesses (global).
    Install {
        /// Machine-readable integration health on stdout (human progress on
        /// stderr). Older CLIs lack this flag — callers must fall back to
        /// parsing the human `Installed for:` summary.
        #[arg(long)]
        json: bool,
    },
    /// Discover and reconcile the VS Code / Cursor extensions.
    Editor(EditorArgs),
    /// Run a harness through StateRoot's portable integration policy.
    Harness(HarnessArgs),
    /// Delegate a bounded task to another harness CLI as a subagent.
    Delegate(DelegateArgs),
    /// Full machine removal: harness registrations, config dir, and the
    /// binary itself (project .stateroot/ dirs are never touched).
    Uninstall {
        /// Also delete user-global data (~/.stateroot: soul, learnings, memories).
        #[arg(long)]
        purge: bool,
        /// Skip the interactive confirmation.
        #[arg(short = 'y', long)]
        yes: bool,
        /// Remove integrations/data without deleting the binary. Reserved for
        /// the Windows Installer uninstall transaction.
        #[arg(long, hide = true)]
        msi_cleanup: bool,
    },
    /// Guided local setup (identity, harnesses, skills).
    Setup(SetupArgs),
    /// Check for / install a newer stateroot binary (from GitHub releases).
    SelfUpdate {
        /// Only report current vs latest (or `--tag`); do not install.
        #[arg(long)]
        check: bool,
        /// GitHub release tag to install: `nightly` (rolling preview) or a
        /// production tag such as `v0.1.2`. Bare `0.1.2` is accepted as `v0.1.2`.
        #[arg(long)]
        tag: Option<String>,
        /// Manage the OS-level daily auto-update schedule (Task Scheduler /
        /// cron / launchd). `install` registers it, `remove` unregisters,
        /// `status` reports. Left unchanged while a Cloud-owned (+cloud)
        /// continuity service is configured.
        #[arg(long, value_enum)]
        schedule: Option<crate::commands::update_schedule::ScheduleAction>,
    },
    /// Local stdio MCP server (line-delimited JSON-RPC; W8 tools, local stores).
    McpStdio,
    /// Transparent stdio adapter installed by local MCP federation.
    #[command(hide = true)]
    McpProxy {
        server: String,
        #[arg(long)]
        no_args: bool,
        #[arg(last = true, required = true)]
        command: Vec<OsString>,
    },
    /// Canonical soul, overlay, projections (all local).
    Soul(SoulArgs),
    /// Local proposals (optional audit log — not a blocking gate).
    Proposals(ProposalsArgs),
    /// Scoped learnings: list/accept/reject/edit/distill.
    Learnings(LearningsArgs),
    /// Record a learning (active immediately; scope from flags).
    Learn(LearnArgs),
    /// Local LLM synthesis over the observed context pack and transcript
    /// bundles when `DEEPSEEK_API_KEY` or `OPENAI_API_KEY` is set.
    Synthesize {
        /// Re-run even when the bundle hash is unchanged.
        #[arg(long)]
        force: bool,
    },
    /// Curated hot-apex memory + FTS recall.
    Memory(MemoryArgs),
    /// Read-only observation spool audit (hook capture evidence).
    Observations(ObservationsArgs),
    /// Durable, federated obligations (future work items shared across
    /// harnesses, e.g. campaign reviews and plan-closure receipts).
    Obligation(Box<ObligationArgs>),
    /// Schedule automatic agent work once, on an interval or using cron.
    Schedule(Box<ObligationArgs>),
    /// Manage the per-user background continuity service (deterministic
    /// reconciliation of every registered project). Automatic install,
    /// self-update rearm, setup, scheduled updates and automatic recovery
    /// never stop or re-register a Cloud-owned (+cloud marker) service;
    /// an explicit `stateroot service install` is the migration path.
    Service(ServiceArgs),
    /// Append-only adoption of session evidence between initialized projects.
    Transplant(TransplantArgs),
    /// Compiled wiki catalog (show / lint / compile).
    Wiki(WikiArgs),
    /// Skill listing, inspection, and federation sync.
    Skill(SkillArgs),
    /// Shared rules pool (product-intent plus federated harness rules).
    Rules(RulesArgs),
    /// MCP server discovery and federation sync.
    Mcp(McpArgs),
    /// External extensions (`stateroot-<name>` executables on PATH).
    Ext(ExtArgs),
    /// Hidden: drain spool-first session-end finalize (snap/finalize/ingest).
    #[command(name = "_drain-finalize", hide = true)]
    DrainFinalize,
    /// Hidden: detached single-flight telemetry spool drain.
    #[command(name = "_drain-telemetry", hide = true)]
    DrainTelemetry,
    /// Hidden: print the anonymous CLI telemetry identity as JSON.
    #[command(name = "_telemetry-identity", hide = true)]
    TelemetryIdentity {
        /// Machine-readable JSON (the only supported output).
        #[arg(long)]
        json: bool,
    },
    /// External extension (any `stateroot-<name>` executable on PATH).
    #[command(external_subcommand)]
    External(Vec<String>),
}

#[derive(Debug, Args)]
pub struct InitArgs {
    /// Local project directory (default: current directory; must exist).
    #[arg(value_name = "DIR")]
    pub dir: Option<String>,
    /// Local project directory (alternative to the positional argument).
    #[arg(long, value_name = "DIR", conflicts_with = "dir")]
    pub path: Option<String>,
    /// Project name (defaults to the directory name).
    #[arg(long)]
    pub name: Option<String>,
    /// Enrich the deterministic init seed with an LLM backend (opt-in):
    /// auto-picks a local harness CLI first, then DeepSeek/OpenAI API keys.
    /// Synthesized output is labeled unverified; failures never fail init.
    #[arg(long)]
    pub synthesize: bool,
    /// Force the synthesis backend: a harness id (claude, codex, kimi, …)
    /// or `deepseek`/`openai`.
    #[arg(long, value_name = "BACKEND", requires = "synthesize")]
    pub synthesize_with: Option<String>,
}

#[derive(Debug, Args)]
pub struct ImportArgs {
    /// Restrict to one harness (codex, claude, cursor, kimi, codebuddy,
    /// commandcode, openclaw, hermes).
    #[arg(long)]
    pub harness: Option<String>,
    /// Only import sessions started on/after this date (YYYY-MM-DD).
    #[arg(long)]
    pub since: Option<String>,
    /// Print what would be imported without writing anything.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct PeerArgs {
    /// This session's address, printed by its hook or peer join.
    #[arg(long = "as", global = true, value_name = "ADDRESS")]
    pub address: Option<String>,
    #[arg(long, global = true)]
    pub json: bool,
    #[command(subcommand)]
    pub action: PeerAction,
}

#[derive(Debug, Args)]
pub struct CreatePeer {
    /// Interactive CLI (claude, codex, commandcode, pi, gemini, codebuddy or opencode)
    #[arg(long)]
    pub to: String,
    /// Opening message, delivered through the new session's own inbox
    pub message: String,
    /// Target an existing live fork instead of the sender's checkout
    #[arg(long)]
    pub fork: Option<String>,
    /// Send a one-way notice instead of requesting an answer
    #[arg(long)]
    pub notify: bool,
    /// Retry the same launch and message without opening another chat
    #[arg(long)]
    pub request_id: Option<uuid::Uuid>,
    /// Keep the new conversation in this terminal
    #[arg(long)]
    pub foreground: bool,
}

#[derive(Debug, Args, Clone, Default)]
pub struct PeerLinks {
    /// Relationship to an earlier exchange: followup, correction, retry or duplicate
    #[arg(long, value_name = "RELATION", requires = "relates_to")]
    pub relation: Option<stateroot_core::peers::Relation>,
    /// Exact exchange ID this message relates to (the original thread)
    #[arg(long, value_name = "THREAD")]
    pub relates_to: Option<String>,
    /// Worker attempt launch UUID from the referenced exchange
    #[arg(long, value_name = "UUID", requires = "worker_attempt")]
    pub worker_launch: Option<String>,
    /// Delegation attempt number (supply with --worker-launch)
    #[arg(long, value_name = "N", requires = "worker_launch")]
    pub worker_attempt: Option<u64>,
    /// Exact delegation ID this message belongs to
    #[arg(long, value_name = "ID")]
    pub delegation: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum PeerAction {
    /// Manage an exact, owner-authorized request across two local projects
    #[command(subcommand)]
    Work(crate::commands::peer::work::Action),
    /// Start a fresh interactive conversation and send its opening question
    Create(CreatePeer),
    /// Inspect an independent conversation's launch and opening exchange
    Status { request_id: uuid::Uuid },
    #[command(hide = true)]
    HostConversation { request_id: uuid::Uuid },
    /// List registered sessions in this project and its forks
    List,
    /// Register the current session, or recover its existing address
    Join {
        #[arg(long)]
        harness: String,
        #[arg(long)]
        session: String,
    },
    /// Enable wake delivery to this existing session in a running Kimi Web server
    BindKimiWeb {
        #[arg(long, default_value_t = 58627)]
        port: u16,
    },
    /// Bind this session to the local Codex app server that owns it
    BindCodex {
        #[arg(long)]
        socket: PathBuf,
    },
    /// Create an editor launcher that exposes native Codex wake delivery
    CodexLauncher {
        #[arg(long)]
        codex: PathBuf,
    },
    #[command(hide = true)]
    CodexHost {
        #[arg(long)]
        codex: PathBuf,
        #[arg(last = true)]
        args: Vec<OsString>,
    },
    /// Queue a question for one exact peer
    Ask {
        /// Exact peer address or delegate:<exact-id>, plan:<id>, fork:<name>, trunk:<harness>.
        to: String,
        question: String,
        /// Registered destination project directory. Use an exact peer address for this route.
        #[arg(long, value_name = "DIR")]
        to_project: Option<PathBuf>,
        /// Request work on this approved plan in the sending checkout. The peer must confirm.
        #[arg(long)]
        plan: Option<String>,
        /// Requested native delivery while the peer is busy
        #[arg(long, default_value = "followup")]
        mode: stateroot_core::peers::DeliveryMode,
        /// Reuse this UUID when retrying the same send to this recipient.
        #[arg(long)]
        request_id: Option<uuid::Uuid>,
        /// Attach a file by path. Repeat for each file. Bytes are stored, never a text chunk.
        #[arg(long = "attach", value_name = "PATH")]
        attach: Vec<PathBuf>,
        #[command(flatten)]
        links: PeerLinks,
    },
    /// Send one message to multiple named sessions in this project and its forks
    Broadcast {
        /// Repeat for each address or selector (fork:, trunk:, plan:, delegate:).
        #[arg(long, required = true)]
        to: Vec<String>,
        text: String,
        /// Accept an independent reply from each recipient.
        #[arg(long)]
        ask: bool,
        #[arg(long, default_value = "followup")]
        mode: stateroot_core::peers::DeliveryMode,
        /// Reuse on retry with the same message and audience.
        #[arg(long)]
        request_id: Option<uuid::Uuid>,
    },
    /// Inspect delivery and reply status for a previous broadcast
    BroadcastStatus { id: uuid::Uuid },
    /// Send an answer back to the session that asked
    Reply {
        thread: String,
        answer: String,
        #[arg(long, default_value = "followup")]
        mode: stateroot_core::peers::DeliveryMode,
        /// Attach a file by path. Repeat for each file. Bytes are stored, never a text chunk.
        #[arg(long = "attach", value_name = "PATH")]
        attach: Vec<PathBuf>,
    },
    /// Send a one-way update without requesting an answer
    Notify {
        /// Exact peer address or local selector, including delegate:<exact-id>.
        to: String,
        text: String,
        /// Registered destination project directory. Use an exact peer address for this route.
        #[arg(long, value_name = "DIR")]
        to_project: Option<PathBuf>,
        #[arg(long, default_value = "followup")]
        mode: stateroot_core::peers::DeliveryMode,
        #[arg(long)]
        request_id: Option<uuid::Uuid>,
        /// Attach a file by path. Repeat for each file. Bytes are stored, never a text chunk.
        #[arg(long = "attach", value_name = "PATH")]
        attach: Vec<PathBuf>,
        #[command(flatten)]
        links: PeerLinks,
    },
    /// Write one received attachment to a new path
    Fetch {
        thread: String,
        /// 1-based attachment index from peer show or inbox
        #[arg(long)]
        index: usize,
        /// Destination file; must not already exist
        #[arg(long, value_name = "PATH")]
        out: PathBuf,
    },
    /// Read pending messages for this session
    Inbox {
        /// Check the exact native conversation across this project's forks.
        #[arg(
            long,
            requires = "actor",
            conflicts_with = "address",
            value_name = "NATIVE_ID"
        )]
        session: Option<String>,
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Native bridge: offer one notice as JSON, then accept its thread ID on stdin
    Receive {
        /// Select an exact pending exchange belonging to this recipient
        #[arg(long)]
        thread: Option<String>,
        /// Offer only messages requesting this mode
        #[arg(long)]
        mode: Option<stateroot_core::peers::DeliveryMode>,
    },
    /// Acknowledge presentation of a question or reply to this session
    Ack { thread: String },
    /// Inspect the full exchange and its delivery receipts
    Show { thread: String },
    /// Inspect a bounded group of exchanges as one owner briefing
    Brief {
        /// Exact exchange IDs; every item is retained even when wording matches
        #[arg(required = true, value_name = "THREAD")]
        threads: Vec<String>,
        /// Maximum exchanges inspected (1..=100); explicit seeds must fit
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Include exchanges that explicitly link to a selected exchange
        #[arg(long)]
        follow: bool,
    },
}

#[derive(Debug, Args)]
pub struct SessionArgs {
    #[command(subcommand)]
    pub action: SessionAction,
}

#[derive(Debug, Subcommand)]
pub enum SessionAction {
    /// Import supported harness sessions into the canonical store
    /// (`.stateroot/local/sessions/` — local-only, never synced).
    Sync {
        /// Restrict to one harness (for example codex, pi, dsh).
        #[arg(long)]
        harness: Option<String>,
    },
    /// List canonical sessions (id, harness, span, entries, outcome).
    List {
        /// Restrict to one harness (for example codex, pi, dsh).
        #[arg(long)]
        harness: Option<String>,
    },
    /// Show one canonical session (id or unique prefix; display is capped).
    Show {
        /// Session id.
        id: String,
        /// Inspect this exact native recovery operation and its native turns.
        #[arg(long)]
        operation_id: Option<String>,
    },
    /// Transfer a canonical session into another harness's native store —
    /// writes a real session file (pi/dsh) or forks a qualified Codex archive.
    Transfer {
        /// Session id (prefix allowed).
        id: String,
        /// Target harness store: pi, dsh, claude, or qualified native codex.
        #[arg(long)]
        to: String,
        /// Print the plan + fidelity report without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Exact retained native archive digest, required for --to codex.
        #[arg(long)]
        archive: Option<String>,
        /// Stable UUID for native restore retries, required for --to codex.
        #[arg(long)]
        operation_id: Option<String>,
    },
    /// Restore a retained Claude native archive into a new session file.
    Restore {
        /// Retained archive digest (`session list` prints them).
        archive: String,
        /// Stable UUID for restore retries.
        #[arg(long)]
        operation_id: String,
        /// Claude home to write into. Defaults to the resolved user home;
        /// point it at a temporary home to preview a restore.
        #[arg(long)]
        home: Option<String>,
    },
    /// Tombstone and delete one canonical session (file + derived index only).
    Purge {
        /// Session id (prefix allowed).
        id: String,
        /// Disambiguate when the same id exists on more than one harness.
        #[arg(long)]
        harness: Option<String>,
        /// Skip the interactive confirmation.
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Debug, Args)]
pub struct PlanArgs {
    #[command(subcommand)]
    pub action: PlanAction,
}

#[derive(Debug, Subcommand)]
pub enum PlanAction {
    /// Reconcile already-authorized bindings and launch each ready operation once.
    Advance,
    /// Inspect the derived dependency graph and exact readiness reasons.
    Graph {
        #[arg(long)]
        json: bool,
    },
    /// Show the parallel-ready set; graph independence does not prove compatibility.
    Ready {
        #[arg(long)]
        json: bool,
    },
    /// Replace explicit execution declarations from JSON on stdin.
    Declare {
        /// Exact plan id (never a title or ambiguous prefix).
        id: String,
        /// Revision returned by plan graph; stale edits are rejected.
        #[arg(long)]
        revision: String,
    },
    /// Record native compatibility judgment for a source dependency.
    AcceptSource {
        id: String,
        prerequisite: String,
        #[arg(long)]
        revision: String,
        #[arg(long)]
        evidence: String,
    },
    /// Record a plan file (or stdin) as a new draft in `.stateroot/plans/`.
    Record {
        /// Plan markdown file.
        #[arg(long, value_name = "PATH", conflicts_with = "stdin")]
        file: Option<String>,
        /// Read the plan body from standard input.
        #[arg(long)]
        stdin: bool,
        /// Plan title (defaults to the body's first heading, then the file stem).
        #[arg(long)]
        title: Option<String>,
        /// Authoring harness (defaults to the active local marker or `cli`).
        #[arg(long)]
        from: Option<String>,
    },
    /// List plans (id · title · status · harness · updated).
    List,
    /// Print a plan's markdown to stdout (how other harnesses read plans).
    Show {
        /// Plan id (prefix allowed).
        id: String,
    },
    /// Approve a draft plan.
    Approve {
        /// Plan id (prefix allowed).
        id: String,
    },
    /// Activate an approved plan in this checkout. Fork worktrees activate
    /// independently; only another plan in the same checkout is demoted.
    Activate {
        /// Plan id (prefix allowed).
        id: String,
    },
    /// Explicitly run a command and retain its observed result against exact
    /// eligible project bytes and plan body. Does not complete the plan.
    Verify {
        id: String,
        #[arg(last = true, required = true, num_args = 1..)]
        command: Vec<String>,
    },
    /// Mark a plan done with an explicit evidence-bearing completion
    /// receipt. Creates/verifies the completion snapshot first; any failure
    /// leaves the plan in its prior state.
    Done {
        /// Plan id (prefix allowed).
        id: String,
        /// What proves the work is done (gate results, release root, …).
        #[arg(long)]
        evidence: String,
        /// Attach successful command observations on unchanged inputs.
        #[arg(long = "verification", value_name = "ID")]
        verification: Vec<String>,
        /// Completing harness (defaults to the active local marker or `cli`).
        #[arg(long)]
        from: Option<String>,
    },
    /// Abandon a plan (any non-terminal state).
    Abandon {
        /// Plan id (prefix allowed).
        id: String,
    },
    /// Pull harness-native plans (Cursor, Claude, Kimi, CodeBuddy, Command
    /// Code) into the store as drafts. Runs automatically at session
    /// boundaries; this is the explicit pass.
    Sync,
}

#[derive(Debug, Args)]
pub struct TodoArgs {
    #[command(subcommand)]
    pub action: TodoAction,
}

#[derive(Debug, Subcommand)]
pub enum TodoAction {
    /// List the current federated todo list per harness.
    List {
        /// Restrict to one harness.
        #[arg(long)]
        harness: Option<String>,
    },
}

#[derive(Debug, Args)]
pub struct ObligationArgs {
    #[command(subcommand)]
    pub action: ObligationAction,
}

#[derive(Debug, Args)]
pub struct ObligationAdd {
    /// What the agent should do.
    #[arg(long)]
    pub task: String,
    /// RFC3339 instant, also accepted as the first run of an interval.
    #[arg(long, conflicts_with = "in_duration")]
    pub due: Option<String>,
    /// Delay until the first run, e.g. 30m, 24h, 7d or 1h30m.
    #[arg(long = "in", value_name = "DURATION")]
    pub in_duration: Option<String>,
    /// Repeat at a fixed interval from the first due instant.
    #[arg(long, conflicts_with = "cron")]
    pub every: Option<String>,
    /// Five fields in order of minute, hour, day, month, weekday.
    #[arg(long,conflicts_with_all=["due","in_duration"])]
    pub cron: Option<String>,
    /// IANA time zone for cron (default UTC).
    #[arg(long, requires = "cron")]
    pub timezone: Option<String>,
    #[command(flatten)]
    pub target: ScheduleTarget,
    /// Run an assigned one-time obligation automatically, as with schedule add.
    #[arg(long)]
    pub wake: bool,
    #[arg(long)]
    pub plan: Option<String>,
    /// Idempotency key for retries.
    #[arg(long)]
    pub operation_id: Option<String>,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ScheduleTarget {
    /// Target harness. For schedules, open a new peer unless a session is specified.
    #[arg(long, alias = "to")]
    pub assign: Option<String>,
    /// Exact registered peer address. Never substitute another chat.
    #[arg(long,conflicts_with_all=["session","fork","fresh"])]
    pub peer: Option<String>,
    /// Exact registered native session of the assigned harness in the selected checkout.
    #[arg(long, requires = "assign", conflicts_with = "fresh")]
    pub session: Option<String>,
    /// Existing live fork to run in (default current checkout).
    #[arg(long)]
    pub fork: Option<String>,
    /// Open a new conversation on each occurrence instead of reusing the schedule's live peer.
    #[arg(long, requires = "assign")]
    pub fresh: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum NativeScheduler {
    Openclaw,
    Hermes,
    Codex,
}

#[derive(Debug, Subcommand)]
pub enum ObligationAction {
    /// Inspect native schedulers without importing or executing their jobs.
    Native {
        #[arg(long, value_enum)]
        source: Option<NativeScheduler>,
        #[arg(long)]
        json: bool,
    },
    /// Transfer a prompt and timing into this project after verifying native pause.
    Move {
        #[arg(value_enum)]
        source: NativeScheduler,
        id: String,
        #[command(flatten)]
        target: ScheduleTarget,
        /// Required when a calendar source does not specify its IANA zone.
        #[arg(long)]
        timezone: Option<String>,
        /// Show the proposed transfer without changing either scheduler.
        #[arg(long)]
        preview: bool,
        #[arg(long)]
        json: bool,
    },
    /// Add a task. Use schedule add for automatic execution or obligation add for a reminder.
    Add(ObligationAdd),
    /// List obligations (open first; `--all` includes terminal).
    List {
        /// Include done/cancelled obligations.
        #[arg(long)]
        all: bool,
        /// Machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show one obligation in full (state, evidence, event count).
    Show {
        /// Obligation id (prefix allowed).
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Complete an obligation with explicit evidence.
    Done {
        /// Obligation id (prefix allowed).
        id: String,
        /// Exact occurrence ID, required for recurring tasks.
        #[arg(long)]
        run: Option<String>,
        /// What proves the work is done.
        #[arg(long)]
        evidence: String,
        /// Idempotency key for this mutation.
        #[arg(long)]
        operation_id: Option<String>,
    },
    /// Suppress an obligation until a future instant.
    Snooze {
        /// Obligation id (prefix allowed).
        id: String,
        /// RFC3339 instant until which the obligation is suppressed.
        #[arg(long)]
        until: String,
        /// Idempotency key for this mutation.
        #[arg(long)]
        operation_id: Option<String>,
    },
    /// Cancel an obligation with a recorded reason.
    Cancel {
        /// Obligation id (prefix allowed).
        id: String,
        /// Why this work is dropped.
        #[arg(long)]
        reason: String,
        /// Idempotency key for this mutation.
        #[arg(long)]
        operation_id: Option<String>,
    },
}

#[derive(Debug, Args)]
pub struct ServiceArgs {
    #[command(subcommand)]
    pub action: ServiceAction,
}

#[derive(Debug, Subcommand)]
pub enum ServiceAction {
    /// Register the continuity service with the OS (systemd user unit /
    /// LaunchAgent / logon Scheduled Task; WSL registers a Windows-host task
    /// when user-systemd is unavailable) and start it. An explicit
    /// `service install` intentionally migrates a Cloud-owned (`+cloud`
    /// marker in registration.build_version or heartbeat.version) continuity
    /// service to this binary. Ownership is marker-based, not inferred from
    /// PATH or executable paths, and an offline heartbeat remains protected.
    /// Ordinary commands, install, self-update rearm and scheduled updates
    /// never stop or re-register a Cloud-owned service. Existing platform
    /// manager verification limitations still apply (for example native
    /// launchd mutation remains fail-closed on this build).
    Install,
    /// Unregister the continuity service from the OS and stop it.
    Remove,
    /// Start the service (OS manager when registered, else a detached
    /// self-spawn).
    Start,
    /// Stop the running service.
    Stop,
    /// Restart the service.
    Restart,
    /// Report registration, liveness, and last heartbeat.
    Status {
        /// Machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Run the resident reconciliation loop in the foreground (what the OS
    /// service descriptor executes).
    Run,
}

#[derive(Debug, Args)]
pub struct ResumeArgs {
    /// Read one page of an exact context delivery referenced by a hook.
    #[arg(long, conflicts_with_all = ["force", "deterministic"])]
    pub continuation: Option<String>,
    /// Page of the captured hook context (one-based).
    #[arg(long, requires = "continuation", value_parser = clap::value_parser!(u32).range(1..))]
    pub page: Option<u32>,
    /// Harness to tailor the digest for.
    #[arg(long)]
    pub harness: Option<String>,
    /// Register this exact native conversation and present its pending mail.
    #[arg(long, conflicts_with = "continuation")]
    pub session: Option<String>,
    /// Record the supplied user prompt as agent-assisted desktop evidence.
    #[arg(long, conflicts_with = "continuation")]
    pub prompt_stdin: bool,
    /// Do not mark the handoff as accepted by this harness.
    #[arg(long = "no-accept")]
    pub no_accept: bool,
    /// Print the full digest even if resume already ran this session.
    #[arg(long)]
    pub force: bool,
    /// Deterministic render (local handoff only — the default offline).
    #[arg(long)]
    pub deterministic: bool,
}

#[derive(Debug, Args)]
pub struct CheckpointArgs {
    /// What changed in this step.
    #[arg(long)]
    pub note: String,
    /// Comma-separated list of files touched.
    #[arg(long, value_delimiter = ',')]
    pub files: Vec<String>,
}

#[derive(Debug, Args)]
pub struct HarnessArgs {
    #[command(subcommand)]
    pub action: HarnessAction,
}

#[derive(Debug, Subcommand)]
pub enum HarnessAction {
    /// Launch a harness; Pi launches with ambient cross-harness skills disabled.
    Run {
        /// Harness id (for example, `pi`).
        harness: String,
        /// Bounded prompt for a non-interactive delegation run.
        #[arg(long)]
        objective: Option<String>,
        /// StateRoot skill slug to make available (repeatable).
        #[arg(long = "skill")]
        skills: Vec<String>,
        /// Let Pi discover its native shared `.agents/skills` roots.
        #[arg(long)]
        ambient_skills: bool,
        /// Print the resolved command without launching it.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, Args)]
pub struct DelegateArgs {
    /// Deepest worker generation allowed (root 0, default 4). Children may lower the limit.
    #[arg(long, global = true, value_parser = clap::value_parser!(u32).range(1..))]
    pub max_depth: Option<u32>,
    #[command(subcommand)]
    pub action: Option<DelegateAction>,
    /// Harness to delegate to (a registry cli-mode harness: claude, codex, …).
    #[arg(long)]
    pub to: Option<String>,
    /// Bounded task for the subagent; the caller observes via list/status/digest.
    #[arg(long)]
    pub task: Option<String>,
    /// Run an approved plan in a newly provisioned parallel fork worktree.
    #[arg(long)]
    pub plan: Option<String>,
    /// StateRoot skill slug to make available to the subagent (repeatable).
    #[arg(long = "skill")]
    pub skills: Vec<String>,
    /// Let the subagent harness use its own ambient skill discovery.
    #[arg(long)]
    pub ambient_skills: bool,
    /// Explicit model for the target harness (only when current adapter support is audited).
    #[arg(long)]
    pub model: Option<String>,
    /// Explicit provider for the target harness (only when current adapter support is audited).
    #[arg(long)]
    pub provider: Option<String>,
    /// Explicit reasoning/effort level for the target harness (only when audited).
    #[arg(long)]
    pub reasoning: Option<String>,
    /// Machine-readable spawn envelope (the running delegation record).
    #[arg(long)]
    pub json: bool,
    /// Run the subagent inside this directory (a fork worktree); the
    /// delegation record stays with the calling project.
    #[arg(long)]
    pub worktree: Option<String>,
    /// Idempotency key: replaying the same key re-attaches to a live
    /// delegation or resubmits a lost one — never a blind double-spawn.
    #[arg(long)]
    pub key: Option<String>,
    /// Exact calling peer address, for sessions without a tool-result hook.
    #[arg(long = "as", global = true, value_name = "ADDRESS")]
    pub parent: Option<String>,
    /// Hidden: run the delegation to completion (internal worker mode).
    #[arg(long = "_worker", hide = true)]
    pub _worker: bool,
    /// Hidden: the record id this worker finalizes (internal worker mode).
    #[arg(long, hide = true)]
    pub record_id: Option<String>,
    /// Hidden: the project dir the worker's record lives in (internal).
    #[arg(long, hide = true)]
    pub record_in: Option<String>,
    /// Hidden: suppress the normal spawn report so a wrapper can render one envelope.
    #[arg(long, hide = true)]
    pub _quiet: bool,
}

#[derive(Debug, Clone, Subcommand)]
pub enum DelegateAction {
    /// Show the calling agent's depth, limit and remaining generations.
    Depth {
        #[arg(long)]
        json: bool,
    },
    /// List CLI delegation targets and whether their executables resolve on this host.
    Targets {
        #[arg(long)]
        json: bool,
    },
    /// Run a failed delegation with another harness in the same execution checkout.
    Reassign {
        id: String,
        #[arg(long)]
        to: String,
        #[arg(long)]
        json: bool,
    },
    /// List delegations with live status (running|completed|failed|lost).
    List {
        /// Include exact parent launches, linked fork workers and registered sessions.
        #[arg(long)]
        json: bool,
    },
    /// Show one delegation: record + bounded log tail.
    Status {
        /// Delegation id (prefix allowed).
        id: String,
        /// Machine-readable worker identity and execution state without log output.
        #[arg(long)]
        json: bool,
    },
    /// Two-phase cancel: persist `cancelling`, stop the worker, then record
    /// `salvaged` — partial work is kept, never silently discarded.
    Cancel {
        /// Delegation id (prefix allowed).
        id: String,
    },
}

#[derive(Debug, Args)]
pub struct HandoffArgs {
    #[command(subcommand)]
    pub action: HandoffAction,
}

#[derive(Debug, Args)]
pub struct HandoffWriteArgs {
    /// Explicit plan attachment, including a completed plan.
    #[arg(long, conflicts_with = "no_plan")]
    pub plan: Option<String>,
    /// Continuity without any plan execution directive.
    #[arg(long)]
    pub no_plan: bool,
    /// Harness creating the handoff (falls back to the active local marker).
    #[arg(long)]
    pub from: Option<String>,
    /// Optional routing hint for orchestrated harness selection (omit for continuity-only).
    #[arg(long)]
    pub to: Option<String>,
    /// Short context note.
    #[arg(long)]
    pub note: Option<String>,
    /// Strict structured handoff JSON file (`-` reads standard input).
    #[arg(long, value_name = "PATH")]
    pub input: Option<String>,
    /// Restate the objective.
    #[arg(long)]
    pub objective: Option<String>,
    /// Immediate work boundary for the receiving agent.
    #[arg(long)]
    pub task: Option<String>,
    /// Detailed continuity narrative (alias `--summary`).
    #[arg(long, alias = "summary")]
    pub context_summary: Option<String>,
    /// Next action (repeatable; required when `--to` names another harness).
    #[arg(long, action = clap::ArgAction::Append)]
    pub next: Vec<String>,
    /// Decision with rationale (repeatable).
    #[arg(long, action = clap::ArgAction::Append)]
    pub decision: Vec<String>,
    /// Failed approach or bug (repeatable).
    #[arg(long, action = clap::ArgAction::Append)]
    pub failure: Vec<String>,
    /// Structured failed approach, "approach → outcome: reason" (repeatable;
    /// outcome is success|partial|failed).
    #[arg(long, action = clap::ArgAction::Append)]
    pub failed_approach: Vec<String>,
    /// Background fact the receiver may rely on but must not execute
    /// (repeatable; rendered as context, not instructions).
    #[arg(long, action = clap::ArgAction::Append)]
    pub context_only: Vec<String>,
    /// Bind the receiving agent to a directory (a fork worktree): the
    /// digest tells them to work there.
    #[arg(long)]
    pub worktree: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum HandoffAction {
    /// Inspect boundary jobs or the checkout's handoff write lock as JSON.
    Inspect {
        #[arg(long)]
        job: Option<String>,
        /// Only queue counts and worker ownership.
        #[arg(long, conflicts_with_all = ["job", "worker_recovery"])]
        summary: bool,
        /// Inspect the archived evidence for an exact worker owner SHA256.
        #[arg(long, conflicts_with = "job")]
        worker_recovery: Option<String>,
        /// Inspect the handoff write lock and obtain its recovery fingerprint.
        #[arg(long, conflicts_with_all = ["job", "summary", "worker_recovery"])]
        write_lock: bool,
    },
    /// Write a new handoff packet (local store).
    Write(Box<HandoffWriteArgs>),
    /// List known handoffs.
    List,
    /// Show a handoff packet (defaults to the current one).
    Show {
        /// Sequence number of the handoff to show (must identify one packet).
        seq: Option<i64>,
        /// Exact packet-body SHA256 from `handoff list` (also works for legacy history).
        #[arg(long, value_name = "SHA256", conflicts_with = "seq")]
        id: Option<String>,
    },
    /// Mark the current handoff as accepted by a harness.
    Accept {
        /// Accepting harness (default: cli).
        #[arg(long, default_value = "cli")]
        by: String,
        /// Idempotency key: repeating an accept with the same operation id is
        /// a no-op instead of a second record.
        #[arg(long)]
        operation_id: Option<String>,
        /// Accept even when newer observed activity postdates the handoff
        /// boundary (recorded as a forced acceptance).
        #[arg(long)]
        force: bool,
    },
    /// Finalize continuity from the latest verified transcript (no routing).
    Finalize {
        /// Harness whose session to finalize (falls back to the active local marker).
        #[arg(long)]
        from: Option<String>,
    },
    /// Recover the current handoff packet, or archive a malformed write-lock record.
    Repair {
        /// Fingerprint from `handoff inspect --write-lock` for this checkout.
        #[arg(long, value_name = "FINGERPRINT", requires = "writers_stopped")]
        write_lock: Option<String>,
        /// Confirm writers in every runtime sharing the checkout have stopped.
        #[arg(long, requires = "write_lock")]
        writers_stopped: bool,
    },
    /// Archive and release an exact unverifiable worker record after all writers are stopped.
    RecoverWorker {
        /// SHA256 from handoff inspect for this checkout.
        #[arg(long)]
        expected_owner: String,
        /// Confirm workers in all runtimes sharing this checkout have been stopped.
        #[arg(long, required = true)]
        writers_stopped: bool,
        /// Why the operator knows the old owner is no longer writing.
        #[arg(long)]
        reason: String,
    },
    /// Retain a parked boundary as explicitly retired without claiming completion.
    Retire {
        #[arg(long)]
        job: String,
        #[arg(long)]
        reason: String,
    },
    /// Retry a retained boundary job after its evidence becomes available.
    Recover {
        #[arg(long)]
        job: String,
        #[arg(long)]
        transcript: Option<String>,
    },
}

#[derive(Debug, Args)]
pub struct HookArgs {
    /// Harness-native or canonical event name (e.g. SessionStart, stop).
    pub event: String,
    /// Harness id (canonical or legacy), e.g. claude-code, kimi.
    #[arg(long)]
    pub harness: String,
}

#[derive(Debug, Args)]
pub struct SetupArgs {
    /// Only run these sections (comma-separated): identity, harnesses, skills.
    #[arg(long, value_delimiter = ',')]
    pub only: Vec<String>,
    /// Print planned writes without touching disk.
    #[arg(long)]
    pub dry_run: bool,
    /// Accept all defaults.
    #[arg(short = 'y', long)]
    pub yes: bool,
    /// YAML file with answers (same keys as the prompts).
    #[arg(long)]
    pub config: Option<std::path::PathBuf>,
}

#[derive(Debug, Args)]
pub struct SkillArgs {
    #[command(subcommand)]
    pub action: SkillAction,
}

#[derive(Debug, Subcommand)]
pub enum SkillAction {
    /// (Re)materialize the project-level convenience layer in the cwd.
    Install,
    /// List skills (local federated inventory).
    List,
    /// Inspect a skill or progressively read a file from its exact package.
    Show {
        /// Skill slug, name or exact identity from `skill scan --json`.
        slug: String,
        /// Return metadata JSON (with --file, include delivered file bytes).
        #[arg(long)]
        json: bool,
        /// Require this exact package digest before delivering bytes.
        #[arg(long)]
        digest: Option<String>,
        /// Package-relative resource to read; plain output defaults to SKILL.md.
        #[arg(long)]
        file: Option<String>,
        /// Inspect the declared native route/isolation for this harness.
        #[arg(long)]
        harness: Option<String>,
    },
    /// Write an immediately active skill and optional resources/source evidence.
    Write {
        /// JSON SkillWriteRequest path; '-' reads stdin.
        #[arg(long, default_value = "-")]
        input: String,
        /// Author harness recorded in package provenance.
        #[arg(long, default_value = "cli")]
        from: String,
    },
    /// Scan all registered harness skill roots (dry discovery).
    Scan {
        /// Also print JSON for scripting.
        #[arg(long)]
        json: bool,
    },
    /// Bidirectional skill sync into `.stateroot/skills` + `.agents/skills`.
    Sync {
        /// Show actions without writing.
        #[arg(long)]
        dry_run: bool,
        /// Pull foreign skills into the portable registry (default if neither flag set).
        #[arg(long)]
        pull: bool,
        /// Push portable skills into harness-specific bridge roots.
        #[arg(long)]
        push: bool,
    },
    /// Print federation status summary.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Activate a skill package and project it to installed harnesses.
    Promote {
        /// Skill slug.
        slug: String,
        /// Optional rationale.
        #[arg(long)]
        rationale: Option<String>,
    },
    /// Diagnose skill federation (registry, roots, counts).
    Doctor,
}

#[derive(Debug, Args)]
pub struct RulesArgs {
    #[command(subcommand)]
    pub action: RulesAction,
}

#[derive(Debug, Subcommand)]
pub enum RulesAction {
    /// List the shared rules pool (product-intent first, then imported).
    List {
        /// Print canonical rule metadata as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Print one rule's markdown.
    Show {
        /// Rule slug (`product-intent`, `cursor-no-foo`, …).
        slug: String,
    },
    /// Seed product-intent and pull live harness instruction files into the pool.
    Sync,
}

#[derive(Debug, Args)]
pub struct McpArgs {
    #[command(subcommand)]
    pub action: McpAction,
}

#[derive(Debug, Subcommand)]
pub enum McpAction {
    /// Evaluate a bounded Rhai program on local tools. Read source from stdin.
    Run {
        /// Save a successful procedure in this checkout for other harnesses.
        #[arg(long, conflicts_with = "reuse")]
        save: Option<String>,
        /// Revalidate and run a previously saved procedure.
        #[arg(long)]
        reuse: Option<String>,
        /// JSON input, available as data and never saved with the program.
        #[arg(long)]
        data: Option<String>,
        /// Connect a named global stdio server from the calling harness (repeatable).
        #[arg(long = "server")]
        servers: Vec<String>,
    },
    /// List reusable programs and their source-bound tool references.
    Procedures {
        /// Inspect a single saved program, including its source.
        name: Option<String>,
    },
    /// Scan MCP servers across registered harness configs.
    Scan {
        #[arg(long)]
        json: bool,
    },
    /// Pull discovered MCP servers into the canonical store and project them.
    Sync {
        #[arg(long)]
        dry_run: bool,
        /// Pull into `.stateroot/tools/mcp.json` (default if neither flag set).
        #[arg(long)]
        pull: bool,
        /// Project canonical servers into harness MCP configs (default if neither flag set).
        #[arg(long)]
        push: bool,
    },
    /// Print MCP federation status.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Diagnose collisions and projection conflicts.
    Doctor {
        #[arg(long)]
        json: bool,
    },
    /// Browse tools, or fetch one original definition by exact name.
    Tools {
        #[arg(long)]
        json: bool,
        /// Inspect a global stdio MCP server on the selected --actor.
        #[arg(long)]
        server: Option<String>,
        #[arg(long)]
        tool: Option<String>,
    },
    /// Remove a server from the canonical store(s) and projection ledger.
    Remove {
        /// Canonical server name to remove.
        name: String,
    },
    /// Adopt a harness-side copy of a server into the canonical store.
    AcceptTheirs {
        /// Canonical server name to resolve.
        name: String,
        /// Pick the copy from this harness when several differ.
        #[arg(long)]
        from: Option<String>,
    },
}

#[derive(Debug, Args)]
pub struct SnapArgs {
    /// Require this exact full StateRoot tip on the current lineage.
    #[arg(long, value_name = "OID")]
    pub expected_tip: Option<String>,
    /// Free-text reason recorded in the root manifest + transition.
    #[arg(long)]
    pub reason: Option<String>,
    /// Harness that drove this snapshot (defaults to active-harness marker or `cli`).
    #[arg(long)]
    pub harness: Option<String>,
}

#[derive(Debug, Args)]
pub struct CompareArgs {
    /// First root hash.
    pub a: String,
    /// Second root hash.
    pub b: String,
}

#[derive(Debug, Args)]
pub struct LogArgs {
    /// Omit the editor connection map when reading a page of root summaries.
    #[arg(long, requires = "limit")]
    pub roots_only: bool,
    /// Emit the stable `stateroot.lineage.v1` projection for integrations.
    #[arg(long)]
    pub json: bool,
    /// Load at most this many root records, with complete connection topology.
    #[arg(long, requires = "json", value_parser = clap::value_parser!(u16).range(1..=500))]
    pub limit: Option<u16>,
    /// Skip root records in the canonical lineage order (requires --limit).
    #[arg(long, requires = "limit", default_value_t = 0)]
    pub offset: usize,
}

#[derive(Debug, Args)]
pub struct DiffArgs {
    /// Base root hash.
    pub from: String,
    /// Target root hash.
    pub to: String,
    /// Print unified line diffs (capped at 20 files / 200 lines each).
    #[arg(long)]
    pub content: bool,
}

#[derive(Debug, Args)]
pub struct RevertArgs {
    /// Require this exact full StateRoot tip on the current lineage.
    #[arg(long, value_name = "OID")]
    pub expected_tip: Option<String>,
    /// Root hash to revert to (a NEW root is created; history is append-only).
    pub root: String,
    /// Do not ask for confirmation.
    #[arg(short = 'y', long)]
    pub yes: bool,
}

#[derive(Debug, Args)]
pub struct ForkArgs {
    /// Root hash to branch from.
    #[arg(required_unless_present_any = ["cleanup","park","reopen","inspect","migrate_output"], conflicts_with_all = ["cleanup","park","reopen","inspect","migrate_output"])]
    pub root: Option<String>,
    /// Fork name (default: an opaque generated ID). Never a user branch:
    /// refs/heads entries are never created or moved by fork.
    #[arg(long)]
    pub branch: Option<String>,
    /// Opaque StateRoot fork name (preferred over the compatibility --branch alias).
    #[arg(long, conflicts_with = "branch")]
    pub name: Option<String>,
    /// Materialize an isolated worktree in .stateroot/local/worktrees/<fork-id>.
    /// Supply a path to use an explicit external directory instead.
    #[arg(long, num_args = 0..=1, default_missing_value = "")]
    pub worktree: Option<String>,
    /// Claim this plan for the fork (recorded in the fork record and the
    /// worktree's fork context).
    #[arg(long)]
    pub plan: Option<String>,
    /// Inspect leaked temporary fork refs without changing worktrees.
    #[arg(long, conflicts_with_all = ["branch", "name", "worktree", "plan","park","reopen","inspect"])]
    pub cleanup: bool,
    /// Remove only temporary refs whose unchanged StateRoot ownership is proven.
    #[arg(long, requires = "cleanup")]
    pub apply: bool,
    /// Print fork inspection, repair or lifecycle results as JSON.
    #[arg(long)]
    pub json: bool,
    /// Seal and park an unfinished fork, retaining its source and local evidence.
    #[arg(long,value_name="FORK",conflicts_with_all=["branch","name","worktree","plan","reopen","inspect","cleanup","apply"])]
    pub park: Option<String>,
    /// Materialize the current retained tip of the same fork and plan binding.
    #[arg(long,value_name="FORK",conflicts_with_all=["branch","name","park","inspect","cleanup","apply"])]
    pub reopen: Option<String>,
    /// Inspect retained fork lifecycle, closure and local-evidence coverage.
    #[arg(long,value_name="FORK",conflicts_with_all=["branch","name","worktree","plan","park","reopen","cleanup","apply"])]
    pub inspect: Option<String>,
    /// Inspect legacy Cargo output, or apply an exact inspected migration from --input.
    #[arg(long, value_name="FORK", conflicts_with_all=["branch","name","worktree","plan","park","reopen","inspect","cleanup","apply"])]
    pub migrate_output: Option<String>,
    /// Relative Cargo output inside target/ to inspect (default: target).
    #[arg(
        long = "output-path",
        requires = "migrate_output",
        conflicts_with = "migration_input"
    )]
    pub migration_relative: Option<std::path::PathBuf>,
    /// Exact migration JSON; '-' reads stdin. No input means read-only inspection.
    #[arg(long = "input", requires = "migrate_output")]
    pub migration_input: Option<String>,
}

#[derive(Debug, Args)]
pub struct ExchangeArgs {
    #[command(subcommand)]
    pub action: ExchangeAction,
}

#[derive(Debug, Subcommand)]
pub enum ExchangeAction {
    /// Export a selected root with complete selected and auxiliary Git closure.
    Export {
        /// Root hash or unique prefix.
        #[arg(long)]
        root: String,
        /// New bundle path; existing files are never overwritten.
        #[arg(long, value_name = "PATH")]
        output: std::path::PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Validate and inspect a bundle without importing objects or executing content.
    Inspect {
        /// Bundle path.
        bundle: std::path::PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Import objects, metadata and retained refs without moving any lineage head.
    Import {
        /// Bundle path.
        bundle: std::path::PathBuf,
        /// Destination project directory (default: current project).
        #[arg(long, value_name = "DIR")]
        dest: Option<std::path::PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Materialize a bundle into a fresh or fast-forward destination.
    Materialize {
        /// Bundle path.
        bundle: std::path::PathBuf,
        /// Destination project directory (default: current project).
        #[arg(long, value_name = "DIR")]
        dest: Option<std::path::PathBuf>,
        /// Confirm destination file and lineage changes.
        #[arg(short = 'y', long)]
        yes: bool,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Args)]
pub struct MergeArgs {
    /// Fork names to fold into the trunk (as shown by `stateroot fork`).
    #[arg(required_unless_present_any = ["continue_attempt", "stage", "status", "abort"])]
    pub forks: Vec<String>,
    /// Freeze the selected refs and report a local merge attempt. A
    /// coordinating agent uses `--continue` only after a clean preparation.
    #[arg(long, conflicts_with_all = ["continue_attempt", "stage", "status", "abort", "cleanup", "resolve_ours"])]
    pub prepare: bool,
    /// Publish a reconciled attempt after validating source and fork tips.
    /// Metadata-only trunk snapshots retain their lineage.
    #[arg(long = "continue", value_name = "ATTEMPT", conflicts_with_all = ["prepare", "stage", "status", "abort", "cleanup", "resolve_ours"])]
    pub continue_attempt: Option<String>,
    /// Fold into the local candidate without publishing. Resolve only
    /// reported reviewed paths; repeat after source reconciliation. A fully
    /// staged candidate is sealed for subsequent gates and exact continue.
    #[arg(long, value_name = "ATTEMPT", conflicts_with_all = ["forks", "prepare", "continue_attempt", "status", "abort", "cleanup"])]
    pub stage: Option<String>,
    /// Show a prepared attempt and its conflicts without changing refs.
    #[arg(long, value_name = "ATTEMPT", conflicts_with_all = ["prepare", "continue_attempt", "stage", "abort", "cleanup", "resolve_ours"])]
    pub status: Option<String>,
    /// Remove only a prepared attempt's local state.
    #[arg(long, value_name = "ATTEMPT", conflicts_with_all = ["prepare", "continue_attempt", "stage", "status", "cleanup", "resolve_ours"])]
    pub abort: Option<String>,
    /// Record reconciliation evidence (tests run, review notes) into the
    /// merge transition. Repeatable; meaningful only with `--continue`.
    #[arg(long, value_name = "TEXT", requires = "continue_attempt")]
    pub evidence: Vec<String>,
    /// Validate native command receipts from this staged merge candidate.
    #[arg(long, value_name = "ID", requires = "continue_attempt")]
    pub verification: Vec<String>,
    /// Keep the accumulated side at this fold, including earlier reconciliations
    /// or deletion. Inspect the reported ours blob before selecting each path.
    #[arg(long = "resolve-ours", value_name = "PATH")]
    pub resolve_ours: Vec<String>,
    /// Retain one reviewed live operational record that the fully staged
    /// candidate would otherwise overwrite. Repeat for each exact path.
    #[arg(long = "keep-main", value_name = "PATH", requires = "stage")]
    pub keep_main: Vec<String>,
    /// Emit the stable merge-result projection for integrations.
    #[arg(long)]
    pub json: bool,
    /// Retry deferred worktree cleanup for named merged forks.
    /// A merge itself never waits on deletion.
    #[arg(long, conflicts_with = "resolve_ours")]
    pub cleanup: bool,
}

#[derive(Debug, Args)]
pub struct SoulArgs {
    #[command(subcommand)]
    pub action: SoulAction,
}

#[derive(Debug, Subcommand)]
pub enum SoulAction {
    /// Show canonical soul, project overlay, and projection.
    Show {
        /// Render the harness-appropriate projection (per registry framing).
        #[arg(long)]
        harness: Option<String>,
    },
    /// Edit the canonical soul in $EDITOR (user-authoring, with snapshot).
    Edit,
    /// Import a soul from openclaw, hermes, or a file path.
    Import {
        /// `openclaw` | `hermes` | a file path.
        #[arg(long)]
        from: String,
    },
    /// Deterministic Q&A draft (zero model calls by default).
    Generate {
        /// Write via direct canonical update (user-authoring).
        #[arg(long)]
        apply: bool,
        /// Accept Q&A defaults without prompting.
        #[arg(long)]
        yes: bool,
    },
    /// Propose a soul change (writes canonical immediately; optional audit).
    Propose {
        /// Markdown file to propose.
        #[arg(long)]
        file: Option<std::path::PathBuf>,
        /// Read content from stdin.
        #[arg(long)]
        stdin: bool,
        /// Optional rationale recorded on the optional audit proposal.
        #[arg(long)]
        rationale: Option<String>,
    },
    /// Two-way sync between the canonical soul and harness-native persona
    /// files (openclaw IDENTITY+SOUL, hermes SOUL). Adopt native edits,
    /// push canonical edits, surface conflicts. Also fires automatically
    /// from session hooks on an interval.
    Sync {
        /// Report what would change without writing.
        #[arg(long)]
        dry_run: bool,
        /// Resolve a pending conflict by adopting the harness-native copy.
        #[arg(long, value_name = "SOURCE")]
        accept_theirs: Option<String>,
        /// Resolve a pending conflict by pushing the canonical copy.
        #[arg(long, value_name = "SOURCE")]
        accept_mine: Option<String>,
    },
}

#[derive(Debug, Args)]
pub struct ProposalsArgs {
    #[command(subcommand)]
    pub action: ProposalsAction,
}

#[derive(Debug, Subcommand)]
pub enum ProposalsAction {
    /// List proposals (optionally by status).
    List {
        #[arg(long)]
        status: Option<String>,
    },
    /// Show one proposal by id (prefix allowed).
    Show { id: String },
    /// Approve a proposal and activate its change.
    Approve {
        id: String,
        /// Replace the payload with edited JSON before activating.
        #[arg(long)]
        edit: Option<String>,
    },
    /// Reject a proposal (kept for audit).
    Reject { id: String },
}

#[derive(Debug, Args)]
pub struct LearningsArgs {
    #[command(subcommand)]
    pub action: LearningsAction,
}

#[derive(Debug, Subcommand)]
pub enum LearningsAction {
    /// Read a complete saved learning by its exact id.
    Show {
        id: String,
        #[arg(long, group = "scope")]
        user: bool,
        #[arg(long, group = "scope")]
        workspace: bool,
        #[arg(long, group = "scope")]
        domain: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// List learnings (project scope by default).
    List {
        /// User-global scope (`~/.stateroot/learnings`).
        #[arg(long, group = "scope")]
        user: bool,
        /// Workspace scope (`~/.stateroot/workspaces/{id}/learnings`).
        #[arg(long, group = "scope")]
        workspace: bool,
        /// Domain scope (`~/.stateroot/domains/{slug}/learnings`).
        #[arg(long, group = "scope")]
        domain: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Promote a candidate to active (user approval).
    Accept {
        id: String,
        #[arg(long, group = "scope")]
        user: bool,
        #[arg(long, group = "scope")]
        workspace: bool,
        #[arg(long, group = "scope")]
        domain: Option<String>,
    },
    /// Reject a candidate (archived for audit).
    Reject {
        id: String,
        #[arg(long, group = "scope")]
        user: bool,
        #[arg(long, group = "scope")]
        workspace: bool,
        #[arg(long, group = "scope")]
        domain: Option<String>,
    },
    /// Edit a learning's statement in place.
    Edit {
        id: String,
        #[arg(long)]
        statement: String,
        #[arg(long, group = "scope")]
        user: bool,
        #[arg(long, group = "scope")]
        workspace: bool,
        #[arg(long, group = "scope")]
        domain: Option<String>,
    },
    /// Mine episodic + spool into the wiki inbox (does not activate learnings).
    Distill,
    /// Pull Command Code taste (`.commandcode/taste/**`) in as candidates.
    /// Pull-only: Command Code's own learning store is never written.
    ImportTaste {
        /// Report what would be imported without writing.
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Args)]
pub struct LearnArgs {
    #[command(subcommand)]
    pub action: LearnAction,
}

#[derive(Debug, Subcommand)]
pub enum LearnAction {
    /// Record a learning (taste, convention, judgment). Active immediately.
    Record {
        /// The note to record.
        note: String,
        /// User-global scope (`~/.stateroot/learnings`). Default is project.
        #[arg(long, group = "scope")]
        user: bool,
        /// Workspace scope (`~/.stateroot/workspaces/{id}/learnings`).
        #[arg(long, group = "scope")]
        workspace: bool,
        /// Domain scope (`~/.stateroot/domains/{slug}/learnings`).
        #[arg(long, group = "scope")]
        domain: Option<String>,
    },
}

#[derive(Debug, Args)]
pub struct MemoryArgs {
    #[command(subcommand)]
    pub action: MemoryAction,
}

#[derive(Debug, Subcommand)]
pub enum MemoryAction {
    /// Add a curated fact (MEMORY.md) or USER.md note.
    Add {
        /// Entry text.
        content: String,
        /// `memory` (default) or `user`.
        #[arg(long, default_value = "memory")]
        target: String,
        /// Mark entry private (foreign harnesses cannot recall it).
        #[arg(long)]
        private: bool,
    },
    /// Replace the first matching entry/substring.
    Replace {
        /// New entry text.
        content: String,
        /// Substring to find.
        #[arg(long)]
        old: String,
        #[arg(long, default_value = "memory")]
        target: String,
        #[arg(long)]
        private: bool,
    },
    /// Remove the first matching entry/substring.
    Remove {
        /// Substring to find.
        old: String,
        #[arg(long, default_value = "memory")]
        target: String,
    },
    /// Show entries + capacity.
    Show {
        #[arg(long, default_value = "memory")]
        target: String,
    },
    /// FTS recall over memory, wiki pages, episodic, transcripts.
    Recall {
        query: String,
        #[arg(long, default_value_t = 5)]
        limit: usize,
    },
    /// Pain-driven hot-apex compaction: demote the oldest entries into the
    /// tier-2 wiki archive (deterministic), leaving a pointer in MEMORY.md.
    /// Writes auto-compact at 95% full; this command is the manual drain.
    Compact {
        /// `memory` (default) or `global_memory`.
        #[arg(long, default_value = "memory")]
        target: String,
        /// Read-only count; never a write path.
        #[arg(long)]
        dry_run: bool,
        /// Also append an LLM-summarized digest of the demoted batch (needs
        /// DEEPSEEK_API_KEY or OPENAI_API_KEY; deterministic floor without).
        #[arg(long)]
        synthesis: bool,
        /// Drain to this percent of the limit (1-99, e.g. `--to 80`); the
        /// default keeps the standard headroom target.
        #[arg(long)]
        to: Option<u8>,
    },
    /// Federate harness-native memory: pull in as observed tier (default) or
    /// push the curated brief back (`--push`).
    Sync {
        /// Restrict the pull to one harness: claude | codex | openclaw.
        #[arg(long)]
        harness: Option<String>,
        /// Report what would happen without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Push the curated brief into managed harness memory files.
        #[arg(long)]
        push: bool,
    },
}

#[derive(Debug, Args)]
pub struct ObservationsArgs {
    #[command(subcommand)]
    pub action: ObservationsAction,
}

#[derive(Debug, Subcommand)]
pub enum ObservationsAction {
    /// List observations with optional filters.
    List {
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        harness: Option<String>,
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        until: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Show one observation by id (`obs_<line>` legacy or `cap_…` capture id).
    Show { id: String },
    /// Capture/retention/corruption health of the observation store.
    Health,
    /// Search observation text/excerpt/tool fields.
    Search {
        query: String,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        harness: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
}

#[derive(Debug, Args)]
pub struct TransplantArgs {
    /// Source initialized project directory.
    #[arg(long)]
    pub from: String,
    /// Destination initialized project directory.
    #[arg(long)]
    pub to: String,
    /// Print the plan without writing.
    #[arg(long)]
    pub dry_run: bool,
    /// Required to perform the transplant.
    #[arg(long)]
    pub confirm: bool,
    /// Optional harness filter for spool rows.
    #[arg(long)]
    pub harness: Option<String>,
    /// Optional reason recorded in both receipts.
    #[arg(long)]
    pub reason: Option<String>,
}

#[derive(Debug, Args)]
pub struct WikiArgs {
    #[command(subcommand)]
    pub action: WikiAction,
}

#[derive(Debug, Subcommand)]
pub enum WikiAction {
    /// Show one page body.
    Show { path: String },
    /// Lint index/pages consistency.
    Lint,
    /// Compile mined notes into inbox/pages (deterministic; agentic when keyed).
    Compile {
        #[arg(long)]
        force: bool,
        /// Replace persisted explicit input references (JSON array; [] clears).
        #[arg(long)]
        dependencies: Option<String>,
    },
}

#[derive(Debug, Args)]
pub struct EditorArgs {
    #[command(subcommand)]
    pub action: EditorAction,
}

#[derive(Debug, Subcommand)]
pub enum EditorAction {
    /// Show detected editors and extension state (read-only).
    Status,
    /// Install or update missing/stale extensions from the verified release VSIX.
    Reconcile,
}

#[derive(Debug, Args)]
pub struct ExtArgs {
    #[command(subcommand)]
    pub action: ExtAction,
}

#[derive(Debug, Subcommand)]
pub enum ExtAction {
    /// List discovered extensions (`stateroot-*` executables on PATH).
    List,
}

#[derive(Debug, Args)]
pub struct RemoveArgs {
    /// Skip the interactive confirmation.
    #[arg(short = 'y', long)]
    pub yes: bool,
    /// Print the plan without touching anything.
    #[arg(long)]
    pub dry_run: bool,
    /// Also purge cross-scope traces of this project: workspace learnings
    /// bubble, persona-injection keys, session-registry anchors, and
    /// kimi-code/claude-code transcript sessions bound to this path.
    #[arg(long)]
    pub full: bool,
}

#[derive(Debug, Args)]
pub struct UsageArgs {
    /// Machine-readable JSON.
    #[arg(long)]
    pub json: bool,
    /// Restrict to one harness id.
    #[arg(long)]
    pub harness: Option<String>,
    /// Restrict to one exact session id.
    #[arg(long)]
    pub session: Option<String>,
    /// Restrict to records independently attributed to this plan id.
    #[arg(long)]
    pub plan: Option<String>,
    /// Restrict to one delegation id.
    #[arg(long)]
    pub delegation: Option<String>,
    /// Restrict to one peer exchange/thread id.
    #[arg(long)]
    pub exchange: Option<String>,
    /// Page size (default 50, max 200).
    #[arg(long)]
    pub limit: Option<usize>,
    /// Page offset.
    #[arg(long)]
    pub offset: Option<usize>,
    /// Explicit uncached/raw input rate per million tokens. Price is omitted without rates.
    #[arg(long)]
    pub input_rate: Option<f64>,
    /// Explicit cached-input rate per million tokens. Defaults to --input-rate when pricing.
    #[arg(long)]
    pub cached_input_rate: Option<f64>,
    /// Explicit output rate per million tokens. Price is omitted without rates.
    #[arg(long)]
    pub output_rate: Option<f64>,
}

#[derive(Debug, Args)]
pub struct DotArgs {
    /// Retain the previously shipped standalone project-store behavior.
    #[arg(long)]
    pub portable: bool,
    /// Optional canonical user StateRoot directory (for shared persona/rules/skills).
    /// Read only; no host discovery, copying or synchronization.
    #[arg(long, value_name = "DIR")]
    pub shared_state: Option<std::path::PathBuf>,
    /// Exact project root; never inferred from host sessions or registry.
    #[arg(long, value_name = "DIR")]
    pub project: std::path::PathBuf,
    #[command(subcommand)]
    pub action: DotAction,
}

#[derive(Debug, Subcommand)]
pub enum DotAction {
    /// Install/update dot skills through the canonical product projection lifecycle.
    Install,
    /// Remove only dot-owned skills; retain shared StateRoot state and other harnesses.
    Uninstall,
    /// Execute any normal StateRoot command with explicit dot provenance.
    Run {
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<OsString>,
    },
    /// Initialize through the normal project workflow and enroll dot skill delivery.
    Init,
    /// Resume the normal registered project with dot identity.
    Resume,
    /// Record agent-supplied progress and snapshot changed project files.
    Checkpoint { note: String },
    /// Write an agent-supplied canonical handoff JSON file.
    Handoff {
        #[arg(long)]
        input: std::path::PathBuf,
    },
    /// Recall project intelligence through the normal memory search.
    Recall { query: String },
    /// Read a catalogued file relative to the selected StateRoot store.
    Read {
        path: std::path::PathBuf,
        /// Read from the explicitly selected shared-state directory.
        #[arg(long)]
        shared: bool,
    },
    /// Explicit working-tree snapshot using existing Git plumbing.
    Snap {
        #[arg(long, default_value = "dot snapshot")]
        reason: String,
    },
    /// Print the bundled dot workflow skill for a supported loader or explicit reading.
    Skill,
    /// All other native subcommands (plan, memory, learnings, rules, mcp, fork...).
    #[command(external_subcommand)]
    Native(Vec<OsString>),
}

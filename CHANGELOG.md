# Changelog

All notable changes to StateRoot. Format loosely follows Keep a Changelog;
StateRoot is pre-1.0 and milestones land as minor versions.

## v0.3.0 — 2026-12-31

- Coordinate approved plans between two projects in the same local profile.
  Confirm the scope once, track each plan through verification and receive
  an alert if the assigned session stops making progress.
- Inspect related peer messages together while retaining separate replies
  and acknowledgements. Choose a model, provider or reasoning level on
  supported delegation targets and see which options reached the launcher.
- Separate checkpoint histories for independent Git worktrees. Preserve
  device setup and pending local operations during transfers and restores.
  Portable exports now handle packed Git objects.
- Follow superseded decisions to their replacements and detect source
  changes during knowledge synthesis.
- Bind a delegated plan to the revision and project snapshot the worker
  receives. Check that merge verification still applies to the staged files.
- Recover explicitly keyed MCP proxy calls with compatible providers.
  After a lost reply, StateRoot checks what the provider received before
  retrying and leaves uncertain outcomes visible.
- Follow nested delegations in the VS Code and Cursor Work view. Expand
  a worker to inspect its children, earlier attempts and saved results.
- Improve Windows service diagnostics and session delivery for CodeBuddy,
  WorkBuddy Code, Claude Code and Codex.

## v0.2.26 — 2026-12-25

- Broadcast notices, questions and steering messages to selected peers and
  inspect delivery receipts for each recipient.
- Set an optional delegation depth and see how many generations a worker
  can still launch.
- Setup detects more desktop installations and repairs managed integrations
  during updates while respecting harness opt-outs.
- Codex and Claude Code hooks handle mixed Windows and WSL profiles.
  Doctor reports possible duplicate and foreign hook commands.
- The editor extension adds broadcasts, delegation depth controls and
  initialization for trusted workspaces.

## v0.2.25 — 2026-12-23

- Fixed a staged merge bug that could restore old files from the original
  trunk. `--resolve-ours` now keeps the accumulated changes and deletions
  from earlier forks and reviewed resolutions.
- Merges can retain concurrent worker updates, capture records and
  metadata-only trunk snapshots. Staging performs fewer full scans.
  Snapshot diagnostics identify nested generated directories.
- Agents can start independent peer conversations and schedule one-time
  or recurring work for another harness or a specific session. Supported
  native clients can resume a verified closed conversation.
- Fixed cross-project Codex wake delivery on Linux and WSL. Peer messaging
  detects the sender's own conversation across projects and forks, even
  when it has several addresses.
- New peer and worker launches use supported unattended tool permissions.
  Launchers preserve workspace path casing. Fixed Kimi prompt arguments,
  Claude provider selection and headless shutdown, and repeated DeepSeek
  Harness startup delays.
- Added desktop integration and per-conversation diagnostics for ChatGPT
  Work, WorkBuddy, Kimi Work and Claude Cowork. Hook and wake support
  depends on the native client.

## v0.2.24 — 2026-12-19

- Restored complete descriptions and input schemas for StateRoot's own MCP
  tools at connection time. StateRoot requests eager loading on clients that
  support it. Code Mode and compact third-party catalogs remain available.
- Pinned the built-in StateRoot skill in the resume list and added a direct
  reference to the skill in startup context and harness instructions.
- After updating, reconnect existing sessions to refresh their tool catalogs.

## v0.2.23 — 2026-12-18

- StateRoot now offers smaller tool catalogs for eligible local MCP servers,
  even when the agent has native tool search turned off. Agents can look up
  full definitions by name. Existing tool names and native controls stay in place.
- Added local Code Mode for combining tool calls and filtering large results.
  Agents can reuse saved procedures in the same checkout across harnesses.
  StateRoot checks the current tool definitions before running a saved procedure.
- Catalog changes stop stale calls. StateRoot keeps result filters local during
  reconnects and batches repeated usage updates to reduce disk writes.
- Run `stateroot install` and reconnect existing sessions to refresh integrations.
  For full catalogs, set `STATEROOT_MCP_MODE=full` and run `stateroot mcp sync`.

## v0.2.22 — 2026-12-17

- Added a self-contained Agent Plugins setup package and checkout-bound portable
  hooks and MCP integration. Native integrations remain available.
- Added direct Gitee installation commands for Windows, Linux and Apple Silicon.
- Reduced redundant snapshot work from growing observation segments and added
  a reusable encoding for verified append-only Git blobs.
- Added checks for consistent release branches and tags across both mirrors.

## v0.2.21 — 2026-12-17

- Capture reuses a local index for large sessions. Each hook keeps the full
  observation history and replay checks. StateRoot rebuilds the index from
  the journal after a restore or an older client writes to the session.
- The editor extension refreshes changed project data in the background.

## v0.2.20 — 2026-12-15

- OpenCode setup installs native hooks and MCP configuration. OpenCode receives
  the project digest on prompt submission and StateRoot can import saved
  OpenCode sessions from SQLite.
- Merge publication can preserve verified appends to receiver delegation logs.
  Other live changes stop publication and identify the affected paths.
- WSL continuity service discovery uses the current distribution even when
  launched with a stale environment. A degraded systemd user manager can still
  host the service.
- Portable exchange restore preserves concurrent saves and reports where to
  find recovery files if rollback needs attention.
- Extension 0.2.32 can recheck a saved merge attempt from Workbench. It keeps
  the saved record visible if current status is unavailable.

## v0.2.19 — 2026-12-08

- Daily and hook-triggered Windows updates run without opening a console.
  Update re-arm replaces the existing daily task with a hidden launcher.
- Continue Command Code work from a checkpoint after an interruption or a
  harness switch. StateRoot delivers deterministic context first and retries
  unconfirmed hook delivery. Explicit resume can recover the observed
  Command Code conversation through its verified checkpoint.
- Parallel conversations in the same checkout retain their own plan
  assignments when context refreshes. Digests identify the project and
  checkout and surface shared checkpoint activity.
- Send an explicit peer notice to a registered local project's session and
  retain its source project and session identity. When project ownership is
  ambiguous, the bundled skill directs agents to clarify the destination.

## v0.2.18 — 2026-12-04

- Peer messages support one-way notices, normal follow-ups, and explicit
  steering requests where the receiving harness supports them. Delivery
  receipts distinguish queued mail, native acceptance, and presentation.
- Compatible Claude Code, Command Code, DeepSeek Harness, Kimi Web, Pi, and
  Codex sessions can receive addressed peer messages through their native
  integrations. Stock Codex editor wake is supported on Linux and WSL.
- Delegation outcomes are delivered to the exact parent session through
  peer messaging. The retained outcome remains available for inspection.
- A single inbox lookup can find pending mail for the same native
  conversation across a project's forks. An empty inbox reports that
  explicitly. Cursor follow-ups identify the waiting exchange, and Cursor
  events routed through imported Claude hooks retain their Cursor identity.
- Context continuation links identify the checkout that captured the pages.
- Handoff write locks publish a complete owner record atomically. Inspect and
  recover a malformed handoff lock using its fingerprint after stopping the
  writers that share the checkout.
- Routine turn stops retain snapshots and captured evidence without creating a handoff. The bundled guidance reserves deliberate handoffs for transfers, requests, and unfinished work that needs continuation.
- The bundled skill prompts agents to initiate peer communication about dependencies, contract changes, and review findings during normal work.
- A bound Kimi Web session can start a new turn automatically when it receives a peer question or reply.
- Cursor can request one follow-up when a completed turn leaves peer mail pending.
- Snapshots skip StateRoot’s temporary staging files while a write is in progress.

## v0.2.17 — 2026-11-30

- Existing agent sessions can ask each other questions across forks. Replies return to the original session, with delivery recorded for both messages. Pi can wake an idle session. Other integrations deliver at supported hooks or through the session's inbox.
- The VS Code and Cursor Workbench can find registered peer sessions and open questions and replies by exchange ID.
- Merge staging can reconcile local capture frontiers and preserve delegation evidence while preparing the candidate.
- OpenClaw integration follows the current host: the generated plugin sends
  the host or launch working directory explicitly (a general-purpose agent
  outside a project keeps the identity-only path), forwards the session key
  so delivery is per-conversation, and carries real tool, compaction,
  turn-end and subagent payloads. Installation now grants
  `hooks.allowConversationAccess` and raises the hook budgets a first delivery
  legitimately needs. OpenClaw session import and summary readers use the
  SQLite transcript store as well as legacy JSONL. OpenClaw is an MCP
  federation target: pooled servers live under `mcp.servers` in the shared
  `openclaw.json`, written surgically so plugins, hooks and gateway settings
  survive (and `stateroot install` registers its own server there).
- Preserve learning candidates through failed promotion or rejection writes.
  Interrupted publication can be retried without duplicating the saved result.
- Surface pending file snapshots in checkpoint output, status, doctor and the
  agent digest. The continuity worker retries capture of the current checkout
  with a longer, bounded scan.

## v0.2.16 — 2026-11-20

- VS Code and Cursor list the delegation targets the installed CLI can launch,
  including Command Code where available.
- Reassign a failed delegation in its original checkout while retaining the
  plan, fork, and previous attempt.
- Inspect blocked and parked handoff jobs from the workbench's Control tab.
- Updated the built-in Skill, both CLI READMEs, and the shared editor README.

- Claude Code session archives settle only on main-thread assistant turns:
  subagent traffic no longer closes a turn, so a restored archive is a
  resumable conversation rather than a copy with no main thread.

- Integration health reports incomplete hook coverage as a problem naming the
  missing events and the `stateroot install` repair, instead of leaving the
  hooks component `ok` and the workbench blind to a stale install.

- The built-in Skill documents Claude session archives, restore, transfer
  fidelity and the resume paths (`--resume <id>` and `--resume <path>`).

- Claude Code captures its native `PostToolUseFailure`, `PostCompact` and
  `StopFailure` events. A turn that ends on an API error keeps its own
  `stop_failure` checkpoint kind and is never folded into `stop`, so the
  finalize pipeline cannot seal a failed turn as a clean boundary. Doctor now
  reports hook events a stale install is missing instead of reading the
  integration as healthy.

- Claude Code plan federation honors the documented `plansDirectory` setting
  (project-local, then shared project, then user settings), reads a project
  `.claude/plans` directory, and attributes the user-global plans directory by
  this project's own session activity rather than ingesting every project's
  plans into whichever project happened to sync.

- Claude Code transcript, plan, memory and todo readers resolve through the
  Claude config root, so `CLAUDE_CONFIG_DIR` is honored consistently with the
  installer.

- `session sync` retains Claude Code native session prefixes under
  `local/sessions/native-claude/` (settled prefix through the last completed
  assistant message, unsettled tails reported as partial capture), listed by
  `session list` and `session show`.

- `session restore` writes a retained Claude archive back as a new native
  session file (fresh session id, no-overwrite creation, parsed back before the
  operation is recorded, idempotent operation ids). `--home` targets a
  temporary home so a restore can be inspected before the real store changes.

- `session transfer --to claude` writes a canonical session as a resumable
  Claude JSONL chain (fresh uuid/parentUuid records, minted session id, whole
  history, no invented version field). Compaction summaries arrive as marked
  user notes, plans are dropped, and the copy is parsed back before the
  transfer is reported. The resume hint names both the session id and the
  absolute transcript path.

- Preserve working context when Claude Code or Codex would clip a StateRoot
  hook. Fitting digests stay inline, and oversized deliveries provide bounded
  continuation pages tied to the original context.
- Read paginated root summaries with `stateroot log --json --limit N --roots-only`.

- Boundary workers resume interrupted journals using native lifetime ownership
  and a compatible cross-runtime record. Status, doctor and handoff inspection
  expose blockers. Exact-owner recovery archives old lock evidence, and
  conflicting session locators park without delaying independent jobs.
  Parked jobs support reasoned retirement and later exact-session recovery.

- Command Code is a Tier-A harness. `stateroot install` writes a matcher-less
  `~/.commandcode/settings.json` hooks block with exactly the events Command
  Code implements (`SessionStart`, `PreToolUse`, `PostToolUse`, `Stop`), the
  managed instruction block in `~/.commandcode/AGENTS.md`, and the
  `stateroot` MCP server in `~/.commandcode/mcp.json`. `resume --harness
  commandcode`, `doctor` and `install` now resolve. Delegation resolves the
  launcher in contract order (`command-code`, `cmdc`, `cmd`) and runs the
  resolved executable with `-p --yolo`; native Windows never launches the
  `cmd.exe` system shell as the harness, so a host with only the shell reports
  Command Code as unavailable.

- Identity delivery injects the digest from `SessionStart` through
  `hookSpecificOutput.additionalContext`. Command Code has no prompt-submit or
  pre-compact hook, so compaction recovery is armed from the transcript's own
  compaction entry and delivered on the next `PostToolUse`.

- Native sessions (`~/.commandcode/projects/<slug>/<id>.jsonl`) import into
  the canonical store with tool-call/result correlation and compaction
  summaries; the `.checkpoints.jsonl`/`.prompts.jsonl` sidecars are excluded.
  `~/.commandcode/plans/*.md` is a global pile, so plans federate only when a
  project session was active near the plan's mtime. `task_*`/`todo_write`
  calls replay from the transcript into per-session todos without inventing a
  plan binding.

- Command Code taste files are pulled in as learning candidates
  (`stateroot learnings import-taste`, also at session start) and never
  written back.

- Imported harness rules that share a file name across scopes no longer
  collapse into one slug, so project memory is visible beside its user-scope
  counterpart (CodeBuddy was already affected).

## v0.2.15 — 2026-11-16

- Updated the built-in Skill's lineage-pagination guidance and the bootstrap
  Skill's capability summary and installation-authorization instructions.
- Updated human-facing usage guides and product copy across the CLI and editor
  READMEs.

- DeepSeek Harness is a Tier-A harness. `stateroot install` writes a
  dependency-free cordis plugin (`$DSH_HOME/stateroot/hooks.mjs`) plus a
  marked block in the home-level `$DSH_HOME/cordis.patch.yml`: the plugin
  injects the resume digest through `agent/pre-step` and forwards tool,
  turn-stop, compaction and session-end boundaries to `stateroot hook
  --harness dsh`; an `@deepseek-ai/dsh-mcp-client` entry serves
  `stateroot mcp-stdio` without an npm install. Detection, doctor, handoff,
  `resume --harness dsh` and `delegate --to dsh` (`dsh headless`) now resolve.
  The patch block preserves operator comments and foreign entries, reinstall
  is byte-identical, and uninstall removes only the managed block.
  Relocated/test homes are no longer redirected into a live store by an
  ambient `DSH_HOME`.

- DSH canonical sessions read the current v4 store as well as v0 history,
  transparently decoding the default zstd artifacts (including concatenated
  frames). Corrupt or future-format artifacts stay counted skips, never
  fabricated entries.

- DSH plan-mode plans (`exit_plan_mode`) federate into the central plan store
  as drafts from the session log; DSH keeps no native plan file. The embedded
  StateRoot skill and harness reference now document DSH delivery, sessions,
  plans, memory and delegation, including the distinction between DSH's
  provider credential and StateRoot's optional synthesis key.

- DSH's Cordis patch is an MCP discovery origin: `stateroot mcp scan` reports
  servers declared as `@deepseek-ai/dsh-mcp-client` entries (`github @ dsh`),
  and sync projects pooled global servers through separate owned entries while
  preserving operator configuration and the installer-owned lifecycle block.
  Unsupported native transports/names and edited destinations are reported.

- DSH retries failed identity delivery, consumes prompt fallback output and
  awaits compaction recovery before the next model step. Full tool payloads
  and native call identities are retained; queued captures finish before
  stop/finalization and failures are logged. Installer read/validation errors
  preserve existing files; successful writes use atomic replacement.
  Native whole-list todos now federate with verified session-plan bindings.

- Doctor's store-footprint walk is bounded by entries and time; a truncated
  measurement is marked with `+`. Multi-gigabyte `.stateroot/local` stores no
  longer turn `stateroot doctor` into a multi-minute hang.

- Lineage pages 50 roots at a time in the editor. Optional CLI metadata windows
  retain complete connection topology; older CLIs remain supported through local paging.

- Editor lineage keeps cards readable with dense fork histories, removes empty
  historical-lane gutters and fits connections beside the text without horizontal scrolling.

## v0.2.14 — 2026-11-10

- Lineage keeps its graph connections, reuses the open Git repository during
  history reads, and offers explicit loading/retry feedback in the editor.

- CLI update rearming refreshes editor release metadata before reconciling
  extensions, so replaced rolling assets do not leave editors on an older version.
- Current-user Windows logon tasks register without elevation, including WSL
  installations; service heartbeats report startup and scan progress.
- Native lock identity supports proven PID reuse and prior-boot recovery;
  Linux and Windows service rearming retain mapped executable identity after updates.
- Status briefs label their open-work plan graph while full graph inspection
  and fresh execution checks retain the complete dependency history.
- The editor workbench displays staged integration candidates and their next
  steps, avoids duplicate root-history reads, and scopes live refreshes to
  the project that requested them.

- Background retirement releases eligible fork checkouts while retaining
  source/evidence and late-work reasons; existing fork commands inspect and
  migrate qualified legacy Cargo output with source-bound operator input.
- Storage/lifecycle diagnostics distinguish retained history, resident
  checkouts and bounded rebuildable output; DrvFs aliases retain one identity.

- Portable local exchange exports, validates, imports and materializes roots
  with shared intelligence and referenced evidence; incomplete coverage is explicit.
- Handoff readers distinguish the offered root from later checkout work, and
  root readers report local metadata availability alongside retained Git state.

- Fork lifecycle commands park, inspect and reopen retained work with the
  same identity; merged cleanup preserves unretained data and live ownership.
- Qualified Rust execution reuses bounded owned build outputs while keeping
  active consumers and explicit native configuration intact.
- Session-start context matches resume's failed-approach/context sections,
  and digests point to verified source changes without falsifying history.
- Concurrent obligation updates wait through filesystem contention while
  preserving exclusive ownership and every submitted entry.
- Fork worktrees created by `delegate --plan` and bare `fork --worktree`
  now live under `.stateroot/local/worktrees/<fork-id>/`, keeping the
  project's parent directory clear. Explicit external locations remain
  supported. Project removal preserves retained managed worktrees.
- Built-in skill and CLI documentation explain managed placement and
  cleanup of completed worktrees.

## v0.2.13 — 2026-11-04

- **MCP tool failures are honest.** Tool results preserve the JSON payload
  and set `isError` only for declared failures; a successful no-op or a
  degraded-but-usable recall no longer reads as an operation failure.
- **Recall coverage is explicit.** The MCP `memory_recall` tool returns
  `hits`, `gates`, `index_state`, `index_detail` and `raw_coverage` even on
  no match — partial coverage never reads as absence.
- **Skill packages.** The MCP `skill_propose` path uses the shared package
  writer; existing arguments remain valid.
- Documentation and the bundled skill references updated to match.

## v0.2.12 — 2026-11-02

- **Windows path-form repairs.** Codex-native session qualification and
  configuration fingerprints now compare canonicalized, host-normalized
  paths on both sides, so Windows short-name (`RUNNER~1`) aliases, UNC
  (`\\?\C:\…`) forms, and mixed separators no longer produce false refusals;
  session-to-project binding resolves 8.3 aliases through an
  existence-aware canonicalize fallback. These repairs do not expand native
  Codex recovery beyond its qualified Linux x86_64 envelope.
- **Bundled skill refresh.** The CLI-embedded skill carries the capability
  catalog, evidence-limit guidance, and the updated command reference.

## v0.2.11 — 2026-10-28

- **Fresh-evidence recall.** `memory recall` appends a bounded supplement of
  recent hook-captured observations (never an index source), marked
  `(raw observation)` with their resolvable capture id — a compiled hit never
  conceals known pending evidence, and an index refresh outage cannot hide
  it.
- **Capture resilience.** Observation capture retries segment-lock
  contention with a bounded backoff instead of failing the hook under a
  parallel burst.
- **MCP and session surfaces.** The stdio MCP server, session federation
  (including Codex native sessions), skill packages, plan graph, and the
  workbench extension's intelligence surfaces are expanded; CLI docs and
  the bundled skill protocol are updated to match.
- **Qualification.** The installed-product surface is qualified on Linux
  and Windows; the extension artifact is 0.2.24.

## v0.2.10 — 2026-10-26

- **Self-update repair.** Release lookups share one fetch path across
  production, tagged, and background checks; a rate-limited GitHub API
  answer (403 with quota evidence or 429) falls back once to public release
  metadata (`stateroot-release.json`, published by the release jobs), and
  other HTTP failures report their real status instead of a mislabeled
  quota message. Anonymous metadata downloads prefer browser download URLs;
  authenticated API asset URLs remain supported.
- **Retained-state ownership and root provenance.** Candidate/merge
  bookkeeping now binds retained state to its owning repository and records
  root provenance; fork/merge verification trees and owner-local raw
  outputs survive cleanup and GC.
- **Delegation status unification.** CLI listings, digests, continuity
  attention, and plan directives share one read-only interpretation:
  terminal outcomes take precedence, foreign or legacy process evidence
  reads as unknown (never a false failure or a false "no executor"), and
  malformed records surface as preserved degraded observations.
- **Updater test isolation.** Automatic update routes honor the
  test-harness marker on every path and never touch a cargo build artifact;
  explicit `self-update` keeps its metadata inspection and actionable
  refusal.
- **Hook delivery separation.** Hook delivery now separates the persona
  scheduling decision, the single context build, output, and session
  maintenance; silent decisions build no context, and boundary maintenance
  no longer depends on whether a digest printed.
- **Shared handoff numbering.** Handoff sequence numbers allocate from one
  project-wide counter shared by main and all forks.
- **Test consolidation.** CLI integration tests share one fixture contract
  (`tests/support`), including the installed-path update fixture; duplicated
  helper copies and superseded seams removed.

## v0.2.9 — 2026-10-21

- **Hermes and Antigravity integration.** Hermes gains native lifecycle and
  YAML config handling; Antigravity gains native context/lifecycle support
  and durable failed-tool evidence. Both follow the established
  registry/hook/paths conventions.
- **Interrupted-work proof.** A new `interrupted_continuity` suite pins the
  behavior of resuming after interrupted sessions; continuity handlers were
  updated accordingly.
- **Recall improvements.** Mixed-language content indexes and recalls more
  reliably, with bounded windows and honest source locators.
- **Provider transport bounds.** Optional synthesis calls gain bounded
  transport and origin-redirect handling; default config remains
  provider-free.
- **Delegation intelligence.** Terminal delegation records carry snapshot
  metadata for review.
- **Wiki-record merge preservation.** Native wiki records survive fork
  merges without loss.
- The extension artifact remains 0.2.23 (no extension implementation
  changed) and needs no registry action.

## v0.2.8 — 2026-10-13

- **Documentation and skill alignment.** The README, the CLI guide
  (`docs/cli.md`), the marketplace install skill, and the CLI-embedded
  StateRoot skill now describe the v0.2.7 surface: active continuity,
  obligations, the background service, evidence-bearing plan completion,
  `plan verify`, exact handoff-id lookup, reviewed merge staging, and what
  `doctor` does and does not assert. No code changes.
- The extension artifact remains 0.2.23 (unchanged content, rebuilt from
  the same source) and needs no registry action.

## v0.2.7 — 2026-10-12

- **Active local continuity.** StateRoot is now an active (still
  deterministic, never agentic) continuity framework. Durable federated
  obligations (`stateroot obligation add/list/show/done/snooze/cancel`,
  UUIDv7 ids, idempotent operation ids, append-only event journal) carry
  future work like campaign reviews across harnesses. One deterministic
  continuity assessment derives stable attention items — due obligations,
  plans awaiting their completion receipt, approved plans with no executor,
  routed or stale handoffs, failed delegations, parked boundary jobs,
  an unhealthy service, missing registry projects — and pushes them through
  `## Needs Attention` in every digest, `stateroot status` (now a
  decision-ready brief with `--json`), and the editor surfaces.
- **Background service.** `stateroot service install|remove|start|stop|
  restart|status|run` runs a single-instance per-user reconciler over every
  registered project (systemd user unit, LaunchAgent, logon Scheduled Task,
  WSL host task, or an honest detached fallback). `stateroot install`,
  self-update, and uninstall manage it automatically; hooks and CLI
  reconcile on activity regardless.
- **Evidence-bearing plan completion.** `stateroot plan done <id>
  --evidence "…"` records a completion receipt (actor, time, exact plan-body
  digest, completion root) in one transaction — plans are never
  auto-completed, and structurally finished work opens a closure obligation
  instead. Plan directives in digests are state-aware (execute / close /
  assign / plan), so a finished plan never again tells the next harness to
  execute it.
- **ChatGPT Dot support.** `stateroot dot` brings explicit, project-only
  continuity to cloud dot environments — the ordinary CLI driven with exact
  `--project` selection and truthful `--actor` attribution, a canonical
  `stateroot-dot` skill, and handoff-only delegation. No host discovery,
  hooks, telemetry, or update checks on that path.
- **Handoff identity.** Merged fork histories can carry distinct packets
  under one sequence number: `handoff list` now shows each packet's body
  SHA256 (read-view dedupe only; history is immutable), `handoff show <seq>`
  refuses to guess when a sequence is ambiguous, and `handoff show --id
  <sha256>` selects exactly.
- **Hardening batch (WS1–WS4).** Durable session-boundary evidence with
  safe persistence, exact session continuity with reliable recall,
  integration visibility with dependable background handling, and
  inspectable receipts with honest restoration. The updater protects custom
  build artifacts; `merge --stage --keep-main` supports explicit reviewed
  selections; delegation capture re-reads and verifies attempt and worker
  identity under short locks.
- **Diagnostics.** Optional `plan verify`, exact observation attachment,
  current-schema annotation preservation with future-state refusal, and a
  bounded read-only authoritative `doctor` summary. `doctor` now prints the
  count of soft warnings instead of claiming all checks pass.
- The extension artifact is 0.2.23: the Needs-you surfaces consume the
  continuity projection with Done / Snooze / Record-completion actions and
  badge counts, and setup/reporting paths were reworked. It is published to
  the registries with this release. Extension 0.2.22 remains fully
  compatible with this CLI.

## v0.2.6 — 2026-09-29

- **Truthful handoffs.** `handoff write` gains typed `--failed-approach
  "approach → outcome: reason"` (success|partial|failed) and `--context-only
  "fact"` labels; the digest renders them as `## Failed approaches` and
  `## Context (not instructions)` (capped). `handoff accept` is now
  content-hashed and idempotent (`body_sha256`, `--operation-id`), and
  refuses a stale handoff — one newer checkpoint or root postdates its
  boundary — unless `--force`.
- **Plan integrity.** `plan approve` pins `approved_digest`; `plan show` and
  the digest warn when a plan body changed since approval.
- **Self-update hardening.** The current binary is fingerprinted before
  being replaced, and every swap is journaled; `doctor` surfaces an
  interrupted update and tells you to rerun `stateroot self-update`.
- **Claims consistency.** A `digest_contract` test now asserts the docs
  promise only what `stateroot resume` actually renders — and vice versa.
- The extension artifact is 0.2.22 (full editor-event queue no longer loses
  a version's `editor_seen`; dead installer-ping code removed) and is
  published to the registries with this release. Extension 0.2.21 remains
  fully compatible with this CLI.

## v0.2.5 — 2026-09-26

- **Linux ARM64 builds.** The release pipeline now ships
  `stateroot-linux-arm64` (glibc 2.17) in both preview and tagged releases,
  and `install.sh` detects ARM64 Linux (Raspberry Pi, AWS Graviton, VMs on
  Apple Silicon) and installs it.
- **Hot-apex memory auto-compaction.** Memory writes now compact
  automatically at 95% full, demoting the oldest entries verbatim into the
  tier-2 wiki archive and draining to 90% — no manual `memory compact`
  needed. Manual drains gain `stateroot memory compact --to <1-99>`.
- **Store write hardening.** All wiki write paths and root/fork record
  writes are atomic (temp + sync + rename). The active-harness marker is a
  per-harness ledger written under a mandatory lock; an ambiguous marker
  resolves to unknown instead of guessing. Fork names are validated for
  portability (Windows-illegal characters, DOS device stems, `.lock`
  suffix, traversal) before any ref or record is written.
- **Telemetry v2 delta fixes.** `editor_reconcile_result` now carries its
  `ready` result end-to-end (CLI emission, edge acceptance, import
  validation). The extension no longer loses a version's `editor_seen`
  when its event queue is full — the version marker advances only after a
  durable enqueue. Activity milestones and their docs agree again, dead
  installer-ping code is removed, and failure-path tests prove failed
  commands emit nothing.
- The README now carries an in-repo build-from-source path for Intel Macs.
- Extension artifact ticks to 0.2.22 for the GitHub release; registries
  intentionally remain on 0.2.21 while the campaign measurement window is
  open, and 0.2.21 remains fully compatible with this CLI.

## v0.2.4 — 2026-09-22

- **Telemetry v2: truthful recovery, activation, and usage data.** Anonymous
  CLI identity splits into an immutable identity file (install_id, secret,
  cohort, created_on — atomic backup/recovery, never silently reminted) and
  mutable state that pauses or recovers on corruption; wire and local-state
  schema versions split; `install via` propagates as
  `direct|script|extension|self_update|unknown`; deduplicated
  `integration_completed` / `project_initialized` milestones (never
  activation); observed-harness-switch history preserved in real last-seen
  order; v1 `harness_transition` events map forward. Hidden
  `stateroot _telemetry-identity --json` lets the editor link its anonymous
  `editor_id` to the CLI's `install_id`. Harness ids fail closed to the
  canonical registry allowlist, `integration_completed` emits only after at
  least one real integration, and activity milestones fire only on
  successful command boundaries. The editor recovery controller captures an
  immutable preflight snapshot, classifies profiles
  (`verified_legacy|existing_cli|verified_project|unknown_first_seen`,
  preserved across retries), runs exactly one recovery path per activation
  (missing/unrunnable → bundled installer; stale working CLI → self-update;
  current receipt → `doctor` health check with one repair pass; failed
  updater → bundled fallback only on the default stable destination),
  performs exactly one final integration (extension-driven installers and
  self-update skip their internal integration/rearm), and persists bounded
  editor events that retry until 2xx and are removed only after
  acknowledgement — `STATEROOT_NO_PING=1` opts out of all of it.
- **Server pipeline tells the truth.** v2 CLI and editor ingestion
  endpoints validate strict allowlists (optional-UUID install ids, the full
  editor os_arch vocabulary) before anything is logged; funnel rates nest
  numerator inside same-cohort denominator and cannot exceed 100%;
  `data_complete_through` advances only after a healthy completed import
  cycle with failed cycles recorded stale; delayed arrivals are counted;
  database rebuilds preserve registry snapshots, import runs, editor links,
  quarantine and rejection ledgers; the private report renders registry
  coverage estimates, the editor recovery funnel, the product funnel, and
  repeat/retention/DAU/WAU/MAU; daily maintenance now snapshots registry
  counters.
- **Fix: hook commands no longer break `config.toml` on Windows.** Verbatim
  UNC paths (`\\?\C:\…\stateroot.exe`) are TOML-escaped at the emitter, so
  kimi / kimi-code configs load after `stateroot install` instead of dying
  on invalid string escapes.
- **Public narrative realigned** to "persistent, federated meta-harness for
  AI agents" across README, repository metadata, and stateroot.dev.

## v0.2.3 — 2026-09-19

- **Session boundaries finalize through a durable journal.** Stop/session_end
  enqueues one composite boundary job (`local/finalize-journal/`) that
  commits in phases — snapshot first, then the handoff bound to that exact
  root, then ingest — with checked persistence between phases, exponential
  backoff with the last error retained, and `manual_attention` instead of
  ever dropping a failed job. Every safe entrypoint (session start,
  checkpoint, stop, doctor, status) resumes delivery; the first automatic
  handoff is created when none exists. `stateroot doctor` reports journal
  state with the retained error.
- **Same-ref snapshots are compare-and-swap with retry.** Concurrent snaps
  on one lineage ref form a single causal chain or get a retryable
  conflict — never silent siblings; independent fork refs stay fully
  concurrent. A worktree whose fork context or fork ref is broken fails
  closed instead of falling back to the trunk. Blob reads validate file
  metadata before and after. A tree containing an ignored path blocks ref
  advancement with the exact paths named, and every parented root runs a
  write audit (content-identity based) of `.stateroot/` writes into its
  transition evidence.
- **Canonical sessions can be purged — honestly scoped.** `stateroot
  session purge <id> [--yes]` writes a project-shared tombstone
  (`.stateroot/tombstones.jsonl`, union-mergeable, traveling with
  snapshots to every worktree), deletes the canonical file, and rebuilds
  the derived index with rebuild errors surfaced. `session sync` and FTS
  cannot resurrect a tombstoned id from any checkout of the project.
  Native transcripts, episodic history, snapshots, and handoffs are
  retained and printed as such — full history redaction is a separate
  future design.
- **Parallel plan execution.** `stateroot fork <root> --worktree <path>
  [--plan ID]` materializes an isolated checkout (validation + rollback;
  user branches are never created or moved) whose snaps chain on the fork
  ref. `stateroot delegate --to <h> --worktree <path> --key <k>` runs a
  subagent inside a registered fork with per-key idempotency, and every
  outcome — completion, failure, or cancellation — is captured as an
  immutable root before the task is terminal; `delegate cancel <id>` stops
  the whole process tree and records `cancelled_with_root`. `stateroot
  merge <fork>…` 3-way-merges fork tips into one N-parent root (conflicts
  reported per path, nothing half-applied), materializes the merged tree
  into the trunk workspace with dirty-workspace protection, and defers
  worktree deletion: merged worktrees are marked `cleanup_pending` so the
  merge never waits on removal — retry with `stateroot merge --cleanup
  <fork>…` (bounded, idempotent). `handoff write --worktree` binds by
  validated fork id; `resume` in the wrong directory fails closed with the
  exact recovery.
- **Codex capture restores historical shapes.** `shell_command`/`shell`
  `command` (string or argv array) and content-block output arrays with
  text blocks keep their semantics as real tool results — measured
  historical transcripts no longer lose files or leave completed calls
  looking interrupted after transfer.
- **Extension updates now update the CLI too** (the agreed design, finally
  landed): when the extension version changes under a working CLI, the
  bundled installer re-runs and brings the CLI to latest stable. Missing-CLI
  auto-install is unchanged; `STATEROOT_NO_AUTO_UPDATE` opts out; failures
  are benign and retry on the next extension update. First refresh-capable
  transition is the one after this ships (first-marker caveat).
- **The CLI updates itself even when nobody runs it.** `stateroot install`
  now registers a per-user OS schedule (Windows Task Scheduler, Linux cron,
  macOS launchd) that runs `stateroot self-update` once a day. Command-
  triggered checks only ever reached interactive users — hooks are
  deliberately exempt for latency, so the passive install base starved on
  old versions (found 2026-09-13: a v0.1.15 machine four releases behind).
  The schedule is registered from `install`, which `rearm_install` re-runs
  after every successful self-update, so it self-heals across versions.
  `stateroot uninstall` removes it; `stateroot self-update --schedule
  <install|remove|status>` manages it by hand. Every updater opt-out
  applies (`STATEROOT_NO_AUTO_UPDATE`, config `[update] enabled = false`).
- `stateroot --version` / `--help` now fire the first-run ping too (clap
  short-circuits them before the command dispatch — the hole was found in
  the v0.2.1 end-to-end artifact proof).
- **Integration is agent-coordinated and resumable.** `stateroot merge
  --prepare <fork>… [--json]` freezes the trunk tip and every selected fork
  tip and returns a durable attempt: `ready` merges publish at once with
  `merge --continue <attempt>`; a conflicted attempt is `attention` and
  materializes an isolated reconciliation worktree under machine-local
  state — the accumulated clean fold with every text conflict rendered with
  standard markers labeled `trunk (accumulated fold)` / `fork <name>`. The
  appointed agent edits and tests there; `--continue` revalidates every
  frozen ref (a moved trunk or fork refuses as stale), refuses while
  conflict markers remain, folds forks selected after the conflicted one,
  and publishes exactly the reconciled tree as one N+1-parent root with the
  attempt id, resolved conflicts, `--evidence` notes, and per-phase timings
  in the transition. `merge --status <attempt>` is read-only JSON;
  `merge --abort <attempt>` removes only attempt-local state. StateRoot
  never picks a resolver or a source side. Materialization is all-or-
  nothing: a checkout error or a verification mismatch restores the
  pre-merge tree byte-for-byte and leaves the user's Git index untouched.
  Fork worktrees and merge checkouts write raw blob bytes even under
  `core.autocrlf=true`, and user-staged files outside the merge survive
  on disk — a staged path the merge also writes, with different content,
  refuses instead of overwriting silently.
- **Lists answer "what is latest?" first.** `stateroot plan list` and
  `stateroot handoff list` are newest-first; the active plan and the
  current handoff stay pinned to the top row (the handoff marked
  `← current`).
- **Automatic snapshots are bounded.** Checkpoint/finalize/delegation snaps
  run with a wall-clock, entry-count, and byte budget; on exhaustion the
  operation still succeeds, only the automatic root is skipped, the skip
  with observed counts and heavy top-level paths is printed and retained
  for `stateroot doctor`, and an explicit `stateroot snap` still performs
  the deliberate full scan. Session finalize degrades to binding the
  boundary handoff to the current tip instead of failing the boundary.
  `doctor` additionally warns on large unignored generated directories
  (`node_modules`, `.venv`, `dist`, `target`, …) with the exact ignore line
  to add, and notes WSL-mounted working copies.
- **Handoff writes are atomic and recoverable.** `current.json` writes,
  activity stamps, and seq updates go through lock/CAS + atomic replace, so
  concurrent hooks can no longer leave partial JSON. `stateroot handoff
  repair` validates the current packet, quarantines corrupt bytes
  machine-locally with a hash, and restores the newest valid history
  packet — or says none exists. `status`/`resume`/`checkpoint` identify
  corruption immediately.
- **Privacy-minimal product telemetry (accelerator metrics).** Released CLI
  builds emit four anonymous events — `install_observed`,
  `continuity_activated` (first delivered digest), `active_day` (at most
  one per project/harness/day), and `harness_transition` — carrying only a
  random install UUID, an opaque keyed project digest, coarse OS/arch, CLI
  version, cohort, and canonical harness ids. Events append to a bounded
  machine-local spool and drain detached; dev/nightly builds emit nothing
  and `STATEROOT_NO_PING=1` is the single opt-out. Hooks never touch the
  network.
- **`stateroot editor` — extension reconciliation.** `editor status` is
  read-only (detected VS Code/Cursor, installed extension version,
  release-declared desired version); `editor reconcile` installs or updates
  from the verified release VSIX with SHA-256 checked against
  `stateroot-extension.json` — never downgrades, one editor's failure does
  not touch the other. Automatic reconciliation runs after `install` and
  scheduled updates. Under WSL, management targets the Windows *host*
  launchers (`.cmd` via `cmd.exe /C`, the VSIX staged onto the host drive)
  — WSL server shims and `\\wsl.localhost` UNC paths never see a UI
  extension.
- **Extension v0.2.20: the Work view.** Parallel-work cards derive purely
  from evidence (delegation records + `log --json` lineage): provisioning,
  running, cancelling, capturing, attention, ready, merged,
  cleanup_pending — with the retry command shown. "Prepare integration"
  freezes an attempt via `merge --prepare --json`; conflicts render with
  kinds, the reconciliation worktree path, and copy-ready
  status/continue/abort commands for the appointed agent — the panel never
  executes a merge. A CLI that predates the integration schemas gets one
  explicit compatibility message.
- **One verified VSIX everywhere.** CI builds `stateroot-vscode-0.2.20.vsix`
  once, inspects required files, and attests `stateroot-extension.json`
  (id/version/SHA-256); the same bytes feed the rolling nightly, the GitHub
  release, and owner-authorized Marketplace/Open VSX publication. The CI
  test matrix shards process-heavy CLI integration files across legs per OS
  (with a drift guard that fails when a test file lands in no shard), so
  the full Linux+Windows gate stays mandatory.

## v0.2.1 — 2026-09-09

- **The CLI counts its own installs and updates.** One anonymous GET per
  version change per machine (`kind=install` on first run, `kind=update` with
  `from=<old>` when the binary changes) — the channel-agnostic floor: direct
  binary copies and manual installs count too, not just installer flows.
  Detached tokio task with a 3s cap, awaited after the command completes so
  even `stateroot --version` can land it; every error swallowed;
  `STATEROOT_NO_PING=1` opts out; dev builds never ping.
- The installer's ping now goes through the same macOS system-proxy bridge
  as the binary download (extracted as `maybe_apply_system_proxy`), so
  telemetry works on proxy-required networks too.
- **The extension counts its own installs and updates too.** Same marker
  contract as the CLI (globalState `stateroot.lastSeenVersion`,
  `kind=install`/`kind=update&from=<old>`, marker written before firing, 3s
  fire-and-forget, `STATEROOT_NO_PING=1` opts out). Extension updates never
  reinstall the CLI, so this is the only instrument that sees them.
- Fix Apple Silicon CLI installation from the editor extension by bundling the
  current installer, allowing slow GitHub downloads to finish, honoring the
  macOS system HTTPS proxy, and reporting installation failures with live output.
  Discover Cargo installations and add
  the resolved CLI directory to new integrated terminals. The POSIX installer
  now creates missing shell profiles, respects `ZDOTDIR`, and supports CLI-only
  installation with `STATEROOT_SKIP_INTEGRATION=1`.

## v0.2.0 — 2026-09-07

- **GitHub Copilot is a first-class harness.** One hook file at
  `~/.copilot/hooks/stateroot.json` serves both the VS Code agent (Preview
  hooks) and Copilot CLI (GA): SessionStart injects the bounded digest via
  `additionalContext`, prompt/tool events capture observations, and Stop
  checkpoints + auto-snaps. A managed `~/.copilot/agents/StateRoot.agent.md`
  carries the persona as the agent's OWN instructions — re-rendered from the
  soul on every install, with an identity section that works for any
  persona: the harness is where you run, never who you are. Copilot Chat
  sessions canonicalize from the `session-store.db` (sessions + turns),
  memory and learnings federate into `~/.copilot/instructions/`, and
  `delegate --to copilot` runs headless subagents via `--prompt` +
  `--allow-all-tools`. Deliberately no PreToolUse — Copilot command hooks
  are fail-closed there, and we must never block a tool call. Hook
  housekeeping notes are silenced on harnesses that surface stderr as
  warning banners.
- **The editor extension onboards strangers.** It now activates on editor
  startup (previously only inside existing StateRoot projects or via its
  view/commands — the catch-22 that made 1.2k marketplace downloads produce
  ~zero CLI installs), and a host-gated Copilot assist offers workspace
  hooks + the StateRoot agent in real VS Code only (Cursor never sees it).
- **Install telemetry hardened**: the ps1 ping pins TLS 1.2 — PowerShell 5.1
  on older .NET defaults to TLS 1.0/1.1, which modern nginx silently drops.
- Test hardening: sentinel-gated delegate worker (deterministic, ~4x
  faster), and the delegation argv template proven at unit level. A
  pre-existing delegation-log byte-loss race under parallel load is
  documented for its own fix.

## v0.1.15 — 2026-09-07

- **Lineage is automatic.** `stateroot checkpoint` and the turn-end (`stop`)
  hook now snapshot the working tree whenever project files actually changed
  — lineage no longer depends on an agent remembering to `stateroot snap`.
  Checkpoint-triggered roots carry the checkpoint note as their reason;
  turn-end roots are labeled `auto: turn end` with the verified file-change
  count in evidence. Bookkeeping churn inside `.stateroot/` never creates a
  root, and explicit `stateroot snap` still creates milestone roots on demand.
- **Live WAL transcripts are visible.** Cursor and Hermes SQLite stores open
  live read-only (`mode=ro`) with an immutable-snapshot fallback, so committed
  rows still sitting in the WAL — the currently running session — are seen
  instead of silently skipped (fixes #1). Regression tests hold the writer
  open with checkpoints disabled.
- **Windows installer is encoding-proof.** install.ps1 is pure ASCII: without
  a BOM, Windows PowerShell 5.1 misread em-dash bytes as smart quotes and
  refused to parse, so the editor extension's auto-install never installed
  the CLI (the fixed script was also hot-swapped onto the v0.1.14 release).
- **macOS ships in tagged releases** (aarch64-apple-darwin), starting with a
  backfilled, smoke-tested asset on v0.1.14; a dispatch job can backfill
  future tags if a leg is ever missed.
- **Anonymous install ping** (fail-silent, 3s cap): installers GET
  stateroot.dev/api/install-ping with os + version + channel after a
  successful install — a floor count of successful CLI installs, which
  GitHub's download_count provably drops. Disable with STATEROOT_NO_PING=1.
- Test hardening: the delegate spawn fixture's worker sleep survives loaded
  WSL/DrvFs hosts (2s could elapse before the parent's first read).

## v0.1.14 — 2026-09-04

- **The updater never eats a development binary.** `download_and_install`
  refuses to self-replace any executable living in a cargo `target/` dir —
  until now, any auto-update triggered from a dev-tree binary (a test-spawned
  process, a detached scheduled worker, a probe) would download a release and
  overwrite the binary under test mid-run, and every sweep measured a
  different build. Plus the test-harness marker: update machinery stays out
  of spawned test commands entirely.
- **The background updater is channel-strict, and local builds admit it.**

- **The background updater is channel-strict, and local builds admit it.**
  `maybe_auto_update` ran after every user-facing command and compared only
  base versions: the day a prod tag landed, any nightly whose base was older
  was silently replaced by the prod release on the next `init`/`resume`/
  `checkpoint` — the nightly with the fixes you just installed reverted
  before the demo even started. Dev builds now track only the rolling
  preview (prod is never consulted in the background), prod builds track
  prod, and local builds self-identify as `-dev.local` instead of
  masquerading as the release they share a base with. CI marks the channel
  explicitly on both lanes (preview `-dev.<run>`, release bare semver).
  Regression test: a dev build with a far-newer prod release available never
  even consults the prod endpoint.
- **IDE kimi sessions get the full project digest, with their voice.**
  kimi-code's VS Code extension fires hooks with the extension host's cwd
  (not the session's workdir), so project resolution failed and hooks fell
  into identity-only mode — which then *discarded the payload entirely*,
  collapsing every IDE session onto one bare scheduler key: a fresh session
  inherited `started=true` and got a compressed ghost ("unchanged since last
  full injection") instead of the FULL identity. (The demo's final answer
  lost its voice to exactly this; payload capture via the new
  `/tmp/stateroot-hook-debug.on` marker proved it.) The identity-only path
  now forwards the real payload, and project resolution falls back to the
  harness's own session index (`sessionId` → `workDir`), so IDE sessions
  receive persona *and* project state on the first prompt. The persona
  scheduler also resolves ids through the canonical alias list the delivery
  layer uses, and fully anonymous payloads get a StateRoot-managed `anon-…`
  id rotated on `session_start` / after `session_end` / 45-minute idle gap.
  Regression tests cover all three shapes: identity-only per-session FULL,
  session-index project resolution, and anonymous rotation.
- **`stateroot remove --full` purges a project's cross-scope traces.** Plain
  `remove` has always cleaned the project store, registry entry, and our git
  refs — but sessions leak outward: harness-native transcripts
  (`~/.kimi-code/sessions/…`, `~/.claude/projects/…`) stay bound to the
  project *path*, the workspace learnings bubble and persona-injection keys
  are keyed to the path-derived id, and session-registry anchors hold the
  cwd. Because the id is path-derived, a project re-initialized at the same
  path silently re-inherited all of it (a wiped demo project's first
  `memory recall` surfaced the previous take's transcript). `--full` adds
  the purge to the plan preview: workspace bubble, persona keys, registry
  anchors, and kimi/claude transcript sessions for this path (kimi sessions
  are also marked deleted in `session_index.jsonl`).
- **The wiki is an OKF v0.2 bundle, verified not just by construction.**
  Every page under `.stateroot/wiki/` now carries YAML frontmatter — `type`
  is required; `title`/`description` come from the index; `generated` and
  `sources` are written only when honestly known (agentic compiles stamp the
  synthesizing model; harness-imported notes carry the source path and a
  `stateroot_import` extension key). Pages moved from `memories/pages/` into
  the bundle at `wiki/pages/`; the first touch migrates legacy projects,
  rewrites index paths, and backfills frontmatter without ever fabricating
  provenance (unknown origin stays absent — empty stays empty). The
  bundle-root `index.md` declares `okf_version: "0.2"`, `log.md` follows the
  OKF date-grouped newest-first shape, and `stateroot wiki lint` now verifies
  conformance (`okf_no_frontmatter`, `okf_no_type`, `okf_index_no_version`,
  `okf_reserved_misuse`) instead of merely assuming it. Old
  `memories/pages/…` paths keep resolving.
- **Self-hosting hardened the bundle.** Migrating this repo's own store
  surfaced three faults, fixed in the same pass: frontmatter splitting no
  longer leaves a leading blank line (which produced empty duplicate-title
  lint rows), harness imports absorb the source document's own frontmatter
  into the OKF fields instead of leaving it as body junk, and imported pages
  named `index.md`/`log.md` are renamed (`_index.md`) because OKF reserves
  those names.
- **Learning seeding respects the user's task.** The init-time seeding rule
  now demands real evidence — a user correction, a real failure, or completed
  work this session — at wrap-up or between tasks, never before the user's
  first request, and never an intention formed moments ago. (A demo session
  recorded its own minute-old decisions as workspace taste — four of them —
  because the contract said "seed before other work" and never defined
  evidence.) Empty stores are taught as terminal answers, not re-polled.

## v0.1.13 — 2026-09-03

- **The flagship split is taught, not discovered.** The session skill and the
  one-agent block now carry the plan/implement flow as a first-class rule:
  record the plan in the shared store (`stateroot plan record --stdin/--file`),
  hand off with `handoff write --to <harness>` (plan_ref rides automatically),
  and the executor's digest says execute — do not re-plan. Harness-native plan
  files still federate in as drafts at boundaries, but the deliberate path is
  immediate. (A fresh-project Claude session explored `.cursor/` and planned
  natively because nothing in its context said otherwise — it does now.)
- **Persona changes route to the soul, not to learnings.** The session skill,
  the AGENTS.md block, the Claude command, the Cursor rule, and the one-agent
  projections now state it outright: personality/voice/name/boundary changes
  go to `stateroot soul propose --stdin` (or `soul edit`), soul sync pushes
  the persona to harness-native files, and the identity hash change forces a
  full re-injection on every harness. Learnings stay taste; the soul stays
  identity. (OpenClaw filed a persona change under learnings because no
  contract surface said where identity lives — they all do now.)
- **Manual resume no longer starves fresh sessions.** The resume channel
  deduped on a 30-minute freshness window with no session id, so a brand-new
  session starting minutes after another (demo takes, restarts) was told
  "already delivered" and received no digest, no state, and no persona.
  Resume now only collapses near-simultaneous retries (the 5s retry
  debounce); anything older is treated as a new session and delivers. The
  duplicate message now says to pass `--force` when the session has no
  digest in context.
- **Hook-less sessions are taught to resume.** IDE/ACP integrations (Kimi
  Code in Cursor, Zed, JetBrains) fire no hooks, so no digest ever arrives:
  every contract surface now says resume at session start is required there,
  and `stateroot resume --force` after a context compaction re-anchors
  identity. (Two recorded demo sessions lost the persona to exactly this.)
- **Plan federation is stdin-first, never repo docs.** The plan/implement
  rule on every surface now pipes the body (`plan record --stdin`), reserves
  `--file` for ingesting an existing harness-native plan-mode file, and
  forbids authoring a plan markdown inside the project repo just to hand it
  off — the executor reads the store with `stateroot plan show <id>`, and
  the handoff task references the plan id, not a repo path. (A demo session
  wrote `docs/plans/*.md` and pointed the next harness at the repo file —
  the old "(or --file)" wording licensed it.)

## v0.1.12 — 2026-09-01

- **Cursor restores working identity after context compaction.** Cursor cannot
  inject context from `preCompact` or `beforeSubmitPrompt`, so StateRoot now
  consumes the armed persona re-anchor through the first successful
  `postToolUse` event, whose native response supports `additional_context`.
  Ordinary post-tool events stay silent; the full identity is emitted once
  after compaction (or when initial delivery was missed or identity changed).
- **Cursor window close no longer waits on wiki ingest.** `session_end` still
  checkpoints and may finalize; compiling inbox/wiki pages moves to `stop`
  so Composer shutdown is not blocked by a 20-second ingest on WSL mounts.
  Installed Cursor `sessionEnd` hooks now time out at 8 seconds.
- **Transcript todo replay keeps content.** Standalone todo federation now
  replays each transcript's todo state — the last full `TodoWrite` as the
  base list with later merge calls applied by id — instead of taking only
  the last call, which pushed contentless id-only items (the blank `[x]`
  rows) whenever a session ended on a merge call.

## v0.1.11 — 2026-08-31

- **Todos federate as first-class state.** Harness todo lists land in
  `.stateroot/todos/` with a structural split: Cursor plan frontmatter
  `todos:` are plan-bound and can auto-complete `draft|approved|active`
  plans when every item is done; Claude/Kimi/Codex/Cursor session lists
  stay standalone (last-list-wins, never plan status). `stateroot todo
  list` shows the current list per harness; `plan list`/`show` and the
  digest Active Plan line print `todos n/m` when a plan-bound record
  exists.
- **Windows hook reinstalls no longer stack duplicates.** The installer
  now recognizes `stateroot.exe hook` commands the same way as
  `stateroot hook`, so a Windows Cursor reinstall replaces the existing
  entries instead of appending another full set.
- **Hook-config writes are atomic and self-protecting.** Every harness
  config write (TOML hooks, JSON hooks, plugin files, uninstall strips) now
  goes through one atomic write (tempfile + fsync + rename; a crash
  mid-write leaves the old file intact), and the TOML installer warns when
  the existing config doesn't parse — appending still works textually, but
  a broken config breaks the harness's whole session and the user must
  know. `stateroot doctor` reports the store footprint (total, episodic
  journal, search index, spool) so growth is never invisible.
- **Harness-native plans federate into the store.** A plan authored in a
  harness's own plan mode used to strand in the harness home, invisible to
  every other harness (the cursor-plan continuity gap). Each harness now
  pulls its own native plan source (cursor `~/.cursor/plans/*.plan.md`,
  claude `~/.claude/plans/`, Kimi's project-matching session plans) into the
  project at its session boundaries — as a draft with provenance, deduped by
  content hash, refreshed in place while draft, never overwritten once
  approved or active. `stateroot plan sync` runs the explicit pass.
- **Approved plans may complete directly.** `stateroot plan done` now allows
  `approved → done` for work finished before activation.
- **One project across the Windows↔WSL seam.** Registry keys, hook payload
  paths, and project-root resolution now fold `D:\foo` and `/mnt/d/foo`
  (plus verbatim prefixes and `\\wsl$` UNC forms) into one identity, and
  the CLI attaches from subdirectories by walking up — Windows Cursor and
  WSL Claude hit the same store instead of splitting one project into two.
- **Self-update follows your channel.** Plain `stateroot self-update` — and
  therefore the scheduled background update — now tracks the running
  binary's channel: a dev/nightly build updates to the latest rolling
  preview, a release build to the latest production release, and `--tag`
  always wins (explicit channel switch in either direction). Channel
  detection reads the binary's true identity (the git-describe `-dev.N`
  suffix), not the crate version. Dev builds compare against the nightly
  release's display name by (base, counter) — a local source build with a
  higher counter is never clobbered — and the production compare is by base
  version, so a dev build is offered a genuinely newer production release
  but never "upgraded" down to its own base. Previously a nightly user got
  no updates at all and a dev binary was never told about new production
  releases.

## v0.1.10 — 2026-08-27

- **Team-ready state: the shared/local boundary is now code.** Teams that
  commit `.stateroot/` asked the right questions — what travels, what
  fights. `stateroot init` (and `install` for existing projects) now writes
  `.stateroot/.gitignore` classifying the store: shareable state of record
  (goal, plans, learnings, rules, wiki, memory pages, handoff history,
  skill pool, soul overlay, transitions) vs machine-local/per-person
  (search, spool, delegations, cursors, hot-apex `MEMORY.md` and
  `episodic.jsonl` — per-person lens and private journal — the current
  handoff, and `roots/`, whose lineage travels via `refs/stateroot`, not
  files). `.stateroot/.gitattributes` merges any committed journal by
  union. `stateroot doctor` warns when a local-set path is tracked in git
  (`collab boundary` check). README gains a "Sharing a project" section
  with the teammate flow: clone, install once, open any harness.
- **CI flake exorcised: the scheduled-update worker vs the request-counting
  mock.** `updater_never_runs_on_hook_but_runs_on_status` asserted a v0.1.9
  premise that v0.1.9 itself had retired: hooks *do* fire updates now —
  detached and scheduled. When the worker's GET landed before the mock's
  verification (a race that favored slow CI runners), the count failed.
  The worker now honors `STATEROOT_DISABLE_SCHEDULED_UPDATE` (test/CI
  seam); the test documents that the hook's inline fast-path is the
  property under test. Flaked twice on GitHub, never locally.
- **Shared Capabilities in every digest — delegate, never refuse.** The
  reference-only pool (imagegen → codex, automate → cursor, …) existed on
  disk, but its triggers required the user to *already know* to ask for
  delegation — so an agent asked "can you do X" answered from its own tool
  list and refused (the four-harness imagegen trial: codex native yes,
  kimi offered delegation, cursor discovered-then-claimed, claude flat
  no). Every resume/hook digest now carries a bounded **Shared
  Capabilities** section (8 entries + a "+N more" tail; empty pool → no
  section), the session skill gains a hard rule — name the path and offer
  to delegate instead of answering "I can't", never claim another
  harness's capability as your own — and the generated reference skills
  now fire on the capability ask itself, not only on explicit delegation
  requests. (A `wrapper_version` in the projection metadata makes template
  changes regenerate existing wrappers — the old dedup compared only the
  source package digest, so v1's refusal-shaped wording would have lived
  on disk forever.)
- **Capture-chain honesty.** reqwest now trusts the OS certificate store
  (`rustls-tls-native-roots`, webpki fallback kept) — enterprise GitHub via
  `STATEROOT_GITHUB_API_BASE`, corporate MITM proxies, and private PKI no
  longer fail TLS the way Mozilla-bundle-only clients do. The vestigial
  server-sync writers are gone: hook heartbeats, hook observation ops, and
  handoff-accept ops were appended to `.stateroot/outbox.jsonl` for a server
  this local-first variant does not have — with no drain anywhere, the queue
  grew forever, silently. And `stateroot doctor` gains a **continuity
  chain**: per hooked harness, a duplicate-block lint on the managed hook
  config plus the last captured checkpoint attributed to it (hook
  checkpoints now record the firing harness id; older `cli`-attributed
  records fall back to note parsing), and a legacy-outbox warning when a
  pre-fix queue still exists (safe to delete).
- **Soul federation — personality authored anywhere lands everywhere.**
  `stateroot soul sync` is a two-way bridge between the canonical soul and
  harness-native persona files (openclaw `IDENTITY.md` + `SOUL.md`, hermes
  `SOUL.md`): a persona edit made inside OpenClaw or Hermes is adopted into
  the canonical soul (history-snapshotted) and pushed outward to the other
  harnesses; a canonical edit (`soul propose` from any harness) is pushed
  back into the native files (backup first, `stateroot:synced` marker).
  Three-way baseline hashing keeps round trips stable; both-sides-changed
  is a surfaced conflict in the digest, resolved explicitly with
  `--accept-theirs|--accept-mine <source>` — never silently. Session hooks
  run one pass per hour of activity automatically, so the bridge needs no
  command. A persona change from any harness now re-anchors every other
  harness on its next session (the adoption changes the identity hash,
  which itself forces a FULL injection).
- **Persona re-injection after compaction — delivered where it can land.**
  On harnesses whose compact-boundary stdout is discarded (kimi ignores
  PreCompact return values outright), the scheduler printed a FULL identity
  into the void and marked it delivered — the state believed the persona had
  been refreshed while the model got nothing, and post-compaction sessions
  decayed to the 30-token pointer. Compact boundaries on those harnesses now
  only arm a `pending_compaction` flag, and the first event that can
  actually carry identity (prompt_submit on kimi/claude, session_start on
  cursor/gemini) injects FULL, bypassing dedupe. `compact_injection`
  harnesses (claude-code) keep their working channel — the bounded digest
  already re-injects identity at compaction — so no redundant FULL arms
  there.
- **kimi `PostCompact` wired** into the event map and installed hooks.
- **Scheduler state is per-key** (`~/.stateroot/local/persona-injection/
  <sha256(key)>.json`): concurrent hooks from multiple harnesses no longer
  clobber each other's counters through the whole-map load/save race (a live
  kimi session's record was observed fossilized four days old while its
  hooks fired daily). State resets once on upgrade; each live session
  re-anchors with a single FULL.
- **`stateroot install` TOML hook idempotency fixed**: the strip matcher
  looked for a bare `command = "stateroot hook` prefix and never matched the
  absolute-path commands install actually writes, so every re-arm —
  including scheduled self-update's — appended another full set of
  `[[hooks]]` blocks (152 on the dogfood machine) and kept churning
  `config.toml` underneath running kimi sessions. Reinstall is a true no-op
  now and dedupes existing piles, bare/absolute/Windows command forms.
- **Embedded session skill frontmatter repaired**: the v0.1.9 description
  was an unquoted YAML scalar containing `agents: …`, which made harnesses
  skip the installed skill on parse.

## v0.1.9 — 2026-08-26

- **Reframed public copy**: "Switch harnesses. Keep the agent." — the README,
  GitHub About, stateroot.dev (landing, tagline, intro, `llms.txt`), and all
  skill descriptions (marketplace, CLI-embedded, plugin) now open by anchoring
  the AI-coding-agent domain in the first screen: cross-harness continuity
  across Claude Code, Codex, Cursor, Kimi Code, Pi, and DeepSeek Harness.
- **BREAKING: `stateroot delegate` is async-only.** The sync contract
  (blocking run, `--timeout-secs`, `--max-output-chars`, caller-receives-a-
  tail) is gone. `delegate --to H --task "…"` now writes a
  `stateroot.delegation.v1` record with `status: "running"` and a pid,
  launches a detached worker (the same binary in hidden `--_worker` mode,
  output redirected into `.stateroot/delegations/<file>.log`), and exits 0
  immediately. **No timeout anywhere and no blocking**: the harness runs to
  its natural end; the worker finalizes the record (`outcome:
  completed|failed`, `exit_code`, `duration_ms`) plus an episodic lineage
  note. Observation is pull-based — `stateroot delegate list` (live status
  `running|completed|failed|lost`; a dead pid with no final outcome is
  reaped to `lost`) and `stateroot delegate status <id>` (record + bounded
  log tail) — and completions surface in the digest's new `## Recent
  Delegations` section. The depth cap still refuses at
  `STATEROOT_DELEGATION_DEPTH >= 2` before anything is spawned.
- **Automatic scheduled self-update**: session-boundary hooks now fire a
  detached `stateroot self-update` whenever the release cache is stale
  (gated by `[update] check_interval_hours`, one worker at a time via a
  lock file). Updates keep machines current through agent activity alone —
  no command invocation and no agent action required. The digest's update
  notice stays as the visible layer; this is the layer that acts on it.
  Failures land in `<config>/update-scheduled.log`.
- **Memory federation** (`stateroot memory sync`): pull harness-native memories
  into the StateRoot pool as `observed` tier — claude
  (`~/.claude/projects/<slug>/memory/*.md`), codex (`~/.codex/memories/*.md`),
  and openclaw daily logs (`~/.openclaw/workspace/memory/*.md`). Claude and
  codex notes become wiki pages under `memories/pages/harness/<harness>/`
  (provenance header, content-hash dedup, conflicts preserved alongside as
  `title__hash8.md`); openclaw logs land in the episodic tier. `--dry-run`
  reports without writing. `--push` writes a compact managed brief
  (`<!-- stateroot:managed v1 -->`) into each harness's native memory home —
  only when the file is absent or already managed; an unmarked pre-existing
  file is reported as a conflict and left untouched.

## v0.1.8 — 2026-08-26

- `stateroot install` (and thus `self-update`'s re-arm) now refreshes the
  project convenience layers — the AGENTS.md block and harness command/rule
  stubs — for every registered project still on disk. Init writes those stubs
  once and the protocol text evolves with the binary; without this, projects
  keep stale stubs indefinitely (the Aug-20 `.claude/commands/stateroot.md`
  found stale during the claude-code continuity test).
- **Latest Activity in every digest** (resume and hook): the newest observed
  activity anywhere — last checkpoint or latest root — with harness and
  timestamp, plus an explicit stale-handoff note when activity postdates the
  formal handoff (`activity continues after formal handoff #2 by codex…`). A
  long-running session that never writes a formal handoff is now visible to
  every harness that arrives after it (the claude-code/codex misattribution
  incident). `checkpoint` and `snap` also stamp `last_activity
  {harness, kind, at}` into the current handoff in place (additive; history
  files stay immutable).
- **Periodic self-update for agents**: the digest now carries a cache-only
  `**Update available: <tag> — run \`stateroot self-update\`**` notice when
  the release cache knows a newer tag (never network at hook time), and the
  post-install skill instructs agents to act on it (or to run
  `self-update --check` occasionally) — the tool keeps its own freshness.

## v0.1.7 — 2026-08-25

- `stateroot projects` [--json] [--prune]: the global registry window —
  every initialized project on the machine with live hints (phase, objective,
  handoff seq, active plan, last root, on-disk). Missing directories are
  marked MISSING, never silently dropped; `--prune` unregisters them. MCP
  gains `projects_list` over the same listing. This is what lets a
  fixed-workspace personal agent (openclaw) discover a project by name and
  then work it — and enables cross-project operations for every harness.
- `memory recall` / MCP `memory_recall` hits are now excerpted to a ~1600-char
  window around the match (indexed transcript docs can run ~100KB and blew
  past Claude Code's MCP tool-result cap mid-continuity-test).
- Hook project resolution now prefers the event payload's `cwd` /
  `workspace_roots` over the hook process's own cwd — gateway daemons and
  IDE hosts run hooks with *their* working directory, so the digest
  previously described the wrong project (the OpenClaw gateway served the
  repo it was launched from). New env-gated forensics: `STATEROOT_HOOK_DEBUG=1`
  appends every hook payload to `/tmp/stateroot-hook-payloads.jsonl`.
- The digest (resume AND in-band hook injection) now carries the freshest
  actionable state: a `## Recent Checkpoints` section (last five episodic
  notes) and the `## Active Plan` section in the hook digest too — previously
  resume-only, so hook-injected agents never saw the plan store. A live
  OpenClaw probe caught both gaps: the agent received persona and rules but
  no plan and no checkpoint notes.

## v0.1.6 — 2026-08-25

- Hook latency hardening (cursor session-start timeouts on slow
  filesystems): the session-start hook now prints the digest FIRST and runs
  the session-boundary federation syncs (skills/MCP/rules) and the compiler
  AFTER output, so a killed hook can't take the injection with it; the
  installer now writes `timeout: 30` into cursor hook entries (cursor kills
  hooks at a short default — our session-start took ~11s on drvfs).
- `self-update` now re-arms harness wiring after a successful update (spawns
  `stateroot install` from the new binary; background auto-update does it
  quietly). Binaries and wiring no longer drift apart across versions.
- `stateroot doctor` now checks the binary every installed hook config
  points at (all harness hook formats): each distinct stateroot hook binary
  gets a `--version` probe — `[ok]` when it matches the running CLI, a soft
  `[!!]` warning naming the version when it differs (`<harness> hook binary
  is stateroot X.Y.Z — run \`stateroot self-update\` on this machine`) or
  when the command cannot be executed at all. Bare `stateroot` commands
  resolve through the same PATH-probing seam as the rest of the codebase.
  This catches fail-open staleness — hooks wired to an old binary silently
  doing nothing (the Cursor-on-Windows 0.1.1-vs-0.1.5 incident).
- Cursor delivery routing fixed to Cursor's real hook contract:
  `beforeSubmitPrompt` is continue-only and cannot carry
  `additional_context`, so digest + persona now ride `sessionStart`
  exclusively (`prompt_submit_injects: false`, `session_start_marks: true`).
  Previously stateroot emitted the digest on prompt submits where Cursor
  silently discarded it — and recorded false deliveries in the ledger.
- Skill protocol: a truncated tool *display* is not a truncated digest —
  agents must not re-fetch state the digest already carries (the cursor
  scavenger-hunt lesson).
- Doctor: new per-harness hook-binary version check — resolves the stateroot
  binary each installed hook config points at and warns when it is stale or
  unrunnable (the Windows-Cursor-on-0.1.1 incident).

## v0.1.5 — 2026-08-23

- The resume/hook digest is now BOUNDED (it reached ~67KB on real projects):
  Shared Rules inlines small rules whole but renders oversized ones as
  title + heading outline + a `rules show` pointer, with an 8000-char
  section budget collapsing later rules to title + pointer; the Federated
  Skills list dedupes packages discovered from multiple scopes (count and
  40-line cap apply to the deduped list); the work-since-handoff
  conversation tail is the last 8 entries at ≤ 400 chars each; and repo
  docs in the observed context pack share a 16000-char total budget with
  past-budget docs title-listed (`capped — N more docs on disk`). The work
  body (objective, active plan, next actions, handoff fields) stays fully
  inline, and every cut leaves a pointer or marker — never silent loss.
- Canonical sessions now cover EVERY harness: `stateroot session sync`
  extracts full-fidelity canonical timelines from all eight transcript
  stores — claude (`~/.claude/projects/**`), codex (rollout + archived
  stores, deduped active-first), kimi (wire files + session index —
  stateroot's own harness, dogfooded), openclaw, cursor and hermes (sqlite
  stores, opened immutable) — alongside pi and dsh. Verbatim content, no
  caps; native ids/parents kept where the format has them (claude
  uuid/parentUuid, tool-call correlations); injected envelopes, thinking
  blocks, harness control records, and unknown types land as `meta` with
  `native_type` (cursor's unverified `toolResults` are preserved raw).
  Transfer targets are unchanged (pi/dsh only).
- Persona injection: removed the wall-clock staleness trigger
  (`SESSION_STALE_MINUTES`) from the injection scheduler. Long agent turns
  routinely idle past any fixed threshold, so the time rule re-injected the
  FULL persona block on nearly every user message. New sessions are now
  recognized by session keys only (harnesses with session ids); the remaining
  FULL triggers are unchanged (first contact, session_start, content change,
  compaction boundaries, first prompt of a session). The digest-delivery
  ledger keeps its own staleness window for resume-dedupe — untouched.
  Follow-up: the COMPRESSED pointer now carries a one-line voice anchor
  extracted from the persona text (`name — tagline (unchanged since last
  full injection: <path>)`) so sparse injections re-anchor *behavior*, not
  just a file path, and its cadence tightened from every 15th to every 8th
  prompt (~30 tokens a pointer).
- Central plan artifacts + lifecycle: `stateroot plan record --file|--stdin
  [--title] [--from]` / `list` / `show` / `approve` / `activate` / `done` /
  `abandon`. Plans live at `.stateroot/plans/<id>.md` (verbatim markdown)
  plus a `stateroot.plan.v1` sidecar with provenance (`root_ref` from
  `refs/stateroot/latest`, author harness, source path). Lifecycle
  `draft → approved → active → done` (`abandoned` from any open state), at
  most one active — activating demotes the current active plan to approved
  with a recorded note; wrong-state transitions error clearly. The resume
  digest gains `## Active Plan` before `## Plan State` — pointer +
  directive only (executor: "execute it as written; do not re-plan or
  re-explore"; draft-only: "refine the plan file; do not implement yet"),
  never the body; the transcript Plan State stays as fallback and is
  suppressed while a central plan exists. `handoff write` auto-attaches
  `plan_ref {id, title, status}` for active/approved plans, and every
  lifecycle event writes an episodic lineage note. No hook tool-gating in
  v1 — strings above the runtime.
- Session canon & transfer: `stateroot session sync|list|show`
  canonicalizes Pi and DSH sessions into `.stateroot/local/sessions/` as
  `stateroot.session.v1` JSONL — full-fidelity entries with no content caps,
  unmapped native types kept as `meta` with `native_type`, local-only (never
  pinned into roots, same rule as `local/memory.sqlite`). New Pi and DSH
  transcript readers (tree-linearizing Pi v3, torn-tail/seq-gap-aware DSH
  v0 with chunk-row accounting) feed the import pipeline too.
  `stateroot session transfer <id> --to pi|dsh [--dry-run]` writes a real,
  resumable session into the target harness's native store — Pi v3 with a
  fresh linear spine (branches flatten with provenance), DSH v0 with
  contiguous seq and a clean tail — never mutating the source, refusing to
  clobber, and always printing the fidelity report (native / adapted /
  dropped). DSH `.jsonl.zstd` artifacts are counted and skipped (no zstd in
  the dependency tree).
- Git-style extension subcommands: any executable named `stateroot-<name>`
  on PATH runs as `stateroot <name> [args…]` — an agent can write a small
  script and the CLI immediately grows a command. Discovery scans PATH (unix
  exec bit, Windows `PATHEXT`, first hit wins, the bare `stateroot` binary
  excluded); extensions run with inherited stdio plus an env contract
  (`STATEROOT_HOME`, `STATEROOT_VERSION`, and `STATEROOT_PROJECT_DIR` /
  `STATEROOT_PROJECT_ID` inside a project; `STATEROOT_DELEGATION_DEPTH`
  passes through untouched) and their exit code becomes the CLI's. Unknown
  subcommands now get a clap-styled did-you-mean over builtins and
  extensions with exit code 2; builtins always win over same-named
  extensions. `stateroot ext list` shows what is discovered and marks
  `shadowed builtin (ignored)` entries.
- `stateroot delegate --to <harness> --task "<bounded task>"` spawns another
  harness CLI as a subagent: piped stdout with a timeout (`--timeout-secs`,
  default 600), a bounded stdout tail back to the caller
  (`--max-output-chars`, default 8000), `--skill`/`--ambient-skills`
  passthrough per the registry policy, and `--json` for agent callers. Every
  run persists a full log plus a `stateroot.delegation.v1` record under
  `.stateroot/delegations/` and appends an episodic lineage note. Unknown,
  handoff-only, or unprobed harnesses are loud errors listing the cli-mode
  harnesses; a failed child exits with its own code and stderr tail; a
  timeout kills the child and records `timed_out`.
  `STATEROOT_DELEGATION_DEPTH` caps recursion — at depth ≥ 2 a subagent may
  not spawn further subagents. The piped spawn-and-capture helper is now
  shared between `delegate` and init synthesis (`init` seeding behavior is
  unchanged), and the skill-router's delegation route points at `delegate`.
- `stateroot init` now **seeds** `.stateroot/` from what the repo already
  declares instead of leaving placeholders: objective from the README title +
  first paragraph (into `project/state.json` and `project/objectives.md`),
  next actions from `TODO.md` checkboxes / roadmap bullets, observed memory
  facts (layout, docs, git origin, recent commits) under `## Seed (observed
  at init)` in `memories/MEMORY.md`, and a seq-1 `handoffs/current.json`
  labeled `"provenance": "observed"`. Writes are placeholder-only — user
  content is never overwritten — and empty repos stay empty.
- Opt-in LLM enrichment: `stateroot init --synthesize [--synthesize-with
  <backend>]`. Auto order probes local harness CLIs first (claude, codex,
  kimi, gemini, … via the registry delegation specs, piped stdout, no
  skills), then the DeepSeek/OpenAI API keys. Synthesized seeds replace only
  same-origin init-seed fields and are labeled `synthesized — unverified
  (<backend>)`; synthesis problems never fail `init`.

## [0.1.4] — 2026-08-19

- Reliable cross-harness identity delivery: session-start and first-prompt
  share a machine-local ledger (`.stateroot/local/digest-delivery.v1.json`).
  Automatic harnesses inject persona + USER.md onto the first usable prompt
  even with no handoff; Cursor recovers on `beforeSubmitPrompt` when
  session-start stdout is ignored; Kimi Code stays on UserPromptSubmit;
  OpenClaw `before_prompt_build` pulls `user_prompt_submit` stdout.
  Hermes / Copilot / Crush stay honestly degraded. Re-run `stateroot install`
  and `stateroot skill install` after upgrading.
- `stateroot harness run pi` launches Pi with ambient cross-harness skill
  discovery disabled by default, while `--skill <slug>` adds only selected
  StateRoot packages. Use `--ambient-skills` only to opt back into Pi's native
  `.agents/skills` discovery.
- Verified Pi harness support: the generated `~/.pi/agent/extensions/stateroot.ts`
  extension injects identity on `before_agent_start` via Pi's session-message
  return (`customType: "stateroot"`, `display: false`). Session-start stdout is
  not treated as delivered. Honors `$PI_CODING_AGENT_DIR`. Re-run
  `stateroot install` after upgrading.
- MCP `memory_save` / `memory` now honor `scope`: `scope=user` +
  `target=memory` writes `~/.stateroot/memories/MEMORY.md`, while
  `scope=project` writes the current project's MEMORY.md. User-global
  memory is indexed for cross-project recall; the response reports the
  actual routed scope. Legacy user-global `memory.md` migrates globally
  instead of leaking into whichever project happened to run first.
- Session skill and harness stubs forbid truncating `stateroot resume` /
  hook digests (`| head`, `| tail`, pagers, invented `--budget`). The
  full digest is the state of record.
- Resume/hooks inject a **local observed context pack**: repo-root
  `README.md` / `PROGRESS.md` / `ARCHITECTURE.md` / `TODO.md`, plus
  overview/use-case markdown, `.stateroot` project docs, and a top-level
  tree. Optional LLM synthesis runs only when `DEEPSEEK_API_KEY`
  (`deepseek-v4-flash`, preferred) or `OPENAI_API_KEY` (`gpt-5.6-luna`)
  is set; it can compile that pack even with no transcripts.
- Snap/root trees honor root `.gitignore` **and** `.staterootignore` again
  (plus hardcoded `.git/` and `.stateroot/local/`). Dropping `.gitignore`
  from that union was an unauthorized regression.
- Dev CI (`fmt` + `clippy` + `test` on Ubuntu and Windows) runs again on
  `main` pushes, pull requests, and manual dispatch. Rolling preview
  publishes the `nightly` prerelease on `main` pushes.
- `stateroot self-update --tag nightly` installs the rolling preview;
  `--tag v0.1.3` (or `0.1.3`) installs this production release. Bare
  `self-update` still follows GitHub latest production only.
- Honor documented harness config homes (`CODEX_HOME`, `CLAUDE_CONFIG_DIR`,
  `KIMI_CODE_HOME`, `GROK_HOME`) at install, uninstall, and Codex transcript
  import. Hook commands use an absolute `stateroot` path when the installer
  binary is the real CLI.
- Embedded session skill teaches `snap` / `revert` / `fork` lineage and
  replaces the nonexistent `stateroot search` with `stateroot memory recall`.
  Resume and session-start hooks show current root, last actor, verified
  tree delta, and an active shared learning.
- Cross-harness learnings: hook digests now inject the full durable
  preferences set; workspace/domain scopes are documented and tested.
- Agent Plugins 1.0 wrapper at `agent-plugin/` (MCP stdio + marketplace
  skill). Harness hooks still require `stateroot install`.
- Read-only `stateroot observations list|show|search` and MCP
  `observations_list` over the spool. Append-only `stateroot transplant`
  copies evidence between initialized projects with receipts on both sides.
- Session-start hooks inject persona + USER.md even outside a `stateroot
  init` project. Capture/checkpoint stay project-scoped. Cursor's
  `~/.cursor/AGENTS.md` is not loaded into Agent chats; identity has to
  ride the hook `additional_context` channel.
- Marketplace skill at `skill/` is bootstrap-only: official install, then
  required global `stateroot setup`. It expires once the CLI is installed
  and harnesses are interfaced. Session protocol stays in the built-in
  skill from `stateroot-cli/assets/stateroot-skill/` (`stateroot skill show
  stateroot`). `stateroot init` remains project-scoped, not a setup
  substitute.

## [0.1.2] — 2026-08-17

- Linux release binaries are linked for **glibc 2.17** (Ubuntu 16.04,
  Debian 9, RHEL 7, and newer) instead of GitHub `ubuntu-latest` (glibc
  2.39). Tagged release jobs are on; push/PR tests and the rolling
  preview stay off.

## [0.1.1] — 2026-08-13

- README aligned with https://stateroot.dev product copy (what it shares,
  what it snapshots, install, quickstart). Docs stay on the site.
- Tagged Windows CI builds the MSI without Authenticode unless
  `AZURE_ARTIFACT_SIGNING_ENABLED=true` on the `release` environment.

- README and public docs at https://stateroot.dev (site source is not in this
  repository). Maintainer notes stay under repo `docs/`. Discord:
  https://discord.gg/SfbKEPRD7
- Tagged releases attach Linux + Windows binaries, `StateRootSetup-x64.msi`,
  install scripts, and `checksums.txt`. Dev CI (fmt/clippy/test and the
  rolling `nightly` prerelease) is skipped for commits marked `[skip tests]`
  and does not re-run on `v*` tags.
- Remove unused `login` / `logout` / `repo` / `sync` / `run` / `runs`
  commands, OAuth/keyring auth, and server-side `remove`. Agentic synthesize
  uses a local API key only.
- Scalable memory layers: curated hot-apex `memories/MEMORY.md` (add/replace/remove,
  8000-char write cap) and USER.md (4000-char tool cap); legacy `.stateroot/memory.md`
  migrates once. Distill / session_end compile into wiki inbox + pages instead of
  activating learnings. Digest injects wiki `index.md` + recent `log.md` (not page
  bodies). Local SQLite FTS at `.stateroot/local/memory.sqlite` powers `memory_recall`.
  CLI: `stateroot memory …`, `stateroot wiki …`. MCP: `memory`, `wiki_show`. Soul /
  USER injection and resolve order unchanged.
- CI: drop macOS (`macos-latest` / `aarch64-apple-darwin`) from preview and
  tagged release build matrices — Linux + Windows only until a macOS release.
- Dual-mode context compiler: agentic when a local synthesis API key is
  present (OpenAI-compatible); otherwise a full uncapped deterministic
  digest. Wired into session_start hooks and `resume`. No agent-facing
  character truncation.
- Soul / skill / memory activate immediately — proposals are an optional audit
  log, not a blocking gate. Foreign skills land active and project. Session_end
  runs wiki ingest (deterministic inbox; agentic when keyed), not learnings dump.
- No keyword classifiers for learnings (`learning_category` defaults to
  `general`). Distill mines into the wiki inbox without soul/skill/memory
  routing. Scope comes only from flags (`--user` / `--workspace` /
  `--domain` / project).
- Shared rules digest injects **full** product-intent + imported rule bodies;
  `rules sync` on session_start; one-line Cursor rules import (`MIN_CHARS=1`).
- Workspace and domain learnings scopes; McpPull harnesses print/capture the
  digest (OpenClaw `before_prompt_build` injects); Copilot/Crush get
  instruction files. Sync ignore is `.staterootignore` only (plus hardcoded
  `.git/` and `.stateroot/local/`) — root `.gitignore` is not unioned for
  snap/root trees. Handoff quality is warn-not-refuse.
- `config.installed_harnesses` counts as detected for federation projection
  in PATH-less sandboxes.

## [0.1.0] — 2026-08 (first public release)


The local-first, open-source StateRoot variant: a fully local substrate for
AI-assisted work — no server anywhere.

### Continuity core (M1)

- New self-contained workspace (`stateroot-core` + `stateroot-cli`), seeded by
  copy-and-own lifting of the StateSmith monorepo's proven local modules:
  six harness transcript readers (Claude, Codex, Cursor, Kimi, OpenClaw,
  Hermes) + bundle builder, `.stateroot/` local store, skill & MCP
  federation engines, harness installers, ignore rules, canonical hashing.
- Fully offline command surface: `init`, `import`, `resume`, `checkpoint`,
  `handoff write/list/show/accept`, `log`, `status`, `doctor` (local checks),
  `hook`, `install`/`uninstall`, `setup` (harnesses + skills), `skill` and
  `mcp` federation.
- BSL-1.1 license with automatic conversion to Apache-2.0 on the change date.

### Git-backed roots (M2)

- Roots as `git commit-tree` of the working state (project files honoring
  `.gitignore`/`.staterootignore` + the `.stateroot/` tree), stored under
  `refs/stateroot/roots/` — the user's branch log and index never touched;
  non-git folders auto-`git init`.
- Transitions (`.stateroot/transitions/`) linking roots; receipts rendered
  from transition + the git delta (verified tier for free).
- `snap`, `log` (lineage, coverage, fork markers), `show`, `diff --content`,
  append-only `revert`, `fork` (branch materialization), `receipt`.
- Coverage honesty: `files: N pinned` vs `state-only`.

### Identity, learnings, synthesis (M3)

- Canonical soul at `~/.stateroot/soul/` (history snapshots, provenance),
  project overlay, imports (OpenClaw/Hermes/file), deterministic generate,
  per-harness projections.
- Scoped learnings (category-md, user + project), deterministic distiller,
  lifecycle candidate → proposed → active; memory notes with serve-time gates.
- Local proposals engine (`.stateroot/proposals/`) as the shared approval
  gate; `learn record` review-loop entry (classify → proposal, never direct).
- `stateroot synthesize` — direct OpenAI-compatible synthesis with your own
  key (DeepSeek/OpenAI/Ollama/litellm), hash-idempotent governance, honest
  unavailability without a key.

### Federation + shared MCP tools (M4)

- Foreign skills arrive quarantined as candidates; activation only via
  proposals (`skill promote` → `proposals approve` → projected into harness
  roots).
- `stateroot mcp-stdio`: local stdio MCP server exposing `memory_save`,
  `memory_recall`, `learn_record`, `skill_propose`, `soul_read`,
  `learnings_list` — external-harness writes quarantined
  (session-candidate/private) until approved.
- Harness instruction blocks carry the two-sentence self-improvement
  guidance; install registers the stdio server into harness configs.

[0.1.3]: https://github.com/CognizTech/stateroot/releases/tag/v0.1.3
[0.1.2]: https://github.com/CognizTech/stateroot/releases/tag/v0.1.2
[0.1.1]: https://github.com/CognizTech/stateroot/releases/tag/v0.1.1
[0.1.0]: https://github.com/CognizTech/stateroot/releases/tag/v0.1.0

# StateRoot Protocol

Operational details behind the rules in `SKILL.md`. Read this when the top-level rules leave a question open.

## Resume digest (never truncate)

`stateroot resume` and the session-start hook digest are the project state of record. Run them as a bare command — no pipe, pager, or line/byte cap.

Forbidden (including equivalents):

```bash
stateroot resume --harness kimi 2>&1 | head -100
stateroot resume --harness cursor | tail -50
stateroot resume | less
```

Do not invent `--budget`. The CLI already sized the digest. A 2–3 sentence user summary after you have ingested every section is fine; clipping the digest itself is not. If a tool UI offers "limit output" or auto-pipes through `head`, disable it for `resume`, `status`, `doctor`, `log`, and `handoff show`.

**A truncated tool *display* is not a truncated digest.** Harness UIs may elide long tool results visually while the model still receives the full text. If the digest looks cut off in the UI, treat it as complete anyway: it is the state of record, and its sections already answer "where are we". Do NOT re-fetch the same state via `handoff show`, `handoff list`, `memory recall`, or session tools to compensate — one `resume` (or one injected hook digest) is the whole answer. Reach for other tools only for things the digest does not carry.

## Checkpoint Cadence

1. Checkpoint after every step that changes project state:
   - files written, edited, moved, or deleted
   - decisions made (architecture, library choice, approach selected)
   - milestones reached (tests passing, feature complete, phase done)
   - blockers discovered or approaches abandoned
2. Granularity is one logical step, not one tool call. A step that takes twenty tool calls gets one checkpoint at the end.
3. Order matters: checkpoint the finished step BEFORE starting the next one. Never batch several finished steps into a single checkpoint.
4. Note format: `<what changed> — <why> — <what it unblocks>`. Keep it specific and short; use `--files a,b` to name the touched files instead of listing them in prose.
5. Checkpoints are append-only and offline-safe. When in doubt, checkpoint — a noisy log is recoverable, a missing one is not.

## Work-State Lineage (snap / revert / fork)

Handoff carries **session continuity**. **Root lineage** records verified project-tree state under `refs/stateroot`:

1. Automatic: checkpoints and finished turns snap the working tree whenever project files changed (store bookkeeping never creates a root). Run `stateroot snap [--reason "..."]` for explicit milestones.
2. Resume and hook digests show the current root, prior transition when available, last actor, and verified tree delta when recorded.
3. Run `stateroot revert <root>` only for verified restoration — append-only, creates a new root.
4. Run `stateroot fork <root>` when work should diverge from an earlier root.
5. Use `stateroot log`, `stateroot show`, `stateroot diff`, and `stateroot compare` to inspect lineage — do not invent history the CLI has not verified.

Guard exact source selection with `stateroot snap --expected-tip <full-root-id>` before capturing edits; it refuses if another root moved the lineage tip. A guarded `stateroot revert <target> --expected-tip <full-root-id> --yes` requires both the exact tip and eligible product files (a clean project tree) to match. If a checkpoint reports **snapshot pending**, its note exists but the last root may omit newer files; check `status`/`doctor`, run `stateroot snap` when an immediate root is needed, and never present the pending snapshot as complete. When either guard refuses, inspect the work and capture a fresh checkpoint before retrying.

For isolated agent work, use `stateroot fork <root> --plan <id> --worktree`.
Bare `--worktree` and `delegate --plan` use the same managed location,
`.stateroot/local/worktrees/<fork-id>/`, excluded from roots and federation.
Do not create per-task sibling directories by default. Explicit external
`--worktree <path>` remains available; other locations inside the project
are rejected. A plain `fork <root>` still creates only the lineage ref.

Keep active worktrees in place. After verified integration, retire completed
copies with `stateroot merge --cleanup <fork>…`; preserve unfinished files
and local evidence first. Historical external worktrees keep their current
bindings: never raw-move them or rewrite old handoffs. Project removal
refuses while the managed area contains worktrees, including unregistered
copies, so unfinished work cannot be erased with the surrounding store.

From the owning project, `stateroot fork --park NAME [--json]` explicitly
seals eligible source and intelligence, preserves required evidence and
releases the checkout. `fork --reopen NAME [--worktree [PATH]]
[--plan ORIGINAL] [--json]` reconstructs that same fork and original plan
binding; a completed plan stays completed. Use a new logical fork for a new
assignment. `fork --inspect NAME [--json]` reports the lifecycle and retained
coverage; inspection does not imply the entire private payload was rehashed.

Parking and merged cleanup require retained source, stable ownership and
inactive known producers/consumers. Unknown ignored output is retained with
a reason. Current owner exclusions govern reopening. Original session cwd
and provenance remain historical; unknown runtime locks are not blindly
replayed. A missing old checkout provides only retained-source coverage,
not proof that unrecorded files or private evidence survived. A cross-volume
atomic park failure preserves the original locator. The existing background
service retries eligible merged or exact-tip terminal forks; plan completion
alone does not authorize retirement. Foreground status and merge callbacks
report facts without physical cleanup. Late edits and unknown/live ownership
retain a specific reason.

Qualified Rust execution can receive an exclusively owned rebuildable output
lane. Preserve an explicit user `CARGO_TARGET_DIR` override. Keep source and
required deliverables outside the leased target, or pin the lane using its
reported retention marker. Keep ownership until the command and known
consumers finish; active/unknown ownership cannot become idle merely because
the foreground harness exited. Cache budgets are soft around retained/active
work. General Windows harness delegation keeps its native environment and
breakaway behavior and remains unmanaged; qualified short-lived native
command coverage is reported separately. Arbitrary external shell commands
are not assumed managed. No compiler wrapper or incremental-mode change is
required by default.

Fork refs remain canonical under `refs/stateroot/forks/*`; default names use
an opaque full UUID. Use `--name` for an explicit name (`--branch` is a
compatibility alias, not a human Git branch). For historical temporary refs
visible in `git branch`, run `stateroot fork --cleanup [--json]` to inspect.
Only `--apply` removes refs: the fork record, creation reflog, retained
original root and unused-ref proof must agree and are revalidated at
deletion. Ambiguous, changed or active refs stay `retained` with a reason.
This never removes worktrees or canonical lineage; `stateroot merge
--cleanup <fork>…` is the separate merged-worktree cleanup command.

## Scoped audit and evidence reuse

Use this procedure for non-trivial changes, before proposing additions. Scale effort to task risk, the actual contract and uncertainty; reuse valid intelligence first and widen only as evidence warrants. Routine small edits need no new command ritual or full inventory.

1. **Locate the responsibility.** Start with the digest and relevant retained findings, decisions and failures; recall missing context with `stateroot memory recall "<query>"`. Use root/working-tree differences, cheap broad searches and targeted reads of relevant callers, consumers and sibling implementations. Trace who owns the behavior, duplicate decisions, reuse opportunities and obsolete paths. Read actual producer output and consumer expectations, not only types or mocks. A product direction statement does not authorize invented UI or other features.
2. **Repair the cause.** Prefer the existing owner or mechanism when it fits. Remove superseded paths and consolidate duplicate responsibility in the same scoped change. Preserve necessary compatibility and independent failure boundaries, recording why each exception remains. Similar code can serve different contracts; no deletion quota, blanket DRY rule, speculative refactor or compulsory generic abstraction.
3. **Evolve coverage.** Update tests with the accepted contract. Consolidate duplicated setup and policy matrices; retire obsolete assertions. For a removed meaningful case, identify the retained check that covers it or explain why the contract no longer requires it. Preserve real process, wire, persistence, platform and interrupted-work checks wherever those boundaries matter. Passing mocks and test counts cannot establish integration. Run focused checks while iterating; broaden when changed dependencies or remaining uncertainty warrant it, including any required final combined gate. Do not reread the whole repository with an LLM or rerun every suite after each edit.
4. **Retain and reuse evidence.** In existing checkpoints/handoffs, keep concise findings with source paths/locations and root or working-tree identity, relevant dependencies/configuration/tools, assumptions, accepted exceptions, and check commands/outcomes/limits. Keep full evidence and context available at their existing sources and retrieve details progressively through locators; this is retrieval, not data pruning, and preserves required full resume ingestion. Another harness starts from this record and the current delta rather than replaying all discovery. Reuse a finding only after checking its validity boundary: a changed caller, dependency/interface, configuration, tool or assumption can invalidate it even when the named file is unchanged. Recheck affected conclusions and checks, reusing the rest. Notes are context, not automatic verification authority; exact-source command observations retain the stricter semantics below.
5. **Account for total cost.** Include token use, runtime and avoidable rework in the result. Use measured native usage/timing when available; otherwise label proxies (such as bytes, words, tool calls or scoped command timing) and unavailable data. Compare against the starting point and explain necessary net increases. Savings never justify hiding failures, omitting relevant context or silently skipping validation. Reasoning belongs in the native harness; local StateRoot only stores and executes deterministic continuity operations. Use existing records, not a new audit subsystem or local AI service.

Examples of applying the procedure:

- **Producer/parser mismatch:** a producer emits a shorter degraded-status row than its consumer expects. Trace the shifted fields through downstream views; exercise actual output through the consumer. Preserve degraded evidence and the shared status owner's semantics. Repair the boundary rather than invent a dashboard or duplicate status policy.
- **Small dependency change:** the parser file is unchanged, but its producer's format changes. Invalidate the affected compatibility finding, inspect the delta and rerun that boundary check. Reuse unrelated findings whose assumptions still hold; prior exact-source verification does not cover the changed tree.

For optional Wiki compilation, declare relevant source/instruction/tool files
and selected Skill resources with `stateroot wiki compile --dependencies
'[...]'`; the array replaces the retained declarations (`[]` clears them).
Use project-relative file references or the existing Skill selector/file
contract. Resolved content enters the generation payload. Do not hand-edit
inbox frontmatter. The completed deterministic floor and optional successful
generation have separate identities. Failed or interrupted optional apply
retains the previous success and can retry at the existing boundary; output
conflicts preserve authored bytes. Once publication starts, recovery material
survives later source/configuration changes and `--force`; archive preservation
precedes apex demotion. Changed learning inputs still require actual mining.
An optional output conflict does not block new notes from the keyless floor;
its newer Wiki writes remain intact alongside the retained conflict journal.
Optional log publication appends once; it never restores an older full log
over newer floor entries, including when recovering previously saved journals.
A successful apply is synthesized output,
not semantic verification. Undeclared dependencies remain unknown.

## Continue an oversized hook delivery

Use the exact continuation ID from the hook in the same checkout. Read required
pages in order before relying on the working brief, and follow supporting pages
when they answer a question from the task. Repeating a page reads the same
capture, even after a new handoff. Treat a missing or changed capture as
incomplete and obtain the current full context through the usual resume path.

## Desktop clients

Use the CLI on the computer and checkout the agent actually controls. ChatGPT Work can share the Codex hook file. Verify its own thread through `doctor --json` and review any changed hooks the client prompts about. With no hooks, use the project instruction for session-bound resume on each turn. A repeat presents incoming mail and returns a short confirmation while context is unchanged. Check the `conversation` fields for the exact peer, native hook delivery, explicit resume, capture and snapshot status. Assisted prompts carry `agent_supplied` provenance. No local hook can confirm that a disconnected desktop window has woken up.

WorkBuddy AI uses its own settings and skill folder. For Kimi Work or Claude Cowork use `stateroot plugin build --harness kimi-work --out <fresh-path>` or `--harness claude-cowork`. Install the generated package with the desktop client's native plugin controls. It binds to the current project and fork. The runtime needs local CLI and checkout access for hooks and stdio MCP. Use `--format 1.0` for a skills/MCP package with no lifecycle handlers and `--no-mcp` when a connector already owns the server. Use a connected computer if the client runs in a VM without local file access. Never claim that local setup implies cloud access.

## Scheduled work

Schedule definitions, dispatch history and completion evidence belong to the project. Automatic execution belongs to the creating installation. A copied schedule alone cannot start work. Check the local service and the job's `armed_here` separately. The service must be running. Expect a delay up to a sweep under normal conditions. A missed series catches up once and keeps its original cadence. Five-field cron defaults to UTC. Supply the user's IANA zone explicitly for local calendar time.

An assignment opens a dedicated peer. Recurrences reuse that live conversation while available. Use `--fresh` for a new one every time. A named `--session` or `--peer` stays pinned even if unavailable. Choose the exact existing conversation, never guess from recency. Use `--fork <name>` for a live worktree, or create the schedule from it. Management commands find the owning project from that fork. The opening includes the task, run ID and evidence command. Follow the normal native delivery limits below. A pending admission, offline receiver or trust prompt may delay work. Inspect `delivery` for the peer, thread, terminal and wake details. Avoid creating a duplicate schedule to work around a queue.

`schedule native [--source openclaw|hermes|codex] --json` checks the user's local sources on demand. Native jobs stay with their scheduler. On an explicit move request use `schedule move <openclaw|hermes> <native-id> --assign <harness> --preview`. Confirm the intended project, task, cadence, timezone and destination against the user's request, then repeat without `--preview`. Move only supported prompt jobs. This preserves prompt and timing with the selected receiver's native configuration. StateRoot pauses the original and verifies it before arming the project job. Leave the original paused. If interrupted inspect both records before retrying. Codex automation files are read-only here.

## Nested delegation

Run `stateroot delegate depth --json` in the current agent. The launch prompt
also reports the worker's level and remaining generations. If a host strips
environment variables, honor the tighter limit in the original assignment and
consult the parent if the two disagree. Keep the inherited environment intact.

For example, `stateroot delegate --to claude --task "Review the API" --max-depth 2`
from depth 0 lets Claude delegate once more. A child at depth 2 must complete
its own work. To end a branch at the next agent, choose current depth plus one.
The cap controls nesting. Keep parallel assignments bounded by independent work
and available resources. Use separate worktrees for overlapping writes.

## Broadcast retries

Use one `--to` per intended session within the project. Exact addresses and unique `delegate:`, `fork:`, `trunk:` and `plan:` selectors work. Use `--request-id <uuid>` before sending when interruption is possible. A retry from the same address with the same ID, selectors, message, mode and reply choice reuses the saved recipients. Inspect each exchange with `peer show <thread>`. A pending native receipt can outlast the sender. Ask for replies with `--ask` and check each one before treating the group as ready. A notice warrants assessment and possible action with no mandatory reply; if you inspect it early from pending mail, follow with the silent `peer ack` so the receipt is recorded and it is not redelivered, never a conversational acknowledgement; use the existing silent `peer ack` only for a simple receipt when needed, and never acknowledge an acknowledgement. Link related exchanges explicitly (`--relates-to` with `--relation followup|correction|retry|duplicate`, or `--worker-launch` with `--worker-attempt` for an attempt).

## Returning to a worker

A delegation ID addresses its current attempt. Check `delegate status <id> --json`
for the worker address, source and `coordination` block: `selector`
(`delegate:<id>`), `worker_link` (`verified` with the exact address, or
`unknown` with a reason), depth allowance, runtime status and explicit
`unknowns`. `delegate list --json` rows carry the same `worker_link` state so
an existing worker is distinguishable from an unlinked registration, and
historical retry rows keep their own launch. A status of `unknown` is missing
evidence, not worker failure or permission to replace the session. A failed
plan lookup cannot establish who worked on a dependency. Match the task and
checkout. Use the verified peer address directly to pin a particular attempt
across later reassignments; use `delegate:<id>` for the current attempt. An
unresolved or ambiguous worker requires independent evidence. Never fall back
to a guessed native chat alias.

`peer ask delegate:<id> 'Confirm and execute' --plan <exact-id> --as <self>`
includes the sending checkout and current plan digest. Use an approved or
active plan there. Check the plan, ownership, dependencies and current body
before working. The recipient resumes in its original checkout. Use the
requested checkout for the new work only if the assignment allows it.
This request neither moves a fork nor overrides another executor. Reply
with acceptance or a specific conflict, or a specific blocker. Keep the
exchange ID for follow-up. Link a later follow-up with `--relates-to`,
`--relation`, `--worker-launch`/`--worker-attempt` and `--delegation`; reuse
the original `--request-id` only for an uncertain retry of the same send.

A worker-return notification warrants assessment and possible action, with no
mandatory reply. Inspect the retained outcome, root and worker link before
reporting or acting; if you inspect it early from pending mail, follow that
reading with the silent `peer ack` from the receiving checkout so the receipt
is recorded and the notice is not redelivered. Use the existing silent `peer
ack` only for a simple receipt when needed, and never acknowledge an
acknowledgement: a receipt is bookkeeping, never a conversational reply.
Explicit acceptance, requested confirmation, changed state and genuine
technical discussion proceed normally.

Claude Code can require a one-time permission prompt in a fresh profile.
If a reopen launch stalls, inspect the attached terminal and report any
native prompt. A launch receipt alone does not prove presentation.

## Closed native conversations

A newly addressed peer exchange or due scheduled occurrence first uses the
ordinary live-session delivery routes. If StateRoot can prove that its
recorded terminal has exited, or qualify an exact local native history and
closed owner, it starts a native resume of the original conversation. The
receiving hook must identify that same session before mail presentation.
Relaunches preserve the project/fork, local native profile,
stored message and peer address. A per-peer launch reservation prevents duplicate
terminals. A relaunch failure stays visible through the launch status. The background service also recovers newly recorded requests with retained
relaunch intent. Historical mail from older versions and internal delegation
notices keep their existing delivery behavior.

Exact interactive resume adapters are available for Codex, Claude Code,
Command Code, Pi and CodeBuddy conversations with a qualified StateRoot-managed
terminal exit. On Linux and WSL, native Codex and Claude Code can also qualify
independent sessions from observed process ownership or exact local transcript
and native liveness evidence. Prior registrations need sufficient native
evidence. Unsupported desktop clients, foreign installations, ambiguous fork
bindings and unknown or interrupted owners retain pending messages. Consult the
native sign-in or trust prompts in a relaunched terminal if they are needed.
The originating computer must be running and the target harness installed.

## Independent peer conversations

`peer create` launches an installed interactive Claude Code, Codex, Command Code,
Pi, Gemini CLI, CodeBuddy or OpenCode client. The receiving client needs its
StateRoot integration installed. It uses its own model and credentials and
the native full-access mode supported for the authorized launch. Verify that
native tool permissions allow the work to proceed unattended. The opening
message stays in StateRoot until
the native conversation identifies itself. Startup can require first-run
setup in the new terminal. Never guess a recipient from the newest registration.

On Linux, WSL and macOS the detached terminal uses tmux. Give the user the
reported attach command. Detach with Ctrl+B then D. Windows opens a console.
`--foreground` uses the caller's terminal and waits for the client to close.
Exit the native client to finish the session and release the checkout lease.
Later mail follows the normal harness wake rules. Unix Codex peers created
this way use a private native app server and require Unix socket support.

New StateRoot-launched native sessions use the recorded filesystem spelling
of the checkout, including on case-insensitive Windows and WSL volumes. A
native conversation resumed by exact ID uses its retained checkout spelling.
If an older CommandCode session is missing from an editor's session list,
compare the native transcript's cwd with the editor workspace path. Command
Code can index differently spelled paths to the same directory under different
session-store names. Use the existing terminal or the original native workspace
path to access that conversation.

Use `peer status <uuid>` to distinguish a pending launch, a registered session,
and exit or interruption. Inspect the original exchange with `peer show`
before replacing a failed or interrupted session. Launches stay inside this
project. A notice to another project still requires its exact existing peer.

## Code Mode and reuse

StateRoot always provides its own complete tool definitions, including on
portable bridges. It requests eager loading from clients that support it.
Eligible third-party servers offer a smaller catalog when it saves space. This
works even with native tool search disabled. The server and tool names stay
the same. Call that server's `sr_schema` with `{"tool":"plan_graph"}` for the
original definition. Omit `tool` for prior outcomes on this checkout. A
changed schema invalidates previous matches. Use the original interface if
the helper is absent. Existing connections pick up changes on reconnect.
For shell access use `stateroot mcp tools --tool NAME` for a local schema.
Add `--actor HARNESS --server SERVER` to inspect an external stdio tool.
Omit `--tool` to browse the server. `mcp scan` distinguishes compact
launchers from native ones. HTTP, SSE, paginated catalogs and clients with
their own private registrations retain native delivery.

If `sr_code` is advertised, supply a short Rhai expression alongside the
normal arguments. For example, call `plan_graph` with
`{"sr_code":"data.ready.len()"}`. The filter sees the structured result,
decoded single text block, or content array as `data`. It has no tool or
shell access. Tool errors pass through. If a filter fails on a completed
operation, inspect the original result and do not repeat a write.
If StateRoot asks for a fresh catalog before dispatch, refresh `tools/list`
and check the current definition before trying again. Code Mode stops on a
catalog change. Check previously attempted calls before resuming a program.
Usage history publishes new outcomes immediately. Repeated counts can lag
briefly while a connection is open.

For several calls in one step, send Rhai source to `stateroot mcp run`
on stdin. Use named StateRoot readers directly. Example for another harness
to reuse in this checkout:

```sh
stateroot --actor codex mcp run --save progress <<'RHAI'
let graph = tool("plan_graph", #{});
let handoffs = tool("handoff_list", #{limit:1});
#{plans:graph.nodes.len(), ready:graph.ready.len(), handoffs:handoffs.total}
RHAI
stateroot mcp procedures
stateroot --actor cursor mcp run --reuse progress
```

Use your actual harness for `--actor`. For an explicit, authorized global
stdio connection add `--server NAME` on each run and call
`tool("NAME/tool_name", #{...})`. Use the native harness for protected,
interactive or remote connections. Check effects before replaying a
procedure with `stateroot mcp procedures NAME`. A failed script does not
roll back earlier calls. Scripts can
make up to 32 calls. Use `--data` for JSON input. Only the explicitly saved
program source and tool references persist with the procedure, so keep
variable inputs out of its source. Carry the procedure name and necessary
bindings in the existing continuation when transferring work.

Use `stateroot mcp sync --dry-run` to check projections. For compatibility
set `STATEROOT_MCP_MODE=full` in the launching environment and run
`stateroot mcp sync` to restore native launches. Unset it and sync to
resume automatic optimization.

## Progressive Skill reuse and source-linked authoring

Without shell access, local MCP `skill_inspect` reads package identity and
resources; `skill_propose` supports optional evidence and base64 resources with
immediate activation. MCP `root_inspect`, `root_compare`, `transition_inspect`,
`handoff_list`, `handoff_inspect`, `verification_inspect`, `plan_inspect` and `plan_graph`
expose existing continuity readers. Verification is an observation, not
semantic acceptance; use exact handoff IDs when a sequence is ambiguous.
MCP `native_session_inspect` reads an explicit retained archive and optional
saved operation receipt without launching the native harness. Its operation
state is the last recorded observation, not a fresh destination verification.

The native agent chooses applicability from `stateroot skill list` or
`stateroot skill scan --json`; StateRoot does not select Skills or judge
whether completed work generalizes. Keep reference-only/native routes visible
and delegate through their existing routes when appropriate.
The existing workbench Intelligence view reads that inventory alongside
`rules list --json`, `mcp status --json`, `mcp doctor --json`,
`mcp tools --json`, and `doctor --json`.
It shows configured state separately from observed use; unknown loading or
invocation is never presented as success.

1. Inspect a chosen Skill with `stateroot skill show <identity_key> --json`.
   Read the needed entrypoint/resource using `--digest <package_digest>
   --file <relative-path>`. A changed digest or ambiguous name requires a fresh
   inspection; do not silently use different bytes. Full metadata/source
   evidence is available on detail inspection, not repeated in the catalog.
2. Report actual evidence: projection is availability, file delivery is not
   proof of reading, and reading is not application or a successful outcome.
   A missing or explicit inspection selector does not establish task-level
   selection; report an actual choice separately through the normal handoff.
   Name the native harness/model when known, the bounded task, resources read,
   actual action, result and limitations. Only Pi currently declares isolated
   Skill discovery for StateRoot-owned launches.
3. When a useful procedure is worth preserving, `stateroot skill write
   --input - --from <harness>` accepts the existing explicit authoring content
   (`slug`, `skill_md`) plus optional `files_base64` resources and `evidence`
   references. Preserve actual source plan/body/root/session/delegation/
   verification locators and declared/observed/historical status. Historical
   success is not current verification; missing or foreign references remain
   context. Supplied status never makes an assertion authoritative.
4. Explicit writing activates immediately, with no candidate/promotion gate.
   Retain relevant resources and context; omitted resources survive updates.
   Supplied resources carry bytes; new scripts need their interpreter unless
   executable permissions are established separately. Existing modes survive
   updates, but package hashes do not certify them.
   Sidecar provenance is outside the package byte digest and has a separate
   metadata digest. Inspect `hash_exclusions` before claiming complete hash
   coverage. Checkpoint the actual result through the normal protocol.

CLI `skill write` and MCP `skill_propose` use the same shared package writer,
including optional resources and source-bound evidence. Existing MCP inputs
remain valid; explicit authoring activates immediately.

## Raw evidence in recall

The derived cache is
`.stateroot/local/memory-index/<host-namespace>/memory.sqlite`, isolated by
a stable runtime namespace (boot and PID namespace on Linux). SQLite
transactions cover initialization and refresh with crash recovery; another
runtime's locks and databases are never deleted to force progress.
`stateroot memory recall state` refreshes the current runtime's cache;
`doctor` and `status` report its selected path, generation and health.

When no current committed generation is readable, the legacy
`.stateroot/local/memory.sqlite` is a read-only fallback, followed by bounded
read-only discovery of prior-runtime caches: at most 128 directory entries,
a 250 ms metadata-scan budget and eight database opens. Old directories stay
on disk and discovery is not exhaustive. Preserved fallback hits always
remain `Stale`, subject to current source visibility, removals and tombstones;
they never establish a `Current` index.

`memory recall` searches bounded raw observations even when the derived index
is unavailable. Raw events are labeled `(raw observation)`, with stable
`cap_…`/`obs_N` references for `observations show <id>`. Equal text does not
mean the same captured event. Raw availability is not an index backlog claim.
The requested hit limit includes up to three reserved raw-event slots.
Source resolution preserves intact records among corrupt siblings and keeps
legacy physical line locators. An unresolved ID with incomplete archive
coverage is unavailable, not confirmed absent; inspect `observations health`.

Read index degradation and raw coverage separately, including on no-match.
A `Current` index can still have partial raw coverage; freshness does not
prove every raw observation was searched.
Discovery, file/byte windows, unreadable/corrupt records, and result limits can
make coverage partial. `observations search` and `observations health` inspect
retained evidence beyond the recall window; recall never deletes that evidence.
CLI recall and MCP `memory_recall` use `memory_index::search_report` to carry
these facts. MCP retains its `hits` and `gates` fields alongside `index_state`,
`index_detail` and `raw_coverage`, even on no-match. Tool-domain failures set
`isError` and preserve the JSON payload. Usable fallback hits report degradation
without becoming a tool failure; no hits plus an index error sets `isError`.
Check the installed CLI version when qualifying a transport.

Native OpenClaw trajectory companions are excluded only from canonical
session enumeration and retained on disk. Do not generalize that format rule
into suppression of other evidence.

Cursor's third-party import setting can run both native and Claude-configured
hooks for one tool call. StateRoot uses the top-level Cursor envelope for
attribution. Matching native tool IDs, event phases, lineage and payload
digests allow repeat delivery to be recorded as a replay. Historical capture
IDs remain inspectable. A corrected read includes the originally recorded
harness when the retained source establishes the emitter.

## Verification and publication

Run `stateroot plan verify <id> -- <project-check-command> [args...]` on the actual source to retain command evidence. The observation binds eligible source bytes and the plan body; its source-root pointer may predate unsnapped edits, so compare the observed product tree, not just the root pointer. Exit zero is command evidence, not semantic acceptance. `--evidence` is authored review text, not a command receipt.

For a reconciliation candidate, verify there using its owning repository, then restage the observation metadata and publish from the owner. Do not snapshot the candidate or create a private repository. A staged candidate prints an exact `verification v_…` ID from `plan verify`; run `stateroot merge --stage <attempt>` again to seal that metadata into the candidate, then publish with `stateroot merge --continue <attempt> --verification <observation-id> --evidence "<authored review>"`. `--verification` validates the exact successful observation against this attempt, its frozen trunk checkpoint, plan body and eligible product source; changed candidate bytes reject stale verification and require restaging and fresh checks. Metadata-only restaging preserves unchanged product evidence across `staged_tree` changes. Unchanged source may reuse evidence; changed source needs new checks. No verification command runs automatically. Raw stdout/stderr stay in the owner's local verification lane after publication and candidate cleanup.

Check `stateroot merge --help` for `--verification`: when the flag is absent, the installed CLI is older; keep the authored `--evidence` workflow and do not pass the unsupported flag. The editor Workbench shows machine-verification commands only when help confirms support and otherwise keeps authored guidance, including when a probe is inconclusive.

When automating installation, parse the complete stdout of `stateroot install --json` as one document and inspect its `install` outcome. Human scheduling and editor-reconciliation messages belong to stderr. Malformed output is not success and must not be repaired by stripping arbitrary text or recording a Ready receipt.

`status --json` and `doctor --json` expose storage/lifecycle facts; doctor nests
them under `authoritative_state`. For Linux/WSL legacy Cargo output, inspect
`fork --migrate-output NAME [--output-path target/child] --json`, then apply only
a justified exact inventory with `fork --migrate-output NAME --input - --json`.
JSON carries `expected_tip`, `expected_inventory`, `reason`, optional matching
`fork` and relative path (default `target`). Repeated input advances `evicting`;
unknown/retained data is not declared disposable by the framework. Keep a scoped
same-filesystem cache root for atomic large-output moves. Native Windows legacy
migration and general Windows descendant ownership remain unqualified. Existing
native target overrides, history and human worktrees retain their ownership.

## Portable exchange and exact-revision review

Use `exchange export --root <root> --output <new-file>` and `exchange inspect
<bundle>` to create and validate local v2 bundles. `exchange import <bundle>
[--dest DIR]` retains state without moving the head. `exchange materialize
<bundle> [--dest DIR] --yes` applies a fresh/same-project fast-forward, preserving
current exclusions, human branches and index; conflicting work/policy refuses.
An existing checkout keeps saves that race a restore. If a save prevents
rollback, inspect the reported recovery directory under
`.stateroot/local/exchange-recovery-*` before retrying. It can contain original
files and copies displaced during rollback. Close any editor handles before
inspecting unavailable recovery files. Check the current root and compare
those files with the live checkout. Validated immutable evidence can survive a
failed restore.
Local v2 does not imply Cloud v2 compatibility, native-session restoration,
machine-local verification output transfer, environment reproduction or authenticated approval. Explicit
omissions prevent full shared-evidence claims. Import never executes scripts.

Review offered B independently of a contributor's later D: from the coordinator
create `fork <B> --name submission-b --worktree`, inspect the exact offer packet
with `--project <contributor> handoff show --id <packet>`, prepare/stage the offer,
verify the candidate and publish only that checked attempt with
`merge --continue <attempt> --verification <observation-id> --evidence "<authored review>"`.
A moved target requires a new attempt; changed candidate bytes require restaging
and applicable verification. Confirm the merge parents identify the target and B,
not D. Link the exact offer, roots, attempt, verification and result in the return
handoff. The full staged tree includes shared metadata; verification's product tree
identifies product bytes. Metadata-only restaging does not invalidate unchanged
product evidence. Local attribution and command exit zero are not semantic approval.

MCP handoff readers expose `handoff_root` / `checkout_root` without changing
packet selectors or ambiguity refusal. Missing packet roots stay null. Digests
distinguish packet and live roots when they differ. Root metadata availability
separately reports a local sidecar, absent-sidecar/Git-retained, or unavailable;
existing `metadata_status` values and publication checks remain unchanged.

## Dependency execution

The continuity brief labels its graph `scope: open_work`: it observes unfinished
work, current bound history and the prerequisite evidence those plans require.
Use `stateroot plan graph --json` for the complete historical tree. Execution
admission still obtains a fresh complete graph; the brief is not authorization.

The plan sidecar is the sole declaration owner. `plan graph --json` exposes a
stable observation identity and each plan's current revision; `plan declare
<exact-id> --revision <revision>` reads a replacement declaration from stdin.
Explicit edits use v2 metadata so older writers refuse them. Do not infer edges
from Markdown or upgrade live programme records while testing schema changes.
Completion edges bind the exact prerequisite body/receipt. Source edges also
check declared output hashes against the completion root, executor publication
and current files. A staged merge or a published merge retaining main's bytes
is not proof of required output availability. Native compatibility judgment is
recorded with `plan accept-source`, tied to unchanged published target source.

Keep assignments separate from worker evidence. An authorized dispatch carries
its existing authorization, task and stable operation identity in the assignment;
service/hooks and `plan advance` use the same detached-worker key lock and
revalidate readiness at launch. Automatic reservations belong to the verified
trunk owner across registered executor forks; Git location, fork registration,
project identity and current owner authorization must agree. Fork graphs read
that shared reservation. Keep automatic programme declarations synchronized with
the owner; a stale fork cannot revive an abandoned or reassigned operation.
Manual delegation retains its caller-owned record. Observations never retry an existing attempt.
Inspect unknown/starting attempts from the original runtime; do not invent a new
key to bypass uncertainty. Manual retries of proven failed/lost workers retain
the existing attempt history. Ownership overlap is visible for native judgment,
not a promise that graph-independent work can edit the same files safely.

## Update troubleshooting

On Windows, automatic CLI updates run without a console window. For daily
or hook-triggered updates, look for updater output in `update-scheduled.log`
under the StateRoot config directory. Manual `stateroot self-update` prints
its result to the calling terminal.

After a CLI update, rearming refreshes the current channel's release metadata
before reconciling editor extensions. This avoids stale asset IDs and version
information when rolling releases replace their VSIX and manifest.

Release API quota is shared by public IP, so repeated Windows update failures
can also affect other users behind the same network. Updated clients try the
public `stateroot-release.json` asset on a confirmed API rate limit and retain
checksum verification. Older clients/releases may lack this fallback; do not
assume every `403` is a rate limit or retry in a loop before GitHub's reset.

In PowerShell, an existing GitHub CLI login can supply a token without printing
it: `$env:GH_TOKEN = gh auth token --hostname github.com`, then check
`$LASTEXITCODE` before running `stateroot self-update`. If not signed in, the
user can run `gh auth login --hostname github.com --web`. VS Code sign-in does
not automatically authenticate the updater; GitHub CLI may store its token in
the OS credential store rather than a readable `hosts.yml`. Do not ask users
to paste tokens into chat. Keep login optional for normal public updates.

## Handoff Packet Fields

Use checkpoints for ordinary progress. When work needs a deliberate handoff,
prefer a **flag-first** write. Use `--input -` for a large packet.

```bash
stateroot handoff write --from <resolved-current-harness> [--to <harness>] \
  --objective "Durable goal" \
  --task "Immediate work boundary" \
  --context-summary "Detailed continuity narrative" \
  --next "First concrete next action"
```

Resolve `--from` explicitly to the actual current harness. Use `--to` for a
harness switch. A session-end hook can preserve continuity automatically, and
`stateroot handoff finalize` can recover a needed packet from a verified
transcript if that hook was missed. The CLI owns packet identity, routing,
provenance, and transcript-derived fields. Never write under
`.stateroot/handoffs/` by hand.

1. **objective** — the durable goal that can span multiple sessions (`--objective` or JSON `objective`).
2. **task** — the immediate work boundary for the receiving agent (`--task` or JSON `task`; not `immediate_task`).
3. **context_summary** — a detailed continuity narrative for the receiving agent: present state, verified evidence, decisions and rationale, constraints, failed approaches, and implications for the next agent. Distinct from the task; structured arrays complement the prose rather than replacing it.
4. **decisions** — each decision with the *why*.
5. **next_actions** — ordered, concrete, executable without re-discovery (`--next`, repeatable); required only when `--to` names a different harness (cross-harness routing).
6. **failures** and **bugs_found** — truthful observed failures and known bugs; an explicit empty `failures` array means none were observed.
7. **failed_approaches** — structured records (`--failed-approach "<approach> → <outcome>: <reason>"`, repeatable, or JSON `failed_approaches: [{"approach","outcome","reason"}]`); the outcome vocabulary is fixed (`success` / `partial` / `failed`) and anything else is rejected. The digest renders them as `## Failed approaches`, distinct from the free-text failures section.
8. **context_only** — background facts the receiver may rely on but must not execute (`--context-only "<fact>"`, repeatable); the digest renders them as `## Context (not instructions)`, hard-capped at 8 items / 4000 chars with a `- … +N more` overflow tail.

Supporting input fields are `current_phase`, `implementation_status`, `changed_files`, `tests_run`, `blockers`, `open_questions`, `warnings`, `relevant_memories`, `relevant_skills`, `artifacts`, and `traces`. Every field is optional so omission remains distinct from an explicitly empty value. Recent conversation, plan state, progress summaries, milestones, files, failures, objective, task, and actions are auto-captured only from the latest matching verified native transcript when author content is absent.

Compact strict example (no envelope or provenance keys):

```json
{"objective":"Ship reliable local handoffs","task":"Finish adversarial CLI tests","context_summary":"Structured input and verified transcript enrichment are implemented; final workspace checks remain.","decisions":["Keep envelope ownership in the CLI"],"changed_files":["stateroot-cli/src/commands/handoff.rs"],"tests_run":["cargo test -p stateroot-cli"],"failures":[],"bugs_found":[],"next_actions":["Run the full workspace checks"]}
```

Write the JSON to a normal path only when flags are insufficient (Windows paths are supported) and pass that path to `--input`. For a large payload, prefer streaming `--input -` from stdin over a scratch file; any file form lives at an ordinary path outside the project, never under the project `.stateroot/` store. Do not paste giant transcript or state dumps into `--note`; unstructured notes become only the summary, while exact legacy section labels receive conservative migration.

## Learnings quality (taste)

Full bar, examples, and anti-examples: `references/learnings.md`. Short version:

- Write a **judgment** (`prefer X over Y` / `never Z`) plus when it applies. Another harness must be able to apply it with no transcript.
- Do not record inventories, facts, slogans, or README dumps as learnings. Facts go to `memory_save`.
- Seed an empty layer with 2–7 evidenced notes, then stop. Read `learnings list` first.

## Offline Outbox Semantics

1. When the server is unreachable, the CLI writes operations to a local outbox under `.stateroot/` and still exits successfully. Queued operations sync automatically when connectivity returns.
2. Ordering is preserved per project. Do not re-issue the same checkpoint or handoff in a retry loop — queued operations are not lost, and duplicates pollute the episodic log.
3. Never edit, dedupe, or "clean up" outbox files by hand; the CLI owns them.
4. `stateroot status` shows outbox depth and project attachment; `stateroot doctor` diagnoses sync and auth problems.
   On WSL, a running or degraded systemd user manager can host the continuity
   service. If unavailable, StateRoot resolves the current distribution before
   registering an owned Windows task. `stateroot service status` reports the manager.
5. After reconnecting, run `stateroot resume` to see synced state. If a write reports a conflict or stale revision, re-read with `resume` and retry the write exactly once.

## Codex peer wake

On Linux and WSL, the adapter finds the live stock Codex editor process
that owns the registered session, verifies the exact thread and checkout,
and submits through the bundled app server’s native follow-up queue. A peer
registered before an upgrade can be rediscovered during send or service
recovery. Ambiguous ownership leaves the message pending. This route uses
follow-up delivery even when the sender requests steering.

With an already-running Codex app server listening on a Unix control socket,
bind the receiving address from its checkout with
`stateroot peer bind-codex --as <self> --socket <absolute-path>`.
The server must already own the loaded thread in that worktree.

For an explicitly launcher-managed editor on a Unix host, run `stateroot peer codex-launcher
--codex <path-to-native-codex>` and point the Codex extension's
`chatgpt.cliExecutable` development setting at the printed path. Reload the
editor and reopen the existing conversation. The launcher uses the chosen
native executable, connects the editor to its local socket, and registers the
loaded conversation. Future peer sends can request a turn there. The launcher
can also pick up retained mail as the editor reopens the thread.

Use `peer show` for presentation and reply evidence. Codex native queue
acceptance and inbox presentation are separate observations. The native
follow-up queue starts an idle thread or waits behind an active turn without
steering it. If the socket, loaded thread, or native queue is unavailable,
the message stays in the same inbox for a later eligible hook.

An ordinary peer exchange addressed to a Codex session registered in another
local project can also wake its proven stock editor owner on Linux and WSL.
StateRoot verifies the same native session in both projects and submits a
reference to the original exchange. The receiving agent reads it using the
provided `--project` command, then acknowledges or replies through its original
mailbox. The original exchange and sender provenance remain available there.

## Claude Code native sessions

`session sync` retains supported Claude Code session prefixes under
`.stateroot/local/sessions/native-claude/`. The retained prefix ends at the last
completed **main-thread** assistant message: subagent (sidechain) records never
close a turn, because a boundary settled inside a subagent exchange produces a
copy with no main thread that the harness refuses to resume. A live file
commonly has an unsettled tail (a turn awaiting tool results), which is reported
as partial capture of the exact older boundary. Every archived line must parse — a corrupt record is reported, never
silently skipped — and the source prefix is rechecked after metadata reads, so a
truncate or rewrite cannot change what was retained.

`session show <id>` lists the archive digests for that session. Selecting one
with `session restore <archive> --operation-id <uuid>` verifies the manifest and
the retained bytes before writing anything.

Restore writes a **new** session file into the Claude store resolved through
`CLAUDE_CONFIG_DIR` (falling back to `~/.claude`), preferring an existing slug
directory for the project. The destination is created with no-overwrite
semantics, gets a fresh session id, and is parsed back with the Claude reader
before the operation receipt is recorded; a rejected file is removed. Operation
ids are idempotent and bound to one archive. `--home <dir>` redirects the write.
Capture never modifies the live session; restore never edits or replaces an
existing session file.

`session transfer <id> --to claude` maps the canonical timeline to Claude
records with a fresh `uuid`/`parentUuid` chain: user and assistant messages
natively, tool calls as `tool_use` blocks (the original call id is preserved so
results correlate), tool results as `tool_result` blocks, compaction summaries
as marked user notes (adapted), and plans or unmatched native types dropped.
History is never capped; the fidelity report names every adaptation and drop.
No `version` field is invented. `--dry-run` prints the plan without writing.

Resume with `claude --resume <id>`; the absolute transcript path printed with
the hint is also accepted by `--resume`. `claude --continue` selects the most
recent conversation in that directory and skips sessions created with `claude
-p`, so the copy is reachable there only while nothing newer exists.

## Qualified native Codex recovery

Existing session import automatically retains supported settled native Codex
boundaries locally. A final handoff is not required. Use `session show <id>` to
select the exact archive digest, then `session transfer <id> --to codex --archive
<digest> --operation-id <stable-uuid>`. Reuse that UUID for an interrupted retry;
uncertain outcomes reconcile without creating another native fork.

Failed and interrupted turns retain their original status and do not prevent
capturing a later settled turn. Partial capture explicitly names its older
boundary and uncovered suffix; do not treat it as fresh full-source capture.
Concurrent inspection refuses stale receipt publication, preserving newer
observed continuation evidence.
Standalone legacy error events stay in the raw archive but are explicitly
unqualified for native recovery because Codex 0.149.1 drops them during fork
persistence. Terminal task-completion errors remain supported.

Qualification currently covers Codex CLI 0.149.1 experimental app-server on
Linux x86_64, legacy rollout history and the original workspace path. A fresh
native home/registry works with matching captured file configuration. The
native model/provider/permission settings must match. A missing live rollout
can recover from retained bytes; missing/corrupt retained bytes cannot. Do not
substitute a newer live conversation or treat project-root restoration as
native history recovery. Archives and receipts stay under local sessions and
are not transported by roots.

Transfer verifies raw SHA-256, source ancestry, full historical turn identities
and the payload prefix before returning a native resume command. Its prefix
digest excludes only the outer transport timestamp that native fork rewrites;
new destination metadata and later turns need not equal source bytes. Native
Codex performs continuation. `session show <id> --operation-id <uuid>` observes
completed native output separately; assess useful retained context from the
actual output, never file creation alone. StateRoot does not restore credentials,
install software, switch accounts or reconstruct historical launch arguments.

### Service startup and upgrades

The existing deterministic service registers Windows/WSL startup for the current user, using an interactive token at normal privileges. Its heartbeat records actual process startup and progress between projects, not acceptance of their work. On Linux and Windows, process-start, config and mapped-executable identity remain required when stopping a service whose binary has been parked by self-update. Unknown/foreign owners are retained; do not delete shared project locks or invent a running-service claim from a PID alone.

### Editor lineage connections

The Lineage view retains its graph rails. While the canonical CLI topology loads, root records remain visible; a failed refresh is labeled and offers Retry connections. Opening Lineage retries unavailable topology without inferring connections from checkout sidecars.


### Paged lineage inspection

`stateroot log --json --limit 50 --offset 50` reads a metadata window while
retaining complete lightweight connection topology. Compare pagination history
identities before combining windows; refresh the first page if topology or fork
state changes. Traversal still covers retained history. No paging flags preserves
the full existing response. On older CLIs, only a confirmed unsupported `--limit`
argument justifies retrying unpaged; do not mask an operational failure as an old
CLI. The editor supports both responses and keeps selections across pages.

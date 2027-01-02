# StateRoot — cli

User-facing CLI documentation is published at **https://stateroot.dev/docs/reference/cli**.

`stateroot --help` and `stateroot <command> --help` remain the in-binary reference.

## `stateroot init` — init seeding

`init` no longer leaves `.stateroot/` empty. After writing the skeleton it
**seeds** project state from what the repo already declares, writing only
into placeholder/empty slots (user content is never overwritten; re-running
`init` is safe):

- **Deterministic seed (always, zero LLM)** — objective from the README title
  + first paragraph, next actions from `TODO.md` checkboxes / roadmap
  bullets, memory facts (top-level layout, observed docs, git origin remote,
  recent commits) into `memories/MEMORY.md` under `## Seed (observed at
  init)`, and a numbered `handoffs/current.json` labeled `"provenance":
  "observed"`. Empty repo → `nothing to seed` and no handoff.
- **`--synthesize` (opt-in LLM enrichment)** — asks a backend for a richer
  seed. Auto backend order: local harness CLIs first (`claude`, `codex`,
  `codebuddy`, `commandcode`, `kimi`, `gemini`, `opencode`, `openclaw`, `hermes`, `pi`, `grok`, `zero`,
  `antigravity`, `omp`, `devin` — first whose registry delegation spec is a
  CLI whose binary is on PATH, run non-interactively with piped stdout), then
  the `DEEPSEEK_API_KEY` / `OPENAI_API_KEY` API path. `--synthesize-with
  <backend>` forces one backend (a harness id, `deepseek`, or `openai`).
  Synthesized fields replace the same-origin init seed and are labeled
  `synthesized — unverified (<backend>)`. Synthesis problems never fail
  `init`: a note is printed, the deterministic seed stands, exit stays 0.

## Optional API transports — provider call hardening

The two optional API paths — the synthesis caller (`--synthesize`, continuity
advisory, memory distill) and the local-ingest caller — share one hardened
HTTP client, used only when an operator key (`DEEPSEEK_API_KEY` /
`OPENAI_API_KEY`) is configured:

- **Redirects** — exact-origin hops only (scheme + host + port must all
  match; an explicit default port still matches). An HTTPS→HTTP downgrade is
  refused even on the same host, a cross-origin target is refused outright,
  and a 5-redirect ceiling makes loops fail fast instead of walking the
  request body onto an origin the operator never configured.
- **Response bound** — bodies are capped at 1 MiB: an honest over-cap
  Content-Length fails before body bytes are consumed, and streamed reads
  enforce the same cap, so a pathological endpoint is reported, never read
  whole into memory.
- **Error excerpts** — diagnostics quote at most the first 300 chars of an
  upstream error body, cut on Unicode char boundaries with a `…[truncated]`
  marker. These are raw upstream excerpts: they can echo whatever the
  provider chose to send, so they are not a guarantee that an error body can
  never contain sensitive data — the CLI simply never adds request auth
  headers or the prompt to them.
- **Fallback unchanged** — every API path stays optional: missing keys,
  refusals, and provider failures degrade to the existing deterministic
  observed context pack. No scanner, no capture restriction, no new
  approval, and no always-on LLM.

## `stateroot wiki compile` — retained generation and retry

The deterministic inbox stage remains keyless and automatic at the existing
session-end/pre-compaction boundaries. It records its own completed input
identity. Optional configured generation has a separate successful identity:
provider or apply failures leave that baseline intact, and retrying does not
repeat completed mining. Unchanged input skips generation. `--force` repeats
optional generation; it does not require repeated deterministic mining.

Native agents can declare relevant inputs through the Wiki owner:

```sh
stateroot wiki compile --dependencies '[{"kind":"source","path":"src/parser.rs"},{"kind":"instruction","path":"AGENTS.md"},{"kind":"tool_config","path":"tool-config.json"},{"kind":"skill","selector":"parser-check","file":"references/checks.md"}]'
```

This replaces the persisted `compile_dependencies` array in the inbox's
frontmatter; `--dependencies '[]'` clears it. Omission retains it. File paths
are project-relative. Skill selectors use the existing I2 package inspection
contract, including package/resource digests, metadata and visible unavailable
states. Only declared references are resolved; their content and identities
enter the actual generation payload. Installing or editing an unrelated
Skill does not invalidate it. References express native-authored dependencies,
not observed Skill application, correctness, or automatic relevance selection.

`ingest-gov.json` retains the floor identity/count, optional attempt count and
status, prior successful provenance, generated response awaiting preparation,
and any prepared apply. A valid generated response is reused after preparation
failure; `--force` can request a new response. A prepared apply
contains before/after content identities and exact prepared output bytes; publication uses the existing
memory/wiki/episodic locks. The archive publishes before apex demotion, and
durable publication intent is saved before the first output write. An
interrupted retry completes that saved mutation without another provider call,
even when keys/configuration or input sources have since changed. New episodic
appends are preserved; the saved append operation is applied once. Changed
inputs supersede a proposal only before publication starts. Changed authored
outputs report a conflict and remain intact; a started recovery journal stays
available even with `--force`. A fresh proposal can be requested after an
unpublished output conflict. Changed learning-scope or source inputs remain
due for actual deterministic mining after recovery. If authored output blocks
optional recovery, new notes still pass through the keyless floor. Its newer
inbox/catalog/log writes remain intact and do not rebase or discard the older
optional journal; the optional conflict stays visible. The optional Wiki log
entry publishes through an idempotent append, preserving newer floor entries.
Saved journals from the whole-log writer remain recoverable: an already-applied
old append is recognized, append-only extensions are preserved, and changed
existing log entries remain explicit conflicts. Memory capacity and archive
behavior use the existing memory mutators. Successful publication means the
recorded synthesized outputs were applied, not that their meaning was verified.

The identity covers the actual inbox/catalog payload, declared source and
package bytes, and effective provider/model/endpoint/request configuration. Successful
provenance separates prepared and observed output identities and includes
copied/prepared/payload byte counts and stage elapsed times;
these are local costs, not billed tokens or evidence of semantic savings.
Output identities are SHA-256 of JSON-encoded optional UTF-8 text, so an absent
file and an empty file remain distinct.
It does not claim awareness of undeclared source dependencies or infer semantic
impact from a root label. Output identities cover the existing Wiki catalog;
materialization copies only proposed pages and the fixed memory/archive/index
surfaces, with appended episodic history retained as a delta. This is one retained ingest assessment; it does not
introduce a per-symbol dependency graph or schedule work on unrelated queries.

Handoff synthesis also binds its effective request configuration and validates
its frozen bundle before publication. Its compare/update uses the ordinary
handoff lock, preserving a concurrently authored packet or newly created
handoff. Incidental activity and acceptance stamps remain receiver-owned.

## `stateroot skill` — native-agent discovery and progressive package reads

Local `mcp-stdio` exposes `skill_inspect` for catalog, package digest, resource
and native-route inspection. `skill_propose` accepts the existing `slug`,
`skill_md`, `name` and `rationale`, plus optional `files_base64` and `evidence`.
Package inspection records delivery, not whether an agent applied the Skill.

Read-only MCP tools `root_inspect`, `root_compare`, `transition_inspect`,
`handoff_list`, `handoff_inspect`, `verification_inspect`, `plan_inspect` and `plan_graph`
expose canonical continuity readers. Handoff history accepts an exact packet
ID or unambiguous sequence; paginated history lists IDs for older packets.
`native_session_inspect` reads an explicit archive and optional saved operation
receipt. It reports the last recorded native observation without contacting
Codex or revalidating the current destination; missing archives remain unavailable.
`stateroot rules list --json` emits canonical rule metadata, and
`stateroot mcp tools --json` emits local StateRoot MCP tool descriptions.
`stateroot mcp doctor --json` reports conflicts and dry-run projection actions.
The extension reads these with `skill scan --json`, `mcp status --json`,
`mcp doctor --json`, `doctor --json` and `plan graph --json` when the corresponding workbench
view opens or is refreshed. Discovery does not establish that a harness
read, invoked, or benefited from a capability.
Verification reports observed commands and input
freshness, not semantic acceptance. Tool-domain failures set MCP `isError`
while preserving the JSON error or mutation result in `content`. Recall returns
`hits`, `gates`, `index_state`, `index_detail` and `raw_coverage`, including on
no-match or index failure. Usable fallback hits remain successful results with
degradation diagnostics; no hits plus an index error also sets `isError`.

### Compact MCP catalogs and local Code Mode

StateRoot advertises its own complete descriptions and input schemas up front.
Clients retain control over tool availability and permissions. Setup, install
and MCP sync automatically adapt eligible third-party stdio launches.
Reconnect existing clients after an update. Use `stateroot mcp scan` to see
the launcher for each registration. HTTP, SSE and paginated catalogs stay
native. Small catalogs stay full when the compact form would take more space.
Set `STATEROOT_MCP_MODE=full` in the launching environment and run
`stateroot mcp sync` to restore native launches. Unset it and sync to resume
automatic selection.

Where advertised, call `sr_schema` with `{"tool":"plan_graph"}` for the full
definition, or omit the tool name to inspect prior usage. An optional
`sr_code` argument filters the result locally with Rhai. For example,
`{"sr_code":"data.ready.len()"}` returns the number of ready plans from
`plan_graph`. Refresh the tool list after a catalog change.

`stateroot mcp run` reads a Rhai program from stdin. `--save NAME` retains
successful program source and tool references in this checkout. Pass runtime
values separately with `--data` as JSON. Inspect saved source with
`stateroot mcp procedures NAME` before `stateroot mcp run --reuse NAME`.
For an authorized global stdio server, supply `--actor HARNESS --server NAME`
on each run. Earlier calls can take effect even if the program later stops.

`skill list` and `skill scan --json` expose the full discovered catalog,
including native/reference-only and incompatible capabilities. The native
agent chooses applicability. An empty catalog, missing package and an agent
choosing no Skill are different states; StateRoot does not select a top-k
subset, call a model or infer use from a projection marker. Inspection reports
`selector_state` as `no_selector` or `explicit_selector`; neither proves a
task-level choice. `selection` stays `unobserved`. The native agent can record
an actual selection or explicit no-selection decision in its normal handoff.

`skill show <slug-or-identity> --json` inspects one package's metadata, source
references, native route and observed projections. Default catalog entries
omit full sidecar bodies. Use `identity_key` and `package_digest` from the scan
for an exact progressive read:

```sh
stateroot skill show psi_<identity> --json
stateroot skill show psi_<identity> --digest <package-digest> --file references/example.md
stateroot skill show psi_<identity> --digest <package-digest> --file assets/example.bin --json
```

Plain `show <slug>` still prints SKILL.md when the current identity/version is
unambiguous (including canonical directory aliases and legacy lower-case entrypoints). Ambiguous names expose
all candidates through `--json`; a changed digest returns `changed_package`
and no bytes. JSON file reads carry `content_base64`, including binary
resources; plain reads write the original bytes. Missing files and hash-excluded
resources remain visibly unavailable for a digest-bound read. Reference-only
implementations remain in their native harness; inspection gives the existing
delegation route. Compatibility is reported without hiding readable portable
bytes. `--harness pi` reports the registry's isolation declaration for
StateRoot-owned launches; other harnesses do not inherit that claim.

`skill write --input - --from <harness>` consumes JSON and immediately writes
and projects a canonical project Skill, using the same existing federation
owner. It requires `slug` and `skill_md`; optional `files_base64` maps relative
resource paths to complete base64 bytes. Omitted resources survive updates. Writes stage the complete package before
publication, so invalid/conflicting resources leave an existing active package
and its projections intact. Resource input carries bytes, not a portable mode,
symlink or ACL manifest. Existing file permissions survive updates; new scripts
should be invoked through their interpreter unless executable modes are set
separately. The existing package digest covers bytes, not executable modes.
Optional `name`, `rationale` and `evidence` preserve author context. No plan
receipt, candidate queue or promotion step is required. For example:

```json
{
  "slug": "check-fixture",
  "skill_md": "---\nname: check-fixture\n---\nRead references/example.txt.\n",
  "files_base64": {"references/example.txt": "ZXhhbXBsZQo="},
  "evidence": [
    {"kind": "plan", "reference": "plan_<exact-id>", "body_digest": "<sha256>", "status": "historical", "note": "Procedure derived by the native agent"},
    {"kind": "session", "reference": "<exact-session-id>", "project_id": "<source-project>", "status": "declared"}
  ]
}
```

Evidence entries retain optional plan/body/root/delegation/session/verification
references and unknown future fields. Their supplied status is an author
claim. Detail inspection separately reports unavailable, foreign and stale
references. Historical evidence stays historical; an exact available command
observation can establish only that command's exit, never the Skill's
applicability, generalizability or successful application. Delegation evidence
is retained with `unavailable_delegation_inspection` because its record reader
belongs to the CLI runtime. File delivery does not prove the agent read or
applied it; application/outcome stay `unobserved` until supported by separate
native-harness evidence. A projected wrapper proves only route projection.

`package_digest` keeps its existing sorted file-path/file-SHA256 contract.
`skill.federation.json` and managed projection metadata are excluded; other
existing size/vendor exclusions remain listed in `hash_exclusions`. Full local
resources survive canonical/projection copies; federation report content is
the hashed file manifest, with exclusions visible. Sidecar metadata has a
separate `metadata_digest` (identity, not a semantic certificate). Evidence
updates bind to the current package digest; later procedure changes keep old
evidence visible as a stale package binding. Unknown sidecar fields survive
scanner, writer, sync, projection and explicit report/detail inspection.

The shared Rust adapter is `skill_federation::{author_skill, inspect_package}`
with `SkillWriteRequest` and `SkillInspection`. Both CLI `skill write` and MCP
`skill_propose` use the shared package writer. Existing MCP arguments remain
valid; optional resource and evidence fields use the same staged package
publication contract and immediate activation.

## Desktop agents

Start a fresh conversation after installing or updating StateRoot. If the app asks you to review a hook, check that it points to your installed StateRoot CLI. The Windows installer uses shell-compatible paths. A change to a command may require a new hook review.

| Client | Local integration |
|---|---|
| ChatGPT Work | Uses the Codex hooks when the runtime exposes them. Project instructions give the agent a fallback for loading context, capturing the prompt and registering the exact thread. |
| WorkBuddy AI | Setup merges hooks, MCP, instructions and the skill into the desktop profile. Native hooks can deliver context and pending mail. Explicit resume reads the native session ID. |
| Kimi Work | Setup projects the skill into the detected desktop profile. Use the native plugin package for lifecycle hooks and project MCP. |
| Claude Cowork | Use a local plugin package with a runtime that can reach the CLI and checkout. A remote VM may only have the skill. |

For hook failures in a shared checkout, ask the agent to run `stateroot doctor`
from the failing directory. It checks for overlapping or foreign StateRoot
commands in Codex, Claude Code, Cursor, Gemini CLI, CodeBuddy and WorkBuddy profiles and
ancestor project files. These warnings describe possible configuration conflicts.
Doctor never runs project hooks to test them. Refresh managed user hooks with
`stateroot install` on their own OS. Keep Windows and WSL user profiles separate.
Self-update also refreshes managed hooks during installation repair.

WorkBuddy AI desktop and the WorkBuddy Code / CodeBuddy editor have separate
conversations. The desktop normally uses `~/.workbuddy-ai` or its explicit
`WORKBUDDY_CONFIG_DIR`. Older installations may use `~/.workbuddy`. When both
applications are present, run `stateroot doctor --harness workbuddy --json`
from the desktop conversation to see the resolved profile and delivery
evidence. A shared session ID or an idle skill reminder alone cannot tell you
whether a prompt reached a hook. A manual resume can register the conversation
without capturing a prompt. Verify after a real prompt in the open project.
Desktop mail waits for a native hook or a session-bound resume. The CodeBuddy
editor's ACP connection cannot confirm an idle desktop wake.

Ask the agent to check this conversation with `stateroot doctor --json` in ChatGPT Work, or `stateroot doctor --harness <client> --session <id> --json` for a specific native session. Doctor separates manual resume from hook delivery and limits integration evidence to this installation. Old evidence without a runtime identifier remains in project history. A saved checkpoint can have a pending snapshot if the sandbox denies Git writes. The continuity service retries the current checkout when permitted.

Use `stateroot plugin build --harness kimi-work --out <new-folder>` or `--harness claude-cowork` outside the checkout. Import the result through the app's plugin controls. The package is tied to this checkout. For a portable Agent Plugins host, `--harness chatgpt-work` builds the portable format. Native client support and hook permissions determine which events reach StateRoot.

In hookless sessions the agent can use `stateroot resume --harness <client> --session <id> --prompt-stdin` to register its mailbox, retain the supplied prompt as assisted evidence and read pending mail. ChatGPT Work supplies the thread ID through its environment. Use `--force` after compaction. A queued message may need another turn in the desktop app.

### Reading related updates

Ask the coordinating agent to combine updates and identify decisions that
still need attention. The agent can inspect exact exchanges together.

```bash
stateroot peer brief "$first" "$second" --as "$self" --follow --limit 20 --json
stateroot peer notify "$recipient" 'Correction to the proposed field name' --as "$self" --relates-to "$first" --relation correction
```

Only explicit links expand the selection. Follow-up, correction, duplicate
and retry links preserve the original exchange. Use `--worker-launch` and
`--worker-attempt` together to identify an attempt, or `--delegation <id>`
for a delegation. These are declared links. A reply remains attached to the
precise question it answers. A briefing does not acknowledge messages,
authorize work or trigger execution. Inspect individual receipt states and
any partial coverage before drawing conclusions. Use `peer show` on older
versions.

A notification always warrants assessment and possible action, with no
mandatory reply. Use the existing silent `peer ack` only for a simple receipt
when needed, and never acknowledge an acknowledgement. If you manually inspect
a pending notice or reply early, follow it with that silent `peer ack` from
the addressed checkout so the receipt is recorded and it is not redelivered;
a receipt is bookkeeping, never a conversational reply. Explicit acceptance,
requested confirmation, changed state and genuine technical discussion remain
unrestricted; do not apply keyword filters, budgets or turn caps, require a
state lookup, add approvals or steer unrelated work.

## `stateroot peer`

To ask for a fresh conversation, tell your agent “Start a new Claude Code
conversation on the backend fork. Ask it to check the API and keep it open
so I can join.” The conversation gets its own native session ID and mailbox.
You can keep talking to the same peer after the first answer.

For an agent with a registered sender address, the corresponding commands are

```bash
stateroot peer create --to claude --fork backend --as "$self" --request-id "$uuid" 'How should the API handle an empty result?' --json
stateroot peer status "$uuid" --json
stateroot peer show "$thread"
```

`--request-id` is an optional UUID. Reuse it with identical inputs to recover
the same launch. `--notify` makes the opening a one-way notice. Omit `--fork`
to share the current checkout, or name a materialized fork of this project.
The new terminal uses the harness's supported unattended tool permission mode
for the authorized task and reserves its checkout for the life of the
conversation. Native policies and sign-in requirements still apply. Check `delivery_state`
separately from launch status. The first question arrives through the receiving
session's StateRoot hooks, and subsequent messages use its exact peer address.

Launch targets are Claude Code, Codex, Command Code, Pi, Gemini CLI, CodeBuddy
and OpenCode. Install their StateRoot integrations first. Linux, WSL and macOS
use a detached tmux session. Run the returned attach command to join and
press Ctrl+B then D to detach. Windows opens a console. Use `--foreground`
in a dedicated terminal to run there instead. If registration is pending,
check the terminal for native sign-in or trust prompts. Exit the client
normally when finished. Unix Codex launches require support for the native
app server and `--remote unix://PATH`.

New native sessions use the filesystem's recorded checkout spelling so
case-insensitive path aliases do not create separate native session histories.
Exact-session recovery preserves the previous native working-directory spelling.

Use `peer` to ask a question of an existing agent session on the same project or
another registered fork. Each agent continues its own assignment. The reply
returns to the session that asked, even when several sessions use the same harness.

```bash
stateroot peer list
stateroot peer ask "$recipient" 'What should the API return for an empty result?' --as "$self"
stateroot peer notify fork:backend 'The binding changed; use the updated contract.' --mode steer --as "$self"
stateroot peer inbox --as "$self"
stateroot peer inbox --session "$native_session" --actor cursor
stateroot peer reply "$thread" 'Return an empty array.' --as "$self"
stateroot peer show "$thread" --json
```

Use the exact address from your session’s hook or `peer join --harness <harness>
--session <native-session-id>`. The list contains registered addresses, including
sessions that may have closed. Retrying an uncertain send with the same
`--request-id <uuid>`, recipient and text returns the original question. The
recipient can record a manually read notice early with the silent
`peer ack <thread> --as <address>` from the receiving checkout so it is not
redelivered; a receipt is bookkeeping, never a conversational reply, and never
acknowledge an acknowledgement.
For asks and notices, `fork:<name>`, `plan:<open-plan-id>`, or
`trunk:<harness>` selects a unique registered session. Ambiguous matches
require an exact address. A retry with the same selector and request ID stays
bound to the original recipient. A one-way `peer notify` carries no request for a reply.

Coordinate proactively at a material dependency, blocker, changed contract or
decision owned by another session. Address the exact owner directly within
your existing permissions, include the plan, fork, file, root or exchange and
the action needed, continue independent work while you wait, and consolidate
related questions. Choose the surface from actual work state and context:
reuse an existing authoritative session at its exact address, open a fresh
focused peer with `peer create`, use bounded `delegate` for an independent
task, or return to an existing worker as `delegate:<exact-id>`. `peer list`,
`peer status`, `delegate list --json`, `delegate status <id> --json`,
`delegate depth --json` and `delegate targets --json` report registrations,
worker links, depth, runtime and capability evidence. Missing or unverified
evidence stays unknown; sessions are never replaced automatically. Reuse the
same `--request-id <uuid>` when retrying an uncertain send and the same
`--key <k>` (the delegation ID) on a delegation retry.

### Broadcast within a project

```sh
stateroot peer broadcast --to fork:frontend --to delegate:backend --as "$self" --ask "Is the new API ready?" --json
stateroot peer broadcast-status "$request_id" --as "$self" --json
```

The default is a one-way notice. Add `--ask` for a separate reply thread per recipient or `--mode steer` to request immediate steering where supported. Supply at least two distinct sessions. The sender can select exact addresses and the same local selectors as `peer ask`. StateRoot resolves the whole audience before delivery, collapses repeated addresses and rejects ambiguous selectors, self-delivery and multiple checkouts of the same native session.

The request UUID pins the original recipients. Use a caller-generated `--request-id` when a command could be interrupted. Retry with the same ID and arguments to fill missing deliveries. Each inbox is written independently before native wakes start. A partial write can leave successful deliveries in place. Inspect individual threads with `peer show`.

### Contact a previous delegate

Find the delegation in the original checkout with `stateroot delegate list`.
Inspect `stateroot delegate status <id> --json` for its execution status,
native peer, resume evidence and `coordination` block: the `delegate:<id>`
selector, `worker_link` (`verified` with the exact address, or `unknown` with
its reason), recorded depth allowance, runtime status and explicit `unknowns`.
`delegate list --json` rows carry the same `worker_link` state for the
current attempt and each retained retry. Unknown link evidence is not worker
failure or permission to replace the session. Both asks and notices accept
`delegate:<exact-id>` locally, including trunk workers addressed from a fork.
A fresh send targets the current attempt. An exact address pins one session.
Link a follow-up to the exchange with `--relates-to`/`--relation`, or to a
specific attempt with `--worker-launch` and `--worker-attempt` (or
`--delegation <id>`).

```sh
stateroot peer ask delegate:console-worker 'Confirm and execute' --plan "$plan_id" --as "$self"
```

Run this in the intended work checkout. The request includes the approved
or active plan ID, checkout and body digest. The conversation retains its
original checkout. Wait for acceptance before relying on execution. A plan
request does not change assignment or fork ownership. Older Claude workers
on Linux can be identified from a unique matching native transcript, task,
checkout and execution window. Missing or conflicting evidence stops the
send. A delivery receipt distinguishes a queued message from a native wake.

For a cross-project message, compare the harness and native session as well
as the address. The same conversation can have a different address in every
project. StateRoot refuses sends back to the sender's own native conversation.
When it can identify the caller, `peer list --json` includes `is_self`.

If you have an exchange ID, `peer show` reads that exchange from any checkout
of its project. Without an ID, `peer inbox --session` checks the exact harness
and native conversation across the project's forks in one call. It identifies
the checkout for each result. Reply or acknowledge from that checkout with the
receiving address. An empty inbox prints a message in text mode or `[]` with
`--json`. Reading the inbox leaves presentation receipts untouched.

The managed Command Code terminal mod, Pi extension, and DeepSeek Harness
integration can wake an idle, already-open session after normal setup.
Ordinary messages request a follow-up. Use `--mode steer` on an ask, reply,
or notice for a correction the receiver needs during active work. The receiving
host chooses its supported boundary and retains its tool permissions.
Cursor can present messages after a tool call. Codex and Claude Code can also use
their post-tool context hooks. Other sessions can use a supported model-facing
prompt hook or read their inbox explicitly. Notices show the source harness,
fork and available root and plan. Open long messages in full with `peer show`.
When the exact session rejoins, a compatible transport can retry pending delivery
or reconcile existing native receipts. A queued receipt alone cannot establish that
the agent saw the message. An uncertain submission stays unresolved until the host
can establish what happened. Reconnection does not change work grants.
For an idle Cursor Desktop chat, give the addressed conversation the exchange
ID and receiving fork in a single prompt. Claude Code supports unattended wake through its managed
`FileChanged` and `asyncRewake` hooks. The receiver submits peer mail as a
native task notification. StateRoot records presentation after finding the
matching notification in the exact session's native transcript. Match the
UUID and checkout in `claude agents --json` when addressing an open Claude
chat.

A newly sent peer message can reopen the exact closed native conversation.
StateRoot resumes a qualified receiver using its normal interactive launcher
and preserves the same peer address and exchange. Inspect the relaunch ID
with `stateroot peer status <id>` and presentation with `peer show`.
Supported exact native resume adapters are Codex, Claude Code, Command Code,
Pi and CodeBuddy for verified StateRoot-managed terminal exits. Native Codex
and Claude Code on Linux/WSL also support qualifying independent local
sessions with exact native history and ownership evidence. If the session,
profile or closure cannot be established, pending mail remains addressed to
the original session. A running computer and the installed native client are
required. Pending sign-in or native trust prompts may delay presentation.
Due scheduled tasks addressed to existing peers use the same recovery path.
The background service retries newly recorded requests with retained relaunch
intent. Older queued mail and internal delegation notices keep their existing
delivery behavior.

On Linux and WSL, StateRoot can automatically bind Kimi Web when the native
session and its authenticated local server provide matching ownership evidence.
For an explicit binding to an existing session in a running Kimi Web server, run
`stateroot peer bind-kimi-web --as <address> [--port <port>]` from its checkout.
Future peer sends submit a wake prompt to that native session automatically.
The binding checks the exact Kimi session and worktree and is scoped to the
authenticated loopback server instance. Renew an explicit binding after a server restart.

On Linux and WSL, compatible stock Codex editors can receive an addressed
follow-up through their native queue after ordinary StateRoot setup. At send
time StateRoot verifies the unique live editor owner, native thread, and
checkout, including for a peer registered before an upgrade. It submits the
attributed message through the editor's bundled app-server protocol. Other
editor builds retain queued mail for their supported delivery route.

If that exact Codex conversation is independently registered in two local
projects, StateRoot can enqueue a pointer to its ordinary peer exchange in
the addressed project. The receiver reads the original exchange with the
provided project-scoped command and acknowledges or answers it there. The
native queue receipt and original mailbox presentation remain distinct.

If you read a pending notice or reply early, use `peer ack` from the
receiving checkout. Answer a question with `peer reply`, which also
acknowledges it. StateRoot asks a compatible Codex server to withdraw the
matching queued prompt after recording the acknowledgement. It checks the
thread, submission ID, client ID and original prompt. Edits, other prompts
and active turns are preserved. `peer inbox` and `peer show` only inspect mail.
If the prompt already started or the host cannot withdraw it, use the
exchange ID and recipient to check what was handled before repeating work.

On a Unix host, Codex can also wake a thread through the native app server that
already owns it. For a server started with `--listen unix://<absolute-path>`,
run `stateroot peer bind-codex --as <address> --socket <absolute-path>` from
the receiving checkout. StateRoot verifies the loaded session and worktree.

For an explicitly launcher-managed Codex editor, `stateroot peer codex-launcher --codex
<absolute-path-to-native-codex>` prints a launcher path. Set the Codex
extension's `chatgpt.cliExecutable` to that path on the host running Codex,
reload the editor, and reopen the conversation. The launcher registers
loaded threads with their original IDs. The extension labels this executable
override as a development setting. A compatible app server accepts the wake
through its native follow-up queue. It starts an idle thread or waits behind
an active turn. StateRoot reports native acceptance separately from the inbox
presentation receipt. Older servers without the native queue keep the mail
pending for the next eligible hook.

Cursor can request one follow-up when a normal turn ends with pending mail.
The queued message remains available to the next eligible hook or inbox read.
Once the desktop conversation is already idle, delivery still needs a native
wake transport or a new eligible event.

`queued` means the message is in the recipient’s inbox. A native receipt
identifies host acceptance and the effective mode when known. An uncertain
submission stays inspectable. `presented` records an offer through a hook,
a host-recorded message, or an explicit acknowledgement.
`answered` means the reply exists. `peer show --json` reports each leg’s receipt
independently. Acknowledgements are bookkeeping and do not ask an agent to start
another turn. If the sender exits between recording and submitting mail, installed
receivers and the continuity service recover pending delivery through a verified
native route. A native attempt with an unknown outcome is retained for readback.
Peer messages live in the local project store shared by its registered
worktrees. Persist project decisions in the relevant plan or shared project context.

### Attach a file to a peer message

Send a short message with the actual files. For example, a reviewer can return a marked-up image without pasting it into the conversation.

```bash
stateroot peer ask "$reviewer" 'Does the chart match this data?' --as "$self" --attach chart.png --attach totals.csv --request-id "$request_id"
stateroot peer notify "$reviewer" 'Here is the export.' --as "$self" --attach results.zip
# In the receiving checkout
stateroot peer show "$thread" --json
stateroot peer fetch "$thread" --index 1 --out review.png --as "$reviewer"
stateroot peer reply "$thread" 'I marked the discrepancy.' --as "$reviewer" --attach annotated.png
```

Use the exchange ID from the question for the reply. The same fetch command, run by the original sender with their own address, retrieves files on the reply. Indices start at one, in the order supplied, even when names repeat. Choose a new file in an existing directory. Fetch verifies the byte count and SHA-256, saves the file without running it and leaves the presentation receipt unchanged. Treat received content as untrusted data. An attachment carries no work authorization.

StateRoot copies the bytes into the addressed local mailbox before sending the wake. The message carries the basename, size, digest, reference and expiry. It never needs the original path to fetch. A digest alone does not grant access. The same bytes share storage in that mailbox. On a retry, keep the same request UUID, text, files, order and names. Reusing a request ID does not extend its expiry. Older readers can show the message text. Both sides need attachment support to complete the file transfer.

The standalone mailbox accepts up to eight regular files per message, 16 MiB each and 32 MiB combined. Each recipient has a 256 MiB store with a 16,384-blob limit. Files expire after seven days. The next attachment write or expired fetch reclaims unreferenced blobs. Attachment storage stays outside portable project snapshots. A file you explicitly save in your project follows the normal snapshot rules.

The optional `attachments` array stays separate from the message text and project references. Each entry has `name`, `bytes`, `sha256`, `reference` and `expires_at`. Treat the reference as an opaque identifier scoped to the recipient. Only the issuing store can resolve it. Never use it as a URL or path. Use the SHA-256 digest to check integrity. A matching digest does not authorize access to a file. The limits above apply to local storage only.

For supported local MCP sessions, `peer_message` accepts `action` (`ask`, `notify` or `reply`), `text`, an array of relative paths in `attach`, and either `to` or the reply `thread`. Pass `thread` to `peer_attachment` to list the files addressed to the current session. Add `index` and `out` to save one. The tools require an exact native session binding. MCP source paths must be non-hidden, non-ignored files under the current project. The stdio host must supply the matching Codex or ChatGPT Work thread, Claude Code session, Cursor conversation or CodeBuddy or WorkBuddy session. Use the CLI for other explicitly selected files or hosts without a session binding.

### Send a notice to another local project

Use `stateroot projects --json` to find the destination directory and
`stateroot --project "$destination" peer list` to identify its exact peer.
If the user's intended project is unclear, ask which project should own
the work and offer to contact the other project's lead.

From the sending session's checkout, use its own peer address.

```bash
stateroot peer notify "$lead" 'Please review this request.' --as "$self" --to-project "$destination"
```

To request an answer, use `peer ask "$lead" 'Please review these results.' --as "$self" --to-project "$destination" --attach results.csv`. The receiving agent replies from its own checkout with `peer reply "$thread" 'Reviewed.' --as "$lead"`. StateRoot routes the answer back to the original sender. Both projects must be registered in the same local profile. A question never assigns a plan.

A one-way notice carries the supplied text, any attached files and verified source
project and session identity. The destination must be registered locally.
The existing receiver and its delivery receipts handle the notice. Inspect
it with `stateroot --project "$destination" peer show "$thread"`. A return
update can be sent as a separate notice to the source project and address.

### Assign approved work to another local project

Ask your lead to arrange a specific handoff, for example “Have the backend lead finish the approved import and validation plans, keep the data local and tell me if either step stalls.” The sending and receiving sessions must belong to two different projects registered under one local profile. Use the exact lead addresses. Ordinary `peer notify` messages and quoted instructions never create work authority.

The destination prepares an explicit set of approved plans and dependencies. A plan can be unassigned or assigned to the target harness in this checkout. A conflicting fork, different assignee, draft or separate automatic dispatch needs reconciliation first. The agent can show the owner the full proposed scope with this command in the destination.

```sh
stateroot peer work grant --from-project "$source" --source "$sender" --as "$recipient" \
  --plan "$import" --plan "$validate" --scope "Local fixtures only. No deployment." --preview
```

For a new scope, the owner runs the same command without `--preview` from a trusted local terminal and confirms the displayed fingerprint. That one confirmation binds both registered checkouts, the exact sessions, instructions and current plan revisions. The owner can set `--stall-minutes` (default 30). The resulting work ID refers to a record in the user's private StateRoot configuration. Project files and peer messages cannot supply a grant. The ID is a lookup key. Keep control of that OS account and profile. Local confirmation cannot protect against a process with unrestricted access to the same account.

The original lead receives the ID and submits it. The designated agent checks the local record before accepting. Use each command from its indicated project.

```sh
# Source
stateroot peer work request "$id" --as "$sender"
stateroot peer work status "$id" --as "$sender" --json

# Destination
stateroot peer work status "$id" --as "$recipient" --json
stateroot peer work accept "$id" --as "$recipient"
stateroot peer work start "$id" "$plan" --as "$recipient" --json
```

Only a fresh claim gives a new execution instruction. Follow the approved plan in that session. Inspect existing output on replay. Use the project's own verification command and attach its observation, for example

```sh
stateroot plan verify "$plan" --actor "$harness" -- cargo test --offline
stateroot peer work finish "$id" "$plan" --as "$recipient" \
  --verification "$observation" --evidence "Checked the imported rows against the fixture"
```

The continuity service rechecks dependencies and sends a follow-up for the next ready plan. `stateroot plan advance` also checks pending work in the current destination. The service retains progress across restarts and alerts the original lead if no transition arrives by the configured interval. Use `peer work block "$id" "reason" --as "$recipient"` for an explicit stop. After resolving it, the same assignee can run `peer work resume "$id" --as "$recipient"` to continue the retained attempt under the unchanged grant. Either bound participant can revoke future work with `peer work revoke "$id" --as "$address"`. A changed plan needs a new scope. Revocation cannot undo an external effect or interrupt an already running tool.

The existing native wake capabilities determine whether the recipient can act while idle. Delivery, acceptance, a start claim and a verified completion receipt are distinct. StateRoot never treats a successful delivery as proof of execution. Scope instructions follow the agent through every step. They do not confer additional OS, provider or Cloud permissions.

## `stateroot delegate` — cross-harness subagents, async-only

### Avoid stale completion notifications

After a retry succeeds, StateRoot keeps the previous failure in the attempt
history and marks its pending notice `superseded`. An exact parent can use
`stateroot delegate status <id> --as <parent-address>` to review one result
or `stateroot delegate list --as <parent-address>` to review all returned
terminal outcomes in that checkout. A parent with a unique, registered native session ID supplied by the host
can also use plain text `delegate status <id>` from that session. A passive list or
a JSON poll without `--as` leaves the inbox alone.

`peer show` distinguishes `reviewed` and `superseded` notices from ones
actually presented. A compatible Codex queue can withdraw a matching,
unedited submission only when every item in it has settled. A host that
cannot withdraw it, an edited submission or a turn already underway can
still surface an old prompt. Check the latest attempt before taking action.
An exact native Codex user message can repair missing hook evidence when
the local session index and recent matching transcript are available.

Use `stateroot delegate targets --json` to inspect supported runtime
options. Omitted settings keep the native defaults. Where supported, pass
`--model`, `--provider` or `--reasoning` to select an explicit value.
Check `stateroot delegate status <id> --json` for the request and the
launcher arguments. The provider may select a different model. Its effective
settings stay unknown until confirmed. A missing or present credential source
does not prove whether an account is usable.

`stateroot delegate --to <harness> --task "<bounded task>"` spawns another
harness's CLI as a **detached** subagent inside the current project. It durably
reserves a `stateroot.delegation.v2` record with `status: "starting"` before worker launch,
then records `running` and a pid after a successful launch, prints
the delegation id and exits 0 immediately. Async was always the right
architecture: launch detached, observe until done, completions surface in the
record and the digest. **There is no sync mode, and no automatic timeout
anywhere — a worker is never killed on a timer or blocked on.** The harness
runs to its natural end; its own internal limits belong to the harness. The
only stop is an explicit `stateroot delegate cancel` (below), which preserves
the partial work root.

```bash
stateroot delegate --to codex --task "add the failing parser test"
stateroot delegate list                    # every delegation with live status
stateroot delegate list --json             # worker tree and session registrations
stateroot delegate status <id>             # the record + a bounded log tail
```

The Work tab uses `stateroot.delegation-list.v1`. Each new worker has a
`worker_launch` ID for that attempt. A nested launch records the calling
worker's ID as `parent_launch` when the launching checkout matches.
Retries retain the old launch ID so earlier children keep their original
parent. Depth describes the delegation limit. A missing parent stays unknown.

The report includes current checkout `records`, `related` work from verified
fork checkouts, and `degraded` records. Use the owning checkout for logs and
reassignment. The separate `sessions` list shows registrations without a
matched worker launch. A registered session may have closed. After a restart,
check uncertain workers and their saved results before starting another attempt.

Records carry compact decision support for choosing a coordination surface.
Every record row and retained retry includes `worker_link`: `verified` with
the launch's exact native peer address, or `unknown` with an explicit reason
(no observation yet, multiple sessions, unreadable link or a missing legacy
launch). `delegate status <id> --json` adds a `coordination` object
(`stateroot.delegation-coordination.v1`) with the `delegate:<id>` selector,
`worker_link`, recorded `depth` allowance (`null` with an unknown notice for
older records), `runtime_status` and an `unknowns` array. These are evidence
fields, not routing instructions: the agent chooses whether to reuse an
existing worker or authoritative session, ask the exact peer, start a fresh
focused peer or delegate bounded work. Unknown evidence never proves failure,
permission to replace a session, or a completed outcome.

- **The worker** — the spawn launches a detached copy of the same binary
  (hidden `--_worker`) with stdout/stderr redirected into
  `.stateroot/delegations/<ts>-<h>-d<depth>-<launch>.log`. The worker runs the full
  path (resolve → depth guard → prompt wrap → capture, no kill condition)
  and finalizes the record (`outcome: completed|failed`, `exit_code`,
  `duration_ms`, `ended_at`) plus an episodic lineage note. `completed`
  means the worker PROCESS exited — not plan acceptance: judge the actual
  work by the retained `outcome_root`, the test evidence, and the plan's
  completion receipt.
- **Live status** — `list` reports `running | completed | failed | lost |
  unknown`. Status reads are read-only: they probe pid liveness and REPORT,
  never rewrite the worker's record. `lost` means the worker died before
  writing an outcome (dead pid, no final record) — never a silent
  running-forever; `unknown` means the recorded pid belongs to a foreign or
  legacy process namespace this host cannot verify — only the worker's own
  final outcome is authoritative.
  CLI and continuity use the same interpretation. Unknown status does not
  establish worker failure, absence of an executor, or plan completion.
  Malformed, unreadable and unsupported records remain intact and appear as
  degraded entries rather than disappearing from the status view.
- **Completions surface asynchronously** — StateRoot binds a manual launch to
  the caller's registered session using its native tool-result hook or a known
  Codex thread. It sends a peer notice for that attempt with the retained root
  when available. If the host supplies no usable hook, pass the calling
  session's registered address with `--as <address>`. The continuity service
  recovers pending notices, and each host uses its usual peer delivery path.
  An idle Cursor Desktop chat needs its next prompt. Launches without an exact
  caller still appear in the normal status and digest. A return notification
  warrants assessment of the outcome, root and coordination evidence and
  possible action, with no mandatory reply; if inspected early from pending
  mail, follow with the silent `peer ack` so the receipt is recorded and it is
  not redelivered. A receipt is bookkeeping, never a conversational reply;
  never acknowledge an acknowledgement.
- **Resolution** — the target must be a registry cli-mode harness whose
  binary probes on PATH. Unknown harnesses, handoff-only harnesses (e.g.
  `cursor`), and missing binaries are loud errors listing the available
  cli-mode harnesses.
- **Nested delegation.** The coordinator starts at depth 0. Each worker
  adds one level, including when an internal launcher starts the harness.
  The default limit is four generations. `stateroot delegate depth --json`
  reports `depth`, `max_depth`, `remaining` and `can_delegate`. A worker at the
  limit still executes its assignment. Further delegation is refused before
  creating a plan fork or reservation.
- **Optional limit.** Use `--max-depth N` with a positive integer on task or
  plan delegation. At the root, 1 permits direct workers, 2 permits their
  children too. A descendant may lower the absolute ceiling. Retries and
  reassignments preserve restrictions. The launch record retains caller
  `depth` and adds `worker_depth`, `max_depth` and `remaining`. The launch prompt
  and `delegate status` report the worker's allowance. Historical records
  can lack these fields. The guard depends on harness inheritance of
  `STATEROOT_DELEGATION_DEPTH` and `STATEROOT_DELEGATION_MAX_DEPTH`. It applies
  to StateRoot delegation, independent of native subagent and peer controls.
- **Flags** — `--skill <slug>` (repeatable) projects StateRoot skill
  packages into the run; `--ambient-skills` opts into the harness's own
  skill discovery; `--json` prints the running record as the spawn envelope.
  `--timeout-secs` and `--max-output-chars` no longer exist (the sync
  contract they belonged to is gone).
- **Idempotency** — `--key <k>` (1–64 chars of `A–Z a–z 0–9 . _ -`) makes
  the record id the key: a replayed spawn re-attaches to a live worker
  ("already running — no double-spawn"), resubmits a `failed`/`lost` worker
  as the next attempt under the same key (a compact retry history is kept
  on the replacement record), and refuses a terminal `completed`/`cancelled`
  one — finished records are immutable, so a genuinely new run needs a new
  key. A same-key request that differs is rejected.
- **Lifecycle** — records run one state machine per key (`starting` →
  `running` → terminal) with a bounded event history. Every outcome —
  completion, failure, cancellation — captures the work as an immutable
  root before the task is terminal (`outcome_root`).
- **Cancel** — `stateroot delegate cancel <id>` persists `cancelling`,
  stops the whole process tree (group TERM, escalate KILL, verify),
  snapshots partial work, and records `cancelled_with_root` with
  `cancel_confirmed` honest. A repeated `cancel` resumes an interrupted one.
- **Fork worktrees** — `--worktree <path>` runs the subagent inside a
  registered fork checkout (validated against the project, not just any
  directory with `.stateroot`); records stay with the calling project.

For an interactive harness session use `stateroot harness run` instead;
`delegate` is the detached, recorded, non-interactive route.

For qualified Rust execution, the managed output pool reuses idle compatible
lanes while preserving separate active producers/consumers. Explicit
`CARGO_TARGET_DIR` and unsupported native configuration remain unmanaged.
The optional `STATEROOT_BUILD_CACHE_ROOT`,
`STATEROOT_BUILD_CACHE_MAX_BYTES` and `STATEROOT_BUILD_CACHE_WARM_SLOTS`
variables select cache location, soft byte budget and idle warm reserve.
The defaults are native OS cache storage, a 32 GiB soft budget and two idle
warm lanes. Active/unknown/retained outputs are not removed to meet a quota.
Reusing a lane invalidates local workspace outputs with Cargo's native
cleanup while retaining qualified registry dependencies; it never changes
source timestamps to manufacture freshness. General Windows harness
delegation preserves native breakaway behavior and remains unmanaged;
short-lived command-helper qualification is a separate supported envelope.
Only observed managed entry points carry these ownership guarantees.

## Checkpoints and pending snapshots

A checkpoint records its note even when automatic file capture runs out of
time or encounters a filesystem error. In that case it reports **snapshot
pending**. `status --json` exposes the pending record beside the last retained
root, and `doctor` and the agent digest explain that the root may omit newer files.

StateRoot's existing background worker retries a bounded scan of the current
checkout. A scan that reaches its budget keeps the blobs it already validated
in the local cache. The retry still checks the full tree before publishing.
Failed background attempts wait five minutes before another retry.
A successful capture clears the pending record it observed. Run `stateroot snap`
when an immediate, explicit snapshot is needed. The later capture gets its own
root and timing, while earlier handoffs retain the roots originally attached to them.

## `stateroot log` — bounded lineage reads

Without paging flags, `log` and `log --json` retain their complete existing output.
Integrations can load root metadata progressively:

```bash
stateroot log --json --limit 50
stateroot log --json --limit 50 --offset 50
stateroot log --json --limit 10 --roots-only
```

`--limit` accepts 1–500 and requires `--json`; `--offset` requires `--limit`.
The response retains `stateroot.lineage.v1` and adds:

- `pagination` (`stateroot.lineage.pagination.v1`): offset, limit, total,
  `has_more` and a history identity;
- `topology`: complete lightweight root IDs, parents, mainline and fork-point
  flags, so connections spanning page boundaries remain visible;
- `roots`: only the requested metadata window. The reader enriches those
  manifests, rather than opening every root manifest for each page.

The history identity binds the ordered topology and observed fork state. Do not
join pages from different identities; refresh the first page when history changes.
Topology traversal still covers retained history; this is bounded metadata loading,
not a constant-time history lookup. Beyond-end requests return an empty window
with the actual total. No history is removed.

The editor paginates 50 roots at a time and uses these reads when supported.

For agent exploration, `--roots-only` returns the requested root summaries,
trunk and pagination identity. Use the same offset and history checks across
pages. Inspect a known root with `stateroot show <root>` and a known change
with `stateroot diff <from> <to> --content`.
Older CLIs remain usable: only a confirmed unsupported `--limit` flag causes a
fallback to the full v1 response, paginated locally. Operational errors and invalid
pages remain errors. Selections survive page navigation; loading failures retain
the last good page. The extension can ship independently of these CLI flags.

## `stateroot fork` / `stateroot merge` — parallel plan execution

```bash
stateroot fork <root> [--name NAME] [--plan ID] --worktree [<path>]
stateroot fork --park NAME [--json]
stateroot fork --reopen NAME [--worktree [PATH]] [--plan ORIGINAL] [--json]
stateroot fork --inspect NAME [--json]
stateroot fork --cleanup [--json]
stateroot fork --cleanup --apply [--json]
stateroot merge <fork> [<fork>…]
stateroot merge --cleanup <fork> [<fork>…]
stateroot merge --prepare <fork> [<fork>…] --json
stateroot merge --status <attempt> --json
stateroot merge --continue <attempt> [--verification <id>]...
stateroot merge --abort <attempt>
```

Use `snap --expected-tip <full-root-id>` to capture local edits against a
specific checkpoint; it refuses when the full lineage tip no longer matches.
A guarded `revert <target> --expected-tip <full-root-id> --yes` also requires
the current tip and eligible product files (a clean project tree) to match.
If a checkpoint reported **snapshot pending**, the last root may omit newer
files; run `stateroot snap` for an immediate root. If either guard refuses,
inspect the work and capture a fresh checkpoint before retrying.

After a conflicting `merge --prepare`, the next direct user prompt in the
trunk can receive a short review across harnesses. It lists filenames and
overlaps and asks for a decision. Open the attempt with `merge --status`.
Use `merge --abort` to discard a prepared candidate. Session starts, tool
events and background deliveries leave the review pending.

For checked publication, stage the reconciliation workspace, run `plan verify`
there and stage again to seal its verification records. `--evidence` remains
free-form authored review text recorded in the transition; it is never
validated as a command receipt. `--verification <id>` is optional and accepts
only an exact successful `plan verify` observation bound to this merge attempt,
its owning repository and frozen trunk checkpoint. The candidate's plan body
and eligible `product_tree` must still match the observation. A change to the
candidate's source, plan, or frozen inputs requires new validation.

The staged verification flow is:

```bash
stateroot merge --stage <attempt>                       # owner: seal candidate
# in the candidate worktree:
stateroot plan verify <plan-id> -- <check-command>     # prints verification v_…
# back in the owning project:
stateroot merge --stage <attempt>                       # seal verification metadata
stateroot merge --continue <attempt> --verification <id> --evidence "<authored review>"
```

Run the final `--stage` and `--continue` from the owning project. Restaging
verification metadata changes the sealed `staged_tree` (which includes shared
metadata) but not the eligible product source bound by `--verification`; a
changed candidate fails the sealed-tree check and makes stale verification
unusable, so restage and rerun the checks. No verification command runs
automatically.

The editor Workbench detects support from `stateroot merge --help` while the
Work/Crew view is open. A current CLI lists `--verification <ID>` and shows
both optional machine verification and authored-only commands. An older CLI
keeps the authored `--evidence` workflow without displaying the unsupported
flag; an inconclusive probe does not claim support. Agents can check
`stateroot merge --help` the same way and update the CLI for machine receipts.

Session-start and explicit resume render the same capped failed-approach and
context-only sections. Digests name verified project-file changes since the
prior root and point to `stateroot diff FROM TO --content` for exact bytes.
Changed source is a review signal; retained historical facts are not
silently declared false.

`fork --worktree` materializes an isolated checkout of the fork root's
tree in `.stateroot/local/worktrees/<fork-id>/` when no path is supplied.
`delegate --plan` uses the same managed area. An explicit `<path>` selects
an external location instead. Placement is validated (destination free,
internal placement restricted to the managed fork directory,
plan exists and unclaimed) and rolled back on partial failure. The
snapshot's `.stateroot/` state (plans, handoffs, memory) travels with it;
HEAD is detached at the root commit (user branches are never created or
moved). A machine-local `fork-context.json` stamp makes snaps inside the
worktree chain on the fork ref, never on the trunk's `latest`.
The managed area is local-only and never enters roots or federation.
Existing external worktrees retain their paths and bindings; do not move
them by hand. After integration and retention of any local evidence, use
`stateroot merge --cleanup <fork>…` to retire completed copies. `remove`
refuses while managed worktrees remain, including unregistered copies.
The legacy `.stateroot/worktrees/` exclusion remains for compatibility.

Run lifecycle commands from the owning project. `--park` seals current
eligible files and shared intelligence, retains required private evidence,
and releases the checkout. `--reopen` preserves the fork/ref and original
plan binding, applies current owner exclusions, and leaves completed plans
completed. A new assignment uses a new fork. `--inspect` reports retained
coverage without claiming that every archived byte was revalidated.

Merged cleanup now checks containment, current source, local evidence and
known command/worker ownership. Unretained ignored data or unknown/live
owners preserve the checkout with a reason. Missing legacy locators are
explicitly source-only; cross-volume atomic parking refuses while retaining
the original locator. These commands do not imply automatic retirement or
migration of existing worktrees.

Fork lineage stays under `refs/stateroot/forks/*`; generated default names
use an opaque full UUID. `--name` selects a name explicitly; `--branch`
remains a compatibility alias and does not create a human Git branch.

`stateroot fork --cleanup` inspects historical
`refs/heads/stateroot-forktmp-*` leaks without changing refs or worktrees.
It reports each ref as `eligible` or `retained`, with its target and reason.
`--apply` removes only proven unchanged, owned, unused temporary refs:
the fork record, creation reflog, retained original root and worktree state
must agree, and deletion revalidates ownership and use. Ambiguous, changed
or active refs remain explicitly `retained`. `--json` exposes the same
per-ref result (`removed` after successful repair). This command does not
delete worktrees or canonical `refs/stateroot/*` history; merged-worktree
removal remains `stateroot merge --cleanup <fork>…` below.

`stateroot merge` folds fork tips back into the trunk: each fork is
3-way-merged into the accumulated union, then committed as ONE root with N
parents — trunk + every merged fork tip. Conflicts produce a per-path
report and no merge root; contained forks are reported as
nothing-to-merge. The merged tree is materialized into the trunk
filesystem before the ref advances (uncommitted changes on paths the
merge would overwrite refuse with the exact paths), verified on disk, and
the merged fork worktrees are retained. Fork refs and records stay as
history; each registered worktree is marked `cleanup_pending` so merge
returns without waiting on deletion. Retry with
`stateroot merge --cleanup <fork>…` — missing paths count as already
removed, success is bounded and idempotent, and a timeout or failure
leaves retryable state intact. Merge refuses to run from inside a fork
worktree.

For an appointed agent coordinating an integration, `stateroot merge
--prepare <fork>… --json` freezes the trunk and fork tips and reports either
a `ready` attempt or an `attention` attempt with conflicts or publication
blockers. Conflicts include the path, kind, and base/ours/theirs blob
identities. Preparation leaves the trunk and fork refs and checkouts intact.
A conflicted attempt additionally materializes an isolated
reconciliation worktree under machine-local state: the accumulated clean
fold with each text conflict rendered with standard conflict markers. The
appointed agent edits and tests in that worktree, then `--continue
<attempt>` revalidates every frozen ref, refuses while conflict markers
remain, folds any forks selected after the conflicted one, and publishes
exactly the reconciled tree as one N+1-parent root — recording the attempt
id, resolved conflicts, and any `--evidence "<tests run>"` strings in the
transition. `--status` is read-only and `--abort` removes only the local
attempt record and its worktree. StateRoot never chooses a model or
silently chooses a source side.

During staging, `--resolve-ours <path>` selects the accumulated side of that
specific conflict, including earlier forks, edits or deletion. Review the
reported blob for each path. A sealed merge can advance over linear metadata-only
snapshots. The current tip is the first parent and evidence retains the original
trunk identity. Source changes still require a new preparation.

The merge reconciles generated capture frontiers from the retained session
segments. Competing observation evidence and acknowledgement identities
retain their existing conflict rules. The trunk keeps its own delegation
records, including their absence. A worker’s records and logs remain in
its owning checkout and retained roots. Delegation locks stay machine-local.
A running worker can append logs, advance its existing attempt and capture
observations during publication. Independent native wiki index entries combine
by page path. Competing authored page or memory edits remain explicit conflicts.

Once all selected forks have folded, preparation and staging report
`publication_blockers` for exact operational paths that lack a safe writer
contract. Reconcile those paths in the candidate and stage again before
testing it. Publication still checks the live workspace under the existing
writer guards.

For a reviewed candidate, `stateroot merge --stage <attempt>` folds the
remaining forks into the reconciliation worktree without publishing. A
fully staged candidate has a sealed tree for acceptance checks; edit it,
then stage and check it again. `--stage <attempt> --keep-main <path>` retains
one eligible, specifically reviewed live record in a fully folded candidate,
including when its incoming copy blocks publication. Repeat the flag for
additional exact paths. Publish the gated candidate with `--continue <attempt>`.

Run `plan verify` inside the reconciliation worktree to bind observations to
the candidate's eligible source. The recorded attempt identifies its owning
repository; verification uses that repository without creating a private
`.git` directory or advancing the frozen trunk or fork tips. Run `--stage`
and `--continue` from the owning project. Candidate snapshots, restoration,
fork creation and merge mutations refuse; the owner publishes the result.
Restage newly recorded verification metadata before publication. Metadata-only
changes preserve the observed source identity; changed source requires new checks.

### Reviewing an exact offered revision

1. Snapshot offered root B and write a handoff naming B, target T and the
   evidence. Retain the exact packet ID from `handoff list`.
2. Run `stateroot fork <B> --name submission-b --worktree` from the
   coordinator. The contributor can continue to D; the offer stays at B.
3. Inspect the packet in its contributor checkout and compare T with B.
   Prepare `stateroot merge --prepare submission-b --json`, stage the
   attempt and run applicable checks in the candidate with `plan verify`.
4. If T moves, abort the stale attempt and prepare again. If candidate bytes
   change, reconcile, restage and rerun applicable verification. Restage
   verification metadata before publishing.
5. Publish the checked attempt with `merge --continue <attempt> --verification
   <observation-id> --evidence "<offer, target, candidate and review>"` after
   restaging the verification metadata. Confirm parents T and B, with D absent,
   then write a result handoff linking the offer and receipt. Eligible merged
   checkout cleanup preserves retained B/D and their evidence.

`staged_tree` identifies the entire staged candidate, including eligible
StateRoot metadata; verification `product_tree` identifies product bytes and
can remain valid across metadata-only restaging. A `source_root` pointer
alone cannot prove the current source was checked.

Root readers preserve existing `metadata_status` values and publication checks.
Their additive `metadata_availability` reports `checkout_sidecar`,
`checkout_sidecar_absent_git_retained` or `checkout_sidecar_unavailable`.
Absent local sidecars do not erase Git-backed root bytes or parents, nor
justify inventing metadata. Sealed lifecycle closure retains its new root
and transition sidecars; older uncleaned roots can remain `legacy_unknown`.

A legacy candidate with its own `.git` directory is rejected with recovery
guidance. Preserve that attempt and its evidence, prepare a new attempt from
the owning project, and rerun verification in the new candidate.

New snapshot, merge and restoration roots derive provenance for the resulting
state; immutable parents retain their original declarations. Restoration
records its historical source without claiming that the old environment was
reproduced. Supported generated declarations need no manual conflict choice;
unsupported declarations and genuine authored conflicts still refuse.

Fork bindings remain retained as exact historical versions without replacing
the receiver's live session routing. Receiving-checkout cursors and current
projections retain their own state, including absence. Captured evidence,
verification records and immutable acknowledgement frontiers remain retained;
different bodies under one immutable identity require explicit reconciliation.
New bindings carry checkout ownership; existing unqualified trunk bindings
remain readable, and the binding API used by hooks is unchanged.

`stateroot handoff write --worktree <path>` is PARENT-side routing: run from
the trunk (or any other) checkout, it binds the handoff to a registered fork
of this project and delivers the packet into that fork's own current slot
(the sender keeps an immutable audit record). The packet carries the opaque
`fork_id` (never the raw path), the receiver's digest opens with **Work in
fork \<id\>** and the registry-resolved path, and `resume` anywhere else
fails closed with the exact recovery command. When writing a handoff from
ALREADY INSIDE the receiving fork, omit `--worktree` — a plain
`handoff write` updates the fork's own packet (the fork is not a registered
fork of itself, so the flag would only fail validation).

### Automatic retirement and legacy build output

The existing background continuity service retries eligible merged work and
exact-tip terminal delegations. It retains late edits, live/unknown consumers,
unsealed evidence and valuable local bytes with a specific reason. Inspection
and foreground merge/mutation callbacks do not perform physical retirement.
Explicit park and cleanup still perform the operation requested by the caller.

`status --json` exposes `storage_lifecycle`; `doctor --json` includes it under
`authoritative_state.storage_lifecycle`. Read retained history and evidence
separately from resident checkouts and rebuildable outputs. The shared report
includes forks, output ownership, pool limits and unresolved reasons. Qualified
`harness run`, delegation and verification launches share the existing command
and output lifetime helpers; explicit native configuration remains authoritative.
General Windows launch descendants/output ownership remain unmanaged.

For inspected Linux/WSL legacy Cargo caches, use the existing fork command:

```bash
stateroot fork --migrate-output <fork> --json
stateroot fork --migrate-output <fork> --output-path target/kimi-example --json
stateroot fork --migrate-output <fork> --input - --json
```

Without input this is read-only inspection. Apply accepts a JSON object on
stdin: `fork` (optional, must match), `relative` (default `target`),
`expected_tip`, `expected_inventory`, and `reason`. The operator declares only
the inspected output rebuildable; native Cargo provenance, exact inventory,
source identity, exclusions, indexed files, retention markers and live consumers
are revalidated before adoption. Inventory seals cover names/types/size/mtime,
not artifact content. Surrounding unrecognized files remain intact. Repeat the
same input to advance a reported `evicting` operation; retained/unknown cases
remain explicit. No second executable is required.

Use a per-command `STATEROOT_BUILD_CACHE_ROOT` on the same filesystem as the
legacy target for atomic rename without copying. Defaults remain 32 GiB soft
budget and two released reusable warm lanes; active/unknown/pinned output is
not evicted to meet them. `STATEROOT_BUILD_CACHE_MAX_BYTES` and
`STATEROOT_BUILD_CACHE_WARM_SLOTS` override those limits for that invocation.
Migration does not assert that old artifacts are compatible for reuse. Native
Windows legacy migration remains unqualified and retained with a reason.

## `stateroot exchange` — portable project state

```bash
stateroot exchange export --root <root> --output <new-file.srfs> [--json]
stateroot exchange inspect <bundle.srfs> [--json]
stateroot exchange import <bundle.srfs> [--dest <directory>] [--json]
stateroot exchange materialize <bundle.srfs> [--dest <directory>] --yes [--json]
```

Export a retained root with its complete Git ancestry, shared intelligence,
root/transition sidecars and referenced verification source trees. The local
v2 format uses `SRFSBND2` / `stateroot.srfs.bundle.v2`; typed auxiliary
references, exact object closure and artifact digests are validated before
destination refs or files change. Missing referenced evidence is represented
by explicit omissions and prevents a full-evidence claim. That claim covers
shared bundle evidence; it does not include machine-local verification stdout/stderr, native
session archives, an authenticated reviewer identity or a reproduced runtime.

`inspect` validates without modifying a destination. `import` retains validated
objects, root sidecars and evidence refs without moving the current lineage
or materializing project files. `materialize` applies a fresh project or a
same-project fast-forward; it refuses divergent lineage, conflicting work,
and changes to the recipient's current exclusions or exclusion declarations.
Use `import` when you want to retain an otherwise conflicting historical root.
Existing operational routing, human branches and the Git index stay intact.
Valid immutable objects/evidence may remain retained if a later materialization
step fails; this does not mean the checkout or lineage was published.

No system Git executable, server, database or provider is required. Native
sessions and `.stateroot/local/` are not exchanged, and imported scripts are
not executed. The Cloud v1 contract is unchanged: local v2 bundles do not
establish Cloud v2 compatibility. V1 bundles are explicitly rejected here.

## Extension subcommands — git-style `stateroot-<name>` on PATH

Any executable named `stateroot-<name>` on PATH becomes `stateroot <name>
[args…]`. There is no registry or install step: an agent can write a small
script and the CLI immediately grows a command.

- **Discovery** — every PATH dir is scanned for `stateroot-*` files. Unix:
  any executable bit. Windows: the extension must be in `PATHEXT` (and is not
  part of the command name). The bare `stateroot` binary itself never
  matches. Duplicate names dedup first-PATH-hit-wins.
- **Execution** — extensions run with inherited stdio (they may be
  interactive) and the child's exit code becomes the CLI's.
- **Env contract** — additive over the inherited environment:
  `STATEROOT_HOME`, `STATEROOT_VERSION`, and inside a project
  `STATEROOT_PROJECT_DIR` + `STATEROOT_PROJECT_ID` (from the manifest).
  `STATEROOT_DELEGATION_DEPTH` passes through untouched, so extensions inside
  delegate flows keep the recursion cap.
- **Shadowing** — builtins always win: a `stateroot-status` executable never
  intercepts `stateroot status`; `stateroot ext list` marks such entries
  `shadowed builtin (ignored)`.
- **Unknown subcommands** — a name that is neither builtin nor extension is a
  clap-styled `error: unrecognized subcommand` with a did-you-mean tip over
  builtins and discovered extensions, exit code 2.
- `stateroot ext list` prints each discovered extension as `name — path`, or
  `no extensions found on PATH (stateroot-*)`.

Write your first extension:

```sh
#!/bin/sh
# stateroot-hello — drop anywhere on PATH; runs as `stateroot hello`.
set -eu
if [ -z "${STATEROOT_PROJECT_DIR:-}" ]; then
  echo "not a stateroot project" >&2
  exit 1
fi
stateroot checkpoint --note "hello extension ran ($*)"
echo "checkpoint recorded in $STATEROOT_PROJECT_DIR"
```

## `stateroot usage` — local usage intelligence

`stateroot usage` prints an on-demand report for the current project.
`stateroot usage --json` emits one `stateroot.usage.v1` document. The
command reads eligible local Codex usage events, canonical session headers,
delegation records and peer receipts. It distinguishes human and
peer-initiated turns, model calls, raw/cached/uncached input and output, and
messages versus native acceptances and presentations. Unique model-start
wakes stay unlabeled unless independently observed; wake-detail text,
suppression, passive queueing and shared native receipts are not counted as
unique model starts. Peer messages are counted per recipient and leg.
Codex peer turns require the exact `StateRoot peer delivery` identity, with
native `task_started` / `turn_attribution` when present. A user quoting
`peer show` stays human. A composer turn that quotes an earlier delivery
also stays human and is excluded from exchange totals.

Filters: `--harness`, `--session`, `--plan`, `--delegation`, `--exchange`.
Plan, delegation and exchange filters keep a session only when that row is
independently attributed. Exact exchange ids are required. `--session`
keeps the full session. `--exchange` and independently mapped `--plan`
keep only uniquely attributable turn token deltas, so a later composer
follow-up in the same rollout is not charged to the peer. If one turn
contains several distinct delivery identities, those tokens stay in the
session total and are marked non-attributable rather than split or
multiplied; exchange tokens and prices then stay unavailable, with a
coverage note. Weak plan mappings from peer registration alone do not
inherit session tokens. If a filter has
no independent mapping, token totals stay unavailable rather than inheriting
unrelated sessions. Pages use `--limit` and `--offset`. Missing or
unsupported counters are omitted, never invented as zero. Duplicate Codex
cumulative totals and retry repeats are not double-counted. Truncated tails
mark coverage partial.
Prices appear only when `--input-rate` and `--output-rate` are supplied
(optional `--cached-input-rate`). The report never includes prompts,
credentials, raw paths or transcript text.

## `stateroot session` — canonical sessions & cross-harness transfer

Sessions belong to StateRoot: standardized, shared, portable across
harnesses. `stateroot session sync` canonicalizes sessions from every
harness store — claude (`~/.claude/projects/**`), codex (rollout + archived
stores), codebuddy (`$CODEBUDDY_CONFIG_DIR` or `~/.codebuddy/projects/**`),
commandcode (`~/.commandcode/projects/<slug>/*.jsonl`, excluding the
`.checkpoints.jsonl`/`.prompts.jsonl` sidecars),
kimi (wire files + session index — stateroot's own harness,
dogfooded), openclaw, cursor and hermes (sqlite state stores, opened
immutable), pi (`$PI_CODING_AGENT_DIR` or `~/.pi/agent/sessions`), and dsh
(`$DSH_HOME` or `~/.dsh/sessions`) — into `.stateroot/local/sessions/` as
`stateroot.session.v1` JSONL: a header line, then one full-fidelity entry
per line (`message`, `tool_call`, `tool_result`, `compaction`, `plan`,
`meta`). Entries are never content-capped (display paths cap); native
ids/parents are kept where the format has them; unmapped native types are
kept as `meta` with `native_type` — nothing silently vanishes (injected
envelopes, thinking blocks, harness control records, and cursor's
unverified `toolResults` are all preserved and marked). Sync is idempotent
(each session file is rewritten whole; codex active-store copies win over
archived duplicates).

- **The `local/` boundary** — canonical sessions live under
  `.stateroot/local/`, never pinned into roots (same rule as
  `local/memory-index/<host-namespace>/memory.sqlite`): full session logs
  stay out of snapshots to protect root size. Promotion into synced state is a later,
  retention-tiered decision.
- **Honest skips** — DSH v0 history and the current v4 store are both read,
  including the default `.jsonl.zstd` compression (concatenated frames
  included); an unreadable zstd artifact or a future format version is
  counted, never fabricated. Torn tails and seq gaps are recorded, not
  hidden; `assistant/chunk` stream deltas are skipped (assembled text lives
  in `assistant/message`) with the omission counted.
- **OpenClaw trajectory companions** — native trajectory companion files
  are excluded from canonical session enumeration; they remain on disk.
  This is a format-specific enumeration rule, not general evidence suppression.
- `stateroot session list [--harness H]` — id, harness, span, entries,
  outcome. `stateroot session show <id>` — header, first user message, last
  entries (capped for display).

### `stateroot session transfer <id> --to pi|dsh|claude [--dry-run]`

Transfer translates strings to strings: a canonical session becomes a real,
resumable session file in the target harness's native store (Pi v3 tree
with a fresh linear id/parentId spine — branches flatten to the imported
timeline; DSH v0 event log with contiguous seq and a clean completed/
interrupted tail; Claude Code JSONL records with a fresh `uuid`/`parentUuid`
chain and the minted session id). The source session is never mutated, an
existing target is never clobbered, and the fidelity report is always printed:

A Claude transfer keeps the whole history. A compaction summary becomes a
clearly marked user note, a plan is dropped, and any entry with no native
counterpart is dropped under its native type name. No `version` field is
invented. The written file is parsed back with the Claude reader before the
transfer is reported; a file the reader rejects is removed. The resume hint
carries both keys — the session id and the absolute transcript path, which
`claude --resume` also accepts. `claude --continue` finds the copy only while
no newer session exists in that directory, and it skips sessions created with
`claude -p`.

```
transferred session <id> → pi
  entries: 84 native · 6 adapted (compaction→branch_summary) · 3 dropped (model_change)
  wrote: ~/.pi/agent/sessions/<dir>/<file>.jsonl
  resume with: pi (in <cwd>)
```

`--dry-run` prints the same plan with `would write:` and touches nothing.
Every transfer appends an episodic lineage note.

### Claude Code native archives

`session sync` retains each supported Claude session's **settled prefix** under
`.stateroot/local/sessions/native-claude/`. The prefix ends at the last
completed assistant message; a turn still awaiting tool results is an
unsettled tail and is reported as partial capture through the exact older
boundary, never as a complete one. The session store is resolved through the
Claude config root, so a relocated `CLAUDE_CONFIG_DIR` is honored.

`session list` and `session show <id>` list archive ids; selecting one verifies
the manifest and the retained bytes. Claude record types are undocumented
internals, so nothing is rewritten or dropped: the archived bytes are the
source bytes. Archives are local only — capture never writes back into the
Claude session store.

`session restore <archive> --operation-id <uuid>` materializes one archive as a
**new** session file in that home's Claude store. The copy gets a fresh session
id (every record's `sessionId` is rewritten consistently) while `uuid`,
`parentUuid`, `cwd`, timestamps and version stay verbatim. The file is created
with no-overwrite semantics and is parsed back with the real Claude reader
before the operation is recorded; a copy that does not parse as this project's
session is removed and reported as a failure. The operation id is idempotent —
repeating it returns the original receipt, and reusing it for another archive
is refused. `--home <dir>` writes into a different home, so a restore can be
inspected in a temporary home before the real store is touched.

```text
restored session <new-id> → <home>/.claude/projects/<slug>/<new-id>.jsonl
resume with: claude --resume <new-id>
```

### Qualified native Codex recovery

`session sync` also retains supported settled Codex history under
`.stateroot/local/sessions/native-codex/`. This runs through the existing
automatic session import; a final handoff is not required. `session list`
and `session show <id>` list exact boundary archive IDs. The listing verifies
manifest identity; selecting a boundary verifies its retained bytes.

Settled boundaries include completed, failed and interrupted native turns.
Their original statuses and error/abort payloads survive recovery; a later
successful turn can be captured after a failed or interrupted one. An
in-progress, malformed or otherwise unqualified suffix is reported as partial
capture through the exact older boundary, separately from full capture counts.
It is never silently presented as fresh capture of the newer source.
Standalone legacy `event_msg.error` records are retained, but native recovery
is unavailable for that source: the qualified runner drops those records when
persisting a fork, violating the required exact historical payload prefix.
Normal terminal `task_complete.error` records survive and remain supported.

```text
stateroot session transfer <codex-session-id> --to codex --archive <full-digest> --operation-id <stable-uuid>
codex resume <returned-destination-id>
stateroot session show <codex-session-id> --operation-id <stable-uuid>
```

The transfer invokes the installed native `codex app-server` fork API. It
creates a distinct native session, checks source ancestry, every full historical
turn ID, workspace, effective model and permissions, and the historical prefix
before returning a resume command. StateRoot does not submit a model prompt.
After work continues in native Codex, `session show --operation-id` reads the
native turns and records completed output as observed evidence. The reviewing
agent assesses whether that output demonstrates useful retained context.
Concurrent inspections compare their entire receipt snapshot before publication;
a stale inspection refuses to replace newer continuation evidence and can retry
from the current receipt.

The initial qualified envelope is **Codex CLI 0.149.1**, its experimental v2
`thread/fork.path` API, legacy rollout history, and Linux x86_64. The original
workspace path must exist. A fresh native home and empty native registry work
when the captured configuration files match; the live source rollout is not
required. Changed runner versions, file configuration, model, permissions,
unsupported history, missing native evidence, and missing/corrupt retained
archives report native recovery unavailable. Generic intelligence and project
restoration remain available independently. Current configuration is never
overwritten; credentials, software, remote policy, and historical launch
arguments are not reconstructed.

Each boundary binds the native source identities, configuration fingerprints,
and known project/lineage/root context at capture. Raw SHA-256 checks the exact
retained bytes. A separate BLAKE3 historical-prefix digest includes every JSON
field except the outer transport timestamp, which the qualified native fork
rewrites. It includes source metadata and all payload fields. Destination
metadata and new turns do not have to equal the source container. Completed
native turns, a verified archive, a verified native fork, generic intelligence,
and project restoration are reported as separate facts; root fidelity never
guesses a conversation from the latest archive.

Source bytes append once as history grows. A native rewrite or divergent prefix
creates a separate retained generation, preserving earlier boundaries. Restore
materializes only the explicitly selected byte prefix, removes that temporary
materialization after verification, and leaves the retained source unchanged.
The stable operation UUID journals fork intent before the native request. Retry
reconciles the same destination; an uncertain unlocated or ambiguous result does
not launch another fork. `--dry-run` verifies the selected archive without
starting the native runner. All archives and operation receipts remain local;
project roots do not carry them to another device. `session purge` retains these
native archives, just as it retains native harness transcripts.

Protocol reference: [OpenAI Codex App Server](https://developers.openai.com/codex/app-server).
The exact experimental schema was checked with
`codex app-server generate-json-schema --experimental --out <temporary-dir>`.

## `stateroot plan` — central plan artifacts + lifecycle

The plan/implement split, doctrine-shaped: StateRoot owns the plan
**artifact and its lifecycle** (strings above the runtime); each harness
keeps its own plan **mode**. A strong model in harness A authors a plan;
it lands in the project plan store with provenance; the user (or a
delegating agent) approves it; harness B's digest points at the file with
an execute directive. Full-fidelity markdown on disk, pointer + directive
in the prompt path (token razor).

- **Store** — `.stateroot/plans/<id>.md` (the plan, verbatim markdown) plus
  a `stateroot.plan.v1` sidecar (`<id>.json`: title, status, author
  harness, timestamps, `root_ref` from `refs/stateroot/latest`, source
  path, notes). `stateroot plan record --file <path>` / `--stdin` creates a
  **draft**; `list` / `show <id>` inspect (show prints the raw markdown —
  that is how other harnesses read a plan).
- **Native ingestion** — `stateroot plan sync` pulls attributed Cursor,
  Claude and Kimi plans, plus CodeBuddy plans explicitly linked to a session
  through `planFilePath`, into the store as drafts. CodeBuddy task files
  under `.codebuddy/tasks/<sessionId>/` also federate current status without
  inventing a plan binding. Command Code plans (`~/.commandcode/plans/*.md`)
  are a global pile with no project binding, so they are ingested only when
  one of this project's Command Code sessions was active near the plan's
  mtime; its `task_*`/`todo_write` calls are replayed from the transcript
  into per-session todos, again without a plan binding.
- **Lifecycle** — `draft → approved → active → done`; `abandoned` from any
  non-terminal state. Wrong-state transitions are clear errors (same-state
  included). At most one plan is **active**: `plan activate` demotes the
  currently active plan to `approved`, recorded in its notes — never
  silent.
- **Digest** — resume renders `## Active Plan` before `## Plan State`:
  title, status, provenance, the `.md` path, and a state-aware directive.
  Unfinished bound work → the executor directive ("Execute it as written;
  do not re-plan or re-explore"); structurally complete work (all
  plan-bound todos done, or an open plan-closure obligation) → the closure
  directive ("do not restart implementation; record completion evidence or
  state concrete remaining work"); an approved plan with no executor →
  "assign or claim execution"; only a draft → the planner directive
  ("refine the plan file; do not implement yet"). The transcript
  `## Plan State` remains as the fallback tier and is suppressed while a
  central plan exists. The plan body never enters the digest — the
  executor reads one file.
- **Completion requires evidence** — `stateroot plan done <id> --evidence
  "…"` first creates/verifies a completion snapshot, then records an
  additive completion receipt (completion time, actor, exact plan-body
  digest, completion root, evidence) and transitions the plan in one
  command; any failure leaves the plan active. Plans are never
  auto-completed: all-completed plan-bound todos open a plan-closure
  obligation instead, and the plan stays active until the explicit
  receipt.
- **Approval pins the body** — `plan approve` records `approved_digest`
  (sha256 of the plan body) in the sidecar. When the body on disk no longer
  matches, `## Active Plan` warns `**Warning: plan body changed since
  approval**` — review the body, then re-approve (`stateroot plan approve`)
  or restore it; the executor never silently runs a substituted plan. Plans
  approved before this field existed carry no digest and make no drift
  claim.
- **Handoff** — `handoff write` auto-attaches `plan_ref: {id, title,
  status}` when an active/approved plan exists.
- **v1 has no tool-gating** — hooks do not deny write tools while a draft
  exists. Enforcement is a policy decision for the user (optional hook
  hardening later); StateRoot ships the strings, not a runtime cage.

### Explicit dependencies and readiness

`stateroot plan graph --json` and `plan ready --json` return the same
`stateroot.plan-graph.v1` projection: exact plan/body identities, prerequisites,
blocker codes, declared assignments, observed workers, executor fork/root,
parallel-ready IDs and declared ownership overlaps. Human `ready` output shows
only the ready set. A fork claim means assigned/awaiting native activity;
activation alone never proves a worker is running. Legacy plans remain usable
and report `dependencies_not_declared`, rather than invented independence.

Use `plan declare <exact-id> --revision <revision-from-graph>` with an
`ExecutionDeclaration` JSON document on stdin. This replaces the declaration,
preserves the plan body/approval, records the editor and increments its revision.
Only the edited sidecar becomes `stateroot.plan.v2`; older writers refuse it.
Stale revisions, self/cyclic edges and terminal declaration edits are rejected.
Imported malformed/unsupported graphs remain visible and untouched. Divergent
execution declarations from parallel forks require explicit reconciliation;
line-based merging must not combine dependencies with a different assignment.

```json
{
  "dependencies": [{
    "plan_id": "<exact-prerequisite-id>",
    "body_digest": "<sha256-of-prerequisite-body>",
    "kind": "source",
    "outputs": [{"path": "src/contract.rs", "sha256": "<required-file-sha256>"}]
  }],
  "assignment": {"harness": "codex", "fork": "consumer-fork"},
  "owned_paths": ["src/consumer.rs"]
}
```

A `completion` edge needs a matching evidence-bearing completion receipt. A
`source` edge also needs the declared outputs in the completion root, the
executor's **published** root and its current files. Completion elsewhere,
retained objects, staged merges and ancestry alone cannot satisfy it. JSON
`evidence_basis` distinguishes required-output identity from native compatibility
acceptance. For compatible changed implementations, the native coordinator can
use `plan accept-source <id> <prerequisite> --revision <revision> --evidence
"<compatibility judgment>"`; this records an explicit judgment bound to the
upstream completion root and unchanged published executor source. Dirty or
unavailable source cannot silently pass. No similarly titled replacement is
inferred for a missing, abandoned or explicitly superseded prerequisite.

To advance existing authorization, an assignment can include `dispatch` with
`operation_id` (stable across observations), `task` and `authorization` (the
existing owner/programme instruction). The service and native hooks then
launch ready approved/active bindings through the existing detached delegate.
`plan advance` performs the same reconciliation immediately. Readiness does not
grant new authority or spending. Drafts never dispatch; declared overlaps remain
visible for native judgment. Launch rechecks the graph/source/assignment under
the delegation key lock. Automatic operations use one reservation in the verified
trunk owner's delegation store, including when triggered from an executor fork.
The shared Git location, registered fork path and StateRoot project identity must
agree; independent projects do not inherit that authority. The current owner
must still approve the same declaration/body (approved-owner/active-fork is
compatible). A stale fork cannot revive abandoned or reassigned owner work.
Fork graphs read this same authoritative reservation; manual delegation keeps
its caller-owned store. Automatic observations never retry existing attempts.
Unknown/starting attempts require reconciliation from their original runtime;
a deliberate manual invocation may still retry a proven failed/lost attempt
under the same key, preserving its attempt history.

CLI, native continuity, MCP `plan_graph`, and the editor Plans/Crew views
consume the canonical dependency/readiness projection. These consumers do not
maintain a separate authoritative readiness store.

## `stateroot schedule` — scheduled agent work

Ask an agent “Every weekday at 9 in Shanghai, have Command Code check
the build” or “In half an hour, get the Claude conversation on the backend
fork to check its tests.” The creating agent can go offline. StateRoot's
local continuity service must be running on the scheduling computer.

```bash
stateroot schedule add --assign commandcode --task 'Check the build' --cron '0 9 * * MON-FRI' --timezone Asia/Shanghai --json
stateroot schedule add --assign claude --session "$session" --fork backend --in 30m --task 'Run the tests'
stateroot schedule add --peer "$address" --every 2h --task 'Review outstanding failures'
stateroot schedule list --json
stateroot schedule show "$id" --json
stateroot schedule done "$id" --run "$run" --evidence 'Build passed'
stateroot schedule snooze "$id" --until "$until"
stateroot schedule cancel "$id" --reason 'Review period ended'
```

- Use `--due` with RFC3339 or `--in` with a relative duration. An interval
  starts after its first period unless a first due time is supplied.
  Five-field cron uses UTC by default and accepts IANA zones. Missed
  occurrences coalesce into one catch-up. A poll normally takes up to
  30 seconds to notice a due task. Use `--operation-id` for retry safety.
- `--assign` opens a dedicated [interactive peer](#stateroot-peer).
  The next occurrence reuses its live session. `--fresh` requests a new
  peer every time. Native authentication and first-run prompts still
  apply. For a particular existing session, name its exact registered
  address or its harness and native session ID. If it is unavailable the
  message stays with that session. Native wake capabilities vary. A waiting
  delivery suppresses duplicate launches and a pile-up of overdue messages.
- An agent can schedule from a registered fork, or specify `--fork`.
  The owning project shares definitions and run records across harnesses.
  The creating installation keeps the local execution binding. Other
  checkouts can inspect copied definitions without duplicating execution.
- `show --json` includes the schedule, occurrence history, local binding
  and live delivery when available. Check `stateroot service status` for
  background coverage. Delivery and completion are separate. Record
  verified results against the exact run ID. Cancellation and snoozing
  prevent future dispatches and leave already issued work alone.

### Native schedules

`stateroot schedule native [--source openclaw|hermes|codex] --json`
lists native jobs on demand from the OpenClaw gateway, the active Hermes
profile and local Codex automation files. It leaves them under native
control and reports unreachable sources separately. This inventory is
local to the user and may include other projects.

```bash
stateroot schedule move openclaw "$job" --assign commandcode --preview
stateroot schedule move openclaw "$job" --assign commandcode
```

An explicit move transfers a supported OpenClaw or Hermes prompt and
timing to the current project and the chosen agent or session. Inspect
the preview first. Supply `--timezone` when the native calendar omits it.
The target uses its own integrations, model and permissions. Script jobs,
limited repeat series and external delivery rules require separate handling.
StateRoot verifies native pause before enabling local dispatch. Keep the
original paused to avoid double execution. Codex inventory is read-only.

## `stateroot obligation` — durable, federated obligations

Explicit future-work items (campaign reviews, plan-closure receipts,
scheduled follow-ups) shared across harnesses through the project store:

- `add --task TEXT [--due RFC3339 | --in DURATION] [--assign HARNESS]
  [--plan ID] [--operation-id ID]` — create a reminder. A plain assignment labels its owner. Add `--wake` for automatic delivery or use `schedule add` above. `--in` accepts `30m`, `24h`,
  `7d`, `2w` and compounds (`1h30m`). The operation id makes retries
  idempotent: the same key returns the existing obligation.
- `list [--all] [--json]`, `show ID` — inspect. Corrupt event lines are
  preserved and counted, never silently dropped.
- `done ID --evidence TEXT` / `snooze ID --until RFC3339` / `cancel ID
  --reason TEXT` — lifecycle. States: `open | snoozed | done | cancelled`;
  a lapsed snooze is open again. UUIDv7 ids (prefix allowed), UTC
  timestamps.

Definitions live at `.stateroot/obligations/<id>.json`; lifecycle changes
append to `.stateroot/obligations/events.jsonl` (merge-union, synced).

## `stateroot service` — the background continuity service

A deterministic per-user resident process reconciles every registered
project on the `[continuity] poll_interval_seconds` cadence (default 30s):
due obligations, plan lifecycle contradictions, handoff freshness,
boundary-journal health — one atomic machine-local projection per project
at `.stateroot/local/projections/continuity.v1.json`. It dispatches scheduled work through installed agents. Local StateRoot contains no AI agent.

- `service install|remove|start|stop|restart|status [--json]|run` —
  registration is a per-user systemd service (Linux), LaunchAgent (macOS),
  or logon Scheduled Task (native Windows, hidden wscript launcher with
  persistent log); under WSL a functional user-systemd wins, otherwise a
  Windows-host task launches the service through the current WSL
  distribution. The Windows task uses the current user's logon trigger and interactive
  token at normal privileges; no administrator or password prompt is part
  of registration. The resident heartbeat records startup and progress
  between projects, independently of completing the entire scan.
  Scheduled-task names are scoped to the owning user, config
  home AND WSL distribution (`StateRoot Continuity (<user>-<hash8>)`), so
  the same path/user in two distros never collides; install/remove repair
  the pre-scoping global task name only when its descriptor verifiably
  references a stateroot launcher. Every descriptor pins the config home it
  was registered for (systemd `Environment=`, launchd
  `EnvironmentVariables`, native Windows process environment, and explicit
  Linux `env` arguments through `wsl.exe`). Descriptors quote spaced / ampersand / Unicode paths (systemd
  `%`/quote escaping, launchd XML escaping, Windows command-line quoting).
  StateRoot checks the executable and config home against the registered
  manager action. Automatic repair can update an eligible standalone service
  after a binary upgrade. To stop a running process, StateRoot verifies its
  executable, command, host namespace, start time and config home. If the
  owner cannot be verified or the stop times out, StateRoot preserves the
  service records and reports the failure. Manager calls have a time limit.
  When no OS registration is available, the detached fallback covers only
  the current session.

  **Check service ownership before recovery.** Run `stateroot service status --json`
  in the affected profile. The selected owner, requested state, installed
  launcher and latest heartbeat answer different questions. A service can
  be intentionally stopped. Automatic maintenance preserves that choice.

  An independent record in the local configuration directory keeps ownership
  and stop intent across changes to the launcher and heartbeat. An older
  `+cloud` marker can identify a Cloud owner. If both records were already
  overwritten and no independent evidence survives, the old owner is
  unknown. PATH order, an installed executable and a stopped connector
  cannot establish who should run the service.

  When you intend to restore or switch ownership, invoke `service install`
  with the exact binary you want to own the service, then check
  `service status --json` again. Installation starts the service. Leave a
  deliberately stopped profile alone until you want to start it. Existing
  process and manager verification checks still apply.

- Single-instance per user (lock + heartbeat in the config dir), capped
  log, per-project locks. `[continuity] enabled = false` disables the
  runtime; `[continuity] synthesis = true` (requires the existing
  synthesis credentials) may attach one hash-idempotent, provenance-
  labeled advisory line — advisory-only, never state-changing.

## `## Needs Attention` — the push section

Injected digests (resume + hooks) carry `## Needs Attention` before the
plan section: the highest-priority five derived items plus an overflow
count. Items are deterministic — due obligations, a structurally complete
active plan awaiting its completion receipt, an approved plan with no
executor, a routed handoff awaiting acceptance or one made stale by newer
activity, a failed/lost delegation against an open plan, boundary-journal
jobs parked for manual attention, an unhealthy continuity service,
registry projects missing from disk. Attention IDs are stable
(`<kind>:<entity>`); nothing is derived from keyword classifiers or model
calls. `stateroot status` renders the same projection (human or `--json`).
Its graph is explicitly labelled `scope: open_work`, retaining unfinished work,
current fork bindings and the prerequisite evidence they need. The complete
historical tree remains available through `stateroot plan graph --json`;
execution admission continues to obtain a fresh complete graph.
`delegation_status_unknown` requests inspection from the original runtime;
`delegation_record_degraded` identifies a preserved record that cannot be
interpreted. Neither is evidence that the worker failed or completed its plan.

## Optional plan command observations and state compatibility

`stateroot plan verify <id> -- <command> [args...]` explicitly runs a local
command and records immutable started/finished observations. It does not
complete a plan or certify semantic acceptance. Bindings cover project
identity, exact plan body and eligible before/after project bytes using current
ignore declarations. Raw stdout/stderr remains under excluded
`.stateroot/local/verification/`; shared records contain digests and outcomes.
For an ordinary registered fork or reconciliation candidate, that directory belongs to the verified owning project,
and the command prints its actual location. Candidate publication and cleanup
therefore preserve the local output. Verification source trees are retained in
the owning repository so ordinary Git garbage collection preserves their objects.
Source fingerprinting reads eligible project bytes without traversing the
StateRoot store; full snapshots continue to capture the retained project state.
Argument metadata is bounded; oversized metadata is rejected before execution.
Snapshots and checkpoints never run verification commands automatically.

`stateroot plan done <id> --evidence "..." --verification <v_id>` optionally
attaches an observed successful command. Wrong-project/plan/attempt, unsupported
records, failed outcomes and mismatched source/body are rejected before closure.
For `merge --continue <attempt> --verification <v_id>`, validation also requires
the observation to belong to that staged attempt and frozen trunk checkpoint;
an authored `--evidence` string alone records no command receipt. Metadata-only
restaging may add verification records without changing verified product bytes.
Exact unchanged inputs can reuse observations; source capture/root bookkeeping
changes do not by themselves invalidate them. This is before/after observation,
not execution isolation, credential/environment reproduction or proof that every
acceptance criterion was satisfied. Omitting `--verification` retains explicit
author-declared completion; old completions are never retroactively verified.
Snapshots, checkpoints and merges never run verification automatically.

`doctor` adds a bounded read-only authoritative-state summary to human output
and `authoritative_state` in its JSON document. Base health remains separate
from retained root/direct-parent availability, metadata compatibility, capture
facts, declared/command evidence and restoration limits. Unknown schemas remain
visible; supported legacy bytes stay inspectable. Incompatible root/merge/plan
operations refuse rather than silently migrating or overwriting state. Package
downgrade is not historical state restoration. No-root, partial scans, unknown
metadata and missing verification are not reported as verified acceptance.

## Capture exclusions and original-evidence recall

The derived memory cache lives at
`.stateroot/local/memory-index/<host-namespace>/memory.sqlite`. The namespace
is stable within a runtime (boot and PID namespace on Linux), so a new
runtime builds its own cache. Schema initialization and refresh use SQLite
transactions and crash recovery; recall does not delete another runtime's
locks or databases. Canonical intelligence sources remain separate from
these disposable derived caches.

If the current runtime has no readable committed generation, recall can
read the legacy `.stateroot/local/memory.sqlite` without modifying it,
then try preserved prior-runtime caches. Discovery checks at most 128
directory entries within a 250 ms metadata-scan budget and opens at most
eight candidate databases. Old directories are retained; the bounded scan
does not establish that every preserved generation was examined. Fallback
hits are always `Stale` and remain subject to current source visibility,
removal and tombstone checks. A preserved fallback never becomes `Current`.

Run `stateroot memory recall state` to refresh this runtime's cache.
`stateroot doctor` and `stateroot status` show the selected cache path,
generation and health. Read index freshness separately from raw evidence
coverage: `Current` does not mean every raw observation was searched.

Root `.gitignore` and `.staterootignore` exclude matching project files from
snapshots. Tool results are a separate observation stream: by default their
full payloads remain shared evidence, even when a result quotes an excluded
file. For known file-tool inputs whose full result must stay on this machine,
create a root `.staterootcaptureignore` with gitignore-style relative paths
(for example, `private/`). A matching existing file path routes the raw hook
payload to `.stateroot/local/captured-tool-output/` and shares only a labeled
observation with its event identity, local locator and digest. An invalid
declaration or a reported file path that cannot be verified also keeps that
event local. `stateroot observations show <id>` points at the local evidence;
`observations health` counts local-only and missing sources separately.

This rule inspects explicit file-path fields in hook inputs. It does not parse
shell command strings, infer the source of arbitrary output, change native
transcript files, filter authored handoffs/memories, or rewrite older roots.
An unproven shell result is still shared by default. It is a declaration about
capture routing, not secret-pattern scanning.

`stateroot memory recall` indexes a bounded opening and recent window from
long native sessions (4,096 opening characters plus 27,904 recent characters
when a middle is omitted). Hits retain the native source reference and label
the omitted middle. Recall also searches a bounded raw observation window,
independently of the derived index. At most `--limit` hits are returned: up to
three slots are reserved for matching raw events, with the remaining slots
keeping the indexed ranking. Raw hits are labeled `(raw observation)` and
retain their `cap_…` or legacy `obs_N` locator for `observations show <id>`.
Identical text from different captures keeps distinct event locators. Raw
availability does not mean a projection is pending or that the event is newer
than every indexed source.

The raw window uses existing recent-capture references plus at most 256
directory entries and one overflow probe. Candidate modification times are
sampled once; the newest eight discovered files contribute at most 512 KiB
each, ending at the file length observed when opened. Complete records are
aligned before UTF-8 decoding. Capture timestamps order matching raw events.
Oversized records, omitted history, corrupt/unreadable sources, and result
budget omissions are reported as partial coverage, including on no-match.
Legacy tails cannot supply stable line numbers and are explicitly omitted.
`stateroot observations search`, `observations health`, and direct native
sources remain available for evidence outside these windows. Canonical
capture files are never rewritten by recall.

Source resolution decodes intact records individually, so a corrupt sibling
does not invalidate a returned capture ID. Legacy `obs_N` references retain
their physical line numbers. If corruption or a read failure prevents proving
an unmatched capture absent, `observations show` reports it unavailable.
`observations health` retains the corruption/read-failure diagnostics. The
existing visibility rules apply before the fallback hit limit, so a private
match cannot consume an external caller's shared-result slot.

The core producer `memory_index::search_report` returns `RecallReport` with
`hits`, `index_state` (`not_searched`, `current`, `stale`, or `unavailable`),
`index_detail` (nullable failure detail), and `raw_coverage`. Coverage contains
`partial`, `directory_entries`, `files_read`, `bytes_read`, `matches_omitted`,
`diagnostics` (at most 16), and `diagnostics_omitted`. Hit `kind=observation`
identifies raw evidence; `path` is the stable observation locator and `source`
carries harness/session provenance. `stale` describes indexed-source fallback,
not raw capture age. Consumers must expose index and raw coverage independently,
even when there are no hits. The compatibility `search` API returns bounded
hits without this report; MCP wire adoption is a separate integration step.

Unspaced-script recall (Han/Kana/Hangul): the FTS tokenizer folds an unspaced
run into ONE token, so a bare FTS query only matches exact run boundaries.
Query terms from those scripts therefore also run a bounded substring pass
over the derived index docs — independent of the old newest-1000 fallback
scan, so an old CJK document outside that window is still found — and never
re-reading the native sources. Query punctuation is normalized away first
(alphanumerics plus `_`/`-` survive; `支付服务？` and `（支付服务）` carry the
same intended run), and typed wildcards never widen the match. The FTS stream
and the substring stream are merged by reciprocal-rank fusion, so each stream
keeps its own relevance order without comparing incompatible raw score
scales; a doc found by both appears once with the summed rank
contribution. Reported scores are retrieval ranking within one result set,
not confidence. The pass is a limited derived-index scan with result limits —
not an indexed substring accelerator and not an unbounded-completeness
guarantee.

## Recovery diagnostics — an interrupted-work example

The boundary worker takes a per-checkout lifetime lock and publishes a complete
owner record that older processes and other runtimes can see. A killed worker
releases its native lock. The next hook, service scan, or other drain trigger
can resume when the lock or native process/boot evidence proves ownership ended.
On qualified shared Windows drives, a versioned binding identifies the
permanent guard held by the WSL DrvFs or native Windows worker. Either runtime
can resume after the other releases that guard, including on process death.
Each job resumes from its persisted phase. Healthy jobs can finish alongside
jobs that lack evidence.

`stateroot handoff inspect --summary` reads the owner, exact owner SHA256, due queue,
oldest due enqueue time, and parked/retired/completed counts. `status --json`
and `doctor` also report a blocked worker. The service and hooks avoid
repeatedly spawning workers behind a known blocker. An unverifiable owner and
a filesystem error have distinct diagnostics. The age of a record cannot
establish the death of its owner across Windows and WSL.

For an unverifiable legacy record, check the originating runtime and stop
all writers using that checkout, including other native runtimes. After
confirming shutdown, run the command from the inspection with the observed
digest and a reason:

```bash
stateroot handoff recover-worker --expected-owner <sha256> --writers-stopped --reason "confirmed earlier runtime stopped"
```

The CLI preserves the exact prior owner bytes and the reason in local recovery
evidence before releasing the marker. Read that receipt with
`stateroot handoff inspect --worker-recovery <sha256>`. Live native ownership or a changed
digest refuses the operation. Ordinary proven crash recovery is automatic.

For errors naming `handoff-write.lock`, run `stateroot handoff inspect --write-lock`
in the affected checkout. New writers publish the complete owner record atomically.
If inspection finds a malformed record left by an older writer, stop handoff writers
in every runtime sharing the checkout. Then run
`stateroot handoff repair --write-lock <fingerprint> --writers-stopped` with
the fingerprint from inspection. The command prints the archive path for the
original bytes. Retry each affected parked job with `stateroot handoff recover --job <full-id>`.

A conflicting native transcript is retained for attention before it can
produce a snapshot or handoff. The check uses native path, session identity
and record shape for supported Cursor, Claude and Codex sources. Missing or
unrecognized evidence keeps its normal exact-verification and retry behavior.
To supply the correct transcript or explicitly retire an orphan:

```bash
stateroot handoff inspect --job <id>
stateroot handoff recover --job <id> --transcript <verified-path>
stateroot handoff retire --job <parked-id> --reason "original session evidence unavailable"
```

Retirement records the reason and preserves the job ID, phase, original
errors, source and history. `queue_state` reports `retired` and no completion
is claimed. Older CLIs see the retained v1 parked record. Exact-job recovery
can reopen it when evidence becomes available.

The durable observation, finalize-journal and resume primitives compose into
one inspectable recovery flow. An already-queued boundary job retains its
frozen identity across interruption, and a safe entrypoint can retry that
retained job. A writer killed before durable publication may leave no record
or job. Inspect the retained evidence without changing it:

```bash
stateroot observations health        # torn/corrupt capture tails counted, bytes retained
stateroot handoff inspect --job <id> # the retained boundary job as JSON — no retry, no rewrite
stateroot resume                     # inspect current root, retained references, and outstanding work
stateroot doctor                     # authoritative-state summary: root availability, capture facts
```

This composition is proven by an acceptance test over composed local fixtures
(owned fixture kills, journal phase rewind, exact-occurrence replay) — it is
not evidence of real quota-exhaustion or native-harness recovery in the wild.

## `stateroot handoff` — write flags and accept gates

Use checkpoints for routine progress. Turn stops retain checkpoints, snapshots,
and captured evidence. Session-end hooks can retain a transcript-backed handoff.
Write a packet when work transfers, a user requests one, or a real interruption
leaves unfinished work for another session.

New handoffs reserve a project-wide number across checkouts sharing the same
Git common directory. The counter is machine-local, locked and atomically
updated; failed publication may leave a harmless gap. Initial allocation (or
recovery of a missing counter) starts above known checkout and retained fork
history. Existing packets are never renumbered. All writers must run the
updated CLI: older writers and disconnected clones can still produce duplicate
numbers, so packet IDs remain the exact identity across those histories.

`handoff list` shows each distinct packet's full body SHA256, with only the
exact current packet pinned and marked. Identical copies from merged forks
are collapsed in this read view; immutable history files are unchanged.
`handoff show <seq>` works when that number identifies one distinct packet.
If fork histories contain different packets with the same sequence, it
refuses to guess and lists exact `handoff show --id <SHA256>` selectors with
their provenance. The selector reuses the acceptance body hash below, works
for legacy packets, and stays unchanged by acceptance/checkpoint bookkeeping.
Omitting both selectors still shows the current packet.

When a packet's recorded root differs from the checkout's live root, the digest
shows `Handoff root` and `Current checkout root` separately. It preserves the
packet's original `latest_root`. Inspect another fork's offer with
`stateroot --project <contributor-checkout> handoff show --id <packet-sha256>`.
MCP `handoff_list` and `handoff_inspect` expose additive `handoff_root` and
`checkout_root` fields; a packet with no recorded root returns null. Those
fields identify state, not semantic acceptance or Cloud-authenticated approval.

`handoff write` owns the packet envelope (schema, sequence, provenance,
timestamps); the author owns the content. Beyond the core fields, two
structured channels carry what prose blurs:

- **`--failed-approach "<approach> → <outcome>: <reason>"`** (repeatable) —
  a structured failed-approach record. The outcome vocabulary is fixed:
  `success` | `partial` | `failed`, parsed case-insensitively and stored
  canonical — any other word is a hard error, so a typo never reads as a
  real outcome. The digest renders them as `## Failed approaches`, distinct
  from the free-text `## Failed Approaches / Bugs`. The JSON input channel
  (`failed_approaches: [{"approach","outcome","reason"}]`) applies the same
  vocabulary.
- **`--context-only "<fact>"`** (repeatable) — an authority-labeled
  background fact: the receiver may rely on it but must not execute it. The
  digest renders them as `## Context (not instructions)` under a hard cap
  (see digest budgets below).
- **Budget warnings write anyway** — a `--context-summary` past the
  6000-char digest budget, an empty `objective`/`task`/`context_summary`,
  and an identical task/summary pair all warn on stderr; none refuses the
  write (continuity beats form-filling).

`handoff accept --by <harness>` is deliberately not a rubber stamp:

- **Fail-closed staleness gate** — when the newest observed activity
  (checkpoint or root) postdates the handoff's `written_at` boundary, accept
  refuses and names the newer activity: accepting would anchor the receiver
  on dead state. Re-read with `stateroot resume`, or pass `--force` to
  accept anyway — a forced acceptance is recorded with `forced: true`.
- **Append-only acceptance records** — every accept appends `{by, at,
  body_sha256}` (plus `operation_id` / `forced` when given) to the packet's
  `acceptances`. The body hash excludes local acceptance bookkeeping, so
  checkpoint stamps and accept marks never read as drift; a real body change
  since the last acceptance warns but records.
- **`--operation-id <id>`** — idempotent re-accept: an accept whose
  operation id is already recorded is a no-op (`already accepted …
  idempotent no-op`), checked before the staleness gate so a retried
  operation never newly fails.

## `stateroot resume` — digest budgets

The resume/hook digest is prompt-path real estate, so the bulky sections are
bounded — pointer + shape, never silent loss. The work body (objective,
active plan, next actions, handoff fields) stays fully inline.

- **Shared Rules** — a rule whose body fits 1200 chars renders whole when
  the section budget permits; a larger rule renders as title + a deterministic
  outline (every markdown heading, one indented line each) + a
  `stateroot rules show <slug>` pointer. An entry that would exceed the
  8000-char inline section budget uses title + pointer instead. Pointers
  remain visible, so this is not a hard total-output cap. This also applies
  to product-intent: read its full body before behavioral changes. Persona
  and USER.md retain their separate full-injection contract.
- **Federated Skills** — the same package discovered from several scopes
  lists once (deduped by slug + route + description); the header count and
  the 40-line cap apply to the deduped list. The built-in StateRoot skill
  appears first when installed.
- **Work-since-handoff overlay** — the observed conversation tail is the
  last 8 entries, each ≤ 400 chars with an ellipsis when cut (same bound in
  resume and hooks).
- **Context pack** — per-doc cap stays 8000 chars; repo docs additionally
  share a 16000-char total budget in pack order, and docs past the budget
  appear as a one-line title listing: `(capped — N more docs on disk)`. The
  top-level tree listing is unbounded (it is short by construction).
- **Failed approaches** — structured `approach → outcome: reason` records
  (`handoff write --failed-approach`) render as `## Failed approaches`, kept
  distinct from the free-text `## Failed Approaches / Bugs` section.
- **Context (not instructions)** — author-asserted background facts
  (`handoff write --context-only`) render as `## Context (not
  instructions)`, hard-capped at 8 items and 4000 chars; what does not fit
  appears as a `- … +N more` tail — bounded in the digest, never dropped
  from the packet.

### Oversized Claude and Codex hooks

StateRoot sends the rich digest when it fits. Claude Code has a 10,000-character
decoded field limit. Codex uses its approximate token threshold. StateRoot
reads the applicable StateRoot handler settings in the user and workspace Codex
configuration, with the documented default of 2,500 tokens when absent.
A fresh Codex CLI 0.149.1 session with a matching native transcript preserves
the full digest when its handler has no limit. A previous session's version
cannot identify the executable on a resumed session.

When a hook would overflow, the inline text carries identity and working context
first. Read any required continuation before taking a decision that depends on
the delivery. The hook gives the exact command. Follow its required page links
and read supporting pages when the task calls for them.

```bash
stateroot resume --continuation <id> --page 1
```

The capture is local to the checkout and contains the text from that delivery.
New handoffs cannot substitute different text under the same ID. A split hook
that still has required pages does not record a complete working-context
emission. An ordinary explicit `resume` provides the full current digest.

## The digest's freshness lines — Latest Activity & update notice

Hook delivery is decided before rendering the full context. A deduplicated
event does not build a discarded full digest; a delivered full injection
builds it once. Session-boundary maintenance remains active even when the
identity output is intentionally silent. Silence alone is not a reason to
force another resume or disable maintenance.

Two one-line sections keep every arriving harness oriented:

- **Latest Activity** — the `## Latest Activity` section names the newest
  observed activity anywhere (last checkpoint or latest root) with harness
  and timestamp. A long-running session that
  never writes a formal handoff is no longer invisible: when activity
  postdates the handoff boundary, the digest says so plainly (`activity
  continues after formal handoff #2 by codex — the formal handoff is stale`).
  `checkpoint` and `snap` also stamp `last_activity {harness, kind, at}` into
  `handoffs/current.json` in place (additive; history stays immutable).
- **Update notice** — when the release cache (`update-check.json`, refreshed
  by the background auto-update on its own cadence) knows a newer tag than
  the running binary, the digest carries `**Update available: <tag> — run
  \`stateroot self-update\`**`. Cache-only: the digest never touches the
  network. The post-install skill tells agents to act on this line (or to run
  `stateroot self-update --check` occasionally).

## Scheduled self-update (automatic, agent-independent)

Machines stay current without anyone asking. On every session-boundary hook
(already the slow-work zone), stateroot checks the release cache's age; when
`[update] check_interval_hours` has passed, it spawns a **detached**
`stateroot self-update` and returns instantly — the hook never blocks and no
agent is asked to act. One worker at a time (`update-in-progress` lock, one
hour liveness); the child updates the binary and re-arms harness wiring as
usual, logging to `update-scheduled.log`. The digest's update notice is the
visible layer; this is the layer that acts.

Automatic update routes skip Cargo build artifacts and the existing test-harness
marker before release lookup or worker launch. An explicit `self-update --check`
still inspects metadata; a forbidden development-binary installation refuses
before downloading assets/checksums or creating a download temporary file.
A standalone binary installed alongside a Cloud-owned service can update
its own executable. It skips standalone reinstallation and leaves the
shared update schedule untouched. The updater refuses to overwrite a
recorded Cloud service executable.

Release lookups share one path for production, nightly and explicit tags.
Anonymous downloads prefer public GitHub release URLs rather than consuming
REST API quota for each asset. If GitHub confirms an API rate limit (`403`
with rate-limit evidence, or `429`), the updater tries the public
`stateroot-release.json` asset once. Release jobs publish its real tag, nightly
build name and asset URLs; downloaded binaries and extension assets still
require the existing checksum checks. An arbitrary `403` is not labeled a
rate limit. Missing/invalid public metadata remains an error, with GitHub's
retry/reset guidance when supplied; old releases may not have this asset.

For an already-installed client blocked by API quota, this PowerShell workaround
uses an existing GitHub CLI login without printing its token:

```powershell
# If needed first: gh auth login --hostname github.com --web
$env:GH_TOKEN = gh auth token --hostname github.com
if ($LASTEXITCODE -ne 0) { throw "GitHub CLI authentication is required for this workaround" }
stateroot self-update
```

`GH_TOKEN` applies to this terminal and its child processes. GitHub CLI normally
uses the OS credential store; merely being signed into VS Code, or having a
GitHub CLI login with no plaintext token file, does not set this variable.
Authentication is a workaround for older clients/release metadata, not a new
requirement for public updates. New fallback behavior requires both the updated
CLI and a release carrying `stateroot-release.json`.

The swap itself is fail-closed and journaled. `self-update` fingerprints the
running binary before anything in its directory is touched — a binary whose
`--version` does not answer a `stateroot ` line is left completely untouched
— then writes `<config_home>/update-journal.json` (`status: in_progress`,
from/to versions) before parking the old binary, and clears the journal only
after the new binary's `--version` readback confirms the target tag. A clean
rollback rewrites the journal as `rolled_back` — a recovered failure, not an
interruption. A leftover in-progress journal means the process died
mid-swap: `stateroot doctor` surfaces it as a soft `self-update` warning
(`update interrupted (from … to … at …) — rerun \`stateroot self-update\``),
never a hard failure.

## DeepSeek Harness — generated cordis integration

DSH has no lifecycle-hook config file, so StateRoot installs a generated
cordis plugin and a home-level patch entry instead:

- `$DSH_HOME/stateroot/hooks.mjs` — dependency-free plugin that forwards
  `agent/pre-step`, `tools/result`, `agent/turn-stopping`, `compaction/end`
  and `session/disposed` to `stateroot hook … --harness dsh`, and injects the
  resume digest as a user message on the first model step of a session.
- `$DSH_HOME/cordis.patch.yml` — one marked block containing
  `stateroot-hooks` (the plugin insert) and `stateroot-mcp` (an
  `@deepseek-ai/dsh-mcp-client` instance running `stateroot mcp-stdio`).
  The home layer applies to every profile, so no per-profile duplication is
  needed. Operator comments and foreign entries are preserved; reinstall is a
  byte-identical no-op and uninstall removes only the managed block.
- `$DSH_HOME/AGENTS.md` — the user-global instruction block (DSH reads it
  before workspace files), including the manual `resume --harness dsh`
  fallback.

`stateroot mcp scan` also reads DSH's `@deepseek-ai/dsh-mcp-client` patch
entries as discovery origins (for example `github @ dsh`); `mcp sync` pulls
them into the canonical store and projects pooled global servers into separate
marked entries. Operator entries and the installer-owned lifecycle block stay
intact. Projection uses DSH's native stdio and Streamable HTTP transports;
unsupported transports or server names are reported, not silently converted.

`session sync --harness dsh` reads v0 and v4 sessions, including default zstd
artifacts. DSH plan-mode plans (`exit_plan_mode`) federate into the central
store as drafts from the session log. Native `todo/write` snapshots federate
as session lists, including explicit clearing; only verified session-to-plan
bindings supply plan links. DSH has no native memory file: its
sessions reach recall through the canonical store, and curated
memory/learnings arrive in the digest.

The bridge retries failed identity delivery and consumes prompt fallback
output. Compaction recovery is awaited before the next model step, including
within a turn. Tool observations retain full payloads and native call IDs,
queue under load, and finish before stop/finalization. Hook failures appear
in DSH's log. Installer read/validation errors preserve existing configuration;
successful edits use atomic file replacement.

`dsh --profile <name> --dump-config` shows the composed entries. Delegation
uses `dsh --profile headless --approval-policy never`, and handoff/resume
accept `dsh` as a first-class harness id. The shipped `headless` profile is
separate from the interactive `web` profile: DSH must be able to resolve a
provider credential there (its credential store, profile configuration, or
`DEEPSEEK_API_KEY` in the delegated process); the `web` profile's account
session is not inherited. StateRoot's optional local synthesis compiler also
reads `DEEPSEEK_API_KEY`, but that is an unrelated use and is not required
for install or setup.

## `stateroot doctor` — hook-binary health

`stateroot doctor [--json]` — the `--json` document
(`stateroot.doctor.v1`) carries every check as a typed
`{label, ok, hard, detail, repair}` row plus an `integrations` section with
the per-harness integration-health document (`stateroot.integration-health.v1`:
per harness — detection evidence, hook/instruction/MCP/skill projection
state, identity-delivery tier, last digest delivery/capture, problems and
repair commands) and an `integrations_summary` section. Base checks and
integration readiness are separate verdicts: `ok` covers base hard failures
only, and a missing-but-undetected harness is never a hard failure. Status
is truthful: `configured` never reads as `observed_working` without a
delivered digest or a durable captured observation (the WS1 store — an
authored checkpoint or a prose "via hook" note is never capture evidence),
and unreadable/corrupt capture or delivery evidence is diagnosed in
`evidence_problems`/per-row `problems`, never silently absent. Hook configs
are read with each format's real grammar (TOML is TOML-decoded, so escaped
quoted `stateroot.exe` paths with spaces/Unicode resolve correctly).
`stateroot install --json` prints the same integration document plus an
`install` outcome (`configured` / `failed` / `cli_only`) — the actual
result of the pass; human progress (including daily update scheduling and
VS Code/Cursor reconciliation) moves to stderr, and a partial install
is explicit in the document rather than a prose summary. `stateroot init`
closes with the one-line integration summary. Manual `stateroot setup` selects detected harnesses by default, including desktop profiles. Deselect a row to opt out of integration and automatic repair. Run setup again to re-enable it. Self-update runs the new installer with the saved exclusions.

The extension initializes trusted workspace folders after CLI setup, including folders opened later. A project already inside a StateRoot checkout keeps that checkout. A new agent conversation can then receive the digest.

CodeBuddy IDE 5+ can use `buddycn --acp` or `buddy --acp` for peer communication. The IDE must advertise the necessary session operations. A saved handoff remains available when a native route cannot confirm delivery.

The editor setup flow
consumes `install --json`: a partial integration fails without a Ready
receipt, a no-agent machine is an explicit CLI-only success, and the
human `Installed for:` summary fallback runs only when the CLI provably
rejected the `--json` flag (never on timeout/failure/malformed output). A
cached receipt's health probe consumes `doctor --json` the same way: base
`ok` AND no detected integration row reading `missing` — base-ok alone
never counts as integration readiness, a timeout or malformed document is
not proof of health, and the human doctor exit-code fallback runs only on
a proven parse-time `--json` rejection.

Doctor inspects the binary every installed hook config actually points at
(all harness hook formats: nested/flat JSON, TOML, exec-form, named groups,
and the generated OpenClaw plugin). For each distinct stateroot hook binary
it runs `--version` with a wall-clock budget (a hung custom binary reports
not-runnable, never blocks doctor): a match with the running CLI reports `[ok]`; a
mismatched or unrunnable binary is a soft `[!!]` warning (never a hard
failure) — e.g. `cursor hook binary is stateroot 0.1.1 — run \`stateroot
self-update\` on this machine`. This is the check for fail-open staleness:
hooks that resolve to an old `stateroot` silently do nothing, and nothing
else reports it.

Doctor also reads the self-update crash journal
(`<config_home>/update-journal.json`): a leftover in-progress swap reports
`update interrupted … rerun \`stateroot self-update\`` as a soft warning,
a completed rollback reports as a recovered failure, and an unreadable
journal comes with a delete instruction — see Scheduled self-update above.

## `stateroot projects` — the global registry window

`stateroot init` registers every initialized project in the machine-global
`projects.toml`. `stateroot projects` prints the window: name, phase, handoff
seq, active plan, last root, and path — with live hints read cheaply from
each project store (no scans). `--json` for machine consumers; the same
listing is exposed to agents as the `projects_list` MCP tool.

This is the discovery half of cross-project work: a personal agent with a
fixed workspace (openclaw) or any harness juggling repos lists the projects
here, then moves into the one requested and resumes it there. A registered
project whose directory was deleted is marked `MISSING`, never silently
dropped; `stateroot projects --prune` unregisters those entries (prints each
one; project state on disk is never touched — the dirs are already gone).

## `stateroot memory sync` — memory federation

Harness-native memory systems (claude memory, codex memories, CodeBuddy
auto/team memory, openclaw session logs) are both a conflict and an opportunity. `stateroot memory sync` makes
StateRoot the memory **pool**: pull harness memories in as `observed` tier, and
push a curated brief back into harness-native formats so even hook-limited
harnesses know the project.

### Sources → tiers

| Harness | Reads | Lands as |
| --- | --- | --- |
| `claude` | `~/.claude/projects/<slug>/memory/*.md` (slug decodes to the cwd, matched with walk-up/walk-down tolerance) | wiki pages `wiki/pages/harness/claude/*.md` |
| `codex` | `~/.codex/memories/*.md` (flat; the sqlite is pipeline state, never read) | wiki pages `wiki/pages/harness/codex/*.md` |
| `codebuddy` | `~/.codebuddy/memories/global/`, native-session-linked project auto-memory, and project `.codebuddy/memories/` team memory (honors `CODEBUDDY_CONFIG_DIR`) | wiki pages `wiki/pages/harness/codebuddy/*.md` |
| `openclaw` | `~/.openclaw/workspace/memory/*.md` (daily logs) | episodic records (`harness-memory:openclaw:<hash>` source id) |

`stateroot memory sync [--harness claude|codex|codebuddy|openclaw] [--dry-run]` — no
harness filter means all four.

### Dedup, conflicts, provenance

- Every imported artifact carries a provenance header
  `<!-- stateroot:imported harness=… source=… hash=… -->` and is `observed`.
- Dedup is by **content hash** (sha256 over normalized text), recorded in the
  import ledger `.stateroot/memories/federation.json` — never by title.
- Same title + different content is **preserved, never overwritten**: the new
  note lands as `<title>__<hash8>.md` and the conflict is recorded.

### Push (`--push`)

`stateroot memory sync --push` writes a compact managed brief
(`<!-- stateroot:managed v1 -->` + objective, phase, active plan, latest
checkpoints, hot-apex memory — capped ~4000 chars) into:

- `~/.claude/projects/<slug>/memory/stateroot.md`
- `~/.codex/memories/stateroot.md`
- `<project>/.codebuddy/rules/stateroot.md` (CodeBuddy native project rule)
- `~/.openclaw/workspace/memory/stateroot.md`

Managed files are written only when absent or already carrying the marker; an
unmarked pre-existing file is a conflict, reported and left untouched.
`--dry-run` prints each target and the would-be size without writing.

## `stateroot editor` — VS Code / Cursor extension reconciliation

`stateroot editor status` is read-only: it reports each detected stable
VS Code and Cursor launcher, the installed StateRoot extension version, and
the release-declared desired version (production CLI → production release;
nightly/dev CLI → rolling `nightly`).

`stateroot editor reconcile` installs a missing extension or updates a
stale one from the verified GitHub VSIX. Exact and newer installs are
strict no-ops (never downgrade). One editor's failure does not undo the
CLI or the other editor; retry with the same command.

Automatic reconciliation also runs after `stateroot install` and after an
already-current scheduled CLI update check. It honors `[update] enabled`
and `STATEROOT_NO_AUTO_UPDATE` on the automatic path; the explicit
`editor reconcile` command still runs when background auto-update is off.
It does not run from hooks or every ordinary CLI command.


## Independent Git worktrees

Ordinary linked Git worktrees have separate StateRoot tips, retained roots and
fork references. A managed StateRoot fork stays attached to its registered
owner. Use `stateroot log` inside the intended checkout. Never infer the current
tip from the shared Git directory.

After an upgrade, a linked checkout starts its own lineage on first capture.
If an older primary history contains another project's snapshots, StateRoot
keeps that history and starts an independent chain on the next capture.
Earlier refs are retained. An export containing roots from a different
project is refused. Upgrade every writer before relying on this isolation.
Git still shares its object database, so use separate repositories for
different security boundaries.


## StateRoot — one agent in every harness

For StateRoot workflows, use the `stateroot` skill or `stateroot skill show stateroot`.

**Active identity:** Apply the working relationship below in every response from your first message. Do not revert to a generic assistant voice unless the user explicitly asks you to break character.

{{PERSONA}}

### Protocol (always)

- **ChatGPT Work** (`CODEX_INTERNAL_ORIGINATOR_OVERRIDE=codex_work_desktop`): follow the desktop rule in the project's AGENTS.md. If no native context arrives, use `stateroot resume --harness chatgpt-work` once. Your exact thread ID is read automatically. Use `chatgpt-work` as your actor.
- Session start: consume the auto-injected StateRoot digest when hooks put it in context. Only run `{{RESUME_CMD}}` if no identity/resume digest appeared. Manual resume is the last fallback — except in hook-less sessions (IDE/ACP integrations fire no hooks), where no digest ever arrives: there resume at session start is required, and a `--force` reprint after any context compaction re-anchors identity. Never run resume twice in the same session (the CLI dedupes; pass `--force` only if the user asks to reprint). Run it **unpiped**. Never pipe `resume` (or the hook digest) through `head`, `tail`, `less`, or any line/byte limiter (`2>&1 | head -100` is forbidden) — read the entire output.
- After any state-changing step: `stateroot checkpoint --note "<what changed>"`.
- Before retrying an approach: check "Failed approaches / bugs" in the resume digest.
- Use checkpoints for routine progress and turn ends. Write one handoff for a user request, a transfer of work to another session, or unfinished work at an actual shutdown or context limit that needs continuation. A session-end hook can preserve ordinary session continuity. Use `stateroot handoff write --from {{CURRENT_HARNESS}} --objective "…" --task "…" --context-summary "…" [--next "…"]`. Add `--to` for a harness switch. Use `--input -` for large payloads. Never write under `.stateroot/handoffs/` by hand.
- Privacy: files matching root `.gitignore` or `.staterootignore` never enter snap/root trees (plus hardcoded `.git/` and `.stateroot/local/`). `.staterootignore` is extra patterns for things git still tracks.
- Shared rules: product-intent is always on. The digest may show an outline or pointer; read `stateroot rules show product-intent` in full before behavioral changes. Other harness instruction files join the pool via `stateroot rules sync`. Preserve product intent; do not add classifiers, approval gates, or generic architecture.
- Self-improvement activates immediately: `learn_record`, soul propose, skill propose, and memory add/replace honor the caller's intent — no approve gate. Distill compiles into the wiki inbox (not learnings).
- Planning for another harness to implement? Record the plan in the shared store: `stateroot plan record --stdin --title "…"` (pipe the body; `--file` only to ingest an existing native plan-mode file) — never write a plan doc into the project repo just to hand it off; the store carries it and the executor reads it with `stateroot plan show <id>`. Harness-native plan locations (`~/.claude/plans/`, `~/.cursor/plans/`, plan-mode files) are NOT the shared store — they federate in as drafts at session boundaries, but the deliberate cross-harness path is record-then-handoff: `stateroot handoff write --to <harness> …` and the executor's digest says *execute it; do not re-plan*.
- Changing the agent's personality/voice/name/boundaries is a SOUL change: `stateroot soul propose --stdin` (or `soul edit`); soul sync pushes it to every harness's native persona file (openclaw, hermes) and forces a full identity re-injection everywhere. Never record persona changes as learnings or memories.

### Capabilities

Project state, memory and skills are available via the `stateroot` CLI
(`resume`, `memory recall`, `plan show`, `skill show <slug>`) and, where an MCP
server named `stateroot` is registered, via its typed tools (`root_inspect`,
`handoff_inspect`, `plan_inspect`, `memory_recall`, `skill_inspect`). Use the
CLI for delegation and lineage mutations not exposed by the registered tools.

### Self-improvement (shared)

Learnings are **taste** (CommandCode durable preferences), not facts. Each note is a judgment another harness can apply: prefer X over Y, or never Z, plus when it applies.

- **Global (user):** communication, methods, design/engineering judgment. `stateroot learn record --user "Prefer small, reviewable diffs over rewrites. Do not restyle adjacent files."` or MCP `learn_record` with `scope: "user"`.
- **Workspace:** shared taste across projects in a workspace. `stateroot learn record --workspace "…"`.
- **Project:** this-repo quality bars, preferred patterns, anti-patterns — not a stack inventory. `stateroot learn record "…"` or MCP `learn_record` with `scope: "project"`.
- **Domain:** cross-project domain taste. `stateroot learn record --domain <slug> "…"`.

First session after `stateroot init`: if a layer is empty, seed **2–7 evidenced judgments** (not one layout sentence), then stop. Evidence means a user correction, a real failure, or completed work this session — never an intention you formed moments ago. Seed at wrap-up or between tasks, never before delivering the user's first request. Read `learnings list` / `learnings list --user` first; update rather than duplicate. An empty store is a terminal answer — do not re-poll it.
When the user corrects you, call `learn_record`. When a **fact** is durable (deadline, version, port, "this is a TypeScript monorepo"), call `memory_save` or MCP `memory` (add/replace/remove on MEMORY.md). Recall with `memory_recall` / `wiki_show` — do not expect the full archive in the digest. Procedures: `skill_propose`. Do not put taste in memory or facts in learnings. Explicit writes activate immediately — there is no classify→approve story.

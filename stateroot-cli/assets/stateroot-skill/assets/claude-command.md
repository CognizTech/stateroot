---
description: Resume StateRoot project state and bind the stateroot protocol for this session
---

Prefer the auto-injected StateRoot digest from hooks when present. Only run `stateroot resume --harness claude` if no digest appeared. Manual resume is the last fallback — except in hook-less sessions (IDE/ACP integrations fire no hooks), where no digest ever arrives: there resume at session start is required, and `stateroot resume --force` after any context compaction re-anchors identity. Treat that **entire** output — current handoff, hot-apex memory, context pack — as the project state of record for this session. Do not run resume twice unless the user explicitly asks (`--force` reprints). Never pipe resume through `head`, `tail`, or any line limiter.

Then follow the stateroot skill protocol mechanically:

1. After every step that changes project state (files written, decisions made, milestones, blockers), run `stateroot checkpoint --note "<what changed and why>"`.
2. Before attempting a non-trivial approach, run `stateroot memory recall "failed approach <topic>"` and do not repeat recorded failures.
3. Lineage is automatic (checkpoints and turn ends snap real project-tree changes); run `stateroot snap` for explicit milestones; use `stateroot revert` / `stateroot fork` when lineage recovery or branching is needed.
3. Use checkpoints for routine progress and turn ends. Write one handoff for a user request, a transfer of work to another session, or unfinished work at an actual shutdown or context limit that needs continuation. A session-end hook can preserve ordinary session continuity. Use `stateroot handoff write --from claude --objective "…" --task "…" --context-summary "…" [--next "…"]`. Add `--to` for a harness switch. Use `--input -` for large payloads. Never write under `.stateroot/handoffs/` by hand.
3b. Planning for another harness to implement? Record the plan in the shared store, not only in claude's plan mode: `stateroot plan record --stdin --title "…"` (pipe the body; `--file` only to ingest an existing plan-mode file) — never write a plan doc into the project repo just to hand it off. Then hand off with `--to <harness>` — the executor's digest says *execute it; do not re-plan*, and reads the plan with `stateroot plan show <id>`.
3c. Personality/voice/name/boundary changes are soul changes, not learnings or memories: `stateroot soul propose --stdin` (or `soul edit`); soul sync pushes the new persona to every harness and forces a full identity re-injection.
4. Never edit files under `.stateroot/` directly — all state access goes through the CLI. The CLI is offline-safe and queues operations locally when the network is down.

import { SWITCH_PROMPTS } from "./setup";
import type { MergeAttempt } from "./mergeAttempt";
import { assignLanes, compactRails, renderRail } from "./lineageGraph";

const ESCAPES: Record<string, string> = {
  "&": "&amp;",
  "<": "&lt;",
  ">": "&gt;",
  '"': "&quot;",
  "'": "&#39;",
};

function esc(value: unknown): string {
  return String(value ?? "").replace(/[&<>"']/g, (c) => ESCAPES[c]);
}

/** Verbatim compatibility notice for a pre-contract CLI. Kept module-private:
 * an exported binding compiles to `exports.*` inside the functions below,
 * which are injected into the workbench script by source (see workbenchHtml)
 * and must reference only esc and STALE_INTEGRATION_CLI_MESSAGE. */
const STALE_INTEGRATION_CLI_MESSAGE =
  "This StateRoot CLI predates the integration contracts — update the CLI to use coordinated integration here.";

/** One compatibility notice for a CLI that predates the integration contracts.
 * Injected into the workbench script (see workbenchHtml), so it must stay
 * self-contained: only esc and STALE_INTEGRATION_CLI_MESSAGE are in scope. */
export function renderIntegrationCompat(stale: boolean): string {
  if (!stale) {
    return "";
  }
  return `<div class="card fail"><div>${esc(STALE_INTEGRATION_CLI_MESSAGE)}</div></div>`;
}

/** Evidence block for the last prepared merge attempt. Display-only: every
 * command is handed to the coordinating agent, never run from a button.
 * Injected into the workbench script (see workbenchHtml), so it must stay
 * self-contained: only esc is in scope. */
export function renderAttemptBlock(
  attempt?: MergeAttempt,
  statusUnavailable = false,
  verificationSupport?: boolean
): string {
  if (!attempt) {
    return "";
  }
  const state = attempt.state;
  const label = { ready: "Prepared for review", attention: "Changes need reconciliation", staged: "Candidate staged" }[state];
  if (!label) return '<div class="card"><div>Merge details unavailable</div><div class="muted">Reinspect this preparation with the CLI.</div></div>';
  const commandRow = (command: string) =>
    `<div class="row cmd-row"><code class="cmd">${esc(command)}</code><button class="secondary" data-act="copyCmd" data-cmd="${esc(command)}">Copy</button></div>`;
  const forks = (attempt.forks || []).map((fork) => fork.name);
  const meta = [
    esc(attempt.id),
    forks.length ? `${forks.length} fork${forks.length === 1 ? "" : "s"}: ${esc(forks.join(", "))}` : "",
  ]
    .filter(Boolean)
    .join(" · ");
  const folded = (attempt.folded_forks || []).map((fork) => esc(fork.name)).join(", ");
  const pending = (attempt.pending_forks || []).map((fork) => esc(fork.name)).join(", ");
  const conflicts = attempt.conflicts || [];
  const publicationBlockers = attempt.publication_blockers || [];
  const conflictsBlock = conflicts.length
    ? `<div class="kicker">Conflicts (${conflicts.length})</div>` +
      conflicts
        .map(
          (conflict) =>
            `<div class="conflict-row"><code>${esc(conflict.path)}</code> <span class="muted">${esc(conflict.fork)} · ${esc(conflict.kind || "other")}</span></div>`
        )
        .join("")
    : "";
  const publicationBlock = publicationBlockers.length
    ? `<div class="kicker">Publication blockers</div>` +
      publicationBlockers.map((path) => `<div class="conflict-row"><code>${esc(path)}</code></div>`).join("")
    : "";
  let handoff = "";
  if (statusUnavailable) {
    handoff = '<div class="warning" role="status">Current merge status unavailable. Showing the saved attempt. See StateRoot Output for details.</div>';
  } else if (state === "attention") {
    const worktree = attempt.worktree
      ? `<div class="muted">Reconciliation worktree</div>${commandRow(attempt.worktree)}`
      : "";
    handoff =
      `<div class="kicker">Reconciliation handoff</div>` +
      worktree +
      commandRow(`stateroot merge --status ${attempt.id} --json`) +
      commandRow(`stateroot merge --stage ${attempt.id}`) +
      (publicationBlockers.length ? "" : commandRow(`stateroot merge --continue ${attempt.id} --evidence "<tests run>"`)) +
      commandRow(`stateroot merge --abort ${attempt.id}`) +
      `<div class="muted">Use --evidence for authored review. Stage the candidate to see the verification options supported by your CLI.</div>` +
      `<div class="muted">Hand these to the coordinating agent — this panel never runs them and never chooses resolutions.</div>`;
  } else if (state === "staged") {
    const staged =
      `<div class="kicker">Final checks</div><div class="muted">The candidate is staged; this is not evidence that source checks passed. Check the candidate workspace, then restage any new verification records before continuing.</div>` +
      (attempt.worktree ? commandRow(attempt.worktree) : "") +
      (attempt.staged_tree ? `<details><summary>Saved candidate details</summary><code>${esc(attempt.staged_tree)}</code></details>` : "") +
      commandRow(`stateroot merge --stage ${attempt.id}`);
    if (verificationSupport === true) {
      handoff =
        staged +
        `<div class="kicker">Optional machine verification</div>` +
        `<div class="muted">In the candidate, run <code>stateroot plan verify &lt;plan-id&gt; -- &lt;check command&gt;</code>. Keep the <code>v_…</code> ID. Stage again to seal the verification metadata from the owning project. Run checks again if source changes. <code>--evidence</code> records your review separately.</div>` +
        commandRow(`stateroot merge --continue ${attempt.id} --verification <ID> --evidence "<checks and review>"`) +
        `<div class="muted">To publish with your review alone, use this command.</div>` +
        commandRow(`stateroot merge --continue ${attempt.id} --evidence "<checks and review>"`);
    } else {
      handoff =
        staged +
        `<div class="kicker">Authored review</div>` +
        `<div class="muted">${verificationSupport === false ? "This installed CLI does not support attaching a machine-observed command receipt to a merge." : "Machine merge verification could not be confirmed for the installed CLI."} Keep the existing authored workflow or update the CLI. <code>--evidence</code> records your review. It does not attach a command receipt.</div>` +
        commandRow(`stateroot merge --continue ${attempt.id} --evidence "<checks and review>"`);
    }
  } else {
    handoff =
      `<div class="kicker">Review the prepared work</div>` +
      commandRow(`stateroot merge --stage ${attempt.id}`) +
      commandRow(`stateroot merge --continue ${attempt.id}`) +
      `<div class="muted">Preparation found no conflicts. The coordinator reviews the work and can stage a candidate for checks before publication. This panel never chooses source resolutions or publishes work.</div>`;
  }
  return (
    `<div class="card attempt"><div class="row"><span class="badge ${statusUnavailable ? "" : state}">${esc(statusUnavailable ? "Saved attempt" : label)}</span><span class="muted">${meta}</span><button class="secondary" data-act="recheckMerge">Recheck status</button></div>` +
    (folded ? `<div class="muted">folded: ${folded}</div>` : "") +
    (pending ? `<div class="muted">pending: ${pending}</div>` : "") +
    conflictsBlock +
    publicationBlock +
    handoff +
    `</div>`
  );
}

export function nonce(): string {
  const chars = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
  let out = "";
  for (let i = 0; i < 32; i++) {
    out += chars.charAt(Math.floor(Math.random() * chars.length));
  }
  return out;
}

const CSS = `
:root { color-scheme: light dark; }
* { box-sizing: border-box; }
html, body {
  margin: 0;
  padding: 0;
  height: 100%;
}
body {
  font-family: var(--vscode-font-family);
  font-size: var(--vscode-font-size);
  color: var(--vscode-foreground);
  background: var(--vscode-editor-background);
  line-height: 1.4;
}
button, select, input {
  font: inherit;
  color: inherit;
}
button {
  background: var(--vscode-button-background);
  color: var(--vscode-button-foreground);
  border: none;
  padding: 4px 10px;
  cursor: pointer;
}
button:hover { background: var(--vscode-button-hoverBackground); }
button.secondary {
  background: var(--vscode-button-secondaryBackground);
  color: var(--vscode-button-secondaryForeground);
}
button.link, button.tab {
  background: transparent;
  color: var(--vscode-foreground);
  padding: 4px 8px;
}
button.tab.active {
  border-bottom: 2px solid var(--vscode-focusBorder);
  font-weight: 600;
}
button.chip {
  background: var(--vscode-button-secondaryBackground);
  color: var(--vscode-button-secondaryForeground);
  margin: 0 4px 4px 0;
}
button.chip.selected {
  background: var(--vscode-button-background);
  color: var(--vscode-button-foreground);
}
button.danger { background: var(--vscode-inputValidation-errorBackground); }
.muted { color: var(--vscode-descriptionForeground); }
.kicker { font-size: 11px; letter-spacing: 0.04em; text-transform: uppercase; color: var(--vscode-descriptionForeground); }
.row { display: flex; gap: 8px; align-items: center; flex-wrap: wrap; }
.col { display: flex; flex-direction: column; gap: 8px; }
.split { display: grid; grid-template-columns: 240px 1fr; min-height: 0; height: 100%; gap: 12px; }
@media (max-width: 640px) { .split { grid-template-columns: 1fr; height: auto; } }
.list { overflow: auto; border-right: 1px solid var(--vscode-widget-border); padding-right: 8px; min-height: 0; }
.item {
  display: block; width: 100%; text-align: left;
  background: transparent; color: inherit; padding: 8px;
  border-left: 2px solid transparent;
}
.item:hover { background: var(--vscode-list-hoverBackground); }
.item.active { border-left-color: var(--vscode-focusBorder); background: var(--vscode-list-activeSelectionBackground); color: var(--vscode-list-activeSelectionForeground); }
.card {
  border: 1px solid var(--vscode-widget-border);
  padding: 10px 12px;
  margin-bottom: 8px;
}
.card.fail { border-left: 2px solid var(--vscode-diffEditor-removedTextBackground, var(--vscode-errorForeground)); }
.warning { color: var(--vscode-editorWarning-foreground); }
.pad { padding: 10px 12px; }
.workbench {
  display: flex;
  flex-direction: column;
  height: 100%;
  min-height: 0;
  overflow: hidden;
}
.tabs {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
  flex: 0 0 auto;
  position: sticky;
  top: 0;
  z-index: 5;
  padding: 10px 12px 0;
  margin: 0;
  background: var(--vscode-editor-background);
  border-bottom: 1px solid var(--vscode-widget-border);
}
.panel {
  flex: 1 1 auto;
  min-height: 0;
  overflow: auto;
  padding: 12px;
}
.pre {
  white-space: pre-wrap; font-family: var(--vscode-editor-font-family);
  font-size: 12px; margin: 0;
  color: var(--vscode-foreground);
}
.count { font-variant-numeric: tabular-nums; }
.work-tree { min-width: 0; overflow-x: hidden; }
.work-summary { display: flex; flex-wrap: wrap; gap: 5px 14px; margin: 8px 0 12px; font-variant-numeric: tabular-nums; }
.work-tree { margin-bottom: 14px; }
.tree-header { font-weight: 600; }
.tree-header .muted { font-size: 12px; font-weight: 400; }
.tree-state { font-size: 12px; color: var(--vscode-descriptionForeground); }
.tree-state::before { content: ""; display: inline-block; width: 7px; height: 7px; margin: 0 5px 1px 0; border-radius: 50%; background: currentColor; }
.tree-state.running { color: var(--vscode-charts-blue, var(--vscode-focusBorder)); }
.tree-state.failed { color: var(--vscode-errorForeground); }
.tree-state.completed { color: var(--vscode-testing-iconPassed, var(--vscode-charts-green)); }
.tree-state.uncertain { color: var(--vscode-editorWarning-foreground); }
.tree-info { margin: 3px 0; }
.tree-info summary, .tree-sessions summary { cursor: pointer; }
.tree-info[open] summary { margin-bottom: 6px; }
.tree-info div { margin: 2px 0; }
.tree-sessions { margin: 12px 0; overflow-wrap: anywhere; }
.tree-sessions summary { margin-bottom: 6px; }
.tree-kids .tree-kids .tree-kids .tree-kids .tree-kids .tree-kids { padding-left: 0; margin-left: 0; border: 0; }
.tree-kids .tree-kids .tree-kids .tree-kids .tree-kids .tree-kids > .tree-node::before { display: none; }
.tree-node { min-width: 0; }
.tree-row { display: flex; align-items: flex-start; gap: 6px; min-width: 0; padding: 9px 0; }
.tree-toggle {
  flex: 0 0 18px;
  width: 18px;
  height: 18px;
  padding: 0;
  margin-top: 1px;
  background: transparent;
  color: var(--vscode-foreground);
  border: 1px solid var(--vscode-widget-border);
  line-height: 16px;
}
.tree-toggle.spacer { border-color: transparent; }
.tree-body { flex: 1 1 auto; min-width: 0; overflow-wrap: anywhere; }
.tree-kids {
  margin-left: 8px;
  padding-left: 12px;
  border-left: 1px solid var(--vscode-widget-border);
  min-width: 0;
}
.tree-node > .tree-kids > .tree-node { position: relative; }
.tree-node > .tree-kids > .tree-node::before {
  content: "";
  position: absolute;
  left: -12px;
  top: 18px;
  width: 12px;
  border-top: 1px solid var(--vscode-widget-border);
}
.tree-node.historical > .tree-row { opacity: 0.92; }
.tree-node > .tree-row:hover { background: var(--vscode-list-hoverBackground); }
.tree-actions { margin-top: 4px; }
.tree-actions button { padding: 2px 8px; }
.tree-meta { font-size: 12px; }
.tree-id { font-family: var(--vscode-editor-font-family); font-size: 11px; }
.todo {
  display: flex;
  gap: 8px;
  align-items: flex-start;
  margin: 4px 0;
}
.todo .mark { font-family: var(--vscode-editor-font-family); min-width: 1.6em; }
.todo.completed { color: var(--vscode-descriptionForeground); }
.need {
  display: flex;
  flex-direction: column;
  gap: 2px;
  margin-bottom: 4px;
}
button.dismiss {
  background: transparent;
  color: var(--vscode-descriptionForeground);
  padding: 2px 8px;
  align-self: flex-start;
}
.badge {
  display: inline-block;
  padding: 0 6px;
  border: 1px solid var(--vscode-widget-border);
  border-radius: 3px;
  font-size: 11px;
  letter-spacing: 0.04em;
  text-transform: uppercase;
}
.badge.attention {
  color: var(--vscode-editorWarning-foreground);
  border-color: var(--vscode-editorWarning-foreground);
}
.badge.ready {
  color: var(--vscode-testing-iconPassed);
  border-color: var(--vscode-testing-iconPassed);
}
.cmd {
  font-family: var(--vscode-editor-font-family);
  font-size: 12px;
  word-break: break-all;
}
.cmd-row { align-items: center; margin: 4px 0; }
.conflict-row { margin: 2px 0; }
.attempt .kicker { margin-top: 8px; }
.rail-row { display: flex; align-items: stretch; gap: 8px; }
.lineage-split { grid-template-columns: minmax(0, 1fr) minmax(0, 1fr); }
.lineage-browser { display: flex; flex-direction: column; min-width: 0; min-height: 0; }
.lineage-list { min-width: 0; min-height: 0; flex: 1 1 auto; container-type: inline-size; }
.lineage-pagination { flex: 0 0 auto; padding: 6px 0; }
.lineage-pagination button:disabled { opacity: 0.5; cursor: default; }
.lineage-split > .col { min-width: 0; overflow-wrap: anywhere; }
@media (max-width: 800px) { .lineage-split { grid-template-columns: minmax(0, 1fr); height: auto; } }
.rail {
  position: relative;
  display: flex;
  align-self: stretch;
  flex: 0 0 auto;
  margin: -8px 0;
  min-height: 26px;
}
.rail .lane-line { position: absolute; top: 0; bottom: 0; width: 2px; transform: translateX(-1px); }
.rail svg {
  position: absolute;
  left: 0;
  top: 0;
  overflow: visible;
  display: block;
}
.rail .node { cursor: pointer; }
.rail-connectors path { vector-effect: non-scaling-stroke; }
.rail-tip { display: block; overflow-wrap: anywhere; }
.rail-row .row-main { flex: 1 1 auto; min-width: 0; padding: 8px 0; }
.lineage-list .row-main { overflow-wrap: anywhere; }
`;

function shell(nonceVal: string, body: string, script: string): string {
  return `<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="UTF-8" />
  <meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; script-src 'nonce-${nonceVal}';" />
  <style>${CSS}</style>
</head>
<body>
${body}
<script nonce="${nonceVal}">${script}</script>
</body>
</html>`;
}

export function glanceHtml(nonceVal: string): string {
  const body = `
<div class="pad col" id="app">
  <div class="card">
    <strong id="setup-title">Checking setup…</strong>
    <div id="setup-detail" class="muted"></div>
    <div id="setup-integrations" class="muted"></div>
    <button id="retry-setup" hidden>Retry setup</button>
  </div>
  <details id="switch-guide" class="card">
    <summary>Your first agent switch</summary>
    <p>Initialize this project, then start a fresh agent session here. Work normally; your agents manage StateRoot.</p>
    <p>1. In your current agent: <button class="secondary" data-prompt="0">Copy start prompt</button></p>
    <p>2. Before switching: <button class="secondary" data-prompt="1">Copy handoff prompt</button></p>
    <p>3. Open another agent in the same project: <button class="secondary" data-prompt="2">Copy continue prompt</button></p>
    <button class="link" id="watch-demo">Watch the demo</button>
  </details>
  <div class="kicker">Now</div>
  <div id="continuity" class="muted"></div>
  <div id="now">No project</div>
  <div class="kicker">Needs you <span class="count" id="need-count">0</span></div>
  <div id="needs"></div>
  <div class="kicker">Active work <span class="count" id="work-count">0</span></div>
  <div id="work" class="muted">—</div>
  <div class="kicker">Todos <span class="count" id="todo-count">0</span></div>
  <div id="todos"></div>
  <div class="kicker">Learnings <span class="count" id="learn-count">0</span></div>
  <div id="learnings"></div>
  <div class="kicker">Memory <span class="count" id="memory-count">0</span></div>
  <div id="memory"></div>
  <div class="kicker">Lineage <span class="count" id="lineage-count">0</span></div>
  <div id="lineage" class="muted">—</div>
  <div id="empty"></div>
</div>`;
  const script = `
const vscode = acquireVsCodeApi();
const prompts = ${JSON.stringify(SWITCH_PROMPTS)};
document.getElementById('retry-setup').onclick = () => vscode.postMessage({ type: 'retrySetup' });
document.getElementById('watch-demo').onclick = () => vscode.postMessage({ type: 'demo' });
document.querySelectorAll('[data-prompt]').forEach(button => {
  const index = Number(button.dataset.prompt);
  button.title = prompts[index];
  button.onclick = () => vscode.postMessage({ type: 'copySwitchPrompt', index });
});
let guideInitialized = false;
window.addEventListener('message', (e) => render(e.data));
vscode.postMessage({ type: 'ready' });
function el(html) { const d = document.createElement('div'); d.innerHTML = html; return d.firstElementChild; }
function esc(s) { return String(s ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c])); }
function relTime(value) {
  const ms = Date.now() - Date.parse(value || '');
  if (!Number.isFinite(ms) || ms < 0) return value || '';
  const minutes = Math.floor(ms / 60000);
  if (minutes < 1) return 'just now';
  if (minutes < 60) return minutes + 'm ago';
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return hours + 'h ago';
  return Math.floor(hours / 24) + 'd ago';
}
function todoMark(status) {
  if (status === 'completed') return '[x]';
  if (status === 'in_progress') return '[~]';
  return '[ ]';
}
function harnessName(id) {
  if (id === 'kimi-code') return 'kimi';
  if (id === 'claude-code') return 'claude';
  return id || '?';
}
function clip(s, n) {
  const text = String(s || '').trim();
  if (text.length <= n) return text;
  return text.slice(0, n - 1) + '…';
}
function lineageMeta(root) {
  const bits = [];
  if (root.created_by_harness) bits.push(harnessName(root.created_by_harness));
  if (root.created_at) bits.push(relTime(root.created_at));
  if (typeof root.files_pinned === 'number') bits.push(root.files_pinned + ' files');
  const parent = root.parents && root.parents[0];
  if (parent) bits.push('from ' + String(parent).slice(0, 12));
  return bits.join(' · ');
}
function render(state) {
  if (!state) return;
  const setup = state.setup;
  if (setup) {
    document.getElementById('setup-title').textContent = setup.phase === 'ready'
      ? (setup.configured && !setup.configured.length ? 'CLI ready — connect an agent'
        : state.initialized ? 'Ready to work with your agents' : 'CLI ready — initialize this project')
      : setup.phase === 'error' ? 'Setup needs attention' : setup.detail;
    document.getElementById('setup-detail').textContent = setup.phase === 'error' ? setup.detail : setup.version || '';
    document.getElementById('setup-integrations').textContent = setup.configured
      ? (setup.configured.length ? 'Configured: ' + setup.configured.join(', ') + '. Activity below confirms actual use.'
        : 'No agents detected. Install your agent, then retry setup.') : '';
    document.getElementById('retry-setup').hidden = setup.phase !== 'error' && !(setup.configured && !setup.configured.length);
  }
  if (!guideInitialized) {
    document.getElementById('switch-guide').open = !state.initialized || state.emptyProject;
    guideInitialized = true;
  }
  const nowActivity = state.now || {};
  const activity = nowActivity.latest;
  const handoffIsLatest = nowActivity.writtenAt && (!activity || Date.parse(nowActivity.writtenAt) >= Date.parse(activity.ts));
  document.getElementById('continuity').textContent = handoffIsLatest
    ? harnessName(nowActivity.writtenBy || 'An agent') + ' saved a handoff · ' + relTime(nowActivity.writtenAt)
    : activity ? harnessName(activity.harness || 'An agent') + ' recorded ' + (activity.kind || 'activity') + ' · ' + relTime(activity.ts)
    : state.initialized ? 'Waiting for your first agent activity. Start a fresh session in this project.' : '';
  if (!state.initialized) {
    document.getElementById('now').textContent = 'No StateRoot project in this workspace.';
    document.getElementById('needs').innerHTML = '';
    document.getElementById('need-count').textContent = '0';
    document.getElementById('work').textContent = '—';
    document.getElementById('work-count').textContent = '0';
    document.getElementById('todos').innerHTML = '';
    document.getElementById('todo-count').textContent = '0';
    document.getElementById('learnings').innerHTML = '';
    document.getElementById('learn-count').textContent = '0';
    document.getElementById('memory').innerHTML = '';
    document.getElementById('memory-count').textContent = '0';
    document.getElementById('lineage').textContent = '—';
    document.getElementById('lineage-count').textContent = '0';
    document.getElementById('empty').innerHTML = '<button id="init">Initialize</button>';
    document.getElementById('init').onclick = () => vscode.postMessage({ type: 'init' });
    return;
  }
  document.getElementById('empty').innerHTML = '';
  const workRows = (state.work || []).filter(card => card.phase !== 'merged');
  const running = workRows.filter(card => card.phase === 'running').length;
  const ready = workRows.filter(card => card.phase === 'ready').length;
  document.getElementById('work-count').textContent = String(workRows.length);
  document.getElementById('work').innerHTML = workRows.length
    ? '<div class="muted">' + workRows.length + ' lineages · ' + running + ' running · ' + ready + ' ready</div>' + workRows.map(card =>
      '<button class="item" data-fork="' + esc(card.fork.name) + '"><div><code>' + esc(card.fork.name) + '</code> · ' + esc(card.phase) + '</div><div class="muted">' + esc(card.fork.plan || '') + '</div></button>'
    ).join('')
    : '<div class="muted">No active parallel work.</div>';
  document.querySelectorAll('[data-fork]').forEach(button => button.onclick = () => vscode.postMessage({ type: 'openWorkbench', tab: 'work' }));
  const now = state.now || {};
  const nowButton = document.createElement('button');
  nowButton.className = 'item';
  nowButton.innerHTML =
    '<div><strong>' + esc(now.objective || '—') + '</strong></div>' +
    (now.task ? '<div>' + esc(now.task) + '</div>' : '') +
    (now.nextActions || []).map(action => '<div class="muted">• ' + esc(action) + '</div>').join('') +
    (now.writtenBy || now.writtenAt ? '<div class="muted">written by ' + esc(now.writtenBy || '?') + (now.writtenAt ? ' · ' + esc(relTime(now.writtenAt)) : '') + '</div>' : '') +
    (now.latest ? '<div class="muted">' + esc(now.latest.harness || '?') + ' · ' + esc(now.latest.kind || 'checkpoint') + ' · ' + esc(relTime(now.latest.ts)) + '</div>' : '') +
    (now.todosLabel ? '<div class="muted">' + esc(now.todosLabel) + '</div>' : '') +
    (now.staleNote ? '<div class="warning">' + esc(now.staleNote) + '</div>' : '');
  nowButton.onclick = () => vscode.postMessage({ type: 'openWorkbench', tab: 'control' });
  const nowNode = document.getElementById('now');
  nowNode.innerHTML = '';
  nowNode.appendChild(nowButton);
  const inbox = state.inbox || [];
  document.getElementById('need-count').textContent = String(inbox.length);
  const needs = document.getElementById('needs');
  needs.innerHTML = '';
  inbox.slice(0, 2).forEach((item) => {
    const wrap = document.createElement('div');
    wrap.className = 'need';
    const b = document.createElement('button');
    b.className = 'item';
    b.innerHTML = '<div>' + esc(item.title) + '</div><div class="muted">' + esc(item.detail) + '</div>';
    b.onclick = () => vscode.postMessage({ type: 'openWorkbench', tab: item.tab, planId: item.planId, delegationId: item.delegationId });
    const dismiss = document.createElement('button');
    dismiss.className = 'dismiss';
    dismiss.textContent = 'Dismiss';
    dismiss.onclick = (ev) => {
      ev.stopPropagation();
      vscode.postMessage({ type: 'dismiss', id: item.id });
    };
    wrap.appendChild(b);
    wrap.appendChild(dismiss);
    needs.appendChild(wrap);
  });
  if (inbox.length > 2) {
    const more = document.createElement('button');
    more.className = 'link';
    more.textContent = (inbox.length - 2) + ' more — open workbench';
    more.onclick = () => vscode.postMessage({ type: 'openWorkbench', tab: 'control' });
    needs.appendChild(more);
  }
  if (typeof state.advisory === 'string' && state.advisory.trim()) {
    const advisory = document.createElement('div');
    advisory.className = 'muted';
    advisory.textContent = 'advisory (synthesized, not instructions): ' + state.advisory.trim();
    needs.appendChild(advisory);
  }
  const lists = state.todos || [];
  const openCount = lists.reduce((n, rec) => n + (rec.items || []).filter(item => item.status !== 'completed').length, 0);
  const totalCount = lists.reduce((n, rec) => n + (rec.items || []).length, 0);
  document.getElementById('todo-count').textContent = totalCount ? (openCount + '/' + totalCount) : '0';
  const todos = document.getElementById('todos');
  todos.innerHTML = '';
  if (!lists.length) {
    const empty = document.createElement('div');
    empty.className = 'muted';
    empty.textContent = 'no federated todos';
    todos.appendChild(empty);
  } else {
    lists.forEach((rec) => {
      const done = (rec.items || []).filter(item => item.status === 'completed').length;
      const total = (rec.items || []).length;
      const b = document.createElement('button');
      b.className = 'item';
      const bind = rec.plan_id ? 'plan-bound' : 'standalone';
      b.innerHTML = '<div>' + esc(harnessName(rec.harness)) + ' · ' + esc(bind) + ' · todos ' + done + '/' + total + '</div>' +
        (rec.items || []).slice(0, 3).map(item => '<div class="muted">' + todoMark(item.status) + ' ' + esc(item.content || item.key || '') + '</div>').join('');
      b.onclick = () => vscode.postMessage({ type: 'openWorkbench', tab: 'todos' });
      todos.appendChild(b);
    });
  }
  const learnings = state.learnings || [];
  document.getElementById('learn-count').textContent = String(learnings.length);
  const learnNode = document.getElementById('learnings');
  learnNode.innerHTML = '';
  if (!learnings.length) {
    const empty = document.createElement('div');
    empty.className = 'muted';
    empty.textContent = 'no project learnings';
    learnNode.appendChild(empty);
  } else {
    learnings.slice(0, 3).forEach((row) => {
      const b = document.createElement('button');
      b.className = 'item';
      b.innerHTML = '<div>' + esc(row.statement) + '</div><div class="muted">' + esc(row.status) + ' · ' + esc(row.category) + '</div>';
      b.onclick = () => vscode.postMessage({ type: 'openWorkbench', tab: 'learnings', learningId: row.id });
      learnNode.appendChild(b);
    });
    if (learnings.length > 3) {
      const more = document.createElement('button');
      more.className = 'link';
      more.textContent = (learnings.length - 3) + ' more — open workbench';
      more.onclick = () => vscode.postMessage({ type: 'openWorkbench', tab: 'learnings' });
      learnNode.appendChild(more);
    }
  }
  const memory = state.memory || { entries: [] };
  const wikiPages = state.wikiPages || [];
  document.getElementById('memory-count').textContent = String((memory.entries || []).length);
  const memoryNode = document.getElementById('memory');
  memoryNode.innerHTML = '';
  if (!(memory.entries || []).length && !wikiPages.length) {
    const empty = document.createElement('div');
    empty.className = 'muted';
    empty.textContent = 'no project memory';
    memoryNode.appendChild(empty);
  } else {
    (memory.entries || []).slice(0, 3).forEach((entry) => {
      const b = document.createElement('button');
      b.className = 'item';
      b.innerHTML = '<div>' + esc(entry.preview || entry.text) + '</div><div class="muted">MEMORY.md · ' + entry.index + (entry.private ? ' · private' : '') + '</div>';
      b.onclick = () => vscode.postMessage({ type: 'openWorkbench', tab: 'memory', memoryIndex: entry.index });
      memoryNode.appendChild(b);
    });
    if ((memory.entries || []).length > 3) {
      const more = document.createElement('button');
      more.className = 'link';
      more.textContent = (memory.entries.length - 3) + ' more facts — open workbench';
      more.onclick = () => vscode.postMessage({ type: 'openWorkbench', tab: 'memory' });
      memoryNode.appendChild(more);
    } else if (wikiPages.length) {
      const more = document.createElement('button');
      more.className = 'link';
      more.textContent = wikiPages.length + ' wiki page' + (wikiPages.length === 1 ? '' : 's') + ' — open workbench';
      more.onclick = () => vscode.postMessage({ type: 'openWorkbench', tab: 'memory' });
      memoryNode.appendChild(more);
    }
  }
  const roots = state.roots || [];
  document.getElementById('lineage-count').textContent = String(roots.length);
  const lineage = document.getElementById('lineage');
  lineage.innerHTML = '';
  if (!roots.length) {
    const empty = document.createElement('div');
    empty.className = 'muted';
    empty.textContent = 'no roots yet';
    lineage.appendChild(empty);
  } else {
    const shown = roots.slice(0, 5);
    shown.forEach((root, index) => {
      const b = document.createElement('button');
      b.className = 'item';
      const hash = (root.id || '').slice(0, 12);
      const reason = clip(root.created_reason, 72);
      const meta = lineageMeta(root);
      b.innerHTML =
        '<div><code>' + esc(hash || '—') + '</code>' + (index === 0 ? ' <span class="muted">current</span>' : '') + '</div>' +
        (reason ? '<div>' + esc(reason) + '</div>' : '') +
        (meta ? '<div class="muted">' + esc(meta) + '</div>' : '');
      b.onclick = () => vscode.postMessage({ type: 'openWorkbench', tab: 'lineage', rootId: root.id });
      lineage.appendChild(b);
    });
    if (roots.length > shown.length) {
      const more = document.createElement('button');
      more.className = 'link';
      more.textContent = (roots.length - shown.length) + ' more — open workbench';
      more.onclick = () => vscode.postMessage({ type: 'openWorkbench', tab: 'lineage' });
      lineage.appendChild(more);
    }
  }
  if (inbox.length <= 2) {
    const open = document.createElement('button');
    open.className = 'secondary';
    open.textContent = 'Open workbench';
    open.onclick = () => vscode.postMessage({ type: 'openWorkbench', tab: 'control' });
    needs.appendChild(open);
  }
  if (state.emptyProject) {
    document.getElementById('empty').innerHTML =
      '<div class="row"><button id="handoff">Write first handoff</button><button class="secondary" id="checkpoint">Checkpoint</button></div>';
    document.getElementById('handoff').onclick = () => vscode.postMessage({ type: 'handoff' });
    document.getElementById('checkpoint').onclick = () => vscode.postMessage({ type: 'checkpoint' });
  }
}
`;
  return shell(nonceVal, body, script);
}

export function workbenchHtml(nonceVal: string): string {
  const body = `
<div class="workbench">
  <div class="tabs">
    <button class="tab" data-tab="control">Control</button>
    <button class="tab" data-tab="plans">Plans</button>
    <button class="tab" data-tab="todos">Todos</button>
    <button class="tab" data-tab="work">Work</button>
    <button class="tab" data-tab="learnings">Learnings</button>
    <button class="tab" data-tab="memory">Memory</button>
    <button class="tab" data-tab="intelligence">Intelligence</button>
    <button class="tab" data-tab="usage">Usage</button>
    <button class="tab" data-tab="lineage">Lineage</button>
  </div>
  <div class="panel" id="panel"></div>
</div>`;
  const script = `
const vscode = acquireVsCodeApi();
let state = Object.assign({ tab: 'control', harnesses: [] }, vscode.getState() || {});
function saveView() {
  vscode.setState({ tab: state.tab, selectedPlanId: state.selectedPlanId, projectPath: state.projectPath,
    lineageOffset: state.lineageOffset, lineageAnchor: state.lineageAnchor,
    workCollapsed: state.workCollapsed });
}
window.addEventListener('message', (e) => {
  const data = e.data || {};
  const projectChanged = data.initialized === false || (data.projectPath && state.projectPath && data.projectPath !== state.projectPath);
  const pageChanged = data.lineage && data.lineage.pagination &&
    data.lineage.pagination.offset !== (state.lineage && state.lineage.pagination && state.lineage.pagination.offset);
  if (projectChanged) { state.lineageOffset = 0; state.lineageAnchor = undefined; state.selectedHarness = undefined; state.workCollapsed = {}; }
  state = Object.assign(state, data);
  render(projectChanged || pageChanged);
  if (state.tab) saveView();
});
vscode.postMessage({ type: 'ready' });
document.querySelectorAll('.tab').forEach(btn => {
  btn.addEventListener('click', () => {
    const tab = btn.getAttribute('data-tab');
    state.tab = tab;
    saveView();
    vscode.postMessage({ type: 'openTab', tab: state.tab });
    render();
  });
});
document.getElementById('panel').addEventListener('click', (event) => {
  const target = event.target;
  const el = target && target.nodeType === 1 ? target : target && target.parentElement;
  const btn = el && el.closest('[data-act]');
  if (!btn) return;
  const act = btn.getAttribute('data-act');
  const id = btn.getAttribute('data-id');
  if (act === 'lineagePage') {
    if (btn.disabled || state.lineageLoading) return;
    const offset = Number(id);
    if (!Number.isSafeInteger(offset) || offset < 0) return;
    if (state.lineage && state.lineage.pagination) {
      vscode.postMessage({ type: 'lineagePage', offset });
    } else {
      state.lineageOffset = offset;
      state.lineageAnchor = undefined;
      render(true);
      saveView();
    }
  } else if (act === 'jump') {
    const item = (state.inbox || [])[Number(btn.getAttribute('data-i'))];
    if (!item) return;
    if (item.tab) state.tab = item.tab;
    if (item.planId) state.selectedPlanId = item.planId;
    saveView();
    vscode.postMessage({
      type: 'openTab',
      tab: item.tab,
      planId: item.planId,
      delegationId: item.delegationId,
      kind: item.kind
    });
    render();
  } else if (act === 'inspectBoundary') vscode.postMessage({ type: 'inspectBoundary', id });
  else if (act === 'selectPlan') { vscode.postMessage({ type: 'selectPlan', id }); }
  else if (act === 'pickHarness') { state.selectedHarness = id; render(); }
  else if (act === 'approve') vscode.postMessage({ type: 'approvePlan', id });
  else if (act === 'delegate' || act === 'delegateDepth') vscode.postMessage({ type: 'delegatePlan', id, harness: state.selectedHarness, customDepth: act === 'delegateDepth' });
  else if (act === 'openPlan') vscode.postMessage({ type: 'openPlan', id });
  else if (act === 'reassign') vscode.postMessage({ type: 'reassign', id });
  else if (act === 'toggleFork') vscode.postMessage({ type: 'toggleFork', id });
  else if (act === 'prepareMerge') vscode.postMessage({ type: 'prepareMerge' });
  else if (act === 'recheckMerge') vscode.postMessage({ type: 'recheckMerge' });
  else if (act === 'broadcast' || act === 'broadcastHistory') vscode.postMessage({ type: act });
  else if (act === 'inspectPeers') vscode.postMessage({ type: 'inspectPeers' });
  else if (act === 'cancelFork') vscode.postMessage({ type: 'cancelFork', id });
  else if (act === 'openWorktree') vscode.postMessage({ type: 'openWorktree', path: btn.getAttribute('data-path') });
  else if (act === 'copyCmd') vscode.postMessage({ type: 'copyCmd', text: btn.getAttribute('data-cmd') });
  else if (act === 'dismiss') vscode.postMessage({ type: 'dismiss', id });
  else if (act === 'obligationDone') vscode.postMessage({ type: 'obligationDone', id });
  else if (act === 'obligationSnooze') vscode.postMessage({ type: 'obligationSnooze', id });
  else if (act === 'planDoneEvidence') vscode.postMessage({ type: 'planDoneEvidence', id });
  else if (act === 'toggleWork') {
    const key = btn.getAttribute('data-id');
    if (!key) return;
    state.workCollapsed = Object.assign({}, state.workCollapsed);
    if (state.workCollapsed[key]) delete state.workCollapsed[key];
    else state.workCollapsed[key] = true;
    saveView();
    render();
  }
  else if (act === 'log') vscode.postMessage({ type: 'log', id });
  else if (act === 'showRoot') vscode.postMessage({ type: 'showRoot', id });
  else if (act === 'receipt' || act === 'fidelity') vscode.postMessage({ type: act, id });
  else if (act === 'openOriginal' || act === 'openSession' || act === 'openEvent') vscode.postMessage({ type: act, id });
  else if (act === 'selectRoot') vscode.postMessage({ type: 'selectRoot', id });
  else if (act === 'compare') vscode.postMessage({ type: 'compare' });
  else if (act === 'diff') vscode.postMessage({ type: 'diff' });
  else if (act === 'revert') vscode.postMessage({ type: 'revert' });
  else if (act === 'startParallel') vscode.postMessage({ type: 'startParallel' });
  else if (act === 'selectLearning') vscode.postMessage({ type: 'selectLearning', id });
  else if (act === 'addLearning') vscode.postMessage({ type: 'addLearning' });
  else if (act === 'editLearning') vscode.postMessage({ type: 'editLearning', id });
  else if (act === 'acceptLearning') vscode.postMessage({ type: 'acceptLearning', id });
  else if (act === 'rejectLearning') vscode.postMessage({ type: 'rejectLearning', id });
  else if (act === 'openLearning') vscode.postMessage({ type: 'openLearning', id });
  else if (act === 'selectMemory') vscode.postMessage({ type: 'selectMemory', index: Number(id) });
  else if (act === 'addMemory') vscode.postMessage({ type: 'addMemory' });
  else if (act === 'editMemory') vscode.postMessage({ type: 'editMemory', index: Number(id) });
  else if (act === 'removeMemory') vscode.postMessage({ type: 'removeMemory', index: Number(id) });
  else if (act === 'openMemoryFile') vscode.postMessage({ type: 'openMemoryFile' });
  else if (act === 'openWiki') vscode.postMessage({ type: 'openWiki', rel: id });
  else if (act === 'doctorHarness') vscode.postMessage({ type: 'doctorHarness', id });
  else if (act === 'refreshIntelligence') vscode.postMessage({ type: 'refreshIntelligence' });
});
function esc(s) { return String(s ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c])); }
const STALE_INTEGRATION_CLI_MESSAGE = ${JSON.stringify(STALE_INTEGRATION_CLI_MESSAGE)};
${renderIntegrationCompat.toString()}
${renderAttemptBlock.toString()}
${assignLanes.toString()}
${compactRails.toString()}
${renderRail.toString()}
function render(resetScroll = false) {
  document.querySelectorAll('.tab').forEach(btn => btn.classList.toggle('active', btn.getAttribute('data-tab') === state.tab));
  const panel = document.getElementById('panel');
  // Poll pushes re-render wholesale; preserve the scroll position of the
  // panel AND of the inner list scroller (the split views scroll there), so
  // reading the lineage list is never force-scrolled back to the top.
  const keepTop = panel.scrollTop;
  const keepLeft = panel.scrollLeft;
  const list = panel.querySelector('.list');
  const keepListTop = list ? list.scrollTop : 0;
  const keepListLeft = list ? list.scrollLeft : 0;
  if (state.tab === 'control') panel.innerHTML = control();
  else if (state.tab === 'plans') panel.innerHTML = plans();
  else if (state.tab === 'todos') panel.innerHTML = todos();
  else if (state.tab === 'work' || state.tab === 'crew') panel.innerHTML = work();
  else if (state.tab === 'learnings') panel.innerHTML = learningsPanel();
  else if (state.tab === 'memory') panel.innerHTML = memoryPanel();
  else if (state.tab === 'intelligence') panel.innerHTML = intelligencePanel();
  else if (state.tab === 'usage') panel.innerHTML = usagePanel();
  else panel.innerHTML = lineage();
  panel.scrollTop = resetScroll ? 0 : keepTop;
  panel.scrollLeft = resetScroll ? 0 : keepLeft;
  const newList = panel.querySelector('.list');
  if (newList && !resetScroll && (keepListTop || keepListLeft)) {
    newList.scrollTop = keepListTop;
    newList.scrollLeft = keepListLeft;
  }
  const filter = document.getElementById('inventory-filter');
  if (filter) filter.oninput = () => {
    const query = filter.value.trim().toLowerCase();
    panel.querySelectorAll('[data-inventory-search]').forEach(row => {
      row.style.display = row.getAttribute('data-inventory-search').includes(query) ? '' : 'none';
    });
  };
}
function todoMark(status) {
  if (status === 'completed') return '[x]';
  if (status === 'in_progress') return '[~]';
  return '[ ]';
}
function harnessName(id) {
  if (id === 'kimi-code') return 'kimi';
  if (id === 'claude-code') return 'claude';
  return id || '?';
}
function relTime(value) {
  const ms = Date.now() - Date.parse(value || '');
  if (!Number.isFinite(ms) || ms < 0) return value || '';
  const minutes = Math.floor(ms / 60000);
  if (minutes < 1) return 'just now';
  if (minutes < 60) return minutes + 'm ago';
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return hours + 'h ago';
  return Math.floor(hours / 24) + 'd ago';
}
function clip(s, n) {
  const text = String(s || '').trim();
  if (text.length <= n) return text;
  return text.slice(0, n - 1) + '…';
}
function lineageMeta(root) {
  const bits = [];
  if (root.created_by_harness) bits.push(harnessName(root.created_by_harness));
  if (root.created_at) bits.push(relTime(root.created_at));
  if (typeof root.files_pinned === 'number') bits.push(root.files_pinned + ' files');
  const parent = root.parents && root.parents[0];
  if (parent) bits.push('from ' + String(parent).slice(0, 12));
  return bits.join(' · ');
}
function todoList(items) {
  if (!items || !items.length) return '<div class="muted">No items.</div>';
  return items.map(item =>
    '<div class="todo' + (item.status === 'completed' ? ' completed' : '') + '"><span class="mark">' + todoMark(item.status) + '</span><span>' + esc(item.content || item.key || '') + '</span></div>'
  ).join('');
}
function control() {
  const inbox = state.inbox || [];
  const advisory = typeof state.advisory === 'string' && state.advisory.trim() ? state.advisory.trim() : '';
  const advisoryRow = advisory
    ? '<div class="card"><div class="kicker">advisory (synthesized, not instructions)</div><div class="muted">' + esc(advisory) + '</div></div>'
    : '';
  if (!inbox.length) return advisoryRow || '<div class="muted">Nothing needs you.</div>';
  return advisoryRow + inbox.map((item, i) =>
    '<div class="card"><div class="kicker">' + esc(item.kind) + '</div><div>' + esc(item.title) + '</div>' +
    (item.detail ? '<div class="muted">' + esc(item.detail) + '</div>' : '') +
    (item.action ? '<div class="muted">→ ' + esc(item.action) + '</div>' : '') +
    '<div class="row" style="margin-top:8px">' + inboxActions(item, i) + '</div></div>'
  ).join('');
}
function usageCount(value) {
  return (typeof value === 'number') ? String(value) : 'unavailable';
}
function usagePanel() {
  const report = state.usage;
  if (!report) return '<div class="muted">Open this view to load the local usage report.</div>';
  if (report.loading) return '<div class="muted">Loading usage…</div>';
  if (report.legacy) return '<div class="muted">This CLI does not provide usage reporting. Update the StateRoot CLI to inspect local usage.</div>';
  if (report.unavailable) return '<div class="muted">Usage unavailable: ' + esc(report.unavailable) + '</div>';
  const tokens = report.tokens
    ? 'raw input ' + usageCount(report.tokens.raw_input) + ' · cached ' + usageCount(report.tokens.cached_input) + ' · uncached ' + usageCount(report.tokens.uncached_input) + ' · output ' + usageCount(report.tokens.output)
    : 'unavailable';
  const notes = (report.coverage && report.coverage.notes || []).map(note => '<div class="muted">' + esc(note) + '</div>').join('');
  const rows = (report.sessions || []).map(row => {
    const tokenLabel = row.tokens
      ? 'in ' + usageCount(row.tokens.raw_input) + ' · cached ' + usageCount(row.tokens.cached_input) + ' · out ' + usageCount(row.tokens.output)
      : esc(row.token_coverage || 'unavailable');
    return '<div class="card"><div class="kicker">' + esc(row.harness) + ' · ' + esc(row.session) + '</div><div>' + tokenLabel + '</div><div class="muted">human ' + usageCount(row.turns && row.turns.human) + ' · peer ' + usageCount(row.turns && row.turns.peer) + ' · model calls ' + usageCount(row.turns && row.turns.model_calls) + '</div></div>';
  }).join('') || '<div class="muted">No attributable sessions in this page.</div>';
  const price = report.price ? '<div class="muted">Price uses explicit rates only: ' + esc(String(report.price.currency_units)) + ' (' + esc(report.price.basis) + ')</div>' : '<div class="muted">Price omitted — no estimated billing without explicit rates.</div>';
  return '<div class="kicker">Coverage</div><div>' + esc(report.coverage.state) + ' · tokens ' + esc(report.coverage.tokens) + ' · turns ' + esc(report.coverage.turns) + ' · coordination ' + esc(report.coverage.coordination) + '</div>' + notes +
    '<div class="kicker">Tokens</div><div>' + tokens + '</div>' +
    '<div class="kicker">Turns</div><div>human ' + usageCount(report.turns && report.turns.human) + ' · peer ' + usageCount(report.turns && report.turns.peer) + ' · unknown ' + usageCount(report.turns && report.turns.unknown) + ' · model calls ' + usageCount(report.turns && report.turns.model_calls) + '</div>' +
    '<div class="kicker">Coordination</div><div>messages ' + usageCount(report.coordination && report.coordination.messages) + ' · wake requests ' + usageCount(report.coordination && report.coordination.wake_requests) + ' · native acceptances ' + usageCount(report.coordination && report.coordination.native_acceptances) + ' · presentations ' + usageCount(report.coordination && report.coordination.presentations) + '</div>' +
    price +
    '<div class="kicker">Sessions ' + esc(String((report.page && report.page.total) || 0)) + '</div>' + rows +
    '<div class="muted">Loaded on demand. Counts stay unlabeled rather than invented as zero.</div>';
}
function intelligencePanel() {
  const inventory = state.intelligence;
  if (!inventory) return '<div class="muted">Open this view to inspect the current CLI inventory.</div>';
  const source = (key) => {
    const item = (inventory.sources || {})[key];
    return item && item.state === 'ready' ? '' : '<div class="muted">' + esc(key) + ': unavailable' + (item && item.detail ? ' · ' + esc(item.detail) : '') + '</div>';
  };
  const empty = (key, label) => (inventory.sources || {})[key]?.state === 'ready'
    ? '<div class="muted">No ' + esc(label) + ' reported.</div>' : '';
  const search = value => esc(String(value).toLowerCase());
  const skills = (inventory.skills || []).map(row => {
    const compatible = row.compatible === true ? 'compatible' : row.compatible === false ? 'unavailable: ' + (row.compatibilityReasons || []).join('; ') : 'compatibility unknown';
    const route = row.nativeRoute ? ' · native route: ' + esc(row.nativeRoute) : '';
    return '<div class="card" data-inventory-search="' + search([row.slug,row.origin,row.scope,row.lifecycle,row.path].join(' ')) + '"><div>' + esc(row.slug) + '</div><div class="muted">' + esc(row.scope) + ' · ' + esc(row.lifecycle) + ' · origin ' + esc(row.origin) + ' · ' + esc(compatible) + route + '</div><div class="muted">identity ' + esc(row.identity) + ' · package ' + esc(row.digest || 'unknown') + '</div><div class="muted">source ' + esc(row.path || 'unknown') + ' · projection unknown · read/use/outcome unknown</div></div>';
  }).join('') || empty('skills', 'Skills');
  const rules = (inventory.rules || []).map(row =>
    '<div class="card" data-inventory-search="' + search([row.slug,row.title,row.origin,row.scope].join(' ')) + '"><div>' + esc(row.title || row.slug) + '</div><div class="muted">' + esc(row.scope) + ' · origin ' + esc(row.origin) + ' · ' + esc(row.slug) + '</div><div class="muted">sha256 ' + esc(row.digest || 'unknown') + ' · source ' + esc(row.path || 'unknown') + '</div></div>'
  ).join('') || empty('rules', 'rules');
  const mcp = (inventory.mcp || []).map(row =>
    '<div class="card" data-inventory-search="' + search([row.name,row.scope,row.transport,(row.origins || []).join(' ')].join(' ')) + '"><div>' + esc(row.name) + '</div><div class="muted">' + esc(row.scope) + ' · ' + esc(row.transport) + ' · canonical entry ' + esc(row.digest || 'unknown') + '</div><div class="muted">origins ' + esc((row.origins || []).join('; ') || 'unknown') + ' · projection/invocation/outcome unknown</div></div>'
  ).join('') || empty('mcp', 'MCP servers');
  const mcpIssues = (inventory.mcpIssues || []).map(row =>
    '<div class="card" data-inventory-search="' + search([row.name,row.action,row.detail].join(' ')) + '"><div>' + esc(row.name) + ' · ' + esc(row.action) + '</div><div class="muted">' + esc(row.detail) + '</div></div>'
  ).join('');
  const mcpPreview = (inventory.mcpActions || []).filter(row => row.action !== 'unchanged').map(row =>
    '<div class="muted" data-inventory-search="' + search([row.name,row.action,row.detail].join(' ')) + '">' + esc(row.action) + ' · ' + esc(row.name) + ': ' + esc(row.detail) + '</div>'
  ).join('');
  const tools = (inventory.tools || []).map(row =>
    '<div class="card" data-inventory-search="' + search([row.name,row.description].join(' ')) + '"><div>' + esc(row.name) + '</div><div class="muted">' + esc(row.description) + '</div><div class="muted">available in local StateRoot MCP · invocation/outcome unknown</div></div>'
  ).join('') || empty('tools', 'local tools');
  const harnesses = (inventory.harnesses || []).map(row =>
    '<div class="card" data-inventory-search="' + search([row.harness,row.display,row.status].join(' ')) + '"><div>' + esc(row.display) + ' <button class="secondary" data-act="doctorHarness" data-id="' + esc(row.harness) + '">Inspect repair</button></div><div class="muted">' + esc(row.status) + ' · config ' + esc(row.config) + ' · Skills ' + esc(row.skills) + ' · MCP ' + esc(row.mcp) + ' · hooks ' + esc(row.hooks) + ' · instructions ' + esc(row.instructions) + '</div><div class="muted">last capture ' + esc(row.lastCapture || 'unknown') + ' · last delivery ' + esc(row.lastDelivery || 'unknown') + '</div>' +
    ((row.problems || []).length ? '<div class="muted">issues: ' + esc(row.problems.join('; ')) + '</div>' : '') +
    ((row.repair || []).length ? '<div class="muted">repair: ' + esc(row.repair.join('; ')) + '</div>' : '') + '</div>'
  ).join('') || empty('health', 'harness health');
  return '<div class="row"><input id="inventory-filter" aria-label="Filter intelligence" placeholder="Filter Skills, rules, MCP and harnesses"><button data-act="refreshIntelligence">Recheck</button></div><div class="muted">These are discovered or configured records. Loading, reading, invocation and task benefit remain unknown without observed evidence.</div>' +
    '<div class="kicker">Harness health (' + (inventory.harnesses || []).length + ')</div>' + source('health') + harnesses +
    '<div class="kicker">Skills (' + (inventory.skills || []).length + ')</div>' + source('skills') + skills +
    '<div class="kicker">Rules (' + (inventory.rules || []).length + ')</div>' + source('rules') + rules +
    '<div class="kicker">MCP servers (' + (inventory.mcp || []).length + ')</div>' + source('mcp') + mcp +
    '<div class="kicker">MCP conflicts and projection preview</div>' + source('mcpHealth') + (mcpIssues || empty('mcpHealth', 'conflicts')) + (mcpPreview ? '<div class="muted">Dry-run actions; nothing executed:</div>' + mcpPreview : '') +
    '<div class="kicker">Local StateRoot MCP tools (' + (inventory.tools || []).length + ')</div>' + source('tools') + tools;
}
function inboxActions(item, i) {
  const open = '<button data-act="jump" data-i="' + i + '">' + esc(openLabel(item)) + '</button>';
  const dismiss = '<button class="secondary" data-act="dismiss" data-id="' + esc(item.id) + '">Dismiss</button>';
  if (item.kind === 'boundary_worker_blocked' || item.kind === 'boundary_journal_manual') {
    return '<button data-act="inspectBoundary" data-id="' + esc(item.id) + '">Inspect</button>' + dismiss;
  }
  if (item.kind === 'obligation_due' && item.obligationId) {
    return '<button data-act="obligationDone" data-id="' + esc(item.obligationId) + '">Done</button>' +
      '<button class="secondary" data-act="obligationSnooze" data-id="' + esc(item.obligationId) + '">Snooze 24h</button>' +
      open + dismiss;
  }
  if ((item.kind === 'plan_receipt_pending' || item.kind === 'plan_closure') && item.planId) {
    return '<button data-act="planDoneEvidence" data-id="' + esc(item.planId) + '">Record completion</button>' +
      open + dismiss;
  }
  return open + dismiss;
}
function openLabel(item) {
  if (item.kind === 'choose-executor' || item.kind === 'plan_unassigned') return 'Open plan';
  if (item.kind === 'reassign' || item.kind === 'delegation_failed') return 'Open crew';
  if (item.kind === 'accept-handoff') return 'Review digest';
  if (item.kind === 'plan_receipt_pending' || item.kind === 'plan_closure') return 'Open plan';
  return 'Open';
}
function graphDetails(node) {
  const assignment = node.assignment === null ? 'No harness assigned'
    : node.assignment ? 'Assigned harness: ' + node.assignment.harness + (node.assignment.fork ? ' · assigned fork: ' + node.assignment.fork : '') + ' · automatic dispatch: ' + node.assignment.automaticDispatch
    : 'Assignment unknown';
  let dependencies = 'Prerequisites unknown';
  if (node.dependenciesDeclared === false) dependencies = 'Prerequisites not declared';
  else if (node.dependenciesDeclared === true && Array.isArray(node.dependencies)) {
    dependencies = node.dependencies.length ? node.dependencies.map(item =>
      '<div class="muted">' + esc(item.planId) + ' · ' + esc(item.kind) + ' · ' + esc(item.state) + (item.reason ? ': ' + esc(item.reason) : '') + '</div>'
    ).join('') : 'No prerequisites declared';
  }
  return '<div class="muted">' + esc(assignment) + '</div><div class="kicker">Prerequisites</div>' + (dependencies.startsWith('<div ') ? dependencies : '<div class="muted">' + esc(dependencies) + '</div>');
}
function plans() {
  const list = state.plans || [];
  const graphRows = state.planGraph && state.planGraph.rows || [];
  const graphById = Object.fromEntries(graphRows.map(row => [row.id, row]));
  const sel = state.selectedPlanId;
  const plan = list.find(p => p.id === sel) || list[0];
  const left = list.map(p => {
    const todos = (p.todosTotal !== undefined) ? ' · todos ' + (p.todosDone || 0) + '/' + p.todosTotal : '';
    const readiness = graphById[p.id] ? ' · ' + graphById[p.id].readiness : '';
    return '<button class="item' + (plan && p.id === plan.id ? ' active' : '') + '" data-act="selectPlan" data-id="' + esc(p.id) + '"><div>' + esc(p.title) + '</div><div class="muted">' + esc(p.status) + ' · ' + esc(p.created_by_harness) + esc(readiness) + esc(todos) + '</div></button>';
  }).join('') || '<div class="muted">No plans recorded.</div>';
  if (!plan) return '<div class="split"><div class="list">' + left + '</div><div></div></div>';
  const chips = (state.harnesses || []).map(h =>
    '<button class="chip' + (state.selectedHarness === h.id ? ' selected' : '') + '" data-act="pickHarness" data-id="' + esc(h.id) + '">' + esc(h.display) + '</button>'
  ).join('');
  const approve = plan.status === 'draft' ? '<button data-act="approve" data-id="' + esc(plan.id) + '">Approve</button>' : '';
  const done = (plan.status === 'approved' || plan.status === 'active') ? '<button data-act="planDoneEvidence" data-id="' + esc(plan.id) + '">Mark done</button>' : '';
  const todosLabel = (plan.todosTotal !== undefined) ? ' · todos ' + (plan.todosDone || 0) + '/' + plan.todosTotal : '';
  const planTodoBlock = (state.planTodos && state.planTodos.length)
    ? '<div class="kicker">Todos</div>' + todoList(state.planTodos)
    : '';
  const node = graphById[plan.id];
  const readiness = node
    ? '<div class="card"><div class="kicker">Dependency readiness</div><div>' + esc(node.readiness) + ' · worker ' + esc(node.workerState) + (node.targetFork ? ' · fork ' + esc(node.targetFork) : '') + '</div>' + graphDetails(node) + (node.blockers || []).map(item => '<div class="muted">' + esc(item.code) + ': ' + esc(item.detail) + '</div>').join('') + '<div class="muted">Readiness informs automatic dispatch; manual delegation remains an explicit choice.</div></div>'
    : '<div class="muted">Dependency readiness unknown' + (state.planGraph && state.planGraph.unavailable ? ': ' + esc(state.planGraph.unavailable) : '') + '</div>';
  return '<div class="split"><div class="list">' + left + '</div><div class="col"><div>' + esc(plan.title) + '</div><div class="muted">' + esc(plan.status) + ' · ' + esc(plan.id) + esc(todosLabel) + '</div>' + readiness + '<pre class="pre">' + esc(state.planExcerpt || '') + '</pre>' + planTodoBlock + '<div class="kicker">Assign execution</div><div>' + chips + '</div><div class="row">' + approve + done + '<button data-act="delegate" data-id="' + esc(plan.id) + '">Run in parallel</button><button class="secondary" data-act="delegateDepth" data-id="' + esc(plan.id) + '">Set depth and run</button><button class="secondary" data-act="openPlan" data-id="' + esc(plan.id) + '">Open full plan</button></div></div></div>';
}
function todos() {
  const lists = state.todos || [];
  if (!lists.length) return '<div class="muted">no federated todos</div>';
  return lists.map(rec => {
    const done = (rec.items || []).filter(item => item.status === 'completed').length;
    const total = (rec.items || []).length;
    const bind = rec.plan_id ? 'plan-bound ' + rec.plan_id : 'standalone';
    return '<div class="card"><div class="kicker">' + esc(harnessName(rec.harness)) + ' · ' + esc(bind) + ' · todos ' + done + '/' + total + '</div>' + todoList(rec.items) + '</div>';
  }).join('');
}
function launchId(value) {
  return typeof value === 'string' && value ? value : '';
}
function lastEvent(row) {
  if (row.last_event) return String(row.last_event);
  const events = row.events || [];
  const last = events.length ? events[events.length - 1] : null;
  return last ? String(last.event || last.detail || '') : '';
}
function lastActivity(row) {
  if (row.last_activity) return row.last_activity;
  const events = row.events || [];
  const last = events.length ? events[events.length - 1] : null;
  return (last && last.ts) || row.finished_at || row.ended_at || row.ts || '';
}
function elapsedLabel(value, end) {
  const ms = (end ? Date.parse(end) : Date.now()) - Date.parse(value || '');
  if (!Number.isFinite(ms) || ms < 0) return '';
  const minutes = Math.floor(ms / 60000);
  if (minutes < 1) return '<1m';
  if (minutes < 60) return minutes + 'm';
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return hours + 'h';
  return Math.floor(hours / 24) + 'd';
}
function depthLabel(row) {
  if (!Number.isInteger(row.worker_depth) || !Number.isInteger(row.max_depth)) return '';
  const left = Number.isInteger(row.remaining) ? row.remaining : (row.max_depth - row.worker_depth);
  return 'Depth ' + row.worker_depth + ' of ' + row.max_depth + ' · ' + (left <= 0 ? 'Direct work only' : left + (left === 1 ? ' level left' : ' levels left'));
}
function closedPlanFor(id) {
  const row = (state.delegations || []).find(item => item.id === id);
  return !!(row && row.closedPlan);
}
function bucketStatus(status) {
  if (status === 'running' || status === 'starting' || status === 'cancelling') return 'running';
  if (status === 'completed') return 'completed';
  if (status === 'failed' || status === 'lost' || status === 'timed_out') return 'failed';
  return 'uncertain';
}
function buildDelegationForest(records, related) {
  const nodes = [];
  const localIds = new Set();
  const add = (row, origin) => {
    if (!row || !row.id) return;
    const current = {
      key: launchId(row.worker_launch) ? 'launch:' + row.worker_launch : 'id:' + row.id + ':attempt:' + (row.attempt || 1),
      row: row, origin: origin, historical: false, children: [], issue: ''
    };
    nodes.push(current);
    (Array.isArray(row.retries) ? row.retries : []).forEach((retry, index) => {
      if (!retry) return;
      const parentLaunch = Object.prototype.hasOwnProperty.call(retry, 'parent_launch') ? retry.parent_launch : undefined;
      nodes.push({
        key: launchId(retry.worker_launch) ? 'launch:' + retry.worker_launch : 'id:' + row.id + ':retry:' + (retry.attempt || index),
        row: {
          id: row.id,
          harness: retry.harness || row.harness,
          status: retry.outcome || 'previous',
          task: row.task,
          attempt: retry.attempt,
          worker_launch: retry.worker_launch,
          parent_launch: parentLaunch,
          plan_id: row.plan_id,
          fork_id: row.fork_id,
          caller_fork: row.caller_fork,
          ts: retry.reserved_at,
          finished_at: retry.ended_at,
          outcome_root: retry.outcome_root,
          worker_depth: retry.worker_depth,
          max_depth: retry.max_depth
        },
        origin: origin, historical: true, children: [], issue: parentLaunch === undefined ? 'previous attempt parent launch is unrecorded' : ''
      });
    });
  };
  for (const row of records) {
    if (!row || !row.id || localIds.has(row.id)) continue;
    localIds.add(row.id);
    add(row, 'local');
  }
  for (const row of related) add(row, 'related');
  const byLaunch = new Map();
  for (const node of nodes) {
    const launch = launchId(node.row.worker_launch);
    if (launch) byLaunch.set(launch, byLaunch.has(launch) ? 'dup' : node);
  }
  const coordinator = [];
  const unresolved = [];
  nodes.forEach(node => {
    if (node.historical && node.row.parent_launch === undefined) {
      unresolved.push(node);
      return;
    }
    const parentLaunch = launchId(node.row.parent_launch);
    if (!parentLaunch) {
      if (node.row.worker_depth === 1 || (node.historical && node.row.parent_launch === null)) {
        coordinator.push(node);
      } else {
        node.issue = 'parent launch unrecorded';
        unresolved.push(node);
      }
      return;
    }
    const parent = byLaunch.get(parentLaunch);
    if (!parent || parent === 'dup' || parent === node) {
      node.issue = parent === 'dup' ? 'ambiguous parent launch' : parent === node ? 'cyclic parentage' : 'parent launch not in this history';
      unresolved.push(node);
      return;
    }
    parent.children.push(node);
  });
  // Each child has at most one proven parent. Unvisited components contain
  // cycles. Cut one edge so corrupt history cannot hide other workers.
  const seen = new Set();
  const walk = root => {
    const stack = [root];
    while (stack.length) {
      const current = stack.pop();
      if (seen.has(current)) continue;
      seen.add(current);
      stack.push(...current.children);
    }
  };
  coordinator.forEach(walk);
  unresolved.forEach(walk);
  for (const node of nodes) {
    if (seen.has(node)) continue;
    let pivot = node;
    const chain = new Set();
    while (!chain.has(pivot)) {
      chain.add(pivot);
      pivot = byLaunch.get(pivot.row.parent_launch);
    }
    pivot.issue = 'cyclic parentage';
    const parent = byLaunch.get(pivot.row.parent_launch);
    parent.children = parent.children.filter(item => item !== pivot);
    unresolved.push(pivot);
    walk(pivot);
  }
  return { coordinator, unresolved, nodes };
}
function renderWorkNodes(roots) {
  const output = [];
  const stack = roots.slice().reverse();
  while (stack.length) {
    const node = stack.pop();
    if (!node) { output.push('</div></div>'); continue; }
    output.push('<div class="tree-node">' + renderWorkRow(node));
    if (!node.children.length || state.workCollapsed?.[node.key]) {
      output.push('</div>');
      continue;
    }
    output.push('<div class="tree-kids">');
    stack.push(null);
    for (let i = node.children.length - 1; i >= 0; i--) stack.push(node.children[i]);
  }
  return output.join('');
}
function renderWorkRow(node) {
  const row = node.row;
  const related = node.origin === 'related';
  const collapsed = !!state.workCollapsed?.[node.key];
  const toggle = node.children.length
    ? '<button class="tree-toggle" data-act="toggleWork" data-id="' + esc(node.key) + '" aria-label="Toggle workers for ' + esc(row.id) + '" aria-expanded="' + String(!collapsed) + '">' + (collapsed ? '+' : '−') + '</button>'
    : '<span class="tree-toggle spacer"></span>';
  const finished = row.finished_at || row.ended_at;
  const elapsed = finished || row.status === 'running' ? elapsedLabel(row.ts, finished) : '';
  const activity = lastActivity(row);
  const info = [
    depthLabel(row),
    Number.isInteger(row.attempt) ? 'attempt ' + row.attempt : '',
    node.historical ? 'previous attempt' : '',
    related && row.caller_fork ? 'caller fork ' + row.caller_fork : '',
    row.fork_id ? 'fork ' + row.fork_id : '',
    activity ? 'updated ' + relTime(activity) : '',
    elapsed ? 'elapsed ' + elapsed : ''
  ].filter(Boolean).join(' · ');
  const status = bucketStatus(row.status);
  const actions = [];
  if (!related && !node.historical) {
    if (status === 'failed' && !closedPlanFor(row.id) && !row.closedPlan) {
      actions.push('<button data-act="reassign" data-id="' + esc(row.id) + '">Reassign</button>');
    }
    actions.push('<button class="secondary" data-act="log" data-id="' + esc(row.id) + '">Log</button>');
  }
  if (/^[a-f0-9]{40}$/.test(row.outcome_root || '')) {
    actions.push('<button class="secondary" data-act="receipt" data-id="' + esc(row.outcome_root) + '">Receipt</button>');
  }
  const task = String(row.task || row.id);
  const title = clip(task, 130);
  const details = [
    task !== title ? task : '',
    'ID ' + row.id, row.plan_id && 'Plan ' + row.plan_id,
    row.parent_harness && 'Delegated by ' + harnessName(row.parent_harness),
    row.worker_launch ? 'Launch ' + row.worker_launch : 'worker launch unrecorded',
    row.parent_launch && 'Parent launch ' + row.parent_launch,
    lastEvent(row) && 'Last event ' + lastEvent(row),
    finished && 'Finished ' + finished,
    row.outcome_root && 'Result ' + row.outcome_root,
    related && 'For logs and reassignment, open the calling checkout.'
  ].filter(Boolean).map(text => '<div>' + esc(text) + '</div>').join('');
  return '<div class="tree-row">' + toggle + '<div class="tree-body">' +
    '<div class="tree-header row"><strong>' + esc(harnessName(row.harness)) + '</strong><span class="tree-state ' + status + '">' + esc(row.status || 'unknown') + '</span></div>' +
    '<div>' + esc(title) + '</div><div class="muted tree-meta">' + esc(info) + '</div>' +
    (node.issue ? '<div class="warning">' + esc(node.issue) + '</div>' : '') +
    '<div class="row tree-actions">' + actions.join('') + '<details class="tree-info"><summary>Details</summary><div class="muted tree-id">' + details + '</div></details></div></div></div>';
}
function work() {
  const graph = state.delegationGraph;
  const rows = graph
    ? ((state.delegations && state.delegations.length) ? state.delegations : (graph.records || []))
    : (state.delegations || []);
  const related = graph && graph.related || [];
  const sessions = graph && graph.sessions || [];
  const forks = state.work || [];
  const planGraph = state.planGraph;
  const graphRows = planGraph && planGraph.rows || [];
  const readyPlans = graphRows.filter(row => row.readiness === 'ready');
  const blockedPlans = graphRows.filter(row => (row.status === 'approved' || row.status === 'active') && row.readiness !== 'ready' && row.readiness !== 'complete');
  const planCard = row => '<div class="card"><div>' + esc(row.title || row.id) + '</div><div class="muted">' + esc(row.readiness) + ' · worker ' + esc(row.workerState) + (row.targetFork ? ' · fork ' + esc(row.targetFork) : '') + '</div>' + graphDetails(row) +
    (row.blockers || []).map(item => '<div class="muted">' + esc(item.code) + ': ' + esc(item.detail) + '</div>').join('') +
    '<div class="row"><button class="secondary" data-act="openPlan" data-id="' + esc(row.id) + '">Open plan</button></div></div>';
  const readiness = planGraph && planGraph.unavailable
    ? '<div class="muted">Plan readiness unavailable: ' + esc(planGraph.unavailable) + '</div>'
    : planGraph
    ? '<div class="kicker">Parallel-ready plans (' + readyPlans.length + ')</div>' +
      (readyPlans.map(planCard).join('') || '<div class="muted">No authorized plan is ready.</div>') +
      '<div class="kicker">Blocked approved or active plans (' + blockedPlans.length + ')</div>' +
      (blockedPlans.map(planCard).join('') || '<div class="muted">No recorded blockers.</div>') +
      '<div class="muted">This is the CLI plan graph projection; manual delegation remains an explicit choice.</div>'
    : '<div class="muted">Plan readiness has not been inspected.</div>';
  const degradedRows = (graph && graph.degraded) || state.degradedDelegations || [];
  const degraded = degradedRows.map(row =>
    '<div class="card"><div>degraded</div><div class="muted">' + esc(row.file) + '</div><div class="muted">' + esc(row.reason) + '</div></div>'
  ).join('');
  const malformed = ((graph && graph.malformed) || []).map(row =>
    '<div class="card"><div>malformed</div><div class="muted">' + esc(row.reason) + '</div></div>'
  ).join('');
  const forest = buildDelegationForest(rows, related);
  const counts = { running: 0, completed: 0, failed: 0, uncertain: 0, reviewable: 0 };
  forest.nodes.forEach(node => {
    if (node.historical) return;
    counts[bucketStatus(node.row.status)]++;
    if (node.row.status === 'completed' && node.row.outcome_root && !closedPlanFor(node.row.id)) counts.reviewable++;
  });
  const summary = forest.nodes.length
    ? '<div class="muted work-summary">' +
      counts.running + ' running · ' + counts.completed + ' completed · ' + counts.failed + ' failed/lost · ' +
      counts.uncertain + ' uncertain' + (counts.reviewable ? ' · ' + counts.reviewable + ' reviewable' : '') + '</div>'
    : '';
  const parents = new Set(forest.coordinator.map(node => node.row.parent_harness).filter(Boolean));
  const coordCollapsed = !!(state.workCollapsed && state.workCollapsed.coordinator);
  const coordKids = coordCollapsed ? '' : renderWorkNodes(forest.coordinator);
  const coordToggle = forest.coordinator.length
    ? '<button class="tree-toggle" data-act="toggleWork" data-id="coordinator" aria-label="Toggle coordinator workers" aria-expanded="' + String(!coordCollapsed) + '">' + (coordCollapsed ? '+' : '−') + '</button>'
    : '<span class="tree-toggle spacer"></span>';
  const coordinator = '<div class="tree-node"><div class="tree-row">' + coordToggle +
    '<div class="tree-body"><div>Coordinator</div><div class="muted">Level 0' +
    (parents.size ? ' · ' + esc([...parents].map(harnessName).join(', ')) : '') +
    '</div></div></div>' + (coordKids ? '<div class="tree-kids">' + coordKids + '</div>' : '') + '</div>';
  const unresolved = forest.unresolved.length
    ? '<div class="kicker">Unresolved parentage</div>' + renderWorkNodes(forest.unresolved)
    : '';
  const tree = (rows.length || related.length)
    ? '<div class="kicker">Delegation tree</div>' + summary + '<div class="work-tree">' + coordinator + unresolved + '</div>'
    : '<div class="muted">No delegated work is running.</div>';
  const sessionBlock = sessions.length
    ? '<details class="tree-sessions"><summary>Registered sessions (' + sessions.length + ')</summary><div class="muted">Registration does not show whether a session is active or finished.</div>' +
      sessions.map(row =>
        '<div class="card"><div>' + esc(harnessName(row.harness)) + (row.fork ? ' · ' + esc(row.fork) : ' · trunk') + '</div>' +
        '<div class="muted tree-id">' + esc(row.address) + '</div>' +
        '<div class="muted">' + esc(row.session) + (row.registered_at ? ' · registered ' + esc(relTime(row.registered_at)) : '') + '</div></div>'
      ).join('') + '</details>'
    : '';
  const ready = forks.filter(card => card.phase === 'ready');
  const selected = state.selectedForks || [];
  const branches = forks.length
    ? '<div class="kicker">Parallel lineages</div>' + forks.map(card => {
      const f = card.fork;
      const plan = f.plan ? ' · ' + f.plan : '';
      const outcome = card.outcomeRoot ? ' · outcome ' + card.outcomeRoot.slice(0, 12) : '';
      const open = f.worktree && f.worktree.path ? '<button class="secondary" data-act="openWorktree" data-path="' + esc(f.worktree.path) + '">Open worktree</button>' : '';
      const running = card.phase === 'running' ? '<button class="secondary" data-act="cancelFork" data-id="' + esc(f.name) + '">Cancel</button>' : '';
      const select = card.phase === 'ready' ? '<button class="secondary" data-act="toggleFork" data-id="' + esc(f.name) + '">' + (selected.includes(f.name) ? 'Selected' : 'Select merge') + '</button>' : '';
      const log = card.attempts[0] ? '<button class="secondary" data-act="log" data-id="' + esc(card.attempts[0].id) + '">View log</button>' : '';
      const cleanup = card.phase === 'cleanup_pending' && f.cleanup && f.cleanup.pending ? '<div class="muted">' + esc(String(f.cleanup.pending)) + '</div>' : '';
      const cleanupCmd = card.cleanupCommand ? '<div class="row cmd-row"><code class="cmd">' + esc(card.cleanupCommand) + '</code><button class="secondary" data-act="copyCmd" data-cmd="' + esc(card.cleanupCommand) + '">Copy</button></div>' : '';
      const inspection = f.tip ? '<button class="secondary" data-act="receipt" data-id="' + esc(f.tip) + '">Receipt</button><button class="secondary" data-act="fidelity" data-id="' + esc(f.tip) + '">Fidelity</button>' : '';
      return '<div class="card"><div><code>' + esc(f.name) + '</code> <span class="muted">' + esc(card.phase) + '</span></div><div class="muted">' + esc((f.tip || '').slice(0, 12) || 'no tip') + plan + outcome + '</div>' + cleanup + cleanupCmd + '<div class="row" style="margin-top:8px">' + open + log + running + select + inspection + '</div></div>';
    }).join('')
    : '<div class="muted">No parallel lineages yet.</div>';
  const merge = ready.length ? '<div class="row"><button data-act="prepareMerge"' + (selected.length ? '' : ' disabled') + '>Prepare integration (' + selected.length + ')</button></div><div class="muted">A coordinating agent reviews conflicts and continues a prepared merge; this panel never chooses source resolutions.</div>' : '';
  const compat = renderIntegrationCompat(!!state.integrationStale);
  const attemptBlock = renderAttemptBlock(state.attempt, state.attemptStatusUnavailable, state.mergeVerificationSupported);
  return '<div class="row"><button data-act="broadcast">Broadcast</button><button class="secondary" data-act="broadcastHistory">Recent broadcasts</button><button class="secondary" data-act="inspectPeers">Inspect peer messaging</button></div>' + compat + tree + degraded + malformed + sessionBlock + readiness + branches + attemptBlock + merge;
}
function learningsPanel() {
  const rows = state.learnings || [];
  const sel = state.selectedLearningId;
  const current = rows.find(r => r.id === sel) || rows[0];
  const left = rows.map(r =>
    '<button class="item' + (current && r.id === current.id ? ' active' : '') + '" data-act="selectLearning" data-id="' + esc(r.id) + '"><div>' + esc(r.statement) + '</div><div class="muted">' + esc(r.status) + ' · ' + esc(r.category) + ' · ' + esc(String(r.confidence)) + '</div></button>'
  ).join('') || '<div class="muted">No project learnings.</div>';
  const record = '<div class="row"><button data-act="addLearning">Record learning</button></div>';
  if (!current) return record + '<div class="muted">Project learnings are taste — not facts, and not user-global notes.</div>';
  const candidate = current.status === 'candidate';
  const actions = '<div class="row">' +
    '<button data-act="editLearning" data-id="' + esc(current.id) + '">Edit</button>' +
    '<button class="secondary" data-act="openLearning" data-id="' + esc(current.id) + '">Open file</button>' +
    (candidate ? '<button data-act="acceptLearning" data-id="' + esc(current.id) + '">Accept</button><button class="secondary" data-act="rejectLearning" data-id="' + esc(current.id) + '">Reject</button>' : '') +
    '</div>';
  return '<div class="split"><div class="list">' + left + '</div><div class="col">' + record +
    '<div class="muted">' + esc(current.id) + ' · ' + esc(current.status) + ' · ' + esc(current.category) + (current.sources ? ' · ' + esc(current.sources) : '') + '</div>' +
    '<pre class="pre">' + esc(current.statement) + '</pre>' + actions +
    '</div></div>';
}
function memoryPanel() {
  const store = state.memory || { entries: [], chars: 0, limit: 8000 };
  const entries = store.entries || [];
  const sel = Number(state.selectedMemoryIndex);
  const current = entries.find(e => e.index === sel) || entries[0];
  const left = entries.map(e =>
    '<button class="item' + (current && e.index === current.index ? ' active' : '') + '" data-act="selectMemory" data-id="' + e.index + '"><div>' + esc(e.preview || e.text) + '</div><div class="muted">#' + e.index + (e.private ? ' · private' : '') + '</div></button>'
  ).join('') || '<div class="muted">No MEMORY.md entries.</div>';
  const usage = (store.chars || 0) + '/' + (store.limit || 8000) + ' chars · ' + entries.length + ' entries';
  const record = '<div class="row"><button data-act="addMemory">Add fact</button><button class="secondary" data-act="openMemoryFile">Open MEMORY.md</button></div><div class="muted">' + esc(usage) + '</div>';
  const detail = current
    ? '<pre class="pre">' + esc(current.text) + '</pre><div class="row"><button data-act="editMemory" data-id="' + current.index + '">Edit</button><button class="secondary" data-act="removeMemory" data-id="' + current.index + '">Remove</button></div>'
    : '<div class="muted">Project facts only — USER.md and global memory stay out of this list.</div>';
  const pages = state.wikiPages || [];
  const wiki = '<div class="kicker">Wiki pages</div>' + (pages.length
    ? pages.map(p => '<button class="item" data-act="openWiki" data-id="' + esc(p.rel) + '"><div>' + esc(p.title) + '</div><div class="muted">' + esc(p.rel) + '</div></button>').join('')
    : '<div class="muted">No compiled wiki pages.</div>');
  return '<div class="split"><div class="list">' + left + wiki + '</div><div class="col">' + record + detail + '</div></div>';
}
function lineage() {
  const graphStatus = state.lineageUnavailable
    ? '<div class="muted" role="status">' + (state.lineage ? 'Showing previously loaded connections. ' : 'Root records are available, but lineage connections could not be loaded. ') + '<button class="secondary" data-act="refresh">Retry connections</button></div>'
    : !state.lineage ? '<div class="muted" role="status">Loading lineage connections…</div>' : '';
  const roots = (state.lineage && state.lineage.roots) || state.roots || [];
  const rails = state.lineage ? compactRails(state.lineage) : [];
  const railById = {};
  rails.forEach(rail => { railById[rail.rootId] = rail; });
  const a = state.rootA, b = state.rootB;
  const currentId = (state.lineage && state.lineage.trunk && state.lineage.trunk.tip) || (roots[0] && roots[0].id);
  const page = state.lineage && state.lineage.pagination;
  const size = page ? page.limit : 50;
  const total = page ? page.total : roots.length;
  let offset = page ? page.offset : Math.max(0, Number.isSafeInteger(state.lineageOffset) ? state.lineageOffset : 0);
  if (!page && offset && state.lineageAnchor) {
    const anchored = roots.findIndex(r => r.id === state.lineageAnchor);
    if (anchored >= 0) offset = anchored;
  }
  if (page) state.lineageOffset = offset;
  if (!page) {
    offset = Math.min(offset, Math.floor(Math.max(0, total - 1) / size) * size);
    state.lineageOffset = offset;
    state.lineageAnchor = offset && roots[offset] ? roots[offset].id : undefined;
  }
  const visible = page ? roots : roots.slice(offset, offset + size);
  const hasMore = offset + visible.length < total;
  const navButton = (label, target, disabled) => '<button class="secondary" data-act="lineagePage" data-id="' + target + '"' + (disabled || state.lineageLoading ? ' disabled' : '') + '>' + label + '</button>';
  const pager = total ? '<nav class="lineage-pagination" aria-label="Lineage history pages"><div class="muted" role="status">Roots ' + (offset + 1) + '–' + (offset + visible.length) + ' of ' + total + (state.lineageLoading ? ' · Loading…' : '') + '</div><div class="row">' +
    navButton('First', 0, offset === 0) + navButton('Previous', Math.max(0, offset - size), offset === 0) +
    navButton('Next', offset + size, !hasMore) + navButton('Last', Math.floor((total - 1) / size) * size, !hasMore) + '</div></nav>' : '';
  const boundary = offset || hasMore ? '<div class="muted">Connections continue beyond this page.</div>' : '';
  const pageError = state.lineageLoadError ? '<div class="warning" role="status">' + esc(state.lineageLoadError) + '</div>' : '';
  const left = visible.map(r => {
    const hash = (r.id || '').slice(0, 12);
    const reason = clip(r.created_reason, 88);
    const meta = lineageMeta(r);
    const mark = r.id === currentId ? ' <span class="muted">current</span>' : '';
    const rail = railById[r.id];
    return '<button class="item rail-row' + (r.id === a || r.id === b ? ' active' : '') + '" data-act="selectRoot" data-id="' + esc(r.id) + '">' +
      renderRail(rail) +
      '<span class="row-main"><div><code>' + esc(hash) + '</code>' + mark + '</div>' +
      (rail && rail.label ? '<span class="muted rail-tip" title="' + esc(rail.node.title) + '">' + esc(rail.label) + '</span>' : '') +
      (reason ? '<div>' + esc(reason) + '</div>' : '') +
      (meta ? '<div class="muted">' + esc(meta) + '</div>' : '') +
      '</span></button>';
  }).join('') || '<div class="muted">No roots yet.</div>';
  return graphStatus + pageError + '<div class="split lineage-split"><div class="lineage-browser">' + pager + '<div class="list lineage-list">' + left + '</div>' + boundary + pager + '</div><div class="col"><div class="muted">Select two roots (click twice). Receipt and fidelity inspect A without changing it.</div><div>A: <code title="' + esc(a||'') + '">' + esc((a||'').slice(0,12) || '—') + '</code> · B: <code title="' + esc(b||'') + '">' + esc((b||'').slice(0,12) || '—') + '</code></div><div class="row"><button data-act="compare">Compare</button><button class="secondary" data-act="receipt">Receipt</button><button class="secondary" data-act="fidelity">Fidelity</button><button class="secondary" data-act="openOriginal">Open original</button><button class="secondary" data-act="openSession">Session</button><button class="secondary" data-act="openEvent">Event</button><button class="secondary" data-act="diff">Open native diff</button><button class="secondary" data-act="revert">Restore</button><button class="secondary" data-act="startParallel">Start parallel work</button></div><pre class="pre">' + esc(state.compareText || '') + '</pre></div></div>';
}
`;
  return shell(nonceVal, body, script);
}

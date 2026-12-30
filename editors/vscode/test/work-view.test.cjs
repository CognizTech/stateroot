const assert = require("node:assert/strict");
const test = require("node:test");
const { loadWorkbench } = require("./support/workbench.cjs");
const { isStaleIntegrationCli, parseMergeAttempt } = require("../out/mergeAttempt");

// The release contract pins this compatibility copy verbatim.
const STALE_INTEGRATION_CLI_MESSAGE =
  "This StateRoot CLI predates the integration contracts — update the CLI to use coordinated integration here.";

function occurrences(haystack, needle) {
  return haystack.split(needle).length - 1;
}

const BASE = {
  tab: "work",
  delegations: [],
  work: [],
  selectedForks: [],
  roots: [],
  integrationStale: false,
};

test("Work opens the on-demand peer messaging inspector", () => {
  const { panel, posted, push } = loadWorkbench();
  assert.match(push(BASE), /data-act="inspectPeers">Inspect peer messaging/);
  panel.listeners.click({ target: { nodeType: 1, closest: () => ({
    getAttribute: key => key === "data-act" ? "inspectPeers" : null,
  }) } });
  assert.equal(posted.at(-1).type, "inspectPeers");
});

test("Work routes broadcast actions and distinguishes final and legacy worker depth", () => {
  const { panel, posted, push } = loadWorkbench();
  const worker = { id: "task", harness: "claude", task: "Review", status: "running" };
  const render = fields => push({ ...BASE, delegations: [{ ...worker, ...fields }] });
  assert.doesNotMatch(render({}), /Depth |levels left|Direct work only/);
  assert.match(render({ worker_depth: 1, max_depth: 4 }), /Depth 1 of 4 · 3 levels left/);
  const html = render({ worker_depth: 2, max_depth: 2 });
  assert.match(html, /Depth 2 of 2 · Direct work only/);
  for (const action of ["broadcast", "broadcastHistory"]) {
    assert.ok(html.includes(`data-act="${action}"`));
    panel.listeners.click({ target: { nodeType: 1, closest: () => ({
      getAttribute: key => key === "data-act" ? action : null,
    }) } });
    assert.equal(posted.at(-1).type, action);
  }
});

test("lineage keeps graph rails and makes missing topology actionable", () => {
  const { push } = loadWorkbench();
  const roots = [{ id: "a".repeat(40), parents: [], mainline: true }];
  const fallback = push({ ...BASE, tab: "lineage", roots, lineageUnavailable: true });
  assert.ok(fallback.includes("lineage connections could not be loaded"));
  assert.ok(fallback.includes('data-act="refresh"'));
  const recovered = push({ ...BASE, tab: "lineage", roots, lineageUnavailable: false,
    lineage: { schema_version: "stateroot.lineage.v1", trunk: { tip: roots[0].id }, roots, forks: [] } });
  assert.ok(recovered.includes('class="rail"'));
  assert.ok(!recovered.includes("could not be loaded"));
});

test("lineage receipt and fidelity actions preserve full IDs and render CLI provenance", () => {
  const { panel, posted, push } = loadWorkbench();
  const id = "a".repeat(40);
  const html = push({ ...BASE, tab: "lineage", rootA: id, roots: [{ id }], compareText: '{"activity":{"provenance":"author_statement"},"coverage":"unknown"}' });
  assert.ok(html.includes(id), "full root remains available in tooltip");
  assert.ok(html.includes("author_statement"));
  for (const act of ["receipt", "fidelity", "openOriginal", "openSession", "openEvent"]) {
    assert.ok(html.includes(`data-act="${act}"`));
    panel.listeners.click({ target: { nodeType: 1, closest: () => ({ getAttribute: (key) => key === "data-act" ? act : null }) } });
    assert.equal(posted.at(-1).type, act);
  }
});

const ATTENTION_ATTEMPT = {
  schema_version: "stateroot.merge-attempt.v1",
  id: "ma-attn-1",
  created_at: "2026-09-17T11:00:00Z",
  harness: "claude",
  trunk_tip: "a".repeat(40),
  forks: [
    { name: "f1", tip: "b".repeat(40) },
    { name: "f2", tip: "c".repeat(40) },
  ],
  state: "attention",
  conflicts: [
    { fork: "f1", path: "src/merge.ts", kind: "both_modified" },
    { fork: "f2", path: "docs/guide.md", kind: "deleted_by_trunk" },
  ],
  worktree: "/tmp/stateroot-ma-attn-1",
};

const READY_ATTEMPT = {
  schema_version: "stateroot.merge-attempt.v1",
  id: "ma-ready-1",
  created_at: "2026-09-17T10:00:00Z",
  harness: "kimi",
  trunk_tip: "a".repeat(40),
  forks: [{ name: "f1", tip: "b".repeat(40) }],
  state: "ready",
  conflicts: [],
};

test("attention attempt renders badge, worktree, conflict rows, and handoff commands", () => {
  const { push } = loadWorkbench();
  const html = push({ ...BASE, attempt: ATTENTION_ATTEMPT });
  assert.ok(html.includes(">Changes need reconciliation<"), "state badge renders");
  assert.ok(html.includes("/tmp/stateroot-ma-attn-1"), "worktree path renders");
  assert.ok(html.includes("src/merge.ts"));
  assert.ok(html.includes("both_modified"));
  assert.ok(html.includes("docs/guide.md"));
  assert.ok(html.includes("deleted_by_trunk"));
  assert.ok(html.includes("stateroot merge --status ma-attn-1 --json"));
  assert.ok(
    html.includes('data-cmd="stateroot merge --continue ma-attn-1 --evidence &quot;&lt;tests run&gt;&quot;"'),
    "continue --evidence command is copy-friendly"
  );
  assert.ok(html.includes("stateroot merge --abort ma-attn-1"));
  assert.ok(html.includes("Reconciliation handoff"));
  assert.ok(html.includes("never chooses resolutions"), "the no-semantic-decisions note stays");
});

test("ready attempt renders the publish command and no reconciliation handoff", () => {
  const { push } = loadWorkbench();
  const html = push({ ...BASE, attempt: READY_ATTEMPT });
  assert.ok(html.includes(">Prepared for review<"), "state badge renders");
  assert.ok(html.includes('data-cmd="stateroot merge --continue ma-ready-1"'), "publish command renders");
  assert.ok(!html.includes("--abort"), "no abort command for a clean attempt");
  assert.ok(!html.includes("--evidence"), "no evidence flag for a clean attempt");
  assert.ok(!html.includes("Reconciliation handoff"));
});

test("a merge status recheck is read-only and hides commands for an unavailable attempt", () => {
  const { panel, posted, push } = loadWorkbench();
  const normal = push({ ...BASE, attempt: READY_ATTEMPT });
  assert.match(normal, /data-act="recheckMerge">Recheck status/);
  panel.listeners.click({ target: { nodeType: 1, closest: () => ({
    getAttribute: key => key === "data-act" ? "recheckMerge" : null,
  }) } });
  assert.equal(posted.at(-1).type, "recheckMerge");

  const unavailable = push({ ...BASE, attempt: READY_ATTEMPT, attemptStatusUnavailable: true });
  assert.match(unavailable, /Current merge status unavailable/);
  assert.ok(unavailable.includes(READY_ATTEMPT.id));
  assert.ok(!unavailable.includes("merge --continue"));
  assert.ok(!unavailable.includes("merge --stage"));
  assert.throws(() => parseMergeAttempt(JSON.stringify(READY_ATTEMPT), "ma-other"));
});

test("no stored attempt renders no attempt block", () => {
  const { push } = loadWorkbench();
  const html = push(BASE);
  assert.ok(!html.includes("merge --continue"));
  assert.ok(!html.includes("merge --abort"));
  assert.ok(!html.includes("Reconciliation handoff"));
  assert.ok(!html.includes("Publish"));
});

test("staged candidate offers final checks without claiming verified publication", () => {
  const { push } = loadWorkbench();
  const tree = "d".repeat(40);
  const html = push({ ...BASE, attempt: { ...READY_ATTEMPT, state: "staged", staged_tree: tree, worktree: "/tmp/candidate" } });
  assert.ok(html.includes("Candidate staged"));
  assert.ok(html.includes(tree));
  assert.ok(html.includes("not evidence that source checks passed"));
  assert.ok(html.includes('data-cmd="stateroot merge --stage ma-ready-1"'));
  assert.ok(html.includes("restage any new verification records"));
  assert.ok(html.includes('data-cmd="stateroot merge --continue ma-ready-1 --evidence &quot;&lt;checks and review&gt;&quot;"'));
  assert.ok(!html.includes("No conflicts —"));
  assert.ok(!html.includes("--verification"), "unconfirmed CLI support keeps the older workflow");
});

test("staged candidate preserves older CLI guidance without unsupported flags", () => {
  const { push } = loadWorkbench();
  const attempt = { ...READY_ATTEMPT, state: "staged", staged_tree: "d".repeat(40), worktree: "/tmp/candidate" };
  for (const mergeVerificationSupported of [false, undefined]) {
    const html = push({ ...BASE, attempt, mergeVerificationSupported });
    assert.ok(html.includes('data-cmd="stateroot merge --stage ma-ready-1"'));
    assert.ok(html.includes('data-cmd="stateroot merge --continue ma-ready-1 --evidence &quot;&lt;checks and review&gt;&quot;"'));
    assert.ok(html.includes("restage any new verification records"));
    assert.ok(html.includes("does not attach a command receipt"));
    assert.ok(!html.includes("--verification"));
    assert.ok(html.includes(mergeVerificationSupported === false ? "does not support" : "could not be confirmed"));
  }
});

test("current CLI separates authored evidence from optional staged machine verification", () => {
  const { push } = loadWorkbench();
  const attempt = { ...READY_ATTEMPT, state: "staged", staged_tree: "d".repeat(40), worktree: "/tmp/candidate" };
  const html = push({ ...BASE, attempt, mergeVerificationSupported: true });
  assert.ok(html.includes("Optional machine verification"));
  assert.ok(html.includes("stateroot plan verify"));
  assert.ok(html.includes("Stage again to seal the verification metadata"));
  assert.ok(html.includes("Keep the <code>v_…</code> ID"));
  assert.ok(html.includes("Run checks again if source changes"));
  assert.ok(html.includes("--evidence</code> records your review separately"));
  assert.ok(
    html.includes('data-cmd="stateroot merge --continue ma-ready-1 --verification &lt;ID&gt; --evidence &quot;&lt;checks and review&gt;&quot;"'),
    "machine verification command keeps the exact observation placeholder"
  );
  assert.ok(
    html.includes('data-cmd="stateroot merge --continue ma-ready-1 --evidence &quot;&lt;checks and review&gt;&quot;"'),
    "authored-only merge remains available"
  );
  assert.equal(html.includes("merge --continue ma-ready-1 --stage"), false);
  assert.ok(!html.includes('data-act="verify"'), "the workbench never runs verification itself");
});

test("publication blockers name the exact paths and withhold continue", () => {
  const { push } = loadWorkbench();
  const attempt = parseMergeAttempt(JSON.stringify({
    ...READY_ATTEMPT,
    state: "attention",
    worktree: "/tmp/candidate",
    publication_blockers: [".stateroot/unknown-runtime/state.json"],
  }));
  const html = push({ ...BASE, attempt });
  assert.ok(html.includes("Publication blockers"));
  assert.ok(html.includes(attempt.publication_blockers[0]));
  assert.ok(html.includes("merge --stage ma-ready-1"));
  assert.ok(!html.includes("merge --continue ma-ready-1"));
});

test("a stale integration CLI renders the compat message exactly once", () => {
  // Drive it from the failure signature, as prepareMerge does.
  let stale = false;
  try {
    parseMergeAttempt(JSON.stringify({ schema_version: "stateroot.merge-attempt.v0" }));
    assert.fail("guard must throw");
  } catch (err) {
    stale = isStaleIntegrationCli(err);
  }
  assert.equal(stale, true);
  const { push } = loadWorkbench();
  const html = push({ ...BASE, integrationStale: stale });
  assert.equal(occurrences(html, STALE_INTEGRATION_CLI_MESSAGE), 1, "message renders exactly once");
  const again = push({ ...BASE, integrationStale: stale, attempt: READY_ATTEMPT });
  assert.equal(occurrences(again, STALE_INTEGRATION_CLI_MESSAGE), 1, "still once alongside a stored attempt");
  const fresh = push(BASE);
  assert.equal(occurrences(fresh, STALE_INTEGRATION_CLI_MESSAGE), 0, "absent when the CLI is current");
});

test("cleanup_pending fork shows the merge --cleanup retry command", () => {
  const { push } = loadWorkbench();
  const html = push({
    ...BASE,
    work: [
      {
        fork: {
          name: "f-clean",
          ref: "refs/stateroot/forks/f-clean",
          contained: false,
          cleanup: { state: "pending", pending: "worktree still registered" },
        },
        attempts: [],
        phase: "cleanup_pending",
        cleanupCommand: "stateroot merge --cleanup f-clean",
      },
    ],
  });
  assert.ok(html.includes("cleanup_pending"));
  assert.ok(html.includes("worktree still registered"), "pending detail still renders");
  assert.ok(
    html.includes('data-cmd="stateroot merge --cleanup f-clean"'),
    "retry command is copy-friendly"
  );
});

test("copy buttons post copyCmd to the extension — nothing executes in the webview", () => {
  const { panel, posted, push } = loadWorkbench();
  push({ ...BASE, attempt: ATTENTION_ATTEMPT });
  const button = {
    getAttribute: (name) =>
      name === "data-act" ? "copyCmd" : name === "data-cmd" ? "stateroot merge --abort ma-attn-1" : null,
  };
  panel.listeners.click({ target: { nodeType: 1, closest: () => button } });
  const copy = posted.filter((msg) => msg.type === "copyCmd");
  assert.equal(copy.length, 1);
  assert.equal(copy[0].text, "stateroot merge --abort ma-attn-1");
  assert.ok(
    !posted.some((msg) => msg.type === "continue" || msg.type === "abort"),
    "the webview never asks the extension to run continue/abort"
  );
});

test("Work tree nests exact launch parentage, previous attempts and keeps collapse across pushes", () => {
  const { panel, posted, push } = loadWorkbench();
  const parentLaunch = "11111111-1111-4111-8111-111111111111";
  const oldLaunch = "22222222-2222-4222-8222-222222222222";
  const childLaunch = "33333333-3333-4333-8333-333333333333";
  const graph = {
    schema_version: "stateroot.delegation-list.v1",
    exact: true,
    records: [
      {
        id: "parent", harness: "claude", status: "running", task: "Coordinate nested work",
        worker_launch: parentLaunch, parent_launch: null, worker_depth: 1, max_depth: 4, remaining: 3,
        attempt: 2, ts: "2026-12-30T10:00:00Z", last_activity: "2026-12-30T10:05:00Z", last_event: "progress",
        retries: [{ attempt: 1, worker_launch: oldLaunch, parent_launch: null, harness: "kimi", outcome: "failed" }],
      },
      {
        id: "child-old", harness: "codex", status: "completed", task: "Finish first attempt",
        worker_launch: childLaunch, parent_launch: oldLaunch, worker_depth: 2, max_depth: 4, remaining: 2,
        attempt: 1, outcome_root: "a".repeat(40), finished_at: "2026-12-30T09:50:00Z",
      },
      {
        id: "legacy", harness: "codex", status: "unknown", task: "Legacy <script>alert(1)</script>",
      },
    ],
    related: [{
      id: "fork-child", harness: "kimi", status: "running", task: "Work in fork checkout",
      worker_launch: "44444444-4444-4444-8444-444444444444", parent_launch: parentLaunch,
      caller_fork: "plan-fork", worker_depth: 2, max_depth: 4, remaining: 2, attempt: 1,
    }],
    sessions: [{ address: "a".repeat(32), harness: "cursor", session: "native-1", fork: null, registered_at: "2026-12-30T08:00:00Z" }],
    degraded: [],
  };
  let html = push({ ...BASE, delegationGraph: graph, delegations: graph.records });
  assert.match(html, /Coordinator/);
  assert.match(html, /Level 0/);
  assert.match(html, /Depth 1 of 4 · 3 levels left/);
  assert.match(html, /attempt 2/);
  assert.match(html, /previous attempt/);
  assert.match(html, /Finish first attempt/);
  assert.match(html, /1 reviewable/);
  assert.ok(html.includes("fork-child"));
  assert.ok(html.includes("caller fork plan-fork") || html.includes("plan-fork"));
  assert.ok(!html.includes('data-act="log" data-id="fork-child"'), "related checkout workers keep actions in their owner");
  assert.ok(html.includes('data-act="log" data-id="parent"'));
  assert.ok(html.includes("&lt;script&gt;alert(1)&lt;/script&gt;"));
  assert.ok(!html.includes("<script>alert(1)</script>"));
  assert.match(html, /Registered sessions/);
  assert.match(html, /does not show whether a session is active or finished/);
  const parentKey = "launch:" + parentLaunch;
  panel.listeners.click({ target: { nodeType: 1, closest: () => ({
    getAttribute: key => key === "data-act" ? "toggleWork" : key === "data-id" ? parentKey : null,
  }) } });
  html = panel.innerHTML;
  assert.ok(!html.includes("fork-child"), "collapse hides nested children");
  html = push({ delegationGraph: graph, delegations: graph.records });
  assert.ok(!html.includes("fork-child"), "collapse survives poll pushes");
  assert.equal(posted.filter(msg => msg.type === "toggleWork").length, 0);
});

test("Work tree keeps unresolved, cyclic and legacy parentage visible", () => {
  const { push } = loadWorkbench();
  const html = push({
    ...BASE,
    delegations: [
      { id: "orphan", harness: "claude", status: "running", task: "Missing parent", worker_launch: "launch-orphan", parent_launch: "launch-missing", attempt: 1 },
      { id: "cycle-a", harness: "codex", status: "running", task: "Cycle A", worker_launch: "launch-a", parent_launch: "launch-b", attempt: 1 },
      { id: "cycle-b", harness: "kimi", status: "failed", task: "Cycle B", worker_launch: "launch-b", parent_launch: "launch-a", attempt: 1 },
      { id: "plain", harness: "claude", status: "failed", task: "Legacy card", worker_depth: 1, max_depth: 2 },
    ],
  });
  assert.match(html, /Unresolved parentage/);
  assert.match(html, /parent launch not in this history/);
  assert.match(html, /cyclic parentage/);
  assert.match(html, /Cycle A/);
  assert.match(html, /Cycle B/);
  assert.match(html, /Depth 1 of 2 · 1 level left/);
  assert.ok(html.includes('data-act="reassign" data-id="plain"'));
  assert.ok(html.includes('data-act="log" data-id="plain"'));
  assert.match(html, /worker launch unrecorded/);
});

test("render preserves panel scroll position across poll pushes", () => {
  const { panel, push } = loadWorkbench();
  let top = 0;
  let left = 0;
  let html = "";
  Object.defineProperty(panel, "scrollTop", {
    get: () => top,
    set: (v) => { top = v; },
  });
  Object.defineProperty(panel, "scrollLeft", {
    get: () => left,
    set: (v) => { left = v; },
  });
  // A real DOM resets scroll when innerHTML is replaced; emulate that.
  Object.defineProperty(panel, "innerHTML", {
    get: () => html,
    set: (v) => { html = v; top = 0; left = 0; },
  });
  // The split views scroll on an inner `.list` element, not the panel — and
  // a real innerHTML replacement resets that inner scroller too.
  let listTop = 0;
  const listEl = {
    get scrollTop() { return listTop; },
    set scrollTop(v) { listTop = v; },
    scrollLeft: 0,
  };
  Object.defineProperty(panel, "innerHTML", {
    get: () => html,
    set: (v) => { html = v; top = 0; left = 0; listTop = 0; },
  });
  panel.querySelector = (sel) => (sel === ".list" ? listEl : null);
  push({ ...BASE, tab: "lineage" });
  panel.scrollTop = 480;
  listTop = 640;
  push({ ...BASE, tab: "lineage" });
  assert.equal(panel.scrollTop, 480, "scrollTop preserved across re-render");
  assert.equal(listEl.scrollTop, 640, "inner .list scrollTop preserved across re-render");
});


test("lineage pages legacy history locally and keeps comparison selections across refresh and page boundaries", () => {
  const { panel, posted, push } = loadWorkbench();
  const roots = Array.from({ length: 103 }, (_, i) => ({ id: "root-" + i, mainline: true, parents: [] }));
  const click = offset => panel.listeners.click({ target: { nodeType: 1, closest: () => ({
    getAttribute: key => key === "data-act" ? "lineagePage" : key === "data-id" ? String(offset) : null,
  }) } });
  let html = push({ ...BASE, tab: "lineage", roots, rootA: "root-0", rootB: "root-102" });
  assert.equal(occurrences(html, 'class="item rail-row'), 50);
  assert.ok(html.includes('Roots 1–50 of 103'));
  panel.scrollTop = 500;
  click(50);
  html = panel.innerHTML;
  assert.equal(panel.scrollTop, 0, "explicit navigation starts at the new page top");
  assert.ok(html.includes('Roots 51–100 of 103'));
  assert.ok(html.includes('data-id="root-50"'));
  assert.ok(!html.includes('data-act="selectRoot" data-id="root-0"'));
  assert.ok(html.includes('title="root-0"') && html.includes('title="root-102"'), "cross-page selections remain usable");
  html = push({ roots });
  assert.ok(html.includes('Roots 51–100 of 103'), "poll preserves page");
  html = push({ roots: [{ id: "inserted" }, ...roots] });
  assert.ok(html.includes('Roots 52–101 of 104'), "new roots preserve the viewed anchor");
  click(100);
  assert.equal(occurrences(panel.innerHTML, 'class="item rail-row'), 4);
  html = push({ roots: roots.slice(0, 1) });
  assert.ok(html.includes('Roots 1–1 of 1'), "shrinking histories clamp safely");
  assert.ok(!posted.some(msg => msg.type === "lineagePage"), "legacy pagination needs no CLI reads");
});

test("paged lineage requests metadata while retaining topology across page boundaries", () => {
  const { panel, posted, push } = loadWorkbench();
  const all = Array.from({ length: 52 }, (_, i) => ({ id: "r" + i, mainline: true, parents: i < 51 ? ["r" + (i + 1)] : [] }));
  const lineage = { schema_version: "stateroot.lineage.v1", trunk: { tip: "r0" }, forks: [],
    roots: all.slice(0, 50), topology: all,
    pagination: { schema_version: "stateroot.lineage.pagination.v1", offset: 0, limit: 50, total: 52, has_more: true, history: "h1" } };
  let html = push({ ...BASE, tab: "lineage", lineage });
  assert.ok(html.includes('Roots 1–50 of 52'));
  panel.listeners.click({ target: { nodeType: 1, closest: () => ({ getAttribute: key => key === "data-act" ? "lineagePage" : key === "data-id" ? "50" : null }) } });
  assert.equal(posted.at(-1).type, "lineagePage");
  assert.equal(posted.at(-1).offset, 50);
  html = push({ lineageLoading: true });
  assert.ok(html.includes("Loading…"));
  html = push({ lineageLoading: false, lineage: { ...lineage, roots: all.slice(50), pagination: { ...lineage.pagination, offset: 50, has_more: false } } });
  assert.equal(occurrences(html, 'class="item rail-row'), 2);
  assert.ok(html.includes('Roots 51–52 of 52'));
  assert.ok(html.includes('Connections continue beyond this page.'));
  html = push({ lineageLoadError: "Page unavailable; retry navigation." });
  assert.ok(html.includes("Page unavailable"));
  assert.equal(occurrences(html, 'class="item rail-row'), 2, "failure retains the last good page");
});

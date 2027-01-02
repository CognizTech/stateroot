const assert = require("node:assert/strict");
const test = require("node:test");
const { parseUsageReport, emptyUsage, isUsageCommandUnavailable } = require("../out/usage");
const { loadWorkbench } = require("./support/workbench.cjs");

test("usage parser keeps missing tokens unlabeled and rejects invented schema", () => {
  const report = parseUsageReport(JSON.stringify({
    schema: "stateroot.usage.v1",
    coverage: { state: "complete", tokens: "unavailable", turns: "unavailable", coordination: "observed" },
    turns: { human: 0, peer: 0 },
    coordination: { messages: 0, wake_requests: 0, native_acceptances: 0, presentations: 0 },
    sessions: [{ harness: "cursor", session: "abc", token_coverage: "unsupported", turns: {} }],
    page: { offset: 0, limit: 50, total: 1 },
  }));
  assert.equal(report.tokens, undefined);
  assert.equal(report.sessions[0].tokens, undefined);
  assert.equal(report.sessions[0].token_coverage, "unsupported");
  assert.throws(() => parseUsageReport(JSON.stringify({ schema: "other" })), /unsupported usage schema/);
});

test("older CLI usage command is reported as unavailable rather than empty zeros", () => {
  const error = Object.assign(new Error("unrecognized subcommand 'usage'"), { code: 2 });
  assert.equal(isUsageCommandUnavailable(error), true);
  const view = emptyUsage({ legacy: true });
  assert.equal(view.legacy, true);
  assert.equal(view.tokens, undefined);
});

test("workbench usage tab renders coverage without inventing token zeros", () => {
  const workbench = loadWorkbench();
  const html = workbench.push({
    tab: "usage",
    usage: parseUsageReport(JSON.stringify({
      schema: "stateroot.usage.v1",
      coverage: { state: "partial", tokens: "observed", turns: "observed", coordination: "observed", notes: ["codex session ses-1 truncated or incomplete"] },
      tokens: { raw_input: 10, cached_input: 4, uncached_input: 6, output: 2 },
      turns: { human: 1, peer: 0, unknown: 0, model_calls: 1 },
      coordination: { messages: 2, wake_requests: 1, native_acceptances: 1, presentations: 1 },
      sessions: [{ harness: "codex", session: "ses-1", tokens: { raw_input: 10, cached_input: 4, output: 2 }, token_coverage: "observed", turns: { human: 1, peer: 0, model_calls: 1 } }],
      page: { offset: 0, limit: 50, total: 1 },
    })),
  });
  assert.match(html, /raw input 10/);
  assert.match(html, /wake requests 1/);
  assert.match(html, /truncated or incomplete/);
  assert.doesNotMatch(html, /raw_input=0/);
});

test("filtered usage with unavailable tokens stays unlabeled", () => {
  const workbench = loadWorkbench();
  const html = workbench.push({
    tab: "usage",
    usage: parseUsageReport(JSON.stringify({
      schema: "stateroot.usage.v1",
      coverage: { state: "partial", tokens: "unavailable", turns: "unavailable", coordination: "observed", notes: ["exchange filter has no independently attributable sessions"] },
      turns: {},
      coordination: { messages: 1, presentations: 0 },
      sessions: [],
      page: { offset: 0, limit: 50, total: 0 },
    })),
  });
  assert.match(html, /tokens unavailable|unavailable/);
  assert.match(html, /exchange filter has no independently attributable sessions/);
  assert.doesNotMatch(html, /raw input 360/);
  assert.doesNotMatch(html, /raw_input.:360/);
});

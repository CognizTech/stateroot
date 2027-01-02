import * as vscode from "vscode";
import { isDeepStrictEqual } from "util";
import * as path from "path";
import * as fs from "fs";
import { spawnSync } from "child_process";
import {
  cliPath,
  isCliProbeAvailable,
  parseDelegateList,
  parseDelegateListJson,
  type DelegateListReport,
  refreshCliProbe,
  readDelegationTargets,
  readMergeVerificationSupport,
  readPeerSessions,
  isPeerCommandUnavailable,
  type DelegationTargets,
  runCliReport,
  runCli,
  useCli,
  getPlatformInfo,
} from "./cli";
import { SidebarProvider } from "./sidebarProvider";
import {
  enableCopilotHooks,
  isVSCodeWithCopilot,
  maybeOfferCopilotHooks,
} from "./copilotAssist";
import {
  learningFilePath,
  liveStatus,
  listDelegations,
  listLearnings,
  listMemory,
  listPlans,
  memoryFilePath,
  memoryNeedle,
  planBodyPath,
  shortHash,
  STORE,
  wikiPagePath,
  planExcerpt,
} from "./store";
import { snapshot, type Snapshot } from "./snapshot";
import { readParallelWork, type LineageProjection } from "./parallelWork";
import { isStaleIntegrationCli, parseMergeAttempt, type MergeAttempt } from "./mergeAttempt";
import { WorkbenchPanel } from "./workbench";
import { singleFlight, StoreRefresh } from "./refresh";
import { broadcast } from "./broadcast";
import { projectRoot, needsProjectInit } from "./project";
import { selectedPlan, storeChange, type StoreState } from "./storeReader";
import { terminalPathUpdater } from "./terminalPath";
import { MARKER_KEY, previousVersion } from "./installPing";
import {
  buildEvent,
  capturePreflight,
  classifyPath,
  enqueue,
  flushQueue,
  getOrCreateEditorId,
  parseInstallId,
  resolveInstallIdLink,
  type CliStatus,
  type Preflight,
} from "./editorTelemetry";
import { anyCliBinaryExists } from "./cliInstall";
import { emptyInventory, parseInventory, parseMcpDiagnosis, type IntelligenceInventory } from "./intelligence";
import { parsePlanGraph, type PlanGraphView } from "./planGraph";
import { emptyUsage, isUsageCommandUnavailable, parseUsageReport, type UsageView } from "./usage";
import {
  classifySetupFailure,
  editorHarness,
  ensureSetup,
  SETUP_KEY,
  SWITCH_PROMPTS,
  type SetupState,
} from "./setup";

export function activate(context: vscode.ExtensionContext) {
  const output = vscode.window.createOutputChannel("StateRoot");
  const THIS_HARNESS = editorHarness(vscode.env.appName);
  const updateTerminalPath = terminalPathUpdater(context.environmentVariableCollection);
  const sidebar = new SidebarProvider(context.extensionUri, (msg) => void onMessage(msg));
  const workbench = new WorkbenchPanel(context.extensionUri, (msg) => void onMessage(msg));

  let selectedPlanId: string | undefined;
  let delegationTargets: { root: string; report: DelegationTargets } | undefined;
  let selectedTab = "control";
  let selectedLearningId: string | undefined;
  let selectedMemoryIndex: number | undefined;
  let rootA: string | undefined;
  let rootB: string | undefined;
  let compareText: string | undefined;
  let liveDelegations: DelegateListReport | undefined;
  let delegationGraph: DelegateListReport | undefined;
  let lineage: LineageProjection | undefined;
  let lineageUnavailable = false;
  let lineageLoading = false;
  let lineageLoadError: string | undefined;
  let lineageRequest = 0;
  let liveRoot: string | undefined;
  let integrationStale = false;
  let mergeProbe: { root: string; executable: string; supported: boolean } | undefined;
  let intelligence: IntelligenceInventory = emptyInventory();
  let intelligenceRoot: string | undefined;
  let planGraph: PlanGraphView | undefined;
  let planGraphRoot: string | undefined;
  let usage: UsageView | undefined;
  let usageRoot: string | undefined;
  const selectedForks = new Set<string>();
  let poll: NodeJS.Timeout | undefined;
  let store: StoreState | undefined;
  const reader = new StoreRefresh((root, patch) => {
    if (projectRoot() !== root) return;
    if (patch.root) store = patch as StoreState;
    else if (store?.root === root) Object.assign(store, patch);
    else return;
    push();
    if (!patch.root && (patch.roots || patch.storeDelegations)) void refreshLive();
  }, error => output.appendLine("Store refresh: " + error.message));
  const reconcile = (changes?: string[]) => {
    const root = projectRoot();
    if (root) reader.request(root, selectedPlanId, changes);
    else {
      reader.reset();
      store = undefined;
      push();
    }
  };
  let cliAvailable = true;
  let setup: SetupState = { phase: "checking", detail: "Checking StateRoot setup…" };
  let setupPending: Promise<void> | undefined;

  const dismissedKey = (root: string) => `stateroot.inbox.dismissed:${root}`;
  const dismissedFor = (root?: string): string[] =>
    root ? context.globalState.get<string[]>(dismissedKey(root), []) : [];
  /** Last prepared merge attempt per project, so the Work view reopens with it. */
  const attemptKey = (root: string) => `stateroot.mergeAttempt:${root}`;
  let unavailableAttempt: { root: string; id: string } | undefined;

  const status = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 10);
  status.command = "stateroot.openWorkbench";

  const currentSnapshot = (): Snapshot | { initialized: false } => {
    const root = projectRoot();
    if (!root || store?.root !== root) return { initialized: false };
    const attempt = context.globalState.get<MergeAttempt>(attemptKey(root));
    return snapshot({
      selectedPlanId,
      harnesses: delegationTargets?.root === root ? delegationTargets?.report.available : undefined,
      rootA,
      rootB,
      compareText,
      liveDelegations: liveRoot === root ? liveDelegations : undefined,
      delegationGraph: liveRoot === root ? delegationGraph : undefined,
      lineage: liveRoot === root ? lineage : undefined,
      lineageUnavailable: liveRoot === root && lineageUnavailable,
      lineageLoading: liveRoot === root && lineageLoading,
      lineageLoadError: liveRoot === root ? lineageLoadError : undefined,
      selectedForks: [...selectedForks],
      attempt,
      attemptStatusUnavailable: unavailableAttempt?.root === root && unavailableAttempt?.id === attempt?.id,
      mergeVerificationSupported: mergeProbe?.root === root && mergeProbe.executable === cliPath() ? mergeProbe.supported : undefined,
      integrationStale,
      intelligence: intelligenceRoot === root ? intelligence : undefined,
      planGraph: planGraphRoot === root ? planGraph : undefined,
      usage: usageRoot === root ? usage : undefined,
      tab: selectedTab,
      dismissedInbox: dismissedFor(root),
      thisHarness: THIS_HARNESS,
      selectedLearningId,
      selectedMemoryIndex,
    }, store);
  };

  const push = () => {
    const probed = isCliProbeAvailable();
    if (probed !== undefined) {
      cliAvailable = probed;
    }
    if (cliAvailable) updateTerminalPath(cliPath());
    const root = projectRoot();
    if (root && store?.root !== root) {
      reader.request(root, selectedPlanId, []);
      if (setup.phase === "ready") {
        status.text = "$(sync~spin) StateRoot";
        status.tooltip = "Reading project state…";
        status.show();
        return;
      }
    } else if (root && store && selectedPlan(store.plans, selectedPlanId) !== store.selected) {
      reader.request(root, selectedPlanId, []);
    }
    const state = currentSnapshot();
    syncPoll(state);
    sidebar.post({ ...state, setup });
    workbench.post(state);
    updateStatus(state);
  };

  const updateStatus = (state: Snapshot | { initialized: false }) => {
    if (setup.phase !== "ready") {
      status.text = setup.phase === "error" ? "$(warning) StateRoot: retry setup" : `$(sync~spin) ${setup.detail}`;
      status.tooltip = setup.detail;
      status.command = setup.phase === "error" ? "stateroot.retrySetup" : "stateroot.openSetup";
      status.show();
      return;
    }
    if (!("initialized" in state) || !state.initialized) {
      status.text = "$(circle-slash) stateroot";
      status.tooltip = "No StateRoot project — click to initialize";
      status.command = "stateroot.init";
      status.show();
      return;
    }
    if (!cliAvailable) {
      status.text = "$(warning) stateroot CLI missing";
      status.tooltip = "Install the StateRoot CLI for writes and live delegation";
      status.command = "stateroot.installCli";
      status.show();
      return;
    }
    const n = state.inbox.length;
    const root = state.latestRoot ? ` · ${state.latestRoot}` : "";
    status.text = n ? `$(flame) ${n} need you${root}` : `$(flame) stateroot${root}`;
    status.tooltip = "StateRoot — open workbench";
    status.command = "stateroot.openWorkbench";
    status.show();
  };

  const syncPoll = (state: Snapshot | { initialized: false }) => {
    const running = state.initialized && (
      state.delegations.some((d) => d.status === "running") ||
      (workbench.visible && (selectedTab === "work" || selectedTab === "crew") &&
        state.delegationGraph?.related?.some(d => d.status === "running"))
    );
    if (running && !poll) {
      poll = setInterval(() => void refreshLive(), 3000);
    } else if (!running && poll) {
      clearInterval(poll);
      poll = undefined;
    }
  };

  // Probe once when an actual staged attempt is visible. A setup change
  // invalidates the result even when the binary path stays the same.
  const refreshMergeVerification = singleFlight(async () => {
    const root = projectRoot();
    if (!root || !workbench.visible || (selectedTab !== "work" && selectedTab !== "crew")) return;
    if (context.globalState.get<MergeAttempt>(attemptKey(root))?.state !== "staged") return;
    const executable = cliPath();
    if (mergeProbe?.root === root && mergeProbe.executable === executable) return;
    const supported = await readMergeVerificationSupport(root);
    if (supported === undefined || projectRoot() !== root || cliPath() !== executable) return;
    mergeProbe = { root, executable, supported };
    push();
  });

  const refreshLive = singleFlight(async () => {
    const root = projectRoot();
    if (!root) {
      return;
    }
    if (lineageLoading && liveRoot === root) return;
    const request = ++lineageRequest;
    const offset = liveRoot === root ? lineage?.pagination?.offset || 0 : 0;
    const workOpen = workbench.visible && (selectedTab === "work" || selectedTab === "crew");
    const readDelegations = async (): Promise<{ report?: DelegateListReport; graph?: DelegateListReport }> => {
      if (workOpen) {
        const jsonText = await runCliReport(["delegate", "list", "--json"], root, output, 20_000, {
          allowInstall: false,
          notifyOnError: false,
        });
        const graph = jsonText ? parseDelegateListJson(jsonText) : undefined;
        if (graph) return { report: graph, graph };
        if (jsonText && !jsonText.trim().startsWith("{")) {
          return { report: parseDelegateList(jsonText) };
        }
      }
      const text = await runCliReport(["delegate", "list"], root, output, 20_000, {
        allowInstall: false,
        notifyOnError: false,
      });
      return { report: text === undefined ? undefined : parseDelegateList(text) };
    };
    const [{ report, graph }, currentLineage] = await Promise.all([
      readDelegations(),
      readParallelWork(root, output, offset),
    ]);
    if (projectRoot() !== root || request !== lineageRequest) return;
    const nextGraph = workOpen
      ? (graph ?? (report ? undefined : (liveRoot === root ? delegationGraph : undefined)))
      : (liveRoot === root ? delegationGraph : undefined);
    if (liveRoot === root && lineageUnavailable === !currentLineage && !lineageLoadError &&
        (!report || isDeepStrictEqual(liveDelegations, report)) &&
        isDeepStrictEqual(delegationGraph, nextGraph) &&
        (!currentLineage || isDeepStrictEqual(lineage, currentLineage))) return;
    if (liveRoot !== root) {
      liveDelegations = undefined;
      delegationGraph = undefined;
      lineage = undefined;
      lineageLoading = false;
      lineageLoadError = undefined;
    }
    liveRoot = root;
    lineageUnavailable = !currentLineage;
    if (report) liveDelegations = report;
    delegationGraph = nextGraph;
    if (currentLineage) {
      if (offset && lineage?.pagination && currentLineage.pagination?.history !== lineage.pagination.history) {
        const latest = await readParallelWork(root, output);
        if (projectRoot() !== root || request !== lineageRequest) return;
        if (latest) { lineage = latest; lineageLoadError = "History changed; showing the latest roots."; }
        else { lineageUnavailable = true; lineageLoadError = "History changed; refresh to load the latest roots."; }
      } else {
        lineage = currentLineage;
        lineageLoadError = undefined;
      }
    }
    push();
  });

  const loadLineagePage = async (offset: number) => {
    const root = projectRoot();
    const page = liveRoot === root ? lineage?.pagination : undefined;
    if (!root || !page || lineageLoading || !Number.isSafeInteger(offset) || offset < 0 || offset >= page.total) return;
    const request = ++lineageRequest;
    lineageLoading = true;
    lineageLoadError = undefined;
    push();
    let next = await readParallelWork(root, output, offset);
    const changed = !!next?.pagination && next.pagination.history !== page.history;
    if (changed) next = await readParallelWork(root, output);
    if (projectRoot() !== root || request !== lineageRequest) return;
    lineageLoading = false;
    if (next) {
      lineage = next;
      lineageUnavailable = false;
      lineageLoadError = changed ? "History changed; showing the latest roots." : undefined;
    } else {
      lineageLoadError = "Could not load this page. The previous page is retained; retry navigation.";
    }
    push();
  };

  // Catalogs are read only when requested. They are larger than the polling
  // projection and must not be logged as full JSON in the extension output.
  const refreshIntelligence = singleFlight(async () => {
    const root = projectRoot();
    if (!root) return;
    intelligenceRoot = root;
    const next = emptyInventory();
    const commands = {
      skills: ["skill", "scan", "--json"],
      rules: ["rules", "list", "--json"],
      mcp: ["mcp", "status", "--json"],
      mcpHealth: ["mcp", "doctor", "--json"],
      tools: ["mcp", "tools", "--json"],
      health: ["doctor", "--json"],
    } as const;
    await Promise.all((Object.keys(commands) as Array<keyof typeof commands>).map(async (kind) => {
      try {
        const text = await runCli([...commands[kind]], root, 90_000, cliPath());
        if (kind === "mcpHealth") {
          Object.assign(next, parseMcpDiagnosis(text));
        } else {
          Object.assign(next, { [kind === "health" ? "harnesses" : kind]: parseInventory(kind, text)[kind === "health" ? "harnesses" : kind] });
        }
        next.sources[kind] = { state: "ready" };
      } catch (error) {
        next.sources[kind] = { state: "unavailable", detail: error instanceof Error ? error.message : String(error) };
      }
    }));
    if (projectRoot() === root) {
      intelligence = next;
      push();
    }
  });

  const refreshPlanGraph = singleFlight(async () => {
    const root = projectRoot();
    if (!root) return;
    void refreshDelegationTargets(root).catch(() => undefined);
    try {
      const text = await runCli(["plan", "graph", "--json"], root, 30_000, cliPath());
      planGraph = parsePlanGraph(text);
    } catch (error) {
      planGraph = { observationId: "", rows: [], unavailable: error instanceof Error ? error.message : String(error) };
    }
    planGraphRoot = root;
    if (projectRoot() === root) push();
  });

  const refreshUsage = singleFlight(async () => {
    const root = projectRoot();
    if (!root) return;
    usage = emptyUsage({ loading: true });
    usageRoot = root;
    if (projectRoot() === root) push();
    try {
      const text = await runCli(["usage", "--json", "--limit", "50"], root, 30_000, cliPath());
      usage = parseUsageReport(text);
    } catch (error) {
      if (isUsageCommandUnavailable(error)) {
        usage = emptyUsage({ legacy: true });
      } else {
        usage = emptyUsage({ unavailable: error instanceof Error ? error.message : String(error) });
      }
    }
    usageRoot = root;
    if (projectRoot() === root) push();
  });

  const refreshDelegationTargets = async (root: string): Promise<DelegationTargets> => {
    try {
      const report = await readDelegationTargets(root);
      if (projectRoot() === root) delegationTargets = { root, report };
      return report;
    } catch (error) {
      if (delegationTargets?.root === root) delegationTargets = undefined;
      throw error;
    } finally {
      if (projectRoot() === root) push();
    }
  };

  const withProject = async (fn: (root: string) => Promise<void>) => {
    const root = projectRoot();
    if (!root) {
      vscode.window.showInformationMessage("No StateRoot project here — run StateRoot: Initialize first.");
      return;
    }
    await fn(root);
    reconcile();
  };

  const sendBroadcast = singleFlight(() => withProject(root => broadcast(root, context.workspaceState, output, false)));
  const recentBroadcasts = singleFlight(() => withProject(root => broadcast(root, context.workspaceState, output, true)));

  const inspectPeers = singleFlight(() => withProject(async (root) => {
    try {
      const peers = await readPeerSessions(root);
      if (projectRoot() !== root) return;
      const picked = await vscode.window.showQuickPick([
        { label: "Inspect an exchange by ID", address: undefined },
        ...peers.filter(peer => !peer.session.startsWith("stateroot-editor-")).map(peer => ({
          label: `${peer.harness} · ${peer.fork ?? "trunk"}`,
          description: peer.session,
          detail: peer.address,
          address: peer.address,
        })),
      ], {
        title: "StateRoot peer messaging",
        placeHolder: peers.length
          ? "Select a registered session to copy its address"
          : "No sessions have registered in this project yet",
        matchOnDescription: true,
        matchOnDetail: true,
      });
      if (!picked || projectRoot() !== root) return;
      if (picked.address) {
        await vscode.env.clipboard.writeText(picked.address);
        void vscode.window.showInformationMessage("Copied the peer address. Give it to your agent to ask this session a question.");
        return;
      }
      const validThread = (value: string) => /^[0-9a-f]{32}@[0-9a-f]{32}$/.test(value.trim());
      const thread = await vscode.window.showInputBox({
        prompt: "Paste the exchange ID reported by your agent",
        validateInput: value => validThread(value) ? undefined : "Enter the full StateRoot peer exchange ID.",
      });
      if (!thread || !validThread(thread) || projectRoot() !== root) return;
      const exchange = await runCli(["peer", "show", thread.trim()], root, 10_000);
      if (projectRoot() !== root) return;
      output.appendLine(exchange.trimEnd());
      output.show(true);
    } catch (error) {
      if (projectRoot() !== root) return;
      if (isPeerCommandUnavailable(error)) {
        void vscode.window.showInformationMessage("Update the StateRoot CLI to inspect peer messages.");
      } else {
        const message = error instanceof Error ? error.message : String(error);
        output.appendLine(`Peer messaging inspection: ${message}`);
        void vscode.window.showErrorMessage("Could not inspect peer messages. See the StateRoot output for details.");
      }
    }
  }));

  const recheckMerge = singleFlight(() => withProject(async (root) => {
    const key = attemptKey(root);
    const saved = context.globalState.get<MergeAttempt>(key);
    if (!saved) return;
    const stillSelected = () => context.globalState.get<MergeAttempt>(key)?.id === saved.id;
    try {
      const text = await runCli(["merge", "--status", saved.id, "--json"], root, 10_000);
      const current = parseMergeAttempt(text, saved.id);
      if (!stillSelected()) return;
      await context.globalState.update(key, current);
      if (unavailableAttempt?.root === root) unavailableAttempt = undefined;
    } catch (error) {
      if (!stillSelected()) return;
      unavailableAttempt = { root, id: saved.id };
      output.appendLine("Merge status check: " + (error instanceof Error ? error.message : String(error)));
    } finally {
      if (projectRoot() === root) push();
    }
    if (projectRoot() === root) void refreshMergeVerification();
  }));

  const onMessage = async (msg: Record<string, unknown>) => {
    const type = String(msg.type || "");
    if (type === "broadcast") return sendBroadcast();
    if (type === "broadcastHistory") return recentBroadcasts();
    if (type === "inspectPeers") {
      await inspectPeers();
      return;
    }
    if (type === "lineagePage") {
      void loadLineagePage(Number(msg.offset));
      return;
    }
    if (type === "ready" || type === "visible") {
      reconcile();
      push();
      if (selectedTab === "work" || selectedTab === "crew" || selectedTab === "lineage") void refreshLive();
      if (workbench.visible && (selectedTab === "work" || selectedTab === "crew")) void refreshMergeVerification();
      return;
    }
    if (type === "inspectBoundary" && typeof msg.id === "string") {
      const state = currentSnapshot();
      const item = state.initialized ? state.inbox.find(row => row.id === msg.id) : undefined;
      if (item?.kind !== "boundary_worker_blocked" && item?.kind !== "boundary_journal_manual") return;
      await withProject(async (root) => {
        const selector = item.kind === "boundary_worker_blocked"
          ? "--summary" : `--job=${item.id.slice("boundary_journal_manual:".length)}`;
        await runCliReport(["handoff", "inspect", selector], root, output, 20_000, { allowInstall: false });
        output.show(true);
      });
      return;
    }
    if (type === "openWorkbench") {
      const tab = typeof msg.tab === "string" ? msg.tab : "control";
      selectedTab = tab;
      if (typeof msg.planId === "string") {
        selectedPlanId = msg.planId;
      }
      if (typeof msg.rootId === "string") {
        rootA = msg.rootId;
      }
      if (typeof msg.learningId === "string") {
        selectedLearningId = msg.learningId;
      }
      if (msg.memoryIndex != null && msg.memoryIndex !== "") {
        selectedMemoryIndex = Number(msg.memoryIndex);
      }
      workbench.reveal(tab);
      push();
      if (tab === "intelligence") void refreshIntelligence();
      if (tab === "usage") void refreshUsage();
      if (tab === "lineage" && (!lineage || lineageUnavailable)) void refreshLive();
      if (tab === "work" || tab === "crew") {
        void refreshLive();
        void refreshMergeVerification();
      }
      if (tab === "plans" || tab === "work" || tab === "crew") void refreshPlanGraph();
      return;
    }
    if (type === "openTab") {
      if (typeof msg.tab === "string") {
        selectedTab = msg.tab;
      }
      if (typeof msg.planId === "string") {
        selectedPlanId = msg.planId;
      }
      if (msg.kind === "accept-handoff") {
        await vscode.commands.executeCommand("stateroot.resume");
        return;
      }
      push();
      if (selectedTab === "intelligence") void refreshIntelligence();
      if (selectedTab === "usage") void refreshUsage();
      if (selectedTab === "lineage" && (!lineage || lineageUnavailable)) void refreshLive();
      if (selectedTab === "work" || selectedTab === "crew") {
        void refreshLive();
        void refreshMergeVerification();
      }
      if (["plans", "work", "crew"].includes(selectedTab)) void refreshPlanGraph();
      return;
    }
    if (type === "doctorHarness" && typeof msg.id === "string") {
      const row = intelligenceRoot === projectRoot()
        ? intelligence.harnesses.find((harness) => harness.harness === msg.id)
        : undefined;
      if (!row) return;
      output.appendLine(`StateRoot integration: ${row.display} (${row.harness})`);
      output.appendLine(`status: ${row.status}; config: ${row.config}; Skills: ${row.skills}; MCP: ${row.mcp}; hooks: ${row.hooks}; instructions: ${row.instructions}`);
      for (const problem of row.problems) output.appendLine(`issue: ${problem}`);
      for (const action of row.repair) output.appendLine(`repair: ${action}`);
      output.show(true);
      return;
    }
    if (type === "refreshIntelligence") {
      void refreshIntelligence();
      return;
    }
    if (type === "dismiss" && typeof msg.id === "string") {
      await withProject(async (root) => {
        const key = dismissedKey(root);
        const id = String(msg.id);
        const current = dismissedFor(root);
        if (!current.includes(id)) {
          await context.globalState.update(key, [...current, id]);
        }
        push();
      });
      return;
    }
    if (type === "init") {
      await vscode.commands.executeCommand("stateroot.init");
      return;
    }
    if (type === "retrySetup") {
      await vscode.commands.executeCommand("stateroot.retrySetup");
      return;
    }
    if (type === "copySwitchPrompt" && typeof msg.index === "number" && SWITCH_PROMPTS[msg.index]) {
      await vscode.env.clipboard.writeText(SWITCH_PROMPTS[msg.index]);
      void vscode.window.showInformationMessage("Prompt copied — paste it into your agent chat.");
      return;
    }
    if (type === "copyCmd" && typeof msg.text === "string") {
      // Display-only handoff: copy the command; the panel never runs it.
      await vscode.env.clipboard.writeText(String(msg.text));
      return;
    }
    if (type === "demo") {
      await vscode.env.openExternal(vscode.Uri.parse("https://stateroot.dev"));
      return;
    }
    if (type === "handoff") {
      await vscode.commands.executeCommand("stateroot.handoff");
      return;
    }
    if (type === "checkpoint") {
      await vscode.commands.executeCommand("stateroot.checkpoint");
      return;
    }
    if (type === "selectPlan" && typeof msg.id === "string") {
      selectedPlanId = msg.id;
      push();
      return;
    }
    if (type === "approvePlan" && typeof msg.id === "string") {
      await withProject(async (root) => {
        await runCliReport(["plan", "approve", msg.id as string], root, output);
        push();
      });
      return;
    }
    if (type === "planDoneEvidence" && typeof msg.id === "string") {
      await withProject(async (root) => {
        const evidence = await vscode.window.showInputBox({
          prompt: "Completion evidence — gate results, release root, …",
          ignoreFocusOut: true,
        });
        if (!evidence?.trim()) {
          return;
        }
        await runCliReport(["plan", "done", String(msg.id), "--evidence", evidence.trim()], root, output);
        push();
      });
      return;
    }
    if (type === "obligationDone" && typeof msg.id === "string") {
      await withProject(async (root) => {
        const evidence = await vscode.window.showInputBox({
          prompt: "Evidence — what proves this obligation is done?",
          ignoreFocusOut: true,
        });
        if (!evidence?.trim()) {
          return;
        }
        await runCliReport(["obligation", "done", String(msg.id), "--evidence", evidence.trim()], root, output);
        push();
      });
      return;
    }
    if (type === "obligationSnooze" && typeof msg.id === "string") {
      await withProject(async (root) => {
        const until = new Date(Date.now() + 24 * 60 * 60 * 1000).toISOString();
        await runCliReport(["obligation", "snooze", String(msg.id), "--until", until], root, output);
        push();
      });
      return;
    }
    if (type === "openPlan" && typeof msg.id === "string") {
      await withProject(async (root) => {
        const filePath = planBodyPath(root, msg.id as string);
        try {
          if (fs.existsSync(filePath)) {
            const uri = vscode.Uri.file(filePath);
            const doc = await vscode.workspace.openTextDocument(uri);
            await vscode.window.showTextDocument(doc, { preview: false, viewColumn: vscode.ViewColumn.Beside });
            return;
          }
          const excerpt = planExcerpt(root, msg.id as string, 400);
          if (!excerpt) {
            vscode.window.showErrorMessage(`Plan body not found: ${path.basename(filePath)}`);
            return;
          }
          const doc = await vscode.workspace.openTextDocument({ content: excerpt, language: "markdown" });
          await vscode.window.showTextDocument(doc, { preview: false, viewColumn: vscode.ViewColumn.Beside });
        } catch (err: unknown) {
          const message = err instanceof Error ? err.message : String(err);
          vscode.window.showErrorMessage(`Could not open plan: ${message}`);
        }
      });
      return;
    }
    if (type === "delegatePlan" && typeof msg.id === "string") {
      await delegatePlan(String(msg.id), typeof msg.harness === "string" ? msg.harness : undefined, msg.customDepth === true);
      return;
    }
    if (type === "reassign" && typeof msg.id === "string") {
      await reassign(String(msg.id));
      return;
    }
    if (type === "toggleFork" && typeof msg.id === "string") {
      const id = String(msg.id);
      if (selectedForks.has(id)) selectedForks.delete(id);
      else selectedForks.add(id);
      push();
      return;
    }
    if (type === "recheckMerge") {
      await recheckMerge();
      return;
    }
    if (type === "prepareMerge") {
      await prepareMerge();
      return;
    }
    if (type === "cancelFork" && typeof msg.id === "string") {
      await cancelFork(String(msg.id));
      return;
    }
    if (type === "openWorktree" && typeof msg.path === "string") {
      await vscode.commands.executeCommand("vscode.openFolder", vscode.Uri.file(String(msg.path)), true);
      return;
    }
    if (type === "log" && typeof msg.id === "string") {
      await withProject(async (root) => {
        await runCliReport(["delegate", "status", String(msg.id)], root, output);
        output.show(true);
      });
      return;
    }
    if (type === "showRoot" && typeof msg.id === "string") {
      // The panel never renders root detail itself; the CLI owns that output.
      await withProject(async (root) => {
        await runCliReport(["show", String(msg.id)], root, output, 60_000);
        output.show(true);
      });
      return;
    }
    if (["openOriginal", "openSession", "openEvent"].includes(type)) {
      const id = typeof msg.id === "string" ? msg.id : rootA;
      if (!id) { return; }
      await withProject(async (root) => {
        const result = await runCliReport(["receipt", id, "--json"], root, output, 60_000);
        if (result === undefined) { return; }
        const source = JSON.parse(result).source as { native_locator?: string; session_id?: string; event_id?: string; native_status?: string };
        if (type === "openOriginal" && source.native_locator) {
          const document = await vscode.workspace.openTextDocument(vscode.Uri.file(source.native_locator));
          await vscode.window.showTextDocument(document); return;
        }
        const reference = type === "openEvent" ? source.event_id : source.session_id;
        if (!reference || type === "openOriginal") {
          compareText = source.native_status || "No exact source recorded; legacy evidence is unknown."; push(); return;
        }
        const text = await runCliReport([type === "openEvent" ? "observations" : "session", "show", reference], root, output, 60_000, { notifyOnError: false });
        compareText = text === undefined ? "Exact source unavailable on this host. Project Git content remains inspectable; native history is not guaranteed by restoration." : text;
        push();
      });
      return;
    }
    if (type === "receipt" || type === "fidelity") {
      const id = typeof msg.id === "string" ? msg.id : rootA;
      if (!id) { return; }
      rootA = id;
      selectedTab = "lineage";
      await withProject(async (root) => {
        const args = type === "receipt" ? ["receipt", id, "--json"] : ["show", id, "--fidelity", "--json"];
        const result = await runCliReport(args, root, output, 60_000);
        if (result !== undefined) { compareText = result; push(); }
      });
      return;
    }
    if (type === "selectRoot" && typeof msg.id === "string") {
      const id = String(msg.id);
      if (!rootA || (rootA && rootB)) {
        rootA = id;
        rootB = undefined;
        compareText = undefined;
      } else if (id !== rootA) {
        rootB = id;
      } else {
        rootA = id;
      }
      push();
      return;
    }
    if (type === "compare") {
      await runPair(["compare"]);
      return;
    }
    if (type === "diff") {
      await openDiff();
      return;
    }
    if (type === "revert") {
      await revertRoot();
      return;
    }
    if (type === "startParallel") {
      selectedTab = "plans";
      workbench.reveal("plans");
      push();
      return;
    }
    if (type === "selectLearning" && typeof msg.id === "string") {
      selectedLearningId = String(msg.id);
      push();
      return;
    }
    if (type === "selectMemory" && msg.index != null) {
      selectedMemoryIndex = Number(msg.index);
      push();
      return;
    }
    if (type === "addLearning") {
      await addLearning();
      return;
    }
    if (type === "editLearning" && typeof msg.id === "string") {
      await editLearning(String(msg.id));
      return;
    }
    if (type === "acceptLearning" && typeof msg.id === "string") {
      await withProject(async (root) => {
        await runCliReport(["learnings", "accept", String(msg.id)], root, output);
        push();
      });
      return;
    }
    if (type === "rejectLearning" && typeof msg.id === "string") {
      await rejectLearning(String(msg.id));
      return;
    }
    if (type === "openLearning" && typeof msg.id === "string") {
      await openLearning(String(msg.id));
      return;
    }
    if (type === "addMemory") {
      await addMemory();
      return;
    }
    if (type === "editMemory" && msg.index != null) {
      await editMemory(Number(msg.index));
      return;
    }
    if (type === "removeMemory" && msg.index != null) {
      await removeMemory(Number(msg.index));
      return;
    }
    if (type === "openMemoryFile") {
      await withProject(async (root) => {
        await openProjectFile(memoryFilePath(root));
      });
      return;
    }
    if (type === "openWiki" && typeof msg.rel === "string") {
      await withProject(async (root) => {
        await openProjectFile(wikiPagePath(root, String(msg.rel)));
      });
      return;
    }
  };

  const chooseTarget = async (
    root: string,
    placeholder: string,
    options: { selected?: string; boundReassignment?: boolean } = {},
  ) => {
    let report: DelegationTargets;
    try {
      report = await refreshDelegationTargets(root);
    } catch (error) {
      void vscode.window.showErrorMessage(`Could not read delegation targets: ${error instanceof Error ? error.message : String(error)}`);
      return;
    }
    if (projectRoot() !== root) return;
    if (report.legacy && options.boundReassignment) {
      void vscode.window.showWarningMessage("Update the StateRoot CLI to reassign this delegation in its original checkout.");
      return;
    }
    if (!report.available.length) {
      void vscode.window.showWarningMessage("StateRoot found no runnable delegation targets in this editor environment.");
      return;
    }
    const pick = report.available.find(target => target.id === options.selected) ?? await vscode.window.showQuickPick(
      report.available.map(target => ({ ...target, label: target.display })), { placeHolder: placeholder }
    );
    if (pick && projectRoot() === root) return { id: pick.id, legacy: report.legacy };
  };

  const delegatePlan = async (planId: string, harness?: string, customDepth = false) => {
    await withProject(async (root) => {
      const plan = listPlans(root).find((p) => p.id === planId);
      if (!plan) {
        vscode.window.showErrorMessage("Unknown plan.");
        return;
      }
      const target = await chooseTarget(root, "Assign execution", { selected: harness });
      if (!target) return;
      const depthArgs: string[] = [];
      if (customDepth) {
        let info;
        try {
          info = JSON.parse(await runCli(["delegate", "depth", "--json"], root));
          if (!Number.isInteger(info.depth) || !Number.isInteger(info.max_depth)) throw new Error();
        } catch {
          void vscode.window.showWarningMessage("Update the StateRoot CLI to set delegation depth.");
          return;
        }
        const depth = await vscode.window.showInputBox({
          title: "Run in parallel · Maximum delegation depth",
          prompt: `Current depth ${info.depth}. Choose ${info.depth + 1} for a direct worker or ${info.depth + 2} to allow one more generation.`,
          value: String(info.max_depth),
          validateInput: value => /^[1-9]\d*$/.test(value) && Number(value) > info.depth && Number(value) <= 4294967295
            ? undefined : "Enter a whole number above the current depth.",
        });
        if (!depth || projectRoot() !== root) return;
        depthArgs.push("--max-depth", depth);
      }
      if (plan.status === "draft") {
        const ok = await vscode.window.showWarningMessage(
          "Plan is still a draft. Approve and delegate?",
          { modal: true },
          "Approve and delegate"
        );
        if (ok !== "Approve and delegate") {
          return;
        }
        const approved = await runCliReport(["plan", "approve", planId], root, output);
        if (approved === undefined) {
          return;
        }
      }
      const launched = await runCliReport(
        ["delegate", "--plan", planId, "--to", target.id, ...depthArgs, "--json"],
        root,
        output
      );
      if (launched !== undefined) {
        selectedTab = "work";
      }
      await refreshLive();
    });
  };

  const reassign = async (id: string) => {
    await withProject(async (root) => {
      const rec = listDelegations(root).find((d) => d.id === id);
      if (!rec) {
        vscode.window.showErrorMessage("Unknown delegation.");
        return;
      }
      const target = await chooseTarget(root, "Reassign to", {
        boundReassignment: Boolean(rec.plan_id || rec.fork_id || rec.worktree || rec.fork_binding),
      });
      if (!target) return;
      const args = target.legacy
        ? ["delegate", "--to", target.id, "--task", rec.task, "--json"]
        : ["delegate", "reassign", rec.id, "--to", target.id, "--json"];
      await runCliReport(args, root, output);
      await refreshLive();
    });
  };

  const cancelFork = async (forkId: string) => {
    await withProject(async (root) => {
      const rec = listDelegations(root).find((row) => row.fork_id === forkId && liveStatus(row) === "running");
      if (!rec) return;
      await runCliReport(["delegate", "cancel", rec.id], root, output);
      await refreshLive();
    });
  };

  const prepareMerge = async () => {
    await withProject(async (root) => {
      const forks = [...selectedForks];
      if (!forks.length) return;
      // The extension never makes semantic merge decisions. Preparing the
      // attempt freezes the inputs and gives the user-appointed coordinating
      // agent structured conflict evidence or a safe continue command.
      output.appendLine(`$ stateroot merge --prepare ${forks.join(" ")} --json`);
      try {
        const text = await runCli(["merge", "--prepare", ...forks, "--json"], root, 120_000, cliPath());
        if (text.trim()) {
          output.appendLine(text.trimEnd());
        }
        const attempt = parseMergeAttempt(text);
        await context.globalState.update(attemptKey(root), attempt);
        if (unavailableAttempt?.root === root) unavailableAttempt = undefined;
        selectedForks.clear();
        integrationStale = false;
      } catch (err: unknown) {
        const message = err instanceof Error ? err.message : String(err);
        output.appendLine(message);
        if (isStaleIntegrationCli(err)) {
          // The Work view owns this failure mode with one compatibility
          // notice; it is not also surfaced as a generic command error.
          integrationStale = true;
        } else {
          vscode.window.showErrorMessage(`stateroot merge failed: ${message}`);
        }
      }
      await refreshLive();
      void refreshMergeVerification();
    });
  };

  const runPair = async (args: string[]) => {
    await withProject(async (root) => {
      if (!rootA || !rootB) {
        vscode.window.showInformationMessage("Select two roots first.");
        return;
      }
      const out = await runCliReport([args[0], rootA, rootB], root, output, 60_000);
      if (out !== undefined) {
        compareText = out;
        push();
      }
    });
  };

  const openDiff = async () => {
    await withProject(async (root) => {
      if (!rootA || !rootB) {
        vscode.window.showInformationMessage("Select two roots first.");
        return;
      }
      const named = await runCliReport(["diff", rootA, rootB], root, output, 60_000);
      if (!named) {
        return;
      }
      const files = named
        .split(/\r?\n/)
        .map((l) => l.trim())
        .filter((l) => /^(added|deleted|modified|renamed)\s+/.test(l));
      if (files.length === 1) {
        const filePath = files[0].replace(/^\S+\s+/, "");
        try {
          const aUri = await gitShow(root, rootA, filePath);
          const bUri = await gitShow(root, rootB, filePath);
          if (aUri && bUri) {
            await vscode.commands.executeCommand(
              "vscode.diff",
              aUri,
              bUri,
              `${shortHash(rootA)} ↔ ${shortHash(rootB)} · ${filePath}`
            );
            return;
          }
        } catch {
          // fall through to unified diff
        }
      }
      const content = await runCliReport(["diff", rootA, rootB, "--content"], root, output, 120_000);
      if (!content) {
        return;
      }
      const doc = await vscode.workspace.openTextDocument({ content, language: "diff" });
      await vscode.window.showTextDocument(doc);
    });
  };

  const revertRoot = async () => {
    await withProject(async (root) => {
      const hash = rootA;
      if (!hash) {
        vscode.window.showInformationMessage("Select a root to restore.");
        return;
      }
      const ok = await vscode.window.showWarningMessage(
        `Restore materializes historical project files and intelligence from ${shortHash(hash)} in a NEW root. Append-only history is retained; existing roots are never rewritten.`,
        { modal: true },
        "Restore"
      );
      if (ok !== "Restore") {
        return;
      }
      await runCliReport(["revert", hash, "--yes"], root, output, 120_000);
      push();
    });
  };

  const addLearning = async () => {
    await withProject(async (root) => {
      const note = await vscode.window.showInputBox({
        prompt: "Project learning (judgment / convention — not a fact)",
        placeHolder: "prefer X over Y when …",
        ignoreFocusOut: true,
      });
      if (!note?.trim()) {
        return;
      }
      await runCliReport(["learn", "record", "--", note.trim()], root, output);
      push();
    });
  };

  const editLearning = async (id: string) => {
    await withProject(async (root) => {
      const current = listLearnings(root).find((row) => row.id === id);
      if (!current) {
        vscode.window.showErrorMessage("Unknown learning.");
        return;
      }
      const statement = await vscode.window.showInputBox({
        prompt: `Edit ${id}`,
        value: current.statement,
        ignoreFocusOut: true,
      });
      if (!statement?.trim() || statement.trim() === current.statement) {
        return;
      }
      await runCliReport(
        ["learnings", "edit", id, "--statement", statement.trim()],
        root,
        output
      );
      push();
    });
  };

  const rejectLearning = async (id: string) => {
    await withProject(async (root) => {
      const ok = await vscode.window.showWarningMessage(
        `Reject learning ${id}? It is archived, not deleted.`,
        { modal: true },
        "Reject"
      );
      if (ok !== "Reject") {
        return;
      }
      await runCliReport(["learnings", "reject", id], root, output);
      push();
    });
  };

  const openLearning = async (id: string) => {
    await withProject(async (root) => {
      const current = listLearnings(root).find((row) => row.id === id);
      if (!current) {
        vscode.window.showErrorMessage("Unknown learning.");
        return;
      }
      await openProjectFile(learningFilePath(root, current.category, current.status === "candidate"));
    });
  };

  const addMemory = async () => {
    await withProject(async (root) => {
      const content = await vscode.window.showInputBox({
        prompt: "Project memory fact (not a learning)",
        placeHolder: "durable fact about this project",
        ignoreFocusOut: true,
      });
      if (!content?.trim()) {
        return;
      }
      await runCliReport(["memory", "add", "--", content.trim()], root, output);
      push();
    });
  };

  const memoryEntry = (root: string, index: number) =>
    listMemory(root).entries.find((entry) => entry.index === index);

  const editMemory = async (index: number) => {
    await withProject(async (root) => {
      const entry = memoryEntry(root, index);
      if (!entry) {
        vscode.window.showErrorMessage("Unknown memory entry.");
        return;
      }
      if (entry.text.length > 800) {
        await openProjectFile(memoryFilePath(root));
        vscode.window.showInformationMessage(
          "That entry is long — edit it in MEMORY.md, then save."
        );
        return;
      }
      const content = await vscode.window.showInputBox({
        prompt: `Edit memory ${index}`,
        value: entry.text,
        ignoreFocusOut: true,
      });
      if (!content?.trim() || content.trim() === entry.text) {
        return;
      }
      await runCliReport(
        ["memory", "replace", "--old", memoryNeedle(entry.text), "--", content.trim()],
        root,
        output
      );
      push();
    });
  };

  const removeMemory = async (index: number) => {
    await withProject(async (root) => {
      const entry = memoryEntry(root, index);
      if (!entry) {
        vscode.window.showErrorMessage("Unknown memory entry.");
        return;
      }
      const ok = await vscode.window.showWarningMessage(
        `Remove memory ${index}?`,
        { modal: true },
        "Remove"
      );
      if (ok !== "Remove") {
        return;
      }
      await runCliReport(["memory", "remove", "--", memoryNeedle(entry.text)], root, output);
      push();
    });
  };

  const openProjectFile = async (filePath: string) => {
    try {
      if (!fs.existsSync(filePath)) {
        vscode.window.showErrorMessage(`File not found: ${path.basename(filePath)}`);
        return;
      }
      const doc = await vscode.workspace.openTextDocument(vscode.Uri.file(filePath));
      await vscode.window.showTextDocument(doc, {
        preview: false,
        viewColumn: vscode.ViewColumn.Beside,
      });
    } catch (err: unknown) {
      const message = err instanceof Error ? err.message : String(err);
      vscode.window.showErrorMessage(`Could not open file: ${message}`);
    }
  };

  context.subscriptions.push(
    vscode.window.registerWebviewViewProvider(SidebarProvider.viewId, sidebar, {
      webviewOptions: { retainContextWhenHidden: true },
    }),
    vscode.commands.registerCommand("stateroot.inspectPeers", inspectPeers),
    vscode.commands.registerCommand("stateroot.broadcast", sendBroadcast),
    vscode.commands.registerCommand("stateroot.broadcastHistory", recentBroadcasts),
    vscode.commands.registerCommand("stateroot.openWorkbench", (tab?: string) => {
      if (typeof tab === "string") {
        selectedTab = tab;
      }
      workbench.reveal(selectedTab);
      push();
      if (selectedTab === "lineage" && (!lineage || lineageUnavailable)) void refreshLive();
      if (selectedTab === "work" || selectedTab === "crew") {
        void refreshLive();
        void refreshMergeVerification();
      }
      if (selectedTab === "intelligence") void refreshIntelligence();
      if (selectedTab === "usage") void refreshUsage();
      if (["plans", "work", "crew"].includes(selectedTab)) void refreshPlanGraph();
    }),
    vscode.commands.registerCommand("stateroot.delegatePlan", async () => {
      await withProject(async (root) => {
        const plans = listPlans(root);
        const picked = await vscode.window.showQuickPick(
          plans.map((p) => ({ label: p.title, description: p.status, id: p.id })),
          { placeHolder: "Plan to delegate" }
        );
        if (picked && "id" in picked) {
          await delegatePlan(picked.id as string);
        }
      });
    }),
    vscode.commands.registerCommand("stateroot.init", async () => {
      const folder = vscode.workspace.workspaceFolders?.[0];
      if (!folder) {
        vscode.window.showErrorMessage("Open a folder first.");
        return;
      }
      await runSetup();
      if (setup.phase === "error") return;
      const initialized = await runCliReport(["init"], folder.uri.fsPath, output, 60_000);
      if (initialized !== undefined) {
        await maybeOfferCopilotHooks(context, folder.uri.fsPath, output);
        void vscode.commands.executeCommand("stateroot.overview.focus");
      }
      push();
    }),
    vscode.commands.registerCommand("stateroot.refresh", () => {
      reconcile(["*", "manual"]);
      void refreshLive();
      if (selectedTab === "intelligence") void refreshIntelligence();
      if (selectedTab === "usage") void refreshUsage();
      if (workbench.visible && (selectedTab === "work" || selectedTab === "crew")) void refreshMergeVerification();
      if (["plans", "work", "crew"].includes(selectedTab)) void refreshPlanGraph();
    }),
    vscode.commands.registerCommand("stateroot.checkpoint", () =>
      withProject(async (root) => {
        const note = await vscode.window.showInputBox({
          prompt: "Checkpoint note — what changed and why?",
        });
        if (!note?.trim()) {
          return;
        }
        await runCliReport(["checkpoint", "--note", note.trim()], root, output);
        push();
      })
    ),
    vscode.commands.registerCommand("stateroot.snap", () =>
      withProject(async (root) => {
        await runCliReport(["snap"], root, output, 120_000);
        push();
      })
    ),
    vscode.commands.registerCommand("stateroot.resume", () =>
      withProject(async (root) => {
        await runCliReport(["resume", "--harness", THIS_HARNESS, "--force"], root, output);
        output.show(true);
      })
    ),
    vscode.commands.registerCommand("stateroot.handoff", () =>
      withProject(async (root) => {
        const objective = await vscode.window.showInputBox({ prompt: "Handoff objective" });
        if (!objective?.trim()) {
          return;
        }
        const task = await vscode.window.showInputBox({ prompt: "Current task" });
        if (!task?.trim()) {
          return;
        }
        const next = await vscode.window.showInputBox({ prompt: "Next actions (optional)" });
        const args = [
          "handoff",
          "write",
          "--from",
          THIS_HARNESS,
          "--objective",
          objective.trim(),
          "--task",
          task.trim(),
          "--context-summary",
          "written from the VS Code extension",
        ];
        if (next?.trim()) {
          args.push("--next", next.trim());
        }
        await runCliReport(args, root, output);
        push();
      })
    ),
    vscode.commands.registerCommand("stateroot.doctor", () =>
      withProject(async (root) => {
        await runCliReport(["doctor"], root, output);
        output.show(true);
      })
    ),
    vscode.commands.registerCommand("stateroot.installCli", async () => {
      await runSetup(true);
    }),
    vscode.commands.registerCommand("stateroot.retrySetup", () => runSetup(true)),
    vscode.commands.registerCommand("stateroot.openSetup", () =>
      vscode.commands.executeCommand("stateroot.overview.focus"))
  );

  context.subscriptions.push(
    vscode.commands.registerCommand("stateroot.enableCopilotHooks", () => {
      const folder = vscode.workspace.workspaceFolders?.[0];
      if (!folder) {
        void vscode.window.showInformationMessage(
          "Open a project folder first — Copilot hooks live in the workspace."
        );
        return;
      }
      if (!isVSCodeWithCopilot()) {
        void vscode.window.showInformationMessage(
          "Copilot hooks are only available in VS Code with the Copilot Chat extension installed."
        );
        return;
      }
      enableCopilotHooks(folder.uri.fsPath, output);
    })
  );

  const watcher = vscode.workspace.createFileSystemWatcher(`**/${STORE}/**`);
  let timer: NodeJS.Timeout | undefined;
  const changed = new Set<string>();
  const debounced = (uri: vscode.Uri) => {
    for (const folder of vscode.workspace.workspaceFolders ?? []) {
      const change = storeChange(folder.uri.fsPath, uri.fsPath);
      if (!change) continue;
      changed.add(change);
      if (timer) return;
      // A busy agent must not keep postponing the trailing refresh.
      timer = setTimeout(() => {
        timer = undefined;
        const batch = [...changed];
        changed.clear();
        reconcile(batch);
        if (batch.some(p => /^(forks|manifest\.json|\*)(\/|$)/.test(p))) void refreshLive();
      }, 400);
      return;
    }
  };
  watcher.onDidCreate(debounced);
  watcher.onDidChange(debounced);
  watcher.onDidDelete(debounced);
  // Watch events can be dropped on remote, ignored and Windows-mounted files.
  // Reconcile metadata off-thread even for a hidden view (status and badges).
  const fallback = setInterval(() => {
    if (store || projectRoot()) reconcile();
  }, 60_000);
  context.subscriptions.push(watcher, reader, status, output,
    vscode.workspace.onDidChangeWorkspaceFolders(() => {
      reconcile();
      void refreshLive();
      void runSetup();
    }),
    vscode.workspace.onDidGrantWorkspaceTrust(() => { void runSetup(); }),
    vscode.window.onDidChangeWindowState(state => { if (state.focused) reconcile(); }),
    { dispose: () => {
      if (poll) clearInterval(poll);
      clearInterval(fallback);
      clearTimeout(timer);
    } },
  );
  reconcile();
  const FIRST_COHORT_KEY = "stateroot.firstProfileClass";
  /** The cohort assigned at first sight persists across every retry — a
   * failed recovery must never rewrite it (e.g. unknown_first_seen must not
   * flip to verified_legacy just because the marker landed mid-attempt). */
  async function firstProfileClass(
    state: vscode.Memento,
    current: Preflight["profileClass"]
  ): Promise<Preflight["profileClass"]> {
    const stored = state.get<Preflight["profileClass"]>(FIRST_COHORT_KEY);
    if (stored) return stored;
    await state.update(FIRST_COHORT_KEY, current);
    return current;
  }
  function runSetup(retry = false): Promise<void> {
    if (setupPending) return setupPending;
    setupPending = (async () => {
      const folder = vscode.workspace.workspaceFolders?.[0];
      const extVersion = String(context.extension.packageJSON.version);
      const host = /cursor/i.test(vscode.env.appName) ? "cursor" as const : "vscode" as const;
      const editorId = await getOrCreateEditorId(context.globalState);
      let recoveryStarted = false;
      let firstCohort: Preflight["profileClass"] | undefined;
      try {
        setup = { phase: "checking", detail: "Checking StateRoot setup…" };
        push();
        const available = await refreshCliProbe();
        const platform = getPlatformInfo();
        const defaultDest = platform.supported ? platform.installDest : undefined;
        const binaryPath = available ? cliPath() : undefined;
        // missing = nothing at any known location; unrunnable = a binary is
        // present but the probe failed. Never guess one from the other.
        const cliStatus: CliStatus = available
          ? "working"
          : (anyCliBinaryExists(cliPath()) ? "unrunnable" : "missing");
        let cliVersion: string | undefined;
        if (available) {
          try {
            cliVersion = (await runCli(
              ["--version"],
              folder?.uri.fsPath || path.dirname(context.extensionPath),
              8_000,
              cliPath()
            )).trim();
          } catch {
            cliVersion = undefined;
          }
        }
        const previousReceipt = context.globalState.get<{
          extensionVersion?: string; binary?: string; version?: string;
        }>(SETUP_KEY);
        const preflight = capturePreflight({
          previousVersion: previousVersion(context),
          previousReceipt,
          host,
          workspaceInitialized: !!(folder && fs.existsSync(path.join(folder.uri.fsPath, STORE, "manifest.json"))),
          cliStatus,
          cliVersion,
          binary: binaryPath,
          defaultDest,
        });
        firstCohort = await firstProfileClass(context.globalState, preflight.profileClass);
        if (previousVersion(context) !== extVersion) {
          const editorSeenQueued = await enqueue(context.globalState, buildEvent(editorId, "editor_seen", extVersion, host, {
            profile_class: firstCohort,
            cli_status: preflight.cliStatus,
            path_class: preflight.pathClass,
          }));
          // Advance the marker only when this version's editor_seen is durably
          // queued, or when the user opted out (nothing will ever be sent).
          // A full queue leaves the marker so the next activation retries.
          if (editorSeenQueued || process.env.STATEROOT_NO_PING) {
            await context.globalState.update(MARKER_KEY, extVersion);
          }
        }
        const needsRecovery = retry
          || preflight.cliStatus !== "working"
          || !previousReceipt
          || previousReceipt.extensionVersion !== extVersion
          || previousReceipt.binary !== binaryPath;
        if (needsRecovery) {
          recoveryStarted = true;
          await enqueue(context.globalState, buildEvent(editorId, "setup_started", extVersion, host, {
            profile_class: firstCohort,
            cli_status: preflight.cliStatus,
            path_class: preflight.pathClass,
          }));
        }
        void flushQueue(context.globalState);
        let ready: SetupState | undefined;
        const binary = await ensureSetup({
          state: context.globalState,
          extensionVersion: extVersion,
          binary: available ? cliPath() : undefined,
          noAutoUpdate: !!process.env.STATEROOT_NO_AUTO_UPDATE,
          retry,
          pathClass: preflight.pathClass,
          install: async () => {
            const { installCli } = await import("./cliInstall");
            const result = await installCli(output);
            if (!result.ok) throw new Error(result.error);
            useCli(result.binaryPath);
            return result.binaryPath;
          },
          run: async (args, selected, env) => {
            const text = await runCli(args, folder?.uri.fsPath || path.dirname(context.extensionPath),
              600_000, selected, env);
            output.appendLine(`$ ${selected} ${args.join(" ")}`);
            output.appendLine(text);
            return text;
          },
          report: (state) => {
            if (state.phase === "ready") ready = state;
            setup = state.phase === "ready" && vscode.workspace.isTrusted && vscode.workspace.workspaceFolders?.length
              ? { ...state, phase: "connecting", detail: "Checking workspace projects…" }
              : state;
            push();
          },
        });
        useCli(binary);
        // Identity linking is durable: a resolved editor→CLI link is reused
        // without probing; a failed probe stays pending for the next
        // activation instead of vanishing.
        const installId = await resolveInstallIdLink(context.globalState, async () => {
          try {
            const identity = await runCli(
              ["_telemetry-identity", "--json"],
              folder?.uri.fsPath || path.dirname(context.extensionPath),
              8_000,
              binary
            );
            return parseInstallId(identity);
          } catch {
            return undefined;
          }
        });
        // A global installation receipt says nothing about the current workspace.
        if (vscode.workspace.isTrusted) {
          const failures: string[] = [];
          const folders = [...(vscode.workspace.workspaceFolders ?? [])]
            .filter(f => ["file", "vscode-remote"].includes(f.uri.scheme))
            .sort((a, b) => a.uri.fsPath.length - b.uri.fsPath.length);
          for (const workspace of folders) {
            const dir = workspace.uri.fsPath;
            if (!await needsProjectInit(dir)) continue;
            output.appendLine("Initializing StateRoot project in " + dir);
            const result = await runCliReport(["init"], dir, output, 60_000, {
              allowInstall: false, notifyOnError: false,
            });
            if (result === undefined || !fs.existsSync(path.join(dir, STORE, "manifest.json"))) {
              failures.push(dir);
            }
          }
          reconcile();
          if (failures.length) throw new Error("Project initialization failed in " + failures.join(", "));
          if (folder) void maybeOfferCopilotHooks(context, folder.uri.fsPath, output);
        }
        if (ready) {
          setup = ready;
          mergeProbe = undefined;
          push();
          void refreshMergeVerification();
        }
        if (recoveryStarted) {
          await enqueue(context.globalState, buildEvent(editorId, "setup_finished", extVersion, host, {
            profile_class: firstCohort,
            cli_status: "working",
            path_class: classifyPath(binary, defaultDest),
            result: "ready",
            install_id: installId,
          }));
        }
      } catch (err) {
        const detail = err instanceof Error ? err.message : String(err);
        setup = { phase: "error", detail };
        output.appendLine(`Setup incomplete: ${detail}`);
        if (recoveryStarted) {
          await enqueue(context.globalState, buildEvent(editorId, "setup_finished", extVersion, host, {
            ...(firstCohort ? { profile_class: firstCohort } : {}),
            result: "failed",
            stage: classifySetupFailure(detail),
          }));
        }
        void vscode.window.showErrorMessage(`StateRoot setup incomplete: ${detail}`, "Retry setup", "Show details")
          .then(pick => {
            if (pick === "Retry setup") void runSetup(true);
            if (pick === "Show details") output.show(true);
          });
      } finally {
        void flushQueue(context.globalState);
        push();
      }
    })().finally(() => { setupPending = undefined; });
    return setupPending;
  }
  void runSetup();
  void refreshLive();
}

async function gitShow(
  root: string,
  commit: string,
  filePath: string
): Promise<vscode.Uri | undefined> {
  const result = spawnSync("git", ["-C", root, "show", `${commit}:${filePath}`], {
    encoding: "utf8",
    maxBuffer: 4 * 1024 * 1024,
  });
  if (result.status !== 0) {
    return undefined;
  }
  const doc = await vscode.workspace.openTextDocument({
    content: result.stdout,
    language: languageFor(filePath),
  });
  return doc.uri;
}

function languageFor(filePath: string): string {
  const ext = path.extname(filePath).toLowerCase();
  const map: Record<string, string> = {
    ".ts": "typescript",
    ".tsx": "typescriptreact",
    ".js": "javascript",
    ".rs": "rust",
    ".md": "markdown",
    ".json": "json",
    ".py": "python",
  };
  return map[ext] || "plaintext";
}

export function deactivate() {
  // subscriptions dispose the rest
}

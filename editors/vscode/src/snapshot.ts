import * as path from "path";
import {
  currentTodoListsFrom,
  listLearnings,
  listMemory,
  listPlans,
  listDelegations,
  listRoots,
  listTodoRecords,
  listWikiPages,
  liveStatus,
  planBoundIndex,
  planExcerpt,
  projectRoot,
  readContinuity,
  readContinuityAdvisory,
  readHandoff,
  readLatestActivity,
  readManifest,
  readState,
  shortHash,
  todoCounts,
  type DelegationRecord,
  type LearningRecord,
  type MemoryStore,
  type PlanMeta,
  type RootManifest,
  type TodoItem,
  type TodoRecord,
  type WikiPage,
} from "./store";
import { assembleInbox, delegationTargetsClosedPlan, type InboxItem } from "./inbox";
import { advisoryTextFor, type ContinuityProjection } from "./continuity";
import { handoffBoundary, handoffIsStale, staleHandoffNote } from "./freshness";
import { deriveParallelWork, type LineageProjection, type ParallelWorkCard } from "./parallelWork";
import type { MergeAttempt } from "./mergeAttempt";
import type { DelegateListReport } from "./cli";
import type { IntelligenceInventory } from "./intelligence";
import type { PlanGraphView } from "./planGraph";

export interface Snapshot {
  initialized: boolean;
  projectPath?: string;
  now: {
    objective: string;
    task?: string;
    nextActions: string[];
    writtenBy?: string;
    writtenAt?: string;
    staleNote?: string;
    todosLabel?: string;
    latest?: { harness?: string; kind?: string; ts: string };
  };
  emptyProject: boolean;
  inbox: InboxItem[];
  /** CLI continuity projection, when the installed CLI writes one. */
  continuity?: ContinuityProjection;
  /** Hash-current synthesized advisory for the projection. Never instructions. */
  advisory?: string;
  latestRoot: string;
  plans: PlanMeta[];
  selectedPlanId?: string;
  planExcerpt?: string;
  planTodos?: TodoItem[];
  todos: TodoRecord[];
  harnesses: import("./cli").DelegationTarget[];
  delegations: Array<DelegationRecord & { status: string; closedPlan?: boolean }>;
  degradedDelegations: DelegateListReport["degraded"];
  roots: RootManifest[];
  lineage?: LineageProjection;
  lineageUnavailable?: boolean;
  lineageLoading?: boolean;
  lineageLoadError?: string;
  work: ParallelWorkCard[];
  selectedForks: string[];
  /** Last prepared merge attempt for this project, if one was stored. */
  attempt?: MergeAttempt;
  attemptStatusUnavailable?: boolean;
  /** True when the installed CLI predates the integration contracts. */
  integrationStale?: boolean;
  rootA?: string;
  rootB?: string;
  compareText?: string;
  tab?: string;
  learnings: LearningRecord[];
  selectedLearningId?: string;
  memory: MemoryStore;
  selectedMemoryIndex?: number;
  wikiPages: WikiPage[];
  intelligence?: IntelligenceInventory;
  planGraph?: PlanGraphView;
}

export function snapshot(opts?: {
  selectedPlanId?: string;
  harnesses?: Snapshot["harnesses"];
  rootA?: string;
  rootB?: string;
  compareText?: string;
  liveDelegations?: DelegateListReport;
  lineage?: LineageProjection;
  lineageUnavailable?: boolean;
  lineageLoading?: boolean;
  lineageLoadError?: string;
  tab?: string;
  dismissedInbox?: string[];
  thisHarness?: string;
  selectedLearningId?: string;
  selectedMemoryIndex?: number;
  selectedForks?: string[];
  attempt?: MergeAttempt;
  attemptStatusUnavailable?: boolean;
  integrationStale?: boolean;
  intelligence?: IntelligenceInventory;
  planGraph?: PlanGraphView;
}): Snapshot | { initialized: false } {
  const root = projectRoot();
  if (!root) {
    return { initialized: false };
  }
  const state = readState(root);
  const handoff = readHandoff(root);
  const manifest = readManifest(root);
  const todoRecords = listTodoRecords(root);
  const todos = currentTodoListsFrom(todoRecords);
  const bound = planBoundIndex(todoRecords);
  const plans = listPlans(root).map((plan) => withPlanTodos(plan, bound.get(plan.id)));
  const storeDelegations = listDelegations(root);
  const live = opts?.liveDelegations?.records;
  const degradedDelegations = opts?.liveDelegations?.degraded ?? [];
  const degradedFiles = new Set(degradedDelegations.map(row => row.file));
  const delegations: Array<DelegationRecord & { status: string; closedPlan?: boolean }> =
    storeDelegations.filter(rec => !degradedFiles.has(rec.file ?? "")).map((rec) => {
      const fromLive = live?.find((row) => rec.id.startsWith(row.id) || row.id.startsWith(rec.id));
      const row = { ...rec, status: rec.outcome || fromLive?.status || liveStatus(rec) };
      return { ...row, closedPlan: delegationTargetsClosedPlan(row, plans) };
    });
  if (live) {
    for (const row of live) {
      if (!delegations.some((d) => d.id === row.id || d.id.startsWith(row.id))) {
        const rec = {
          id: row.id,
          harness: row.harness,
          // Live `delegate list` truncates task text; store JSON is preferred
          // above. Live-only rows still go through prefix closed-plan matching.
          task: row.task,
          status: row.status,
        };
        delegations.push({
          ...rec,
          closedPlan: delegationTargetsClosedPlan(rec, plans),
        });
      }
    }
  }
  const roots = listRoots(root);
  const lineageWork = deriveParallelWork(opts?.lineage, delegations);
  const learnings = listLearnings(root);
  const memory = listMemory(root);
  const wikiPages = listWikiPages(root);
  const latestActivity = readLatestActivity(root, roots);
  const continuity = readContinuity(root);
  const advisory = continuity
    ? advisoryTextFor(continuity, readContinuityAdvisory(root))
    : undefined;
  const inbox = assembleInbox({
    plans,
    delegations,
    handoff,
    thisHarness: opts?.thisHarness || "vscode-copilot",
    dismissed: opts?.dismissedInbox,
    continuity,
  });
  const writtenAt = handoff ? handoffBoundary(handoff) : undefined;
  const objective =
    (typeof handoff?.objective === "string" && handoff.objective.trim()) ||
    (typeof state?.objective === "string" && String(state.objective).trim()) ||
    (typeof manifest?.name === "string" ? String(manifest.name) : path.basename(root));
  const stale = Boolean(handoff && handoffIsStale(writtenAt, latestActivity?.ts));
  const now = {
    objective,
    task: typeof handoff?.task === "string" ? handoff.task.trim() || undefined : undefined,
    nextActions: Array.isArray(handoff?.next_actions)
      ? handoff.next_actions.filter((action): action is string => typeof action === "string")
      : [],
    writtenBy:
      typeof handoff?.created_by_harness === "string"
        ? handoff.created_by_harness
        : undefined,
    writtenAt,
    staleNote:
      stale && handoff
        ? staleHandoffNote(handoff.seq, handoff.created_by_harness)
        : undefined,
    todosLabel: activePlanTodosLabel(plans),
    latest: latestActivity,
  };
  const selectedPlanId =
    opts?.selectedPlanId ||
    plans.find((p) => p.status === "active")?.id ||
    plans.find((p) => p.status === "approved")?.id ||
    plans.find((p) => p.status === "draft")?.id ||
    plans[0]?.id;
  const selectedTodos = selectedPlanId ? bound.get(selectedPlanId) : undefined;
  return {
    initialized: true,
    projectPath: root,
    now,
    emptyProject: !handoff && roots.length === 0 && !latestActivity,
    inbox,
    continuity,
    advisory,
    latestRoot: opts?.lineage?.trunk.tip
      ? shortHash(opts.lineage.trunk.tip)
      : roots[0]
        ? shortHash(roots[0].id)
        : "",
    plans,
    selectedPlanId,
    planExcerpt: selectedPlanId ? planExcerpt(root, selectedPlanId) : "",
    planTodos: selectedTodos?.items,
    todos,
    harnesses: opts?.harnesses ?? [],
    delegations,
    degradedDelegations,
    roots,
    lineage: opts?.lineage,
    lineageUnavailable: opts?.lineageUnavailable,
    lineageLoading: opts?.lineageLoading,
    lineageLoadError: opts?.lineageLoadError,
    work: lineageWork,
    selectedForks: opts?.selectedForks || [],
    attempt: opts?.attempt,
    attemptStatusUnavailable: opts?.attemptStatusUnavailable,
    integrationStale: opts?.integrationStale,
    rootA: opts?.rootA,
    rootB: opts?.rootB,
    compareText: opts?.compareText,
    tab: opts?.tab || "control",
    learnings,
    selectedLearningId: opts?.selectedLearningId,
    memory,
    selectedMemoryIndex: opts?.selectedMemoryIndex,
    wikiPages,
    intelligence: opts?.intelligence,
    planGraph: opts?.planGraph,
  };
}

function withPlanTodos(plan: PlanMeta, record?: TodoRecord): PlanMeta {
  if (!record) {
    return plan;
  }
  const { done, total } = todoCounts(record.items);
  return { ...plan, todosDone: done, todosTotal: total };
}

function activePlanTodosLabel(plans: PlanMeta[]): string | undefined {
  const plan =
    plans.find((row) => row.status === "active") ||
    plans.find((row) => row.status === "approved") ||
    plans.find((row) => row.status === "draft");
  if (!plan || plan.todosTotal === undefined) {
    return undefined;
  }
  return `todos ${plan.todosDone ?? 0}/${plan.todosTotal} complete`;
}

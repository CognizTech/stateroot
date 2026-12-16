import { isDeepStrictEqual } from "util";
import * as path from "path";
import * as fs from "fs";
import {
  STORE, readJson, readState, readHandoff, readManifest, listTodoRecords, listPlans,
  listDelegations, listRoots, listLearnings, listMemory, listWikiPages,
  readLatestActivity, readContinuity, readContinuityAdvisory, planExcerpt,
} from "./store";

// Scope invalidation to workbench inputs. Spool, locks, logs and local caches
// change on most agent tool calls but are never workbench snapshot inputs.
export function storeChange(root: string, file: string): string | undefined {
  const rel = path.relative(path.join(root, STORE), file).split(path.sep).join("/");
  if (!rel) return "*";
  return /^(manifest\.json|project(\/state\.json)?|handoffs(\/current\.json)?|local(\/projections(\/continuity(-advisory)?\.v1\.json)?)?|memories(\/(MEMORY\.md|episodic\.jsonl|pages(\/.*)?))?|wiki(\/pages(\/.*)?)?|learnings(\/.*)?|plans(\/[^/]+\.(md|json))?|roots(\/[^/]+\.json)?|todos(\/[^/]+(\/[^/]+\.json)?)?|delegations(\/[^/]+\.json)?|forks(\/.*)?)$/.test(rel)
    ? rel : undefined;
}

export function selectedPlan(plans: ReturnType<typeof listPlans>, requested?: string) {
  return requested || plans.find(p => p.status === "active")?.id ||
    plans.find(p => p.status === "approved")?.id ||
    plans.find(p => p.status === "draft")?.id || plans[0]?.id;
}

export interface StoreState {
  root: string;
  selected?: string;
  excerpt: string;
  state: ReturnType<typeof readState>;
  manifest: ReturnType<typeof readManifest>;
  handoff: ReturnType<typeof readHandoff>;
  roots: ReturnType<typeof listRoots>;
  plans: ReturnType<typeof listPlans>;
  todoRecords: ReturnType<typeof listTodoRecords>;
  storeDelegations: ReturnType<typeof listDelegations>;
  latestActivity: ReturnType<typeof readLatestActivity>;
  learnings: ReturnType<typeof listLearnings>;
  memory: ReturnType<typeof listMemory>;
  wikiPages: ReturnType<typeof listWikiPages>;
  continuity: ReturnType<typeof readContinuity>;
  advisoryRecord: ReturnType<typeof readContinuityAdvisory>;
}

export function readStore(root: string, requested?: string): StoreState {
  return new StoreReader().refresh({root, selected: requested, changes: ["*"]}) as StoreState;
}

export interface ReadRequest { root: string; selected?: string; changes: string[] }

// One cache per active workspace, confined to the reader thread. On a missed
// event, an explicit reconciliation validates file identity as well as time.
export class StoreReader {
  private files = new Map<string, { stamp: string; data: unknown }>();
  private state?: StoreState;

  refresh({ root, selected, changes }: ReadRequest): Partial<StoreState> {
    const cold = this.state?.root !== root;
    if (cold) { this.files.clear(); this.state = undefined; }
    const manual = changes.includes("manual");
    const all = cold || manual || changes.includes("*");
    const dirty = (prefix: string) => all || changes.some(p => p === prefix || p.startsWith(prefix + "/"));
    const forced = new Set(changes.map(p => path.join(root, STORE, p)));
    const seen = new Set<string>();
    const read: typeof readJson = <T>(file: string) => {
      seen.add(file);
      const prev = this.files.get(file);
      const force = manual || forced.has(file) || forced.has(path.dirname(file));
      if (prev && !all && !force) return prev.data as T;
      try {
        const s = fs.statSync(file, { bigint: true });
        const stamp = [s.dev, s.ino, s.size, s.mtimeNs, s.ctimeNs].join(":");
        if (prev?.stamp === stamp && !force) return prev.data as T;
        const data = readJson<T>(file);
        if (data !== undefined) {
          this.files.set(file, { stamp, data });
          return data;
        }
      } catch { /* removed between listing and read */ }
      this.files.delete(file);
      return undefined;
    };
    const next: Partial<StoreState> = cold ? { root } : {};
    const prev = this.state;
    const assign = <K extends keyof StoreState>(k: K, value: StoreState[K]) => {
      if (!prev || !isDeepStrictEqual(prev[k], value)) next[k] = value;
    };
    if (dirty("manifest.json")) assign("manifest", readManifest(root));
    if (dirty("project")) assign("state", readState(root));
    if (dirty("handoffs")) assign("handoff", readHandoff(root));
    if (dirty("local")) {
      assign("continuity", readContinuity(root));
      assign("advisoryRecord", readContinuityAdvisory(root));
    }
    if (dirty("roots")) assign("roots", listRoots(root, read));
    if (dirty("plans")) assign("plans", listPlans(root, read));
    if (dirty("todos")) assign("todoRecords", listTodoRecords(root, read));
    if (dirty("delegations")) assign("storeDelegations", listDelegations(root, read));
    if (dirty("learnings")) assign("learnings", listLearnings(root));
    if (dirty("memories/MEMORY.md") || changes.includes("memories")) assign("memory", listMemory(root));
    if (dirty("wiki") || dirty("memories/pages") || changes.includes("memories")) assign("wikiPages", listWikiPages(root));
    if (dirty("roots") || dirty("memories/episodic.jsonl") || changes.includes("memories")) assign("latestActivity", readLatestActivity(root, next.roots ?? prev?.roots));
    const id = selectedPlan(next.plans ?? prev?.plans ?? [], selected);
    if (id !== prev?.selected || dirty("plans")) {
      assign("selected", id);
      assign("excerpt", id ? planExcerpt(root, id) : "");
    }
    if (all) for (const file of this.files.keys()) if (!seen.has(file)) this.files.delete(file);
    // A cold pass reads every group. Subsequent messages carry only deltas.
    this.state = prev ? Object.assign(prev, next) : next as StoreState;
    return next;
  }
}

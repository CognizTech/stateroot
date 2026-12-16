import * as path from "path";
import { Worker } from "worker_threads";
import type { ReadRequest, StoreState } from "./storeReader";

/** Share one refresh across timer, watcher and user requests. */
export function singleFlight<T>(run: () => Promise<T>): () => Promise<T> {
  let pending: Promise<T> | undefined;
  return () => {
    if (pending) return pending;
    const next = Promise.resolve().then(run);
    pending = next;
    const clear = () => { if (pending === next) pending = undefined; };
    void next.then(clear, clear);
    return next;
  };
}

/** One reader, one outstanding request, one coalesced trailing batch. */
export class StoreRefresh {
  private worker?: Worker;
  private changes = new Set<string>();
  private running = false;
  private root?: string;
  private selected?: string;
  private disposed = false;

  constructor(private readonly deliver: (root: string, patch: Partial<StoreState>) => void,
              private readonly failed: (error: Error) => void) {}

  request(root: string, selected?: string, changes: string[] = ["*"]) {
    if (this.disposed) return;
    if (root !== this.root) {
      this.changes.clear();
      this.changes.add("*");
    }
    this.root = root;
    this.selected = selected;
    for (const change of changes) this.changes.add(change);
    if (this.running) return;
    if (!this.worker) {
      const worker = new Worker(path.join(__dirname, "storeWorker.js"), { execArgv: [] });
      this.worker = worker;
      worker.on("error", error => {
        if (worker !== this.worker) return;
        this.worker = undefined;
        this.running = false;
        this.failed(error);
      });
      worker.on("exit", code => {
        if (worker !== this.worker) return;
        this.worker = undefined;
        this.running = false;
        this.failed(new Error("Store reader stopped (" + code + ")"));
      });
    }
    this.running = true;
    const batch: ReadRequest = { root, selected, changes: [...this.changes] };
    this.changes.clear();
    const active = this.worker;
    active.once("message", (patch: Partial<StoreState>) => {
      if (active !== this.worker) return;
      if (root === this.root && Object.keys(patch).length) this.deliver(root, patch);
      this.running = false;
      if (this.changes.size || this.selected !== selected || this.root !== root) {
        this.request(this.root!, this.selected, []);
      }
    });
    this.worker.postMessage(batch);
  }

  reset() {
    this.root = undefined;
    this.running = false;
    this.changes.clear();
    void this.worker?.terminate();
    this.worker = undefined;
  }

  dispose() {
    this.disposed = true;
    this.reset();
  }
}

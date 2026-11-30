// Embedded in the managed Pi extension. The receiving session owns its
// native wake. StateRoot keeps the message queued until Pi records it.
import { spawn } from "node:child_process";
import { watch } from "node:fs";
import { readdir } from "node:fs/promises";
import { createInterface } from "node:readline";

function piPeerReceiver(pi: any) {
  let generation = 0;
  let dispose: (() => void) | undefined;
  let checkReceipt: (() => void) | undefined;
  function stop() {
    generation++;
    dispose?.();
    dispose = undefined;
    checkReceipt = undefined;
  }

  pi.on("message_end", (event: any) => {
    if (event?.message?.customType === "stateroot-peer") setImmediate(() => checkReceipt?.());
  });

  async function start(ctx: any, session: unknown) {
    stop();
    if (typeof session !== "string" || !session || !ctx?.cwd ||
        typeof ctx.sessionManager?.getBranch !== "function" ||
        typeof ctx.sessionManager?.getSessionId !== "function" ||
        typeof pi.sendMessage !== "function") return;
    const started = generation;
    const current = () => started === generation && ctx.sessionManager.getSessionId() === session;
    const registration = await new Promise<any>((resolve) => {
      execFile(staterootBin(), ["peer", "join", "--harness", "pi", "--session", session, "--json"],
        { cwd: ctx.cwd, timeout: 8000, encoding: "utf8" }, (err, stdout) => {
          if (err) return resolve(undefined);
          try { resolve(JSON.parse(stdout)); } catch { resolve(undefined); }
        });
    });
    if (!current() || !registration?.peer?.address || !registration.inbox_directory) return;
    const address = registration.peer.address;
    const directory = registration.inbox_directory;
    let child: ReturnType<typeof spawn> | undefined;
    let reading = false;
    let offered: string | undefined;
    let issued: string | undefined;
    const recorded = (thread: string) => ctx.sessionManager.getBranch().some((entry: any) =>
      entry.type === "custom_message" && entry.customType === "stateroot-peer" &&
      entry.details?.thread === thread && entry.details?.to === address);
    function acknowledge() {
      if (current() && offered && child?.stdin?.writable && recorded(offered)) {
        child.stdin.end(offered + "\n");
        offered = undefined;
      }
    }
    checkReceipt = acknowledge;
    async function pump() {
      if (!current() || reading) return;
      if (child) { acknowledge(); return; }
      reading = true;
      try {
        const names = await readdir(directory);
        if (!current() || !names.some((name) => name.endsWith(".json"))) return;
        // An interrupted admission can still be in the native turn queue.
        if (issued && names.includes(issued + ".json") && !recorded(issued)) return;
        const bridge = spawn(staterootBin(), ["peer", "receive", "--as", address], {
          cwd: ctx.cwd, stdio: ["pipe", "pipe", "ignore"], timeout: 30000,
        });
        child = bridge;
        bridge.stdin.on("error", () => {}); // An interrupted bridge leaves mail pending.
        bridge.on("error", () => {});
        const lines = createInterface({ input: bridge.stdout });
        lines.once("line", (line) => {
          if (!current() || child !== bridge) { bridge.stdin.end(); return; }
          try {
            const item = JSON.parse(line);
            if (item.to !== address || typeof item.thread !== "string" || typeof item.notice !== "string") {
              throw new Error("unexpected peer delivery");
            }
            offered = item.thread;
            if (recorded(item.thread)) { acknowledge(); return; }
            issued = item.thread;
            pi.sendMessage({
              customType: "stateroot-peer", content: item.notice, display: true,
              details: { thread: item.thread, to: address },
            }, { deliverAs: "steer", triggerTurn: true });
            acknowledge();
          } catch {
            bridge.stdin.end();
          }
        });
        bridge.once("close", () => {
          lines.close();
          if (child !== bridge) return;
          child = undefined;
          offered = undefined;
          if (current() && issued && recorded(issued)) {
            issued = undefined;
            setImmediate(pump);
          }
        });
      } catch {
        // The native hook and explicit inbox still work if the watcher loses its directory.
      } finally {
        reading = false;
      }
    }
    let watcher: ReturnType<typeof watch> | undefined;
    try {
      watcher = watch(directory, { persistent: false }, () => { void pump(); });
      watcher.on("error", () => watcher?.close());
    } catch { /* Shared filesystems can lack watch support. */ }
    const timer = setInterval(pump, 5000);
    timer.unref();
    dispose = () => {
      clearInterval(timer);
      watcher?.close();
      child?.stdin?.end();
    };
    void pump();
  }
  return { start, stop };
}

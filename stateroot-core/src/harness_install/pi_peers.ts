// Embedded after the shared receiver. Pi's own session branch proves that a
// custom message became visible; sendMessage itself has no receipt.
function piPeerReceiver(pi: any) {
  let generation = 0;
  let receiver: { changed(): void; close(): void } | undefined;
  function stop() {
    generation++;
    receiver?.close();
    receiver = undefined;
  }
  pi.on("message_end", (event: any) => {
    if (event?.message?.customType === "stateroot-peer") setImmediate(() => receiver?.changed());
  });
  async function start(ctx: any, session: unknown) {
    stop();
    if (typeof session !== "string" || !session || !ctx?.cwd ||
        typeof ctx.sessionManager?.getBranch !== "function" ||
        typeof ctx.sessionManager?.getSessionId !== "function" ||
        typeof pi.sendMessage !== "function") return;
    const epoch = generation;
    const current = () => epoch === generation && ctx.sessionManager.getSessionId() === session;
    const bound = await registerPeerReceiver({
      command: staterootBin(), cwd: ctx.cwd, harness: "pi", session, current,
      recorded(thread: string, to: string) {
        const item = ctx.sessionManager.getBranch().find((entry: any) =>
          entry.type === "custom_message" && entry.customType === "stateroot-peer" &&
          entry.details?.thread === thread && entry.details?.to === to);
        return item && { mode: item.details.mode, native_id: item.id };
      },
      effectiveMode: (mode: string) => mode,
      submit(item: any, mode: string, to: string) {
        pi.sendMessage({
          customType: "stateroot-peer", content: item.notice, display: true,
          details: { thread: item.thread, to, mode },
        }, { deliverAs: mode === "steer" ? "steer" : "followUp", triggerTurn: true });
      },
    });
    if (current()) receiver = bound;
    else bound?.close();
  }
  return { start, stop };
}

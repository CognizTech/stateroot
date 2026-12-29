// Both entrypoints are documented by OpenCode. V2 uses id/setup, and modern
// V1 calls server(). The definition has no runtime package dependency.
function send(event: string, cwd: string, session: unknown, fields = {}) {
  if (typeof session !== "string" || !session || !cwd) return Promise.resolve("");
  return hookAsync(event, { ...fields, cwd, session_id: session, native_session_id: session }, cwd);
}

function contextText(digest: string) {
  return "\n\n<stateroot-opencode-context>\n" + digest + "\n</stateroot-opencode-context>";
}

async function server({ directory, client }: any) {
  // Bind only top-level sessions observed in this server's own workspace.
  const readers = new Map<string, any>();
  let disposed = false;
  const stop = (id: string) => {
    readers.get(id)?.receiver?.close();
    readers.delete(id);
  };
  async function listen(id: string) {
    if (disposed || !directory || typeof id !== "string" || !id || readers.has(id) ||
        !client?.session?.get || !client.session.promptAsync) return;
    const state: any = { pending: new Map(), receipts: new Map(), owns };
    readers.set(id, state);
    const current = () => readers.get(id) === state;
    async function owns() {
      const result = await client.session.get({ path: { id } });
      const session = result?.data;
      return current() && session?.id === id && session.directory === directory &&
        !session.parentID && !session.time?.archived && !session.time?.deleted;
    }
    try {
      if (!(await owns())) return;
      const receiver = await registerPeerReceiver({
        command: staterootBin(), cwd: directory, harness: "opencode", session: id, current,
        effectiveMode: () => "followup",
        recorded: (thread: string) => state.receipts.get(thread),
        admitted: () => undefined,
        submit(offer: any, _mode: string, to: string) {
          const messageID = "msg_" + crypto.randomUUID().replaceAll("-", "");
          const text = "StateRoot peer delivery " + offer.thread + " for " + to + "\n" + offer.notice;
          state.pending.set(messageID, { thread: offer.thread, text });
          void owns().then(async valid => {
            if (!valid) {
              if (current()) stop(id);
              return;
            }
            if (current()) {
              await client.session.promptAsync({path: { id }, body: {
                messageID, parts: [{type: "text", text}],
              }});
            }
          }).catch(() => { /* Only a matching native message can confirm admission. */ });
        },
      });
      if (current()) state.receiver = receiver;
      else receiver?.close();
    } catch { /* Prompt hooks continue when an older server lacks this API. */ }
    finally { if (current() && !state.receiver) stop(id); }
  }

  return {
    event: async ({ event }: any) => {
      const props = event?.properties;
      if (disposed || (!props && event?.type !== "server.instance.disposed")) return;
      switch (event.type) {
        case "session.updated":
          if (props.info && (props.info.parentID || props.info.time?.archived || props.info.time?.deleted ||
              (props.info.directory && props.info.directory !== directory))) stop(props.info.id);
          break;
        case "session.deleted":
          stop(props.info?.id);
          break;
        case "server.instance.disposed":
          disposed = true;
          for (const id of readers.keys()) stop(id);
          break;
        case "message.part.updated": {
          const part = props.part;
          const state = readers.get(part?.sessionID);
          const pending = state?.pending.get(part?.messageID);
          if (pending && part.type === "text" && part.text === pending.text) {
            // An HTTP response only accepts the request. Recheck workspace
            // ownership before recording the host's exact persisted part.
            if (!(await state.owns().catch(() => false))) {
              if (readers.get(part.sessionID) === state) stop(part.sessionID);
              return;
            }
            if (readers.get(part.sessionID) !== state || state.pending.get(part.messageID) !== pending) return;
            state.pending.delete(part.messageID);
            state.receipts.set(pending.thread, { mode: "followup", native_id: part.messageID });
            state.receiver?.changed();
          }
          break;
        }
        case "session.created":
          if (props.info?.directory === directory) {
            await send("session_start", directory, props.info.id);
            if (!props.info.parentID) await listen(props.info.id);
          }
          break;
        case "session.idle":
          await send("stop", directory, props.sessionID);
          await listen(props.sessionID);
          break;
        case "session.compacted":
          await send("post_compaction", directory, props.sessionID);
          break;
        case "session.error":
          await send("stop_failure", directory, props.sessionID, { error: props.error });
          break;
      }
    },
    "chat.message": async (input: any, output: any) => {
      const existing = readers.get(input.sessionID);
      // A native peer prompt must not call the normal inbox hook recursively.
      if (existing?.pending.has(input.messageID ?? output.message?.id)) return;
      await listen(input.sessionID);
      const digest = (await send("user_prompt_submit", directory, input.sessionID, {
        message_id: input.messageID ?? output.message?.id,
        parts: output.parts,
      })).trim();
      if (digest) {
        const text = output.parts.find((part: any) => part.type === "text" && !part.synthetic);
        if (text) text.text += contextText(digest);
        else output.parts.push({
          type: "text", text: contextText(digest).trimStart(), synthetic: true,
          id: "prt_" + crypto.randomUUID().replaceAll("-", ""),
          sessionID: input.sessionID, messageID: output.message.id,
        });
      }
    },
    "tool.execute.before": async (input: any, output: any) => {
      await send("pre_tool_use", directory, input.sessionID, {
        tool_name: input.tool, call_id: input.callID, tool_input: output.args,
      });
    },
    "tool.execute.after": async (input: any, output: any) => {
      await send("post_tool_use", directory, input.sessionID, {
        tool_name: input.tool, call_id: input.callID, tool_input: input.args,
        tool_response: output.output, metadata: output.metadata,
      });
    },
    "experimental.session.compacting": async (input: any) => {
      await send("pre_compact", directory, input.sessionID);
    },
  };
}

async function setup(ctx: any) {
  const directory = ctx.location.directory;
  const controller = new AbortController();
  await ctx.session.hook("prompt", async (event: any) => {
    const digest = (await send("user_prompt_submit", directory, event.sessionID, {
      prompt: event.prompt.text, message_id: event.messageID,
    })).trim();
    // Appending keeps native file, agent, and skill mention offsets valid.
    if (digest) event.prompt.text = (event.prompt.text ?? "") + contextText(digest);
  });
  await ctx.session.hook("compaction", async (event: any) => {
    await send("pre_compact", directory, event.sessionID);
  });
  await ctx.tool.hook("execute.before", async (event: any) => {
    await send("pre_tool_use", directory, event.sessionID ?? event.context?.sessionID, {
      tool_name: event.tool, call_id: event.id, tool_input: event.input,
    });
  });
  await ctx.tool.hook("execute.after", async (event: any) => {
    const session = event.sessionID ?? event.context?.sessionID;
    const fields = { tool_name: event.tool, call_id: event.id, tool_input: event.input };
    if (event.status === "completed") {
      await send("post_tool_use", directory, session, { ...fields, tool_response: event.result });
    } else if (event.status === "error") {
      await send("tool_failure", directory, session, { ...fields, error: event.error?.message });
    }
  });

  const lifecycle: Record<string, string> = {
    "session.created": "session_start",
    "session.execution.succeeded": "stop",
    "session.execution.failed": "stop_failure",
    "session.execution.interrupted": "stop_failure",
    "session.compaction.ended": "post_compaction",
  };
  void (async () => {
    try {
      for await (const event of ctx.event.subscribe({
        types: Object.keys(lifecycle), signal: controller.signal,
      })) {
        const data = event.data;
        const session = data?.sessionID ?? event.durable?.aggregateID;
        const canonical = lifecycle[event.type];
        if (!session || !canonical || (event.location && event.location.directory !== directory)) {
          continue;
        }
        // The public stream is server-wide and completion events may omit
        // location. Read the exact session before accepting its boundary.
        let native;
        try {
          const result = await ctx.session.get({ sessionID: session });
          native = result.data ?? result;
        } catch {
          continue; // A deleted or moved session cannot establish this boundary.
        }
        if (native.id !== session || native.location?.directory !== directory) continue;
        if (native.parentID && canonical === "session_start") {
          await send("subagent_start", directory, session, { parent_session_id: native.parentID });
        } else if (native.parentID && (canonical === "stop" || canonical === "stop_failure")) {
          await send("subagent_stop", directory, session, { parent_session_id: native.parentID, outcome: canonical });
        } else {
          await send(canonical, directory, session);
        }
      }
    } catch (error) {
      if (!controller.signal.aborted) console.error("StateRoot OpenCode event stream:", error);
    }
  })();
  return () => controller.abort();
}

export default { id: "stateroot", server, setup };

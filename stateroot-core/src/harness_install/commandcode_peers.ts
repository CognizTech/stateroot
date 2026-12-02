// StateRoot managed Command Code peer receiver
import { createHash } from 'node:crypto';
__STATEROOT_RECEIVER__

const binary = __STATEROOT_BIN__;
const receiptType = 'stateroot-peer';
const digest = (text: string) => createHash('sha256').update(text).digest('hex');
const header = (thread: string, to: string) => `StateRoot peer delivery ${thread} for ${to}`;

export default function (cmd: any) {
  let generation = 0;
  let receiver: any;
  let inspect: ((state: any) => void) | undefined;

  function stop() {
    ++generation;
    receiver?.close();
    receiver = inspect = undefined;
  }

  async function start(session: string) {
    stop();
    // A headless mod host can expose these methods without an idle prompt sink.
    if (!session || !cmd.cwd || cmd.ui?.capabilities?.surface !== true ||
        typeof cmd.session?.getCustomEntries !== 'function' ||
        typeof cmd.session?.appendCustomEntry !== 'function' ||
        typeof cmd.isIdle !== 'function' || typeof cmd.queueMessage !== 'function' ||
        typeof cmd.prompt?.submit !== 'function') return;
    const epoch = generation;
    const current = () => epoch === generation;
    const receipts = new Map<string, any>();
    const pending = new Map<string, any>();

    function remember(entry: any) {
      const data = entry.data;
      if (!data?.thread || !data.to) return;
      const key = header(data.thread, data.to);
      receipts.set(key, entry);
      if (data.status === 'issued') pending.set(key, data);
      else pending.delete(key);
    }
    function record(data: any) {
      const id = cmd.session.appendCustomEntry({ customType: receiptType, data });
      remember({ id, data });
    }
    for (const entry of cmd.session.getCustomEntries({ customType: receiptType })) remember(entry);

    inspect = state => {
      if (!current() || !pending.size || !Array.isArray(state?.messages) ||
          (state.sessionId && state.sessionId !== session)) return;
      // Native submission returns void. Read exact committed user input, and
      // retain its receipt ID in the host's session tree for retry and resume.
      for (const message of state.messages) {
        if (message.role !== 'user') continue;
        const blocks = Array.isArray(message.content) ? message.content : [{ type: 'text', text: message.content }];
        for (const block of blocks) {
          if (block.type !== 'text' || typeof block.text !== 'string') continue;
          const newline = block.text.indexOf('\n');
          const candidate = newline > 0 && pending.get(block.text.slice(0, newline));
          if (candidate && digest(block.text) === candidate.digest) {
            record({ ...candidate, status: 'presented' });
            receiver?.changed();
          }
        }
      }
    };

    const bound = await registerPeerReceiver({
      command: binary, cwd: cmd.cwd, harness: 'commandcode', session, current,
      recorded(thread: string, to: string) {
        const entry = receipts.get(header(thread, to));
        return entry?.data.status === 'presented' && { mode: entry.data.mode, native_id: entry.id };
      },
      admitted: (thread: string, to: string) => pending.get(header(thread, to)),
      effectiveMode: (mode: string) => cmd.isIdle() ? 'followup' : mode,
      submit(item: any, mode: string, to: string) {
        const text = header(item.thread, to) + '\n' + item.notice;
        const idle = cmd.isIdle();
        if (idle) mode = 'followup';
        record({ to, thread: item.thread, mode, digest: digest(text), status: 'issued' });
        if (idle) cmd.prompt.submit(text);
        else cmd.queueMessage({ content: text, deliverAs: mode === 'steer' ? 'steer' : 'follow-up' });
      },
    });
    if (current()) receiver = bound;
    else bound?.close();
  }

  cmd.hooks({
    onSessionStart({ sessionId }: any) {
      void start(sessionId).catch(error => console.warn('StateRoot Command Code peer receiver:', error.message));
    },
    onSessionEnd: stop,
    appendSystemPrompt() {
      return receiver?.address ? `Your StateRoot peer address is ${receiver.address}.` : undefined;
    },
    onTurnStart({ state }: any) { inspect?.(state); return state; },
    onTurnEnd({ state }: any) { inspect?.(state); return state; },
    onRunEnd({ state }: any) { inspect?.(state); },
  });
}

import { randomUUID } from "crypto";
import * as vscode from "vscode";
import { readPeerSessions, runCli } from "./cli";
import { projectRoot } from "./project";

interface Receipt {
  id: string;
  sender: string;
  time: number;
  labels: Record<string, string>;
}

interface Delivery {
  address: string;
  thread: string;
  status: string;
  wake_detail?: string;
  error?: string;
}

function deliveries(text: string, receipt: Receipt): Delivery[] {
  const report = JSON.parse(text);
  if (report?.request_id !== receipt.id || !Array.isArray(report.recipients) ||
      report.recipients.length !== Object.keys(receipt.labels).length ||
      report.recipients.some((r: Delivery) => !Object.hasOwn(receipt.labels, r?.address) ||
        typeof r.status !== "string" || !/^[a-f0-9]{32}@[a-f0-9]{32}$/.test(r.thread) ||
        !r.thread.endsWith("@" + r.address))) {
    throw new Error("Invalid broadcast receipt.");
  }
  return report.recipients;
}

async function inspect(root: string, receipt: Receipt, output: vscode.OutputChannel, initial?: string) {
  while (projectRoot() === root) {
    const text = initial ?? await runCli(["peer", "broadcast-status", receipt.id, "--as", receipt.sender, "--json"], root);
    initial = undefined;
    const rows = deliveries(text, receipt);
    if (projectRoot() !== root) return;
    const items = rows.map(row => ({
      label: receipt.labels[row.address],
      description: row.status,
      detail: row.error || row.wake_detail || row.thread,
      thread: row.thread,
    }));
    const choice = await vscode.window.showQuickPick([
      { label: "$(refresh) Refresh delivery status", thread: "" }, ...items,
    ], { title: "Broadcast · " + receipt.id, placeHolder: "Select a recipient to inspect the exchange and reply" });
    if (!choice || projectRoot() !== root) return;
    if (!choice.thread) continue;
    const exchange = await runCli(["peer", "show", choice.thread], root);
    if (projectRoot() !== root) return;
    output.appendLine(exchange.trimEnd());
    output.show(true);
    return;
  }
}

export async function broadcast(root: string, state: vscode.Memento, output: vscode.OutputChannel, history: boolean) {
  const key = "stateroot.broadcasts:" + root;
  const recent = state.get<Receipt[]>(key, []);
  try {
    if (history) {
      if (!recent.length) {
        void vscode.window.showInformationMessage("No broadcasts sent from this editor workspace yet.");
        return;
      }
      const choice = await vscode.window.showQuickPick(recent.map(receipt => ({
        label: new Date(receipt.time).toLocaleString(),
        description: Object.values(receipt.labels).join(", "),
        detail: receipt.id, receipt,
      })), { title: "Recent StateRoot broadcasts", matchOnDetail: true, matchOnDescription: true });
      if (choice) await inspect(root, choice.receipt, output);
      return;
    }

    // Check compatibility before registering the editor or asking for a message.
    await runCli(["peer", "broadcast", "--help"], root);
    const peers = (await readPeerSessions(root)).filter(p => !p.is_self && !p.session.startsWith("stateroot-editor-"));
    if (peers.length < 2) {
      void vscode.window.showInformationMessage("Broadcast needs two registered agent sessions in this project or its forks.");
      return;
    }
    const selected = await vscode.window.showQuickPick(peers.map(peer => ({
      label: peer.harness + " · " + (peer.fork ?? "trunk"),
      description: peer.session, detail: peer.address, peer,
    })), {
      canPickMany: true, title: "Broadcast to agents", placeHolder: "Select at least two sessions. Delivery may wake idle agents.",
      matchOnDescription: true, matchOnDetail: true,
    });
    if (!selected || !selected.length || projectRoot() !== root) return;
    if (selected.length < 2 || new Set(selected.map(s => JSON.stringify([s.peer.harness, s.peer.session]))).size !== selected.length) {
      void vscode.window.showWarningMessage("Select at least two different conversations, once each.");
      return;
    }
    const kind = await vscode.window.showQuickPick([
      { label: "Send a notice", description: "One-way update", flags: [] },
      { label: "Ask everyone", description: "Each agent can reply separately", flags: ["--ask"] },
      { label: "Steer active work", description: "Request an immediate correction where supported", flags: ["--mode", "steer"] },
    ], { title: "Broadcast to " + selected.length + " agents" });
    if (!kind) return;
    const message = await vscode.window.showInputBox({
      title: kind.label + " · " + selected.map(s => s.label).join(", "),
      prompt: "Press Enter to send from this editor workspace",
      validateInput: value => value.trim() ? undefined : "Enter a message.",
    });
    if (!message?.trim() || projectRoot() !== root) return;

    // A human in the editor never borrows a worker's address.
    const sessionKey = "stateroot.editorSession:" + root;
    const session = state.get<string>(sessionKey) ?? "stateroot-editor-" + randomUUID();
    await state.update(sessionKey, session);
    const joined = JSON.parse(await runCli(["peer", "join", "--harness", "vs_code", "--session", session, "--json"], root));
    const sender = joined?.peer?.address;
    if (joined?.peer?.session !== session || !/^[a-f0-9]{32}$/.test(sender)) throw new Error("Could not verify the editor sender.");
    const labels = Object.fromEntries(selected.map(s => [s.peer.address, s.label + " · " + s.peer.session.slice(0, 8)]));
    const receipt = { id: randomUUID(), time: Date.now(), sender, labels };
    const args = ["peer", "broadcast", "--as", sender, "--request-id", receipt.id, "--json",
      ...kind.flags, ...selected.flatMap(s => ["--to", s.peer.address]), "--", message];
    if (projectRoot() !== root) return;
    await state.update(key, [receipt, ...recent.slice(0, 19)]);
    output.appendLine("Broadcast " + receipt.id);
    let sent: string;
    try {
      sent = await vscode.window.withProgress({ location: vscode.ProgressLocation.Notification,
        title: "Sending to " + selected.length + " agents…" }, () => runCli(args, root, 330_000));
    } catch {
      const choice = await vscode.window.showWarningMessage("Broadcast delivery incomplete or unconfirmed. Some agents may already have received it.", "Inspect", "Retry same request");
      if (projectRoot() !== root) return;
      if (choice === "Inspect") return await inspect(root, receipt, output);
      if (choice !== "Retry same request") return;
      sent = await runCli(args, root, 330_000);
    }
    await inspect(root, receipt, output, sent);
  } catch (error) {
    if (projectRoot() !== root) return;
    const reason = error instanceof Error ? error.message : String(error);
    if (/unrecognized subcommand|unknown command/.test(reason)) {
      void vscode.window.showInformationMessage("Update the StateRoot CLI to use broadcasts.");
    } else {
      void vscode.window.showErrorMessage("StateRoot broadcast unavailable. Check the CLI and inspect recent broadcasts before resending.");
    }
  }
}

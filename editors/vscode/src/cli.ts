import * as vscode from "vscode";
import * as cp from "child_process";
import {
  autoInstallCli,
  findWorkingCli,
  type PlatformInfo,
  detectPlatform,
} from "./cliInstall";

const DOCS_URL = "https://stateroot.dev/docs/getting-started/installation";
const LEGACY_DELEGATION_TARGETS = ["claude", "codex", "kimi"].map(id => ({ id, display: id }));

export interface DelegationTarget {
  id: string;
  display: string;
}

export interface DelegationTargets {
  available: DelegationTarget[];
  legacy: boolean;
}

interface PeerSession {
  is_self?: boolean;
  address: string;
  harness: string;
  session: string;
  fork: string | null;
}

export function isPeerCommandUnavailable(error: unknown): boolean {
  return error instanceof Error && (error as Error & { code?: number }).code === 2 &&
    /unrecognized subcommand ['‘]peer['’]/.test(error.message);
}

export async function readPeerSessions(root: string): Promise<PeerSession[]> {
  const rows = JSON.parse(await runCli(["peer", "list", "--json"], root, 10_000));
  if (!Array.isArray(rows) || rows.some((row) =>
    typeof row?.address !== "string" || !/^[0-9a-f]{32}$/.test(row.address) ||
    typeof row.harness !== "string" || !row.harness || typeof row.session !== "string" ||
    !row.session || (row.fork !== null && typeof row.fork !== "string"))) {
    throw new Error("Invalid peer session list from the StateRoot CLI.");
  }
  return rows;
}

export async function readDelegationTargets(root: string): Promise<DelegationTargets> {
  let text: string;
  try {
    text = await runCli(["delegate", "targets", "--json"], root, 10_000);
  } catch (error) {
    if (error instanceof Error && (error as Error & { code?: number }).code === 2 &&
        /unrecognized subcommand ['‘]targets['’]/.test(error.message)) {
      return { available: LEGACY_DELEGATION_TARGETS, legacy: true };
    }
    throw error;
  }
  const doc = JSON.parse(text);
  if (doc?.schema_version !== "stateroot.delegation-targets.v1" || !Array.isArray(doc.targets)) {
    throw new Error("Unsupported delegation target report.");
  }
  const available: DelegationTarget[] = [];
  for (const target of doc.targets) {
    if (typeof target?.id !== "string" || !target.id || typeof target.display !== "string" || typeof target.available !== "boolean") {
      throw new Error("Invalid delegation target in the CLI report.");
    }
    if (target.available) available.push({ id: target.id, display: target.display });
  }
  return { available, legacy: false };
}

/** Auto-installed path for this extension-host session (never overwrites settings). */
let sessionCliPath: string | undefined;
let lastProbeAvailable: boolean | undefined;
const backgroundFailures = new Map<string, string>();

export function cliFailureMessage(
  error: cp.ExecFileException,
  stdout: string,
  stderr: string,
  timeoutMs: number
): string {
  const reason = error.code === "ERR_CHILD_PROCESS_STDIO_MAXBUFFER"
    ? "Command output exceeded the configured buffer."
    : error.killed
      ? `Command timed out after ${timeoutMs / 1000}s${error.signal ? ` (${error.signal})` : ""}.`
      : typeof error.code === "number"
        ? `Command exited with code ${error.code}.`
        : error.message;
  return [reason, stderr.trim() || stdout.trim()].filter(Boolean).join("\n");
}

export function useCli(binary: string): void {
  sessionCliPath = binary;
  lastProbeAvailable = true;
}

export function getPlatformInfo(): PlatformInfo {
  return detectPlatform();
}

export function isCliProbeAvailable(): boolean | undefined {
  return lastProbeAvailable;
}

export function cliPath(): string {
  if (sessionCliPath) {
    return sessionCliPath;
  }
  const configured = vscode.workspace.getConfiguration("stateroot").get<string>("cliPath");
  return configured && configured.trim() ? configured.trim() : "stateroot";
}

export function hasExplicitCliPathSetting(): boolean {
  const configured = vscode.workspace.getConfiguration("stateroot").get<string>("cliPath");
  return !!(configured && configured.trim());
}

/** Lightweight probe on activation — no install prompt. */
export async function refreshCliProbe(): Promise<boolean> {
  const working = await findWorkingCli(cliPath());
  if (working) {
    sessionCliPath = working;
    lastProbeAvailable = true;
    return true;
  }
  lastProbeAvailable = false;
  return false;
}

async function resolveCliForRun(
  allowInstall: boolean,
  output: vscode.OutputChannel,
  installAttempted: { value: boolean }
): Promise<string | undefined> {
  let working = await findWorkingCli(cliPath());
  if (working) {
    sessionCliPath = working;
    lastProbeAvailable = true;
    return working;
  }
  lastProbeAvailable = false;
  if (!allowInstall || installAttempted.value) {
    return undefined;
  }
  installAttempted.value = true;
  const installed = await autoInstallCli(output);
  if (installed) {
    sessionCliPath = installed;
    lastProbeAvailable = true;
    return installed;
  }
  return undefined;
}

export function runCli(
  args: string[],
  cwd: string,
  timeoutMs = 20_000,
  binary = cliPath(),
  env?: NodeJS.ProcessEnv
): Promise<string> {
  return new Promise((resolve, reject) => {
    cp.execFile(
      binary,
      args,
      {
        cwd,
        timeout: timeoutMs,
        maxBuffer: 4 * 1024 * 1024,
        env: env ? { ...process.env, ...env } : undefined,
      },
      (err, stdout, stderr) => {
        if (err) {
          const error = err as NodeJS.ErrnoException;
          if (error.code === "ENOENT") {
            reject(Object.assign(new Error("ENOENT"), { code: "ENOENT" }));
            return;
          }
          reject(Object.assign(new Error(cliFailureMessage(err, stdout, stderr, timeoutMs)), {
            code: err.code, killed: err.killed, signal: err.signal,
          }));
          return;
        }
        resolve(stdout);
      }
    );
  });
}

/** Deliberate install entry point (Command Palette / status bar). */
export async function installCliCommand(output: vscode.OutputChannel): Promise<boolean> {
  const installed = await autoInstallCli(output);
  if (!installed) {
    return false;
  }
  sessionCliPath = installed;
  lastProbeAvailable = true;
  output.show(true);
  vscode.window.showInformationMessage(`StateRoot CLI installed: ${installed}`);
  return true;
}

export async function runCliReport(
  args: string[],
  cwd: string,
  output: vscode.OutputChannel,
  timeoutMs?: number,
  options?: { allowInstall?: boolean; notifyOnError?: boolean }
): Promise<string | undefined> {
  const allowInstall = options?.allowInstall !== false;
  const installAttempted = { value: false };
  const binary = await resolveCliForRun(allowInstall, output, installAttempted);
  if (!binary) {
    if (allowInstall) {
      await offerDocsOnly();
    }
    return undefined;
  }

  const failureKey = `${cwd}\0${binary}\0${args.join("\0")}`;
  const reportFailure = (message: string) => {
    if (options?.notifyOnError !== false) {
      void vscode.window.showErrorMessage(`stateroot ${args[0]} failed: ${message}`);
    } else if (backgroundFailures.get(failureKey) === message) {
      return;
    }
    backgroundFailures.set(failureKey, message);
    output.appendLine(`$ stateroot ${args.join(" ")}`);
    output.appendLine(`Binary: ${binary}; working directory: ${cwd}`);
    output.appendLine(message);
  };

  try {
    const out = await runCli(args, cwd, timeoutMs, binary);
    backgroundFailures.delete(failureKey);
    output.appendLine(`$ stateroot ${args.join(" ")}`);
    if (out.trim()) {
      output.appendLine(out.trimEnd());
    }
    return out;
  } catch (err: unknown) {
    const message = err instanceof Error ? err.message : String(err);
    const isEnoent = message === "ENOENT" || (err as { code?: string })?.code === "ENOENT";
    if (isEnoent && allowInstall) {
      sessionCliPath = undefined;
      const retried = await resolveCliForRun(true, output, installAttempted);
      if (retried) {
        try {
          const out = await runCli(args, cwd, timeoutMs, retried);
          backgroundFailures.delete(failureKey);
          output.appendLine(`$ stateroot ${args.join(" ")}`);
          if (out.trim()) {
            output.appendLine(out.trimEnd());
          }
          return out;
        } catch (retryErr: unknown) {
          const retryMsg = retryErr instanceof Error ? retryErr.message : String(retryErr);
          reportFailure(retryMsg);
          return undefined;
        }
      }
      await offerDocsOnly();
      return undefined;
    }
    reportFailure(message);
    return undefined;
  }
}

async function offerDocsOnly(): Promise<void> {
  const pick = await vscode.window.showErrorMessage(
    "The `stateroot` binary is not available on this extension host.",
    "Open docs"
  );
  if (pick === "Open docs") {
    await vscode.env.openExternal(vscode.Uri.parse(DOCS_URL));
  }
}

export interface DelegateListReport {
  records: Array<{
    id: string;
    harness: string;
    status: string;
    task: string;
  }>;
  degraded: Array<{ file: string; reason: string }>;
}

/** Ordinary rows are `id · harness · status · task`; degraded observations
 * are `filename · degraded · reason`. A filename is never a worker id. */
export function parseDelegateList(text: string): DelegateListReport {
  const report: DelegateListReport = { records: [], degraded: [] };
  for (const line of text.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed || trimmed.startsWith("no delegations")) {
      continue;
    }
    const parts = trimmed.split(" · ");
    if (parts.length < 3) {
      continue;
    }
    if (parts[1] === "degraded") {
      report.degraded.push({ file: parts[0], reason: parts.slice(2).join(" · ") });
      continue;
    }
    report.records.push({
      id: parts[0],
      harness: parts[1],
      status: parts[2],
      task: parts.slice(3).join(" · "),
    });
  }
  return report;
}

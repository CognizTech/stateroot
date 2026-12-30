import * as vscode from "vscode";
import * as cp from "child_process";
import {
  autoInstallCli,
  findWorkingCli,
  type PlatformInfo,
  detectPlatform,
} from "./cliInstall";
import { helpSupportsMergeVerification, isStaleIntegrationCli } from "./mergeAttempt";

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

/** Detect optional staged-merge verification from the installed CLI's help.
 * false = older CLI without the flag; undefined = probe failed (do not claim
 * either capability). The extension keeps authored --evidence usable in every case. */
export async function readMergeVerificationSupport(root: string): Promise<boolean | undefined> {
  try {
    const help = await runCli(["merge", "--help"], root, 10_000, cliPath());
    return helpSupportsMergeVerification(help);
  } catch (error) {
    return isStaleIntegrationCli(error) ? false : undefined;
  }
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

export interface DelegateListRetry {
  worker_depth?: number;
  max_depth?: number;
  reserved_at?: string | null;
  ended_at?: string | null;
  outcome_root?: string | null;
  attempt?: number;
  worker_launch?: string | null;
  parent_launch?: string | null;
  harness?: string | null;
  outcome?: string | null;
}

export interface DelegateListRecord {
  id: string;
  harness: string;
  status: string;
  task: string;
  worker_launch?: string | null;
  parent_launch?: string | null;
  parent_harness?: string | null;
  worker_depth?: number;
  max_depth?: number;
  remaining?: number;
  attempt?: number;
  retries?: DelegateListRetry[];
  plan_id?: string | null;
  fork_id?: string | null;
  caller_fork?: string | null;
  ts?: string | null;
  last_activity?: string | null;
  last_event?: string | null;
  finished_at?: string | null;
  outcome_root?: string | null;
}

export interface DelegateListSession {
  address: string;
  harness: string;
  session: string;
  fork: string | null;
  registered_at?: string;
}

export interface DelegateListReport {
  records: DelegateListRecord[];
  degraded: Array<{ file: string; reason: string }>;
  /** True when IDs come from the JSON graph and must be matched exactly. */
  exact?: boolean;
  related?: DelegateListRecord[];
  sessions?: DelegateListSession[];
  malformed?: Array<{ reason: string }>;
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

function optionalText(value: unknown): string | null | undefined {
  if (value == null) return value as null | undefined;
  return typeof value === "string" ? value : undefined;
}

function optionalInt(value: unknown): number | undefined {
  return typeof value === "number" && Number.isInteger(value) ? value : undefined;
}

function parseRetry(value: unknown): DelegateListRetry | undefined {
  if (!value || typeof value !== "object" || Array.isArray(value)) return undefined;
  const row = value as Record<string, unknown>;
  return {
    worker_depth: optionalInt(row.worker_depth),
    max_depth: optionalInt(row.max_depth),
    reserved_at: optionalText(row.reserved_at),
    ended_at: optionalText(row.ended_at),
    outcome_root: optionalText(row.outcome_root),
    attempt: optionalInt(row.attempt),
    worker_launch: optionalText(row.worker_launch),
    parent_launch: optionalText(row.parent_launch),
    harness: optionalText(row.harness),
    outcome: optionalText(row.outcome),
  };
}

function parseListRecord(value: unknown): DelegateListRecord | undefined {
  if (!value || typeof value !== "object" || Array.isArray(value)) return undefined;
  const row = value as Record<string, unknown>;
  if (typeof row.id !== "string" || !row.id) return undefined;
  const retries = Array.isArray(row.retries)
    ? row.retries.map(parseRetry).filter((item): item is DelegateListRetry => !!item)
    : undefined;
  return {
    id: row.id,
    harness: typeof row.harness === "string" && row.harness ? row.harness : "unknown",
    status: typeof row.status === "string" && row.status ? row.status : "unknown",
    task: typeof row.task === "string" ? row.task : "",
    worker_launch: optionalText(row.worker_launch),
    parent_launch: optionalText(row.parent_launch),
    parent_harness: optionalText(row.parent_harness),
    worker_depth: optionalInt(row.worker_depth),
    max_depth: optionalInt(row.max_depth),
    remaining: optionalInt(row.remaining),
    attempt: optionalInt(row.attempt),
    retries,
    plan_id: optionalText(row.plan_id),
    fork_id: optionalText(row.fork_id),
    caller_fork: optionalText(row.caller_fork),
    ts: optionalText(row.ts),
    last_activity: optionalText(row.last_activity),
    last_event: optionalText(row.last_event),
    finished_at: optionalText(row.finished_at),
    outcome_root: optionalText(row.outcome_root),
  };
}

function parseSession(value: unknown): DelegateListSession | undefined {
  if (!value || typeof value !== "object" || Array.isArray(value)) return undefined;
  const row = value as Record<string, unknown>;
  if (typeof row.address !== "string" || !row.address || typeof row.harness !== "string" || !row.harness ||
      typeof row.session !== "string" || !row.session) {
    return undefined;
  }
  return {
    address: row.address,
    harness: row.harness,
    session: row.session,
    fork: row.fork === null || typeof row.fork === "string" ? row.fork : null,
    registered_at: typeof row.registered_at === "string" ? row.registered_at : undefined,
  };
}

/** Parse `delegate list --json`. Unknown schemas and non-JSON stay undefined
 * so the Work view can fall back to the text list and store records. */
export function parseDelegateListJson(text: string): DelegateListReport | undefined {
  let doc: unknown;
  try {
    doc = JSON.parse(text);
  } catch {
    return undefined;
  }
  if (!doc || typeof doc !== "object" || Array.isArray(doc)) return undefined;
  const value = doc as Record<string, unknown>;
  if (value.schema_version !== "stateroot.delegation-list.v1" || !Array.isArray(value.records)) {
    return undefined;
  }
  const malformed: Array<{ reason: string }> = [];
  const takeRecords = (rows: unknown, label: string): DelegateListRecord[] => {
    if (!Array.isArray(rows)) return [];
    const out: DelegateListRecord[] = [];
    rows.forEach((row, index) => {
      const parsed = parseListRecord(row);
      if (parsed) out.push(parsed);
      else malformed.push({ reason: `${label}[${index}] is missing an exact id` });
    });
    return out;
  };
  const degraded = Array.isArray(value.degraded)
    ? value.degraded.flatMap((row) => {
        if (!row || typeof row !== "object" || Array.isArray(row)) return [];
        const item = row as Record<string, unknown>;
        return typeof item.file === "string" && typeof item.reason === "string"
          ? [{ file: item.file, reason: item.reason }]
          : [];
      })
    : [];
  const sessions = Array.isArray(value.sessions)
    ? value.sessions.map(parseSession).filter((row): row is DelegateListSession => !!row)
    : [];
  return {
    exact: true,
    records: takeRecords(value.records, "records"),
    related: takeRecords(value.related, "related"),
    sessions,
    degraded,
    malformed: malformed.length ? malformed : undefined,
  };
}

import * as fs from "fs";
import * as os from "os";
import * as path from "path";
import * as vscode from "vscode";
import { STORE } from "./store";

export function projectRoot(): string | undefined {
  for (const folder of vscode.workspace.workspaceFolders ?? []) {
    const dir = folder.uri.fsPath;
    if (fs.existsSync(path.join(dir, STORE, "manifest.json"))) {
      return dir;
    }
  }
  return undefined;
}

/** Avoid initializing the user profile, a drive root or a nested project twice. */
export async function needsProjectInit(folder: string): Promise<boolean> {
  let current = path.resolve(folder);
  if (current === path.parse(current).root || current === path.resolve(os.homedir())) return false;
  for (;;) {
    try {
      await fs.promises.access(path.join(current, STORE, "manifest.json"));
      return false;
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error;
    }
    const parent = path.dirname(current);
    if (parent === current) return true;
    current = parent;
  }
}

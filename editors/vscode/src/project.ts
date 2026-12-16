import * as fs from "fs";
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

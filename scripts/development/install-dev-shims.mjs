#!/usr/bin/env node
/**
 * Installs the `ubume-dev` and `ubd` shell shims (`.cmd` files on Windows) that run this
 * checkout through `development/run-local-dev.mjs`. Re-running replaces only those two shims;
 * the published `ubume` command is never created, replaced or removed.
 *
 * Bin directory: `UBUME_DEV_BIN_DIR`, else the global npm prefix's bin, else `~/.local/bin`.
 */

import { execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { chmodSync, mkdirSync, realpathSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { repoPath } from "../lib/repo-root.mjs";

const currentFile = fileURLToPath(import.meta.url);
const launcherPath = repoPath("scripts", "development", "run-local-dev.mjs");

// Both shim names launch the same local-repo dev launcher. `ubd` is the short
// alias for `ubume-dev`.
export const SHIM_NAMES = ["ubume-dev", "ubd"];

export function resolveInstallBinDir(env = process.env) {
  const override = env.UBUME_DEV_BIN_DIR?.trim();
  if (override) return override;

  try {
    const prefix = execFileSync("npm", ["prefix", "-g"], {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    }).trim();
    if (prefix) {
      return process.platform === "win32" ? prefix : join(prefix, "bin");
    }
  } catch {
    // Fall back below when npm is not available.
  }

  return join(homedir(), ".local", "bin");
}

function posixSingleQuote(value) {
  return `'${value.replace(/'/g, "'\\''")}'`;
}

function formatWindowsCmdQuoted(value) {
  if (/[\u0000-\u001f\u007f"&|<>^`!;]/.test(value)) {
    throw new Error(`Unsafe launcher path for Windows .cmd shim: ${value}`);
  }
  return `"${value.replace(/%/g, "%%")}"`;
}

export function createUbumeDevShim(options = {}) {
  const binDir = options.binDir ?? resolveInstallBinDir(options.env ?? process.env);
  if (/[\u0000-\u001f\u007f]/.test(launcherPath)) {
    throw new Error(`Unsafe control character in launcher path: ${launcherPath}`);
  }
  const contents = process.platform === "win32"
    ? `@echo off\r\nnode ${formatWindowsCmdQuoted(launcherPath)} %*\r\n`
    : `#!/usr/bin/env sh\nexec node ${posixSingleQuote(launcherPath)} "$@"\n`;

  mkdirSync(binDir, { recursive: true });

  const shimPaths = SHIM_NAMES.map((name) => {
    const shimPath = join(binDir, process.platform === "win32" ? `${name}.cmd` : name);
    const tmpPath = `${shimPath}.${randomUUID()}.tmp`;
    const mode = process.platform === "win32" ? 0o600 : 0o755;
    try {
      writeFileSync(tmpPath, contents, { encoding: "utf8", flag: "wx", mode });
      if (process.platform !== "win32") {
        chmodSync(tmpPath, 0o755);
      }
      renameSync(tmpPath, shimPath);
    } finally {
      rmSync(tmpPath, { force: true });
    }
    return shimPath;
  });

  // shimPath kept for backward compatibility (the primary ubume-dev shim).
  return { binDir, shimPath: shimPaths[0], shimPaths, launcherPath };
}

function isDirectExecution() {
  try {
    return Boolean(process.argv[1]) && realpathSync(process.argv[1]) === realpathSync(currentFile);
  } catch {
    return false;
  }
}

if (isDirectExecution()) {
  const result = createUbumeDevShim();
  console.log(`Installed ${SHIM_NAMES.join(", ")} -> ${result.launcherPath}`);
  for (const shimPath of result.shimPaths) {
    console.log(`Shim: ${shimPath}`);
  }
  console.log("The published ubume command was not modified.");
}

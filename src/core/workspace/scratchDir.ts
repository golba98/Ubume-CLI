/**
 * Describes, lazily creates, removes when unused, and prunes per-session
 * `.ubume/scratch/<session>` folders where the Local agent keeps throwaway test/debug files.
 */

import {
  lstatSync,
  mkdirSync,
  readdirSync,
  realpathSync,
  rmdirSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { join, sep } from "node:path";

/** Workspace-relative home for agent throwaway files (test harnesses, probe scripts, logs). */
export const SCRATCH_RELATIVE_DIR = ".ubume/scratch";

const DEFAULT_MAX_AGE_MS = 7 * 24 * 60 * 60 * 1000;
const SAFE_SESSION_ID = /^[A-Za-z0-9_-]+$/;
const SCRATCH_GITIGNORE = ".gitignore";

function isContainedInRealRoot(realRoot: string, realCandidate: string): boolean {
  return (
    realCandidate === realRoot ||
    realCandidate.startsWith(realRoot.endsWith(sep) ? realRoot : `${realRoot}${sep}`)
  );
}

function assertNonSymlinkContainedDir(realRoot: string, dirPath: string): string {
  const st = lstatSync(dirPath);
  if (st.isSymbolicLink() || !st.isDirectory()) {
    throw new Error(`Unsafe scratch directory (not a real directory): ${dirPath}`);
  }
  const realDir = realpathSync(dirPath);
  if (!isContainedInRealRoot(realRoot, realDir)) {
    throw new Error(`Scratch directory escapes workspace root: ${dirPath}`);
  }
  return realDir;
}

function ensureNonSymlinkContainedDir(realRoot: string, dirPath: string, mode = 0o700): string {
  try {
    const st = lstatSync(dirPath);
    if (st.isSymbolicLink() || !st.isDirectory()) {
      throw new Error(`Unsafe scratch directory (symlink or non-directory): ${dirPath}`);
    }
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") {
      mkdirSync(dirPath, { mode });
    } else {
      throw error;
    }
  }
  return assertNonSymlinkContainedDir(realRoot, dirPath);
}

interface SessionScratchDir {
  absolutePath: string;
  relativePath: string;
}

/** Names the workspace-relative scratch root without creating it. */
export function resolveScratchRoot(workspaceRoot: string): string {
  return join(workspaceRoot, ".ubume", "scratch");
}

/** Name the session scratch folder without touching the filesystem. */
export function describeSessionScratchDir(
  workspaceRoot: string,
  sessionId: string,
): SessionScratchDir {
  if (!SAFE_SESSION_ID.test(sessionId)) throw new Error(`Unsafe scratch session id: ${sessionId}`);
  return {
    absolutePath: join(resolveScratchRoot(workspaceRoot), sessionId),
    relativePath: `${SCRATCH_RELATIVE_DIR}/${sessionId}`,
  };
}

/** True when a tool path or shell command targets the workspace scratch folder. */
export function mentionsScratchDir(value: string): boolean {
  return value.replace(/\\/g, "/").includes(SCRATCH_RELATIVE_DIR);
}

/**
 * Create `.ubume/scratch/<sessionId>` inside the workspace. The scratch root
 * carries its own `*` .gitignore so git ignores it without touching the
 * project's ignore rules. It lives in the workspace (not the OS temp dir)
 * because sandboxed shells only get a persistent writable workspace. Call it
 * only once a tool actually targets the folder, so unused sessions leave no
 * trace in the project.
 */
export function ensureSessionScratchDir(
  workspaceRoot: string,
  sessionId: string,
): SessionScratchDir {
  const scratch = describeSessionScratchDir(workspaceRoot, sessionId);
  const realRoot = realpathSync(workspaceRoot);
  const ubumeDir = join(workspaceRoot, ".ubume");
  const root = resolveScratchRoot(workspaceRoot);

  ensureNonSymlinkContainedDir(realRoot, ubumeDir);
  const realScratchRoot = ensureNonSymlinkContainedDir(realRoot, root);

  const gitignore = join(root, SCRATCH_GITIGNORE);
  try {
    writeFileSync(gitignore, "*\n", { encoding: "utf8", flag: "wx", mode: 0o600 });
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "EEXIST") {
      throw error;
    }
  }
  const gitignoreStat = lstatSync(gitignore);
  if (gitignoreStat.isSymbolicLink() || !gitignoreStat.isFile()) {
    throw new Error(`Unsafe scratch .gitignore (symlink or non-file): ${gitignore}`);
  }
  if (!isContainedInRealRoot(realScratchRoot, realpathSync(gitignore))) {
    throw new Error(`Scratch .gitignore escapes scratch root: ${gitignore}`);
  }

  ensureNonSymlinkContainedDir(realScratchRoot, scratch.absolutePath);
  return scratch;
}

function removeDirIfEmpty(
  realRoot: string,
  dir: string,
  ignoredEntries: readonly string[] = [],
): boolean {
  let entries: string[];
  try {
    const dirStat = lstatSync(dir);
    if (dirStat.isSymbolicLink() || !dirStat.isDirectory()) return false;
    if (!isContainedInRealRoot(realRoot, realpathSync(dir))) return false;
    entries = readdirSync(dir);
  } catch {
    return false;
  }
  if (entries.some((entry) => !ignoredEntries.includes(entry))) return false;
  for (const entry of entries) {
    const entryPath = join(dir, entry);
    const entryStat = lstatSync(entryPath);
    if (entryStat.isSymbolicLink() || entryStat.isDirectory()) return false;
    rmSync(entryPath, { force: true });
  }
  rmdirSync(dir);
  return true;
}

/**
 * Best-effort removal of an empty session scratch folder, then of the
 * `.ubume/scratch` root (when only its .gitignore remains) and `.ubume`
 * (when nothing else lives there), so a session that never used scratch
 * leaves the project untouched.
 */
export function removeUnusedSessionScratchDir(workspaceRoot: string, sessionId: string): void {
  try {
    const scratch = describeSessionScratchDir(workspaceRoot, sessionId);
    const realRoot = realpathSync(workspaceRoot);
    const scratchExists = (() => {
      try {
        lstatSync(scratch.absolutePath);
        return true;
      } catch {
        return false;
      }
    })();
    if (scratchExists && !removeDirIfEmpty(realRoot, scratch.absolutePath)) return;
    const root = resolveScratchRoot(workspaceRoot);
    if (!removeDirIfEmpty(realRoot, root, [SCRATCH_GITIGNORE])) return;
    removeDirIfEmpty(realRoot, join(workspaceRoot, ".ubume"));
  } catch {
    // A locked or vanished folder must not break the run that triggered cleanup.
  }
}

/** Best-effort removal of session scratch folders older than `maxAgeMs`. */
export function pruneStaleScratchDirs(
  workspaceRoot: string,
  options: { keep?: string; maxAgeMs?: number; now?: number } = {},
): void {
  const root = resolveScratchRoot(workspaceRoot);
  const cutoff = (options.now ?? Date.now()) - (options.maxAgeMs ?? DEFAULT_MAX_AGE_MS);
  let realScratchRoot: string;
  let entries;
  try {
    const realRoot = realpathSync(workspaceRoot);
    realScratchRoot = assertNonSymlinkContainedDir(realRoot, root);
    entries = readdirSync(root, { withFileTypes: true });
  } catch {
    return;
  }
  for (const entry of entries) {
    if (entry.isSymbolicLink() || !entry.isDirectory() || entry.name === options.keep) continue;
    const dir = join(root, entry.name);
    try {
      const st = lstatSync(dir);
      if (st.isSymbolicLink() || !st.isDirectory()) continue;
      if (!isContainedInRealRoot(realScratchRoot, realpathSync(dir))) continue;
      if (st.mtimeMs < cutoff) rmSync(dir, { recursive: true, force: true });
    } catch {
      // A locked or vanished folder must not break the run that triggered pruning.
    }
  }
}

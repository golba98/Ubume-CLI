/**
 * Shared helpers for parity scripts. Each `parity/<package>/dump.ts` imports functions from the
 * frozen TypeScript reference and writes goldens into `golden/<package>/`, which Rust tests replay.
 *
 * Run with Bun from anywhere: `bun parity/<package>/dump.ts`.
 */
import { existsSync, mkdirSync, mkdtempSync, realpathSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";

export const REPO = resolve(import.meta.dir, "..");
export const ORACLE = process.env.UBUME_TS_ORACLE ?? findReference();

/** The reference is kept in `.cache/ubume-ts-ref` beside the repository or above its worktrees. */
function findReference(): string {
  for (let folder = dirname(REPO); ; folder = dirname(folder)) {
    const candidate = join(folder, ".cache", "ubume-ts-ref");
    if (existsSync(candidate)) return realpathSync(candidate);
    if (folder === dirname(folder)) {
      throw new Error("No .cache/ubume-ts-ref above the repository. Set UBUME_TS_ORACLE.");
    }
  }
}

/** Absolute path inside the reference, for dynamic `import()`. */
export function oracle(path: string): string {
  return join(ORACLE, path);
}

/** Imports a module from the reference source tree or its `node_modules`. */
// biome-ignore lint/suspicious/noExplicitAny: parity scripts consume untyped reference modules.
export async function load(path: string): Promise<any> {
  return await import(oracle(path));
}

/** Writes `golden/<package>/<name>` as compact JSON with a trailing newline. */
export function writeGolden(pkg: string, name: string, data: unknown): void {
  const file = join(REPO, "golden", pkg, name);
  mkdirSync(dirname(file), { recursive: true });
  const text = `${JSON.stringify(data)}\n`;
  writeFileSync(file, text);
  console.log(`golden/${pkg}/${name}  ${text.length} bytes`);
}

/** Writes a generated source file relative to the repository root. */
export function writeGenerated(path: string, text: string): void {
  const file = join(REPO, path);
  mkdirSync(dirname(file), { recursive: true });
  writeFileSync(file, text);
  console.log(`${path}  ${text.length} bytes`);
}

/** Deterministic PRNG (mulberry32) so corpora are reproducible. */
export function rng(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

export function pick<T>(random: () => number, items: readonly T[]): T {
  return items[Math.floor(random() * items.length)] as T;
}

export function int(random: () => number, min: number, max: number): number {
  return min + Math.floor(random() * (max - min + 1));
}

/** Collapses a per-code-point predicate into inclusive ranges over Unicode scalar values. */
export function scalarRanges(test: (codePoint: number) => boolean): [number, number][] {
  const ranges: [number, number][] = [];
  let start = -1;
  for (let cp = 0; cp <= 0x10ffff; cp += 1) {
    const inside = !(cp >= 0xd800 && cp <= 0xdfff) && test(cp);
    if (inside && start < 0) start = cp;
    if (!inside && start >= 0) {
      ranges.push([start, cp - 1]);
      start = -1;
    }
  }
  if (start >= 0) ranges.push([start, 0x10ffff]);
  return ranges;
}

/** Runtime facts recorded beside goldens so a regeneration under a different runtime is visible. */
export function runtimeInfo(): Record<string, string> {
  return {
    bun: Bun.version,
    icu: process.versions.icu ?? "",
    unicode: process.versions.unicode ?? "",
  };
}

/**
 * Points every location the reference reads or writes user data at a fresh temporary folder
 * and returns that folder. Call it before importing reference code that touches the disk, so
 * a parity script can never read or change the owner's real settings, chats or provider data.
 * Provider executables are pointed at a missing file, so none can be launched by accident.
 */
export function isolate(): string {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "ubume-parity-")));
  for (const dir of ["home", "data", "plans", "project", "codex", "claude", "vibe", "xdg"]) {
    mkdirSync(join(root, dir), { recursive: true });
  }
  const missing = join(root, "missing-executable");
  Object.assign(process.env, {
    HOME: join(root, "home"),
    USERPROFILE: join(root, "home"),
    CODEX_HOME: join(root, "codex"),
    UBUME_DATA_DIR: join(root, "data"),
    UBUME_PLAN_DIR: join(root, "plans"),
    CODEXA_DATA_DIR: join(root, "legacy-data"),
    CLAUDE_CONFIG_DIR: join(root, "claude"),
    VIBE_HOME: join(root, "vibe"),
    XDG_DATA_HOME: join(root, "xdg"),
    XDG_CONFIG_HOME: join(root, "xdg"),
    CODEX_EXECUTABLE: missing,
    CLAUDE_EXECUTABLE: missing,
    UBUME_UPDATE_CHECK: "0",
  });
  for (const key of ["CODEX_WORKSPACE_ROOT", "CODEXA_PLAN_DIR", "LOCALAPPDATA", "APPDATA"]) delete process.env[key];
  return root;
}

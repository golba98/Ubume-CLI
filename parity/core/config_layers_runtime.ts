/**
 * Goldens for `config/runtimeConfig.ts`: normalizing, merging, diffing and resolving runtime
 * configurations, writable roots, and the status texts.
 *
 * Run without arguments. The script runs itself once per host kind, because the reference
 * reads the platform and path rules from process globals:
 *  - `posix`: the real path module, with the platform reported as macOS or Linux per case;
 *  - `win32`: `node:path` replaced by its Windows flavor and the platform reported as Windows.
 */
import { mock } from "bun:test";
import * as realPath from "node:path";
import { int, oracle, pick, rng, writeGolden } from "../lib.ts";

const mode = process.argv[2];

if (!mode) {
  const out: Record<string, unknown> = {};
  for (const kind of ["posix", "win32"]) {
    const child = Bun.spawnSync(["bun", import.meta.path, kind], { stdout: "pipe", stderr: "inherit" });
    if (child.exitCode !== 0) throw new Error(`${kind} run failed`);
    out[kind] = JSON.parse(child.stdout.toString());
  }
  writeGolden("core", "config_layers_runtime.json", out);
  process.exit(0);
}

const RUNTIME = oracle("src/config/runtimeConfig.ts");
const windows = mode === "win32";
if (windows) {
  const win = realPath.win32;
  const shim = { ...win, win32: win, posix: realPath.posix };
  const module = { ...shim, default: shim };
  mock.module("node:path", () => module);
  mock.module("path", () => module);
}

const runtime = await import(RUNTIME);
const random = rng(windows ? 1_208_2026 : 2_026_1208);

const PROVIDERS = ["codex-subprocess", "openai-native", "", "  ", " codex-subprocess", "claude", "Codex-Subprocess"];
const MODELS = ["gpt-5.4", "gpt-5.4-mini", " gpt-5.5 ", "", "   ", "\u00a0x\u00a0", "日本", "a\tb", "\ufeffm"];
const REASONING = ["high", "low", "medium", "xhigh", "max", "none", "", "  ", " ultra-think ", "custom_level"];
const MODES = ["suggest", "auto-edit", "full-auto"];
const APPROVALS = ["inherit", "untrusted", "on-request", "never"];
const SANDBOXES = ["inherit", "read-only", "workspace-write", "danger-full-access"];
const NETWORK = ["inherit", "enabled", "disabled"];
const TIERS = ["flex", "fast"];
const PERSONALITIES = ["none", "friendly", "pragmatic"];
const COMMAND_PATHS = ["/opt/codex", " /opt/codex ", "", "   ", "C:\\Tools\\codex.exe", "codex", "\u3000/x\u3000"];
const ATTACHMENT_DIRS = ["attachments", " files ", "", "  ", ".ubume/attachments", "C:\\x"];
const ROOTS = [
  "/repo", "/repo/", "/repo//", "/Repo", "/repo/./x/../y", "  /repo  ", "", "   ", "relative/dir", "relative/dir/",
  "./x", "..", "../..", "/", "//", "///", "C:/Repo", "C:\\Repo\\", "c:\\repo", "C:\\Repo\\\\nested\\..\\", "C:", "C:\\",
  "c:/", "D:relative", "\\\\server\\share", "\\\\server\\share\\", "\\\\Server\\Share\\x\\", "\\rooted", "a\\b", "/x\\y",
  "/ÉCOLE", "/école", "/İstanbul", "/istanbul", "/STRASSE", "/straße", "/ΣΑΣ", "/σας", "/日本/パス", "/emoji😀/", "/tab\tdir",
  "/repo/extra", "C:/Repo/extra", "\u00a0/nbsp\u00a0",
];

function maybe<T>(chance: number, make: () => T): T | undefined {
  return random() < chance ? make() : undefined;
}

function randomRoots(): string[] {
  return Array.from({ length: int(random, 0, 5) }, () => pick(random, ROOTS));
}

function randomPartial(): Record<string, unknown> {
  const partial: Record<string, unknown> = {};
  const set = (key: string, value: unknown) => {
    if (value !== undefined) partial[key] = value;
  };
  set("provider", maybe(0.3, () => pick(random, PROVIDERS)));
  set("model", maybe(0.5, () => pick(random, MODELS)));
  set("reasoningLevel", maybe(0.4, () => pick(random, REASONING)));
  set("mode", maybe(0.5, () => pick(random, MODES)));
  set("planMode", maybe(0.3, () => random() < 0.5));
  set("antigravityCommandPath", maybe(0.25, () => pick(random, COMMAND_PATHS)));
  set("codexCommandPath", maybe(0.25, () => pick(random, COMMAND_PATHS)));
  if (random() < 0.7) {
    const policy: Record<string, unknown> = {};
    const put = (key: string, value: unknown) => {
      if (value !== undefined) policy[key] = value;
    };
    put("approvalPolicy", maybe(0.4, () => pick(random, APPROVALS)));
    put("sandboxMode", maybe(0.4, () => pick(random, SANDBOXES)));
    put("networkAccess", maybe(0.4, () => pick(random, NETWORK)));
    put("writableRoots", maybe(0.5, randomRoots));
    put("serviceTier", maybe(0.3, () => pick(random, TIERS)));
    put("personality", maybe(0.3, () => pick(random, PERSONALITIES)));
    put("allowExternalFileImport", maybe(0.2, () => random() < 0.5));
    put("attachmentDir", maybe(0.2, () => pick(random, ATTACHMENT_DIRS)));
    partial.policy = policy;
  }
  return partial;
}

/** A complete configuration that skipped normalization: what a caller may build by hand. */
function rawFull(partial: Record<string, unknown>): Record<string, unknown> {
  const policy = (partial.policy ?? {}) as Record<string, unknown>;
  return {
    ...runtime.DEFAULT_RUNTIME_CONFIG,
    ...partial,
    policy: { ...runtime.DEFAULT_RUNTIME_CONFIG.policy, ...policy },
  };
}

function randomFull(): Record<string, unknown> {
  return random() < 0.5 ? runtime.normalizeRuntimeConfig(randomPartial()) : rawFull(randomPartial());
}

const INSTRUCTIONS = [
  null,
  { status: "missing" },
  { status: "loaded", instructions: { path: "/repo/AGENTS.md", content: "# x" } },
  { status: "error", path: "C:\\Workspace\\AGENTS.md", message: "ENOENT: file not found" },
];
const TOKENS = [null, 0, 512, 1234, 1234567, 999.5, 1234.5678, 0.0004, 12345678901, -42];
const WORKSPACES = ["/work/proj", "C:\\Workspace", "/", "relative", "", "/a b/c"];

// Reasoning values that must not reach the Codex command line unquoted (appended after the seeded
// cases so those keep their draws).
const HOSTILE_REASONING = [
  'high"x', "a b", "x\ny", "a=b", "日本", "ok_1-2", " spaced ", "--x", "a.b", '"q"', "x\n", "[a]", "a,b", "é", "-", "_", "\t", "low\u0000",
];

const cases = [];
function buildCase(index: number, forcedPartial?: Record<string, unknown>): void {
  const platform = windows ? "win32" : index % 2 === 0 ? "darwin" : "linux";
  Object.defineProperty(process, "platform", { value: platform, configurable: true });
  const partial = forcedPartial ?? randomPartial();
  const base = randomFull();
  const target = random() < 0.3 ? runtime.mergeRuntimeConfig(base, randomPartial()) : randomFull();
  const rootArg = pick(random, ROOTS);
  const removeArg = random() < 0.5 ? rootArg : pick(random, ROOTS);
  const normalized = runtime.normalizeRuntimeConfig(partial);
  const resolved = runtime.resolveRuntimeConfig(base);
  const added = runtime.addWritableRoot(base, rootArg);
  const workspace = pick(random, WORKSPACES);
  const instructions = pick(random, INSTRUCTIONS);
  const tokens = pick(random, TOKENS);
  const context: Record<string, unknown> = { workspaceRoot: workspace };
  if (tokens !== null || random() < 0.5) context.tokensUsed = tokens;
  if (instructions !== null || random() < 0.5) context.projectInstructions = instructions;
  cases.push({
    platform,
    partial,
    base,
    target,
    rootArg,
    removeArg,
    workspace,
    context,
    normalized,
    merged: runtime.mergeRuntimeConfig(base, partial),
    mergedOntoNormalized: runtime.mergeRuntimeConfig(normalized, partial),
    diff: JSON.stringify(runtime.diffRuntimeConfig(base, target)),
    resolved: JSON.stringify(resolved),
    resolvedNormalized: JSON.stringify(runtime.resolveRuntimeConfig(normalized)),
    added,
    removed: runtime.removeWritableRoot(added, removeArg),
    cleared: runtime.clearWritableRoots(base),
    summary: runtime.buildRuntimeSummary(resolved),
    permissions: runtime.formatPermissionsStatus(base, resolved, workspace),
    status: runtime.formatRuntimeStatus(resolved, context),
    overrides: runtime.buildCodexConfigOverrides(resolved),
    commandPath: runtime.resolveWritableRootCommandPath(rootArg, workspace),
  });
}
for (let index = 0; index < 360; index += 1) buildCase(index);
for (const [offset, level] of HOSTILE_REASONING.entries()) {
  buildCase(360 + offset, { reasoningLevel: level });
}
process.stdout.write(JSON.stringify({ cases }));

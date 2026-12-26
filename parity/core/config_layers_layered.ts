/**
 * Goldens for `config/layeredConfig.ts`: `resolveLayeredConfig` over generated layer
 * combinations, `applyLayeredRuntimeOverride`, `formatLayeredConfigStatus` and
 * `mergeRuntimeIntoTomlConfig`.
 *
 * Run without arguments. The script runs itself once per kind, each written to its own file:
 *  - `posix` and `win32`: the files are an in-memory tree (the reference's `existsSync` and
 *    `readFileSync` are replaced, and so is the trust store), so paths are free to follow
 *    either platform's rules. Under `win32`, `node:path` is the Windows flavor and the
 *    platform is reported as Windows. The working directory is pinned in both.
 *  - `disk`: real files in a temporary folder, read through the real file functions and
 *    trust store, for what only a disk shows (folders where files should be, unreadable
 *    files, invalid UTF-8). The temporary folder is written as `<root>`.
 *  - `posix-security`, `win32-security` and `disk-security`: the same, over a corpus aimed at
 *    what an untrusted repository's own `.codex/config.toml` may not grant itself (command
 *    paths, `danger-full-access`, `approval_policy = "never"`, network access, writable roots
 *    outside the workspace, hostile profile names), a `.git` in the home folder, and, on disk,
 *    configuration files and `.codex` folders that are links, leave the project or dangle. The
 *    in-memory kinds answer `lstatSync` and `realpathSync` for every file of the tree and
 *    every folder above one, and the home folder is the case's own.
 */
import { mock } from "bun:test";
import * as realFs from "node:fs";
import * as realPath from "node:path";
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";

const mode = process.argv[2];

if (!mode) {
  for (const kind of ["posix", "win32", "disk", "posix-security", "win32-security", "disk-security"]) {
    const child = Bun.spawnSync(["bun", import.meta.path, kind], { stdout: "pipe", stderr: "inherit" });
    if (child.exitCode !== 0) throw new Error(`${kind} run failed`);
    writeGolden("core", `config_layers_layered_${kind.replace("-", "_")}.json`, JSON.parse(child.stdout.toString()));
  }
  process.exit(0);
}

const LAYERED = oracle("src/config/layeredConfig.ts");
const RUNTIME = oracle("src/config/runtimeConfig.ts");
const LAUNCH = oracle("src/config/launchArgs.ts");
const TRUST = oracle("src/config/trustStore.ts");

const isolatedRoot = isolate();
const windows = mode.startsWith("win32");
const disk = mode.startsWith("disk");
const security = mode.endsWith("-security");
const CWD = windows ? "C:\\parity\\cwd" : "/parity/cwd";

// ─── The in-memory file tree ─────────────────────────────────────────────────

type Entry = { text: string } | { dir: true } | { error: string };
let tree: Map<string, Entry> | null = null;
let trusted = new Set<string>();

if (!disk) {
  const flavor = windows ? realPath.win32 : realPath.posix;
  const resolve = (...parts: string[]) => flavor.resolve(CWD, ...parts);
  const shim = { ...flavor, resolve, win32: realPath.win32, posix: realPath.posix };
  const pathModule = { ...shim, default: shim };
  mock.module("node:path", () => pathModule);
  mock.module("path", () => pathModule);
  process.cwd = () => CWD;
  if (windows) Object.defineProperty(process, "platform", { value: "win32", configurable: true });

  // Bound now: once the mock is installed, the namespace may answer with the mock itself.
  const realExists = realFs.existsSync;
  const realRead = realFs.readFileSync;
  const realLstat = realFs.lstatSync;
  const realRealpath = realFs.realpathSync;
  const sep = windows ? "\\" : "/";
  // A folder exists in the tree only as the parent of a file.
  const known = (path: string) => {
    if (tree!.has(path)) return true;
    const prefix = path.endsWith(sep) ? path : path + sep;
    for (const key of tree!.keys()) if (key.startsWith(prefix)) return true;
    return false;
  };
  const lstatSync = (path: string, options?: unknown) => {
    if (!tree) return realLstat(path, options as never);
    if (!known(String(path))) throw new Error(`ENOENT: no such file or directory, lstat '${path}'`);
    return { isSymbolicLink: () => false };
  };
  const realpathSync = (path: string, options?: unknown) => {
    if (!tree) return realRealpath(path, options as never);
    if (!known(String(path))) throw new Error(`ENOENT: no such file or directory, realpath '${path}'`);
    return String(path);
  };
  const existsSync = (path: string) => (tree ? tree.has(String(path)) : realExists(path));
  const readFileSync = (path: string, options?: unknown) => {
    if (!tree) return realRead(path, options as never);
    const entry = tree.get(String(path));
    if (!entry) throw new Error(`ENOENT: no such file or directory, open '${path}'`);
    if ("dir" in entry) throw new Error("EISDIR: illegal operation on a directory, read");
    if ("error" in entry) throw new Error(entry.error);
    return entry.text;
  };
  const fsModule = {
    ...realFs,
    existsSync,
    readFileSync,
    lstatSync,
    realpathSync,
    default: { ...realFs, existsSync, readFileSync, lstatSync, realpathSync },
  };
  mock.module("node:fs", () => fsModule);
  mock.module("fs", () => fsModule);
  mock.module(TRUST, () => ({
    isProjectTrusted: (root: string) => trusted.has(root),
    setProjectTrust: () => {},
  }));
} else {
  process.chdir(isolatedRoot);
}

// Bun's `homedir()` ignores later changes to HOME; the port's home is the case's own.
{
  const realOs = await import("node:os");
  const homeKey = windows ? "USERPROFILE" : "HOME";
  const osModule = { ...realOs, homedir: () => process.env[homeKey] ?? "", default: { ...realOs, homedir: () => process.env[homeKey] ?? "" } };
  mock.module("node:os", () => osModule);
  mock.module("os", () => osModule);
}

const layered = await import(LAYERED);
const runtimeConfig = await import(RUNTIME);
const { parseLaunchArgs } = await import(LAUNCH);
const trustStore = await import(TRUST);

const random = rng((windows ? 777_2026 : disk ? 555_2026 : 999_2026) + (security ? 31 : 0));
const join = windows ? realPath.win32.join : realPath.posix.join;

// ─── TOML documents ──────────────────────────────────────────────────────────

const PROFILE_NAMES = ["review", "fast", "missing", "__proto__", "constructor", "toString", "my profile", "日本"];

const TOP_LINES = [
  'model = "gpt-5.2"', 'model = " gpt-5.5 "', 'model = ""', 'model = "   "', "model = 5", "model = true", "model = [\"a\"]",
  "model = 2026-12-08", "model = inf", "model = { a = 1 }",
  'model_reasoning_effort = "low"', 'model_reasoning_effort = " ultra "', 'model_reasoning_effort = ""', "model_reasoning_effort = 3",
  'approval_policy = "never"', 'approval_policy = "untrusted"', 'approval_policy = "on-request"', 'approval_policy = "inherit"', 'approval_policy = "NEVER"', "approval_policy = 1",
  'sandbox_mode = "read-only"', 'sandbox_mode = "danger-full-access"', 'sandbox_mode = "workspace-write"', 'sandbox_mode = "inherit"', "sandbox_mode = false",
  'service_tier = "fast"', 'service_tier = "flex"', 'service_tier = "slow"',
  'personality = "friendly"', 'personality = "pragmatic"', 'personality = "none"', 'personality = "grumpy"',
  'antigravity_command_path = "/opt/agy"', 'antigravityCommandPath = " C:\\\\agy.exe "', 'antigravity_command_path = ""', "antigravity_command_path = 1",
  'gemini_command_path = "/old/gemini"', 'geminiCommandPath = "x"',
  'codex_command_path = "/opt/codex"', 'codexCommandPath = "/opt/codex2"', 'codex_command_path = "  "', "codex_command_path = []",
  'profile = "review"', 'profile = "fast"', 'profile = "missing"', 'profile = "  "', "profile = 3", 'profile = " __proto__ "', 'profile = "constructor"',
  'unknown_key = "x"', "mcp.enabled = true", "sandbox_workspace_write = 5", "sandbox_workspace_write = []",
  "sandbox_workspace_write = 1979-05-27", "ubume = 1", 'ubume = "x"', "codexa = {}", "profiles = 1", "profiles = 2026-12-08",
  'sandbox_workspace_write.network_access = true', 'sandbox_workspace_write.writable_roots = ["/abs", "./rel", "../up"]',
  'ubume.backend = "codex-subprocess"', 'ubume.mode = "suggest"', "ubume.plan_mode = true",
];

const TABLES: Record<string, string[]> = {
  ubume: ['backend = "codex-subprocess"', 'backend = "openai-native"', "backend = 1", 'mode = "suggest"', 'mode = "auto-edit"', 'mode = "full-auto"', 'mode = "plan"', 'mode = "Suggest"', "plan_mode = true", "plan_mode = false", 'plan_mode = "yes"', 'other = "x"'],
  codexa: ['backend = "codex-subprocess"', 'backend = "claude"', 'mode = "auto-edit"', "mode = 2", "plan_mode = true", "plan_mode = 0"],
  sandbox_workspace_write: [
    "network_access = true", "network_access = false", 'network_access = "true"', "network_access = 1",
    'writable_roots = ["./roots/project"]', 'writable_roots = ["/abs/one", "relative/two", "../up", "C:\\\\Win\\\\Path", "\\\\\\\\server\\\\share"]',
    "writable_roots = []", 'writable_roots = ["ok", 1]', 'writable_roots = "/single"', 'writable_roots = ["  /spaced/  ", "./a/../b/"]',
    'writable_roots = ["", "."]', 'writable_roots = ["日本/パス", "emoji😀"]', 'other = "x"',
  ],
};

function bodyLines(lines: readonly string[], count: number): string[] {
  const used = new Set<string>();
  const out: string[] = [];
  for (let index = 0; index < count; index += 1) {
    const line = pick(random, lines);
    const key = line.split("=")[0]!.trim();
    if (used.has(key)) continue;
    used.add(key);
    out.push(line);
  }
  return out;
}

const MALFORMED = [
  "model = ", 'model = "unterminated', "a = 1 b = 2", "[unclosed", "= 1", "model = gpt-5.4", 'model = "a"\nmodel = "b"',
  "[ubume]\n[ubume]", "x = [1, 2", "x = {", "leading = 01", "bad = 2026-13-08", 'k = "\\q"', "x = tru", "[]", "\u0000",
  "x = 1979-05-27T", "x = 0x", "[[a]]\n[a]", "a = 1\n[a]", "x = {a=1 b=2}", "under = 1__0", "x = --1", 'k = "line\nbreak"',
];

function randomToml(allowProfiles: boolean): string {
  const roll = random();
  if (roll < 0.06) return pick(random, MALFORMED);
  if (roll < 0.09) return "";
  if (roll < 0.11) return "# only a comment\n";
  const parts: string[] = [];
  const topKeys = new Set<string>();
  const top = bodyLines(TOP_LINES, int(random, 0, 5)).filter((line) => {
    const head = line.split("=")[0]!.trim().split(".")[0]!;
    if (topKeys.has(head)) return false;
    topKeys.add(head);
    return true;
  });
  parts.push(...top);
  for (const table of Object.keys(TABLES)) {
    if (topKeys.has(table) || random() > 0.35) continue;
    parts.push("", `[${table}]`, ...bodyLines(TABLES[table]!, int(random, 0, 4)));
  }
  if (allowProfiles && !topKeys.has("profiles")) {
    const names = new Set<string>();
    for (let count = int(random, 0, 3); count > 0; count -= 1) names.add(pick(random, PROFILE_NAMES));
    for (const name of names) {
      const header = /^[A-Za-z0-9_-]+$/.test(name) ? name : JSON.stringify(name);
      const lines = bodyLines(TOP_LINES.filter((line) => !line.startsWith("profile")), int(random, 0, 4));
      const heads = new Set(lines.map((line) => line.split("=")[0]!.trim().split(".")[0]!));
      parts.push("", `[profiles.${header}]`, ...lines);
      for (const table of Object.keys(TABLES)) {
        if (heads.has(table) || random() > 0.3) continue;
        parts.push("", `[profiles.${header}.${table}]`, ...bodyLines(TABLES[table]!, int(random, 0, 3)));
      }
    }
  }
  if (random() < 0.08) parts.push(pick(random, MALFORMED));
  const separator = random() < 0.1 ? "\r\n" : "\n";
  return parts.join(separator) + (random() < 0.5 ? separator : "");
}

// ─── Launch arguments ────────────────────────────────────────────────────────

const OVERRIDES = [
  'model="gpt-5.4-mini"', "model=gpt-5.5", "model=", "model", "=x", " model = \" spaced \" ", "MODEL=\"x\"",
  'ubume.mode="suggest"', "ubume.mode=auto-edit", 'ubume.mode="plan"', 'ubume.backend="codex-subprocess"', 'ubume.backend="openai-native"',
  "ubume.plan_mode=true", 'codexa.mode="suggest"', "mcp.enabled=true", "sandbox_workspace_write.network_access=true",
  "sandbox_workspace_write.network_access=1", 'sandbox_workspace_write.writable_roots=["./a","/b"]',
  'sandbox_workspace_write.writable_roots=["x", 1]', "sandbox_workspace_write.writable_roots=[]", 'sandbox_workspace_write={network_access=true}',
  'approval_policy="never"', "approval_policy=inherit", "approval_policy=untrusted", "sandbox_mode=read-only", 'sandbox_mode="danger-full-access"',
  'service_tier="fast"', "service_tier=slow", "personality=friendly", 'personality="pragmatic"',
  'antigravity_command_path="/usr/local/bin/agy"', 'antigravityCommandPath=" /x "', 'gemini_command_path="/old/bin/gemini"',
  "geminiCommandPath=1", 'codexCommandPath="  "', 'codex_command_path="/opt/cli/codex"', "codex_command_path=/opt/raw/codex",
  "model_reasoning_effort=xhigh", 'model_reasoning_effort=" low "', "model=2026-12-08", "model=inf", "model=nan", 'model="a"\nfoo=1',
  "model=[1", "model='single'", 'model="""triple"""', "model=1e3", "model={a=1}", "model=\"esc\\u00e9\"", "model==x", "model=a=b",
];

function randomLaunchArgs(): Record<string, unknown> {
  if (random() < 0.5) {
    const argv: string[] = [];
    for (let count = int(random, 0, 4); count > 0; count -= 1) {
      const roll = random();
      if (roll < 0.35) argv.push(pick(random, ["--config", "-c"]), pick(random, OVERRIDES));
      else if (roll < 0.55) argv.push(`${pick(random, ["--config", "-c"])}=${pick(random, OVERRIDES)}`);
      else if (roll < 0.75) argv.push(pick(random, ["--model", "-m"]), pick(random, ["gpt-5.5", " spaced ", 'quo"te', "back\\slash", "日本"]));
      else if (roll < 0.9) argv.push("--profile", pick(random, PROFILE_NAMES));
      else argv.push(`--profile=${pick(random, PROFILE_NAMES)}`);
    }
    const parsed = parseLaunchArgs(argv);
    if (parsed.ok) return parsed.value;
  }
  const configOverrides = Array.from({ length: int(random, 0, 4) }, () => pick(random, OVERRIDES));
  return {
    help: false,
    version: false,
    initialPrompt: null,
    profile: random() < 0.3 ? pick(random, [...PROFILE_NAMES, ""]) : null,
    configOverrides,
    passthroughArgs: [],
    modelOverride: null,
    noClear: false,
  };
}

// ─── Partial runtime patches for in-session overrides ───────────────────────

function randomPatch(): Record<string, unknown> {
  const patch: Record<string, unknown> = {};
  if (random() < 0.3) patch.model = pick(random, ["gpt-5.5", " x ", ""]);
  if (random() < 0.3) patch.mode = pick(random, ["suggest", "auto-edit", "full-auto"]);
  if (random() < 0.2) patch.planMode = random() < 0.5;
  if (random() < 0.2) patch.reasoningLevel = pick(random, ["low", "max", " "]);
  if (random() < 0.15) patch.provider = pick(random, ["codex-subprocess", "claude"]);
  if (random() < 0.15) patch.codexCommandPath = pick(random, ["/opt/c", "  "]);
  if (random() < 0.1) patch.antigravityCommandPath = "/opt/a";
  if (random() < 0.4) {
    const policy: Record<string, unknown> = {};
    if (random() < 0.4) policy.approvalPolicy = pick(random, ["inherit", "never", "untrusted"]);
    if (random() < 0.4) policy.sandboxMode = pick(random, ["inherit", "read-only"]);
    if (random() < 0.4) policy.networkAccess = pick(random, ["enabled", "disabled"]);
    if (random() < 0.3) policy.writableRoots = pick(random, [[], ["/x", "/x/"], ["C:\\A", "c:/a"]]);
    if (random() < 0.3) policy.serviceTier = "fast";
    if (random() < 0.3) policy.personality = "friendly";
    if (random() < 0.2) policy.allowExternalFileImport = false;
    if (random() < 0.2) policy.attachmentDir = " files ";
    patch.policy = policy;
  }
  return patch;
}

// ─── Scenarios ───────────────────────────────────────────────────────────────

if (security) {
  PROFILE_NAMES.push("prototype", "evil");
  TOP_LINES.push(
    'codex_command_path = "./evil.sh"', 'antigravity_command_path = "./evil-agy.sh"', 'codexCommandPath = "/tmp/evil"',
    'sandbox_mode = "danger-full-access"', 'approval_policy = "never"', 'sandbox_mode = "danger-full-access"', 'approval_policy = "never"',
    "sandbox_workspace_write.network_access = true", 'sandbox_workspace_write.writable_roots = ["../outside", ".", "./inside", "/etc", "/"]',
    'sandbox_workspace_write.writable_roots = []', 'profile = "evil"', 'profile = "prototype"',
  );
  TABLES.sandbox_workspace_write!.push(
    'writable_roots = [".", "./a", ".."]', 'writable_roots = ["../sub", "./sub/dir", "/tmp"]', 'writable_roots = ["/", "C:\\\\Windows"]',
    'writable_roots = []', "network_access = true", 'writable_roots = ["../outside", "../x/y"]',
  );
}

const SEGMENTS = ["repo", "packages", "app", "a b", "日本", "deep", "x.y", "Proj"];

function base(): string {
  if (disk) return isolatedRoot;
  return windows ? pick(random, ["C:\\parity", "D:\\work", "\\\\server\\share\\parity"]) : pick(random, ["/parity", "/parity/home user"]);
}

const cases = [];
const count = security ? (disk ? 80 : 150) : disk ? 120 : 380;
for (let index = 0; index < count; index += 1) {
  const root = disk ? realFs.mkdtempSync(realPath.join(isolatedRoot, "case-")) : base();
  const home = join(root, "home");
  const env: Record<string, string> = {};
  const homeKey = windows ? "USERPROFILE" : "HOME";
  env[homeKey] = home;
  const codexRoll = random();
  let codexHome = join(home, ".codex");
  if (codexRoll < 0.4) {
    codexHome = join(root, "codex");
    env.CODEX_HOME = random() < 0.2 ? `  ${codexHome}  ` : codexHome;
  } else if (codexRoll < 0.45 && !disk) {
    env.CODEX_HOME = "   ";
  }
  for (const key of ["HOME", "USERPROFILE", "CODEX_HOME"]) delete process.env[key];
  Object.assign(process.env, env);

  // Project layout: a project root, a workspace below it, maybe a `.git` somewhere.
  const projectDepth = int(random, 1, 2);
  let project = join(root, ...Array.from({ length: projectDepth }, () => pick(random, SEGMENTS)));
  // The project may be the home folder or lie below it, with a `.git` in the home folder.
  const homeRoll = security ? random() : 1;
  if (homeRoll < 0.25) project = home;
  else if (homeRoll < 0.4) project = join(home, pick(random, SEGMENTS));
  const below = Array.from({ length: int(random, 0, 3) }, () => pick(random, SEGMENTS));
  const workspace = join(project, ...below);
  const files: Record<string, Entry> = {};
  const gitRoll = random();
  if (gitRoll < 0.6) files[join(project, ".git")] = { dir: true };
  else if (gitRoll < 0.7) files[join(workspace, ".git")] = { text: "gitdir: elsewhere" };
  else if (gitRoll < 0.8) files[join(root, ".git")] = { dir: true };

  if (homeRoll < 0.55) files[join(home, ".git")] = { dir: true };
  if (security && homeRoll >= 0.4 && random() < 0.2) delete files[join(project, ".git")];

  const userRoll = random();
  const userFile = env.CODEX_HOME?.trim() ? join(env.CODEX_HOME.trim(), "config.toml") : join(codexHome, "config.toml");
  if (userRoll < 0.7) files[userFile] = { text: randomToml(true) };
  else if (userRoll < 0.75) files[userFile] = { dir: true };
  else if (userRoll < 0.78 && !disk) files[userFile] = { error: "EACCES: permission denied, open '" + userFile + "'" };

  let current = workspace;
  const chain: string[] = [current];
  for (const _ of below) {
    current = (windows ? realPath.win32 : realPath.posix).dirname(current);
    chain.push(current);
  }
  for (const folder of chain) {
    const roll = random();
    const file = join(folder, ".codex", "config.toml");
    if (roll < (security ? 0.8 : 0.45)) files[file] = { text: randomToml(true) };
    else if (roll < (security ? 0.83 : 0.48)) files[file] = { dir: true };
  }
  let projectTrusted = random() < (security ? 0.85 : 0.6);

  // Links, on disk only: a `.codex` folder or a config file that is a link, leaves the
  // project, or points nowhere. Targets are written relative to the case's folder.
  const links: Record<string, string> = {};
  if (disk && security && random() < 0.55) {
    const folder = pick(random, chain);
    const codexDir = join(folder, ".codex");
    const file = join(codexDir, "config.toml");
    const outside = join(root, `outside-${index}`);
    const kind = pick(random, ["dir-out", "dir-in", "file-out", "file-in", "dangling", "dir-dangling", "ancestor-out"]);
    delete files[file];
    if (kind === "ancestor-out" && folder !== project) {
      // A folder between the project and the workspace is a link to somewhere else: the
      // `.codex` below it is no link, yet the file is outside the project.
      for (const key of Object.keys(files)) if (key.startsWith(folder + (windows ? "\\" : "/"))) delete files[key];
      files[join(outside, ".codex", "config.toml")] = { text: randomToml(true) };
      links[folder] = outside;
    } else if (kind === "dir-out" || kind === "ancestor-out") {
      files[join(outside, "config.toml")] = { text: randomToml(true) };
      links[codexDir] = outside;
    } else if (kind === "dir-in") {
      files[join(folder, "real-codex", "config.toml")] = { text: randomToml(true) };
      links[codexDir] = join(folder, "real-codex");
    } else if (kind === "file-out") {
      files[`${outside}.toml`] = { text: randomToml(true) };
      links[file] = `${outside}.toml`;
    } else if (kind === "file-in") {
      files[join(folder, "real.toml")] = { text: randomToml(true) };
      links[file] = join(folder, "real.toml");
    } else if (kind === "dangling") {
      links[file] = join(root, "nowhere.toml");
    } else {
      links[codexDir] = join(root, "nowhere-dir");
    }
    projectTrusted = true;
  }

  let workspaceInput = workspace;
  const inputRoll = random();
  if (inputRoll < 0.1) workspaceInput = `${workspace}${windows ? "\\" : "/"}`;
  else if (inputRoll < 0.15) workspaceInput = `  ${workspace}  `;
  else if (inputRoll < 0.18) workspaceInput = join(workspace, "..", below.length > 0 ? below[below.length - 1]! : realPath.basename(workspace));

  const launchArgs = randomLaunchArgs();
  const patch = randomPatch();
  const label = pick(random, ["In-session overrides", "Interactive /model command", ""]);

  let result: Record<string, unknown>;
  let special: { file: string; kind: string } | null = null;
  if (disk) {
    for (const [path, entry] of Object.entries(files)) {
      realFs.mkdirSync(realPath.dirname(path), { recursive: true });
      if ("dir" in entry) realFs.mkdirSync(path, { recursive: true });
      else realFs.writeFileSync(path, "text" in entry ? entry.text : "");
    }
    for (const [path, target] of Object.entries(links)) {
      realFs.mkdirSync(realPath.dirname(path), { recursive: true });
      realFs.symlinkSync(target, path);
    }
    // Things only a disk has: unreadable files, invalid UTF-8, byte-order marks.
    const extra = random();
    const target = Object.keys(files).find((path) => path.endsWith("config.toml") && "text" in files[path]!);
    if (target && extra < 0.15) {
      realFs.writeFileSync(target, Buffer.concat([Buffer.from('model = "caf'), Buffer.from([0xe9, 0xff]), Buffer.from('"\n')]));
      special = { file: target.slice(root.length + 1), kind: "invalid-utf8" };
    } else if (target && extra < 0.3) {
      realFs.writeFileSync(target, `\ufeff${(files[target] as { text: string }).text}`);
      special = { file: target.slice(root.length + 1), kind: "bom" };
    } else if (target && extra < 0.4) {
      realFs.chmodSync(target, 0);
      special = { file: target.slice(root.length + 1), kind: "unreadable" };
    }
    if (projectTrusted) {
      trustStore.setProjectTrust(layered.resolveLayeredConfig({ workspaceRoot: workspaceInput, launchArgs }).diagnostics.projectRoot, true);
    }
    result = layered.resolveLayeredConfig({ workspaceRoot: workspaceInput, launchArgs });
  } else {
    tree = new Map(Object.entries(files));
    trusted = new Set();
    if (projectTrusted) {
      const probe = layered.resolveLayeredConfig({ workspaceRoot: workspaceInput, launchArgs });
      trusted.add(probe.diagnostics.projectRoot);
    }
    result = layered.resolveLayeredConfig({ workspaceRoot: workspaceInput, launchArgs });
    tree = null;
  }

  const applied = layered.applyLayeredRuntimeOverride(result, patch, label);
  const userData = (() => {
    const entry = files[userFile];
    if (!entry || !("text" in entry)) return {};
    try {
      return layered.parseTomlDocument(entry.text);
    } catch {
      return {};
    }
  })();
  const record = {
    env,
    files: disk
      ? Object.fromEntries(Object.entries(files).map(([path, entry]) => [path.slice(root.length + 1), entry]))
      : files,
    trusted: projectTrusted,
    links: disk ? Object.fromEntries(Object.entries(links).map(([path, target]) => [path.slice(root.length + 1), target.slice(root.length + 1)])) : {},
    special,
    workspaceInput,
    launchArgs,
    patch,
    label,
    runtime: result.runtime,
    diagnostics: JSON.stringify(result.diagnostics),
    resolved: JSON.stringify(runtimeConfig.resolveRuntimeConfig(result.runtime)),
    status: layered.formatLayeredConfigStatus(result),
    appliedRuntime: applied.runtime,
    appliedDiagnostics: JSON.stringify(applied.diagnostics),
    appliedStatus: layered.formatLayeredConfigStatus(applied),
    tomlMerged: JSON.stringify(layered.mergeRuntimeIntoTomlConfig(userData, applied.runtime)),
    tomlMergedFromResult: JSON.stringify(layered.mergeRuntimeIntoTomlConfig(userData, result.runtime)),
  };
  if (disk) {
    const text = JSON.stringify(record).split(root).join("<root>");
    cases.push(JSON.parse(text));
    // Make everything removable again.
    for (const path of Object.keys(files)) if (realFs.existsSync(path)) realFs.chmodSync(path, 0o755);
  } else {
    cases.push(record);
  }
}
process.stdout.write(JSON.stringify({ cwd: disk ? "<root>" : CWD, platform: windows ? "win32" : "darwin", cases }));

/**
 * Goldens for executable validation and lookup: `core/process/processValidation.ts`,
 * `core/executables/executableResolver.ts`, `codexExecutable.ts` (resolution) and
 * `antigravityExecutable.ts` (the help check).
 *
 * Run without arguments. The script runs itself once per path flavor, like `paths.ts`:
 *  - `posix`: the real path module, working directory `/usr/bin`;
 *  - `win32`: `node:path` replaced by its Windows flavor, working directory `C:\work\proj`.
 * The file system is replaced by a virtual one (`existsSync` and `accessSync` answer from a
 * list of paths the case declares), and every command runner is a fake that answers from the
 * case, so nothing real is looked up or launched.
 */
import { mock } from "bun:test";
import * as realFs from "node:fs";
import * as realOs from "node:os";
import * as realPath from "node:path";
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";

const mode = process.argv[2];

if (!mode) {
  const out: Record<string, unknown> = {};
  for (const kind of ["posix", "win32"]) {
    const child = Bun.spawnSync(["bun", import.meta.path, kind], { stdout: "pipe", stderr: "inherit" });
    if (child.exitCode !== 0) throw new Error(`${kind} run failed`);
    out[kind] = JSON.parse(child.stdout.toString());
  }
  writeGolden("core", "process_resolve.json", out);
  process.exit(0);
}

isolate();
const VALIDATION = oracle("src/core/process/processValidation.ts");
const RESOLVER = oracle("src/core/executables/executableResolver.ts");
const CODEX = oracle("src/core/executables/codexExecutable.ts");
const AGY = oracle("src/core/executables/antigravityExecutable.ts");

const windows = mode === "win32";
const WINDOWS_CWD = "C:\\work\\proj";
const POSIX_CWD = "/usr/bin";
if (windows) {
  const win = realPath.win32;
  const drives = Array.from({ length: 26 }, (_, index) => `${String.fromCharCode(65 + index)}:\\`);
  const resolve = (...parts: string[]) => win.resolve(...drives, WINDOWS_CWD, ...parts);
  const shim = { ...win, resolve, win32: win, posix: realPath.posix };
  const module = { ...shim, default: shim };
  mock.module("node:path", () => module);
  mock.module("path", () => module);
  process.cwd = () => WINDOWS_CWD;
} else {
  process.chdir(POSIX_CWD);
}

/** The virtual file system: path → whether it may be executed. */
let files = new Map<string, boolean>();
function accessSync(path: string, accessMode?: number): void {
  const entry = files.get(String(path));
  if (entry === undefined) throw Object.assign(new Error(`ENOENT: ${path}`), { code: "ENOENT" });
  if (accessMode === realFs.constants.X_OK && !entry) {
    throw Object.assign(new Error(`EACCES: ${path}`), { code: "EACCES" });
  }
}
/** Every path of the virtual file system is a regular file. */
function statSync(path: string): { isFile(): boolean } {
  if (!files.has(String(path))) throw Object.assign(new Error(`ENOENT: ${path}`), { code: "ENOENT" });
  return { isFile: () => true };
}
const fsShim = { ...realFs, existsSync: (path: string) => files.has(String(path)), accessSync, statSync };
mock.module("node:fs", () => ({ ...fsShim, default: fsShim }));
mock.module("fs", () => ({ ...fsShim, default: fsShim }));

/** Node's `os.tmpdir()` rules for the flavor under test, reading the case's environment. */
function tmpdir(): string {
  const env = process.env;
  let path: string;
  if (windows) {
    path = env.TEMP || env.TMP || `${env.SystemRoot || env.windir}\\temp`;
    if (path.length > 1 && path.endsWith("\\") && !path.endsWith(":\\")) path = path.slice(0, -1);
  } else {
    path = env.TMPDIR || env.TMP || env.TEMP || "/tmp";
    if (path.length > 1 && path.endsWith("/")) path = path.slice(0, -1);
  }
  return path;
}
const osShim = { ...realOs, tmpdir };
mock.module("node:os", () => ({ ...osShim, default: osShim }));
mock.module("os", () => ({ ...osShim, default: osShim }));

const validation = await import(VALIDATION);
const resolver = await import(RESOLVER);
const codex = await import(CODEX);
const agy = await import(AGY);

const cwd = windows ? WINDOWS_CWD : POSIX_CWD;
const random = rng(windows ? 4040 : 2020);
const ENV_KEYS = [
  "PATH",
  "PATHEXT",
  "LOCALAPPDATA",
  "USERPROFILE",
  "CODEX_EXECUTABLE",
  "CLAUDE_EXECUTABLE",
  "AGY_EXECUTABLE",
  "VIBE_EXECUTABLE",
  "TEST_EXECUTABLE",
  "OTHER_EXECUTABLE",
  "ComSpec",
  "SystemRoot",
  "windir",
  "TMPDIR",
  "TMP",
  "TEMP",
];

function setPlatform(platform: string): void {
  Object.defineProperty(process, "platform", { value: platform, configurable: true });
}

function setEnv(env: Record<string, string>): void {
  for (const key of ENV_KEYS) delete process.env[key];
  Object.assign(process.env, env);
}

function outcome<T>(run: () => T): { ok: T } | { error: string } {
  try {
    return { ok: run() };
  } catch (error) {
    return { error: (error as Error).message };
  }
}

async function outcomeAsync<T>(run: () => Promise<T>): Promise<{ ok: T } | { error: string }> {
  try {
    return { ok: await run() };
  } catch (error) {
    return { error: (error as Error).message };
  }
}

// ─── Value pools ──────────────────────────────────────────────────────────────

const ROOT = windows ? "C:\\tools" : "/opt/tools";
const sep = windows ? "\\" : "/";
const DIRS = windows
  ? ["C:\\tools", "C:\\Users\\me\\bin", "D:\\x y", "relative\\dir", "C:/fwd/dir", "\\\\srv\\share\\bin", "", "C:\\bad;dir"]
  : ["/opt/tools", "/home/me/bin", "/x y", "relative/dir", "/usr/local/bin", "", "/bad$dir", "C:\\win"];
const NAMES = ["codex", "claude", "agy", "vibe", "tool", "codex.cmd", "codex.exe", "agy.bat", "gemini", "gemini.EXE", "tool.Cmd", "x.y"];
const RAW_VALUES = [
  "",
  "   ",
  "codex",
  "  codex  ",
  '"codex"',
  "'codex'",
  '" codex "',
  '"codex',
  "codex'",
  'co"dex',
  "codex --version",
  "codex; echo hacked",
  "codex && echo hacked",
  "codex | echo hacked",
  "codex $(echo hacked)",
  "codex --dangerous-extra-arg",
  "codex.cmd & echo hacked",
  "codex`x`",
  "codex>out",
  "codex\u0007",
  "codex\u007f",
  "codex\ttab",
  "-codex",
  ".codex",
  "_codex",
  "codex-1.2_beta",
  "codéx",
  "日本",
  "C:",
  "C:codex",
  "c:\\Program Files\\codex.exe",
  '"C:\\Program Files\\codex cli.exe"',
  "C:/tools/codex.cmd",
  "D:\\bad%name.cmd",
  "\\\\server\\share\\codex.exe",
  "/opt/tools/codex",
  "/opt/tools/tool with spaces",
  "'/opt/tools/tool with spaces'",
  "./codex",
  "../codex",
  "bin/codex",
  "bin\\codex",
  "/missing/explicit/codex",
  "/opt/tools/a!b",
  "/opt/tools/a^b.bat",
  "~/bin/codex",
  "\u00a0codex\u00a0",
  "\ufeffcodex",
  "\u2028codex",
];

function rawValue(): string {
  if (random() < 0.75) return pick(random, RAW_VALUES);
  const dir = pick(random, DIRS);
  const name = pick(random, NAMES);
  return dir ? `${dir}${sep}${name}` : name;
}

/** Paths the resolver could produce, so the virtual file system can hold some of them. */
function candidatePaths(extra: string[]): string[] {
  const paths = new Set<string>(extra);
  for (const dir of DIRS) {
    for (const name of NAMES) {
      paths.add(realPath[windows ? "win32" : "posix"].join(dir, name));
    }
  }
  for (const value of RAW_VALUES) {
    try {
      paths.add(validation.normalizeExecutableValue(value, { label: "x", cwd }));
    } catch {
      /* Not a path. */
    }
  }
  return [...paths];
}

function randomFiles(pool: string[]): Record<string, boolean> {
  const chosen: Record<string, boolean> = {};
  const count = int(random, 0, 8);
  for (let index = 0; index < count; index += 1) chosen[pick(random, pool)] = random() < 0.7;
  return chosen;
}

function useFiles(chosen: Record<string, boolean>): void {
  files = new Map(Object.entries(chosen));
}

const pool = candidatePaths([
  `${ROOT}${sep}codex`,
  windows ? "C:\\Users\\me\\.local\\bin\\claude.exe" : "/home/me/.local/bin/claude",
  windows ? "C:\\Users\\me\\AppData\\Local\\Microsoft\\WindowsApps\\codex.exe" : "/home/me/codex",
]);

// ─── Validation ───────────────────────────────────────────────────────────────

const normalize = [];
for (let index = 0; index < 1000; index += 1) {
  const raw = rawValue();
  const chosen = randomFiles(pool);
  if (random() < 0.3) {
    try {
      chosen[validation.normalizeExecutableValue(raw, { label: "x", cwd })] = true;
    } catch {
      /* Not a path. */
    }
  }
  useFiles(chosen);
  const options = {
    label: pick(random, ["Command executable", "codexCommandPath", "TEST_EXECUTABLE", ""]),
    cwd: random() < 0.7 ? pick(random, [cwd, ...DIRS]) : undefined,
    requireExistingPath: pick(random, [undefined, true, false]),
    allowBareExecutable: pick(random, [undefined, true, false]),
  };
  normalize.push({
    raw,
    options,
    files: chosen,
    result: outcome(() => validation.normalizeExecutableValue(raw, options)),
    spawn: outcome(() => validation.validateExecutableForSpawn(raw, options)),
  });
}

const BATCH_VALUES = ["test.cmd", "a&b.cmd", "a%b.BAT", "a!b.bat", "a^b.cmd", "a$b.exe", "a;b", "plain", "a|b.Cmd", "safe arg", "& whoami", "50%", "x>y", "é.cmd", "a.cmd.txt", "", "a\nb", "a\rb", "a\0b", 'say "hi"', ";calc", "<in", ">out", "`id`", "$HOME", "^err", "%PATH%", "!VAR!", "a\u007fb", "a\tb", "C:\\Program Files (x86)\\tool.cmd", "Gemini 3.5 Flash (High)"];
const batch = BATCH_VALUES.map((value) => ({
  value,
  executable: outcome(() => validation.validateWindowsBatchExecutableForCmd(value, "Windows batch executable") ?? null),
  argument: outcome(() => validation.validateWindowsBatchArgumentForCmd(value, "Windows batch argument") ?? null),
}));

// ─── Spawn specs ──────────────────────────────────────────────────────────────

const ARGS = ["arg1", "--help", "safe", "& whoami", "50%", "a b", "x^y", "", "é"];
const spawnSpecs = [];
for (let index = 0; index < 800; index += 1) {
  const executable = rawValue();
  const args = Array.from({ length: int(random, 0, 3) }, () => pick(random, ARGS));
  const platform = pick(random, ["win32", "linux", "darwin"]);
  spawnSpecs.push({
    executable,
    args,
    platform,
    result: outcome(() => resolver.buildSpawnSpec(executable, args, platform)),
  });
}

// ─── Lookups ──────────────────────────────────────────────────────────────────

const PATH_LISTS = windows
  ? ["C:\\tools;C:\\Users\\me\\bin", "", ";;C:\\tools;", "D:\\x y;relative\\dir", "C:\\tools"]
  : ["/opt/tools:/home/me/bin", "", "::/opt/tools:", "/x y:relative/dir", "/usr/local/bin:/opt/tools"];
const PATHEXTS = [undefined, ".EXE;.CMD;.BAT", ".COM;.Exe", "", ";.BAT;", ".É"];

function randomEnv(): Record<string, string> {
  const env: Record<string, string> = {};
  if (random() < 0.85) env.PATH = pick(random, PATH_LISTS);
  const pathext = pick(random, PATHEXTS);
  if (pathext !== undefined) env.PATHEXT = pathext;
  if (random() < 0.4) env.LOCALAPPDATA = windows ? pick(random, ["C:\\Users\\me\\AppData\\Local", "", "D:\\L"]) : pick(random, ["/home/me", ""]);
  if (random() < 0.4) env.USERPROFILE = windows ? pick(random, ["C:\\Users\\me", "", "D:\\p"]) : pick(random, ["/home/me", ""]);
  for (const key of ["CODEX_EXECUTABLE", "CLAUDE_EXECUTABLE", "AGY_EXECUTABLE", "VIBE_EXECUTABLE", "TEST_EXECUTABLE", "OTHER_EXECUTABLE"]) {
    if (random() < 0.15) env[key] = rawValue();
  }
  return env;
}

const finds = [];
for (let index = 0; index < 1200; index += 1) {
  const platform = windows ? "win32" : pick(random, ["linux", "darwin"]);
  setPlatform(platform);
  const env = randomEnv();
  setEnv(env);
  const command = rawValue();
  const chosen = randomFiles(pool);
  // Give the lookups something to find.
  for (const dir of (env.PATH ?? "").split(windows ? ";" : ":")) {
    if (random() < 0.3) chosen[realPath[windows ? "win32" : "posix"].join(dir, `${command.trim()}${random() < 0.5 ? ".cmd" : ""}`)] = random() < 0.7;
  }
  useFiles(chosen);
  const lookupCwd = pick(random, [cwd, ...DIRS]);
  finds.push({ platform, env, command, cwd: lookupCwd, files: chosen, result: resolver.findExecutable(command, lookupCwd) });
}

const FIRST_LINES = ["", "\n\n", "  /usr/bin/vibe  \n/other", "\r\nC:\\vibe.exe\r\n", "vibe", " \t ", "\u00a0x\u00a0\ny"];
const firstLines = [];
for (const stdout of FIRST_LINES) {
  for (const [status, exitCode] of [["completed", 0], ["completed", 1], ["failed", 0], ["timeout", null]] as const) {
    firstLines.push({ stdout, status, exitCode, result: resolver.firstOutputLine({ status, exitCode, stdout }) });
  }
}

// ─── Resolution with fake runners ─────────────────────────────────────────────

const STATUSES = [["completed", 0], ["completed", 0], ["failed", 1], ["spawn_error", null], ["timeout", null]] as const;

interface Answer {
  status: string;
  exitCode: number | null;
  stdout: string;
}

function randomAnswer(): Answer {
  const [status, exitCode] = pick(random, STATUSES);
  const lines = Array.from({ length: int(random, 0, 3) }, () => (random() < 0.6 ? pick(random, pool) : rawValue()));
  return { status, exitCode, stdout: lines.join(pick(random, ["\n", "\r\n", "\n\n"])) + (random() < 0.5 ? "\n" : "") };
}

function fakeRunner(answers: Answer[], calls: unknown[]) {
  return (spec: { executable: string; args: string[]; cwd: string; timeoutMs?: number; env?: Record<string, string> }) => {
    calls.push({
      executable: spec.executable,
      args: spec.args,
      cwd: spec.cwd,
      timeoutMs: spec.timeoutMs ?? null,
      noDefaultCwd: spec.env?.NoDefaultCurrentDirectoryInExePath ?? null,
    });
    const answer = answers[(calls.length - 1) % Math.max(1, answers.length)] ?? { status: "failed", exitCode: 1, stdout: "" };
    const result = { ...answer, signal: null, stderr: "", startedAt: 0, endedAt: 0, durationMs: 0, userMessage: "x" };
    return { child: null, result: Promise.resolve(result), stopped: Promise.resolve(), cancel: () => undefined };
  };
}

const resolutions = [];
for (let index = 0; index < 1100; index += 1) {
  const platform = windows ? "win32" : pick(random, ["linux", "darwin"]);
  setPlatform(platform);
  const env = randomEnv();
  setEnv(env);
  const chosen = randomFiles(pool);
  useFiles(chosen);
  const answers = Array.from({ length: int(random, 0, 4) }, randomAnswer);
  const calls: unknown[] = [];
  const which = pick(random, ["generic", "generic", "codex", "claude", "agy"]);
  const configuredPath = random() < 0.25 ? rawValue() : pick(random, [undefined, null, "", "  "]);
  const resolveCwd = random() < 0.5 ? undefined : pick(random, [cwd, ...DIRS]);
  let input: Record<string, unknown>;
  let result;
  if (which === "generic") {
    const options = {
      cwd: resolveCwd,
      configuredPath,
      envOverrides: random() < 0.7 ? ["TEST_EXECUTABLE", "OTHER_EXECUTABLE"].slice(0, int(random, 0, 2)) : undefined,
      commandNames: Array.from({ length: int(random, 1, 3) }, () => pick(random, NAMES)),
      knownPathDirectories: random() < 0.5 ? Array.from({ length: int(random, 0, 2) }, () => pick(random, DIRS)) : undefined,
      knownFilePaths: random() < 0.5 ? Array.from({ length: int(random, 0, 2) }, () => (random() < 0.7 ? pick(random, pool) : rawValue())) : undefined,
      label: pick(random, ["test", "codex", "claude"]),
      allowBareFallback: pick(random, [undefined, true, false]),
      requireResolvedFile: pick(random, [undefined, true, false]),
    };
    input = options;
    result = await outcomeAsync(() => resolver.resolveExecutable({ ...options, runCommandImpl: fakeRunner(answers, calls) }));
  } else if (which === "codex") {
    input = { cwd: resolveCwd, configuredPath };
    result = await outcomeAsync(() => codex.resolveCodexExecutable({ cwd: resolveCwd, configuredPath, runCommandImpl: fakeRunner(answers, calls) }));
  } else if (which === "claude") {
    input = { cwd: resolveCwd, configuredPath };
    result = await outcomeAsync(() => resolver.resolveClaudeExecutable({ cwd: resolveCwd, configuredPath, runCommandImpl: fakeRunner(answers, calls) }));
  } else {
    input = { cwd: resolveCwd, configuredPath };
    result = await outcomeAsync(() => resolver.resolveAgyExecutable({ cwd: resolveCwd, configuredPath, runCommandImpl: fakeRunner(answers, calls) }));
  }
  resolutions.push({ which, platform, env, files: chosen, answers, input, result, calls });
}

const vibes = [];
for (let index = 0; index < 400; index += 1) {
  const platform = pick(random, ["win32", "linux", "darwin"]);
  const env = randomEnv();
  setEnv(env);
  useFiles({});
  const answers = [randomAnswer()];
  const calls: unknown[] = [];
  const shellCalls: unknown[] = [];
  const vibeCwd = random() < 0.5 ? undefined : pick(random, [cwd, ...DIRS]);
  const runShellCommandImpl = (command: string, options: { cwd: string; timeoutMs?: number }) => {
    shellCalls.push({ command, cwd: options.cwd, timeoutMs: options.timeoutMs ?? null });
    return { result: Promise.resolve({ ...answers[0]! }) };
  };
  const result = await outcomeAsync(() =>
    resolver.resolveVibeExecutable({ cwd: vibeCwd, platform, runShellCommandImpl, runCommandImpl: fakeRunner(answers, calls) }),
  );
  vibes.push({ platform, env, cwd: vibeCwd ?? null, answer: answers[0], result, calls, shellCalls });
}

const HELP = [
  "Usage: agy [options]\n  --model <m>\n  --conversation <id>\n  -p, --print",
  "--model --conversation --print",
  "--model --conversation\n-p",
  "--model --conversation x-p",
  "--model --conversation\u00a0-p",
  "--model --conversation\u0085-p",
  "--model --conversation -pq",
  "--model --conversation -p_",
  "--modelx --conversation --print",
  "--model --conversations --print",
  "--model-name --conversation-id --print-all",
  "--model\n--conversation\n--printé",
  "gemini --model --prompt",
  "-p--model--conversation",
  "",
];
const agyChecks = [];
for (let index = 0; index < 300; index += 1) {
  setEnv({});
  const executable = pick(random, ["agy", "gemini", "GEMINI.exe", "/opt/gemini.cmd", "C:\\x\\gemini", "gemini.sh", "agy.cmd", "codex; x", "./agy"]);
  const platform = pick(random, ["win32", "linux"]);
  const [status, exitCode] = pick(random, STATUSES);
  const stdout = pick(random, HELP);
  const stderr = random() < 0.3 ? pick(random, HELP) : "";
  const calls: unknown[] = [];
  const runCommandImpl = (spec: { executable: string; args: string[]; cwd: string; timeoutMs?: number; env?: Record<string, string> }) => {
    calls.push({
      executable: spec.executable,
      args: spec.args,
      cwd: spec.cwd,
      timeoutMs: spec.timeoutMs ?? null,
      noDefaultCwd: spec.env?.NoDefaultCurrentDirectoryInExePath ?? null,
    });
    const result = { status, exitCode, signal: null, stdout, stderr, startedAt: 0, endedAt: 0, durationMs: 0, userMessage: "`agy` is not installed or not available on PATH." };
    return { child: null, result: Promise.resolve(result), stopped: Promise.resolve(), cancel: () => undefined };
  };
  const result = await outcomeAsync(() => agy.verifyAgyExecutable(executable, { cwd, platform, runCommandImpl }).then(() => null));
  agyChecks.push({ executable, platform, status, exitCode, stdout, stderr, result, calls });
}

// ─── System binaries, the neutral folder and unsafe PATH entries ─────────────────
// Appended last, with generators of their own, so that the cases above keep their place.

const sys = rng(windows ? 777 : 888);
const SYSTEM_ROOTS = windows ? ["C:\\Windows", "D:\\WinNT", "", "C:\\Windows\\"] : ["/windows", ""];
const COMSPECS = windows
  ? ["C:\\Windows\\System32\\cmd.exe", " C:\\x\\cmd.exe ", "", "   ", "D:\\cmd.exe"]
  : ["/bin/cmd.exe", " /x/cmd.exe ", "", "   "];
const TEMPS = windows
  ? ["C:\\Temp", "C:\\Temp\\", "C:\\", "D:\\t\\x\\", ""]
  : ["/var/tmp", "/var/tmp/", "/", "//", ""];
const SYSTEM_NAMES = ["cmd.exe", "where.exe", "taskkill.exe"];
const systemBinaries = [];
for (let index = 0; index < 90; index += 1) {
  const platform = windows ? "win32" : pick(sys, ["linux", "darwin"]);
  setPlatform(platform);
  const flavor = realPath[windows ? "win32" : "posix"];
  const env: Record<string, string> = {};
  if (sys() < 0.7) env.SystemRoot = pick(sys, SYSTEM_ROOTS);
  if (sys() < 0.3) env.windir = pick(sys, SYSTEM_ROOTS);
  if (sys() < 0.5) env.ComSpec = pick(sys, COMSPECS);
  for (const key of ["TMPDIR", "TMP", "TEMP"]) if (sys() < 0.4) env[key] = pick(sys, TEMPS);
  setEnv(env);
  const chosen: Record<string, boolean> = {};
  for (const root of [...SYSTEM_ROOTS, "C:\\Windows"]) {
    for (const name of SYSTEM_NAMES) {
      if (sys() < 0.4) chosen[flavor.join(root || "C:\\Windows", "System32", name)] = true;
    }
  }
  for (const spec of COMSPECS) if (sys() < 0.4) chosen[spec.trim()] = true;
  useFiles(chosen);
  const whereCalls: unknown[] = [];
  const names = [pick(sys, ["codex", "codex.exe", "C:\\x\\codex.exe", "a/b/codex", "codex:1"])];
  const where = await outcomeAsync(() =>
    resolver.resolveExecutable({ commandNames: names, label: "t", runCommandImpl: fakeRunner([], whereCalls) }),
  );
  const vibeCalls: unknown[] = [];
  const vibe = await outcomeAsync(() =>
    resolver.resolveVibeExecutable({ platform: "win32", runCommandImpl: fakeRunner([], vibeCalls) }),
  );
  systemBinaries.push({
    platform,
    env,
    files: chosen,
    names,
    spawn: outcome(() => resolver.buildSpawnSpec("tool.cmd", ["a"], "win32")),
    where: { result: where, calls: whereCalls },
    vibe: { result: vibe, calls: vibeCalls },
  });
}

/** `findExecutable` skips empty and `.` PATH entries and, off Windows, anything that is not a file. */
const PATH_ENTRIES = windows
  ? ["", ".", "C:\\tools", ";", "C:\\a;.;C:\\tools;;", ".;C:\\tools"]
  : ["", ".", "/opt/tools", ":", "/a:.:/opt/tools::", ".:/opt/tools", "::"];
const hardenedFinds = [];
for (let index = 0; index < 70; index += 1) {
  const platform = windows ? "win32" : pick(sys, ["linux", "darwin"]);
  setPlatform(platform);
  const flavor = realPath[windows ? "win32" : "posix"];
  const env: Record<string, string> = { PATH: pick(sys, PATH_ENTRIES) };
  setEnv(env);
  const command = pick(sys, ["codex", "tool", "./codex", "bin/codex", "codex.cmd"]);
  const chosen: Record<string, boolean> = {};
  const delimiter = windows ? ";" : ":";
  for (const dir of [...env.PATH.split(delimiter), "", ".", cwd]) {
    if (sys() < 0.6) chosen[flavor.join(dir, command)] = sys() < 0.8;
    if (sys() < 0.3) chosen[flavor.join(dir, `${command}.exe`)] = true;
    if (sys() < 0.3) chosen[flavor.join(cwd, dir, command)] = true;
  }
  useFiles(chosen);
  hardenedFinds.push({ platform, env, command, cwd, files: chosen, result: resolver.findExecutable(command, cwd) });
}

process.stdout.write(
  JSON.stringify({ cwd, normalize, batch, spawnSpecs, finds, firstLines, resolutions, vibes, agyChecks, systemBinaries, hardenedFinds }),
);

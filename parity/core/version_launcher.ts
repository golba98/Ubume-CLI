/**
 * Goldens for `core/providerLauncher/launcher.ts`:
 * - `buildProviderLaunchSpec` over providers with safe, unsafe, quoted, relative and hostile
 *   launch commands;
 * - `commandExistsOnPath` against a folder of executables, plain files, folders and links,
 *   with `PATH` made of absolute, relative and empty entries (the folder is written as
 *   `{root}` in the golden and rebuilt by the Rust test);
 * - `launchCliCommand` and `launchProviderCli` with fake spawners that close, fail or throw,
 *   recording the result and the order of the terminal hand-off events.
 *
 * Google providers are left out: their launch runs the configured executable's `--help`,
 * which the Rust tests replace with a seam. The working directory is pinned to `/usr/bin`
 * while specs are built, so relative commands resolve to the same place in Rust.
 */
import { chmodSync, mkdirSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { EventEmitter } from "node:events";
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";

const root = isolate();
const launcher = await import(oracle("src/core/providerLauncher/launcher.ts"));
const random = rng(4_082_026);

function provider(overrides: Record<string, unknown>): Record<string, unknown> {
  return {
    id: "openai",
    displayName: "OpenAI",
    currentModel: "gpt-5.4",
    backendType: "codex-cli-auth",
    routeMode: "in-ubume",
    enabled: true,
    statusLabel: "Enabled",
    launchCommand: { executable: "codex", args: [] },
    isDefault: true,
    isActiveRoute: true,
    routeUnavailableReason: null,
    ...overrides,
  };
}

const EXECUTABLES = [
  "codex", "claude", "vibe", "codex.cmd", "codex.exe", "my-tool_2.0", "-codex", ".codex", "_codex", "codex & calc", "codex; echo hacked",
  "codex && echo hacked", "codex | echo hacked", "codex $(echo hacked)", "codex --dangerous-extra-arg", "codex.cmd & echo hacked",
  "", " ", "\t", "  codex  ", "\"codex\"", "'codex'", "\"codex", "'codex\"", "\"\"", "\" codex \"", "co\"dex", "co'dex", "codex\n",
  "codex\u0000", "codex\u007f", "codex\u0085", "codex\u00a0", "\u00a0codex", "/usr/local/bin/codex", "/usr/local/bin/my tool",
  "./bin/codex", "../codex", "bin/codex", "C:\\Tools\\codex.exe", "C:/Tools/codex.exe", "C:codex", "c:\\x\\y.cmd",
  "\\\\server\\share\\codex.exe", "~/bin/codex", "~", "codex%PATH%", "codex^", "codex!", "co(dex)", "co`dex`", "co>dex",
  "co<dex", "日本", "codex😀", "ｃｏｄｅｘ", "/a/b/../c/./codex", "/", ".", "..", "a/", "/usr/bin/codex\u2028",
];
const DISPLAY = ["OpenAI", "Claude Code", "", "Local 😀", "Mistral\nVibe"];
const CWDS = ["/work/app", "C:\\Workspace", "relative/dir", "", "/"];
const ARGS = [[], ["--resume"], ["resume", "abc-123"], ["a b", "", "--x=1;2"]];

process.chdir("/usr/bin");
const specs: unknown[] = [];
for (const executable of EXECUTABLES) {
  for (let i = 0; i < 3; i++) {
    const cwd = pick(random, CWDS);
    const args = pick(random, ARGS);
    const displayName = pick(random, DISPLAY);
    const config = provider({ displayName, launchCommand: { executable, args } });
    specs.push({ provider: config, cwd, outcome: launcher.buildProviderLaunchSpec(config, cwd) });
  }
}
for (const [enabled, launchCommand] of [
  [false, null], [false, { executable: "codex", args: [] }], [true, null], [true, { executable: "", args: [] }], [true, { executable: "   ", args: [] }],
  [false, { executable: "bad;exe", args: [] }],
] as const) {
  const config = provider({ id: "local", displayName: "Local", backendType: "local-openai-compatible", enabled, launchCommand });
  specs.push({ provider: config, cwd: "/work", outcome: launcher.buildProviderLaunchSpec(config, "/work") });
}

// A folder of things that are and are not executables.
const tree = join(root, "tree");
for (const dir of ["bin1", "bin2", "bin 3", "empty"]) mkdirSync(join(tree, dir), { recursive: true });
const file = (path: string, mode: number) => {
  writeFileSync(join(tree, path), "#!/bin/sh\nexit 0\n");
  chmodSync(join(tree, path), mode);
};
file("bin1/tool", 0o755);
file("bin1/noexec", 0o644);
file("bin1/userexec", 0o700);
file("bin1/groupexec", 0o610);
file("bin2/tool2", 0o755);
file("bin2/tool.sh", 0o755);
file("bin 3/spaced", 0o755);
file("rootexec", 0o755);
mkdirSync(join(tree, "bin1/dirtool"));
symlinkSync(join(tree, "bin1/tool"), join(tree, "bin2/linked"));
symlinkSync(join(tree, "missing"), join(tree, "bin2/broken"));
process.chdir(tree);

const PATHS = [
  "{root}/bin1", "{root}/bin1:{root}/bin2", "{root}/bin2:{root}/bin1", "", ":", "::{root}/bin2::", "bin1", "./bin2", "{root}/bin 3",
  "{root}/empty", "{root}/missing:{root}/bin1", null,
];
const CANDIDATES = [
  "tool", "tool2", "noexec", "userexec", "groupexec", "dirtool", "linked", "broken", "missing", "spaced", "tool.sh", "tool & x",
  "tool --flag", "\"tool\"", " tool ", "{root}/bin1/tool", "{root}/bin1/noexec", "{root}/bin1/dirtool", "{root}/bin2/linked",
  "{root}/bin2/broken", "{root}/missing", "./rootexec", "rootexec", "bin1/tool", "bin1/noexec", "./bin1/../bin1/tool", "{root}/bin 3/spaced",
  "", "C:\\tool.exe", "日本",
];
const exists: unknown[] = [];
for (const path of PATHS) {
  if (path === null) delete process.env.PATH;
  else process.env.PATH = path.replaceAll("{root}", tree);
  for (const candidate of CANDIDATES) {
    exists.push({ path, candidate, exists: await launcher.commandExistsOnPath(candidate.replaceAll("{root}", tree)) });
  }
}
process.chdir("/usr/bin");

type Spawn = { close: [number | null, string | null] } | { error: { code?: string; message: string } } | { throwSync: { code?: string; message: string } };
const SPAWNS: Spawn[] = [
  { close: [0, null] }, { close: [3, null] }, { close: [255, null] }, { close: [null, "SIGTERM"] }, { close: [null, "SIGKILL"] },
  { error: { code: "ENOENT", message: "not found" } }, { error: { code: "EACCES", message: "denied" } },
  { error: { code: "EPERM", message: "blocked" } }, { error: { code: "EINVAL", message: "spawn EINVAL" } },
  { error: { message: "no code at all" } }, { throwSync: { code: "ENOENT", message: "sync missing" } },
  { throwSync: { message: "sync failure" } }, { throwSync: { code: "E2BIG", message: "argument list too long" } },
];
type Stdin = null | { isRaw: boolean; throws: boolean; missingSetter: boolean };
const STDINS: Stdin[] = [
  null, { isRaw: true, throws: false, missingSetter: false }, { isRaw: false, throws: false, missingSetter: false },
  { isRaw: true, throws: true, missingSetter: false }, { isRaw: true, throws: false, missingSetter: true },
];
const SPECS = [
  { executable: "claude", args: ["--resume", "abc-123"], cwd: "/work/app" },
  { executable: "codex", args: [], cwd: "C:\\Workspace" },
  { executable: "bad;exe", args: [], cwd: "/work" },
  { executable: "relative/tool", args: ["x"], cwd: "/work" },
  { executable: "", args: [], cwd: "/work" },
];

const launches: unknown[] = [];
for (let i = 0; i < 260; i++) {
  const spawn = pick(random, SPAWNS);
  const stdin = pick(random, STDINS);
  const available = random() < 0.85;
  const hooks = int(random, 0, 3);
  const viaProvider = random() < 0.4;
  const spec = pick(random, SPECS);
  const config = provider({ displayName: pick(random, DISPLAY), launchCommand: { executable: spec.executable, args: spec.args } });
  const events: string[] = [];
  const existsAsked: string[] = [];
  const stream = stdin === null ? null : {
    isRaw: stdin.isRaw,
    ...(stdin.missingSetter ? {} : {
      setRawMode(enabled: boolean) {
        events.push(enabled ? "raw-on" : "raw-off");
        if (stdin.throws) throw new Error("not a tty");
      },
    }),
  };
  const spawnImpl = (executable: string, args: string[], options: { cwd?: string; shell?: boolean; stdio?: string }) => {
    events.push(`spawn ${JSON.stringify([executable, args, options.cwd, options.shell, options.stdio])}`);
    if ("throwSync" in spawn) {
      const error = new Error(spawn.throwSync.message) as NodeJS.ErrnoException;
      if (spawn.throwSync.code) error.code = spawn.throwSync.code;
      throw error;
    }
    const child = new EventEmitter();
    queueMicrotask(() => {
      if ("close" in spawn) child.emit("close", spawn.close[0], spawn.close[1]);
      else {
        const error = new Error(spawn.error.message) as NodeJS.ErrnoException;
        if (spawn.error.code) error.code = spawn.error.code;
        child.emit("error", error);
        child.emit("close", null, null);
      }
    });
    return child;
  };
  const options: Record<string, unknown> = {
    stdin: stream,
    spawnImpl,
    commandExists: (executable: string) => (existsAsked.push(executable), available),
  };
  if (hooks & 1) options.beforeLaunch = () => events.push("before");
  if (hooks & 2) options.afterLaunch = () => events.push("after");
  const cwd = pick(random, ["/work/app", "C:\\Workspace"]);
  const result = viaProvider
    ? await launcher.launchProviderCli(config, { ...options, cwd })
    : await launcher.launchCliCommand(config.displayName, spec, options);
  launches.push({ viaProvider, displayName: config.displayName, spec, cwd, spawn, stdin, available, hooks, result, events, existsAsked });
}

writeGolden("core", "version_launcher.json", { specs, exists, launches });

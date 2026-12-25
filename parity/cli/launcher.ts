/**
 * Goldens for the launcher, `bin/ubume.js`: which arguments it consumes, what it prints and
 * exits with on its own, and the arguments, working directory and environment it hands to
 * the application.
 *
 * The launcher is a script, not a module, so it is run for real under Node with
 * `UBUME_BUN_EXECUTABLE` pointing at a fake Bun that records how it was started. Three of its
 * helpers are also lifted out of the source text and called directly.
 *
 * `ubume browser install` downloads a browser, so it is never run: only its usage errors are.
 */
import { chmodSync, mkdirSync, readFileSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";

import { ORACLE, isolate, rng, pick, int, runtimeInfo, writeGolden } from "../lib.ts";

const home = isolate();
const root = realpathSync(home);
const project = join(root, "proj");
mkdirSync(join(project, "sub"), { recursive: true });
mkdirSync(join(project, "with space"));
writeFileSync(join(project, "file.txt"), "x");
symlinkSync(project, join(root, "link"));

const launcher = join(ORACLE, "bin", "ubume.js");
const node = Bun.which("node");
if (!node) throw new Error("node is needed to run the launcher");
const realNode = realpathSync(node);

const fakeBun = join(root, "fake-bun");
writeFileSync(
  fakeBun,
  `#!/usr/bin/env node
const keep = (name) => name.startsWith("UBUME_") || name === "CODEX_WORKSPACE_ROOT";
const env = Object.fromEntries(Object.entries(process.env).filter(([name]) => keep(name)).sort());
require("node:fs").writeFileSync(process.env.FAKE_BUN_OUT, JSON.stringify({ argv: process.argv.slice(2), cwd: process.cwd(), env }));
process.stdout.write("app-out\\n");
process.stderr.write("app-err\\n");
process.exit(Number(process.env.FAKE_BUN_EXIT ?? 0));
`,
);
chmodSync(fakeBun, 0o755);
const dump = join(root, "fake-bun-out.json");

function scrub(text: string): string {
  return text
    .split(root).join("<ROOT>")
    .split(ORACLE).join("<PACKAGE>")
    .split(realNode).join("<NODE>")
    .split(node as string).join("<NODE>")
    .replace(/elapsed_ms=\d+ delta_ms=\d+/g, "elapsed_ms=N delta_ms=N")
    .replace(/pid=\d+/g, "pid=N");
}

// biome-ignore lint/suspicious/noExplicitAny: scrubbing walks an untyped record.
function scrubAll(value: any): any {
  if (typeof value === "string") return scrub(value);
  if (Array.isArray(value)) return value.map(scrubAll);
  if (value && typeof value === "object") {
    return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, scrubAll(item)]));
  }
  return value;
}

/** What the launcher would forward, to refuse the one command that must never run. */
function wouldInstallBrowser(args: string[]): boolean {
  const forward: string[] = [];
  let literal = false;
  for (let index = 0; index < args.length; index += 1) {
    const arg = args[index] as string;
    if (arg === "--") literal = true;
    if (!literal && (arg === "--cwd" || arg.startsWith("--cwd="))) {
      if (arg === "--cwd") index += 1;
    } else forward.push(arg);
  }
  const name = forward[0] === "--json" ? forward[1] : forward[0];
  return name === "browser" && forward.length === 2 && forward[1] === "install";
}

interface Extra {
  env?: Record<string, string>;
  tty?: boolean;
}

function run(args: string[], extra: Extra = {}) {
  if (wouldInstallBrowser(args)) throw new Error(`refusing to run ${JSON.stringify(args)}`);
  rmSync(dump, { force: true });
  const env: Record<string, string> = {
    ...(process.env as Record<string, string>),
    UBUME_BUN_EXECUTABLE: fakeBun,
    FAKE_BUN_OUT: dump,
    TERM: "xterm-256color",
    ...extra.env,
  };
  delete env.UBUME_INITIAL_TERMINAL_TITLE;
  delete env.TERM_PROGRAM;
  delete env.WT_SESSION;
  Object.assign(env, extra.env);
  const command = extra.tty
    ? ["python3", "-c", "import pty, sys, os; status = pty.spawn(sys.argv[1:]); sys.exit(os.waitstatus_to_exitcode(status))", node as string, launcher, ...args]
    : [node as string, launcher, ...args];
  const result = Bun.spawnSync(command, { cwd: project, env, stdin: "ignore", stdout: "pipe", stderr: "pipe" });
  let child = null;
  try {
    child = JSON.parse(readFileSync(dump, "utf8"));
    if (child.env.UBUME_EXEC_TIMING_EPOCH_MS) child.env.UBUME_EXEC_TIMING_EPOCH_MS = "N";
    // The fake Bun's own variables are not part of the contract.
    delete child.env.UBUME_BUN_EXECUTABLE;
  } catch {
    child = null;
  }
  return scrubAll({
    args,
    env: extra.env ?? {},
    tty: extra.tty ?? false,
    code: result.exitCode,
    stdout: result.stdout.toString(),
    stderr: result.stderr.toString(),
    child,
  });
}

const HEADLESS = ["exec", "doctor", "status", "config", "providers", "models", "sessions", "--headless-benchmark"];

const cases: string[][] = [
  [],
  ["hello"],
  ["explain this repo", "--model", "gpt-x"],
  ["--resume", "abc"],
  ["--import-session", "codex:1"],
  ["--json"],
  ["--json", "hello"],
  ...HEADLESS.flatMap((name) => [[name], [name, "x"], ["--json", name], [name, "--json"], ["x", name]]),
  ["exec", "--", "--cwd", "sub"],
  ["exec", "--help"],
  ["exec", "-v"],
  ["--json", "exec", "--help"],
  ["--help"],
  ["-h"],
  ["--version"],
  ["-v"],
  ["x", "--help"],
  ["x", "-v", "--help"],
  ["--", "--help"],
  ["--", "-v"],
  ["x", "--", "-h"],
  ["--json", "--version"],
  ["--json", "-h"],
  ["--help", "exec"],
  ["--version", "--", "x"],
  ["--cwd", "sub"],
  ["--cwd=sub"],
  ["--cwd", "sub", "hello"],
  ["hello", "--cwd", "sub"],
  ["--cwd", "../proj/sub", "exec", "x"],
  ["--cwd", "."],
  ["--cwd", ".."],
  ["--cwd", "with space"],
  ["--cwd=with space", "status"],
  ["--cwd", "../link"],
  ["--cwd", "../link/sub", "exec"],
  ["--cwd", join(project, "sub")],
  ["--cwd"],
  ["--cwd", "--json"],
  ["--cwd", "--json", "exec"],
  ["--cwd="],
  ["--cwd=", "--json", "doctor"],
  ["--cwd", ""],
  ["--cwd", "missing"],
  ["--cwd=missing/deeper"],
  ["--cwd", "file.txt"],
  ["--cwd", "file.txt/child"],
  ["--cwd", "missing", "--json"],
  ["--cwd", "missing", "--json", "doctor"],
  ["exec", "--json", "--cwd", "missing"],
  ["--json", "--cwd", "missing", "sessions", "list"],
  ["--cwd", "missing", "x", "--", "--json"],
  ["--cwd", "file.txt", "--json", "hello", "models", "status"],
  ["--cwd", "sub", "--cwd", "../file.txt"],
  ["--cwd=sub", "--cwd=."],
  ["--cwd=sub", "--cwd", "sub"],
  ["--", "--cwd", "missing"],
  ["x", "--", "--cwd=missing"],
  ["--cwd", "sub", "--", "--cwd", "missing"],
  ["--cwdx", "sub"],
  ["--cwd", "sub", "--help"],
  ["--cwd", "missing", "--help"],
  ["--cwd", "sub", "--version"],
  ["browser"],
  ["browser", "install", "x"],
  ["browser", "uninstall"],
  ["browser", "--help"],
  ["--json", "browser"],
  ["--json", "browser", "install"],
  ["x", "browser", "install"],
  ["exec", "--timing", "x"],
  ["doctor", "--benchmark-diagnostics"],
  ["hello", "--timing"],
];

const runs = cases.map((args) => run(args));
runs.push(run(["status"], { env: { UBUME_EXEC_TIMING: "1" } }));
runs.push(run(["status"], { env: { UBUME_EXEC_TIMING: "1", UBUME_EXEC_TIMING_EPOCH_MS: "12345" } }));
runs.push(run(["hello"], { env: { UBUME_EXEC_TIMING: "1" } }));
runs.push(run(["exec", "x"], { env: { FAKE_BUN_EXIT: "3" } }));
runs.push(run(["hello"], { env: { FAKE_BUN_EXIT: "130" } }));
runs.push(run(["hello"], { env: { UBUME_INITIAL_TERMINAL_TITLE: "My Title" } }));
runs.push(run(["exec", "x"], { env: { UBUME_DEBUG_LAUNCH: "1" } }));
runs.push(run(["hello", "--cwd", "sub"], { env: { UBUME_DEBUG_LAUNCH: "1", TERM_PROGRAM: "kitty" } }));
// With a terminal on both ends the launcher owns the intended title.
runs.push(run([], { tty: true }));
runs.push(run(["hello"], { tty: true, env: { UBUME_INITIAL_TERMINAL_TITLE: "  My\tTitle\u001b[0m " } }));
runs.push(run([], { tty: true, env: { UBUME_INITIAL_TERMINAL_TITLE: "C:\\Users\\me" } }));
runs.push(run(["exec", "x"], { tty: true, env: { UBUME_INITIAL_TERMINAL_TITLE: "Kept only for the app" } }));
runs.push(run(["--version"], { tty: true }));
runs.push(run(["--cwd", "missing"], { tty: true }));

// ── Helpers lifted from the source text ─────────────────────────────────────────────────────

const source = readFileSync(launcher, "utf8");
function lift(name: string): string {
  const start = source.indexOf(`function ${name}(`);
  const end = source.indexOf("\n}\n", start);
  if (start < 0 || end < 0) throw new Error(`cannot find ${name} in the launcher`);
  return source.slice(start, end + 2);
}
// The launcher never empties its buffer, so each chunk makes it pass on everything received
// so far once more. The port passes each piece on once; this is the same function with the
// buffer emptied whenever it is passed on, which is what the port is compared with.
const clearingFilterSource = lift("createMouseFilter")
  .replace("function createMouseFilter(", "function createClearingMouseFilter(")
  .replaceAll("return buffer;", '{ const passed = buffer; buffer = ""; return passed; }');
if (!clearingFilterSource.includes("const passed = buffer")) throw new Error("the mouse filter changed shape");
const helpers = new Function(
  `${lift("sanitizeTerminalTitle")}\n${lift("normalizeTerminalTitle")}\n${lift("hasFlag")}\n${lift("createMouseFilter")}\n${clearingFilterSource}\nreturn { normalizeTerminalTitle, hasFlag, createMouseFilter, createClearingMouseFilter };`,
)() as {
  createClearingMouseFilter(): (data: string) => string | null;
  normalizeTerminalTitle(title: unknown): string;
  hasFlag(args: string[], long: string, short: string): boolean;
  createMouseFilter(): (data: string) => string | null;
};

const random = rng(20261208);
const TITLE_PIECES = ["Ubume", " ", "\t", "\n", "\u0000", "\u001b", "\u001b[0m", "\u007f", "C:", "c:/", "D:\\", "\\\\", "\\", "/", "srv", "日本", "😀", "  ", "é", ":", "x"];
const titles = new Set<string>(["", " ", "Ubume", "C:\\Users\\me", "c:/x", "\\\\server\\share", "\\single", "C:", "C:x", "1:\\x", " C:\\x", "\u001bC:\\x", "\tD:/y\n", "~/proj"]);
while (titles.size < 600) {
  let title = "";
  const count = int(random, 0, 6);
  for (let index = 0; index < count; index += 1) title += pick(random, TITLE_PIECES);
  titles.add(title);
}

const FLAG_PIECES = ["--help", "-h", "--", "x", "--version", "-v", "", "--helpx", "-hh", "exec"];
const flags = [];
for (let index = 0; index < 400; index += 1) {
  const args = Array.from({ length: int(random, 0, 5) }, () => pick(random, FLAG_PIECES));
  flags.push({ args, help: helpers.hasFlag(args, "--help", "-h"), version: helpers.hasFlag(args, "--version", "-v") });
}

// Each sequence ends with a plain chunk, so the last answer holds everything let through.
const MOUSE_PIECES = ["a", "bc", "\u001b[<0;10;20M", "\u001b[<64;1;1m", "\u001b[<", "\u001b[<0", "\u001b[<0;", "\u001b[<0;1", "\u001b[<0;1;", "\u001b[<0;1;2", "M", "m", ";", "5", "\u001b", "\u001b[", "\u001b[A", "\u001b[<x", "\n", "日本", "<"];
const mouse = [];
for (let index = 0; index < 600; index += 1) {
  const chunks = Array.from({ length: int(random, 1, 6) }, () => {
    let chunk = "";
    const count = int(random, 1, 3);
    for (let piece = 0; piece < count; piece += 1) chunk += pick(random, MOUSE_PIECES);
    return chunk;
  });
  chunks.push("end");
  const filter = helpers.createMouseFilter();
  const clearing = helpers.createClearingMouseFilter();
  mouse.push({
    chunks,
    outputs: chunks.map((chunk) => filter(chunk)),
    cleared: chunks.map((chunk) => clearing(chunk)),
  });
}

// Appended after the seeded titles, which keep their place: escape characters are dropped, C1
// controls become spaces, and bidirectional marks are removed.
const hardenedTitles = [
  "\u001b[31mred\u001b[0m",
  "a\u0080b\u009fc\u0085d",
  "a\u202eevil\u202c b",
  "\u061cx\u200ey\u200fz\u2066i\u2069",
  "\u202a\u202b\u202c\u202d\u202e",
  "\u200e",
  "\u200e C:\\x",
  "C:\\\u200ex",
  "\u0085C:/x",
  "\u009b31m title",
  "tab\there\u007fdel",
  "  \u2067rtl\u2069  ",
  "e\u0301\u200d😀",
  "\u00a0nbsp\u00a0",
  "\u001b",
  "\u001b\u0001",
].filter((title) => !titles.has(title));

writeGolden("cli", "launcher.json", {
  runtime: { ...runtimeInfo(), node: Bun.spawnSync([node, "--version"]).stdout.toString().trim() },
  runs,
  titles: [...titles, ...hardenedTitles].map((title) => ({ title, normalized: helpers.normalizeTerminalTitle(title) })),
  flags,
  mouse,
});
rmSync(root, { recursive: true, force: true });

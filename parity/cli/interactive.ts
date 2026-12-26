/**
 * Goldens for the interactive entry point (`src/index.tsx`, `startApp`), up to the moment it
 * hands the application to the renderer: the terminal check, the launch arguments, the debug
 * line, the window title and the keyboard protocol choice.
 *
 * `startApp` takes its streams, environment, platform and renderer as arguments, so the real
 * function runs here against stand-ins: nothing is drawn and no terminal is touched. The
 * renderer stand-in records what it was given and never exits.
 */
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { isolate, oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const root = isolate();
const home = join(root, "home");
const { startApp } = await import(oracle("src/index.tsx"));

const scrub = (text: string) => text.split(root).join("<root>");

const TERMS = [undefined, "", "dumb", " DUMB ", "Dumb", "xterm-256color", "xterm-kitty", "XTERM-KITTY", "xterm-kitty ", "vt100", "VT220", "vtx", "screen", "tmux-256color", "cygwin", "linux", "ansi", "weird"];
const EXTRAS: Record<string, string>[] = [
  {}, {}, {}, { WT_SESSION: "abc" }, { ANSICON: "1" }, { ConEmuANSI: "ON" }, { ConEmuANSI: "on" }, { ConEmuANSI: "OFF" },
  { TERM_PROGRAM: "vscode" }, { TERM_PROGRAM: "Hyper" }, { TERM_PROGRAM: "JetBrains-JediTerm" }, { TERM_PROGRAM: "iTerm.app" },
  { UBUME_FORCE_VT: "1" }, { UBUME_FORCE_VT: "0" }, { UBUME_REQUIRE_VT: "1" }, { UBUME_REQUIRE_VT: "true" },
  { UBUME_FORCE_VT: "1", UBUME_REQUIRE_VT: "1" }, { WT_SESSION: "", ANSICON: "" },
];
const ARGVS: string[][] = [
  [], [], [], ["--no-clear"], ["--model", "gpt-5"], ["--model"], ["-m", "x"], ["--resume"], ["--resume", "abc"], ["--resume", ""],
  ["--import", "/tmp/x"], ["--import"], ["--prompt", "hello there"], ["--prompt"], ["--bogus"], ["--config", "a=b"], ["--config"],
  ["--profile", "p"], ["--profile"], ["positional"], ["--", "x"], ["--model=gpt-5"], ["--resume", "a", "--resume", "b"],
  ["--no-clear", "--no-clear"], ["-c", "model=\"x\""], ["--cwd", "/tmp"], ["--help"], ["--version"], [""], ["--model", "--no-clear"],
];
const SETTINGS: (string | null)[] = [
  null, null, JSON.stringify({ ui: { terminalTitleMode: "dir" } }), JSON.stringify({ ui: { terminalTitleMode: "name" } }),
  JSON.stringify({ ui: { terminalTitleMode: "simple" } }), JSON.stringify({ ui: { terminal_title_mode: "dir" } }),
  JSON.stringify({ ui: { terminal_title_mode: "name" } }), JSON.stringify({ ui: { terminalTitleMode: "bogus" } }), "{ not json", "[]",
];
const WORKSPACES = ["project", "project/My Repo", "project/日本語 フォルダ", "project/with\ttab", "project/a/b/c", "home", "home/code/ubume", "project/trailing ", "project/😀 emoji"];
const PLATFORMS = ["darwin", "linux", "win32"];

for (const workspace of WORKSPACES) mkdirSync(join(root, workspace), { recursive: true });

interface Case {
  stdinIsTTY: boolean; stdoutIsTTY: boolean; stderrIsTTY: boolean; platform: string;
  env: Record<string, string>; argv: string[]; settings: string | null; workspace: string;
}

const random = rng(20261209);
const cases: Case[] = [];
// Every terminal identity on every platform, on a full terminal, with a debug line.
for (const platform of PLATFORMS) {
  for (const term of TERMS) {
    for (const extra of EXTRAS) {
      const env: Record<string, string> = { ...extra, UBUME_DEBUG_LAUNCH: "1" };
      if (term !== undefined) env.TERM = term;
      cases.push({ stdinIsTTY: true, stdoutIsTTY: true, stderrIsTTY: true, platform, env, argv: [], settings: null, workspace: "project" });
    }
  }
}
// Every combination of streams.
for (const bits of [0, 1, 2, 3, 4, 5, 6, 7]) {
  for (const term of ["xterm-256color", "dumb", undefined]) {
    const env: Record<string, string> = term === undefined ? {} : { TERM: term };
    cases.push({ stdinIsTTY: (bits & 1) !== 0, stdoutIsTTY: (bits & 2) !== 0, stderrIsTTY: (bits & 4) !== 0, platform: "darwin", env, argv: ["--bogus"], settings: null, workspace: "project" });
  }
}
// Every argument vector, title mode and workspace.
for (const argv of ARGVS) {
  for (const settings of SETTINGS) {
    cases.push({ stdinIsTTY: true, stdoutIsTTY: true, stderrIsTTY: true, platform: "darwin", env: { TERM: "xterm-kitty" }, argv, settings, workspace: pick(random, WORKSPACES) });
  }
}
for (const workspace of WORKSPACES) {
  for (const settings of SETTINGS) {
    cases.push({ stdinIsTTY: true, stdoutIsTTY: true, stderrIsTTY: true, platform: pick(random, ["darwin", "linux"]), env: { TERM: "xterm-256color" }, argv: [], settings, workspace });
  }
}
// Random mixtures.
for (let index = 0; index < 600; index++) {
  const env: Record<string, string> = { ...pick(random, EXTRAS) };
  const term = pick(random, TERMS);
  if (term !== undefined) env.TERM = term;
  if (random() < 0.4) env.UBUME_DEBUG_LAUNCH = pick(random, ["1", "0", "true"]);
  cases.push({
    stdinIsTTY: random() < 0.9, stdoutIsTTY: random() < 0.9, stderrIsTTY: random() < 0.8, platform: pick(random, PLATFORMS),
    env, argv: pick(random, ARGVS), settings: pick(random, SETTINGS), workspace: pick(random, WORKSPACES),
  });
}

const settingsPath = join(home, ".ubume-settings.json");
const out = [];
for (const item of cases) {
  rmSync(settingsPath, { force: true });
  if (item.settings !== null) writeFileSync(settingsPath, item.settings);
  process.env.CODEX_WORKSPACE_ROOT = join(root, item.workspace);

  let stdoutText = "";
  let stderrText = "";
  const exitHandlers: (() => void)[] = [];
  const renders: unknown[] = [];
  const stdout = {
    isTTY: item.stdoutIsTTY, columns: 100, rows: 30,
    write: (chunk: string) => { stdoutText += chunk; return true; },
    on: () => {}, off: () => {},
  };
  let result: unknown;
  let thrown: string | null = null;
  try {
    result = startApp({
      stdin: { isTTY: item.stdinIsTTY },
      stdout,
      stderr: { isTTY: item.stderrIsTTY, write: (chunk: string) => { stderrText += chunk; return true; } },
      env: item.env,
      platform: item.platform,
      argv: item.argv,
      renderApp: (node: { props: { launchArgs: unknown; providerOverride: unknown } }, options: Record<string, unknown>) => {
        renders.push({
          launchArgs: node.props.launchArgs,
          exitOnCtrlC: options.exitOnCtrlC,
          kittyKeyboard: options.kittyKeyboard ?? null,
          ownStdin: "stdin" in options,
        });
        return { clear() {}, cleanup() {}, waitUntilExit: () => new Promise(() => {}) };
      },
      resolveInkInstanceForStdout: () => null,
      registerExitHandler: (handler: () => void) => { exitHandlers.push(handler); return () => {}; },
    });
  } catch (error) {
    thrown = String(error);
  }
  const beforeCleanup = stdoutText;
  // Tear the started app down, so the next case starts fresh.
  for (const handler of exitHandlers) handler();
  out.push({
    ...item,
    workspace: `<root>/${item.workspace}`,
    result, thrown,
    stderr: scrub(stderrText),
    stdout: scrub(beforeCleanup),
    cleanup: scrub(stdoutText.slice(beforeCleanup.length)),
    renders,
  });
}
delete process.env.CODEX_WORKSPACE_ROOT;

writeGolden("cli", "interactive.json", { runtime: runtimeInfo(), cases: out });
console.log(`${out.length} cases; started ${out.filter((item) => (item.result as { started?: boolean })?.started).length}`);

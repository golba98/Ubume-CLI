/**
 * Renders the reference App in-process and records the screen of each saved-session overlay
 * (the resume picker, both transcript viewers and the workspace prompt) at three sizes: what
 * `golden/cli/overlays_sessions_screens_{a,b}.json` hold. Rust draws the same screens in
 * `tests/overlays_sessions_screens.rs` and compares them cell by cell.
 *
 * The files are invented: three saved chats (two in the project, one in a folder that does not
 * exist), a Claude Code session in the project and one elsewhere, and a Codex session. File
 * times are fixed, and the clock the components read (`new Date()`, `Date.now()`) is moved to
 * 1765000000000 as the Rust test's clock is.
 */
import { EventEmitter } from "node:events";
import { mkdirSync, utimesSync, writeFileSync } from "node:fs";
import { PassThrough } from "node:stream";
import { join } from "node:path";
import { isolate, oracle, writeGolden } from "../lib.ts";

const RealDate = Date;
const offset = 1765000000000 - RealDate.now();
class FixedDate extends RealDate {
  constructor(...args: unknown[]) {
    if (args.length === 0) super(RealDate.now() + offset);
    else super(...(args as [string]));
  }
  static now() {
    return RealDate.now() + offset;
  }
}
globalThis.Date = FixedDate as unknown as DateConstructor;

const root = isolate();
process.chdir(join(root, "project"));
process.env.UBUME_CHANNEL = "local-dev";
// A workspace that does not exist, so that no machine's folder name is on any screen.
process.env.CODEX_WORKSPACE_ROOT = "/ubume-work/project";
process.env.FORCE_COLOR = "3";
writeFileSync(
  join(root, "home", ".ubume-settings.json"),
  '{"ui":{"theme":"custom","customTheme":{"accent":"#112233"}}}',
);

const GONE = "/ubume-gone/project";
const SEED_TIME = RealDate.parse("2025-11-24T12:00:00.000Z");
const FILE_TIME = new RealDate("2025-11-20T12:00:00.000Z");

const { ConversationStore } = await import(oracle("src/core/workspace/conversationStore.ts"));
const { resolveWorkspaceRoot } = await import(oracle("src/core/workspace/workspaceRoot.ts"));

function seed(workspace: string, suffix: string, title: string, messages: [string, string][]) {
  const store = new ConversationStore(workspace, {
    ownership: false,
    idFactory: () => suffix,
    now: () => new RealDate(SEED_TIME),
  });
  const record = store.createConversation({
    providerId: "openai",
    modelId: "gpt-5.4",
    backendKind: "codex-cli-auth",
  });
  record.metadata.title = title;
  record.messages = messages.map(([role, content]) => ({ role, content }));
  store.save(record);
}

const workspace = resolveWorkspaceRoot();
seed(workspace, "a", "Fix the failing parser test", [
  ["user", "The parser test fails on empty input."],
  ["assistant", "The parser read past the end of the buffer. It now stops at the end."],
]);
seed(workspace, "b", "Explain the render pipeline", [
  ["user", "How does a frame get to the terminal?"],
  ["assistant", "Rows are measured, wrapped and written as one frame."],
]);
seed(GONE, "c", "Move the config loader", [
  ["user", "Split the config loader in two."],
  ["assistant", "Done: the loader and the merge now live in separate files."],
  ["user", "Thanks, also rename the helper."],
]);

function claude(cwd: string, id: string, lines: unknown[]) {
  const dir = join(root, "claude", "projects", cwd.replace(/[^A-Za-z0-9]/g, "-"));
  mkdirSync(dir, { recursive: true });
  const file = join(dir, `${id}.jsonl`);
  writeFileSync(file, `${lines.map((line) => JSON.stringify(line)).join("\n")}\n`);
  utimesSync(file, FILE_TIME, FILE_TIME);
}
const assistant = (content: unknown[]) => ({
  type: "assistant",
  message: { role: "assistant", model: "claude-opus-5-5", content },
});
claude(workspace, "claude-1", [
  { type: "user", cwd: workspace, sessionId: "claude-1", message: { role: "user", content: "Rename the helper to buildRow" } },
  assistant([{ type: "text", text: "Renamed it everywhere." }]),
]);
claude("/work/app", "claude-2", [
  { type: "user", cwd: "/work/app", sessionId: "claude-2", message: { role: "user", content: "Fix the failing build" } },
  assistant([
    { type: "text", text: "Let me look at the build log first." },
    { type: "tool_use", id: "t1", name: "Bash", input: { command: "bun run build" } },
  ]),
  { type: "user", message: { role: "user", content: [{ type: "tool_result", tool_use_id: "t1", content: "error: missing semicolon on line 4" }] } },
  assistant([{ type: "text", text: "Added the semicolon. The build passes now." }]),
]);

mkdirSync(join(root, "codex", "sessions", "2025", "11", "20"), { recursive: true });
const rollout = join(root, "codex", "sessions", "2025", "11", "20", "rollout-codex-1.jsonl");
const item = (role: string, text: string) => ({
  type: "response_item",
  payload: {
    type: "message",
    role,
    content: [{ type: role === "assistant" ? "output_text" : "input_text", text }],
  },
});
writeFileSync(
  rollout,
  [
    { type: "session_meta", payload: { id: "codex-1", cwd: workspace, source: "cli" } },
    item("user", "Add a settings page"),
    item("assistant", "I added the settings page and its route."),
  ]
    .map((line) => JSON.stringify(line))
    .join("\n") + "\n",
);
utimesSync(rollout, FILE_TIME, FILE_TIME);

const React = (await import(oracle("node_modules/react/index.js"))).default;
const { render } = await import(oracle("node_modules/ink/build/index.js"));
const { App } = await import(oracle("src/app/App.tsx"));
const { parseLaunchArgs } = await import(oracle("src/config/launchArgs.ts"));

const sleep = (ms: number) => new Promise((done) => setTimeout(done, ms));
const ENTER = "\r";
const DOWN = "\x1b[B";
const UP = "\x1b[A";
const RIGHT = "\x1b[C";
const typed = (text: string) => [...text];

/** The scenarios: a command that opens a screen, then keys. */
export const SCENARIOS: { name: string; keys: string[] }[] = [
  { name: "picker", keys: [] },
  { name: "picker-down", keys: [DOWN, DOWN] },
  { name: "picker-all-projects", keys: ["a"] },
  { name: "picker-right", keys: [RIGHT] },
  { name: "picker-tab-3", keys: ["3"] },
  { name: "picker-search", keys: ["/", ...typed("pars")] },
  { name: "picker-search-kept", keys: ["/", ...typed("pars"), ENTER] },
  { name: "picker-search-empty", keys: ["/", ...typed("zzzz")] },
  { name: "picker-end", keys: ["a", "\x1b[F", UP] },
  { name: "external-viewer", keys: ["a", "/", ...typed("failing build"), ENTER, ENTER] },
  { name: "external-viewer-tools", keys: ["a", "/", ...typed("failing build"), ENTER, ENTER, "e"] },
  { name: "external-viewer-down", keys: ["a", "/", ...typed("failing build"), ENTER, ENTER, DOWN, ENTER] },
  { name: "external-viewer-search", keys: ["a", "/", ...typed("failing build"), ENTER, ENTER, "/", ...typed("semi")] },
  { name: "codex-viewer", keys: ["/", ...typed("settings"), ENTER, ENTER] },
  { name: "saved-viewer", keys: ["a", "/", ...typed("config loader"), ENTER, ENTER] },
  { name: "saved-viewer-down", keys: ["a", "/", ...typed("config loader"), ENTER, ENTER, DOWN, DOWN] },
  { name: "workspace-prompt", keys: ["a", "/", ...typed("config loader"), ENTER, ENTER, "c"] },
  { name: "workspace-typed", keys: ["a", "/", ...typed("config loader"), ENTER, ENTER, "c", ...typed("/some/where")] },
  { name: "workspace-missing", keys: ["a", "/", ...typed("config loader"), ENTER, ENTER, "c", ...typed("/ubume-nowhere/x"), ENTER] },
  { name: "workspace-confirm", keys: ["a", "/", ...typed("config loader"), ENTER, ENTER, "c", "/", ENTER] },
  { name: "workspace-confirm-wrong", keys: ["a", "/", ...typed("config loader"), ENTER, ENTER, "c", "/", ENTER, ...typed("nope"), ENTER] },
];
const SIZES: [number, number][] = [
  [100, 30],
  [80, 24],
  [60, 20],
];

async function frame(keys: string[], columns: number, rows: number) {
  const stdin = new PassThrough() as PassThrough & Record<string, unknown>;
  stdin.isTTY = true;
  stdin.setRawMode = () => {};
  stdin.ref = () => {};
  stdin.unref = () => {};
  const stdout = new EventEmitter() as EventEmitter & Record<string, unknown>;
  stdout.columns = columns;
  stdout.rows = rows;
  stdout.isTTY = true;
  const writes: string[] = [];
  stdout.write = (chunk: string) => {
    writes.push(String(chunk));
    return true;
  };
  const launchArgs = parseLaunchArgs([]).value;
  const instance = render(React.createElement(App, { launchArgs }), {
    stdin,
    stdout,
    stderr: stdout,
    debug: false,
    patchConsole: false,
    exitOnCtrlC: false,
  });
  await sleep(600);
  stdin.write("/resume");
  await sleep(300);
  stdin.write(ENTER);
  await sleep(900);
  for (const key of keys) {
    stdin.write(key);
    await sleep(300);
  }
  await sleep(500);
  const last = writes.join("");
  instance.unmount();
  await sleep(100);
  return last;
}

const frames: { name: string; keys: string[]; columns: number; rows: number; ansi: string }[] = [];
for (const scenario of SCENARIOS) {
  for (const [columns, rows] of SIZES) {
    const ansi = await frame(scenario.keys, columns, rows);
    frames.push({ name: scenario.name, keys: scenario.keys, columns, rows, ansi });
  }
}
// Two files keep each under the size limit.
const half = Math.ceil(frames.length / 2);
writeGolden("cli", "overlays_sessions_screens_a.json", { frames: frames.slice(0, half) });
writeGolden("cli", "overlays_sessions_screens_b.json", { frames: frames.slice(half) });
process.exit(0);

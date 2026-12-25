/**
 * Goldens for `core/providers/codexSubprocess.ts`: the reference provider runs against fake
 * `codex` scripts, and every report it makes is recorded in order, with what the fake was
 * asked (argv, standard input, folder, one inherited variable).
 *
 * The fake logs its whole environment; the golden keeps only how it differs from the
 * environment the backend was given (variables added or changed, and removed).
 *
 * Each scenario's script source is stored in the golden so the Rust replay starts the very
 * same fake. The script is assembled the way the test kit's `FakeExecutable` assembles it:
 * `scenario`, `logPath` and `log` are defined first, then the source.
 *
 * Paths that depend on the temporary folder are replaced with `<root>`, and tool activity
 * times with 0. A prompt's reported length is counted as if the folder were written `<root>`
 * too: the n-th prompt report goes with the n-th prompt the fake received.
 *
 * A second golden, `codex_run_streams.json`, holds seeded generated streams: event lines of
 * every kind (and unknown kinds), malformed lines, CRLF endings, huge lines and standard
 * error, with standard output cut at arbitrary byte positions. Standard error is written in
 * whole lines, and the fake pauses whenever it changes streams, so the order in which the two
 * pipes are read does not depend on scheduling. The generator leaves out the shapes that make
 * the reference parser throw (an item event without an item, a to-do list or file change
 * without its list); the script stops if the reference throws anyway. Command statuses are
 * limited to the three the run contract's tool status can hold.
 */
import { chmodSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { int, isolate, load, pick, rng, writeGolden } from "../lib.ts";

isolate();
process.env.UBUME_PARITY_MARKER = "on";

const { codexSubprocessProvider } = await load("src/core/providers/codexSubprocess.ts");
const { createTestRuntime } = await load("src/test/runtimeTestUtils.ts");
const { completedNativeSession } = await load("src/core/providerRuntime/nativeContinuation.ts");

const MODERN_EXEC_HELP = [
  "Run Codex non-interactively",
  "",
  "Usage: codex exec [OPTIONS] [PROMPT] [COMMAND]",
  "",
  "Commands:",
  "  resume  Resume a previous session by id or pick the most recent with --last",
  "",
  "Options:",
  "  -c, --config <key=value>  Override a configuration value",
  "  -i, --image <FILE>...     Optional image(s) to attach to the initial prompt",
  "  -m, --model <MODEL>       Model the agent should use",
  "  -s, --sandbox <SANDBOX_MODE>",
  "      --skip-git-repo-check",
  "      --json                Print events to stdout as JSONL",
  "",
].join("\n");

const RESUME_HELP = [
  "Resume a previous session",
  "",
  "Usage: codex exec resume [OPTIONS] [SESSION_ID] [PROMPT]",
  "",
  "Options:",
  "  -c, --config <key=value>",
  "  -m, --model <MODEL>",
  "      --json",
  "      --skip-git-repo-check",
  "  -i, --image <FILE>...",
  "",
].join("\n");

const LEGACY_EXEC_HELP = "Usage: codex exec [OPTIONS]\n  -c, --config <key=value>\n";

/** The script every scenario shares; the scenario's own steps follow it. */
const PRELUDE = `
const args = process.argv.slice(2);
const out = (t) => new Promise((resolve, reject) => process.stdout.write(t, (error) => (error ? reject(error) : resolve())));
const err = (t) => new Promise((resolve, reject) => process.stderr.write(t, (error) => (error ? reject(error) : resolve())));
const line = (value) => out(JSON.stringify(value) + "\\n");
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
(async () => {
if (args.includes("--help")) {
  const help = scenario.help ?? {};
  const text = args[0] === "exec" && args[1] === "resume" ? help.resume : args[0] === "exec" ? help.exec : help.top;
  await out(text ?? "Usage: codex exec [OPTIONS]\\n  -c, --config <key=value>\\n");
  process.exit(0);
}
let stdin = "";
for await (const chunk of process.stdin) stdin += chunk;
log({ args, stdin, cwd: process.cwd(), marker: process.env.UBUME_PARITY_MARKER ?? null, env: process.env });
`;
const POSTLUDE = "\n})();\n";

interface Scenario {
  name: string;
  steps: string;
  help?: { exec?: string; top?: string; resume?: string };
  /** Run options beyond the defaults, as JSON. */
  options?: Record<string, unknown>;
  /** Cancels when the given kind of report arrives (the first one). */
  cancelOn?: string;
  /** Cancels once the run has answered or failed. */
  cancelAfterEnd?: boolean;
  /** Replaces the fake with a path relative to the temporary folder. */
  commandPath?: string;
  /** Writes the fake without the execute permission. */
  notExecutable?: boolean;
}

const HISTORY = [
  { role: "user", content: "What is in the repo?" },
  { role: "assistant", content: "A README and a src folder." },
];
const THREAD = "0199a213-81c0-7800-8aa1-bbab2a035a53";
const SAVED = completedNativeSession(
  {
    prompt: HISTORY[0].content,
    conversationHistory: [],
    route: { providerId: "openai", modelId: createTestRuntime().model, backendKind: "codex-cli-auth" },
  },
  "codex",
  "0199a000-0000-7000-8000-000000000001",
  HISTORY[1].content,
);
const RESUMABLE = { conversationHistory: HISTORY, nativeSessions: [SAVED] };

const ANSWER_STEPS = `
await line({ type: "thread.started", thread_id: "${THREAD}" });
await line({ type: "item.completed", item: { id: "item_9", type: "agent_message", text: "Resumed answer." } });
await line({ type: "turn.completed" });
`;

const scenarios: Scenario[] = [
  {
    name: "json answer with every item kind",
    steps: `
await line({ type: "thread.started", thread_id: "${THREAD}" });
await line({ type: "turn.started" });
await line({ type: "item.completed", item: { id: "item_0", type: "reasoning", text: "**Planning** the answer" } });
await line({ type: "item.started", item: { id: "item_1", type: "command_execution", command: "bash -lc ls", aggregated_output: "", status: "in_progress" } });
await line({ type: "item.completed", item: { id: "item_1", type: "command_execution", command: "bash -lc ls", aggregated_output: "a.txt\\nb.txt\\n", exit_code: 0, status: "completed" } });
await line({ type: "item.completed", item: { id: "item_2", type: "todo_list", items: [{ text: "Read", completed: true }, { text: "Write", completed: false }] } });
await line({ type: "item.completed", item: { id: "item_3", type: "file_change", changes: [{ path: "src/a.ts", kind: "update" }], status: "completed" } });
await line({ type: "item.started", item: { id: "item_4", type: "mcp_tool_call", server: "docs", tool: "search", status: "in_progress" } });
await line({ type: "item.completed", item: { id: "item_4", type: "mcp_tool_call", server: "docs", tool: "search", status: "completed" } });
await line({ type: "item.started", item: { id: "item_5", type: "web_search", query: "rust mpsc" } });
await line({ type: "item.completed", item: { id: "item_6", type: "error", message: "minor warning" } });
await line({ type: "item.updated", item: { id: "item_7", type: "agent_message", text: "Here is" } });
await line({ type: "item.completed", item: { id: "item_7", type: "agent_message", text: "Here is the answer." } });
await line({ type: "turn.completed", usage: { input_tokens: 10, output_tokens: 5 } });
`,
  },
  {
    name: "multibyte answer split across reads",
    steps: `
const bytes = Buffer.from(JSON.stringify({ type: "item.completed", item: { id: "a", type: "agent_message", text: "Résumé 漢字 👩🏽‍💻 done" } }) + "\\n");
for (let i = 0; i < bytes.length; i += 3) { await out(bytes.subarray(i, i + 3)); await sleep(1); }
await line({ type: "turn.completed" });
`,
  },
  {
    name: "json without an answer falls back to the transcript",
    steps: `
await line({ type: "item.completed", item: { id: "t", type: "command_execution", command: "ls", status: "completed", aggregated_output: "a.txt", exit_code: 0 } });
await sleep(40);
await err("warning: something odd\\n");
`,
  },
  {
    name: "unsupported json flag retries with the transcript",
    help: { exec: LEGACY_EXEC_HELP },
    steps: `
if (args.includes("--json") || args.includes("--experimental-json")) { await err("error: unexpected argument '--json' found\\n"); process.exit(2); }
await out("codex\\nLegacy transcript answer\\n");
`,
  },
  {
    name: "plain transcript output",
    steps: `
await out("[2025-01-01T00:00:00] OpenAI Codex v0.1.0 (research preview)\\n--------\\nworkdir: /tmp/x\\nmodel: gpt-5\\n--------\\n");
await out("[2025-01-01T00:00:01] User instructions:\\nfixture prompt\\n\\n");
await out("thinking\\nLooking at the files first.\\nThen checking the tests.\\n\\n");
await out("exec\\nbash -lc ls in /tmp/x\\nsucceeded in 12ms:\\na.txt\\nb.txt\\n\\n");
await out("codex\\nThe answer is 42.\\nSecond line of the answer.\\n\\ntokens used: 1234\\n");
`,
  },
  {
    name: "partial transcript line is flushed by its timer",
    steps: `
await out("codex\\nPartial answer");
await sleep(400);
await out(" continues here\\n");
`,
  },
  {
    name: "stderr lines in json mode",
    steps: `
await line({ type: "thread.started", thread_id: "${THREAD}" });
await sleep(40);
await err("warning: first thing\\n");
await err("\\u001b[31mERROR: colored failure\\u001b[0m\\n");
await err("SUCCESS: The process with PID 1234 (child process of PID 99) has been terminated.\\n");
await err("Reading prompt from stdin...\\n");
await err("${"x".repeat(120)}\\n");
await err("\\n   \\n");
await sleep(40);
await line({ type: "item.completed", item: { id: "item_1", type: "agent_message", text: "Done." } });
await line({ type: "turn.completed" });
`,
  },
  {
    name: "plain line after json events",
    steps: `
await line({ type: "thread.started", thread_id: "${THREAD}" });
await out("plain text that is not an event\\n");
await out("${"y".repeat(100)}\\n");
await out("SUCCESS: The process with PID 77 (child process of PID 1) has been terminated.\\n");
await line({ type: "item.completed", item: { id: "item_1", type: "agent_message", text: "Answer after noise." } });
await line({ type: "turn.completed" });
`,
  },
  {
    name: "nonzero exit",
    steps: `
await err("boom\\n");
process.exit(3);
`,
  },
  {
    name: "turn failed",
    steps: `
await line({ type: "thread.started", thread_id: "${THREAD}" });
await line({ type: "turn.failed", error: { message: "Model overloaded, try again." } });
process.exit(1);
`,
  },
  {
    name: "stream error with exit zero",
    steps: `
await line({ type: "error", message: "stream disconnected before completion" });
`,
  },
  {
    name: "killed by a signal",
    steps: `
await line({ type: "thread.started", thread_id: "${THREAD}" });
process.kill(process.pid, "SIGKILL");
await sleep(1000);
`,
  },
  {
    name: "title sequences on both streams",
    steps: `
await out("\\u001b]0;codex is working\\u0007");
await line({ type: "thread.started", thread_id: "${THREAD}" });
await sleep(40);
await err("\\u001b]2;stderr title\\u001b\\\\note on stderr\\n");
await sleep(40);
await line({ type: "item.completed", item: { id: "item_1", type: "agent_message", text: "Titled answer." } });
await line({ type: "turn.completed" });
`,
  },
  {
    name: "silent success",
    steps: "",
  },
  {
    name: "wrapped prompt with project instructions",
    options: {
      promptPolicy: "wrapped",
      projectInstructions: { path: "<root>/AGENTS.md", content: "Always answer in French." },
    },
    steps: `
await line({ type: "item.completed", item: { id: "item_1", type: "agent_message", text: "Bonjour." } });
await line({ type: "turn.completed" });
`,
  },
  {
    name: "history in a fresh session",
    options: { conversationHistory: HISTORY },
    steps: `
await line({ type: "item.completed", item: { id: "item_1", type: "agent_message", text: "With history." } });
await line({ type: "turn.completed" });
`,
  },
  {
    name: "resumed session",
    help: { exec: MODERN_EXEC_HELP, resume: RESUME_HELP },
    options: RESUMABLE,
    steps: ANSWER_STEPS,
  },
  {
    name: "resumed session that is missing",
    help: { exec: MODERN_EXEC_HELP, resume: RESUME_HELP },
    options: RESUMABLE,
    steps: `
if (args[1] === "resume") { await err("Error: session 0199a000-0000-7000-8000-000000000001 not found\\n"); process.exit(1); }
${ANSWER_STEPS}
`,
  },
  {
    name: "codex without resume support",
    help: { exec: LEGACY_EXEC_HELP },
    options: RESUMABLE,
    steps: ANSWER_STEPS,
  },
  {
    name: "cancelled while streaming",
    cancelOn: "assistantDelta",
    steps: `
await line({ type: "thread.started", thread_id: "${THREAD}" });
await line({ type: "item.updated", item: { id: "item_1", type: "agent_message", text: "Partial" } });
setInterval(() => {}, 1000);
await new Promise(() => {});
`,
  },
  {
    name: "cancelled process ignoring the polite stop",
    cancelOn: "assistantDelta",
    steps: `
process.on("SIGTERM", () => {});
await line({ type: "item.updated", item: { id: "item_1", type: "agent_message", text: "Stubborn" } });
setInterval(() => {}, 1000);
await new Promise(() => {});
`,
  },
  {
    name: "cancelled after the answer",
    cancelAfterEnd: true,
    steps: `
await line({ type: "item.completed", item: { id: "item_1", type: "agent_message", text: "Finished." } });
await line({ type: "turn.completed" });
`,
  },
  {
    name: "thread started with an empty id",
    steps: `
await line({ type: "thread.started", thread_id: "" });
await line({ type: "item.completed", item: { id: "item_1", type: "agent_message", text: "No session." } });
await line({ type: "turn.completed" });
`,
  },
  {
    name: "turn failed with an empty message",
    steps: `
await line({ type: "thread.started", thread_id: "${THREAD}" });
await line({ type: "turn.failed", error: { message: "" } });
process.exit(1);
`,
  },
  {
    name: "stream error with an empty message and exit zero",
    steps: `
await line({ type: "thread.started", thread_id: "${THREAD}" });
await line({ type: "item.completed", item: { id: "item_1", type: "agent_message", text: "Answered anyway." } });
await line({ type: "error", message: "" });
`,
  },
  {
    name: "saved session with an empty id",
    help: { exec: MODERN_EXEC_HELP, resume: RESUME_HELP },
    options: { conversationHistory: HISTORY, nativeSessions: [{ ...SAVED, sessionId: "" }] },
    steps: ANSWER_STEPS,
  },
  {
    name: "configured path is missing",
    commandPath: "missing-codex",
    steps: "",
  },
  {
    name: "configured path is not executable",
    notExecutable: true,
    steps: "",
  },
];

type Recorded = Record<string, unknown>;

function normalize(value: unknown, root: string): unknown {
  if (typeof value === "string") return value.split(root).join("<root>");
  if (Array.isArray(value)) return value.map((item) => normalize(item, root));
  if (value && typeof value === "object") {
    const record: Record<string, unknown> = {};
    for (const [key, item] of Object.entries(value)) {
      record[key] =
        (key === "startedAt" || key === "completedAt") && typeof item === "number"
          ? 0
          : normalize(item, root);
    }
    return record;
  }
  return value;
}

/** A variable a macOS process sets for itself at start when it did not inherit one. */
const SELF_SET = "__CF_USER_TEXT_ENCODING";

/** How a child's environment differs from the one its parent had. */
function envChanges(parent: Record<string, string | undefined>, child: Record<string, string>) {
  const added: Record<string, string> = {};
  for (const key of Object.keys(child).sort()) {
    if (key === SELF_SET && parent[key] === undefined) continue;
    if (parent[key] !== child[key]) added[key] = child[key] as string;
  }
  const removed = Object.keys(parent)
    .filter((key) => parent[key] !== undefined && !(key in child))
    .sort();
  return { added, removed };
}

function runtimeFor(commandPath: string) {
  return { ...createTestRuntime(), codexCommandPath: commandPath };
}

async function runScenario(scenario: Scenario) {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "ubume-fake-codex-")));
  const executable = join(root, "codex");
  const logPath = join(root, "log.jsonl");
  writeFileSync(logPath, "");
  const scenarioValue = { help: scenario.help ?? null };
  const source = `${PRELUDE}${scenario.steps}${POSTLUDE}`;
  writeFileSync(
    executable,
    [
      "#!/usr/bin/env node",
      `const scenario = ${JSON.stringify(scenarioValue)};`,
      `const logPath = ${JSON.stringify(logPath)};`,
      'const log = (entry) => require("node:fs").appendFileSync(logPath, JSON.stringify(entry) + "\\n");',
      source,
    ].join("\n"),
  );
  chmodSync(executable, scenario.notExecutable ? 0o600 : 0o700);
  const commandPath = scenario.commandPath ? join(root, scenario.commandPath) : executable;
  const extra = JSON.parse(JSON.stringify(scenario.options ?? {}).split("<root>").join(root));
  const options = {
    runtime: runtimeFor(commandPath),
    workspaceRoot: root,
    promptPolicy: "raw",
    ...extra,
  };

  const parentEnv = { ...process.env };
  const events: Recorded[] = [];
  let cleanup: (() => void) | undefined;
  let stopped: Promise<void> | undefined;
  let cancelled = false;
  let ended: () => void = () => undefined;
  const end = new Promise<void>((resolve) => {
    ended = resolve;
  });
  const cancel = () => {
    if (cancelled) return;
    cancelled = true;
    cleanup?.();
    ended();
  };
  const push = (event: Recorded) => {
    events.push(event);
    if (scenario.cancelOn === event.kind) cancel();
  };
  const finish = () => {
    if (scenario.cancelAfterEnd) cancel();
    ended();
  };
  const hook =
    (name: string) =>
    (context?: unknown): void => {
      push({ kind: "benchmark", name, context: context === undefined ? null : context });
    };
  cleanup = codexSubprocessProvider.run("fixture prompt", options, {
    onRunControl: (control: { stopped: Promise<void> }) => {
      stopped = control.stopped;
      push({ kind: "runControl" });
    },
    onResponse: (text: string) => {
      push({ kind: "response", text });
      finish();
    },
    onError: (message: string, rawOutput?: string, failure?: unknown) => {
      push({ kind: "error", message, rawOutput: rawOutput ?? null, failure: failure ?? null });
      finish();
    },
    onProgress: (update: unknown) => push({ kind: "progress", update }),
    onAssistantDelta: (text: string) => push({ kind: "assistantDelta", text }),
    onFinalAnswerObserved: (text: string) => push({ kind: "finalAnswerObserved", text }),
    onToolActivity: (activity: unknown) => push({ kind: "toolActivity", activity }),
    onNativeSession: (session: unknown) => push({ kind: "nativeSession", session }),
    onProcessLifecycle: (event: string) => push({ kind: "processLifecycle", event }),
    benchmarkHooks: {
      onProviderPromptPrepared: hook("providerPromptPrepared"),
      onProviderPrepStart: hook("providerPrepStart"),
      onProviderPrepComplete: hook("providerPrepComplete"),
      onCodexProcessSpawned: hook("codexProcessSpawned"),
      onFirstStdout: hook("firstStdout"),
      onFirstStderr: hook("firstStderr"),
      onCodexProcessExit: hook("codexProcessExit"),
      onCleanupStart: hook("cleanupStart"),
      onCleanupComplete: hook("cleanupComplete"),
    },
  });
  await end;
  await stopped;
  // Reports that arrive after teardown would show up here.
  await new Promise((resolve) => setTimeout(resolve, 300));
  const log = (await Bun.file(logPath).text())
    .split("\n")
    .filter(Boolean)
    .map((entry) => JSON.parse(entry));
  rmSync(root, { recursive: true, force: true });
  for (const entry of log) if (entry.env) entry.env = envChanges(parentEnv, entry.env);
  const prompts = log
    .filter((entry) => typeof entry.stdin === "string")
    .map((entry) => entry.stdin as string);
  let promptIndex = 0;
  for (const event of events) {
    if (event.kind !== "benchmark" || event.name !== "providerPromptPrepared") continue;
    const prompt = prompts[promptIndex++];
    if (prompt === undefined) continue;
    const context = event.context as { characterCount: number };
    context.characterCount += (prompt.split(root).length - 1) * ("<root>".length - root.length);
  }
  return {
    name: scenario.name,
    source,
    scenario: scenarioValue,
    options: normalize(extra, root),
    commandPath: scenario.commandPath ?? null,
    notExecutable: scenario.notExecutable ?? false,
    cancelOn: scenario.cancelOn ?? null,
    cancelAfterEnd: scenario.cancelAfterEnd ?? false,
    events: normalize(events, root),
    log: normalize(log, root),
  };
}

// ─── Generated streams ───────────────────────────────────────────────────────────────────

/** A piece of a written text: literal text, or `[text, count]` for a repeated run. */
type Part = string | [string, number];
interface Step {
  stream: "out" | "err";
  text: Part[];
  /** Byte offsets where the text is cut into separate writes. */
  cuts: number[];
  /** Milliseconds to wait after each write. */
  pause: number;
  /** Milliseconds to wait before the first write. */
  wait: number;
}

const build = (parts: Part[]) =>
  parts.map((part) => (typeof part === "string" ? part : part[0].repeat(part[1]))).join("");

const STREAM_STEPS = `
const plan = PLAN;
const build = (parts) => parts.map((part) => (typeof part === "string" ? part : part[0].repeat(part[1]))).join("");
for (const step of plan.steps) {
  if (step.wait) await sleep(step.wait);
  const bytes = Buffer.from(build(step.text));
  const write = step.stream === "out" ? out : err;
  let at = 0;
  for (const cut of [...step.cuts, bytes.length]) {
    if (cut <= at) continue;
    await write(bytes.subarray(at, cut));
    at = cut;
    if (step.pause) await sleep(step.pause);
  }
}
if (plan.exit !== 0) process.exit(plan.exit);
`;

const WORDS = [
  "alpha",
  "Résumé",
  "漢字",
  "👩🏽‍💻",
  "tab\there",
  'quote"d',
  "back\\slash",
  "line\nbreak",
  "  spaced  ",
  "",
  "e\u0301",
  "\u0000nul",
  "\u001b[31mred\u001b[0m",
  "\u2028sep",
  "**bold**",
  "`code`",
  "C:\\Users\\x",
  "${template}",
  "🇿🇦",
];

function words(random: () => number, max = 6): string {
  const count = int(random, 0, max);
  return Array.from({ length: count }, () => pick(random, WORDS)).join(" ");
}

function itemEvent(random: () => number): Record<string, unknown> {
  const id = `item_${int(random, 0, 5)}`;
  const type = pick(random, ["item.started", "item.updated", "item.completed"]);
  const kind = pick(random, [
    "agent_message",
    "agent_message",
    "reasoning",
    "command_execution",
    "todo_list",
    "file_change",
    "mcp_tool_call",
    "web_search",
    "error",
    "future_item",
  ]);
  const item: Record<string, unknown> = { id, type: kind };
  switch (kind) {
    case "agent_message":
    case "reasoning":
      item.text = words(random);
      break;
    case "command_execution": {
      item.command = words(random, 3);
      item.aggregated_output = words(random, 8);
      const exit = pick(random, [0, 1, 127, null, undefined]);
      if (exit !== undefined) item.exit_code = exit;
      // "declined" is not among the statuses the reference declares, but it passes it through.
      item.status = pick(random, ["in_progress", "completed", "failed", "declined"]);
      break;
    }
    case "todo_list":
      item.items = Array.from({ length: int(random, 0, 4) }, () => ({
        text: words(random, 3),
        completed: random() < 0.5,
      }));
      break;
    case "file_change":
      item.changes = Array.from({ length: int(random, 0, 3) }, () => ({
        path: pick(random, ["src/a.ts", "README.md", "dir with space/b.rs", "漢字.txt"]),
        kind: pick(random, ["add", "update", "delete", "rename"]),
      }));
      item.status = pick(random, ["completed", "failed"]);
      break;
    case "mcp_tool_call":
      item.server = pick(random, ["docs", "files", ""]);
      item.tool = pick(random, ["search", "read", ""]);
      item.status = pick(random, ["in_progress", "completed", "failed"]);
      break;
    case "web_search":
      item.query = words(random, 4);
      break;
    case "error":
      item.message = words(random, 4);
      break;
    default:
      item.payload = words(random, 3);
  }
  return { type, item };
}

function validLine(random: () => number): string {
  const roll = random();
  let event: Record<string, unknown>;
  if (roll < 0.6) event = itemEvent(random);
  else if (roll < 0.68) event = { type: "thread.started", thread_id: `thread-${int(random, 0, 9)}` };
  else if (roll < 0.74) event = { type: "turn.started" };
  else if (roll < 0.8)
    event = { type: "turn.completed", usage: { input_tokens: int(random, 0, 9999), output_tokens: 5 } };
  else if (roll < 0.9)
    event = { type: pick(random, ["session.configured", "x.unknown", "item.deleted"]), data: words(random, 2) };
  else event = { type: "item.completed", item: { id: "final", type: "agent_message", text: words(random) } };
  return JSON.stringify(event);
}

function malformedLine(random: () => number): string {
  return pick(random, [
    `plain words: ${words(random, 4)}`,
    '{"type":"item.completed","item":{"id":"x"',
    "[1,2,3]",
    '"just a string"',
    "null",
    "42",
    "{}",
    '{"type":null}',
    '{"type":7}',
    "   ",
    "",
    `\u001b[2m${validLine(random)}`,
    "SUCCESS: The process with PID 12 (child process of PID 3) has been terminated.",
    `\uFEFF${validLine(random)}`,
    `\u001b]0;title\u0007${validLine(random)}`,
    "z".repeat(int(random, 81, 200)),
  ]);
}

function stderrLine(random: () => number): string {
  return pick(random, [
    `warning: ${words(random, 3)}`,
    `\u001b[33mWARN\u001b[0m ${words(random, 3)}`,
    "Reading prompt from stdin...",
    `ERROR: ${words(random, 3)}`,
    "SUCCESS: The process with PID 9 (child process of PID 1) has been terminated.",
    "x".repeat(int(random, 70, 130)),
    "   ",
    words(random, 4),
  ]).replace(/\n/g, " ");
}

const TRANSCRIPT_BLOCKS = [
  "[2025-01-01T00:00:00] OpenAI Codex v0.1.0 (research preview)\n--------\nworkdir: /tmp/x\nmodel: gpt-5\n--------\n",
  "[2025-01-01T00:00:01] User instructions:\nfixture prompt\n\n",
  "thinking\nLooking at the files first.\nThen checking the tests.\n\n",
  "exec\nbash -lc ls in /tmp/x\nsucceeded in 12ms:\na.txt\nb.txt\n\n",
  "codex\nThe answer is 42.\nSecond line of the answer.\n\n",
  "tokens used: 1234\n",
  "codex\nRésumé 漢字 👩🏽‍💻 answer\n",
  "plain line without a header\n",
];

function cutsFor(random: () => number, length: number): number[] {
  if (length < 2) return [];
  const count = int(random, 0, 6);
  const cuts = Array.from({ length: count }, () => int(random, 1, length - 1));
  return [...new Set(cuts)].sort((a, b) => a - b);
}

/** Milliseconds before the other pipe is written: enough for a busy machine to read the first. */
const SWITCH_WAIT = 250;

function generateStream(random: () => number, index: number): Scenario {
  const mode = index % 7 === 5 ? "transcript" : index % 7 === 6 ? "plain-first" : "json";
  const steps: Step[] = [];
  let stdout: Part[] = [];
  const flushStdout = () => {
    if (!stdout.length) return;
    const length = Buffer.byteLength(build(stdout));
    steps.push({
      stream: "out",
      text: stdout,
      cuts: cutsFor(random, length),
      pause: pick(random, [0, 0, 1, 2]),
      wait: steps.length ? SWITCH_WAIT : 0,
    });
    stdout = [];
  };
  const ending = () => (random() < 0.15 ? "\r\n" : random() < 0.03 ? "\r\r\n" : "\n");
  const lineCount = int(random, 1, 14);
  if (mode === "plain-first") stdout.push(`${malformedLine(random).trim() || "not an event"}${ending()}`);
  for (let line = 0; line < lineCount; line++) {
    if (random() < 0.18) {
      flushStdout();
      const count = int(random, 1, 2);
      steps.push({
        stream: "err",
        text: [Array.from({ length: count }, () => `${stderrLine(random)}\n`).join("")],
        cuts: [],
        pause: 0,
        wait: SWITCH_WAIT,
      });
      continue;
    }
    if (mode === "transcript") {
      stdout.push(pick(random, TRANSCRIPT_BLOCKS));
      continue;
    }
    if (index % 23 === 3 && line === 0) {
      // A line larger than one read.
      stdout.push(
        '{"type":"item.completed","item":{"id":"huge","type":"agent_message","text":"',
        ["z", int(random, 66000, 90000)],
        "漢字 👩🏽‍💻 end\"}}",
        ending(),
      );
      continue;
    }
    if (index % 23 === 11 && line === 0) {
      stdout.push(
        '{"type":"item.completed","item":{"id":"huge-tool","type":"command_execution","command":"cat big","status":"completed","exit_code":0,"aggregated_output":"',
        ["o\\n", int(random, 25000, 30000)],
        '"}}',
        ending(),
      );
      continue;
    }
    const first = line === 0 && mode === "json";
    stdout.push(`${first || random() < 0.82 ? validLine(random) : malformedLine(random)}${ending()}`);
  }
  if (mode === "json" && random() < 0.75) {
    stdout.push(
      `${JSON.stringify({ type: "item.completed", item: { id: "answer", type: "agent_message", text: words(random) } })}\n`,
    );
  }
  const exitRoll = random();
  let exit = 0;
  if (exitRoll < 0.06) {
    stdout.push(`${JSON.stringify({ type: "turn.failed", error: { message: words(random, 3) } })}\n`);
    exit = 1;
  } else if (exitRoll < 0.12) {
    stdout.push(`${JSON.stringify({ type: "error", message: words(random, 3) })}\n`);
  } else if (exitRoll < 0.2) {
    exit = pick(random, [1, 2, 3]);
  } else if (mode === "json" && random() < 0.8) {
    stdout.push(`${JSON.stringify({ type: "turn.completed" })}${random() < 0.2 ? "" : "\n"}`);
  }
  flushStdout();
  const plan = { steps, exit };
  return {
    name: `generated stream ${index} (${mode})`,
    steps: STREAM_STEPS.replace("PLAN", () => JSON.stringify(plan)),
  };
}

let thrown: unknown = null;
process.on("uncaughtException", (error) => {
  thrown = error;
});

const runtime = createTestRuntime();
const cases = [];
for (const scenario of scenarios) cases.push(await runScenario(scenario));
if (thrown) throw new Error(`the reference threw: ${String(thrown)}`);
writeGolden("core", "codex_run_subprocess.json", {
  runtime,
  cases,
});

const random = rng(0xc0de5);
const streams = [];
for (let index = 0; index < 70; index++) {
  const scenario = generateStream(random, index);
  streams.push(await runScenario(scenario));
  if (thrown) throw new Error(`the reference threw on ${scenario.name}: ${String(thrown)}`);
}
writeGolden("core", "codex_run_streams.json", { runtime, cases: streams });

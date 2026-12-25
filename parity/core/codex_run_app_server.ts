/**
 * Goldens for the Codex run package's short-lived child processes, run against fake `codex`
 * scripts:
 * - `codexAppServerClient.ts`: sessions with answers, errors, notifications, unreadable
 *   output, early exits, deadlines and what the fake was sent;
 * - `codexModelCapabilities.ts`: live model discovery through a fake app server, and the
 *   model cache file a successful discovery writes;
 * - `codexAuth.ts`: sign-in probes through fake `codex login status` commands.
 *
 * Each fake is assembled the way the test kit's `FakeExecutable` assembles it (`scenario`,
 * `logPath` and `log` first, then the source). A fake logs its whole environment; the golden
 * keeps only how it differs from the environment the caller had. Temporary paths become `<root>` and `<home>`,
 * and probe times 0.
 */
import { chmodSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { isolate, load, writeGolden } from "../lib.ts";

const isolatedRoot = isolate();
const HOME = join(isolatedRoot, "home");

const { withCodexAppServer } = await load("src/core/codex/codexAppServerClient.ts");
const models = await load("src/core/models/codexModelCapabilities.ts");
const { probeCodexAuthStatus } = await load("src/core/codex/codexAuth.ts");

/** Reads JSON-RPC lines from standard input and logs every one, then hands them on. */
const SERVER = `
log({ argv: process.argv.slice(2), cwd: process.cwd(), env: process.env });
let buffer = "";
const handlers = [];
const onMessage = (handler) => handlers.push(handler);
const send = (value) => process.stdout.write(JSON.stringify(value) + "\\n");
const write = (text) => process.stdout.write(text);
process.stdin.setEncoding("utf8");
process.stdin.on("data", (chunk) => {
  buffer += chunk;
  let index;
  while ((index = buffer.indexOf("\\n")) >= 0) {
    const line = buffer.slice(0, index);
    buffer = buffer.slice(index + 1);
    if (!line.trim()) continue;
    const message = JSON.parse(line);
    log({ received: message });
    for (const handler of handlers) handler(message);
  }
});
`;

/** Answers initialize, then lets the scenario answer the rest. */
const INITIALIZE = `
onMessage((message) => { if (message.method === "initialize") send({ id: message.id, result: { userAgent: "fake" } }); });
`;

interface Request {
  method: string;
  params?: Record<string, unknown>;
}

interface SessionScenario {
  name: string;
  steps: string;
  requests: Request[];
  timeoutMs?: number;
  operation?: string;
  notExecutable?: boolean;
}

const sessions: SessionScenario[] = [
  {
    name: "answers by id with fragmented unicode",
    steps: `${INITIALIZE}
onMessage((message) => {
  if (message.method !== "ping") return;
  const data = Buffer.from(JSON.stringify({ id: message.id, result: { cwd: process.cwd(), text: "你好🌸", echo: message.params } }) + "\\n");
  const split = Math.max(1, data.indexOf(Buffer.from("你")) + 1);
  process.stdout.write(data.subarray(0, split));
  setTimeout(() => process.stdout.write(data.subarray(split)), 5);
});
`,
    requests: [{ method: "ping" }, { method: "ping", params: { nested: [1, "two", null] } }],
  },
  {
    name: "notifications, server requests and stray ids are ignored",
    steps: `${INITIALIZE}
onMessage((message) => {
  if (message.method !== "work") return;
  send({ method: "codex/event", params: { kind: "progress" } });
  send({ id: message.id, method: "server/request", params: {} });
  send({ id: String(message.id), result: "string id" });
  send({ id: 99, result: "unknown id" });
  send({ id: message.id + 0.5, result: "fraction" });
  send([message.id]);
  send(null);
  write("   \\r\\n\\n");
  send({ id: message.id, result: { done: true } });
  send({ id: message.id, result: "duplicate" });
});
`,
    requests: [{ method: "work" }],
  },
  {
    name: "a missing result reads as null",
    steps: `${INITIALIZE}
onMessage((message) => { if (message.method === "empty") send({ id: message.id }); });
onMessage((message) => { if (message.method === "nullish") send({ id: message.id, result: null, error: null }); });
`,
    requests: [{ method: "empty" }, { method: "nullish" }],
  },
  {
    name: "request error with a message",
    steps: `${INITIALIZE}
onMessage((message) => { if (message.method === "bad") send({ id: message.id, error: { code: -32601, message: "Method not found" } }); });
`,
    requests: [{ method: "bad" }],
  },
  {
    name: "request error as text",
    steps: `${INITIALIZE}
onMessage((message) => { if (message.method === "bad") send({ id: message.id, error: "plain failure" }); });
`,
    requests: [{ method: "bad" }],
  },
  {
    name: "request error without a message",
    steps: `${INITIALIZE}
onMessage((message) => { if (message.method === "bad") send({ id: message.id, error: { code: 7, data: [1, 2] } }); });
`,
    requests: [{ method: "bad" }],
  },
  {
    name: "request error that is false",
    steps: `${INITIALIZE}
onMessage((message) => { if (message.method === "bad") send({ id: message.id, error: false, result: 1 }); });
`,
    requests: [{ method: "bad" }],
  },
  {
    name: "initialize fails",
    steps: `
onMessage((message) => send({ id: message.id, error: { message: "unsupported client" } }));
`,
    requests: [{ method: "never" }],
  },
  {
    name: "unreadable output",
    steps: `${INITIALIZE}
onMessage((message) => { if (message.method === "garbage") write("{not json}\\n"); });
`,
    requests: [{ method: "garbage" }],
  },
  {
    name: "unreadable output after an answer in the same write",
    steps: `${INITIALIZE}
onMessage((message) => { if (message.method === "garbage") write(JSON.stringify({ id: message.id, result: 1 }) + "\\n{\\"truncated\\":\\n"); });
`,
    requests: [{ method: "garbage" }],
  },
  {
    name: "exit with stderr before answering",
    steps: `${INITIALIZE}
onMessage((message) => {
  if (message.method !== "crash") return;
  process.stderr.write("  fatal: " + "z".repeat(400) + "  \\n");
  setTimeout(() => process.exit(3), 20);
});
`,
    requests: [{ method: "crash" }],
  },
  {
    name: "exit without stderr",
    steps: `${INITIALIZE}
onMessage((message) => { if (message.method === "quit") process.exit(0); });
`,
    requests: [{ method: "quit" }],
  },
  {
    name: "killed by a signal",
    steps: `${INITIALIZE}
onMessage((message) => { if (message.method === "die") process.kill(process.pid, "SIGKILL"); });
`,
    requests: [{ method: "die" }],
  },
  {
    name: "last answer without a line break, then exit",
    steps: `${INITIALIZE}
onMessage((message) => {
  if (message.method !== "last") return;
  process.stdout.write(JSON.stringify({ id: message.id, result: "tail" }), () => process.exit(0));
});
`,
    requests: [{ method: "last" }],
  },
  {
    name: "no answer before the deadline",
    timeoutMs: 2000,
    steps: `${INITIALIZE}
setInterval(() => {}, 1000);
`,
    requests: [{ method: "silent" }],
  },
  {
    name: "deadline with a fraction",
    timeoutMs: 2000.5,
    operation: "Codex usage query",
    steps: `
setInterval(() => {}, 1000);
`,
    requests: [],
  },
  {
    name: "not executable",
    notExecutable: true,
    steps: "",
    requests: [],
  },
];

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

function makeFake(source: string, scenario: unknown, notExecutable = false) {
  const parentEnv = { ...process.env };
  const root = realpathSync(mkdtempSync(join(tmpdir(), "ubume-fake-codex-")));
  const executable = join(root, "codex");
  const logPath = join(root, "log.jsonl");
  writeFileSync(logPath, "");
  writeFileSync(
    executable,
    [
      "#!/usr/bin/env node",
      `const scenario = ${JSON.stringify(scenario)};`,
      `const logPath = ${JSON.stringify(logPath)};`,
      'const log = (entry) => require("node:fs").appendFileSync(logPath, JSON.stringify(entry) + "\\n");',
      source,
    ].join("\n"),
  );
  chmodSync(executable, notExecutable ? 0o600 : 0o700);
  return {
    root,
    executable,
    readLog: () =>
      readFileSync(logPath, "utf8")
        .split("\n")
        .filter(Boolean)
        .map((line) => JSON.parse(line))
        .map((entry) => (entry.env ? { ...entry, env: envChanges(parentEnv, entry.env) } : entry)),
    dispose: () => rmSync(root, { recursive: true, force: true }),
  };
}

function normalize(value: unknown, replacements: [string, string][]): unknown {
  if (typeof value === "string") {
    let text = value;
    for (const [from, to] of replacements) text = text.split(from).join(to);
    return text;
  }
  if (Array.isArray(value)) return value.map((item) => normalize(item, replacements));
  if (value && typeof value === "object") {
    const record: Record<string, unknown> = {};
    for (const [key, item] of Object.entries(value)) {
      record[key] = key === "checkedAt" && typeof item === "number" ? 0 : normalize(item, replacements);
    }
    return record;
  }
  return value;
}

const sessionCases = [];
for (const scenario of sessions) {
  const source = `${SERVER}${scenario.steps}`;
  const fake = makeFake(source, null, scenario.notExecutable);
  const timeoutMs = scenario.timeoutMs ?? 5000;
  const operation = scenario.operation ?? "offline discovery";
  let output: unknown;
  try {
    const results = await withCodexAppServer(
      fake.executable,
      { timeoutMs, cwd: fake.root, operation },
      async (client: { request: (method: string, params?: unknown) => Promise<unknown> }) => {
        const answers = [];
        for (const request of scenario.requests) {
          answers.push((await client.request(request.method, request.params)) ?? null);
        }
        return answers;
      },
    );
    output = { ok: results };
  } catch (error) {
    output = { error: (error as Error).message };
  }
  await new Promise((resolve) => setTimeout(resolve, 50));
  const replacements: [string, string][] = [[fake.root, "<root>"]];
  sessionCases.push({
    name: scenario.name,
    source,
    timeoutMs,
    operation,
    requests: scenario.requests,
    notExecutable: scenario.notExecutable ?? false,
    output: normalize(output, replacements),
    log: normalize(fake.readLog(), replacements),
  });
  fake.dispose();
}

// ─── Model discovery ─────────────────────────────────────────────────────────────────────

const MODEL_PAGES = `${INITIALIZE}
onMessage((message) => {
  if (message.method !== "model/list") return;
  const pages = scenario.pages;
  const index = message.params.cursor === null ? 0 : Number(message.params.cursor);
  const page = pages[index];
  if (page === "crash") { process.stderr.write("model list crashed\\n"); process.exit(4); }
  send({ id: message.id, result: page });
});
`;

const discoveryScenarios = [
  {
    name: "two pages with hidden and duplicate models",
    includeHidden: false,
    pages: [
      {
        data: [
          {
            id: "gpt-5.4",
            model: "gpt-5.4",
            displayName: "GPT-5.4",
            description: "Frontier model",
            hidden: false,
            isDefault: true,
            defaultReasoningEffort: "medium",
            supportedReasoningEfforts: [
              { reasoningEffort: "low", description: "Fast" },
              { reasoningEffort: "medium", description: "Balanced" },
            ],
          },
          { id: "secret", model: "secret", hidden: true },
        ],
        nextCursor: "1",
      },
      {
        data: [
          { id: "GPT-5.4", model: "GPT-5.4", displayName: "Duplicate" },
          { model: "o3", display_name: "o3", is_default: false, supported_reasoning_efforts: ["high"] },
        ],
        next_cursor: null,
      },
    ],
  },
  {
    name: "hidden models asked for",
    includeHidden: true,
    pages: [{ data: [{ id: "only", model: "only" }], nextCursor: "   " }],
  },
  {
    name: "no usable models",
    includeHidden: false,
    pages: [{ data: [{ id: "" }] }],
  },
  {
    name: "a page that is not an object",
    includeHidden: false,
    pages: [["not", "a", "page"]],
  },
  {
    name: "the server exits during the second page",
    includeHidden: false,
    pages: [{ data: [{ id: "a", model: "a" }], nextCursor: "1" }, "crash"],
  },
];

const discoveryCases = [];
for (const scenario of discoveryScenarios) {
  const fake = makeFake(`${SERVER}${MODEL_PAGES}`, { pages: scenario.pages });
  models.clearCodexModelCapabilityCache();
  const persisted: unknown[] = [];
  const result = await models.getCodexModelCapabilities({
    executable: fake.executable,
    cwd: fake.root,
    includeHidden: scenario.includeHidden,
    forceRefresh: true,
    now: () => 1000,
    seed: () => null,
    persist: (capabilities: unknown) => persisted.push(capabilities),
  });
  await new Promise((resolve) => setTimeout(resolve, 50));
  const replacements: [string, string][] = [[fake.root, "<root>"]];
  discoveryCases.push({
    name: scenario.name,
    source: `${SERVER}${MODEL_PAGES}`,
    scenario: { pages: scenario.pages },
    includeHidden: scenario.includeHidden,
    verified: models.isVerifiedCodexModelCapabilities(result),
    result: normalize(result, replacements),
    persisted: persisted.length,
    log: normalize(fake.readLog(), replacements),
  });
  fake.dispose();
}

// The cache file a successful discovery writes for the next launch.
const persistFake = makeFake(`${SERVER}${MODEL_PAGES}`, { pages: discoveryScenarios[0]!.pages });
models.clearCodexModelCapabilityCache();
await models.getCodexModelCapabilities({
  executable: persistFake.executable,
  cwd: persistFake.root,
  forceRefresh: true,
  now: () => 1000,
  seed: () => null,
});
const persistedFile = readFileSync(join(HOME, ".ubume-model-cache.json"), "utf8");
persistFake.dispose();

// ─── Sign-in probes ──────────────────────────────────────────────────────────────────────

const LOGIN = `
const args = process.argv.slice(2);
log({ argv: args, cwd: process.cwd(), env: process.env });
const json = args.includes("--json");
const reply = json ? scenario.json : scenario.text;
if (reply.stdout) process.stdout.write(reply.stdout);
if (reply.stderr) process.stderr.write(reply.stderr);
process.exitCode = reply.code;
`;

const authScenarios = [
  { name: "json says signed in", json: { stdout: '{"logged_in":true}', code: 0 }, text: { code: 0 } },
  {
    name: "json refused, text says signed out",
    json: { stderr: "error: unexpected argument '--json' found\n", code: 2 },
    text: { stdout: "Not logged in\n", code: 1 },
  },
  {
    name: "json says signed out",
    json: { stdout: '{"status":"signed_out"}', code: 1 },
    text: { code: 0 },
  },
  {
    name: "nothing conclusive",
    json: { stdout: "x".repeat(100), stderr: "y".repeat(100), code: 1 },
    text: { stderr: "something odd happened\n", code: 5 },
  },
  { name: "silent failures", json: { code: 1 }, text: { code: 1 } },
  { name: "missing executable", missing: true, json: { code: 0 }, text: { code: 0 } },
  { name: "not executable", notExecutable: true, json: { code: 0 }, text: { code: 0 } },
];

const authCases = [];
for (const scenario of authScenarios) {
  const fake = makeFake(LOGIN, { json: scenario.json, text: scenario.text }, scenario.notExecutable);
  const commandPath = scenario.missing ? "/nonexistent/codex" : fake.executable;
  const result = await probeCodexAuthStatus({ codexCommandPath: commandPath, cwd: fake.root });
  const replacements: [string, string][] = [[fake.root, "<root>"]];
  authCases.push({
    name: scenario.name,
    source: LOGIN,
    scenario: { json: scenario.json, text: scenario.text },
    missing: scenario.missing ?? false,
    notExecutable: scenario.notExecutable ?? false,
    result: normalize(result, replacements),
    log: normalize(fake.readLog(), replacements),
  });
  fake.dispose();
}

writeGolden("core", "codex_run_app_server.json", {
  sessions: sessionCases,
  discovery: discoveryCases,
  persistedFile: persistedFile.split(HOME).join("<home>"),
  auth: authCases,
});

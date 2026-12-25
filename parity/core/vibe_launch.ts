/**
 * Goldens for whole Vibe runs through the real process runner, with Node stand-ins for `vibe`
 * and `vibe-acp` (nothing real is launched and nothing leaves the machine). Each scenario
 * records what every attempt was started with (arguments, working folder, standard input and
 * the environment it added or removed) and every report the run made, in order. Workspace
 * paths are written as `<ws>`, times as 0.
 */
import { chmodSync, mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { isolate, load, runtimeInfo, writeGolden } from "../lib.ts";

const root = isolate();
process.env.VIBE_EXECUTABLE = join(root, "missing-executable");
for (const key of ["MISTRAL_API_KEY", "MISTRAL_BASE_URL", "VIBE_ACTIVE_MODEL", "VIBE_MODELS", "VIBE_ACP_EXECUTABLE"])
  delete process.env[key];

const vibe = await load("src/core/providerRuntime/mistralVibe.ts");
const continuation = await load("src/core/providerRuntime/nativeContinuation.ts");
const runtimeConfig = await load("src/config/runtimeConfig.ts");
const trustStore = await load("src/config/trustStore.ts");
const runtime = runtimeConfig.resolveRuntimeConfig(runtimeConfig.DEFAULT_RUNTIME_CONFIG);

/** The same preamble the Rust test kit writes ahead of a fake tool's body. */
function writeFake(dir: string, name: string, body: string, scenario: unknown): { path: string; log: string } {
  mkdirSync(dir, { recursive: true });
  const path = join(dir, name);
  const log = join(dir, "log.jsonl");
  writeFileSync(log, "");
  writeFileSync(
    path,
    [
      "#!/usr/bin/env node",
      `const scenario = ${JSON.stringify(scenario)};`,
      `const logPath = ${JSON.stringify(log)};`,
      'const log = (entry) => require("node:fs").appendFileSync(logPath, JSON.stringify(entry) + "\\n");',
      body,
    ].join("\n"),
  );
  chmodSync(path, 0o700);
  return { path, log };
}

const HEADLESS_BODY = `
const fs = require("node:fs");
let attempt = 0;
try { attempt = Number(fs.readFileSync(logPath + ".n", "utf8")); } catch {}
fs.writeFileSync(logPath + ".n", String(attempt + 1));
const plan = scenario.attempts[Math.min(attempt, scenario.attempts.length - 1)];
let stdin = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (chunk) => { stdin += chunk; });
process.stdin.on("end", () => {
  log({ kind: "headless", argv: process.argv.slice(2), cwd: process.cwd(), stdin, env: process.env });
  for (const chunk of plan.stdout ?? []) process.stdout.write(chunk);
  if (plan.stderr) process.stderr.write(plan.stderr);
  process.exitCode = plan.exit ?? 0;
});
`;

const ACP_BODY = `
let buffer = "";
const onLine = (handler) => {
  process.stdin.setEncoding("utf8");
  process.stdin.on("data", (chunk) => {
    buffer += chunk;
    let index;
    while ((index = buffer.indexOf("\\n")) >= 0) {
      const line = buffer.slice(0, index);
      buffer = buffer.slice(index + 1);
      if (line.trim()) handler(JSON.parse(line));
    }
  });
};
const send = (message) => process.stdout.write(JSON.stringify(message) + "\\n");
log({ kind: "acp", argv: process.argv.slice(2), cwd: process.cwd(), env: process.env });
if (scenario.exitEarly) {
  process.stderr.write(scenario.exitEarly);
  process.exit(3);
}
let promptId = null;
const finish = () => send({ jsonrpc: "2.0", id: promptId, result: { stopReason: scenario.stopReason ?? "end_turn" } });
const update = (u) => send({ jsonrpc: "2.0", method: "session/update", params: { sessionId: "acp-session", update: u } });
const modes = { currentModeId: "default", availableModes: [{ id: "default" }, { id: "accept-edits" }, { id: "smart-approve" }] };
onLine((m) => {
  log({ received: m });
  if (m.method === "initialize") send({ jsonrpc: "2.0", id: m.id, result: { protocolVersion: 1, agentCapabilities: { loadSession: !!scenario.loadSession } } });
  else if (m.method === "session/load") {
    if (scenario.loadFails) send({ jsonrpc: "2.0", id: m.id, error: { code: -32002, message: "Session not found" } });
    else { update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "old history" } }); send({ jsonrpc: "2.0", id: m.id, result: { modes } }); }
  }
  else if (m.method === "session/new") {
    if (scenario.newFails) send({ jsonrpc: "2.0", id: m.id, error: { code: -32000, message: scenario.newFails } });
    else send({ jsonrpc: "2.0", id: m.id, result: { sessionId: "acp-session", modes } });
  }
  else if (m.method === "session/set_mode") send({ jsonrpc: "2.0", id: m.id, result: {} });
  else if (m.method === "session/prompt") {
    promptId = m.id;
    update({ sessionUpdate: "agent_thought_chunk", content: { type: "text", text: "Thinking" } });
    update({ sessionUpdate: "plan", entries: [{ content: "Inspect", status: "completed" }, { content: "Edit", status: "pending" }] });
    if (scenario.permission) {
      update({ sessionUpdate: "tool_call", toolCallId: "call-1", title: "bash: ls -la", kind: "execute", status: "pending", rawInput: { command: "ls -la" } });
      send({ jsonrpc: "2.0", id: 900, method: "session/request_permission", params: { sessionId: "acp-session", toolCall: { toolCallId: "call-1" }, options: [
        { optionId: "allow-once", kind: "allow_once", name: "Allow once" },
        { optionId: "allow-always", kind: "allow_always", name: "Always" },
        { optionId: "reject-once", kind: "reject_once", name: "Reject" } ] } });
    } else {
      update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "All done." } });
      finish();
    }
  }
  else if (m.id === 900) {
    update({ sessionUpdate: "tool_call_update", toolCallId: "call-1", status: "completed", content: [{ type: "content", content: { type: "text", text: "file-a" } }] });
    update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Listed." } });
    finish();
  }
});
process.stdin.on("end", () => process.exit(0));
`;

const line = (value: unknown) => `${JSON.stringify(value)}\n`;
const STREAM_OK = [
  line({ role: "assistant", content: "", tool_calls: [{ id: "call-1", function: { name: "bash", arguments: '{"command":"ls"}' } }], session_id: "sess-123" }),
  line({ role: "tool", tool_call_id: "call-1", content: "a.txt\nb.txt" }),
  line({ role: "assistant", content: "Here are the files." }),
  "Here are the files.\n",
];
const PLAN_STREAM = [
  line({ role: "assistant", content: "", tool_calls: [{ id: "t1", function: { name: "todo", arguments: JSON.stringify({ todos: [{ content: "Read code", status: "pending" }, { content: "Write fix", status: "pending" }] }) } }] }),
  line({ role: "assistant", content: "## Plan\n\nRead then fix." }),
];
const history = [
  { role: "user", content: "Earlier question" },
  { role: "assistant", content: "Earlier answer" },
];

function request(overrides: Record<string, unknown>, mode = "auto-edit") {
  return {
    prompt: "Fix the bug",
    route: { providerId: "mistral", modelId: "Vibe default", backendKind: "mistral-vibe-cli-auth" },
    runtime: { ...runtime, mode },
    workspaceRoot: "<ws>",
    ...overrides,
  };
}

const resumedBase = request({ conversationHistory: history });
const reference = continuation.completedNativeSession(resumedBase, "vibe", "sess-old", "Done before.");
const resumedRequest = request({
  conversationHistory: [...history, { role: "user", content: "Fix the bug" }, { role: "assistant", content: "Done before." }],
  nativeSessions: [reference],
});
const staleRequest = request({ conversationHistory: history, nativeSessions: [{ ...reference, transcriptHash: "stale" }] });

const configuredDescriptor = {
  id: "dev",
  modelId: "dev",
  label: "Devstral",
  description: "devstral-2512 via mistral",
  defaultReasoningLevel: null,
  supportedReasoningLevels: null,
  available: true,
  mistralExecutionClass: "native-vibe",
  executionVerified: false,
  source: "config",
  raw: {
    configuration: { name: "devstral-2512", alias: "dev", provider: "mistral", temperature: 0.2 },
    name: "devstral-2512",
    alias: "dev",
    provider: "mistral",
    displayName: "Devstral",
    thinking: "off",
    thinkingLevels: ["off", "high"],
    supportsImages: false,
    maxContextLength: 256000,
  },
};

interface Scenario {
  name: string;
  request: Record<string, unknown>;
  env?: Record<string, string>;
  headless: { attempts: { stdout?: string[]; stderr?: string; exit?: number }[] };
  acp?: Record<string, unknown>;
  session?: string | null;
  /** The workspace is a trusted project. */
  trusted?: boolean;
}
const scenarios: Scenario[] = [
  { name: "headless-success", request: request({}), headless: { attempts: [{ stdout: STREAM_OK }] } },
  { name: "headless-full-auto-history", request: request({ conversationHistory: history }, "full-auto"), headless: { attempts: [{ stdout: ["Plain answer\n"] }] }, session: "found-session" },
  { name: "plan-turn", request: request({ runIntent: "plan" }), headless: { attempts: [{ stdout: PLAN_STREAM }] } },
  { name: "read-only-turn", request: request({}, "suggest"), headless: { attempts: [{ stdout: [line({ role: "assistant", content: "Read only." })] }] } },
  { name: "resume", request: resumedRequest, headless: { attempts: [{ stdout: [line({ role: "user", content: "Fix the bug" }), line({ role: "assistant", content: "Resumed." })] }] } },
  { name: "stale-native-state", request: staleRequest, headless: { attempts: [{ stdout: [line({ role: "assistant", content: "Fresh." })] }] } },
  { name: "resume-missing-session", request: resumedRequest, headless: { attempts: [{ stderr: "Error: session sess-old not found\n", exit: 1 }, { stdout: [line({ role: "assistant", content: "Fresh after retry." })] }] } },
  { name: "unknown-agent-option", request: request({}), headless: { attempts: [{ stderr: "vibe: error: unrecognized arguments: --agent accept-edits\n", exit: 2 }, { stdout: [line({ role: "assistant", content: "Default agent." })] }] } },
  { name: "legacy-plan-agent", request: request({}, "suggest"), headless: { attempts: [{ stderr: "Agent 'ask' not found\n", exit: 1 }, { stdout: [line({ role: "assistant", content: "Legacy plan." })] }] } },
  { name: "read-only-unsupported", request: request({ runIntent: "plan" }), headless: { attempts: [{ stderr: "unrecognized arguments: --enabled-tools read_file\n", exit: 2 }] } },
  { name: "auth-failure", request: request({}), env: { MISTRAL_API_KEY: "sk-live-secret" }, headless: { attempts: [{ stderr: "Error: 401 Unauthorized (check your API key)\n", exit: 1 }] } },
  { name: "generic-failure", request: request({}), headless: { attempts: [{ stdout: ["partial\n"], stderr: "  boom  \n", exit: 7 }] } },
  { name: "malformed-stream", request: request({}), headless: { attempts: [{ stdout: [line({ role: "assistant", content: "x" }), "{broken\n"] }] } },
  {
    name: "routed-model",
    request: request({ route: { providerId: "mistral", modelId: "dev", backendKind: "mistral-vibe-cli-auth", reasoning: "high" }, modelDescriptor: configuredDescriptor, providerConfig: { baseUrl: "https://proxy.example/" } }),
    env: { MISTRAL_API_KEY: "sk-route-secret" },
    headless: { attempts: [{ stdout: [line({ role: "assistant", content: "Routed." })] }] },
  },
  { name: "unknown-model", request: request({ route: { providerId: "mistral", modelId: "nope", backendKind: "mistral-vibe-cli-auth" } }), headless: { attempts: [{}] } },
  { name: "acp-permission", request: request({ approvalSurface: "interactive" }), headless: { attempts: [{}] }, acp: { permission: true } },
  { name: "acp-smart-approve", request: request({ approvalSurface: "interactive", conversationHistory: history }, "full-auto"), headless: { attempts: [{}] }, acp: { stopReason: "max_tokens" } },
  { name: "acp-resume", request: { ...resumedRequest, approvalSurface: "interactive" }, headless: { attempts: [{}] }, acp: { loadSession: true } },
  { name: "acp-resume-fails", request: { ...resumedRequest, approvalSurface: "interactive" }, headless: { attempts: [{}] }, acp: { loadSession: true, loadFails: true } },
  { name: "acp-exits-early", request: request({ approvalSurface: "interactive" }), headless: { attempts: [{ stdout: [line({ role: "assistant", content: "Headless fallback." })] }] }, acp: { exitEarly: "vibe-acp: cannot start\n" } },
  { name: "acp-session-error", request: request({ approvalSurface: "interactive" }), headless: { attempts: [{}] }, acp: { newFails: "No API key configured" } },
  { name: "acp-session-failure", request: request({ approvalSurface: "interactive" }), headless: { attempts: [{ stdout: [line({ role: "assistant", content: "After fallback." })] }] }, acp: { newFails: "Internal error" } },
  { name: "acp-cancelled-turn", request: request({ approvalSurface: "interactive" }), headless: { attempts: [{}] }, acp: { stopReason: "cancelled" } },
  { name: "acp-plan-stays-headless", request: request({ approvalSurface: "interactive", runIntent: "plan" }), headless: { attempts: [{ stdout: PLAN_STREAM }] }, acp: {} },
  // `--trust` only when the run can write and the user trusted the project.
  { name: "trusted-project-can-write", request: request({}), headless: { attempts: [{ stdout: STREAM_OK }] }, trusted: true },
  { name: "trusted-project-read-only", request: request({}, "suggest"), headless: { attempts: [{ stdout: [line({ role: "assistant", content: "Read only." })] }] }, trusted: true },
  { name: "trusted-project-plan-turn", request: request({ runIntent: "plan" }), headless: { attempts: [{ stdout: PLAN_STREAM }] }, trusted: true },
];

function envDiff(child: Record<string, string>, base: Record<string, string>) {
  const added: Record<string, string> = {};
  for (const [key, value] of Object.entries(child)) {
    if (key.startsWith("__CF")) continue;
    if (base[key] !== value) added[key] = value;
  }
  const removed = Object.keys(base).filter((key) => !(key in child)).sort();
  return { added, removed };
}

function normalize(value: unknown, ws: string): unknown {
  return JSON.parse(
    JSON.stringify(value, (key, item) =>
      (key === "startedAt" || key === "completedAt") && typeof item === "number" ? 0 : item,
    ).split(ws).join("<ws>"),
  );
}

const results: unknown[] = [];
for (const [index, scenario] of scenarios.entries()) {
  const ws = join(root, `ws-${index}`);
  mkdirSync(ws, { recursive: true });
  const vibeHome = join(root, `vibe-home-${index}`);
  mkdirSync(vibeHome, { recursive: true });
  const fakeDir = join(root, `fake-${index}`);
  const headless = writeFake(join(fakeDir, "headless"), "vibe", HEADLESS_BODY, scenario.headless);
  const acpFake = writeFake(join(fakeDir, "acp"), "vibe-acp", ACP_BODY, scenario.acp ?? {});
  const base: Record<string, string> = {
    PATH: process.env.PATH ?? "",
    HOME: join(root, "home"),
    VIBE_HOME: vibeHome,
    ...(scenario.acp ? { VIBE_ACP_EXECUTABLE: acpFake.path } : {}),
    ...(scenario.env ?? {}),
  };
  const events: unknown[] = [];
  let stopped: Promise<void> | undefined;
  const req = JSON.parse(JSON.stringify(scenario.request).split("<ws>").join(ws));
  if (scenario.trusted) trustStore.setProjectTrust(ws, true);
  vibe.runMistralVibe(
    req,
    {
      onRunControl: (control: { stopped: Promise<void> }) => {
        stopped = control.stopped;
      },
      onProgress: (update: unknown) => events.push(["progress", update]),
      onToolActivity: (activity: unknown) => events.push(["tool", activity]),
      onAssistantDelta: (delta: string) => events.push(["delta", delta]),
      onFinalAnswerObserved: (text: string) => events.push(["final", text]),
      onNativeSession: (session: unknown) => events.push(["native", session]),
      onResponse: (text: string) => events.push(["response", text]),
      onError: (message: string, raw?: string, failure?: unknown) => events.push(["error", { message, raw: raw ?? null, failure: failure ?? null }]),
      onToolApproval: async (approval: Record<string, unknown>) => {
        const { requestId: _requestId, ...rest } = approval;
        events.push(["approval", rest]);
        return "allow-once";
      },
    },
    {
      env: base,
      resolveExecutable: async () => headless.path,
      findSessionImpl: async () => scenario.session ?? null,
    },
  );
  await stopped;
  const { readFileSync } = await import("node:fs");
  const read = (path: string) =>
    readFileSync(path, "utf8")
      .split("\n")
      .filter(Boolean)
      .map((text) => JSON.parse(text))
      .map((entry) => (entry.env ? { ...entry, env: envDiff(entry.env, base) } : entry));
  const launches = [...read(headless.log), ...read(acpFake.log)];
  const { PATH: _path, ...savedBase } = base;
  results.push(
    normalize(
      {
        name: scenario.name,
        request: scenario.request,
        baseEnv: Object.fromEntries(Object.entries(savedBase).filter(([key]) => !["HOME", "VIBE_HOME", "VIBE_ACP_EXECUTABLE"].includes(key))),
        headless: scenario.headless,
        acp: scenario.acp ?? null,
        session: scenario.session ?? null,
        trusted: scenario.trusted ?? false,
        launches: launches.map((entry) => JSON.parse(JSON.stringify(entry).split(vibeHome).join("<vibe-home>").split(join(root, "home")).join("<home>").split(acpFake.path).join("<acp>"))),
        events,
      },
      ws,
    ),
  );
}

writeGolden("core", "vibe_launch.json", { runtime: runtimeInfo(), headlessBody: HEADLESS_BODY, acpBody: ACP_BODY, scenarios: results });

/**
 * Goldens for the usage readers run end to end against fake provider tools:
 * - `codexUsage.ts`: a fake `codex app-server` answering, failing, refusing, stalling or
 *   printing what is not JSON;
 * - `claudeCodeUsage.ts`: a fake `claude` answering `auth status` and the stream-json control
 *   requests, with replies split across writes, CRLF lines, noise, errors and early exits;
 * - `antigravityUsage.ts`: the reference's own `agy` test fixture in every mode it has, and a
 *   fake `agy` whose replies the scenario gives.
 *
 * Fakes are assembled the way the test kit's `FakeExecutable` assembles them (`scenario`,
 * `logPath` and `log` first, then the source); the fixture is written as it is. A
 * cancellation happens before the read starts or when the fake has logged a given request,
 * never after a delay, so every outcome is fixed. Temporary paths become `<fake>` and
 * `<project>`, and log lines of fakes that run at the same time are sorted.
 */
process.env.TZ = "Asia/Kolkata";

import { chmodSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { isolate, load, oracle, runtimeInfo, writeGolden } from "../lib.ts";

const isolatedRoot = isolate();
const PROJECT = join(isolatedRoot, "project");
// The Codex reader starts its server in the current folder.
process.chdir(PROJECT);

const { codexUsageAdapter } = await load("src/core/usage/codexUsage.ts");
const { claudeCodeUsageAdapter } = await load("src/core/usage/claudeCodeUsage.ts");
const { antigravityUsageAdapter } = await load("src/core/usage/antigravityUsage.ts");
const { FAKE_STDIO_READER } = await load("src/test/fakeExecutable.ts");

const NOW = Date.parse("2026-10-09T12:00:00Z");
const IN_2H = NOW / 1000 + 2 * 3600;
const IN_5D = NOW / 1000 + 5 * 86400;

// ── Fake tools ───────────────────────────────────────────────────────────────────────────────

const CODEX = `${FAKE_STDIO_READER}
log({ argv: process.argv.slice(2), cwd: process.cwd() });
if (process.argv[2] !== "app-server") { process.exit(3); }
if (scenario.exitAtStart) { process.stderr.write(scenario.exitAtStart.stderr); process.exit(scenario.exitAtStart.code); }
if (scenario.stall) { setInterval(() => {}, 1000); }
onLine((message) => {
  log({ method: message.method, params: message.params });
  if (scenario.stall || scenario.stallOn === message.method) { setInterval(() => {}, 1000); return; }
  if (scenario.garbage && message.method !== "initialize") { process.stdout.write("not json\\n"); return; }
  send({ method: "configWarning", params: {} });
  send({ id: message.id, method: "item/commandExecution/requestApproval", params: {} });
  if (message.method === "initialize") send({ id: message.id, result: { userAgent: "fake" } });
  else if (message.method === "account/read") {
    if (scenario.exitOnAccount) { process.stderr.write(scenario.exitOnAccount); process.exit(2); }
    if ("accountError" in scenario) send({ id: message.id, error: scenario.accountError });
    else if ("account" in scenario) send({ id: message.id, result: scenario.account });
    else send({ id: message.id });
  } else if (message.method === "account/rateLimits/read") {
    if ("rateLimitError" in scenario) send({ id: message.id, error: scenario.rateLimitError });
    else if ("rateLimits" in scenario) send({ id: message.id, result: scenario.rateLimits });
    else send({ id: message.id });
  } else send({ id: message.id, error: { message: "unexpected " + message.method } });
});
`;

const CLAUDE = `${FAKE_STDIO_READER}
const args = process.argv.slice(2);
if (args[0] === "auth" && args[1] === "status") {
  log({ auth: args, cwd: process.cwd() });
  const auth = scenario.auth;
  if (auth.stall) { setInterval(() => {}, 1000); }
  else {
    if (auth.stdout !== undefined) process.stdout.write(auth.stdout);
    else console.log(JSON.stringify(auth.json));
    if (auth.stderr) process.stderr.write(auth.stderr);
    process.exitCode = auth.code ?? (auth.json && auth.json.loggedIn ? 0 : 1);
  }
} else {
  log({ args, cwd: process.cwd() });
  if (scenario.hostExit) {
    process.stderr.write(scenario.hostExit.stderr);
    process.exit(scenario.hostExit.code);
  }
  if (scenario.stall) setInterval(() => {}, 1000);
  send({ type: "system", subtype: "init", session_id: "s" });
  const write = (text) => {
    if (!scenario.split) return process.stdout.write(text);
    const data = Buffer.from(text);
    const at = Math.max(1, data.indexOf(Buffer.from("👍")) + 2);
    process.stdout.write(data.subarray(0, at));
    setTimeout(() => process.stdout.write(data.subarray(at)), 10);
  };
  onLine((message) => {
    log({ stdin: message });
    if (scenario.stall) return;
    if (message.type !== "control_request") return;
    const reply = (body) => write(JSON.stringify({ type: "control_response", response: { request_id: message.request_id, ...body } }) + (scenario.crlf ? "\\r\\n" : "\\n"));
    if (scenario.noise) {
      process.stdout.write("not json\\n\\n  \\n");
      send({ type: "control_response", response: { request_id: "other", subtype: "success", response: { rate_limits_available: true } } });
      send({ type: "control_response", response: "ubume-usage" });
      send({ type: "control_request", request_id: "ubume-usage", request: { subtype: "get_usage" } });
      send(["control_response"]);
      send({ type: "assistant", message: { content: [] } });
    }
    if (message.request.subtype === "initialize") {
      if ("initError" in scenario) reply({ subtype: "error", error: scenario.initError });
      else reply({ subtype: "success", response: {} });
    } else if (message.request.subtype === "get_usage") {
      if (scenario.stallOnUsage) return;
      if (scenario.usageExit) { process.stderr.write(scenario.usageExit.stderr); process.exit(scenario.usageExit.code); }
      if ("usageSubtype" in scenario) reply({ subtype: scenario.usageSubtype, error: scenario.usageError });
      else if ("usageError" in scenario) reply({ subtype: "error", error: scenario.usageError });
      else if ("usage" in scenario) reply({ subtype: "success", response: scenario.usage });
      else reply({ subtype: "success" });
    }
  });
  process.stdin.on("end", () => process.exit(scenario.endCode ?? 0));
}
`;

/** An \`agy\` that answers each print-mode command as the scenario says. */
const AGY = `
const args = process.argv.slice(2);
log({ args, cwd: process.cwd() });
const answer = scenario[(args[1] ?? "").slice(1)] ?? {};
if (answer.stall) setInterval(() => {}, 1000);
else {
  if (answer.stdout !== undefined) process.stdout.write(answer.stdout);
  if (answer.stderr !== undefined) process.stderr.write(answer.stderr);
  if (answer.signal) process.kill(process.pid, answer.signal);
  process.exitCode = answer.code ?? 0;
}
`;

const FIXTURE = readFileSync(oracle("src/test/fixtures/antigravityProvider.mjs"), "utf8");

const sources: Record<string, string> = { codex: CODEX, claude: CLAUDE, agy: AGY, fixture: FIXTURE };

interface Fake {
  path: string;
  root: string;
  logPath: string;
  readLog(): unknown[];
}

/** Writes a fake tool called `name`, assembled as the test kit assembles one. */
function createFake(name: string, source: string, scenario: unknown): Fake {
  const root = realpathSync(mkdtempSync(join(tmpdir(), `ubume-fake-${name}-`)));
  const path = join(root, name);
  const logPath = join(root, "log.jsonl");
  writeFileSync(logPath, "");
  const text =
    source === FIXTURE
      ? FIXTURE
      : [
          "#!/usr/bin/env node",
          `const scenario = ${JSON.stringify(scenario)};`,
          `const logPath = ${JSON.stringify(logPath)};`,
          'const log = (entry) => require("node:fs").appendFileSync(logPath, JSON.stringify(entry) + "\\n");',
          source,
        ].join("\n");
  writeFileSync(path, text);
  chmodSync(path, 0o700);
  return {
    path,
    root,
    logPath,
    readLog: () =>
      readFileSync(logPath, "utf8")
        .split("\n")
        .filter(Boolean)
        .map((line) => JSON.parse(line)),
  };
}

/** `value` with the fake's folder as `<fake>` and the project as `<project>`. */
function placeholders(value: unknown, fake: Fake): unknown {
  if (typeof value === "string") return value.split(fake.root).join("<fake>").split(PROJECT).join("<project>");
  if (Array.isArray(value)) return value.map((item) => placeholders(item, fake));
  if (value && typeof value === "object") {
    return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, placeholders(item, fake)]));
  }
  return value;
}

// ── Cases ────────────────────────────────────────────────────────────────────────────────────

type Abort = null | "before" | "rateLimitsSent" | "usageSent" | "bothStarted" | "authStarted";

interface Case {
  adapter: "codex" | "claude" | "antigravity";
  name: string;
  source: string;
  scenario?: unknown;
  /** The configured executable: the fake, a missing file in its folder, or a bare name. */
  executable?: "fake" | "missing" | string;
  /** Variables set for the read; `<log>` is the fake's log file. */
  env?: Record<string, string>;
  googleMigrationRequired?: boolean;
  abort?: Abort;
  /** Log lines come from processes that run at the same time. */
  sortLog?: boolean;
}

function rateLimitSnapshot(overrides: Record<string, unknown> = {}) {
  return {
    limitId: "codex",
    limitName: null,
    primary: { usedPercent: 12, windowDurationMins: 300, resetsAt: IN_2H },
    secondary: { usedPercent: 48, windowDurationMins: 10080, resetsAt: IN_5D },
    credits: { hasCredits: false, unlimited: false, balance: "0" },
    planType: "plus",
    rateLimitReachedType: null,
    spendControlReached: false,
    ...overrides,
  };
}
const CHATGPT_ACCOUNT = {
  account: { type: "chatgpt", email: "dev@example.com", planType: "plus" },
  requiresOpenaiAuth: true,
  workspaceRouting: { chatgptAccountId: "acct-should-not-surface" },
};
const OK_LIMITS = { ordinaryUsageAllowed: true, rateLimits: rateLimitSnapshot() };

const codexCases: Case[] = [
  { name: "subscription with two windows", scenario: { account: CHATGPT_ACCOUNT, rateLimits: OK_LIMITS } },
  { name: "rate-limit read refused", scenario: { account: CHATGPT_ACCOUNT, rateLimitError: { code: -32000, message: "usage endpoint returned 429" } } },
  { name: "rate-limit error without a message", scenario: { account: CHATGPT_ACCOUNT, rateLimitError: { code: -32000 } } },
  { name: "rate-limit error as text", scenario: { account: CHATGPT_ACCOUNT, rateLimitError: "plain failure" } },
  { name: "account read refused", scenario: { accountError: { code: -32600, message: "account unavailable" }, rateLimits: OK_LIMITS } },
  { name: "account read without a result", scenario: { rateLimits: OK_LIMITS } },
  { name: "output that is not JSON", scenario: { garbage: true } },
  { name: "API key", scenario: { account: { account: { type: "apiKey" }, requiresOpenaiAuth: true }, rateLimits: OK_LIMITS } },
  { name: "signed out", scenario: { account: { account: null, requiresOpenaiAuth: true }, rateLimitError: { message: "unauthorized" } } },
  { name: "another sign-in method", scenario: { account: { account: { type: "amazonBedrock" } }, rateLimits: OK_LIMITS } },
  { name: "rate limits in an unknown shape", scenario: { account: CHATGPT_ACCOUNT, rateLimits: { unexpected: true } } },
  { name: "rate limits without a result", scenario: { account: CHATGPT_ACCOUNT } },
  {
    name: "several metered buckets",
    scenario: {
      account: { account: { type: "chatgpt", email: "team@example.com" } },
      rateLimits: {
        ordinaryUsageAllowed: false,
        rateLimitsByLimitId: {
          codex: rateLimitSnapshot({ planType: "team", rateLimitReachedType: "workspace_owner_credits_depleted" }),
          codex_other: rateLimitSnapshot({
            limitId: "codex_other",
            limitName: "GPT-5 Pro",
            primary: { usedPercent: 100, windowDurationMins: 300, resetsAt: IN_2H },
            secondary: null,
            spendControlReached: true,
            credits: { unlimited: true },
          }),
          "7": rateLimitSnapshot({ primary: { usedPercent: null, windowDurationMins: 0, resetsAt: "garbage" }, secondary: { usedPercent: 3.5 } }),
        },
      },
    },
  },
  { name: "no windows", scenario: { account: CHATGPT_ACCOUNT, rateLimits: { rateLimits: { limitId: "codex", credits: { hasCredits: true } } } } },
  { name: "server exits at once with stderr", scenario: { exitAtStart: { code: 1, stderr: "not logged in" } } },
  { name: "server exits at once silently", scenario: { exitAtStart: { code: 0, stderr: "" } } },
  { name: "server exits while reading the account", scenario: { exitOnAccount: "token refresh failed\nsecond line" } },
  { name: "missing executable", scenario: {}, executable: "missing" },
  { name: "bare name that is not installed", scenario: {}, executable: "ubume-test-no-such-codex" },
  { name: "cancelled before the read", scenario: { account: CHATGPT_ACCOUNT, rateLimits: OK_LIMITS }, abort: "before" },
  { name: "cancelled during the rate-limit read", scenario: { account: CHATGPT_ACCOUNT, stallOn: "account/rateLimits/read" }, abort: "rateLimitsSent" },
].map((item) => ({ ...item, adapter: "codex" as const, source: "codex" }));

function usageReply(rateLimits: Record<string, unknown> | null, extra: Record<string, unknown> = {}) {
  return {
    session: { total_cost_usd: 0, total_api_duration_ms: 0, model_usage: {} },
    subscription_type: "max",
    rate_limits_available: rateLimits !== null,
    rate_limits: rateLimits,
    behaviors: null,
    ...extra,
  };
}
const WINDOWS = {
  five_hour: { utilization: 62, resets_at: "2026-10-09T14:15:00+00:00" },
  seven_day: { utilization: 35, resets_at: "2026-10-11T14:00:00+00:00" },
  seven_day_opus: null,
  seven_day_sonnet: { utilization: 100, resets_at: "2026-10-11T14:00:00+00:00" },
  model_scoped: [{ display_name: "Fable 👍", utilization: 18, resets_at: "2026-10-12T09:00:00Z" }],
  extra_usage: { is_enabled: true, monthly_limit: 5000, used_credits: 120, utilization: 2.4 },
  iguana_necktie: { utilization: 0, limit_dollars: 100 },
};
const SIGNED_IN = { json: { loggedIn: true, authMethod: "claude.ai", email: "dev@example.com", subscriptionType: "pro" } };

const claudeCases: Case[] = [
  { name: "subscription windows", scenario: { auth: SIGNED_IN, usage: usageReply(WINDOWS, { subscription_type: "pro" }) } },
  { name: "reply split inside a character", scenario: { auth: SIGNED_IN, usage: usageReply(WINDOWS), split: true } },
  { name: "CRLF lines and noise", scenario: { auth: SIGNED_IN, usage: usageReply(WINDOWS), crlf: true, noise: true } },
  { name: "signed out", scenario: { auth: { json: { loggedIn: false } } } },
  { name: "signed out without JSON", scenario: { auth: { stdout: "Not logged in\n", code: 1 } } },
  { name: "auth status not JSON, exit 0", scenario: { auth: { stdout: "Logged in as someone\n", code: 0 }, usage: usageReply(WINDOWS) } },
  { name: "auth status not JSON, exit 2", scenario: { auth: { stdout: "", stderr: "boom", code: 2 }, usage: usageReply(WINDOWS) } },
  { name: "auth status exits 1 with JSON saying signed in", scenario: { auth: { json: { loggedIn: true, authMethod: "claude.ai" }, code: 1 }, usage: usageReply(WINDOWS) } },
  { name: "get_usage not supported", scenario: { auth: { json: { loggedIn: true, authMethod: "claude.ai" } }, usageError: "get_usage is not supported in this context" } },
  { name: "invalid subtype", scenario: { auth: SIGNED_IN, usageError: "Invalid control request subtype: get_usage" } },
  { name: "invalid subtype across lines", scenario: { auth: SIGNED_IN, usageError: "invalid\nsubtype" } },
  { name: "usage request failed", scenario: { auth: { json: { loggedIn: true, authMethod: "claude.ai" } }, usageError: "usage endpoint returned 429" } },
  { name: "usage error without text", scenario: { auth: SIGNED_IN, usageError: null } },
  { name: "usage error with odd subtype", scenario: { auth: SIGNED_IN, usageSubtype: "failure", usageError: "\u001b[31mrate limited\u001b[0m" } },
  { name: "initialize failed", scenario: { auth: SIGNED_IN, initError: "stream closed" } },
  { name: "initialize failed without text", scenario: { auth: SIGNED_IN, initError: 42 } },
  { name: "success without a response", scenario: { auth: SIGNED_IN } },
  { name: "success with a list", scenario: { auth: SIGNED_IN, usage: [1, 2] } },
  { name: "API key login", scenario: { auth: { json: { loggedIn: true, authMethod: "apiKey" } }, usage: usageReply(null, { subscription_type: null }) } },
  { name: "schema drift", scenario: { auth: SIGNED_IN, usage: usageReply({ renamed_window: { pct: 40 } }) } },
  { name: "schema drift with extra usage", scenario: { auth: SIGNED_IN, usage: usageReply({ extra_usage: { is_enabled: false } }) } },
  { name: "host exits before answering, with stderr", scenario: { auth: SIGNED_IN, hostExit: { code: 1, stderr: "Error: --tools is not a known option\nusage: claude" } } },
  { name: "host exits before answering, silently", scenario: { auth: SIGNED_IN, hostExit: { code: 3, stderr: "" } } },
  { name: "host exits on get_usage", scenario: { auth: SIGNED_IN, usageExit: { code: 0, stderr: "" } } },
  { name: "missing executable", scenario: {}, executable: "missing" },
  { name: "bare name that is not installed", scenario: {}, executable: "ubume-test-no-such-claude" },
  { name: "cancelled before the read", scenario: { auth: SIGNED_IN, usage: usageReply(WINDOWS) }, abort: "before" },
  { name: "cancelled during auth status", scenario: { auth: { stall: true } }, abort: "authStarted" },
  { name: "cancelled while the host stalls", scenario: { auth: SIGNED_IN, stallOnUsage: true }, abort: "usageSent" },
].map((item) => ({ ...item, adapter: "claude" as const, source: "claude" }));

const agyReply = (body: Record<string, unknown>) =>
  `${JSON.stringify({ conversation_id: "", status: "SUCCESS", num_turns: 0, usage: { input_tokens: 0, output_tokens: 0, total_tokens: 0 }, ...body })}\n`;
const USAGE_DATA = {
  description: "Within each group, models share a weekly limit and a 5-hour limit.",
  groups: [
    {
      name: "Gemini Models",
      buckets: [
        { id: "gemini-weekly", name: "Weekly Limit Remaining", window: "weekly", remaining_fraction: 0.75, reset_time: "2026-10-16T08:00:00Z" },
        { id: "gemini-5h", name: "Five Hour Limit Remaining", window: "5h", remaining_fraction: 0.25, reset_time: "2026-10-09T14:00:00" },
      ],
    },
  ],
};
const USAGE_OK = { stdout: agyReply({ command: { name: "usage", data: USAGE_DATA } }) };
const CREDITS_OK = { stdout: agyReply({ command: { name: "credits", data: { remaining_credits: 1234567.5, upgrade_uri: "https://antigravity.google/g1-upgrade" } } }) };

const agyCases: Case[] = [
  ...["ok", "auth", "no-quota", "turns", "garbage", "credits-fail"].map((mode) => ({
    name: `fixture: ${mode}`,
    source: "fixture",
    env: { UBUME_TEST_AGY_USAGE: mode, UBUME_TEST_AGY_LOG: "<log>" },
    sortLog: true,
  })),
  {
    name: "fixture: legacy Google record",
    source: "fixture",
    env: { UBUME_TEST_AGY_USAGE: "ok", UBUME_TEST_AGY_LOG: "<log>" },
    googleMigrationRequired: true,
  },
  { name: "all known with credits", source: "agy", scenario: { usage: USAGE_OK, credits: CREDITS_OK }, sortLog: true },
  { name: "credits that are not JSON", source: "agy", scenario: { usage: USAGE_OK, credits: { stdout: "250 credits\n" } }, sortLog: true },
  { name: "credits for another command", source: "agy", scenario: { usage: USAGE_OK, credits: USAGE_OK }, sortLog: true },
  {
    name: "credits that are negative with an unsafe link",
    source: "agy",
    scenario: { usage: USAGE_OK, credits: { stdout: agyReply({ command: { name: "credits", data: { remaining_credits: -1, upgrade_uri: "http://x" } } }) } },
    sortLog: true,
  },
  { name: "usage status error with a response", source: "agy", scenario: { usage: { stdout: agyReply({ status: "ERROR", response: "quota service unavailable" }) }, credits: CREDITS_OK }, sortLog: true },
  { name: "usage status error naming a sign-in", source: "agy", scenario: { usage: { stdout: agyReply({ status: "UNAUTHENTICATED", error: "Please log in again" }) } }, sortLog: true },
  { name: "usage status without detail", source: "agy", scenario: { usage: { stdout: agyReply({ status: null }) } }, sortLog: true },
  { name: "usage empty", source: "agy", scenario: { usage: { stdout: "" } }, sortLog: true },
  { name: "usage not JSON with a 401 on stderr", source: "agy", scenario: { usage: { stdout: "oops", stderr: "HTTP 401" } }, sortLog: true },
  { name: "usage exits 1 silently", source: "agy", scenario: { usage: { code: 1 } }, sortLog: true },
  { name: "usage exits 1 with a missing-file message", source: "agy", scenario: { usage: { code: 1, stderr: "\u001b[31mError:\u001b[0m config not found\nmore" } }, sortLog: true },
  { name: "usage killed by a signal", source: "agy", scenario: { usage: { signal: "SIGTERM" } }, sortLog: true },
  { name: "usage with valid JSON but exit 3", source: "agy", scenario: { usage: { ...USAGE_OK, code: 3, stderr: "warning: deprecated" } }, sortLog: true },
  { name: "usage with no buckets", source: "agy", scenario: { usage: { stdout: agyReply({ command: { name: "usage", data: { groups: [] } } }) }, credits: CREDITS_OK }, sortLog: true },
  { name: "usage ran a turn", source: "agy", scenario: { usage: { stdout: agyReply({ num_turns: 2, response: "Sure!" }) } }, sortLog: true },
  { name: "missing executable", source: "agy", scenario: {}, executable: "missing" },
  { name: "bare name that is not installed", source: "agy", scenario: {}, executable: "ubume-test-no-such-agy" },
  { name: "the removed Gemini CLI", source: "agy", scenario: {}, executable: "gemini" },
  { name: "cancelled before the read", source: "agy", scenario: { usage: USAGE_OK, credits: CREDITS_OK }, abort: "before", sortLog: true },
  { name: "cancelled while both stall", source: "agy", scenario: { usage: { stall: true }, credits: { stall: true } }, abort: "bothStarted", sortLog: true },
].map((item) => ({ ...item, adapter: "antigravity" as const }));

// ── Running ──────────────────────────────────────────────────────────────────────────────────

const adapters = { codex: codexUsageAdapter, claude: claudeCodeUsageAdapter, antigravity: antigravityUsageAdapter };
const routes = {
  codex: { providerId: "openai", modelId: "gpt", backendKind: "codex-cli-auth" },
  claude: { providerId: "anthropic", modelId: "sonnet", backendKind: "claude-code-auth" },
  antigravity: { providerId: "google", modelId: "gemini-3.1-pro", backendKind: "antigravity-cli-auth" },
};
const pathKeys = { codex: "codexCommandPath", claude: "claudeCommandPath", antigravity: "antigravityCommandPath" };

/** Whether the fake has logged what the cancellation waits for. */
function abortReady(abort: Abort, log: unknown[]): boolean {
  const entries = log as Array<Record<string, any>>;
  switch (abort) {
    case "rateLimitsSent":
      return entries.some((entry) => entry.method === "account/rateLimits/read");
    case "usageSent":
      return entries.some((entry) => entry.stdin?.request?.subtype === "get_usage");
    case "authStarted":
      return entries.some((entry) => entry.auth);
    case "bothStarted":
      return entries.length >= 2;
    default:
      return false;
  }
}

async function run(item: Case) {
  const fake = createFake(item.adapter === "codex" ? "codex" : item.adapter === "claude" ? "claude" : "agy", sources[item.source]!, item.scenario ?? {});
  const env = Object.fromEntries(Object.entries(item.env ?? {}).map(([key, value]) => [key, value === "<log>" ? fake.logPath : value]));
  const previous = Object.fromEntries(Object.keys(env).map((key) => [key, process.env[key]]));
  Object.assign(process.env, env);
  const executable =
    item.executable === undefined || item.executable === "fake"
      ? fake.path
      : item.executable === "missing"
        ? join(fake.root, "missing", fake.path.split("/").at(-1)!)
        : item.executable;
  const controller = new AbortController();
  if (item.abort === "before") controller.abort();
  let poll: ReturnType<typeof setInterval> | undefined;
  if (item.abort && item.abort !== "before") {
    poll = setInterval(() => {
      if (abortReady(item.abort!, fake.readLog())) {
        clearInterval(poll);
        controller.abort();
      }
    }, 5);
  }
  try {
    const context = {
      route: routes[item.adapter],
      providerConfig: { [pathKeys[item.adapter]]: executable },
      workspaceRoot: PROJECT,
      scopeKey: `${routes[item.adapter].providerId}|${routes[item.adapter].backendKind}|`,
      signal: controller.signal,
      now: () => NOW,
      ...(item.googleMigrationRequired ? { googleMigrationRequired: true } : {}),
    };
    const snapshot = await adapters[item.adapter].fetch(context);
    // Let a fake that is still writing its log finish.
    await new Promise((resolve) => setTimeout(resolve, 50));
    let log = fake.readLog();
    if (item.sortLog) log = log.map((entry) => JSON.stringify(entry)).sort().map((entry) => JSON.parse(entry));
    const { scenario: _scenario, ...rest } = item;
    return {
      ...rest,
      scenario: item.scenario ?? {},
      snapshot: placeholders(JSON.parse(JSON.stringify(snapshot)), fake),
      log: placeholders(log, fake),
    };
  } finally {
    if (poll) clearInterval(poll);
    for (const [key, value] of Object.entries(previous)) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
    rmSync(fake.root, { recursive: true, force: true });
  }
}

const results = [];
for (const item of [...codexCases, ...claudeCases, ...agyCases]) {
  results.push(await run(item));
}

writeGolden("core", "usage_adapters_fetch.json", {
  runtime: runtimeInfo(),
  offsetMinutes: 330,
  now: NOW,
  sources,
  cases: results,
});

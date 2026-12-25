/**
 * Goldens for the Anthropic runtime's direct Messages API route: what `anthropicRuntime.run`
 * sends (URL, method, headers, JSON body) and reports (progress, deltas, the answer or the
 * classified error) for a corpus of requests and server replies, plus the rate-limit
 * observation it records for /usage. Agent mode hands the run to the local harness, which is
 * replaced by a recorder that answers as the scenario says.
 *
 * `fetch` is replaced by a recorder answering with the scenario's reply; every base URL points
 * at `http://127.0.0.1:41999`, recorded as `<origin>`.
 */
import { mock, setSystemTime } from "bun:test";
import { int, isolate, load, oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

isolate();
const NOW = 1_765_543_210_000;
setSystemTime(new Date(NOW));
const ORIGIN = "http://127.0.0.1:41999";

type Harness = { kind: "answer"; text: string } | { kind: "fail"; message: string };
let harness: Harness = { kind: "answer", text: "Agent answer" };
let harnessCalls: unknown[] = [];
mock.module(oracle("src/core/providerRuntime/localHarness/lazyRuntime.ts"), () => ({
  runLocalHarness: async (request: Record<string, unknown>) => {
    harnessCalls.push({ route: request.route, localConfig: request.localConfig, prompt: request.prompt });
    if (harness.kind === "fail") throw new Error(harness.message);
    return harness.text;
  },
}));

const anthropic = await load("src/core/providerRuntime/anthropic.ts");
const limits = await load("src/core/usage/observedRateLimits.ts");
const normalize = await load("src/core/usage/normalize.ts");
const config = await load("src/config/runtimeConfig.ts");

const random = rng(20261216);
const chance = (probability: number) => random() < probability;
const mask = (data: unknown): unknown =>
  data === undefined ? null : JSON.parse(JSON.stringify(data).replaceAll(ORIGIN, "<origin>"));

// ── Replies ──────────────────────────────────────────────────────────────────────────────
interface Reply {
  status: number;
  body: string;
  headers?: Record<string, string>;
}
const json = (value: unknown, status = 200, headers?: Record<string, string>): Reply => ({ status, body: JSON.stringify(value), ...(headers ? { headers } : {}) });
const answer = (...texts: string[]) => json({ content: texts.map((text) => ({ type: "text", text })) });
const apiError = (status: number, type: string, message: string, headers?: Record<string, string>) =>
  json({ type: "error", error: { type, message } }, status, headers);
const LIMIT_HEADERS = {
  "anthropic-ratelimit-requests-limit": "50",
  "anthropic-ratelimit-requests-remaining": "49",
  "anthropic-ratelimit-requests-reset": "2026-10-09T12:01:00Z",
  "anthropic-ratelimit-tokens-limit": "80000",
  "anthropic-ratelimit-tokens-remaining": " 79000 ",
  "anthropic-ratelimit-input-tokens-limit": "abc",
  "anthropic-ratelimit-output-tokens-remaining": "-3",
};
const REPLIES: Reply[] = [
  answer("Hi from Claude."),
  answer("  Hel", "lo  "),
  answer(""),
  answer("   \n"),
  json({ content: [{ type: "tool_use", id: "t1", name: "x", input: {} }, { type: "text", text: "after tool" }] }),
  json({ content: [{ type: "text", text: 5 }, { type: "text" }, { type: "thinking", thinking: "hm" }] }),
  json({ content: [] }),
  json({}),
  json({ content: [1, "x", { type: "text", text: "kept" }] }),
  json(null),
  json([]),
  json("text"),
  json({ content: "x" }),
  json({ content: { type: "text", text: "object" } }),
  json({ content: [null, { type: "text", text: "after null" }] }),
  json({ content: [{ type: "text", text: "a" }, null] }),
  json({ content: [{ type: "text", text: "é 👋 中" }] }, 200, LIMIT_HEADERS),
  { status: 200, body: "<html>gateway</html>" },
  { status: 200, body: "" },
  { status: 200, body: "{\"content\":[" },
  apiError(400, "invalid_request_error", "max_tokens: 4096 > 1024, which is the maximum allowed"),
  apiError(400, "invalid_request_error", "messages: text content blocks must be non-empty"),
  apiError(401, "authentication_error", "invalid x-api-key"),
  apiError(403, "permission_error", "Your API key does not have permission to use the specified resource."),
  apiError(404, "not_found_error", "model: claude-sonnet-4-20250514"),
  apiError(413, "request_too_large", "Request exceeds the maximum allowed number of bytes."),
  apiError(429, "rate_limit_error", "slow down", { "retry-after": "7" }),
  apiError(429, "rate_limit_error", "slow down", { "retry-after": "Wed, 10 Dec 2025 12:41:00 GMT", ...LIMIT_HEADERS }),
  apiError(429, "rate_limit_error", "slow down", { "retry-after": "Fri, 12 Dec 2025 12:41:00 GMT" }),
  apiError(429, "rate_limit_error", "slow down", { "retry-after": "soon" }),
  apiError(429, "rate_limit_error", "slow down", { "retry-after": "2.5" }),
  apiError(429, "rate_limit_error", "slow down", { "retry-after": "0" }),
  apiError(500, "api_error", "Internal server error"),
  apiError(529, "overloaded_error", "Overloaded"),
  { status: 503, body: "upstream down" },
  { status: 502, body: "" },
  { status: 418, body: "{\"error\":\"teapot\"}" },
  { status: 400, body: "{\"error\":{\"message\":\"context window exceeded: prompt is too long\"}}" },
  { status: 401, body: "nope", headers: LIMIT_HEADERS },
];

// ── Requests ─────────────────────────────────────────────────────────────────────────────
const LEVELS = ["low", "medium", "high", "max"].map((id) => ({ id, label: id, description: null }));
const DESCRIPTORS: unknown[] = [
  undefined,
  { id: "claude-sonnet-4-20250514", modelId: "claude-sonnet-4-20250514", label: "Sonnet", description: null, reasoningControl: { kind: "levels", levels: LEVELS, default: "high", transport: "parameter" } },
  { id: "claude-sonnet-4-20250514", modelId: "claude-sonnet-4-20250514", label: "Sonnet", description: null, supportedReasoningLevels: LEVELS },
  { id: "claude-sonnet-4-20250514", modelId: "claude-sonnet-4-20250514", label: "Sonnet", description: null, reasoningControl: { kind: "unsupported" } },
];
const HISTORIES = [
  undefined,
  [],
  [
    { role: "user", content: "First question" },
    { role: "assistant", content: "First answer" },
  ],
];
const BASES = [ORIGIN, `${ORIGIN}/`, `${ORIGIN}/v1`, `${ORIGIN}/v1/`, `${ORIGIN}/proxy`, `${ORIGIN}/proxy/v1//`];

interface Scenario {
  name: string;
  overrides: Record<string, unknown>;
  env?: Record<string, string>;
  reply: Reply;
  harness?: Harness;
}

function overridesFor(): { overrides: Record<string, unknown>; env: Record<string, string> } {
  const env: Record<string, string> = {};
  const providerConfig: Record<string, unknown> = {};
  if (chance(0.7)) providerConfig.apiKey = pick(random, ["configured-key", "k"]);
  else env.ANTHROPIC_API_KEY = pick(random, ["env-key", "  padded-env-key  "]);
  if (chance(0.75)) providerConfig.baseUrl = pick(random, BASES);
  else env.ANTHROPIC_BASE_URL = pick(random, BASES);
  if (chance(0.2)) providerConfig.claudeCommandPath = "custom-claude";
  if (chance(0.15)) providerConfig.interactionMode = "chat";
  const overrides: Record<string, unknown> = {
    prompt: pick(random, ["Say hi.", "", "é 👋 中", "line one\nline two", "\"quoted\" <tag> \\ back"]),
    route: { providerId: "anthropic", modelId: pick(random, ["claude-sonnet-4-20250514", "sonnet", "claude-opus-4-8"]), backendKind: pick(random, ["anthropic-api-key", "claude-code-auth"]), ...(chance(0.8) ? { reasoning: pick(random, ["high", "max", "xhigh", "", " high "]) } : {}) },
    providerConfig,
  };
  const descriptor = pick(random, DESCRIPTORS);
  if (descriptor) overrides.modelDescriptor = descriptor;
  const history = pick(random, HISTORIES);
  if (history) overrides.conversationHistory = history;
  if (chance(0.3)) overrides.projectInstructions = pick(random, [null, { path: "AGENTS.md", content: "" }, { path: "CLAUDE.md", content: "Use tabs.\n" }]);
  return { overrides, env };
}

const scenarios: Scenario[] = [
  { name: "default request", overrides: { providerConfig: { apiKey: "test-anthropic-key", baseUrl: ORIGIN } }, reply: answer("Hi from Claude.") },
  { name: "environment key and base", overrides: {}, env: { ANTHROPIC_API_KEY: "env-key", ANTHROPIC_BASE_URL: `${ORIGIN}/v1/` }, reply: answer("Hi") },
  { name: "configured key wins over the environment", overrides: { providerConfig: { apiKey: "configured", baseUrl: ORIGIN } }, env: { ANTHROPIC_API_KEY: "env-key" }, reply: answer("Hi") },
  { name: "empty configured key uses the environment", overrides: { providerConfig: { apiKey: "", baseUrl: ORIGIN } }, env: { ANTHROPIC_API_KEY: "env-key" }, reply: answer("Hi") },
  { name: "effort sent when the descriptor lists it", overrides: { providerConfig: { apiKey: "k", baseUrl: ORIGIN }, modelDescriptor: DESCRIPTORS[1] }, reply: answer("Hi") },
  { name: "effort not sent from supported levels alone", overrides: { providerConfig: { apiKey: "k", baseUrl: ORIGIN }, modelDescriptor: DESCRIPTORS[2] }, reply: answer("Hi") },
  { name: "history and instructions", overrides: { providerConfig: { apiKey: "k", baseUrl: ORIGIN }, conversationHistory: HISTORIES[2], projectInstructions: { path: "CLAUDE.md", content: "Use tabs." } }, reply: answer("Hi") },
  { name: "agent mode", overrides: { providerConfig: { apiKey: "k", baseUrl: `${ORIGIN}/v1`, interactionMode: "agent" } }, reply: answer("unused"), harness: { kind: "answer", text: "Agent answer" } },
  { name: "agent mode with a proxy base", overrides: { providerConfig: { apiKey: "k", baseUrl: `${ORIGIN}/proxy/`, interactionMode: "agent", apiTimeoutMs: 5000 } }, env: { ANTHROPIC_API_KEY: "env" }, reply: answer("unused"), harness: { kind: "answer", text: "" } },
  { name: "agent mode failure", overrides: { providerConfig: { apiKey: "k", baseUrl: ORIGIN, interactionMode: "agent" } }, reply: answer("unused"), harness: { kind: "fail", message: "Harness failed: 429 rate_limit_error" } },
  { name: "agent mode with the environment key", overrides: { providerConfig: { baseUrl: ORIGIN, interactionMode: "agent" } }, env: { ANTHROPIC_API_KEY: "env-key" }, reply: answer("unused"), harness: { kind: "answer", text: "ok" } },
  ...REPLIES.map((reply, index) => ({ name: `reply ${index}`, overrides: { providerConfig: { apiKey: "k", baseUrl: ORIGIN } }, reply })),
];
for (let index = 0; index < 120; index++) {
  const { overrides, env } = overridesFor();
  scenarios.push({ name: `random ${index}`, overrides, env, reply: pick(random, REPLIES) });
}
for (let index = 0; index < 10; index++) {
  const { overrides, env } = overridesFor();
  (overrides.providerConfig as Record<string, unknown>).interactionMode = "agent";
  scenarios.push({ name: `random agent ${index}`, overrides, env, reply: answer("unused"), harness: chance(0.7) ? { kind: "answer", text: pick(random, ["Agent answer", " padded "]) } : { kind: "fail", message: pick(random, ["boom", "HTTP 401 invalid x-api-key"]) } });
}
void int;

function request(overrides: Record<string, unknown>) {
  return {
    prompt: "Say hi.",
    route: { providerId: "anthropic", modelId: "claude-sonnet-4-20250514", backendKind: "anthropic-api-key", reasoning: "high" },
    runtime: config.resolveRuntimeConfig(config.normalizeRuntimeConfig({})),
    workspaceRoot: "/project",
    projectInstructions: { path: "AGENTS.md", content: "Be brief." },
    ...overrides,
  };
}

const runs: unknown[] = [];
for (const scenario of scenarios) {
  for (const key of ["ANTHROPIC_API_KEY", "ANTHROPIC_BASE_URL"]) delete process.env[key];
  for (const [key, value] of Object.entries(scenario.env ?? {})) process.env[key] = value;
  anthropic.resetAnthropicRouteValidationCacheForTests();
  limits.resetObservedRateLimitsForTests();
  harness = scenario.harness ?? { kind: "answer", text: "Agent answer" };
  harnessCalls = [];
  const requests: unknown[] = [];
  globalThis.fetch = (async (input: unknown, init?: RequestInit) => {
    const headers = init?.headers as Record<string, string>;
    requests.push({ url: String(input), method: init?.method ?? null, headers, body: JSON.parse(String(init?.body)) });
    return new Response(scenario.reply.body, { status: scenario.reply.status, headers: scenario.reply.headers });
  }) as typeof fetch;
  const events: unknown[] = [];
  const req = request(scenario.overrides);
  await new Promise<void>((resolve) => {
    const done = () => setTimeout(resolve, 5);
    anthropic.anthropicRuntime.run(req, {
      onResponse: (text: string) => {
        events.push(["response", text]);
        done();
      },
      onError: (message: string, rawOutput?: string, failure?: unknown) => {
        events.push(["error", message, rawOutput ?? null, failure ?? null]);
        done();
      },
      onProgress: (update: { id: string; source?: string; text: string }) => events.push(["progress", update.id, update.source ?? null, update.text]),
      onAssistantDelta: (text: string) => events.push(["delta", text]),
      onFinalAnswerObserved: (text: string) => events.push(["final", text]),
    });
  });
  const scopeKey = normalize.buildUsageScopeKey({ providerId: "anthropic", backendKind: "anthropic-api-key" }, (scenario.overrides.providerConfig as object | undefined) ?? undefined);
  runs.push(mask({ scenario, requests, events, harnessCalls, scopeKey, observed: limits.getObservedRateLimits(scopeKey) ?? null }));
}
for (const key of ["ANTHROPIC_API_KEY", "ANTHROPIC_BASE_URL"]) delete process.env[key];

writeGolden("core", "claude_anthropic_api.json", { runtime: runtimeInfo(), now: NOW, runs });

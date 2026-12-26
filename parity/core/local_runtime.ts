/**
 * Goldens for `ubume_core::provider_runtime::local`: configuration resolution, and seeded
 * scenarios that drive one reference Local runtime through readiness checks, discovery
 * snapshots, shared validation, catalogue refreshes, route validation, diagnostics, agent
 * configuration and runs, against a scripted loopback server (`local_lib.ts`), followed by a
 * few directed scenarios for paths the seeded ones rarely reach.
 *
 * Every scenario starts from a reset runtime. Its environment always points LM Studio and
 * Unsloth at the scripted server or at a closed port, so no real local server is contacted.
 * `Date.now` is a scripted clock that steps can advance. The Harness is replaced by a script
 * that reports deltas and tool activity and then answers or fails; the configuration it was
 * handed is recorded. Browser tools are switched off so diagnostics do not depend on the
 * machine. Ports are written as `{PORT}` and `{CLOSED}`.
 */
import { mock } from "bun:test";
import { int, isolate, load, oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { type Route, report, startServer, unport } from "./local_lib.ts";

isolate();
process.env.UBUME_BROWSER_ENABLED = "0";
for (const key of ["UBUME_LOCAL_TIMEOUT_MS", "UBUME_BROWSER_MODE"]) delete process.env[key];

const START = 1_765_432_100_000;
let now = START;
Date.now = () => now;

interface HarnessScript {
  deltas: string[];
  tools: string[];
  outcome: { text: string } | { error: string };
}
let harnessScript: HarnessScript = { deltas: [], tools: [], outcome: { text: "" } };
let harnessSeen: unknown = null;
mock.module(oracle("src/core/providerRuntime/localHarness/lazyRuntime.ts"), () => ({
  runLocalHarness: async (
    request: { resolvedLocalAgentConfig?: unknown },
    handlers: Record<string, ((...args: unknown[]) => void) | undefined>,
  ) => {
    harnessSeen = request.resolvedLocalAgentConfig ?? null;
    for (const delta of harnessScript.deltas) handlers.onAssistantDelta?.(delta);
    harnessScript.tools.forEach((status, index) =>
      handlers.onToolActivity?.({
        id: `tool-${index}`,
        command: "ls",
        status,
        startedAt: now,
        ...(status === "running" ? {} : { completedAt: now }),
      }),
    );
    if ("error" in harnessScript.outcome) throw new Error(harnessScript.outcome.error);
    return harnessScript.outcome.text;
  },
  shutdownLocalHarness: async () => {},
  closeLocalHarnessSession: async () => {},
  isLocalHarnessRuntimeRequested: () => false,
}));

const local = await load("src/core/providerRuntime/local.ts");
const runtimeConfig = await load("src/config/runtimeConfig.ts");
const RUNTIME = runtimeConfig.resolveRuntimeConfig(runtimeConfig.normalizeRuntimeConfig({}));
const server = await startServer();
// A refused or malformed address now falls back to the backends' own defaults (LM Studio on
// localhost:1234, Unsloth on 127.0.0.1:8888). Send those to the closed port, so a run never
// reaches a real server of the machine it runs on.
const realFetch = globalThis.fetch;
globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
  const text = input instanceof Request ? input.url : String(input);
  const redirected = text
    .replace(/^http:\/\/localhost:1234(?=[/?#]|$)/, `http://127.0.0.1:${server.closedPort}`)
    .replace(/^http:\/\/127\.0\.0\.1:8888(?=[/?#]|$)/, `http://127.0.0.1:${server.closedPort}`);
  return realFetch(redirected === text ? input : redirected, init);
}) as typeof fetch;
const random = rng(90210);
const chance = (p: number) => random() < p;
const maybe = <T>(p: number, value: () => T): T | undefined => (chance(p) ? value() : undefined);

// ─── Configuration ──────────────────────────────────────────────────────────────────────────

const MODELS = [
  "qwen/qwen3-8b",
  "Qwen/Qwen3-8B",
  "google/gemma-3",
  "exact-instance",
  "download-key",
  "deepseek-r1-distill",
  "small",
  "Large-Model",
  "  ",
  "",
];
const ENV_URLS = ["http://127.0.0.1:8080/v1/", "  http://lm.test/v1  ", "", "https://cloud.example/v1"];
function modelSettings(): Record<string, unknown> | undefined {
  if (!chance(0.35)) return undefined;
  const models: Record<string, unknown> = {};
  for (let index = int(random, 1, 2); index > 0; index -= 1) {
    const entry: Record<string, unknown> = {};
    if (chance(0.5)) entry.contextLength = pick(random, [4096, 8192, 24576, 32768, 32769, 131072]);
    if (chance(0.3)) entry.maxOutputTokens = pick(random, [512, 2048, 16384]);
    if (chance(0.3)) entry.supportsToolCalls = chance(0.5);
    if (chance(0.2)) entry.supportsStreaming = chance(0.5);
    if (chance(0.2)) entry.supportsVision = chance(0.5);
    if (chance(0.3)) entry.supportsReasoningEffort = chance(0.7);
    models[pick(random, MODELS.slice(0, 8))] = entry;
  }
  return models;
}
function connection(urls: string[], keys: (string | undefined)[]): Record<string, unknown> {
  const value: Record<string, unknown> = {};
  const baseUrl = maybe(0.75, () => pick(random, urls));
  if (baseUrl !== undefined) value.baseUrl = baseUrl;
  const apiKey = pick(random, keys);
  if (apiKey !== undefined) value.apiKey = apiKey;
  for (const key of ["currentModel", "pinnedModel", "defaultModel"])
    if (chance(0.3)) value[key] = pick(random, MODELS);
  if (chance(0.15)) value.currentReasoning = "high";
  const models = modelSettings();
  if (models) value.models = models;
  return value;
}

const BASE = "http://127.0.0.1:{PORT}";
const LM_URLS = [
  `${BASE}/v1`,
  `${BASE}/v1`,
  `${BASE}/v1/`,
  `http://localhost:{PORT}/v1`,
  `http://[::1]:{PORT}/v1`,
  `${BASE}`,
  `http://127.0.0.1:{CLOSED}/v1`,
  "not a url",
  "  ",
];
const UNSLOTH_URLS = [`${BASE}/v1`, `${BASE}`, `http://localhost:{PORT}/v1/`, `http://127.0.0.1:{CLOSED}/v1`, "  "];
function override(): Record<string, unknown> {
  const backend = pick(random, [undefined, "lm-studio", "lm-studio", "unsloth"]);
  const value: Record<string, unknown> = connection(
    backend === "unsloth" ? UNSLOTH_URLS : LM_URLS,
    backend === "unsloth" ? [undefined, "", "unsloth-key", "unsloth-key"] : [undefined, "", "token", "  "],
  );
  if (backend !== undefined) value.localBackend = backend;
  if (chance(0.08)) value.enabled = false;
  if (chance(0.3)) value.type = "openai-compatible";
  if (chance(0.2)) value.interactionMode = pick(random, ["chat", "agent"]);
  if (chance(0.1)) value.deployment = pick(random, ["local", "remote"]);
  if (chance(0.3)) {
    const other = backend === "unsloth" ? "lm-studio" : "unsloth";
    value.backends = {
      [other]: connection(
        other === "unsloth" ? UNSLOTH_URLS : LM_URLS,
        other === "unsloth" ? ["", "unsloth-key"] : ["token", undefined],
      ),
    };
    if (chance(0.3) && backend) (value.backends as Record<string, unknown>)[backend] = connection(LM_URLS, ["own"]);
  }
  return value;
}

const configCases = [];
for (let index = 0; index < 300; index += 1) {
  const value = chance(0.15) ? null : override();
  const backend = pick(random, [undefined, "lm-studio", "unsloth"]);
  const env: Record<string, string> = {};
  for (const key of ["UBUME_LOCAL_BASE_URL", "OPENAI_BASE_URL", "OPENAI_API_BASE", "UNSLOTH_STUDIO_URL"])
    if (chance(0.3)) env[key] = pick(random, ENV_URLS);
  for (const key of ["UBUME_LOCAL_API_KEY", "OPENAI_API_KEY", "UNSLOTH_API_KEY"])
    if (chance(0.3)) env[key] = pick(random, ["env-key", "", "  spaced  "]);
  if (chance(0.3)) env.UBUME_LOCAL_MODEL = pick(random, MODELS);
  const output = local.resolveLocalProviderConfig(value, env, backend);
  configCases.push({ override: value, env, backend: backend ?? null, output });
}

// ─── Scripted server answers ────────────────────────────────────────────────────────────────

const json = (value: unknown, status = 200) => ({ status, contentType: "application/json", body: JSON.stringify(value) });
const text = (value: string, status = 200) => ({ status, contentType: "text/plain", body: value });
const LOADED = MODELS.slice(0, 8);

function v1Entry(): unknown {
  if (chance(0.08)) return pick(random, LOADED);
  const entry: Record<string, unknown> = { id: pick(random, chance(0.95) ? LOADED : MODELS), object: "model" };
  if (chance(0.3)) entry.owned_by = "organization_owner";
  if (chance(0.15)) entry.state = pick(random, ["loaded", "not-loaded"]);
  if (chance(0.2)) entry.max_context_length = pick(random, [32768, 131072]);
  if (chance(0.15)) entry.supports_tool_calls = chance(0.5);
  if (chance(0.1)) entry.capabilities = ["tool_use"];
  return entry;
}
function openAiModels(): Route {
  const roll = random();
  if (roll < 0.72) return json({ object: "list", data: Array.from({ length: int(random, 0, 4) }, v1Entry) });
  if (roll < 0.77) return json({ models: Array.from({ length: int(random, 0, 3) }, v1Entry) });
  if (roll < 0.82) return text(pick(random, ["not json{{{", "{\"data\":", "[1,2"]));
  if (roll < 0.85) return text("");
  if (roll < 0.95)
    return text(
      pick(random, [
        "Service unavailable",
        "\u001b[31mred failure\u001b[0m\r\nsecond line",
        "x".repeat(420),
        "   ",
        "model crashed: 💥 ünïcødé",
      ]),
      pick(random, [500, 503, 401, 404, 429]),
    );
  return { status: 200, body: "{\"data\":[", mode: "drop" };
}
function managementV1(): Route {
  const roll = random();
  if (roll < 0.5)
    return json({
      models: Array.from({ length: int(random, 0, 3) }, () => {
        const key = pick(random, LOADED);
        const instances = chance(0.75)
          ? Array.from({ length: int(random, 1, 2) }, () => ({
              id: chance(0.7) ? key : pick(random, LOADED),
              ...(chance(0.8) ? { config: { context_length: pick(random, [4096, 8192, 32768, 65536]) } } : {}),
            }))
          : [];
        return {
          type: chance(0.9) ? "llm" : "embedding",
          key,
          ...(chance(0.7) ? { max_context_length: pick(random, [32768, 131072, 262144]) } : {}),
          capabilities: {
            ...(chance(0.6) ? { trained_for_tool_use: chance(0.6) } : {}),
            ...(chance(0.4) ? { vision: chance(0.5) } : {}),
          },
          loaded_instances: instances,
        };
      }),
    });
  if (roll < 0.8) return { status: 404 };
  if (roll < 0.86) return text("", pick(random, [401, 403]));
  if (roll < 0.91) return text("oops", 500);
  if (roll < 0.96) return json({ object: "list", data: [{ id: "generic" }] });
  return text("not json");
}
function managementV0(): Route {
  const roll = random();
  if (roll < 0.55)
    return json({
      object: "list",
      data: Array.from({ length: int(random, 0, 3) }, () => ({
        id: pick(random, LOADED),
        object: "model",
        type: pick(random, ["llm", "vlm", "embeddings"]),
        publisher: "lmstudio-community",
        arch: pick(random, ["qwen3", "gemma3"]),
        compatibility_type: "gguf",
        quantization: pick(random, ["Q4_K_M", "Q8_0"]),
        state: pick(random, ["loaded", "loaded", "not-loaded"]),
        max_context_length: pick(random, [32768, 262144]),
        ...(chance(0.7) ? { loaded_context_length: pick(random, [4096, 32000, 64000]) } : {}),
        ...(chance(0.6) ? { capabilities: pick(random, [["tool_use"], [], ["vision", 5]]) } : {}),
      })),
    });
  if (roll < 0.9) return { status: 404 };
  if (roll < 0.95) return text("", 401);
  return text("broken", 500);
}
function unslothStatus(): Route {
  const roll = random();
  if (roll < 0.72) {
    const loaded = Array.from({ length: int(random, 0, 2) }, () => pick(random, LOADED));
    const status: Record<string, unknown> = {
      active_model: chance(0.8) ? (loaded[0] ?? pick(random, [null, "stale"])) : pick(random, LOADED),
    };
    if (chance(0.8)) status.loaded = loaded;
    if (chance(0.6)) status.serving = loaded;
    if (chance(0.7)) status.loading = chance(0.2) ? [pick(random, LOADED)] : [];
    if (chance(0.6)) status.context_length = pick(random, [8192, 24576, 131072]);
    if (chance(0.3)) status.max_context_length = 262144;
    if (chance(0.5)) status.supports_tools = chance(0.5);
    if (chance(0.3)) status.is_vision = chance(0.5);
    return json(status);
  }
  if (roll < 0.82) return { status: 404 };
  if (roll < 0.88) return json({ error: "rejected" }, pick(random, [401, 403]));
  if (roll < 0.93) return text("busy", 503);
  return json(pick(random, [{ active_model: 12 }, { loaded: "small" }, {}, []]));
}
function unslothCatalogue(): Route {
  if (chance(0.85))
    return json({
      data: Array.from({ length: int(random, 0, 3) }, () => ({ id: pick(random, LOADED), loaded: chance(0.7) })),
    });
  return text("", pick(random, [401, 500]));
}
function routes(): Record<string, Route> {
  return {
    "/v1/models": chance(0.5) ? openAiModels() : unslothCatalogue(),
    "/models": openAiModels(),
    "/api/v1/models": managementV1(),
    "/api/v0/models": managementV0(),
    "/api/inference/status": unslothStatus(),
  };
}

// ─── Scenarios ──────────────────────────────────────────────────────────────────────────────

const ENV_KEYS = [
  "UBUME_LOCAL_BASE_URL",
  "UBUME_LOCAL_API_KEY",
  "UBUME_LOCAL_MODEL",
  "OPENAI_BASE_URL",
  "OPENAI_API_BASE",
  "OPENAI_API_KEY",
  "UNSLOTH_API_KEY",
  "UNSLOTH_STUDIO_URL",
];
function scenarioEnv(): Record<string, string> {
  const env: Record<string, string> = {
    UBUME_LOCAL_BASE_URL: pick(random, [`${BASE}/v1`, `${BASE}/v1/`, `http://127.0.0.1:{CLOSED}/v1`]),
    UNSLOTH_STUDIO_URL: pick(random, [`${BASE}/v1`, `${BASE}`, `http://127.0.0.1:{CLOSED}`]),
  };
  if (chance(0.3)) env.UBUME_LOCAL_API_KEY = pick(random, ["env-token", ""]);
  if (chance(0.3)) env.UBUME_LOCAL_MODEL = pick(random, MODELS);
  if (chance(0.5)) env.UNSLOTH_API_KEY = pick(random, ["env-unsloth", "env-unsloth", "", "  "]);
  if (chance(0.15)) env.OPENAI_API_KEY = "openai-key";
  return env;
}
function maybeOverride(): Record<string, unknown> | null | undefined {
  const roll = random();
  return roll < 0.2 ? undefined : roll < 0.25 ? null : override();
}
function request(localConfig: Record<string, unknown> | null | undefined) {
  const route: Record<string, unknown> = {
    providerId: "local",
    modelId: pick(random, MODELS.slice(0, 8)),
    backendKind: "local-openai-compatible",
  };
  if (chance(0.5)) route.localBackend = pick(random, ["lm-studio", "unsloth"]);
  const value: Record<string, unknown> = { prompt: "hello", route, workspaceRoot: "/workspace" };
  if (localConfig !== undefined) value.localConfig = localConfig;
  return value;
}
const describe = (error: unknown) => (error instanceof Error ? error.message : String(error));

/** What one step is given: settings (absent when `undefined`), server, flags, request, script. */
interface StepInput {
  value?: Record<string, unknown> | null;
  backend?: string;
  force?: boolean;
  forceRefresh?: boolean;
  req?: Record<string, unknown>;
  by?: number;
  harness?: HarnessScript;
}

/** Draws a step's inputs from the seeded generator, in a fixed order, and runs it. */
async function step(kind: string): Promise<Record<string, unknown>> {
  const serverRoutes = routes();
  const backend = () => pick(random, [undefined, "lm-studio", "unsloth"]);
  const input: StepInput = {};
  switch (kind) {
    case "set":
      input.value = maybeOverride();
      break;
    case "advance":
      input.by = pick(random, [1000, 4999, 5000, 5001, 30_000]);
      break;
    case "check":
    case "discover":
    case "diagnostics":
      input.value = maybeOverride();
      input.backend = backend();
      break;
    case "validate":
      input.value = maybeOverride();
      input.backend = backend();
      input.force = pick(random, [undefined, false, true]);
      break;
    case "refresh":
      input.value = maybeOverride();
      input.backend = backend();
      input.forceRefresh = pick(random, [undefined, false, true]);
      break;
    case "validateRoute":
      input.value = maybeOverride();
      input.req = request(input.value);
      input.backend = backend();
      break;
    case "agent":
      input.value = maybeOverride();
      input.req = request(input.value);
      break;
    case "run":
      input.value = maybeOverride();
      input.req = request(input.value);
      input.harness = {
        deltas: chance(0.5) ? ["Hel", "lo"] : [],
        tools: pick(random, [[], ["running"], ["running", "completed"], ["failed"]]),
        outcome: chance(0.75)
          ? { text: pick(random, ["Hello", "", "done ✓"]) }
          : { error: pick(random, ["boom", "", "Local Harness stopped.", "Local agent request failed: earlier", "JSON-RPC closed"]) },
      };
      break;
  }
  return execute(kind, input, serverRoutes);
}

/** Runs one step against the server answering with `serverRoutes`, and records it. */
async function execute(
  kind: string,
  input: StepInput,
  serverRoutes: Record<string, Route>,
): Promise<Record<string, unknown>> {
  server.setRoutes(report(serverRoutes, server));
  server.take();
  const record: Record<string, unknown> = { op: kind, routes: serverRoutes };
  const options = (value: Record<string, unknown> | null | undefined) => (value == null ? value : report(value, server));
  const value = input.value;
  const backend = input.backend;
  switch (kind) {
    case "set": {
      local.setLocalProviderConfig(options(value));
      record.override = value ?? null;
      record.absent = value === undefined;
      break;
    }
    case "advance": {
      now += input.by ?? 0;
      record.by = input.by;
      break;
    }
    case "check": {
      record.override = value ?? null;
      record.absent = value === undefined;
      record.localBackend = backend ?? null;
      record.output = await local.checkLocalProvider({ override: options(value), localBackend: backend });
      break;
    }
    case "discover": {
      record.override = value ?? null;
      record.absent = value === undefined;
      record.localBackend = backend ?? null;
      record.output = local.discoverLocalModels(options(value), backend);
      break;
    }
    case "validate": {
      const force = input.force;
      Object.assign(record, { override: value ?? null, absent: value === undefined, localBackend: backend ?? null, force: force ?? null });
      try {
        record.output = await local.validateLocalProvider({ override: options(value), localBackend: backend }, force);
      } catch (error) {
        record.error = describe(error);
      }
      break;
    }
    case "refresh": {
      const forceRefresh = input.forceRefresh;
      Object.assign(record, { localConfig: value ?? null, absent: value === undefined, localBackend: backend ?? null, forceRefresh: forceRefresh ?? null });
      const refreshInput: Record<string, unknown> = { cwd: "/workspace" };
      if (value !== undefined) refreshInput.localConfig = options(value);
      if (backend !== undefined) refreshInput.localBackend = backend;
      if (forceRefresh !== undefined) refreshInput.forceRefresh = forceRefresh;
      try {
        record.output = await local.localRuntime.refreshModels(refreshInput);
      } catch (error) {
        record.error = describe(error);
      }
      break;
    }
    case "validateRoute": {
      const req = input.req as { route: unknown };
      Object.assign(record, { request: req, localBackend: backend ?? null });
      try {
        record.output = await local.localRuntime.validateRoute({
          route: req.route,
          workspaceRoot: "/workspace",
          ...(value !== undefined ? { localConfig: options(value) } : {}),
          ...(backend !== undefined ? { localBackend: backend } : {}),
        });
      } catch (error) {
        record.error = describe(error);
      }
      break;
    }
    case "configured": {
      record.output = local.localRuntime.isRouteConfigured();
      record.discovery = local.localRuntime.discoverModels();
      break;
    }
    case "diagnostics": {
      Object.assign(record, { localConfig: value ?? null, absent: value === undefined, localBackend: backend ?? null });
      record.output = await local.runLocalDiagnostics({ localConfig: options(value), localBackend: backend });
      break;
    }
    case "agent": {
      const req = input.req as Record<string, unknown>;
      record.request = req;
      try {
        record.output = await local.localRuntimeTestUtils.resolveLocalAgentConfig(
          { ...options(req), runtime: RUNTIME },
          new AbortController().signal,
        );
      } catch (error) {
        record.error = describe(error);
      }
      break;
    }
    case "run": {
      const req = input.req as Record<string, unknown>;
      harnessScript = input.harness as HarnessScript;
      harnessSeen = null;
      record.request = req;
      record.harness = harnessScript;
      const events: unknown[] = [];
      let stopped: Promise<void> = Promise.resolve();
      local.localRuntime.run(
        { ...options(req), runtime: RUNTIME },
        {
          onRunControl: (control: { stopped: Promise<void> }) => {
            events.push(["runControl"]);
            stopped = control.stopped;
          },
          onProgress: (update: unknown) => events.push(["progress", update]),
          onAssistantDelta: (delta: string) => events.push(["delta", delta]),
          onToolActivity: (activity: unknown) => events.push(["tool", activity]),
          onResponse: (response: string) => events.push(["response", response]),
          onError: (message: string) => events.push(["error", message]),
        },
      );
      await stopped;
      record.events = events;
      record.harnessConfig = harnessSeen;
      break;
    }
  }
  record.requests = server.take();
  // The answers are kept only for steps that asked the server something.
  if ((record.requests as unknown[]).length === 0) delete record.routes;
  return unport(record, server);
}

const KINDS = ["check", "check", "check", "discover", "validate", "validate", "refresh", "validateRoute", "configured", "diagnostics", "agent", "agent", "run", "run", "set", "advance"];
const scenarios = [];
for (let index = 0; index < 260; index += 1) {
  local.resetLocalProviderStateForTests();
  now = START;
  const env = scenarioEnv();
  for (const key of ENV_KEYS) delete process.env[key];
  Object.assign(process.env, report(env, server));
  const steps = [];
  for (let count = int(random, 3, 9); count > 0; count -= 1) steps.push(await step(pick(random, KINDS)));
  scenarios.push({ env, steps });
}

// ─── Directed scenarios ─────────────────────────────────────────────────────────────────────
// Paths the seeded scenarios rarely reach: keeping the previously selected model among several
// loaded ones, capability lines in diagnostics, tool evidence from a run, and a model that
// answers without streaming.

const LM = { localBackend: "lm-studio", baseUrl: `${BASE}/v1`, apiKey: "token" };
const v0Model = (id: string, extra: Record<string, unknown> = {}) => ({
  id,
  object: "model",
  type: "llm",
  arch: "qwen3",
  quantization: "Q4_K_M",
  state: "loaded",
  max_context_length: 32768,
  loaded_context_length: 8192,
  capabilities: ["tool_use", "vision"],
  ...extra,
});
const lmRoutes = (v0: unknown[]): Record<string, Route> => ({
  "/v1/models": json({ object: "list", data: v0.map((model) => ({ id: (model as { id: string }).id, object: "model" })) }),
  "/api/v1/models": { status: 404 },
  "/api/v0/models": json({ object: "list", data: v0 }),
});
const agentRequest = (modelId: string, localConfig: Record<string, unknown>) => ({
  prompt: "hello",
  route: { providerId: "local", modelId, backendKind: "local-openai-compatible" },
  workspaceRoot: "/workspace",
  localConfig,
});
const quiet = { UBUME_LOCAL_BASE_URL: `${BASE}/v1`, UNSLOTH_STUDIO_URL: "http://127.0.0.1:{CLOSED}" };
const twoLoaded = [v0Model("small"), v0Model("google/gemma-3", { capabilities: ["tool_use"] })];
const swapped = [twoLoaded[1], twoLoaded[0]];
const unstreamed = {
  ...LM,
  models: { small: { contextLength: 32768, supportsStreaming: false, supportsToolCalls: true } },
};
const DIRECTED: { env: Record<string, string>; steps: [string, StepInput, Record<string, Route>][] }[] = [
  {
    env: quiet,
    steps: [
      ["check", { value: LM }, lmRoutes(twoLoaded)],
      ["check", { value: LM }, lmRoutes(swapped)],
      ["diagnostics", { value: LM }, lmRoutes(swapped)],
      ["check", { value: LM }, lmRoutes([twoLoaded[1]])],
      ["diagnostics", { value: LM }, lmRoutes([v0Model("small", { state: "not-loaded" }), twoLoaded[1]])],
    ],
  },
  {
    env: quiet,
    steps: [
      [
        "run",
        {
          value: unstreamed,
          req: agentRequest("small", unstreamed),
          harness: { deltas: ["Hel", "lo"], tools: ["running", "completed"], outcome: { text: "done ✓" } },
        },
        lmRoutes([v0Model("small")]),
      ],
      ["advance", { by: 1000 }, {}],
      ["check", { value: unstreamed }, lmRoutes([v0Model("small"), v0Model("google/gemma-3")])],
      ["discover", { value: unstreamed }, {}],
      ["refresh", { value: unstreamed, backend: "lm-studio" }, lmRoutes([v0Model("small")])],
      [
        "run",
        {
          value: unstreamed,
          req: agentRequest("small", unstreamed),
          harness: { deltas: [], tools: ["failed"], outcome: { error: "boom" } },
        },
        lmRoutes([v0Model("small")]),
      ],
    ],
  },
];
for (const directed of DIRECTED) {
  local.resetLocalProviderStateForTests();
  now = START;
  for (const key of ENV_KEYS) delete process.env[key];
  Object.assign(process.env, report(directed.env, server));
  const steps = [];
  for (const [kind, input, serverRoutes] of directed.steps) steps.push(await execute(kind, input, serverRoutes));
  scenarios.push({ env: directed.env, steps });
}
local.resetLocalProviderStateForTests();

await server.close();
writeGolden("core", "local_runtime.json", { runtime: runtimeInfo(), start: START, configCases, scenarios });

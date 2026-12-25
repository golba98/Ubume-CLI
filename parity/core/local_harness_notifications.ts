/**
 * Goldens for harness notification routing: seeded streams of well-formed, malformed and
 * out-of-order notifications run through `routeNotification` with a recording process. Each
 * stream records every report, every call back into the process and the run state after it.
 * Also records the runtime's usage normalization (`emitUsage`) over hostile usage objects.
 */
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

isolate();

const NOW = 1_700_000_000_000;
Date.now = () => NOW;

const notifications = await load("src/core/providerRuntime/localHarness/notifications.ts");
const runtime = await load("src/core/providerRuntime/localHarness/runtime.ts");
const runtimeConfig = await load("src/config/runtimeConfig.ts");

const emitUsage = (
  runtime.LocalHarnessProcess.prototype as unknown as {
    emitUsage(state: unknown, usage: Record<string, unknown>): void;
  }
).emitUsage;

const random = rng(4_2026_1209);
const chance = (probability: number) => random() < probability;
const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g;

const SESSION = "session-1";
const SMALL = ["", "a", "hello ", "think", "ing", " world", "\n", "é", "日本", "x".repeat(50), "<tag>", "\"q\""];
const ASTRAL = ["😀", "𝔘"];

const baseRuntime = runtimeConfig.resolveRuntimeConfig(runtimeConfig.DEFAULT_RUNTIME_CONFIG);

function request(): Record<string, unknown> {
  const model = pick(random, ["Qwen", "gpt-oss-20b", "fixture"]);
  const out: Record<string, unknown> = {
    prompt: "inspect the workspace",
    route: { providerId: "local", modelId: model, backendKind: "local-openai-compatible" },
    workspaceRoot: "/workspace",
    runtime: baseRuntime,
  };
  if (chance(0.3)) (out.route as Record<string, unknown>).localBackend = pick(random, ["lm-studio", "unsloth"]);
  if (chance(0.7)) {
    const settings: Record<string, unknown> = {};
    if (chance(0.7)) settings.contextLength = pick(random, [8_192, 32_768, 131_072]);
    out.localConfig = {
      baseUrl: pick(random, ["http://127.0.0.1:8080/v1", "http://user:pw@localhost:1234/v1?k=1", "nonsense"]),
      models: { [model]: settings },
    };
  }
  if (chance(0.2)) {
    out.resolvedLocalAgentConfig = {
      localBackend: "unsloth",
      baseUrl: "http://127.0.0.1:8888/v1",
      apiKey: "ephemeral",
      modelId: model,
      contextWindow: pick(random, [0, 64_000]),
      maxTokens: 4_096,
      supportsVision: false,
    };
  }
  return out;
}

function text(big: boolean): string {
  if (big && chance(0.3)) return pick(random, ["x", "y", "ab"]).repeat(int(random, 3_000, 9_000));
  let out = "";
  for (let i = int(random, 0, 3); i > 0; i -= 1) out += big ? pick(random, SMALL) : pick(random, [...SMALL, ...ASTRAL]);
  return out;
}

function hostile(): unknown {
  return pick(random, [null, 5, "str", true, [], [1, 2], {}, { nested: 1 }, -0, 1.5]);
}

function sessionField(): Record<string, unknown> {
  const roll = random();
  if (roll < 0.8) return { sessionId: SESSION };
  if (roll < 0.86) return { parentSessionId: SESSION, sessionId: "child-9" };
  if (roll < 0.92) return { sessionId: "other-session" };
  if (roll < 0.96) return {};
  return { sessionId: pick(random, [null, 1, ["session-1"]]) };
}

function usage(): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  const counts = [0, 2, 5, 10, 100, 200, 1_000, 3_000, 4_096, 8_570, 50_000];
  if (chance(0.85)) out.inputTokens = chance(0.9) ? pick(random, counts) : pick(random, [-3, "12", null]);
  if (chance(0.85)) out.outputTokens = chance(0.9) ? pick(random, counts) : pick(random, ["7", null, true]);
  if (chance(0.3)) out.cacheReadTokens = pick(random, [9_000, 0, -1, "5", null]);
  if (chance(0.3)) out.cacheWriteTokens = pick(random, [1_000, 3, -2]);
  return out;
}

function content(big: boolean): unknown {
  if (chance(0.1)) return hostile();
  const out = [];
  for (let i = int(random, 0, 3); i > 0; i -= 1) {
    out.push(
      chance(0.1)
        ? hostile()
        : { type: pick(random, ["text", "output_text", "reasoning", "image", 3]), text: chance(0.9) ? text(big) : hostile() },
    );
  }
  return out;
}

function event(big: boolean, seq: { next: number }): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  if (chance(0.8)) out.seq = seq.next++;
  else if (chance(0.3)) out.seq = pick(random, [null, "s", 2.5, 1e21]);
  const type = pick(random, [
    "assistant/chunk", "assistant/chunk", "assistant/chunk", "assistant/chunk", "assistant/message", "assistant/message",
    "tool/call", "tool/call", "tool/result", "tool/result", "turn/end", "turn/end", "compaction/start", "compaction/end",
    "llm/retry", "unknown/type", "", "compaction/", "turn/end/extra",
  ]);
  out.type = type;
  const data: Record<string, unknown> = {};
  switch (type) {
    case "assistant/chunk": {
      const kind = pick(random, ["text-delta", "text-delta", "reasoning-delta", "reasoning-delta", "usage", "finish", "other"]);
      const chunk: Record<string, unknown> = { type: kind };
      if (kind === "text-delta" || kind === "reasoning-delta") {
        chunk.text = chance(0.92) ? text(big) : hostile();
        if (kind === "reasoning-delta" && chance(0.7)) chunk.index = pick(random, [0, 1, 2, -0, 1.5, "0", null]);
        if (chance(0.5)) data.step = pick(random, [0, 1, 2, 1e21, "1", null]);
      } else if (kind === "usage") {
        chunk.usage = chance(0.9) ? usage() : hostile();
      } else if (kind === "finish") {
        if (chance(0.7)) chunk.reason = chance(0.85) ? { kind: pick(random, ["max-tokens", "stop", "", "aborted", 5]) } : hostile();
        if (chance(0.5)) {
          chunk.replayState = chance(0.85)
            ? { response: chance(0.85) ? { stopReason: pick(random, ["length", "stop", "", 3, null]) } : hostile() }
            : hostile();
        }
      }
      data.chunk = chance(0.95) ? chunk : hostile();
      break;
    }
    case "assistant/message": {
      if (chance(0.3)) data.usage = chance(0.85) ? usage() : hostile();
      if (chance(0.85)) data.message = chance(0.9) ? { role: "assistant", content: content(big) } : hostile();
      break;
    }
    case "tool/call": {
      if (chance(0.85)) data.callId = chance(0.9) ? pick(random, ["call-1", "call-2", "call-3"]) : hostile();
      if (chance(0.9)) data.name = pick(random, ["bash", "edit", "write", "read", "browser_open", "pwsh", null, 7]);
      if (chance(0.9)) {
        data.arguments = pick(random, [
          '{"command":"git status"}', '{"path":"src/app.tsx"}', '{"file_path":"a.ts"}', '{"description":"Open page"}',
          '{"url":"http://localhost:3000"}', "not json", "5", "[1,2]", '{"command":7}', "", "null", '{"10":1,"2":2,"a":3}',
          { command: "object, not text" }, 42,
        ]);
      }
      break;
    }
    case "tool/result": {
      if (chance(0.92)) {
        const message: Record<string, unknown> = { content: content(big) };
        if (chance(0.85)) message.source = chance(0.9) ? { callId: pick(random, ["call-1", "call-2", "call-3", "missing", null, 4]) } : hostile();
        data.message = message;
      } else {
        data.message = hostile();
      }
      if (chance(0.2)) data.error = chance(0.7) ? { message: "boom" } : hostile();
      break;
    }
    case "turn/end": {
      const kind = pick(random, ["completed", "max-tokens", "error", "error", "blocked", "aborted", 9, null]);
      const reason: Record<string, unknown> = { kind };
      if (kind === "error" && chance(0.85)) {
        reason.error = chance(0.85)
          ? {
              message: pick(random, ["pi-ai stream idle timeout after 300000ms", "400: bad request", 5]),
              code: pick(random, ["TIMEOUT", "timeout", "BAD_REQUEST", "SERVER", undefined]),
            }
          : hostile();
      }
      data.reason = chance(0.9) ? reason : hostile();
      if (chance(0.5)) data.turn = 1;
      break;
    }
    case "compaction/end":
    case "compaction/": {
      if (chance(0.4)) data.error = pick(random, ["pi-ai stream idle timeout after 300000ms", 5, null, ""]);
      break;
    }
    case "llm/retry": {
      if (chance(0.8)) data.retry = pick(random, [1, 2, 2.5, "3", -0]);
      if (chance(0.8)) data.maxRetries = pick(random, [5, 0, 1e21, "5"]);
      if (chance(0.8)) data.failure = chance(0.8) ? { message: pick(random, ["503 Service Unavailable", 7]), code: "SERVER" } : hostile();
      break;
    }
  }
  if (chance(0.93)) out.data = data;
  else if (chance(0.5)) out.data = hostile();
  if (chance(0.03)) out.type = pick(random, [5, ["compaction/end"], { a: 1 }, true]);
  return out;
}

function notification(big: boolean, seq: { next: number }): [string, unknown] {
  const roll = random();
  if (roll < 0.62) {
    const params: Record<string, unknown> = { ...sessionField() };
    params.event = chance(0.96) ? event(big, seq) : pick(random, [null, 0, "", "text", [], {}]);
    return ["session.event", params];
  }
  if (roll < 0.84) {
    return ["session.status", { ...sessionField(), status: pick(random, ["running", "running", "idle", "idle", "error", 1]) }];
  }
  if (roll < 0.9) {
    return [
      pick(random, ["subagent.started", "subagent.finished"]),
      { ...sessionField(), ...(chance(0.8) ? { childSessionId: pick(random, ["child-1", 2, null]) } : {}), ...(chance(0.5) ? { status: pick(random, ["error", "done"]) } : {}) },
    ];
  }
  if (roll < 0.95) {
    return ["harness.memory", { rssBytes: pick(random, [1, 1024 ** 3 - 1, 1024 ** 3, "1073741824", null, 2.5]) }];
  }
  return [pick(random, ["harness.inference", "unknown.method", "session.events"]), { ...sessionField(), event: event(big, seq) }];
}

type Effect = unknown[];

function snapshot(state: Record<string, unknown>) {
  // Random call ids are normalized before sorting, so the order does not depend on them.
  const entries = (map: Map<string, unknown>) =>
    [...map.entries()]
      .map(([key, value]): [string, unknown] => [key.replace(UUID, "<uuid>"), value])
      .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
  return {
    text: state.text,
    runningSeen: state.runningSeen,
    settled: state.settled,
    stopReason: state.stopReason ?? null,
    turnFailure: state.turnFailure ?? null,
    toolEventCount: state.toolEventCount,
    reasoningEventCount: state.reasoningEventCount,
    toolArguments: entries(state.toolArguments as Map<string, unknown>),
    reasoningText: entries(state.reasoningText as Map<string, unknown>),
    lastUsage: state.lastUsage ?? null,
  };
}

function normalizeIds(value: unknown): unknown {
  return JSON.parse(JSON.stringify(value).replace(UUID, "<uuid>"));
}

const streams = [];
for (let index = 0; index < 400; index += 1) {
  const big = chance(0.15);
  const seq = { next: 1 };
  const steps: Array<[string, unknown]> = [];
  for (let i = int(random, 1, 40); i > 0; i -= 1) steps.push(notification(big, seq));
  const recoveries: boolean[] = [];
  for (let i = 0; i < 8; i += 1) recoveries.push(chance(0.4));
  const hasChild = chance(0.9);
  const windowStartTextLength = chance(0.8) ? 0 : int(random, 1, 5);
  const runningSeen = chance(0.6);
  const req = request();
  const effects: Effect[] = [];
  const state: Record<string, unknown> = {
    sessionId: SESSION,
    request: req,
    text: "",
    runningSeen,
    settled: false,
    toolArguments: new Map(),
    reasoningText: new Map(),
    approvals: new Set(),
    continuationCount: 0,
    windowStartTextLength,
    windowStartToolEventCount: 0,
    toolEventCount: 0,
    reasoningEventCount: 0,
    windowStartReasoningEventCount: 0,
    consecutiveNoProgressWindows: 0,
    cancelled: false,
    handlers: {
      onResponse: () => undefined,
      onError: () => undefined,
      onAssistantDelta: (chunk: string) => effects.push(["delta", chunk]),
      onProgress: (event: { id: string; source: string; text: string }) =>
        effects.push(["progress", event.id, event.source, event.text]),
      onToolActivity: (event: unknown) => effects.push(["tool", event]),
      onContextUsage: (event: unknown) => effects.push(["usage", event]),
    },
  };
  const queue = [...recoveries];
  const fake = {
    child: hasChild ? {} : null,
    active: state,
    checkMemory: (_child: unknown, rss: number) => effects.push(["checkMemory", rss]),
    failActive: (error: Error) => {
      effects.push(["fail", error.message]);
      state.settled = true;
    },
    tryRecoverExhaustedTurn: () => {
      const result = queue.shift() ?? false;
      effects.push(["recover", result]);
      return result;
    },
    completeActive: async () => {
      effects.push(["complete"]);
    },
    emitUsage: (target: unknown, value: Record<string, unknown>) => emitUsage.call(undefined, target, value),
  };
  let threw = 0;
  for (const [method, params] of steps) {
    try {
      notifications.routeNotification(method, params, fake);
    } catch {
      threw += 1;
    }
  }
  streams.push(
    normalizeIds({
      request: req,
      hasChild,
      runningSeen,
      windowStartTextLength,
      recoveries,
      steps,
      threw,
      effects,
      state: snapshot(state),
    }),
  );
}

const usages = [];
for (let index = 0; index < 150; index += 1) {
  const value: Record<string, unknown> = {};
  for (const key of ["inputTokens", "outputTokens", "cacheReadTokens", "cacheWriteTokens"]) {
    if (chance(0.6)) value[key] = pick(random, [0, 1, 2.5, -1, -0, 1e21, 4_096, "8", null, true, [], 0.1]);
  }
  const req = request();
  const state: Record<string, unknown> = { request: req, handlers: {} };
  emitUsage.call(undefined, state, value);
  usages.push({ request: req, usage: value, normalized: state.lastUsage ?? null });
}

writeGolden("core", "local_harness_notifications.json", { runtime: runtimeInfo(), now: NOW, streams, usages });

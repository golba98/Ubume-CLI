/**
 * Goldens for the live updates of a provider run: scripted provider event streams, several
 * thousand events each, are fed to the real `startProviderRunSession` on a virtual clock. The
 * actions the run writes to the session are recorded with their times.
 *
 * Time is virtual: timers and the clock are replaced before the reference loads, and the
 * script moves the clock to the time of each event, firing the timers that fall due on the
 * way, so the result does not depend on the speed of the machine.
 */
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";

const root = isolate();
const workspace = join(root, "project");
mkdirSync(workspace, { recursive: true });

// ── The virtual clock ─────────────────────────────────────────────────────────────────
const START = 1_765_000_000_000;
let now = START;
interface Timer { id: number; at: number; seq: number; callback: () => void }
let timers: Timer[] = [];
let sequence = 0;
const realImmediate = setImmediate;
const realTimeout = setTimeout;
// biome-ignore lint/suspicious/noExplicitAny: replacing globals for the script.
const g = globalThis as any;
g.setTimeout = (callback: () => void, delay = 0) => {
  sequence += 1;
  timers.push({ id: sequence, at: now + Math.max(0, delay), seq: sequence, callback });
  return sequence;
};
g.clearTimeout = (id: number) => {
  timers = timers.filter((timer) => timer.id !== id);
};
Date.now = () => now;
performance.now = () => now - START;

async function settle(rounds = 4) {
  for (let i = 0; i < rounds; i += 1) await new Promise((resolve) => realImmediate(resolve));
}

async function advanceTo(target: number) {
  for (;;) {
    timers.sort((a, b) => a.at - b.at || a.seq - b.seq);
    const next = timers[0];
    if (!next || next.at > target) break;
    timers.shift();
    now = Math.max(now, next.at);
    next.callback();
    await settle();
  }
  now = Math.max(now, target);
}

const { startProviderRunSession } = await import(oracle("src/app/run/providerRunSession.ts"));

const random = rng(20260704);
const RUN_ID = 7001;
const TURN_ID = 7002;

interface ScriptEvent { t: number; kind: string; [key: string]: unknown }

const words = ["alpha ", "beta ", "gamma\n", "delta ", "## Heading\n", "- item\n", "`code` ", "你好 ", "😀 ", "line two\n\n", "tab\there ", "\u001b[31mred\u001b[0m "];

function assistantStream(count: number, start: number, gap: number): ScriptEvent[] {
  const events: ScriptEvent[] = [];
  let t = start;
  for (let i = 0; i < count; i += 1) {
    t += int(random, 0, gap);
    events.push({ t, kind: "delta", chunk: pick(random, words) });
  }
  return events;
}

function progress(count: number, start: number, gap: number): ScriptEvent[] {
  const events: ScriptEvent[] = [];
  let t = start;
  for (let i = 0; i < count; i += 1) {
    t += int(random, 0, gap);
    const id = random() < 0.2 ? "" : `p${int(random, 0, 12)}`;
    events.push({ t, kind: "progress", update: { id, source: pick(random, ["reasoning", "stdout", "tool", "todo"]), text: pick(random, ["Thinking about it", "Reading files", "", "  ", "Running tests\u001b[2K", "step"]) } });
  }
  return events;
}

function tools(count: number, start: number, gap: number): ScriptEvent[] {
  const events: ScriptEvent[] = [];
  let t = start;
  for (let i = 0; i < count; i += 1) {
    t += int(random, 1, gap);
    const id = `tool-${i}`;
    events.push({ t, kind: "tool", activity: { id, command: `cmd ${i}`, status: "running", startedAt: START + t } });
    t += int(random, 1, gap);
    const output = "x".repeat(int(random, 0, 3000));
    events.push({ t, kind: "tool", activity: { id, command: `cmd ${i}`, status: pick(random, ["completed", "failed"]), startedAt: START + t, completedAt: START + t + 5, output, summary: "done" } });
  }
  return events;
}

function merge(...streams: ScriptEvent[][]): ScriptEvent[] {
  return streams.flat().sort((a, b) => a.t - b.t);
}

const scenarios: { name: string; presentation: string | null; providerId: string; events: ScriptEvent[]; cancelAt: number | null }[] = [];

const long = merge(assistantStream(3000, 1, 6), progress(600, 1, 30), tools(40, 1, 400));
const last = long.at(-1)?.t ?? 0;
scenarios.push({
  name: "long mixed stream ending in a response",
  presentation: null,
  providerId: "google",
  events: [...long, { t: last + 5, kind: "final", response: "final answer text" }, { t: last + 30, kind: "response", text: "alpha beta final answer text" }, { t: last + 400, kind: "delta", chunk: "late text" }, { t: last + 401, kind: "tool", activity: { id: "late", command: "late", status: "running", startedAt: START } }],
  cancelAt: null,
});

const slow = progress(2500, 1, 12);
const slowLast = slow.at(-1)?.t ?? 0;
scenarios.push({
  name: "progress only stream",
  presentation: null,
  providerId: "mistral",
  events: [...slow, { t: slowLast + 10, kind: "response", text: "done" }],
  cancelAt: null,
});

const plan = merge(assistantStream(1500, 1, 5), tools(15, 1, 600));
const planLast = plan.at(-1)?.t ?? 0;
scenarios.push({
  name: "plan presentation with tool calls",
  presentation: "plan",
  providerId: "google",
  events: [...plan, { t: planLast + 20, kind: "response", text: "## Plan\n1. one\n2. two" }],
  cancelAt: null,
});

const failing = merge(assistantStream(800, 1, 8), progress(300, 1, 20));
const failLast = failing.at(-1)?.t ?? 0;
scenarios.push({
  name: "stream ending in an error",
  presentation: null,
  providerId: "google",
  events: [...failing, { t: failLast + 3, kind: "error", message: "boom \u001b[31mred\u001b[0m", rawOutput: "raw" }, { t: failLast + 200, kind: "delta", chunk: "after the error" }],
  cancelAt: null,
});

const canceled = merge(assistantStream(2000, 1, 5), tools(10, 1, 300));
scenarios.push({
  name: "canceled in the middle of a stream",
  presentation: null,
  providerId: "google",
  events: canceled,
  cancelAt: 3000,
});

const results = [];
for (const scenario of scenarios) {
  now = START;
  timers = [];
  const actions: unknown[] = [];
  const record = (action: string, detail: unknown) => actions.push({ t: now - START, action, detail });
  const refs = {
    activeRunIdRef: { current: RUN_ID as number | null },
    activeRunCaptureRef: { current: { runId: RUN_ID, text: "", tools: new Map(), files: new Map() } },
    rolloverResponseCharsRef: { current: 0 },
    finalFlushRef: { current: null as null | { runId: number; flush: () => void } },
    processStoppedRef: { current: Promise.resolve() },
    runControlRef: { current: null },
    stoppingRef: { current: Promise.resolve() },
    cleanupRef: { current: null as null | (() => void) },
    workspaceLeaseRef: { current: undefined },
    restoredFileBoundaryRef: { current: undefined },
    checkpointsRef: { current: [] },
    activeCheckpointRef: { current: null },
    pendingCaptureRef: { current: Promise.resolve() },
    activeConversationRef: { current: null },
    saveWorkbenchRef: { current: null },
    snapshotRef: { current: null },
    lastSaveErrorRef: { current: null },
    externalCliStatusRef: { current: "starting" },
    toolApprovalResolverRef: { current: null },
  };
  const finalize = (runId: number, turnId: number, status: string, message?: string, response?: string, persisted?: string) => {
    if (refs.activeRunIdRef.current !== runId) return false;
    record("finalize", { status, message: message ?? null, response: response ?? null, persistedResponse: persisted ?? null });
    if (refs.finalFlushRef.current?.runId === runId) {
      refs.finalFlushRef.current.flush();
      refs.finalFlushRef.current = null;
    }
    refs.activeRunIdRef.current = null;
    const cleanup = refs.cleanupRef.current;
    refs.cleanupRef.current = null;
    cleanup?.();
    // The checkpoint capture that follows a run gives the workspace back.
    (refs.workspaceLeaseRef.current as { release(): void } | undefined)?.release();
    refs.workspaceLeaseRef.current = undefined;
    return true;
  };
  const deps = {
    ...refs,
    workspaceRoot: workspace,
    backend: "codex-subprocess",
    projectInstructions: null,
    providerWorkspaceConfig: {},
    promptQueue: { paused: false },
    conversationStore: {},
    selectionCoordinator: { validate() {}, reject() {} },
    appendEvent: (type: string, title: string, content: string) => record("append-event", { type, title, content }),
    dispatchSession: (action: Record<string, unknown>) => {
      switch (action.type) {
        case "RUN_APPLY_LIVE_UPDATES":
          return record("RUN_APPLY_LIVE_UPDATES", action.updates);
        case "RUN_MARK_FINAL_ANSWER_OBSERVED":
          return record("RUN_MARK_FINAL_ANSWER_OBSERVED", action.response ?? null);
        case "SET_EXTERNAL_CLI_STATUS":
          return record("SET_EXTERNAL_CLI_STATUS", action.status);
        case "RUN_APPEND_ACTIVITY":
          return record("RUN_APPEND_ACTIVITY", action.activity);
        default:
          return record(String(action.type), null);
      }
    },
    finalizePromptRun: finalize,
    setConversationChars: () => undefined,
    bumpWorkbench: () => undefined,
    setToolApproval: () => undefined,
    setScreen: () => undefined,
    refreshAuthStatus: async () => undefined,
  };

  let handlers: Record<string, (...args: unknown[]) => void> | null = null;
  const route = { providerId: scenario.providerId, modelId: "model-x", backendKind: "codex-cli-auth" };
  startProviderRunSession(deps, {
    runId: RUN_ID,
    turnId: TURN_ID,
    route,
    lifecycle: scenario.presentation ? { responsePresentation: scenario.presentation } : {},
    submitTiming: { submitEpochMs: START, submitMonotonicMs: 0 },
    safeDisplayPrompt: "prompt",
    safeProviderPrompt: "prompt",
    runtimeForTurn: {},
    fastCleanupRun: false,
    effectiveMode: "suggest",
    conversationHistory: [],
    imageAttachments: [],
    modelConnection: "connection",
    modelRevision: 0,
    runProvider: (_prompt: string, _options: unknown, given: Record<string, (...args: unknown[]) => void>) => {
      handlers = given;
      return () => record("provider-stop", null);
    },
  });
  await settle();
  await advanceTo(START);
  for (let spins = 0; !handlers; spins += 1) {
    if (spins > 2000) throw new Error(`the provider never started ${JSON.stringify(actions)}`);
    await new Promise((resolve) => realTimeout(resolve, 1));
    await advanceTo(START);
  }
  const live = handlers as unknown as Record<string, (...args: unknown[]) => void>;

  let canceled = false;
  for (const event of scenario.events) {
    if (scenario.cancelAt !== null && !canceled && event.t >= scenario.cancelAt) {
      await advanceTo(START + scenario.cancelAt);
      canceled = true;
      record("cancel", null);
      finalize(RUN_ID, TURN_ID, "canceled");
    }
    await advanceTo(START + event.t);
    switch (event.kind) {
      case "delta":
        live.onAssistantDelta?.(event.chunk);
        break;
      case "progress":
        live.onProgress?.(event.update);
        break;
      case "tool":
        live.onToolActivity?.(event.activity);
        break;
      case "final":
        live.onFinalAnswerObserved?.(event.response);
        break;
      case "response":
        live.onResponse?.(event.text);
        break;
      case "error":
        live.onError?.(event.message, event.rawOutput);
        break;
    }
    await settle(1);
  }
  await advanceTo(now + 2000);
  await settle(10);
  results.push({ name: scenario.name, presentation: scenario.presentation, providerId: scenario.providerId, cancelAt: scenario.cancelAt, events: scenario.events, actions });
}

writeGolden("cli", "app_run_session.json", { scenarios: results });

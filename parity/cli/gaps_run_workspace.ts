/**
 * Goldens for the workspace side of a provider run: the lease, the unfinished-file recovery
 * check, the checkpoint before, the baseline and the late poll that turns file changes into
 * activity, and the conversation metadata the provider's own reports change. The real
 * `startProviderRunSession` runs on a virtual clock with a scripted provider that changes
 * real files in a throwaway workspace; every action it writes, every notice and every save
 * of the conversation is recorded in order.
 */
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { isolate, oracle, writeGolden } from "../lib.ts";

const root = isolate();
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
/** Lets real file system work finish: it takes real time, not virtual time. */
async function realWait(ms: number) {
  await new Promise((resolve) => realTimeout(resolve, ms));
  await advanceTo(now);
}

const { startProviderRunSession } = await import(oracle("src/app/run/providerRunSession.ts"));
const { acquireOwnership } = await import(oracle("src/core/workspace/ownership.ts"));

const RUN_ID = 7001;
const TURN_ID = 7002;

type Step =
  | { t: number; kind: "write"; path: string; text: string }
  | { t: number; kind: "remove"; path: string }
  | { t: number; kind: "event"; name: string; args: unknown[] };

interface Scenario {
  name: string;
  providerId: string;
  /** Whether the conversation exists when the run starts. */
  conversation: boolean;
  /** Another process holds the workspace. */
  busy: boolean;
  /** Cancel (the run's cleanup, as finalizing runs it) before the provider starts. */
  cancelBeforeStart: boolean;
  initialFiles: Record<string, string>;
  steps: Step[];
}

const metadata = {
  version: 1,
  id: "chat_fixed",
  title: "Untitled conversation",
  createdAt: "2025-12-06T05:46:40.000Z",
  updatedAt: "2025-12-06T05:46:40.000Z",
  providerId: "local",
  modelId: "m",
  backendKind: "local-openai",
  messageCount: 1,
  workspaceRoot: "<ws>",
  originalWorkspaceRoot: "<ws>",
};

const scenarios: Scenario[] = [
  {
    name: "files created, changed and removed during a run on the Codex route",
    providerId: "openai",
    conversation: true,
    busy: false,
    cancelBeforeStart: false,
    initialFiles: { "keep.txt": "keep\n", "edit.txt": "one\ntwo\n", "gone.txt": "bye\n" },
    steps: [
      { t: 100, kind: "event", name: "onAssistantDelta", args: ["Working on it. "] },
      { t: 120, kind: "write", path: "new.txt", text: "fresh\nlines\n" },
      { t: 130, kind: "write", path: "edit.txt", text: "one\n2\nthree\n" },
      { t: 140, kind: "remove", path: "gone.txt" },
      { t: 150, kind: "write", path: "sub/deep.txt", text: "deep\n" },
      { t: 200, kind: "event", name: "onResponse", args: ["Working on it. Done editing the files in the project."] },
    ],
  },
  {
    name: "a run on the Codex route with no conversation",
    providerId: "openai",
    conversation: false,
    busy: false,
    cancelBeforeStart: false,
    initialFiles: { "a.txt": "a\n" },
    steps: [
      { t: 50, kind: "write", path: "a.txt", text: "b\n" },
      { t: 80, kind: "event", name: "onResponse", args: ["I changed a.txt as asked and verified the result."] },
    ],
  },
  {
    name: "a workspace another process holds",
    providerId: "openai",
    conversation: true,
    busy: true,
    cancelBeforeStart: false,
    initialFiles: {},
    steps: [],
  },
  {
    name: "canceled before the provider starts",
    providerId: "openai",
    conversation: true,
    busy: false,
    cancelBeforeStart: true,
    initialFiles: {},
    steps: [],
  },
  {
    name: "local route reports about its context, sessions and usage",
    providerId: "local",
    conversation: true,
    busy: false,
    cancelBeforeStart: false,
    initialFiles: {},
    steps: [
      { t: 10, kind: "event", name: "onLocalContextCheckpoint", args: [{ version: 1, modelId: "m", contextLength: 4096, throughMessageCount: 1, transcriptHash: "h", summary: "s", activeWindowChars: 900, responseCharsCovered: 40, updatedAt: "2025-12-06T05:46:41.000Z" }] },
      { t: 20, kind: "event", name: "onNativeSession", args: [{ source: "codex", sessionId: "s1" }] },
      { t: 30, kind: "event", name: "onNativeSession", args: [{ source: "codex", sessionId: "s2" }] },
      { t: 40, kind: "event", name: "onNativeSession", args: [{ source: "codex", sessionId: "s1" }] },
      { t: 50, kind: "event", name: "onLocalHarnessSession", args: [{ version: 1, sessionId: "h1", harnessVersion: "1", routeFingerprint: "f", throughMessageCount: 1, transcriptHash: "h", updatedAt: "2025-12-06T05:46:42.000Z" }, "h1"] },
      { t: 60, kind: "event", name: "onLocalHarnessSession", args: [null, "other"] },
      { t: 70, kind: "event", name: "onLocalHarnessSession", args: [null, "h1"] },
      { t: 80, kind: "event", name: "onContextUsage", args: [{ contextTokens: 250, inputTokens: 200, outputTokens: 50, exact: true }] },
      { t: 90, kind: "event", name: "onContextUsage", args: [{ contextTokens: 0, inputTokens: 0, outputTokens: 0, exact: false }] },
      { t: 100, kind: "event", name: "onGenerationMetadata", args: [{ providerId: "codexa-native", modelId: "m", checkpointSha256: "c", preset: "p", finishReason: "stop", terminationCause: "eos", generatedTokens: 12, elapsedSeconds: 1.5, firstTokenSeconds: null, tokensPerSecond: 8, rawOutput: "r", generation: {} }] },
      { t: 110, kind: "event", name: "onResponse", args: ["The answer."] },
    ],
  },
  {
    name: "codexa reports its generation and answers",
    providerId: "codexa-native",
    conversation: true,
    busy: false,
    cancelBeforeStart: false,
    initialFiles: {},
    steps: [
      { t: 10, kind: "event", name: "onGenerationMetadata", args: [{ providerId: "codexa-native", modelId: "m", checkpointSha256: "c", preset: "p", finishReason: "stop", terminationCause: "eos", generatedTokens: 12, elapsedSeconds: 1.5, firstTokenSeconds: null, tokensPerSecond: 8, rawOutput: "r", generation: {} }] },
      { t: 20, kind: "event", name: "onLocalContextCheckpoint", args: [{ version: 1, modelId: "m", contextLength: null, throughMessageCount: 1, transcriptHash: "h", summary: "s", updatedAt: "2025-12-06T05:46:41.000Z" }] },
      { t: 30, kind: "event", name: "onLocalHarnessSession", args: [{ version: 1, sessionId: "h1", harnessVersion: "1", routeFingerprint: "f", throughMessageCount: 1, transcriptHash: "h", updatedAt: "2025-12-06T05:46:42.000Z" }, "h1"] },
      { t: 40, kind: "event", name: "onResponse", args: ["Hi."] },
    ],
  },
];

const results = [];
for (const scenario of scenarios) {
  now = START;
  timers = [];
  const workspace = join(root, "project");
  rmSync(workspace, { recursive: true, force: true });
  mkdirSync(workspace, { recursive: true });
  for (const [path, text] of Object.entries(scenario.initialFiles)) {
    mkdirSync(join(workspace, path, ".."), { recursive: true });
    writeFileSync(join(workspace, path), text);
  }
  const actions: unknown[] = [];
  const norm = (value: unknown): unknown => JSON.parse(JSON.stringify(value ?? null).replaceAll(workspace, "<ws>").replace(/process \d+ on [^)]+/g, "process PID on HOST"));
  const record = (action: string, detail: unknown) => actions.push({ t: now - START, action, detail: norm(detail) });
  let chars = 0;
  const refs = {
    activeRunIdRef: { current: RUN_ID as number | null },
    activeRunCaptureRef: { current: { runId: RUN_ID, text: "", tools: new Map(), files: new Map() } as { runId: number; text: string; tools: Map<string, string>; files: Map<string, unknown>; generationMetadata?: unknown } },
    rolloverResponseCharsRef: { current: 0 },
    finalFlushRef: { current: null as null | { runId: number; flush: () => void } },
    processStoppedRef: { current: Promise.resolve() },
    runControlRef: { current: null },
    stoppingRef: { current: Promise.resolve() },
    cleanupRef: { current: null as null | (() => void) },
    workspaceLeaseRef: { current: undefined as undefined | { release(): void } },
    restoredFileBoundaryRef: { current: "unset" as unknown },
    checkpointsRef: { current: [] as unknown[] },
    activeCheckpointRef: { current: null as null | { checkpoint: unknown } },
    pendingCaptureRef: { current: Promise.resolve() },
    activeConversationRef: { current: scenario.conversation ? { metadata: { ...metadata, workspaceRoot: workspace, originalWorkspaceRoot: workspace }, messages: [{ role: "user", content: "p" }] } : null } as { current: null | { metadata: Record<string, unknown>; messages: unknown[] } },
    saveWorkbenchRef: { current: () => record("saveWorkbench", null) },
    snapshotRef: { current: () => ({ version: 1 }) },
    lastSaveErrorRef: { current: null },
    externalCliStatusRef: { current: "starting" },
    toolApprovalResolverRef: { current: null },
  };
  const finalize = (runId: number, _turnId: number, status: string, message?: string, response?: string, persisted?: string) => {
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
    refs.workspaceLeaseRef.current?.release();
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
    conversationStore: {
      save: (saved: { metadata: unknown; messages: unknown }) => record("store.save", { metadata: JSON.stringify(saved.metadata), messages: saved.messages }),
    },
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
    setConversationChars: (next: number | ((count: number) => number)) => {
      chars = typeof next === "function" ? next(chars) : next;
      record("setConversationChars", chars);
    },
    bumpWorkbench: () => undefined,
    setToolApproval: () => undefined,
    setScreen: () => undefined,
    refreshAuthStatus: async () => undefined,
  };

  let busyLease: { release(): void } | undefined;
  if (scenario.busy) busyLease = acquireOwnership(workspace, "execution");

  let handlers: Record<string, (...args: unknown[]) => void> | null = null;
  const route = { providerId: scenario.providerId, modelId: "model-x", backendKind: "codex-cli-auth" };
  startProviderRunSession(deps, {
    runId: RUN_ID,
    turnId: TURN_ID,
    route,
    lifecycle: {},
    submitTiming: { submitEpochMs: START, submitMonotonicMs: 0 },
    safeDisplayPrompt: "prompt",
    safeProviderPrompt: "edit the files please",
    runtimeForTurn: {},
    fastCleanupRun: false,
    effectiveMode: "full-auto",
    conversationHistory: [],
    imageAttachments: [],
    modelConnection: "connection",
    modelRevision: 0,
    runProvider: (_prompt: string, _options: unknown, given: Record<string, (...args: unknown[]) => void>) => {
      handlers = given;
      record("provider-start", null);
      return () => record("provider-stop", null);
    },
  });
  if (scenario.cancelBeforeStart) {
    const cleanup = refs.cleanupRef.current;
    refs.cleanupRef.current = null;
    refs.activeRunIdRef.current = null;
    record("cancel", null);
    cleanup?.();
    await settle(10);
    await advanceTo(START + 2000);
    await realWait(50);
  } else {
    await settle();
    await advanceTo(START);
    for (let spins = 0; !handlers && refs.activeRunIdRef.current !== null; spins += 1) {
      if (spins > 4000) throw new Error(`the provider never started ${JSON.stringify(actions)}`);
      await realWait(2);
    }
    const live = handlers as unknown as Record<string, (...args: unknown[]) => void> | null;
    for (const step of scenario.steps) {
      await advanceTo(START + step.t);
      if (step.kind === "write") {
        mkdirSync(join(workspace, step.path, ".."), { recursive: true });
        writeFileSync(join(workspace, step.path), step.text);
      } else if (step.kind === "remove") {
        rmSync(join(workspace, step.path));
      } else {
        live?.[step.name]?.(...step.args);
        record("state", {
          conversation: refs.activeConversationRef.current ? JSON.stringify(refs.activeConversationRef.current) : null,
          chars,
          rollover: refs.rolloverResponseCharsRef.current,
          capture: refs.activeRunCaptureRef.current.generationMetadata ?? null,
        });
      }
      await realWait(30);
    }
    await advanceTo(now + 2000);
    await realWait(50);
  }
  busyLease?.release();
  const checkpoint = refs.activeCheckpointRef.current as { checkpoint: { id: string; turnId: number; messageCount: number; prompt: string; before: unknown } } | null;
  results.push({
    name: scenario.name,
    providerId: scenario.providerId,
    conversation: scenario.conversation,
    busy: scenario.busy,
    cancelBeforeStart: scenario.cancelBeforeStart,
    initialFiles: scenario.initialFiles,
    steps: scenario.steps,
    actions,
    checkpoints: norm(refs.checkpointsRef.current),
    activeCheckpoint: norm(checkpoint?.checkpoint ?? null),
    restoredFileBoundary: refs.restoredFileBoundaryRef.current === "unset" ? "unset" : norm(refs.restoredFileBoundaryRef.current ?? null),
    leaseHeld: refs.workspaceLeaseRef.current !== undefined,
  });
}

writeGolden("cli", "gaps_run_workspace.json", { scenarios: results });

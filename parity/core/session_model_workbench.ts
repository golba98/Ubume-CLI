/**
 * Goldens for `ubume_core::session::workbench_snapshot` and `workbench`.
 *
 * - snapshots: realistic snapshots built from events the reference's own reducers produce,
 *   with keys this version does not know sprinkled at every depth, null values for optional
 *   fields, and optional keys left out. Each records what `parseWorkbench` returns, the
 *   snapshot after `restoredEvents` (as the headless path saves it again), `eventsBeforeTurn`
 *   for several turns and the inspection entries.
 * - mutations: one random change (a deleted key, a value of another type, an unknown enum
 *   string, a grown or shrunk array) to a small valid snapshot, and whether the reference
 *   loads the result and what it loads.
 * - budgets: sequences of tool outputs through one `ToolOutputBudget`. Outputs are described
 *   by a repeated unit so the golden stays small; results are recorded by size and tail.
 *
 * Times are shown in UTC: the script pins `TZ` before any date is formatted.
 */
process.env.TZ = "UTC";
import { int, isolate, load, pick, rng, writeGolden } from "../lib.ts";
import { text } from "./session_model_corpus.ts";

isolate();
let clock = 1_700_000_000_000;
Date.now = () => {
  clock += 13;
  return clock;
};

const lifecycle = await load("src/session/chatLifecycle.ts");
const runtimeConfig = await load("src/config/runtimeConfig.ts");
const workbench = await load("src/session/workbench.ts");

const random = rng(2026_12_08);
const clone = <T>(value: T): T => JSON.parse(JSON.stringify(value));

const runtimes = [
  runtimeConfig.resolveRuntimeConfig(runtimeConfig.DEFAULT_RUNTIME_CONFIG),
  runtimeConfig.resolveRuntimeConfig({
    ...runtimeConfig.DEFAULT_RUNTIME_CONFIG,
    mode: "suggest",
    planMode: true,
    codexCommandPath: "/opt/bin/codex",
    policy: { ...runtimeConfig.DEFAULT_RUNTIME_CONFIG.policy, writableRoots: ["/tmp/a"], serviceTier: "fast" },
  }),
];

let nextId = 0;
const id = () => ++nextId;

function runEvent(turnId: number): Record<string, unknown> {
  const planned = random() < 0.2;
  let run = lifecycle.createRunEvent({
    id: id(),
    turnId,
    backendId: "codex-subprocess",
    backendLabel: pick(random, ["Codex", "Ubume Core", "Claude Code"]),
    runtime: pick(random, runtimes),
    prompt: text(random),
    startedAtMs: clock,
    ...(planned ? { approvedPlan: text(random) || "1. step", responsePresentation: "plan" } : {}),
  });
  const steps = int(random, 0, 8);
  for (let step = 0; step < steps; step += 1) {
    const roll = random();
    if (roll < 0.25) {
      run = lifecycle.appendRunThinking(run, [
        { id: `r${int(random, 1, 3)}`, source: pick(random, ["reasoning", "todo", "stdout"]), text: text(random) },
      ]);
    } else if (roll < 0.5) {
      run = lifecycle.upsertRunToolActivity(run, {
        id: `tool-${int(random, 1, 3)}`,
        command: text(random),
        status: pick(random, ["running", "completed", "failed"]),
        startedAt: clock,
        ...(random() < 0.5 ? { output: text(random), outputTruncated: random() < 0.3 } : {}),
        ...(random() < 0.5 ? { summary: random() < 0.3 ? null : text(random) } : {}),
        ...(random() < 0.3 ? { completedAt: random() < 0.5 ? null : clock + 5 } : {}),
        ...(random() < 0.3 ? { authorization: pick(random, ["approved", "denied", "pending"]) } : {}),
      });
    } else if (roll < 0.75) {
      run = lifecycle.appendRunResponseChunk(run, text(random) || "chunk");
    } else if (roll < 0.85) {
      run = lifecycle.appendRunActivity(run, [
        {
          path: pick(random, ["src/a.ts", "README.md", "漢字.txt"]),
          operation: pick(random, ["created", "modified", "deleted"]),
          detectedAt: clock,
          ...(random() < 0.5 ? { addedLines: 2, removedLines: 1, diffLines: [{ kind: "added", text: "x" }, { kind: "removed", text: "y" }] } : {}),
        },
      ]);
    } else if (planned) {
      run = lifecycle.appendRunPlanChunk(run, text(random) || "plan");
    }
  }
  const end = random();
  if (end < 0.35) return run;
  if (end < 0.55) return lifecycle.completeRunEvent(lifecycle.finalizeResponseSegments(run), int(random, 0, 9000));
  if (end < 0.7) return lifecycle.failRunEvent(run, "Run failed", random() < 0.5 ? text(random) : undefined, 55);
  if (end < 0.85) return lifecycle.cancelRunEvent(run, 7);
  return lifecycle.finalizePlanBlock(run, text(random));
}

function events(): Record<string, unknown>[] {
  const result: Record<string, unknown>[] = [];
  let turnId = int(random, 0, 3);
  const count = int(random, 0, 7);
  for (let index = 0; index < count; index += 1) {
    const roll = random();
    const createdAt = random() < 0.1 ? pick(random, [1.5, 0, -1, 1e21, 1_700_000_000_000.123, 8.64e15 + 1]) : (clock += 17);
    if (roll < 0.25) {
      turnId += 1;
      result.push({ id: id(), type: "user", createdAt, prompt: text(random), turnId });
    } else if (roll < 0.45) {
      const chunks = random() < 0.4 ? [text(random), text(random)] : [];
      result.push({ id: id(), type: "assistant", createdAt, content: text(random), contentChunks: chunks, turnId });
    } else if (roll < 0.55) {
      result.push({ id: id(), type: pick(random, ["system", "error"]), createdAt, title: text(random), content: text(random) });
    } else if (roll < 0.7) {
      const shell: Record<string, unknown> = {
        id: id(),
        createdAt,
        type: "shell",
        command: text(random),
        lines: random() < 0.5 ? [] : [text(random), text(random)],
        stderrLines: random() < 0.7 ? [] : [text(random)],
        status: pick(random, ["running", "completed", "failed"]),
        exitCode: random() < 0.5 ? null : int(random, 0, 2),
        durationMs: random() < 0.5 ? null : int(random, 0, 900),
      };
      if (random() < 0.5) shell.summary = random() < 0.3 ? null : text(random);
      result.push(shell);
    } else {
      result.push(runEvent(turnId));
    }
  }
  return result;
}

const boundary = () => ({
  files: Object.fromEntries(
    Array.from({ length: int(random, 0, 3) }, (_, index) => [
      pick(random, [`src/file${index}.ts`, "0", "12", "漢字.md", "a b.txt"]),
      { hash: "0123456789abcdef".repeat(4), mode: pick(random, [0o644, 0o755, 0, 0o777]) },
    ]),
  ),
  complete: random() < 0.8,
  skipped: random() < 0.8 ? [] : ["big.bin"],
});

const image = () => ({
  path: pick(random, ["/tmp/a.png", "C:\\shots\\b.jpg"]),
  mediaType: pick(random, ["image/png", "image/jpeg", "image/webp", "image/gif"]),
  name: pick(random, ["a.png", "b.jpg"]),
  bytes: int(random, 0, 50_000),
});

const UI_STATES = [
  { kind: "IDLE" },
  { kind: "THINKING", turnId: 3 },
  { kind: "RESPONDING", turnId: 3 },
  { kind: "AWAITING_USER_ACTION", turnId: 4, question: "Which file?" },
  { kind: "ERROR", turnId: 2, message: "bad" },
  { kind: "SHELL_RUNNING", shellId: 5 },
];
const PLANS = [
  { kind: "idle" },
  { kind: "generating", originalPrompt: "p", executionMode: "suggest", constraints: [], planFilePath: null, currentPlan: null, pendingFeedback: null },
  { originalPrompt: "p", executionMode: "auto-edit", constraints: ["c"], planFilePath: null, kind: "awaiting_action", currentPlan: "the plan" },
  { originalPrompt: "p", executionMode: "full-auto", constraints: [], planFilePath: "/tmp/plan.md", kind: "collecting_feedback", currentPlan: "v1", mode: "constraints" },
  { originalPrompt: "p", executionMode: "full-auto", constraints: [], planFilePath: "/tmp/plan.md", kind: "executing", currentPlan: "v1" },
];

function snapshot(): Record<string, unknown> {
  const draft = text(random);
  const result: Record<string, unknown> = {
    version: 1,
    events: events(),
    uiState: clone(pick(random, UI_STATES)),
    plan: clone(pick(random, PLANS)),
    draft,
    cursor: int(random, 0, draft.length),
    history: Array.from({ length: int(random, 0, 3) }, () => text(random)),
    pastes: Array.from({ length: int(random, 0, 2) }, (_, index) => [`[Pasted Content ${index}]`, [text(random)]]),
    images: Array.from({ length: int(random, 0, 2) }, (_, index) => [`[Image #${index}]`, image()]),
    files: Array.from({ length: int(random, 0, 2) }, (_, index) => [
      `@file${index}`,
      { path: `src/f${index}.ts`, ...(random() < 0.5 ? { content: text(random) } : {}), ...(random() < 0.5 ? { hash: "ab".repeat(32) } : {}) },
    ]),
    queue: Array.from({ length: int(random, 0, 2) }, (_, index) => ({
      id: `q-${index}-${int(random, 0, 9)}`,
      display: text(random),
      submitted: text(random),
      images: random() < 0.5 ? [] : [image()],
      createdAt: clock,
    })),
    checkpoints: Array.from({ length: int(random, 0, 2) }, (_, index) => ({
      id: `cp-${index}`,
      turnId: index + 1,
      messageCount: index * 2,
      prompt: text(random),
      before: boundary(),
      ...(random() < 0.5 ? { after: boundary() } : {}),
      ...(random() < 0.3 ? { recoveryInvalidated: random() < 0.5 } : {}),
    })),
  };
  if (random() < 0.3) result.restoredFileBoundary = boundary();
  // Events share runtime objects; every snapshot owns its own copy.
  return clone(result);
}

/** Every [parent, key] location inside `value`, objects and arrays alike. */
function locations(value: unknown, out: [Record<string, unknown> | unknown[], string | number][] = []) {
  if (Array.isArray(value)) {
    value.forEach((item, index) => {
      out.push([value, index]);
      locations(item, out);
    });
  } else if (value && typeof value === "object") {
    for (const [key, item] of Object.entries(value)) {
      out.push([value as Record<string, unknown>, key]);
      locations(item, out);
    }
  }
  return out;
}

const UNKNOWN_VALUES = [{ nested: true }, [1, "x", null], 1.5, "future", null, 0, false, 1e21];

/** Adds keys this version does not know, and null optional values, all through the snapshot. */
function sprinkleUnknown(value: Record<string, unknown>): void {
  const objects = locations(value)
    .map(([parent, key]) => (parent as Record<string, unknown>)[key as string])
    .filter((item): item is Record<string, unknown> => !!item && typeof item === "object" && !Array.isArray(item));
  objects.push(value);
  for (const target of objects) {
    if (random() < 0.15) target[pick(random, ["futureField", "zeta", "0", "7", "x-extra"])] = clone(pick(random, UNKNOWN_VALUES));
  }
  for (const event of value.events as Record<string, unknown>[]) {
    if (event.type === "run" && random() < 0.4) {
      event[pick(random, ["activitySummary", "approvedPlan", "lastStreamSeq", "responsePresentation"])] = null;
    }
    if (event.type === "run" && random() < 0.2) delete event.durationMs;
    if (event.type === "shell" && random() < 0.3) delete event[pick(random, ["exitCode", "durationMs"])];
    for (const tool of (event.toolActivities as Record<string, unknown>[] | undefined) ?? []) {
      if (random() < 0.3) tool[pick(random, ["outputTruncated", "streamSeq", "authorization"])] = null;
    }
  }
  for (const [, file] of value.files as [string, Record<string, unknown>][]) {
    if (random() < 0.3) file.hash = null;
  }
}

const turnsOf = (value: Record<string, unknown>) => [
  -1,
  0,
  1,
  2,
  3,
  ...(value.events as { turnId?: number }[]).map((event) => event.turnId ?? 0),
  99,
];

const snapshots: unknown[] = [];
for (let index = 0; index < 160; index += 1) {
  const input = snapshot();
  if (index % 4 !== 0) sprinkleUnknown(input);
  const parsed = workbench.parseWorkbench(clone(input));
  const record: Record<string, unknown> = { input: clone(input), parsed: parsed ? clone(parsed) : null };
  if (parsed) {
    const restored = workbench.restoredEvents(parsed.events);
    record.restored = clone({ ...parsed, events: restored, uiState: { kind: "IDLE" } });
    record.before = [...new Set(turnsOf(input))].map((turn) => ({
      turn,
      ids: workbench.eventsBeforeTurn(parsed.events, turn).map((event: { id: number }) => event.id),
    }));
    record.inspection = workbench.inspectionEntries(parsed.events);
    record.inspectionRestored = workbench.inspectionEntries(restored);
  }
  snapshots.push(record);
}

// ─── Mutations ────────────────────────────────────────────────────────────────

const MUTATION_VALUES = [null, true, false, 0, -1, 1.5, "x", "", "bogus", [], {}, 2 ** 53, 1e21, ["x"], [1], { id: "x" }];

function smallSnapshot(): Record<string, unknown> {
  let value = snapshot();
  while ((value.events as unknown[]).length < 2 || JSON.stringify(value).length > 9000) value = snapshot();
  return value;
}

const mutations: unknown[] = [];
const bases: Record<string, unknown>[] = Array.from({ length: 6 }, smallSnapshot);

/** Every path (keys from the root) inside `value`. */
function paths(value: unknown, prefix: (string | number)[] = [], out: (string | number)[][] = []) {
  if (Array.isArray(value)) {
    value.forEach((item, index) => {
      out.push([...prefix, index]);
      paths(item, [...prefix, index], out);
    });
  } else if (value && typeof value === "object") {
    for (const [key, item] of Object.entries(value)) {
      out.push([...prefix, key]);
      paths(item, [...prefix, key], out);
    }
  }
  return out;
}

for (let index = 0; index < 1400; index += 1) {
  const base = index % bases.length;
  const input = clone(bases[base] as Record<string, unknown>);
  const all = paths(input);
  const path = all[int(random, 0, all.length - 1)] as (string | number)[];
  let parent: unknown = input;
  for (const key of path.slice(0, -1)) parent = (parent as Record<string, unknown>)[key as string];
  const key = path[path.length - 1] as string | number;
  const roll = random();
  let change: Record<string, unknown>;
  if (roll < 0.3) {
    if (Array.isArray(parent)) parent.splice(key as number, 1);
    else delete (parent as Record<string, unknown>)[key as string];
    change = { op: "delete", path };
  } else if (roll < 0.4 && Array.isArray(parent)) {
    parent.push(clone(parent[key as number]));
    change = { op: "duplicate", path };
  } else {
    const value = clone(pick(random, MUTATION_VALUES));
    (parent as Record<string, unknown>)[key as string] = value;
    change = { op: "set", path, value };
  }
  const parsed = workbench.parseWorkbench(clone(input));
  if (parsed) {
    // The reference returns the input itself with only the UI state and plan replaced, so
    // those two are all the golden needs to record.
    const expected = JSON.stringify({ ...input, uiState: parsed.uiState, plan: parsed.plan });
    if (JSON.stringify(parsed) !== expected) throw new Error(`parseWorkbench changed more than uiState and plan: ${index}`);
  }
  mutations.push({ base, change, accepted: !!parsed, ...(parsed ? { uiState: clone(parsed.uiState), plan: clone(parsed.plan) } : {}) });
}

// ─── Tool output budget ────────────────────────────────────────────────────────

const UNITS = ["a", "é", "字", "😀", "a字", "é😀"];
const budgets: unknown[] = [];
for (let sequence = 0; sequence < 40; sequence += 1) {
  const budget = new workbench.ToolOutputBudget();
  const steps: unknown[] = [];
  const many = sequence % 5 === 0;
  for (let step = 0; step < (many ? 45 : int(random, 1, 8)); step += 1) {
    const unit = pick(random, UNITS);
    const target = pick(random, [0, 10, 1000, 262_144, 262_145, 262_146, 262_147, 300_000, 400_000]);
    const count = Math.max(0, Math.floor(target / Buffer.byteLength(unit)) + int(random, -2, 2));
    const bom = random() < 0.2;
    const tool: Record<string, unknown> = {
      id: many ? `tool-${step}` : `tool-${int(random, 1, 3)}`,
      command: "echo",
      status: "completed",
      startedAt: 1,
    };
    const hasOutput = random() < 0.9;
    if (hasOutput) tool.output = `${bom ? "\ufeff" : ""}${unit.repeat(count)}`;
    if (random() < 0.3) tool.outputTruncated = random() < 0.5;
    const result = budget.bound(tool);
    steps.push({
      id: tool.id,
      unit,
      count: hasOutput ? count : null,
      bom,
      outputTruncated: tool.outputTruncated ?? null,
      result: {
        hasOutput: result.output !== undefined,
        bytes: result.output === undefined ? 0 : Buffer.byteLength(result.output),
        utf16: result.output?.length ?? 0,
        tail: result.output === undefined ? "" : Array.from(result.output as string).slice(-6).join(""),
        startsWithBom: result.output?.startsWith("\ufeff") ?? false,
        outputTruncated: result.outputTruncated ?? null,
      },
    });
  }
  budgets.push({ steps });
}

writeGolden("core", "session_model_workbench_snapshots.json", { snapshots });
writeGolden("core", "session_model_workbench_mutations.json", { bases, mutations });
writeGolden("core", "session_model_workbench_budget.json", { budgets, toolOutputBytes: workbench.TOOL_OUTPUT_BYTES });

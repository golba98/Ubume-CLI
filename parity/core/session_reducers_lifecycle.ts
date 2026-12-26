/**
 * Goldens for `ubume_core::session::chat_lifecycle`:
 *
 * - questions: `extractAssistantActionRequired` over crafted `[ACTION REQUIRED]` blocks and
 *   `[QUESTION]:` lines and the shared hostile text corpus.
 * - followUps: `buildFollowUpPrompt`.
 * - uiStates: `reduceUIState` for every state against every action, with whether the
 *   reference returned the same object.
 * - creates: `createRunEvent` with each optional parameter present or missing.
 * - runs: random operation sequences on one run (plan, reply, tool, file and thinking
 *   updates, segment and plan finalization, complete, fail, cancel), with the run after each.
 * - thinking: one progress entry growing through many readable boundaries; each step names
 *   how many code points of `full` the update holds, and sometimes a second, rewritten text.
 * - many: more progress entries than a run keeps.
 * - statics: `appendStaticEvents` over random notice and error lists.
 *
 * `runs` goes to `session_reducers_runs.json`, the rest to `session_reducers_lifecycle.json`.
 *
 * The clock moves on every read, so a time taken in the wrong place shows up as a mismatch.
 * Runs are recorded without their resolved runtime, which never changes, and as a digest of
 * their canonical JSON after each step (`digest` in `session_reducers_corpus.ts`), in full
 * only at the end of a sequence, which keeps the golden small.
 */
import { int, load, pick, rng, writeGolden } from "../lib.ts";
import {
  clock,
  digest,
  fileActivity,
  installTickingClock,
  progressUpdater,
  thinkingText,
  toolActivity,
  withoutRuntime,
} from "./session_reducers_corpus.ts";
import { TEXTS, text } from "./session_model_corpus.ts";

for (const key of Object.keys(process.env)) {
  if (key.startsWith("UBUME_")) delete process.env[key];
}
installTickingClock();

const lifecycle = await load("src/session/chatLifecycle.ts");
const runtimeConfig = await load("src/config/runtimeConfig.ts");

const random = rng(2026_12_09);
const runtime = runtimeConfig.resolveRuntimeConfig(runtimeConfig.DEFAULT_RUNTIME_CONFIG);

// ─── questions ────────────────────────────────────────────────────────────────

const BLOCK_PARTS = {
  rule: ["=====", "**=====**", "*===*", "=", "***===***", "== =="],
  space: ["", " ", "  \t", " ", "　", " \r"],
  action: ["[ACTION REQUIRED]", "**[ACTION REQUIRED]**", "[action required]", "[Action Required]", "[ACTION  REQUIRED]"],
  question: ["Verification Question:", "**Verification Question:**", "VERIFICATION QUESTION:", "Verification Queſtion:", "verification question:"],
  body: ["Is this right?", "  Is **this** right?\n\n  Really?  ", "", "\n", "line1\nline2\n**bold**", "😀 wide 漢字?", "a\r\nb"],
};

function actionBlock(): string {
  const rule = () => pick(random, BLOCK_PARTS.rule);
  const space = () => pick(random, BLOCK_PARTS.space);
  return [
    pick(random, ["", "Intro\n", "Intro text.\n\n", text(random)]),
    `${rule()}${space()}\n${pick(random, BLOCK_PARTS.action)}${space()}\n`,
    `${pick(random, BLOCK_PARTS.question)}${space()}\n${pick(random, BLOCK_PARTS.body)}\n${rule()}`,
    pick(random, ["", "\nOutro", "\n\nMore text\n=====", text(random)]),
  ].join("");
}

function questionLine(): string {
  return [
    pick(random, ["", "Done.\n", text(random)]),
    pick(random, ["[QUESTION]:", "[QUESTION]: ", "[question]:", "[QUESTION] :", "[QUESTION]:\t "]),
    pick(random, ["Which file?", "  spaced  ", "", "\n", "\nnext line", "  after", "   ", "  ", "😀?"]),
    pick(random, ["", "\nmore", "[QUESTION]: second?", text(random)]),
  ].join("");
}

const questionInputs: string[] = [...TEXTS];
for (let index = 0; index < 500; index += 1) questionInputs.push(actionBlock());
for (let index = 0; index < 300; index += 1) questionInputs.push(questionLine());
for (let index = 0; index < 100; index += 1) questionInputs.push(text(random));
const questions = questionInputs.map((input) => ({
  input,
  output: lifecycle.extractAssistantActionRequired(input),
}));

const followUps = Array.from({ length: 20 }, () => {
  const params = { originalPrompt: text(random), assistantQuestion: text(random), userAnswer: text(random) };
  return { params, output: lifecycle.buildFollowUpPrompt(params) };
});

// ─── UI states ────────────────────────────────────────────────────────────────

const STATES = [
  { kind: "IDLE" },
  ...[1, 2].flatMap((turnId) => [
    { kind: "THINKING", turnId },
    { kind: "RESPONDING", turnId },
    { kind: "ANSWER_VISIBLE", turnId },
    { kind: "AWAITING_USER_ACTION", turnId, question: "Continue?" },
    { kind: "ERROR", turnId, message: "bad" },
  ]),
  { kind: "SHELL_RUNNING", shellId: 1 },
  { kind: "SHELL_RUNNING", shellId: 2 },
];
const ACTIONS = [
  ...[1, 2].flatMap((turnId) => [
    { type: "PROMPT_RUN_STARTED", turnId },
    { type: "FIRST_ASSISTANT_DELTA", turnId },
    { type: "FINAL_ANSWER_VISIBLE", turnId },
    { type: "RUN_COMPLETED", turnId },
    { type: "RUN_FAILED", turnId, message: "boom" },
    { type: "RUN_FAILED", turnId, message: "" },
    { type: "RUN_CANCELED", turnId },
    { type: "AWAITING_USER_ACTION", turnId, question: "Proceed?" },
  ]),
  { type: "DISMISS_TRANSIENT" },
  { type: "DISMISS_TRANSIENT", onlyError: true },
  { type: "DISMISS_TRANSIENT", onlyError: false },
  { type: "SHELL_STARTED", shellId: 1 },
  { type: "SHELL_FINISHED", shellId: 1 },
  { type: "SHELL_FINISHED", shellId: 2 },
];
const uiStates = STATES.flatMap((state) =>
  ACTIONS.map((action) => {
    const next = lifecycle.reduceUIState(state, action);
    return { state, action, next, same: next === state };
  }),
);

// ─── run creation ─────────────────────────────────────────────────────────────

function createParams(): Record<string, unknown> {
  const params: Record<string, unknown> = {
    id: int(random, 1, 500),
    backendId: pick(random, ["codex-subprocess", "claude-code", "local"]),
    backendLabel: pick(random, ["Ubume", "Claude Code", text(random)]),
    prompt: text(random),
    turnId: int(random, 1, 200),
  };
  if (random() < 0.5) params.startedAtMs = 1_700_000_000_000 + int(random, 0, 9_999);
  if (random() < 0.3) params.approvedPlan = pick(random, ["", "1. Inspect\n2. Fix", text(random)]);
  if (random() < 0.5) params.responsePresentation = pick(random, ["assistant", "plan"]);
  return params;
}

const creates = Array.from({ length: 60 }, () => {
  clock.now = 1_700_000_100_000 + int(random, 0, 99_999);
  const params = createParams();
  const startNow = clock.now;
  const run = lifecycle.createRunEvent({ ...params, runtime });
  return { params, now: startNow, run: withoutRuntime(run) };
});

// ─── run sequences ────────────────────────────────────────────────────────────

type Op = Record<string, unknown> & { op: string };

function randomOp(nextProgress: () => unknown, toolIds: string[]): Op {
  const roll = random();
  if (roll < 0.16) return { op: "response", chunk: pick(random, ["", "Hello", " world", "\n", text(random)]) };
  if (roll < 0.28) return { op: "plan", chunk: pick(random, ["", "1. Inspect\n", "2. Fix", "   ", text(random)]) };
  if (roll < 0.42) {
    const id = random() < 0.7 && toolIds.length > 0 ? pick(random, toolIds) : `tool-${int(random, 1, 6)}`;
    if (!toolIds.includes(id)) toolIds.push(id);
    return { op: "tool", activity: toolActivity(random, id) };
  }
  if (roll < 0.5) return { op: "activity", activity: fileActivity(random) };
  if (roll < 0.68) {
    return { op: "thinking", updates: Array.from({ length: int(random, 0, 3) }, nextProgress) };
  }
  if (roll < 0.76) {
    const op: Op = { op: "segments" };
    if (random() < 0.6) op.finalResponse = pick(random, ["", "Final answer.", text(random)]);
    return op;
  }
  if (roll < 0.82) {
    const op: Op = { op: "finalizePlan" };
    if (random() < 0.6) op.finalPlan = pick(random, ["", "   ", "1. Final plan", text(random)]);
    return op;
  }
  const ending = pick(random, ["complete", "fail", "cancel"]);
  const op: Op = { op: ending };
  if (random() < 0.5) op.durationMs = int(random, 0, 99_999);
  if (ending === "fail") {
    if (random() < 0.6) op.summary = pick(random, ["Run failed", "", "Provider exploded"]);
    if (random() < 0.6) op.errorMessage = pick(random, ["", "boom", text(random)]);
  }
  return op;
}

function applyOp(run: unknown, op: Op): unknown {
  switch (op.op) {
    case "response":
      return lifecycle.appendRunResponseChunk(run, op.chunk);
    case "plan":
      return lifecycle.appendRunPlanChunk(run, op.chunk);
    case "tool":
      return lifecycle.upsertRunToolActivity(run, op.activity);
    case "activity":
      return lifecycle.appendRunActivity(run, op.activity);
    case "thinking":
      return lifecycle.appendRunThinking(run, op.updates);
    case "segments":
      return lifecycle.finalizeResponseSegments(run, op.finalResponse);
    case "finalizePlan":
      return lifecycle.finalizePlanBlock(run, op.finalPlan);
    case "complete":
      return lifecycle.completeRunEvent(run, op.durationMs);
    case "fail":
      return lifecycle.failRunEvent(run, op.summary, op.errorMessage, op.durationMs);
    default:
      return lifecycle.cancelRunEvent(run, op.durationMs);
  }
}

/** A run as tests in the reference build it by hand: optional stream fields left out. */
function bareRun(params: Record<string, unknown>): Record<string, unknown> {
  const run = lifecycle.createRunEvent({ ...params, runtime });
  for (const key of ["streamItems", "responseSegments", "lastStreamSeq", "activeResponseSegmentId", "plan", "approvedPlan", "responsePresentation"]) {
    if (random() < 0.5) delete run[key];
  }
  return run;
}

const runs = Array.from({ length: 420 }, (_, index) => {
  clock.now = 1_700_001_000_000 + index * 1_000_000;
  const params = createParams();
  if (index % 3 === 0) params.responsePresentation = "plan";
  const start = index % 4 === 3 ? bareRun(params) : lifecycle.createRunEvent({ ...params, runtime });
  const nextProgress = progressUpdater(random);
  const toolIds: string[] = [];
  let run = start;
  const steps: { op: Op; now: number; hash: string }[] = [];
  const length = int(random, 1, 30);
  for (let step = 0; step < length; step += 1) {
    clock.now += int(random, 0, 3_000);
    const op = randomOp(nextProgress, toolIds);
    const now = clock.now;
    run = applyOp(run, op);
    steps.push({ op, now, hash: digest(withoutRuntime(run as Record<string, unknown>)) });
  }
  return { start: withoutRuntime(start), steps, final: withoutRuntime(run as Record<string, unknown>) };
});

// Long thinking streams: one entry grows character by character through many boundaries.
const thinking = Array.from({ length: 80 }, (_, index) => {
  clock.now = 1_800_000_000_000 + index * 1_000_000;
  let run = lifecycle.createRunEvent({ ...createParams(), runtime });
  const start = withoutRuntime(run);
  // Cut at code points: a Rust string cannot hold half a surrogate pair.
  const full = Array.from(thinkingText(random, int(random, 10, 60)));
  const steps: { at: number; source: string; rewrite?: string; now: number; hash: string }[] = [];
  let at = 0;
  while (at < full.length) {
    at = Math.min(full.length, at + int(random, 1, 40));
    const source = random() < 0.9 ? "reasoning" : pick(random, ["stdout", "transcript", "todo"]);
    const updates = [{ id: "p1", source, text: full.slice(0, at).join("") }];
    const step: { at: number; source: string; rewrite?: string; now: number; hash: string } = {
      at,
      source,
      now: clock.now,
      hash: "",
    };
    if (random() < 0.1) {
      step.rewrite = thinkingText(random);
      updates.push({ id: "p1", source: "reasoning", text: step.rewrite });
    }
    run = lifecycle.appendRunThinking(run, updates);
    step.hash = digest(withoutRuntime(run));
    steps.push(step);
  }
  return { start, full: full.join(""), steps, final: withoutRuntime(run) };
});

// More entries than the run keeps.
clock.now = 1_900_000_000_000;
const manyStart = lifecycle.createRunEvent({ ...createParams(), runtime });
const manyUpdates = Array.from({ length: 2_030 }, (_, index) => ({ id: `e${index}`, source: "reasoning", text: `t${index}` }));
const manyNow = clock.now;
const manyRun = lifecycle.appendRunThinking(manyStart, manyUpdates);
const many = {
  start: withoutRuntime(manyStart),
  count: manyUpdates.length,
  now: manyNow,
  run: {
    ...withoutRuntime(manyRun),
    progressEntries: [manyRun.progressEntries[0], manyRun.progressEntries.at(-1)],
    progressEntriesLength: manyRun.progressEntries.length,
    streamItemsLength: manyRun.streamItems.length,
    streamItems: manyRun.streamItems.slice(-3),
  },
};

// ─── static events ────────────────────────────────────────────────────────────

function notice(id: number): Record<string, unknown> {
  return {
    id,
    type: pick(random, ["system", "error", "system", "user"]),
    createdAt: id,
    title: pick(random, ["T1", "T2", "Same"]),
    content: pick(random, ["C1", "C2", "Same"]),
    ...(random() < 0.2 ? { prompt: "p", turnId: 1 } : {}),
  };
}
const statics = Array.from({ length: 300 }, () => {
  let id = 0;
  const events = Array.from({ length: int(random, 0, 4) }, () => notice((id += 1)));
  const additions = Array.from({ length: int(random, 0, 6) }, () => notice((id += 1)));
  const fixed = (event: Record<string, unknown>) =>
    event.type === "user"
      ? { id: event.id, type: "user", createdAt: event.createdAt, prompt: "p", turnId: 1 }
      : { id: event.id, type: event.type, createdAt: event.createdAt, title: event.title, content: event.content };
  const base = events.map(fixed);
  const added = additions.map(fixed);
  return { events: base, additions: added, output: lifecycle.appendStaticEvents(base, added).map((event: { id: number }) => event.id) };
});

writeGolden("core", "session_reducers_runs.json", { tick: 7, runtime, runs });
writeGolden("core", "session_reducers_lifecycle.json", {
  tick: 7,
  runtime,
  questions,
  followUps,
  uiStates,
  creates,
  thinking,
  many,
  statics,
  truncationNotice: lifecycle.RUN_OUTPUT_TRUNCATION_NOTICE,
});

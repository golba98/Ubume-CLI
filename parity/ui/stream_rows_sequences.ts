/**
 * Goldens for the running and finished turns of the transcript (`measure/nativeTranscript.ts`,
 * `streamRows.ts`, `timelineItems.ts`): the reference's real session reducer is driven through
 * generated sequences (prompts, reasoning, progress, tools starting and ending in every order,
 * bursts around the compaction limits, response segments, plans, approvals, questions, failures,
 * cancellations, shell commands, file activity) and `buildNativeTranscriptParts` is recorded after
 * every step for the committed history and for the live turn, the way `TranscriptShell` builds
 * them. After a step, extra builds change exactly one option (width, verbose mode, workspace
 * root) on the same warm caches and come back, which catches a cache key that misses a field.
 *
 * Each file holds a pool of encoded rows and of events (run events without their runtime, put
 * back from `runRuntime`), and sequences of steps that refer into the pools. The script also
 * builds every step again with cold caches and reports (stderr) any step where warm and cold
 * differ in the reference itself.
 *
 *   bun parity/ui/stream_rows_sequences.ts
 */
import { isolate, load, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { documentText } from "./markdown_corpus.ts";
import {
  clock, COMMANDS, deltas, hostile, int, type Json, planText, Pool, pick, reasoningText, sampleText, streamCut, SUMMARIES,
  WIDTHS,
} from "./stream_rows_corpus.ts";

isolate();
for (const key of Object.keys(process.env)) if (key.startsWith("UBUME_") && key.includes("LOGO")) delete process.env[key];
const session = await load("src/session/appSession.ts");
const lifecycle = await load("src/session/chatLifecycle.ts");
const itemsModule = await load("src/ui/timeline/timelineItems.ts");
const measure = await load("src/ui/timeline/timelineMeasure.ts");
const { createTestRuntime } = await load("src/test/runtimeTestUtils.ts");
const runtime = createTestRuntime();

const FILES = 6;
const SEQUENCES_PER_FILE = 9;
const random = rng(20262201);
const chance = (probability: number) => random() < probability;

let coldMismatches = 0;

type Config = { width: number; verbose: boolean; root: string | null };

function buildAll(state: Json, config: Config, label: string): { s: any; a: any } {
  const staticItems = itemsModule.buildTimelineItems(state.staticEvents);
  const activeItems = itemsModule.buildTimelineItems(state.activeEvents);
  const staticTurnIds = staticItems.flatMap((item: Json) => (item.type === "turn" ? [item.turnId] : []));
  const activeTurnIds = activeItems.flatMap((item: Json) => (item.type === "turn" ? [item.turnId] : []));
  const allTurnIds = [...staticTurnIds, ...activeTurnIds];
  const activeTurnId = activeTurnIds[0] ?? null;
  const options = { totalWidth: config.width, verboseMode: config.verbose, workspaceRoot: config.root, debugLabel: label };
  const staticParts = measure.buildNativeTranscriptParts(
    itemsModule.buildStaticRenderItems(staticItems, allTurnIds, activeTurnId, null, null),
    options,
  );
  const activeParts = measure.buildNativeTranscriptParts(
    itemsModule.buildActiveRenderItems(activeItems, allTurnIds, state.uiState),
    options,
  );
  return { s: staticParts, a: activeParts };
}

function sameParts(left: Json, right: Json): boolean {
  return JSON.stringify(left) === JSON.stringify(right);
}

// ── Event factories ─────────────────────────────────────────────────────────────────────────

const PROGRESS_SOURCES = ["reasoning", "reasoning", "reasoning", "todo", "stdout", "tool", "stderr", "transcript", "activity"];
const AUTHORIZATIONS = [undefined, undefined, "requested", "pending", "approved", "denied", "cancelled", "executing"];
const FILE_PATHS = ["src/app.ts", "README.md", "a/b/c/d/e/f/g.ts", "漢字/ファイル.ts", "x".repeat(90), "space name.md"];

function userEvent(turnId: number, prompt: string): Json {
  return { id: turnId * 10 + 1, type: "user", createdAt: clock.now, prompt, turnId };
}

function assistantFactory(turnId: number, chunk?: string): () => Json {
  return () => ({
    id: turnId * 10 + 3,
    type: "assistant",
    createdAt: clock.now,
    content: "",
    contentChunks: chunk === undefined ? [] : [chunk],
    turnId,
  });
}

type Turn = {
  turnId: number;
  runId: number;
  plan: boolean;
  doc: string[]; // pending answer deltas
  planDoc: string[];
  toolCount: number;
  progressCount: number;
  openTools: Json[]; // tools known to the reducer, by id, with their last sent form
  finalized: boolean;
};

function driveSequence(index: number, pool: Pool): Json {
  let state = session.createInitialSessionState();
  const steps: { note: string; state: Json; configs: Config[] }[] = [];
  const baseWidth = index % 5 === 0 ? pick(random, WIDTHS) : pick(random, [40, 60, 72, 80, 100, 120, 160, 200, ...WIDTHS]);
  const base: Config = { width: baseWidth, verbose: chance(0.3), root: chance(0.5) ? "/work/space" : null };
  let turnCounter = 0;
  let shellCounter = 0;
  let turn: Turn | null = null;

  const record = (note: string) => {
    const configs: Config[] = [base];
    if (chance(0.5)) {
      // One option at a time on the same warm caches, then back to the base.
      const kind = pick(random, ["width", "verbose", "root", "width", "verbose"]);
      if (kind === "width") configs.push({ ...base, width: pick(random, [Math.max(1, base.width - int(random, 1, 5)), base.width + int(random, 1, 9), ...WIDTHS]) });
      else if (kind === "verbose") configs.push({ ...base, verbose: !base.verbose });
      else configs.push({ ...base, root: base.root ? null : "/work/space" });
      configs.push(base);
    }
    steps.push({ note, state, configs });
  };

  const dispatch = (action: Json) => {
    clock.now += pick(random, [0, 1, 7, 250, 999, 1000, 1500, 61000, 3_600_000]);
    state = session.reduceSessionState(state, action);
  };

  const startTurn = () => {
    turnCounter += 1;
    const turnId = turnCounter;
    const planMode = chance(0.25);
    const approved = !planMode && chance(0.12) ? planText(random) : undefined;
    const prompt = sampleText(random);
    const run = lifecycle.createRunEvent({
      id: turnId * 10 + 2,
      backendId: "codex-subprocess",
      backendLabel: pick(random, ["Ubume", "Codex CLI", "Claude Code", "漢字"]),
      runtime,
      prompt,
      turnId,
      responsePresentation: planMode ? "plan" : chance(0.9) ? "assistant" : undefined,
      approvedPlan: approved,
    });
    clock.now += 5;
    dispatch({ type: "SUBMIT_PROMPT_RUN", events: [userEvent(turnId, prompt), run], turnId, runId: run.id });
    turn = {
      turnId,
      runId: run.id,
      plan: planMode,
      doc: deltas(random, streamCut(random, documentText(random, 4)) || "Answer."),
      planDoc: deltas(random, planText(random)),
      toolCount: 0,
      progressCount: 0,
      openTools: [],
      finalized: false,
    };
    record(`start turn ${turnId}${planMode ? " (plan)" : ""}${approved ? " (approved plan)" : ""}`);
  };

  const newTool = (): Json => {
    const t = turn!;
    t.toolCount += 1;
    const tool: Json = {
      id: `tool-${t.turnId}-${t.toolCount}`,
      command: pick(random, COMMANDS),
      status: "running",
      startedAt: clock.now,
    };
    if (chance(0.25)) tool.authorization = pick(random, AUTHORIZATIONS);
    if (chance(0.15)) tool.summary = pick(random, SUMMARIES);
    return tool;
  };

  const progressUpdate = (): Json => {
    const t = turn!;
    // Either a new progress item or a growing one.
    const grow = t.progressCount > 0 && chance(0.55);
    const id = grow ? `progress-${t.turnId}-${t.progressCount}` : `progress-${t.turnId}-${++t.progressCount}`;
    return { id, source: pick(random, PROGRESS_SOURCES), text: reasoningText(random) };
  };

  const liveBatch = () => {
    const t = turn!;
    const updates: Json[] = [];
    for (let i = 0; i < int(random, 1, 5); i += 1) {
      const roll = random();
      if (roll < 0.3 && t.doc.length) updates.push({ type: "assistant", chunk: t.doc.shift()! });
      else if (roll < 0.45 && t.plan && t.planDoc.length) updates.push({ type: "plan", chunk: t.planDoc.shift()! });
      else if (roll < 0.65) updates.push({ type: "progress", update: progressUpdate() });
      else if (roll < 0.85) updates.push({ type: "tool", activity: newTool() });
      else updates.push({ type: "activity", activity: [{ path: pick(random, FILE_PATHS), operation: pick(random, ["created", "modified", "deleted"]), detectedAt: clock.now }] });
    }
    dispatch({
      type: "RUN_APPLY_LIVE_UPDATES",
      turnId: t.turnId,
      runId: t.runId,
      updates,
      assistantEventFactory: (chunk: string) => assistantFactory(t.turnId, chunk)(),
    });
  };

  const finalize = () => {
    const t = turn!;
    const status = pick(random, ["completed", "completed", "completed", "failed", "canceled"]);
    const response = chance(0.6) ? documentText(random, 3) : chance(0.5) ? t.doc.join("") : undefined;
    dispatch({
      type: "FINALIZE_RUN",
      runId: t.runId,
      turnId: t.turnId,
      status,
      message: status === "failed" ? pick(random, ["Run failed", hostile(random), "x".repeat(150), "provider\nerror\u001b[31m!"]) : undefined,
      response,
      durationMs: pick(random, [undefined, 0, 1, 999, 1500, 61000, 3_723_456]),
      responsePresentation: t.plan ? "plan" : "assistant",
      question: status === "completed" && chance(0.15) ? pick(random, ["Proceed?", "Should I delete the old files?\n\nThey are unused.", "x".repeat(120)]) : undefined,
      assistantFactory: assistantFactory(t.turnId, undefined),
    });
    t.finalized = true;
    record(`finalize ${status}`);
  };

  const stepCount = int(random, 8, 22);
  startTurn();
  for (let step = 0; step < stepCount; step += 1) {
    if (!turn || turn.finalized) {
      // Static noise between turns, then another turn.
      if (chance(0.3)) {
        dispatch({
          type: "APPEND_STATIC_EVENT",
          event: { id: 1000 + step, type: chance(0.5) ? "system" : "error", createdAt: clock.now, title: hostile(random), content: hostile(random, 6) },
        });
        record("static notice");
      }
      if (chance(0.25)) {
        shellCounter += 1;
        const shellId = 2000 + shellCounter;
        const shell: Json = { id: shellId, type: "shell", createdAt: clock.now, command: pick(random, COMMANDS), lines: [], stderrLines: [], status: "running", exitCode: null, durationMs: null };
        dispatch({ type: "SET_ACTIVE_EVENTS", events: [shell] });
        dispatch({ type: "UI_ACTION", action: { type: "SHELL_STARTED", shellId } });
        record("shell running");
        dispatch({ type: "UPDATE_SHELL_LINES", shellId, stream: "stdout", lines: [pick(random, ["out", "漢字", "\u001b[32mok\u001b[0m", "x".repeat(150)])] });
        record("shell output");
        const final = { ...shell, status: pick(random, ["completed", "failed", "declined"]), exitCode: pick(random, [0, 1, null]), durationMs: pick(random, [5, 1500, null]), lines: ["out"], summary: chance(0.5) ? pick(random, SUMMARIES) : undefined };
        dispatch({ type: "FINALIZE_SHELL", shellId, finalEvent: final });
        record("shell finished");
        if (turnCounter >= 3) break;
      }
      if (turnCounter >= 3) break;
      startTurn();
      continue;
    }
    const t = turn;
    const roll = random();
    let note = "";
    if (roll < 0.14) {
      dispatch({ type: "RUN_APPLY_PROGRESS_UPDATES", runId: t.runId, updates: [progressUpdate()] });
      note = "progress";
    } else if (roll < 0.34) {
      // A burst of tool starts around the compaction limits.
      const burst = pick(random, [1, 1, 2, 5, 6, 7, 8, 9]);
      const label = pick(random, ["cat src/app.ts", "ls -la", "rg foo src"]);
      for (let i = 0; i < burst; i += 1) {
        const tool = newTool();
        if (burst > 1) tool.command = `${label.split(" ")[0]} file${i}.txt`;
        t.openTools.push(tool);
        dispatch({ type: "RUN_UPSERT_TOOL_ACTIVITY", runId: t.runId, activity: tool });
      }
      note = `tool start x${burst}`;
    } else if (roll < 0.52 && t.openTools.length) {
      // Finish, fail, decline or tweak one field of a tool already known.
      const tool = t.openTools[int(random, 0, t.openTools.length - 1)]!;
      const change = pick(random, ["complete", "complete", "fail", "decline", "summary", "duration", "authorization", "command"]);
      const next: Json = { ...tool };
      if (change === "complete") Object.assign(next, { status: "completed", completedAt: clock.now + pick(random, [0, 5, 999, 1500, 61000]), summary: pick(random, SUMMARIES) });
      else if (change === "fail") Object.assign(next, { status: "failed", completedAt: clock.now + pick(random, [0, 1, 70000]), summary: pick(random, SUMMARIES) });
      else if (change === "decline") Object.assign(next, { status: "declined", completedAt: clock.now + 3 });
      else if (change === "summary") next.summary = pick(random, SUMMARIES);
      else if (change === "duration") next.completedAt = (next.completedAt ?? clock.now) + pick(random, [1, 1000, 59_000, 3_600_000]);
      else if (change === "authorization") next.authorization = pick(random, AUTHORIZATIONS);
      else next.command = pick(random, COMMANDS);
      Object.assign(tool, next);
      dispatch({ type: "RUN_UPSERT_TOOL_ACTIVITY", runId: t.runId, activity: next });
      note = `tool ${change}`;
    } else if (roll < 0.74 && (t.doc.length || t.planDoc.length)) {
      if (t.plan && t.planDoc.length && chance(0.6)) {
        dispatch({ type: "RUN_APPEND_PLAN_DELTA", turnId: t.turnId, runId: t.runId, chunk: t.planDoc.shift()! });
        note = "plan delta";
      } else if (t.doc.length) {
        const chunk = t.doc.shift()!;
        dispatch({ type: "RUN_APPEND_ASSISTANT_DELTA", turnId: t.turnId, runId: t.runId, chunk, eventFactory: assistantFactory(t.turnId, chunk) });
        note = "answer delta";
      }
    } else if (roll < 0.82) {
      liveBatch();
      note = "live batch";
    } else if (roll < 0.87) {
      dispatch({ type: "RUN_APPEND_ACTIVITY", runId: t.runId, activity: [{ path: pick(random, FILE_PATHS), operation: pick(random, ["created", "modified", "deleted"]), detectedAt: clock.now, addedLines: int(random, 0, 50) }] });
      note = "file activity";
    } else if (roll < 0.9) {
      dispatch({ type: "RUN_MARK_FINAL_ANSWER_OBSERVED", turnId: t.turnId, runId: t.runId, response: chance(0.5) ? documentText(random, 2) : undefined });
      note = "final answer observed";
    } else {
      finalize();
      continue;
    }
    record(note);
  }
  if (turn && !(turn as Turn).finalized && chance(0.7)) finalize();

  // Warm pass: one set of caches carried through the whole sequence, as the app runs.
  measure.__clearTimelineMeasureCachesForTests();
  const warm = steps.map((step) =>
    step.configs.map((config: Config) => buildAll(step.state, config, "parity")),
  );
  // Cold pass: empty caches for every build.
  steps.forEach((step, stepIndex) => {
    step.configs.forEach((config: Config, configIndex: number) => {
      measure.__clearTimelineMeasureCachesForTests();
      const cold = buildAll(step.state, config, "parity-cold");
      const built = warm[stepIndex]![configIndex]!;
      if (!sameParts(cold.s, built.s) || !sameParts(cold.a, built.a)) {
        coldMismatches += 1;
        console.error(`warm/cold differ: sequence ${index} step ${stepIndex} (${step.note}) width ${config.width} verbose ${config.verbose}`);
      }
    });
  });
  return {
    index,
    steps: steps.map((step, stepIndex) => ({
      note: step.note,
      static: step.state.staticEvents.map((event: Json) => pool.event(event)),
      active: step.state.activeEvents.map((event: Json) => pool.event(event)),
      ui: step.state.uiState,
      builds: step.configs.map((config: Config, configIndex: number) => ({
        width: config.width,
        verbose: config.verbose,
        root: config.root,
        s: pool.parts(warm[stepIndex]![configIndex]!.s),
        a: pool.parts(warm[stepIndex]![configIndex]!.a),
      })),
    })),
  };
}

for (let file = 0; file < FILES; file += 1) {
  const pool = new Pool();
  const sequences: Json[] = [];
  for (let i = 0; i < SEQUENCES_PER_FILE; i += 1) {
    measure.__clearTimelineMeasureCachesForTests();
    sequences.push(driveSequence(file * SEQUENCES_PER_FILE + i, pool));
  }
  writeGolden("ui", `stream_rows_sequences_${file}.json`, {
    runtime: runtimeInfo(),
    runRuntime: runtime,
    rows: pool.rows,
    events: pool.events,
    sequences,
  });
}
console.error(`warm/cold mismatches in the reference: ${coldMismatches}`);

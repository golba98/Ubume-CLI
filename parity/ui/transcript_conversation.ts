/**
 * Conversations for the `transcript_*` goldens: the reference's real session reducer driven
 * through generated turns (prompts, reasoning, tools, response segments, plans, questions,
 * failures, shell commands, notices). Each recorded step is the reducer's state at that point.
 */
import { load, int, pick } from "../lib.ts";
import { documentText } from "./markdown_corpus.ts";
import {
  clock, COMMANDS, deltas, hostile, type Json, planText, reasoningText, sampleText, streamCut, SUMMARIES,
} from "./stream_rows_corpus.ts";

const session: Json = await load("src/session/appSession.ts");
const lifecycle: Json = await load("src/session/chatLifecycle.ts");
const { createTestRuntime } = await load("src/test/runtimeTestUtils.ts");
export const runtime = createTestRuntime();

export interface Step {
  note: string;
  staticEvents: Json[];
  activeEvents: Json[];
  ui: Json;
}

type Turn = {
  turnId: number;
  runId: number;
  plan: boolean;
  doc: string[];
  planDoc: string[];
  toolCount: number;
  progressCount: number;
  openTools: Json[];
  finalized: boolean;
};

const AUTHORIZATIONS = [undefined, undefined, "requested", "pending", "approved", "denied", "cancelled", "executing"];
const SOURCES = ["reasoning", "reasoning", "reasoning", "todo", "stdout", "tool", "stderr", "transcript", "activity"];
const FILE_PATHS = ["src/app.ts", "README.md", "a/b/c/d/e/f/g.ts", "漢字/ファイル.ts", "x".repeat(90), "space name.md"];

/** Drives one conversation of `stepBudget` operations and returns the state after each. */
export function driveConversation(random: () => number, stepBudget: number, idBase: number, maxTurns = 4): Step[] {
  const chance = (probability: number) => random() < probability;
  let state: Json = session.createInitialSessionState();
  const steps: Step[] = [];
  let turnCounter = 0;
  let shellCounter = 0;
  let turn: Turn | null = null;

  const record = (note: string) => {
    steps.push({ note, staticEvents: state.staticEvents, activeEvents: state.activeEvents, ui: state.uiState });
  };
  const dispatch = (action: Json) => {
    clock.now += pick(random, [0, 1, 7, 250, 999, 1000, 1500, 61000, 3_600_000]);
    state = session.reduceSessionState(state, action);
  };
  const assistantFactory = (turnId: number, chunk?: string) => () => ({
    id: idBase + turnId * 10 + 3, type: "assistant", createdAt: clock.now, content: "", contentChunks: chunk === undefined ? [] : [chunk], turnId,
  });

  const startTurn = () => {
    turnCounter += 1;
    const turnId = idBase + turnCounter;
    const planMode = chance(0.25);
    const prompt = sampleText(random);
    const run = lifecycle.createRunEvent({
      id: turnId * 10 + 2, backendId: "codex-subprocess", backendLabel: pick(random, ["Ubume", "Codex CLI", "Claude Code", "漢字"]),
      runtime, prompt, turnId, responsePresentation: planMode ? "plan" : chance(0.9) ? "assistant" : undefined,
      approvedPlan: !planMode && chance(0.12) ? planText(random) : undefined,
    });
    clock.now += 5;
    dispatch({ type: "SUBMIT_PROMPT_RUN", events: [{ id: turnId * 10 + 1, type: "user", createdAt: clock.now, prompt, turnId }, run], turnId, runId: run.id });
    turn = {
      turnId, runId: run.id, plan: planMode,
      doc: deltas(random, streamCut(random, documentText(random, 4)) || "Answer."),
      planDoc: deltas(random, planText(random)),
      toolCount: 0, progressCount: 0, openTools: [], finalized: false,
    };
    record(`start turn ${turnId}${planMode ? " (plan)" : ""}`);
  };

  const newTool = (): Json => {
    const t = turn!;
    t.toolCount += 1;
    const tool: Json = { id: `tool-${t.turnId}-${t.toolCount}`, command: pick(random, COMMANDS), status: "running", startedAt: clock.now };
    if (chance(0.25)) tool.authorization = pick(random, AUTHORIZATIONS);
    if (chance(0.15)) tool.summary = pick(random, SUMMARIES);
    return tool;
  };
  const progressUpdate = (): Json => {
    const t = turn!;
    const grow = t.progressCount > 0 && chance(0.55);
    const id = grow ? `progress-${t.turnId}-${t.progressCount}` : `progress-${t.turnId}-${++t.progressCount}`;
    return { id, source: pick(random, SOURCES), text: reasoningText(random) };
  };

  const finalize = () => {
    const t = turn!;
    const status = pick(random, ["completed", "completed", "completed", "failed", "canceled"]);
    const response = chance(0.6) ? documentText(random, 3) : chance(0.5) ? t.doc.join("") : undefined;
    dispatch({
      type: "FINALIZE_RUN", runId: t.runId, turnId: t.turnId, status,
      message: status === "failed" ? pick(random, ["Run failed", hostile(random), "x".repeat(150), "provider\nerror\u001b[31m!"]) : undefined,
      response, durationMs: pick(random, [undefined, 0, 1, 999, 1500, 61000, 3_723_456]),
      responsePresentation: t.plan ? "plan" : "assistant",
      question: status === "completed" && chance(0.15) ? pick(random, ["Proceed?", "Should I delete the old files?\n\nThey are unused.", "x".repeat(120)]) : undefined,
      assistantFactory: assistantFactory(t.turnId, undefined),
    });
    t.finalized = true;
    record(`finalize ${status}`);
  };

  startTurn();
  for (let step = 0; step < stepBudget; step += 1) {
    if (!turn || turn.finalized) {
      if (chance(0.35)) {
        dispatch({ type: "APPEND_STATIC_EVENT", event: { id: idBase + 1000 + step, type: chance(0.5) ? "system" : "error", createdAt: clock.now, title: hostile(random), content: hostile(random, 6) } });
        record("static notice");
      }
      if (chance(0.2)) {
        shellCounter += 1;
        const shellId = idBase + 2000 + shellCounter;
        const shell: Json = { id: shellId, type: "shell", createdAt: clock.now, command: pick(random, COMMANDS), lines: [], stderrLines: [], status: "running", exitCode: null, durationMs: null };
        dispatch({ type: "SET_ACTIVE_EVENTS", events: [shell] });
        dispatch({ type: "UI_ACTION", action: { type: "SHELL_STARTED", shellId } });
        record("shell running");
        dispatch({ type: "UPDATE_SHELL_LINES", shellId, stream: "stdout", lines: [pick(random, ["out", "漢字", "\u001b[32mok\u001b[0m", "x".repeat(150)])] });
        record("shell output");
        const final = { ...shell, status: pick(random, ["completed", "failed", "declined"]), exitCode: pick(random, [0, 1, null]), durationMs: pick(random, [5, 1500, null]), lines: ["out"], summary: chance(0.5) ? pick(random, SUMMARIES) : undefined };
        dispatch({ type: "FINALIZE_SHELL", shellId, finalEvent: final });
        record("shell finished");
      }
      if (turnCounter >= maxTurns) break;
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
      const tool = t.openTools[int(random, 0, t.openTools.length - 1)]!;
      const change = pick(random, ["complete", "complete", "fail", "decline", "summary"]);
      const next: Json = { ...tool };
      if (change === "complete") Object.assign(next, { status: "completed", completedAt: clock.now + 5, summary: pick(random, SUMMARIES) });
      else if (change === "fail") Object.assign(next, { status: "failed", completedAt: clock.now + 1, summary: pick(random, SUMMARIES) });
      else if (change === "decline") Object.assign(next, { status: "declined", completedAt: clock.now + 3 });
      else next.summary = pick(random, SUMMARIES);
      Object.assign(tool, next);
      dispatch({ type: "RUN_UPSERT_TOOL_ACTIVITY", runId: t.runId, activity: next });
      note = `tool ${change}`;
    } else if (roll < 0.8 && (t.doc.length || t.planDoc.length)) {
      if (t.plan && t.planDoc.length && chance(0.6)) {
        dispatch({ type: "RUN_APPEND_PLAN_DELTA", turnId: t.turnId, runId: t.runId, chunk: t.planDoc.shift()! });
        note = "plan delta";
      } else if (t.doc.length) {
        const chunk = t.doc.shift()!;
        dispatch({ type: "RUN_APPEND_ASSISTANT_DELTA", turnId: t.turnId, runId: t.runId, chunk, eventFactory: assistantFactory(t.turnId, chunk) });
        note = "answer delta";
      }
    } else if (roll < 0.86) {
      dispatch({ type: "RUN_APPEND_ACTIVITY", runId: t.runId, activity: [{ path: pick(random, FILE_PATHS), operation: pick(random, ["created", "modified", "deleted"]), detectedAt: clock.now, addedLines: int(random, 0, 50) }] });
      note = "file activity";
    } else {
      finalize();
      continue;
    }
    record(note);
  }
  if (turn && !(turn as Turn).finalized && chance(0.5)) finalize();
  return steps;
}

export { documentText };

/**
 * A running turn far taller than any screen: many finished tools, reasoning, an answer and
 * (for `kind` plan) a plan block, or a pending question (`question`) whose card is live.
 */
export function tallTurn(random: () => number, idBase: number, kind: "tools" | "plan" | "question"): Step[] {
  let state: Json = session.createInitialSessionState();
  const steps: Step[] = [];
  const turnId = idBase + 1;
  const prompt = "read every file and summarize\nsecond line of the prompt";
  const run = lifecycle.createRunEvent({
    id: turnId * 10 + 2, backendId: "codex-subprocess", backendLabel: "Ubume", runtime, prompt, turnId,
    responsePresentation: kind === "plan" ? "plan" : "assistant",
  });
  const dispatch = (action: Json) => {
    clock.now += 50;
    state = session.reduceSessionState(state, action);
  };
  const record = (note: string) => steps.push({ note, staticEvents: state.staticEvents, activeEvents: state.activeEvents, ui: state.uiState });
  dispatch({ type: "SUBMIT_PROMPT_RUN", events: [{ id: turnId * 10 + 1, type: "user", createdAt: clock.now, prompt, turnId }, run], turnId, runId: run.id });
  record("start");
  for (let i = 0; i < 30; i += 1) {
    const tool = { id: `tool-${i}`, command: `cat file-${String(i).padStart(3, "0")}.txt`, status: "completed", startedAt: clock.now, completedAt: clock.now + 5 };
    dispatch({ type: "RUN_UPSERT_TOOL_ACTIVITY", runId: run.id, activity: tool });
    if (i % 7 === 0) dispatch({ type: "RUN_APPLY_PROGRESS_UPDATES", runId: run.id, updates: [{ id: `p-${i}`, source: "reasoning", text: `thinking about file ${i}` }] });
  }
  record("tools");
  if (kind === "plan") {
    for (const chunk of deltas(random, planText(random) + "\n" + Array.from({ length: 12 }, (_, i) => `${i + 1}. step ${i}`).join("\n"))) {
      dispatch({ type: "RUN_APPEND_PLAN_DELTA", turnId, runId: run.id, chunk });
    }
    record("plan");
  }
  const answer = documentText(random, 6);
  for (const chunk of deltas(random, answer)) {
    dispatch({ type: "RUN_APPEND_ASSISTANT_DELTA", turnId, runId: run.id, chunk, eventFactory: () => ({ id: turnId * 10 + 3, type: "assistant", createdAt: clock.now, content: "", contentChunks: [chunk], turnId }) });
  }
  record("answer");
  if (kind === "question") {
    dispatch({
      type: "FINALIZE_RUN", runId: run.id, turnId, status: "completed", response: answer, durationMs: 1500, responsePresentation: "assistant",
      question: "Should I delete the old files?\n\nThey are unused.",
      assistantFactory: () => ({ id: turnId * 10 + 3, type: "assistant", createdAt: clock.now, content: "", contentChunks: [], turnId }),
    });
    record("question");
  }
  return steps;
}

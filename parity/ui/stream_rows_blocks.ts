/**
 * Goldens for the building blocks of the running and finished turns: `compactActionBursts`,
 * `collectStreamEvents`, `buildStreamEventRows` (every block kind, forced-stable segments, a last
 * event with a failed run), `buildActionEventRows` (one field of a tool changed at a time on warm
 * caches), `buildActionSummaryRows`, `buildRecordedAnswerRows`, and the stage before measurement
 * in `timelineItems.ts` (grouping, opacity, run phase, render items, the intro item).
 *
 *   bun parity/ui/stream_rows_blocks.ts
 */
import { isolate, load, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { documentText } from "./markdown_corpus.ts";
import {
  clock, COMMANDS, encodeRows, hostile, int, type Json, makeGenerators, pick, planText, sampleText, SUMMARIES, WIDTHS,
} from "./stream_rows_corpus.ts";

isolate();
for (const key of Object.keys(process.env)) if (key.startsWith("UBUME_") && key.includes("LOGO")) delete process.env[key];
const lifecycle = await load("src/session/chatLifecycle.ts");
const measure = await load("src/ui/timeline/timelineMeasure.ts");
const streamRows = await load("src/ui/timeline/measure/streamRows.ts");
const itemsModule = await load("src/ui/timeline/timelineItems.ts");
const turnGroup = await load("src/ui/timeline/TurnGroup.tsx");
const { createTestRuntime } = await load("src/test/runtimeTestUtils.ts");
const runtime = createTestRuntime();
const random = rng(20262203);
const chance = (probability: number) => random() < probability;
const { turnItem, eventItem } = makeGenerators(random, lifecycle, runtime);

const strip = (item: Json): Json => {
  const copy = JSON.parse(JSON.stringify({ ...item, item: { ...item.item, run: item.item.run ? { ...item.item.run, runtime: undefined } : item.item.run } }));
  return copy;
};
const plain = (value: unknown) => JSON.parse(JSON.stringify(value));

/** How events are compared across the two implementations. */
function describeEvent(event: Json): unknown[] {
  switch (event.kind) {
    case "thinking":
      return ["thinking", event.streamSeq, event.block.id, event.block.text, event.block.status];
    case "action":
      return ["action", event.streamSeq, event.tool.id];
    case "response":
      return ["response", event.streamSeq, event.segment.id, event.segment.status, event.segment.chunks.join("")];
    case "plan":
      return ["plan", event.streamSeq, event.planText, event.approved];
    default:
      return ["actionSummary", event.streamSeq, event.id, event.label, event.count];
  }
}

// ── compactActionBursts ─────────────────────────────────────────────────────────────────────
const burstCommands = ["cat a.txt", "ls -la", "rg x src", "git status", "sed -n 1,5p f", "head f", "tree"];
function syntheticEvents(): Json[] {
  const events: Json[] = [];
  let seq = 0;
  const groups = int(random, 1, 5);
  for (let g = 0; g < groups; g += 1) {
    const label = pick(random, burstCommands);
    const size = pick(random, [1, 2, 3, 4, 5, 6, 7, 8, 12]);
    for (let i = 0; i < size; i += 1) {
      seq += 1;
      const status = pick(random, ["completed", "completed", "completed", "completed", "running", "failed", "declined"]);
      const tool: Json = { id: `t${seq}`, command: chance(0.8) ? label : pick(random, COMMANDS), status, startedAt: seq };
      if (status !== "running") tool.completedAt = seq + 1;
      events.push({ kind: "action", streamSeq: seq, tool });
    }
    if (chance(0.5)) {
      seq += 1;
      events.push(chance(0.5)
        ? { kind: "response", streamSeq: seq, segment: { id: `r${seq}`, streamSeq: seq, chunks: ["text"], status: "completed", startedAt: 1 } }
        : { kind: "thinking", streamSeq: seq, block: { id: `b${seq}`, text: "think", sequence: 1, createdAt: 1, updatedAt: 1, status: "completed" } });
    }
  }
  return events;
}
const bursts: Json[] = [];
for (let i = 0; i < 250; i += 1) {
  const events = syntheticEvents();
  const verbose = chance(0.3);
  const finalized = chance(0.7);
  bursts.push({ events, verbose, finalized, out: measure.compactActionBursts(events, verbose, finalized).map(describeEvent) });
}

// ── collectStreamEvents, buildStreamEventRows ───────────────────────────────────────────────
const collect: Json[] = [];
const eventRows: Json[] = [];
function maybeBreak(item: Json): Json {
  // Variations on stored data that the lifecycle never makes.
  const run = item.item.run;
  if (!run) return item;
  const copy = { ...item, item: { ...item.item, run: { ...run } } };
  const r = copy.item.run;
  if (chance(0.08) && r.streamItems?.length) r.streamItems = [...r.streamItems, { streamSeq: 99, kind: pick(random, ["action", "thinking", "response", "plan"]), refId: "missing" }];
  if (chance(0.08) && r.toolActivities.length) r.toolActivities = [...r.toolActivities, { ...r.toolActivities[0], status: pick(random, ["running", "completed", "failed", "declined"]) }];
  if (chance(0.06)) r.plan = { id: "plan-x", streamSeq: 5, chunks: [planText(random)], status: pick(random, ["active", "completed"]), startedAt: 1 };
  if (chance(0.06)) r.approvedPlan = chance(0.5) ? "" : planText(random);
  if (chance(0.05) && r.streamItems) r.streamItems = [...r.streamItems, { streamSeq: 98, kind: "plan", refId: pick(random, ["plan-x", "other"]) }];
  if (chance(0.05)) r.errorMessage = chance(0.5) ? null : hostile(random);
  return copy;
}
for (let i = 0; i < 520; i += 1) {
  const item = maybeBreak(turnItem(int(random, 1, 9), chance(0.5) ? "running" : "done"));
  // The reference reads the run unchecked, so only turns with a run are collected.
  if (!item.item.run) continue;
  const events = streamRows.collectStreamEvents(item);
  collect.push({ item: strip(item), out: events.map(describeEvent) });

  const verbose = chance(0.4);
  const finalized = item.item.run.status !== "running";
  const finalizedFlag = chance(0.8) ? finalized : !finalized;
  const list = measure.compactActionBursts(events, verbose, finalizedFlag);
  const workspaceRoot = chance(0.5) ? "/work/space" : null;
  const width = pick(random, [...WIDTHS, int(random, 1, 220)]);
  const built: Json[] = [];
  measure.__clearTimelineMeasureCachesForTests();
  list.forEach((event: Json, index: number) => {
    const params = {
      isLive: chance(0.4),
      isLastEvent: index === list.length - 1 ? chance(0.7) : chance(0.1),
      innerWidth: chance(0.9) ? width : pick(random, WIDTHS),
      verbose,
      workspaceRoot,
      forceStable: chance(0.3),
    };
    const rows = streamRows.buildStreamEventRows({ item, event, ...params });
    built.push({ index, params, rows: encodeRows(rows) });
  });
  eventRows.push({ item: strip(item), verbose, finalized: finalizedFlag, built });
}

// ── buildActionEventRows: one field at a time ───────────────────────────────────────────────
const actions: Json[] = [];
for (let i = 0; i < 400; i += 1) {
  measure.__clearTimelineMeasureCachesForTests();
  const calls: Json[] = [];
  let tool: Json = {
    id: `tool-${i}`,
    command: pick(random, COMMANDS),
    status: pick(random, ["running", "completed", "failed", "declined"]),
    startedAt: 1000 + i,
  };
  if (tool.status !== "running") tool.completedAt = tool.startedAt + pick(random, [0, 1, 500, 999, 1000, 1500, 59_999, 61_000, 3_600_000, 86_400_000]);
  if (chance(0.5)) tool.summary = chance(0.1) ? null : pick(random, SUMMARIES);
  const base = { keyPrefix: `turn-${int(random, 1, 3)}-action-${int(random, 1, 40)}`, width: pick(random, [...WIDTHS, int(random, 1, 220)]), borderTone: pick(random, ["borderActive", "borderSubtle"]), verbose: chance(0.5), isLive: chance(0.5), streamSeq: int(random, 1, 40) };
  let params: Json = { ...base };
  for (let step = 0; step < int(random, 2, 7); step += 1) {
    const rows = streamRows.buildActionEventRows({ ...params, event: { kind: "action", streamSeq: params.streamSeq, tool } });
    calls.push({ tool: plain(tool), params: plain(params), rows: encodeRows(rows) });
    // Change exactly one thing.
    const change = pick(random, ["status", "completedAt", "summary", "command", "width", "verbose", "isLive", "borderTone", "authorization", "none"]);
    tool = { ...tool };
    params = { ...params };
    if (change === "status") {
      tool.status = pick(random, ["running", "completed", "failed", "declined"]);
      if (tool.status === "running") delete tool.completedAt;
      else tool.completedAt ??= tool.startedAt + 1200;
    } else if (change === "completedAt") tool.completedAt = (tool.completedAt ?? tool.startedAt) + pick(random, [1, 1000, 60_000]);
    else if (change === "summary") tool.summary = pick(random, SUMMARIES);
    else if (change === "command") tool.command = pick(random, COMMANDS);
    else if (change === "width") params.width = pick(random, [...WIDTHS, int(random, 1, 220)]);
    else if (change === "verbose") params.verbose = !params.verbose;
    else if (change === "isLive") params.isLive = !params.isLive;
    else if (change === "borderTone") params.borderTone = params.borderTone === "borderActive" ? "borderSubtle" : "borderActive";
    else if (change === "authorization") tool.authorization = pick(random, ["requested", "approved", "denied", "executing"]);
  }
  actions.push({ calls });
}

// ── buildActionSummaryRows ──────────────────────────────────────────────────────────────────
const summaries: Json[] = [];
for (let i = 0; i < 150; i += 1) {
  measure.__clearTimelineMeasureCachesForTests();
  const calls: Json[] = [];
  for (let k = 0; k < 3; k += 1) {
    const event = { kind: "actionSummary", streamSeq: int(random, 1, 30), id: `read-file-${int(random, 1, 9)}-${int(random, 10, 30)}`, label: pick(random, ["Read file", "List files"]), count: int(random, 1, 200) };
    const params = { keyPrefix: `turn-1-action-summary-${event.streamSeq}`, width: pick(random, [...WIDTHS, int(random, 1, 220)]), borderTone: pick(random, ["borderActive", "borderSubtle"]) };
    calls.push({ event, params, rows: encodeRows(streamRows.buildActionSummaryRows({ ...params, event })) });
  }
  summaries.push({ calls });
}

// ── buildRecordedAnswerRows ─────────────────────────────────────────────────────────────────
const recorded: Json[] = [];
for (let i = 0; i < 200; i += 1) {
  const text = chance(0.5) ? documentText(random, 4) : sampleText(random);
  const assistant = chance(0.9) ? { id: 3, type: "assistant", createdAt: 1, content: chance(0.5) ? text : "", contentChunks: chance(0.5) ? [text] : [], turnId: 1 } : null;
  const item = { key: `turn-${int(random, 1, 5)}`, type: "turn", padded: false, item: { type: "turn", turnId: 1, turnIndex: 1, user: null, run: null, assistant }, renderState: { opacity: "active", question: null, runPhase: "none" } };
  const width = pick(random, [...WIDTHS, int(random, 1, 220)]);
  recorded.push({ item, width, rows: encodeRows(streamRows.buildRecordedAnswerRows(item, width)) });
}

// ── timelineItems.ts ────────────────────────────────────────────────────────────────────────
const UI_STATES = (turnIds: number[]): Json[] => {
  const turnId = pick(random, [...turnIds, 99]);
  return [
    { kind: "IDLE" },
    { kind: "THINKING", turnId },
    { kind: "RESPONDING", turnId },
    { kind: "ANSWER_VISIBLE", turnId },
    { kind: "AWAITING_USER_ACTION", turnId, question: pick(random, ["Proceed?", "multi\nline?", ""]) },
    { kind: "ERROR", turnId, message: "boom" },
    { kind: "SHELL_RUNNING", shellId: 5 },
  ];
};

function describeItem(item: Json): unknown[] {
  if (item.type === "event") return ["event", item.key, item.padded, item.event.id, item.event.type];
  const run = item.item.run;
  return [
    "turn", item.key, item.padded, item.item.turnId, item.item.turnIndex, item.item.user?.id ?? null, run?.id ?? null,
    item.item.assistant?.id ?? null, item.renderState.opacity, item.renderState.question, item.renderState.runPhase,
  ];
}

const grouping: Json[] = [];
for (let i = 0; i < 150; i += 1) {
  const events: Json[] = [];
  const turns = int(random, 0, 4);
  for (let t = 1; t <= turns; t += 1) {
    const turnId = pick(random, [t, t, int(random, 1, 5)]);
    const item = turnItem(turnId, chance(0.5) ? "running" : "done");
    const parts = [item.item.user, item.item.run, item.item.assistant].filter(Boolean);
    // Shuffle the order the events of a turn arrive in.
    if (chance(0.3)) parts.reverse();
    for (const part of parts) events.push(part);
    if (chance(0.3)) events.push(eventItem(900 + events.length).event);
  }
  const items = itemsModule.buildTimelineItems(events);
  const turnIds = items.flatMap((item: Json) => (item.type === "turn" ? [item.turnId] : []));
  const allTurnIds = chance(0.2) ? [...turnIds, ...turnIds.slice(0, 1)] : turnIds;
  const activeTurnId = chance(0.3) ? null : pick(random, [...turnIds, 77]);
  const questionTurnId = chance(0.5) ? null : pick(random, [...turnIds, 77]);
  const question = chance(0.3) ? null : "Proceed?";
  const uiStates = UI_STATES(turnIds);
  grouping.push({
    events: events.map((event) => (event.type === "run" ? { ...event, runtime: undefined } : event)).map(plain),
    items: items.map((item: Json) => (item.type === "turn" ? ["turn", item.turnId, item.turnIndex, item.user?.id ?? null, item.run?.id ?? null, item.assistant?.id ?? null] : ["event", item.event.id, item.event.type])),
    turnIds: allTurnIds,
    activeTurnId,
    questionTurnId,
    question,
    staticItems: itemsModule.buildStaticRenderItems(items, allTurnIds, activeTurnId, questionTurnId, question).map(describeItem),
    uiStates: uiStates.map((state) => ({
      state,
      activeTurnId: itemsModule.getActiveTurnId(state),
      busy: itemsModule.isBusyUiState(state),
      items: itemsModule.buildActiveRenderItems(items, allTurnIds, state).map(describeItem),
    })),
    running: itemsModule.getRunningTurnIds(events),
    standalone: events.map((event) => itemsModule.isStandaloneEvent(event)),
  });
}

const opacity: Json[] = [];
for (let i = 0; i < 400; i += 1) {
  const turnIds = Array.from({ length: int(random, 0, 6) }, () => int(random, 1, 6));
  const resolver = itemsModule.createTurnOpacityResolver(turnIds);
  const probes = Array.from({ length: 12 }, () => ({ turnId: int(random, 0, 8), activeTurnId: chance(0.3) ? null : int(random, 0, 8) }));
  opacity.push({
    turnIds,
    probes: probes.map((probe) => ({
      ...probe,
      resolved: resolver(probe.turnId, probe.activeTurnId),
      direct: itemsModule.resolveTurnOpacity(turnIds, probe.turnId, probe.activeTurnId),
    })),
  });
}

const phases: Json[] = [];
for (let i = 0; i < 200; i += 1) {
  const item = turnItem(int(random, 1, 4), chance(0.5) ? "running" : "done");
  const run = item.item.run;
  const assistant = item.item.assistant;
  const states = UI_STATES([1, 2, 3, 4]);
  const turnId = int(random, 1, 5);
  const state = pick(random, states);
  phases.push({
    run: run ? { ...run, runtime: undefined } : null,
    assistant,
    state,
    turnId,
    phase: turnGroup.resolveTurnRunPhase(run, assistant, state, turnId),
  });
}

const AUTH_STATES = ["checking", "authenticated", "unauthenticated", "unknown"];
const intros: Json[] = [];
const savedChannel = process.env.UBUME_CHANNEL;
for (let i = 0; i < 120; i += 1) {
  const channel = pick(random, [undefined, "", " ", "local-dev", " local-dev ", "published", "other"]);
  if (channel === undefined) delete process.env.UBUME_CHANNEL;
  else process.env.UBUME_CHANNEL = channel;
  const params: Json = {
    authState: pick(random, AUTH_STATES),
    workspaceLabel: Array.from(sampleText(random)).slice(0, 80).join(""),
    layout: { cols: int(random, 20, 200), rows: int(random, 5, 60), mode: pick(random, ["compact", "regular", "expanded"]) },
  };
  const maybe = (key: string, values: unknown[]) => {
    const value = pick(random, [undefined, ...values]);
    if (value !== undefined) params[key] = value;
  };
  maybe("startupHeaderMode", ["large", "compact", "tiny"]);
  maybe("providerLabel", [null, "Codex CLI", "漢字"]);
  maybe("modelLabel", [null, "gpt-5"]);
  maybe("middleLine", ["provider", "model", "usage"]);
  maybe("startupModelLabel", [null, "model"]);
  maybe("usageLabel", [null, "5h 40%"]);
  maybe("workspacePath", [null, "~/project"]);
  maybe("logoStyle", ["normal", "minimal", "simple"]);
  maybe("logoSize", [null, { columns: 12, rows: 3, gap: 2 }, { columns: 24, rows: 6, gap: 3 }]);
  const item = itemsModule.buildIntroRenderItem(params);
  intros.push({ channel: channel ?? null, params, item: plain(item), authLabel: itemsModule.formatAuthLabel(params.authState) });
}
if (savedChannel === undefined) delete process.env.UBUME_CHANNEL;
else process.env.UBUME_CHANNEL = savedChannel;
void clock;

const meta = { runtime: runtimeInfo(), runRuntime: runtime };
const half = Math.ceil(eventRows.length / 2);
writeGolden("ui", "stream_rows_blocks_small.json", { ...meta, bursts, summaries, opacity, intros });
writeGolden("ui", "stream_rows_blocks_actions.json", { ...meta, actions, recorded });
writeGolden("ui", "stream_rows_blocks_collect.json", { ...meta, collect });
writeGolden("ui", "stream_rows_blocks_events_0.json", { ...meta, eventRows: eventRows.slice(0, half) });
writeGolden("ui", "stream_rows_blocks_events_1.json", { ...meta, eventRows: eventRows.slice(half) });
writeGolden("ui", "stream_rows_blocks_items.json", { ...meta, grouping, phases });

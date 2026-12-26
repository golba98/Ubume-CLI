/**
 * Fixtures and outputs for the cases of the reference's own tests that pin rules the live
 * transcript path also has (`Timeline.test.ts`, `timelineMeasureCache.test.ts`,
 * `streamingHeightStability.test.ts`). The reference tests drive the snapshot builders
 * (`buildTimelineSnapshot` for turns, `buildStableTimelineSnapshot`), which only `Timeline.tsx`
 * reaches; the app draws turns through `buildNativeTranscriptParts`. Each scenario here builds the
 * same fixtures the test builds and measures them through `buildNativeTranscriptParts`, and the
 * assertions of the reference test are checked against that output right here (the script stops
 * if the live path does not satisfy them). The Rust tests replay the fixtures, compare the output
 * and check the same assertions.
 *
 *   bun parity/ui/stream_rows_reference.ts
 */
import assert from "node:assert/strict";
import { isolate, load, runtimeInfo, writeGolden } from "../lib.ts";
import { encodeRows, type Json } from "./stream_rows_corpus.ts";

isolate();
for (const key of Object.keys(process.env)) if (key.startsWith("UBUME_") && key.includes("LOGO")) delete process.env[key];
const measure = await load("src/ui/timeline/timelineMeasure.ts");
const itemsModule = await load("src/ui/timeline/timelineItems.ts");
const layout = await load("src/ui/layout.ts");
const { createTestRuntime } = await load("src/test/runtimeTestUtils.ts");
const runtime = createTestRuntime();
const RT = runtime;

// ── Measuring ───────────────────────────────────────────────────────────────────────────────
type Build = { items: Json[]; options: Json; parts: Json };
const scenarios: Record<string, Build[]> = {};

const text = (row: Json) => row.spans.map((span: Json) => span.text).join("");
const allRows = (parts: Json): Json[] => [...parts.staticItems.flatMap((item: Json) => item.rows), ...parts.liveRows];
const joinedOf = (parts: Json) => allRows(parts).map(text).join("\n");

const strip = (item: Json): Json =>
  JSON.parse(JSON.stringify(item.type === "turn" && item.item.run ? { ...item, item: { ...item.item, run: { ...item.item.run, runtime: undefined } } } : item));

/** Measures each build on one warm set of caches, records it, and returns the parts. */
function scenario(name: string, builds: { items: Json[]; options: Json }[]): Json[] {
  measure.__clearTimelineMeasureCachesForTests();
  const recorded: Build[] = [];
  const outputs: Json[] = [];
  for (const build of builds) {
    const parts = measure.buildNativeTranscriptParts(build.items, build.options);
    outputs.push(parts);
    recorded.push({
      items: build.items.map(strip),
      options: { width: build.options.totalWidth, verbose: build.options.verboseMode ?? false, root: build.options.workspaceRoot ?? null },
      parts: {
        st: parts.staticItems.map((item: Json) => [item.key, encodeRows(item.rows)]),
        live: encodeRows(parts.liveRows),
      },
    });
  }
  scenarios[name] = recorded;
  return outputs;
}
const one = (name: string, items: Json[], options: Json): Json => scenario(name, [{ items, options }])[0]!;

// ── Fixtures, as the reference tests build them ─────────────────────────────────────────────
function tool(overrides: Json = {}): Json {
  return { id: "tool-1", command: "Get-Content README.md", status: "completed", startedAt: 10, completedAt: 20, summary: "Read 12 lines", ...overrides };
}

function run(overrides: Json): Json {
  return {
    id: 2, type: "run", createdAt: 2, startedAt: 2, durationMs: 500, backendId: "codex-subprocess", backendLabel: "Ubume",
    runtime: RT, prompt: "Do something", progressEntries: [], status: "completed", summary: "Completed", truncatedOutput: false,
    toolActivities: [], activity: [], touchedFileCount: 0, errorMessage: null, turnId: 1, ...overrides,
  };
}

function progressEntry(sequence: number, text: string, blockTexts: string[] = [text], completed = false): Json {
  return {
    id: `progress-${sequence}`, source: "reasoning", text, sequence, createdAt: sequence, updatedAt: sequence, pendingNewlineCount: 0,
    blocks: blockTexts.map((blockText, index) => ({
      id: `progress-${sequence}-block-${index + 1}`, text: blockText, sequence: index + 1, createdAt: sequence, updatedAt: sequence,
      status: completed || index !== blockTexts.length - 1 ? "completed" : "active",
    })),
  };
}

function chronological(turnId: number, runOverrides: Json, assistantContent = ""): Json[] {
  return [
    { id: 1, type: "user", createdAt: 1, prompt: "Do something", turnId },
    run({ turnId, ...runOverrides }),
    { id: 3, type: "assistant", createdAt: 4, content: assistantContent, contentChunks: [], turnId },
  ];
}

function completedRunWithTool(turnId: number, command: string, extra: Json = {}): Json[] {
  return [
    { id: 1, type: "user", createdAt: 1, prompt: "Do something", turnId },
    run({ turnId, toolActivities: [{ id: "tool-1", command, status: "completed", startedAt: 2, completedAt: 3 }], ...extra }),
    { id: 3, type: "assistant", createdAt: 4, content: "Done.", contentChunks: [], turnId },
  ];
}

const staticItemsOf = (events: Json[], turnId: number) =>
  itemsModule.buildStaticRenderItems(itemsModule.buildTimelineItems(events), [turnId], null, null, null);
const activeItemsOf = (events: Json[], turnId: number, uiState: Json) =>
  itemsModule.buildActiveRenderItems(itemsModule.buildTimelineItems(events), [turnId], uiState);

function turnItem(key: string, turnId: number, user: Json | null, runEvent: Json, runPhase: string, padded = true, turnIndex = 0): Json {
  return {
    key, type: "turn", padded,
    item: { type: "turn", turnId, turnIndex, user, run: runEvent, assistant: null },
    renderState: { opacity: "active", question: null, runPhase },
  };
}

const native = (items: Json[], width: number, extra: Json = {}) => ({ items, options: { totalWidth: width, debugLabel: "reference", ...extra } });

// ── timelineMeasureCache.test.ts fixtures ───────────────────────────────────────────────────
function thinkingRunItem(thinkingText: string): Json {
  const entry = {
    id: "thinking-1", source: "reasoning", text: thinkingText, sequence: 1, createdAt: 1, updatedAt: 1, pendingNewlineCount: 0,
    blocks: [{ id: "thinking-1-block-1", text: thinkingText, sequence: 1, createdAt: 1, updatedAt: 1, status: "active", streamSeq: 1 }],
  };
  const runEvent = run({
    id: 2, createdAt: 1, startedAt: 1, durationMs: null, prompt: "Explain", progressEntries: [entry], status: "running", summary: "processing...",
    toolActivities: [tool({ streamSeq: 2 })], turnId: 1,
    streamItems: [{ streamSeq: 1, kind: "thinking", refId: "thinking-1-block-1" }, { streamSeq: 2, kind: "action", refId: "tool-1" }],
    responseSegments: [], lastStreamSeq: 2, activeResponseSegmentId: null,
  });
  return turnItem("turn-1", 1, { id: 1, type: "user", createdAt: 1, prompt: "Explain", turnId: 1 }, runEvent, "streaming");
}

function streamingResponseItem(responseText: string, status: "running" | "completed" = "running"): Json {
  const user = { id: 10, type: "user", createdAt: 1, prompt: "Compare algorithms", turnId: 2 };
  const runEvent = run({
    id: 11, createdAt: 1, startedAt: 1, durationMs: status === "completed" ? 100 : null, prompt: "Compare algorithms", status, summary: "streaming...", turnId: 2,
    streamItems: [{ streamSeq: 1, kind: "response", refId: "response-1" }],
    responseSegments: [{ id: "response-1", streamSeq: 1, chunks: [responseText], status: status === "completed" ? "completed" : "active", startedAt: 1 }],
    lastStreamSeq: 1, activeResponseSegmentId: status === "completed" ? null : "response-1",
  });
  return turnItem("turn-2", 2, user, runEvent, status === "completed" ? "final" : "streaming", true, 1);
}

function actionSequenceItem(tools: Json[], finalized = false): Json {
  const user = { id: 20, type: "user", createdAt: 1, prompt: "Inspect files", turnId: 3 };
  const runEvent = run({
    id: 21, createdAt: 1, startedAt: 1, durationMs: finalized ? 100 : null, prompt: "Inspect files", status: finalized ? "completed" : "running",
    summary: finalized ? "completed" : "running...", toolActivities: tools, turnId: 3,
    streamItems: tools.map((t) => ({ streamSeq: t.streamSeq ?? 0, kind: "action", refId: t.id })),
    responseSegments: [], lastStreamSeq: tools.reduce((max, t) => Math.max(max, t.streamSeq ?? 0), 0), activeResponseSegmentId: null,
  });
  return turnItem("turn-3", 3, user, runEvent, finalized ? "none" : "streaming", true, 2);
}

function planItem(planText: string, status: "running" | "completed" = "completed"): Json {
  const user = { id: 30, type: "user", createdAt: 1, prompt: "Plan a better architectural update to the file tree", turnId: 4 };
  const runEvent = run({
    id: 31, createdAt: 1, startedAt: 1, durationMs: status === "completed" ? 100 : null, prompt: user.prompt, status, summary: status, turnId: 4,
    streamItems: [{ streamSeq: 1, kind: "plan", refId: "plan-31" }], responseSegments: [], lastStreamSeq: 1, activeResponseSegmentId: null,
    plan: { id: "plan-31", streamSeq: 1, chunks: planText ? [planText] : [], status: status === "completed" ? "completed" : "active", startedAt: 1 },
  });
  return turnItem("turn-plan-4", 4, user, runEvent, status === "completed" ? "none" : "streaming", true, 3);
}

// ── Scenarios, each with the reference test's assertions ────────────────────────────────────
// timelineMeasureCache.test.ts
{
  const [first, second] = scenario("thinking_grows", [
    native([thinkingRunItem("Inspecting proof files.")], 72),
    native([thinkingRunItem("Inspecting proof files and reading surrounding documentation before summarizing the verification workflow.")], 72),
  ]) as [Json, Json];
  const a = allRows(first).filter((row) => row.key.includes("-action-2-"));
  const b = allRows(second).filter((row) => row.key.includes("-action-2-"));
  assert.ok(a.length > 0);
  assert.deepEqual(b, a);
  assert.doesNotMatch(joinedOf(first), /Inspecting proof files/i);
  assert.match(joinedOf(first), /Read file/i);
}

const makeSeqTool = (overrides: Json) => tool({ completedAt: null, summary: null, ...overrides });
{
  const sequences: Json[][] = [
    [makeSeqTool({ id: "tool-1", status: "running", streamSeq: 1 })],
    [tool({ id: "tool-1", status: "completed", completedAt: 42, summary: "Read 12 lines", streamSeq: 1 })],
    [tool({ id: "tool-1", status: "completed", completedAt: 42, summary: "Read 12 lines", streamSeq: 1 }),
      makeSeqTool({ id: "tool-2", command: "Get-Content package.json", status: "running", streamSeq: 2 })],
    [tool({ id: "tool-1", status: "completed", completedAt: 42, summary: "Read 12 lines", streamSeq: 1 }),
      tool({ id: "tool-2", command: "Get-Content package.json", status: "completed", completedAt: 56, summary: "Read package", streamSeq: 2 })],
  ];
  const outputs = scenario("action_sequence_appends", sequences.map((tools) => native([actionSequenceItem(tools)], 72, { debugLabel: "action-sequence" })));
  const keysOf = (parts: Json, seq: number) => allRows(parts).map((row) => row.key).filter((key: string) => key.includes(`-action-${seq}-`));
  const first = keysOf(outputs[0]!, 1);
  assert.ok(first.length > 0);
  for (const output of outputs.slice(1)) assert.deepEqual(keysOf(output, 1), first);
  const top = (parts: Json, seq: number) => allRows(parts).findIndex((row) => row.key.includes(`-action-${seq}-plain`));
  assert.ok(top(outputs[2]!, 1) < top(outputs[2]!, 2));
  assert.ok(top(outputs[3]!, 1) < top(outputs[3]!, 2));
}
{
  const parts = one("later_action_completes_first", [actionSequenceItem([
    makeSeqTool({ id: "tool-1", status: "running", streamSeq: 1 }),
    tool({ id: "tool-2", command: "Get-Content package.json", status: "completed", completedAt: 56, summary: "Read package", streamSeq: 2 }),
  ])], { totalWidth: 72 });
  const top = (seq: number) => allRows(parts).findIndex((row) => row.key.includes(`-action-${seq}-plain`));
  assert.ok(top(1) >= 0 && top(2) >= 0 && top(1) < top(2));
}
{
  const tools = Array.from({ length: 7 }, (_, index) => tool({ id: `tool-${index + 1}`, command: `Get-Content file-${index + 1}.txt`, status: "completed", completedAt: 50 + index, summary: `Read file ${index + 1}`, streamSeq: index + 1 }));
  const parts = one("burst_summarized_when_finalized", [actionSequenceItem(tools, true)], { totalWidth: 72, debugLabel: "action-sequence" });
  const top = (seq: number) => allRows(parts).findIndex((row) => row.key.includes(`-action-${seq}-plain`));
  assert.match(joinedOf(parts), /3 repeated read activity summarized/);
  for (const seq of [1, 2, 6, 7]) assert.ok(top(seq) >= 0);
  assert.equal(top(3), -1);
  assert.equal(top(5), -1);
  const verbose = one("burst_verbose_keeps_every_action", [actionSequenceItem(tools)], { totalWidth: 72, verboseMode: true });
  assert.doesNotMatch(joinedOf(verbose), /repeated read activity summarized/);
  for (let seq = 1; seq <= 7; seq += 1) assert.ok(allRows(verbose).findIndex((row) => row.key.includes(`-action-${seq}-plain`)) >= 0);
}
{
  const [empty, final] = scenario("plan_empty_to_final", [
    native([planItem("")], 90, { debugLabel: "plan-empty" }),
    native([planItem("## Final architecture plan\n1. Update the file tree renderer.")], 90, { debugLabel: "plan-final" }),
  ]) as [Json, Json];
  assert.doesNotMatch(joinedOf(empty), /Final architecture plan/);
  assert.match(joinedOf(final), /Final architecture plan/);
  assert.match(joinedOf(final), /Update the file tree renderer/);
}
{
  const planText = "## Final architecture plan\n1. Keep native terminal scrollback.";
  const [running, completed] = scenario("native_plan_live_then_committed", [
    native([planItem(planText, "running")], 90), native([planItem(planText, "completed")], 90),
  ]) as [Json, Json];
  const staticText = (parts: Json) => parts.staticItems.flatMap((item: Json) => item.rows).map(text).join("\n");
  assert.doesNotMatch(staticText(running), /Final architecture plan/);
  assert.match(running.liveRows.map(text).join("\n"), /Final architecture plan/);
  assert.match(staticText(completed), /Final architecture plan/);
  assert.doesNotMatch(completed.liveRows.map(text).join("\n"), /Final architecture plan/);
  assert.equal(completed.staticItems.filter((item: Json) => item.key.includes("-stream-")).length, 1);
}
{
  const [first, second] = scenario("response_grows", [
    native([streamingResponseItem("Line one.\nLine two.")], 72),
    native([streamingResponseItem("Line one.\nLine two.\nLine three is arriving.")], 72),
  ]) as [Json, Json];
  const line = allRows(first).find((row) => row.key.includes("-codex-response-1-content-0") && row.spans.some((span: Json) => span.text.includes("Line one.")));
  assert.ok(line);
  assert.deepEqual(allRows(second).find((row) => row.key === line!.key), line);
}
{
  const parts = one("native_keeps_running_turn_live", [actionSequenceItem([
    tool({ id: "tool-1", status: "completed", completedAt: 42, summary: "Read README", streamSeq: 1 }),
    makeSeqTool({ id: "tool-2", command: "Get-Content package.json", status: "running", streamSeq: 2 }),
  ])], { totalWidth: 72 });
  const staticKeys = parts.staticItems.flatMap((item: Json) => item.rows.map((row: Json) => row.key));
  const liveKeys = parts.liveRows.map((row: Json) => row.key);
  assert.equal(staticKeys.some((k: string) => k.includes("-user-")), false);
  assert.equal(staticKeys.some((k: string) => k.includes("-action-1-")), false);
  assert.equal(staticKeys.some((k: string) => k.includes("-action-2-")), false);
  assert.ok(liveKeys.some((k: string) => k.includes("-user-")) && liveKeys.some((k: string) => k.includes("-action-1-")) && liveKeys.some((k: string) => k.includes("-action-2-")));
}
{
  const parts = one("streaming_response_stays_live", [streamingResponseItem("Line one.\nLine two.\nLine three is arriving.")], { totalWidth: 72 });
  assert.doesNotMatch(parts.staticItems.flatMap((item: Json) => item.rows).map(text).join("\n"), /Line three is arriving/);
  assert.match(parts.liveRows.map(text).join("\n"), /Line three is arriving/);
}
{
  const thinkingBlock = { id: "block-1", text: "Let me inspect the files first.", status: "completed", sequence: 1, createdAt: 1, updatedAt: 2 };
  const entry = { id: "entry-1", source: "reasoning", text: thinkingBlock.text, sequence: 1, createdAt: 1, updatedAt: 2, blocks: [thinkingBlock], pendingNewlineCount: 0 };
  const runningEvent = run({
    id: 50, createdAt: 1, startedAt: 1, durationMs: null, prompt: "Inspect project", progressEntries: [entry], status: "running", summary: "running...",
    toolActivities: [tool({ id: "tool-1", command: "Get-Content README.md", status: "completed", completedAt: 20, summary: "Read 5 lines", streamSeq: 1 }),
      makeSeqTool({ id: "tool-2", command: "Get-Content package.json", status: "running", streamSeq: 2 })],
    turnId: 5,
    streamItems: [{ kind: "thinking", streamSeq: 0, refId: "block-1" }, { kind: "action", streamSeq: 1, refId: "tool-1" }, { kind: "action", streamSeq: 2, refId: "tool-2" }],
    responseSegments: [], lastStreamSeq: 2, activeResponseSegmentId: null,
  });
  const parts = one("running_placement", [turnItem("turn-5", 5, { id: 51, type: "user", createdAt: 1, prompt: "Inspect project", turnId: 5 }, runningEvent, "streaming")], { totalWidth: 80, debugLabel: "running-placement" });
  assert.equal(parts.staticItems.flatMap((item: Json) => item.rows.map((row: Json) => row.key)).some((k: string) => k.includes("-user-")), false);
  assert.equal(parts.staticItems.filter((item: Json) => item.key.includes("-stream-")).length, 0);
  const liveKeys = parts.liveRows.map((row: Json) => row.key);
  assert.ok(liveKeys.some((k: string) => k.includes("-user-")) && liveKeys.some((k: string) => k.includes("-action-1-")) && liveKeys.some((k: string) => k.includes("-action-2-")));
  assert.ok(!liveKeys.some((k: string) => k.includes("-codex-thinking-")));

  const doneEvent = run({
    id: 52, createdAt: 1, startedAt: 1, durationMs: 300, prompt: "Done project", progressEntries: [{ ...entry, blocks: [{ ...thinkingBlock, text: "Thinking done." }], text: "Thinking done." }],
    status: "completed", summary: "completed",
    toolActivities: [tool({ id: "tool-1", command: "Get-Content README.md", status: "completed", completedAt: 20, summary: "Read 5 lines", streamSeq: 1 }),
      tool({ id: "tool-2", command: "Get-Content package.json", status: "completed", completedAt: 25, summary: "Read 10 lines", streamSeq: 2 })],
    turnId: 6,
    streamItems: [{ kind: "thinking", streamSeq: 0, refId: "block-1" }, { kind: "action", streamSeq: 1, refId: "tool-1" }, { kind: "action", streamSeq: 2, refId: "tool-2" }],
    responseSegments: [], lastStreamSeq: 2, activeResponseSegmentId: null,
  });
  const done = one("completed_placement", [turnItem("turn-6", 6, { id: 53, type: "user", createdAt: 1, prompt: "Done project", turnId: 6 }, doneEvent, "none")], { totalWidth: 80, debugLabel: "completed-placement" });
  const keys = done.staticItems.map((item: Json) => item.key);
  assert.ok(keys.some((k: string) => k.includes("-stream-1")) && keys.some((k: string) => k.includes("-stream-2")));
  assert.equal(done.liveRows.length, 0);
}
{
  const tools = [
    tool({ id: "tool-1", command: "Get-Content a.txt", status: "completed", completedAt: 10, summary: "Read a", streamSeq: 3 }),
    tool({ id: "tool-2", command: "Get-Content b.txt", status: "completed", completedAt: 11, summary: "Read b", streamSeq: 7 }),
    tool({ id: "tool-3", command: "Get-Content c.txt", status: "completed", completedAt: 12, summary: "Read c", streamSeq: 12 }),
  ];
  const runEvent = run({
    id: 54, createdAt: 1, startedAt: 1, durationMs: 200, prompt: "Read files", status: "completed", summary: "done", toolActivities: tools, turnId: 7,
    streamItems: tools.map((t) => ({ kind: "action", streamSeq: t.streamSeq, refId: t.id })), responseSegments: [], lastStreamSeq: 12, activeResponseSegmentId: null,
  });
  const parts = one("gap_keys_use_stream_seq", [turnItem("turn-7", 7, { id: 55, type: "user", createdAt: 1, prompt: "Read files", turnId: 7 }, runEvent, "none")], { totalWidth: 80, debugLabel: "gap-key-test" });
  const gaps = parts.staticItems.flatMap((item: Json) => item.rows.map((row: Json) => row.key)).filter((k: string) => k.includes("-stream-gap-"));
  assert.ok(gaps.some((k: string) => k.includes("-stream-gap-7")) && gaps.some((k: string) => k.includes("-stream-gap-12")));
  assert.equal(gaps.some((k: string) => k.endsWith("-stream-gap-1")), false);
  assert.equal(gaps.some((k: string) => k.endsWith("-stream-gap-2")), false);
}
{
  const runningTool = makeSeqTool({ id: "tool-1", status: "running", streamSeq: 1 });
  const doneTool = { ...runningTool, status: "completed" };
  const base = { id: 2, createdAt: 2, startedAt: 2, durationMs: null, backendLabel: "Test", prompt: "Test", status: "running", summary: "Running", turnId: 1 };
  const withTool = (t: Json, extra: Json = {}) => run({ ...base, toolActivities: [t], streamItems: [{ kind: "action", streamSeq: 1, refId: "tool-1" }], responseSegments: [], lastStreamSeq: 1, activeResponseSegmentId: null, ...extra });
  const answer = [{ id: "resp-1", streamSeq: 2, chunks: ["Answer starts"], status: "active", startedAt: 3 }];
  const withAnswer = (t: Json, extra: Json = {}) =>
    withTool(t, { responseSegments: answer, streamItems: [{ kind: "action", streamSeq: 1, refId: "tool-1" }, { kind: "response", streamSeq: 2, refId: "resp-1" }], lastStreamSeq: 2, ...extra });
  const item = (runEvent: Json, phase: string) => turnItem("turn-1", 1, null, runEvent, phase, true, 1);
  const outputs = scenario("measurement_through_the_lifecycle", [
    native([item(withTool(runningTool), "thinking")], 120),
    native([item(withTool(doneTool), "thinking")], 120),
    native([item(withAnswer(doneTool), "streaming")], 120),
    native([item(withAnswer(doneTool, { status: "completed", durationMs: 100, responseSegments: [{ ...answer[0], status: "completed" }] }), "none")], 120),
  ]);
  const keys = (parts: Json) => allRows(parts).filter((row) => row.key.includes("-action-")).map((row) => row.key);
  assert.ok(keys(outputs[0]!).length > 0);
  for (const output of outputs.slice(1)) assert.deepEqual(keys(output), keys(outputs[0]!));
}
{
  const thinkingEntry = (n: number, entryText: string) => ({
    id: `local-reasoning-s1-0-${n}`, source: "reasoning", text: entryText, sequence: n, createdAt: n, updatedAt: n, pendingNewlineCount: 0,
    blocks: [{ id: `local-reasoning-s1-0-${n}-block-1`, text: entryText, sequence: 1, createdAt: n, updatedAt: n, status: "completed", streamSeq: n }],
  });
  const runEvent = run({
    id: 2, createdAt: 1, startedAt: 1, durationMs: 900, prompt: "hi", turnId: 9,
    progressEntries: [thinkingEntry(1, "first thought"), thinkingEntry(2, "second thought"), thinkingEntry(3, "third thought"), thinkingEntry(5, "after the tool"), thinkingEntry(6, "one more")],
    toolActivities: [tool({ streamSeq: 4 })],
    streamItems: [1, 2, 3].map((n) => ({ streamSeq: n, kind: "thinking", refId: `local-reasoning-s1-0-${n}-block-1` }))
      .concat([{ streamSeq: 4, kind: "action", refId: "tool-1" }])
      .concat([5, 6].map((n) => ({ streamSeq: n, kind: "thinking", refId: `local-reasoning-s1-0-${n}-block-1` }))),
    responseSegments: [], lastStreamSeq: 6, activeResponseSegmentId: null,
  });
  // The reference test gives this item an opacity no turn has ("full"); an active turn draws the same.
  const parts = one("contiguous_reasoning_coalesces", [turnItem("turn-9", 9, { id: 1, type: "user", createdAt: 1, prompt: "hi", turnId: 9 }, runEvent, "final", true)], { totalWidth: 80, verboseMode: true, debugLabel: "coalesce-test" });
  const joined = joinedOf(parts);
  assert.equal(joined.match(/Reasoning/g)?.length, 2);
  assert.match(joined, /first thought\s+second thought\s+third thought/);
  assert.match(joined, /after the tool\s+one more/);
}
{
  const content = "# Summary\n\n|First|Second|Third|Fourth|Fifth|\n|---|---|---|---|---|\n|alpha value|beta value|gamma value|fourth value|fifth value|\n\n- [x] task\n\n```ts\nfile.ts\n  literal path = C:/home/file.ts;\n```";
  const identities = ["codex-cli-auth", "claude-code-auth", "mistral-vibe-cli-auth", "antigravity-cli-auth", "openai-api-key", "anthropic-api-key", "local-openai-compatible", "codexa-native-pytorch", "codexa-cupy"];
  const builds = identities.map((identity) => {
    const item = streamingResponseItem(content);
    item.item.run = { ...item.item.run, backendLabel: identity, runtime: { ...RT, model: identity } };
    return native([item], 80);
  });
  const outputs = scenario("response_layout_is_the_same_for_every_identity", builds);
  const responseText = (parts: Json) => allRows(parts).filter((row) => row.key.includes("-codex-response-")).map(text).join("\n");
  for (const output of outputs) assert.equal(responseText(output), responseText(outputs[0]!));
  scenarios["response_layout_is_the_same_for_every_identity"]!.forEach((build, index) => {
    (build as Json).identity = identities[index];
  });
}
{
  const source = Array.from({ length: 15 }, (_, index) => `## Part ${index}\n\nValue ${index}`).join("\n\n");
  const [before, after] = scenario("whole_answer_is_kept", [
    native([streamingResponseItem(source)], 80),
    native([streamingResponseItem(source, "completed")], 80),
  ]) as [Json, Json];
  for (let index = 0; index < 15; index += 1) {
    assert.match(before.liveRows.map(text).join("\n"), new RegExp(`Value ${index}`));
    assert.match(after.staticItems.flatMap((entry: Json) => entry.rows).map(text).join("\n"), new RegExp(`Value ${index}`));
  }
  assert.equal(after.liveRows.length, 0);
}

// Timeline.test.ts
const SYSTEM_EVENT_ITEM = {
  key: "event-1", type: "event", padded: false,
  event: { id: 1, type: "system", createdAt: 1, title: "Long system event", content: "This content is intentionally long enough to wrap across multiple transcript rows in a narrow viewport." },
};
{
  const parts = one("event_wraps_to_several_rows", [SYSTEM_EVENT_ITEM], { totalWidth: 32 });
  assert.equal(parts.staticItems.length, 1);
  assert.ok(parts.staticItems[0].rows.length > 3);
}
{
  const intro = { key: "ubume-intro", type: "intro", padded: true, intro: { version: "1.0.1", layoutMode: "expanded", authLabel: "Authenticated", workspaceLabel: "C:\\Development\\1-JavaScript\\13-Custom-CLI-Normal" } };
  const parts = one("intro_is_a_normal_item", [intro], { totalWidth: 110 });
  const lines = allRows(parts).map(text);
  const versionLine = lines.findIndex((line) => line.includes("Ubume v1.0.1"));
  assert.equal(parts.staticItems.length, 1);
  assert.match(lines.join("\n"), /██████/);
  assert.match(lines.join("\n"), /Auth: Authenticated/);
  assert.match(lines.join("\n"), /Workspace: 13-Custom-CLI-Normal/);
  assert.doesNotMatch(lines.join("\n"), /Model:/);
  assert.ok(versionLine >= 0 && versionLine < 6);
  assert.match(lines[versionLine]!, /[█╔║╝]/);
}
{
  const item = itemsModule.buildIntroRenderItem({ authState: "authenticated", workspaceLabel: "C:\\Development\\1-JavaScript\\13-Custom-CLI-Normal", layout: { cols: 120, rows: 40, mode: "expanded" } });
  const width = layout.getShellWidth(120);
  const parts = one("static_intro_is_padded", [item], { totalWidth: width, verboseMode: false, debugLabel: "static-intro", workspaceRoot: null });
  const rows = allRows(parts);
  const lines = rows.map(text);
  assert.ok(rows.length >= 7);
  assert.ok(rows[0]!.key.startsWith("ubume-intro-wrapped-"));
  assert.ok(lines.every((line) => line.length === width));
  assert.ok(lines[0]!.startsWith(" "));
  assert.match(lines.join("\n"), /██╗/);
  assert.match(lines.join("\n"), /╚██████╔╝/);
  assert.match(lines.join("\n"), /Ubume v/);
}
{
  const events = [
    { id: 1, type: "user", createdAt: 1, prompt: "Reproduce the prompt border issue", turnId: 10 },
    run({ id: 2, durationMs: null, prompt: "Reproduce the prompt border issue", status: "running", summary: "Running", turnId: 10 }),
  ];
  const parts = one("prompt_card_top_border_is_closed", activeItemsOf(events, 10, { kind: "THINKING", turnId: 10 }), { totalWidth: 56 });
  const top = text(allRows(parts)[0]!).trim();
  assert.equal(top.includes("╭── PROMPT"), true);
  assert.match(top, /──╮$/);
  assert.doesNotMatch(top, / ──╮$/);
}
{
  const events = [
    { id: 1, type: "user", createdAt: 1, prompt: "Inspect the project", turnId: 11 },
    run({ id: 2, durationMs: null, prompt: "Inspect the project", status: "running", summary: "Ubume is thinking...", turnId: 11 }),
  ];
  const joined = joinedOf(one("first_run_shows_no_stale_status", activeItemsOf(events, 11, { kind: "THINKING", turnId: 11 }), { totalWidth: 56 }));
  assert.doesNotMatch(joined, /Codex is working/);
  assert.doesNotMatch(joined, /Running\.\.\./);
  assert.doesNotMatch(joined, /Waiting for response/i);
}
{
  const events = [
    { id: 1, type: "user", createdAt: 1, prompt: "Create a file", turnId: 99 },
    run({
      id: 2, durationMs: null, prompt: "Create a file", status: "running", summary: "Running", turnId: 99,
      progressEntries: [progressEntry(1, "Todo 1/2: Write Hello_World.py"), progressEntry(2, "Verifying generated file")],
      toolActivities: [{ id: "tool-1", command: "python -m pytest", status: "running", startedAt: 2 }],
      activity: [{ path: "Hello_World.py", operation: "created", detectedAt: 3 }], touchedFileCount: 1,
    }),
    { id: 3, type: "assistant", createdAt: 4, content: "I created the file and I am verifying it.", contentChunks: [], turnId: 99 },
  ];
  const joined = joinedOf(one("active_processing_text_is_omitted", activeItemsOf(events, 99, { kind: "RESPONDING", turnId: 99 }), { totalWidth: 70 }));
  assert.doesNotMatch(joined, /Codex/);
  assert.doesNotMatch(joined, /Verifying generated file/);
  assert.doesNotMatch(joined, /Todo 1\/2/);
  assert.match(joined, /python -m pytest/);
  assert.doesNotMatch(joined, /Hello_World\.py/);
  assert.doesNotMatch(joined, /^\s*thinking\b/m);
}
{
  const events = [
    { id: 1, type: "user", createdAt: 1, prompt: "Improve streaming thoughts", turnId: 100 },
    run({
      id: 2, durationMs: null, prompt: "Improve streaming thoughts", status: "running", summary: "Running", turnId: 100,
      progressEntries: [
        progressEntry(1, "I inspected the renderer and found the content is flattened into plain card rows.", undefined, true),
        progressEntry(2, "Next I am separating completed thoughts from the active live segment."),
      ],
    }),
    { id: 3, type: "assistant", createdAt: 4, content: "Working...", contentChunks: [], turnId: 100 },
  ];
  const parts = one("streaming_defers_processing_text", activeItemsOf(events, 100, { kind: "RESPONDING", turnId: 100 }), { totalWidth: 54 });
  const joined = joinedOf(parts);
  assert.doesNotMatch(joined, /I inspected the renderer/);
  assert.doesNotMatch(joined, /Next I am separating/);
  assert.match(joined, /Ubume/);
  assert.doesNotMatch(joined, /▌/);
  assert.ok(allRows(parts).every((row) => text(row).length <= 54));
}
{
  const events = [
    { id: 1, type: "user", createdAt: 1, prompt: "Investigate the failure", turnId: 77 },
    run({
      id: 2, durationMs: 1200, prompt: "Investigate the failure", turnId: 77,
      progressEntries: [progressEntry(1, "Checking the failing test"), progressEntry(2, "Reviewing output\n\nComparing expected behavior", ["Reviewing output", "Comparing expected behavior"])],
    }),
    { id: 3, type: "assistant", createdAt: 3, content: "Done", contentChunks: [], turnId: 77 },
  ];
  const joined = joinedOf(one("completed_runs_coalesce_progress", staticItemsOf(events, 77), { totalWidth: 72 }));
  assert.equal(joined.match(/Reasoning/g)?.length, 1);
  assert.match(joined, /Checking the failing test/);
  assert.match(joined, /… \(\d+ more line/);
  assert.doesNotMatch(joined, /Comparing expected behavior/);
  assert.doesNotMatch(joined, /^\s*thinking\b/m);
}
{
  const diff = [
    "diff --git a/src/example.ts b/src/example.ts", "index 1111111..2222222 100644", "--- a/src/example.ts", "+++ b/src/example.ts", "@@ -1,3 +1,4 @@",
    ' const name = "Ubume";', '-console.log("old");', '+console.log("new");', '+console.log("added");', " export default name;",
  ].join("\n");
  const events = [
    { id: 1, type: "user", createdAt: 1, prompt: "Show a diff", turnId: 120 },
    run({ id: 2, durationMs: 100, prompt: "Show a diff", turnId: 120 }),
    { id: 3, type: "assistant", createdAt: 3, content: diff, contentChunks: [], turnId: 120 },
  ];
  const spans = allRows(one("assistant_diffs_use_semantic_tones", staticItemsOf(events, 120), { totalWidth: 88 })).flatMap((row) => row.spans);
  assert.equal(spans.find((span: Json) => span.text.includes("diff --git"))?.tone, "info");
  assert.equal(spans.find((span: Json) => span.text.includes("@@ -1,3 +1,4 @@"))?.tone, "accent");
  assert.equal(spans.find((span: Json) => span.text.includes('-console.log("old");'))?.tone, "error");
  assert.equal(spans.find((span: Json) => span.text.includes('+console.log("new");'))?.tone, "success");
}
{
  const content = [
    "Purpose:", "A small app.", "", "Main parts:",
    "- [`src/App.tsx`](C:/Users/Example/Projects/Project/src/App.tsx#L22) Interactive UI",
    "- [README.md](file:///C:/Users/Example/Projects/Project/README.md) Project overview",
    "- C:\\Users\\Example\\Projects\\Project\\docs\\proof.md#L26 Formal proof", "",
    "External: [OpenAI](https://platform.openai.com/docs)",
  ].join("\n");
  const events = [
    { id: 1, type: "user", createdAt: 1, prompt: "What is this file?", turnId: 121 },
    run({ id: 2, durationMs: 100, prompt: "What is this file?", turnId: 121 }),
    { id: 3, type: "assistant", createdAt: 3, content, contentChunks: [], turnId: 121 },
  ];
  const joined = joinedOf(one("literal_paths_and_link_targets", staticItemsOf(events, 121), { totalWidth: 96 }));
  for (const pattern of [/src\/App\.tsx/, /#L22/, /README\.md/, /proof\.md#L26/, /OpenAI/, /https:\/\/platform\.openai\.com\/docs/, /C:\/Users/, /C:\\Users/, /file:\/\//]) assert.match(joined, pattern);
  assert.doesNotMatch(joined, /\]\(C:/);
}

const joinedTurn = (name: string, events: Json[], turnId: number, width = 90, root: string | null = null) =>
  joinedOf(one(name, staticItemsOf(events, turnId), { totalWidth: width, workspaceRoot: root }));
const plan2 = (streamSeq: number, chunk: string) => ({ id: "plan-2", streamSeq, chunks: [chunk], status: "completed", startedAt: 2 });
const readTool = (extra: Json) => ({ id: "tool-1", command: "Get-Content src/app.tsx", status: "completed", startedAt: 10, completedAt: 40, ...extra });
{
  const joined = joinedTurn("plan_after_action_blocks", chronological(299, {
    plan: plan2(3, "1. Inspect the current app structure\n2. Render the generated plan visibly"),
    toolActivities: [readTool({ streamSeq: 2 })],
    streamItems: [{ streamSeq: 2, kind: "action", refId: "tool-1" }, { streamSeq: 3, kind: "plan", refId: "plan-2" }], lastStreamSeq: 3,
  }), 299);
  assert.match(joined, /╭── Plan/);
  assert.match(joined, /│ 1\. Inspect the current app structure/);
  assert.match(joined, /╰/);
  assert.match(joined, /✓ Read file/);
  assert.ok(joined.indexOf("Read file") < joined.indexOf("Plan"));
  assert.ok(joined.indexOf("Read file") < joined.indexOf("Render the generated plan visibly"));
}
{
  const joined = joinedTurn("pre_tool_prose_then_plan", chronological(298, {
    responseSegments: [{ id: "response-2-1", streamSeq: 1, chunks: ["Let me inspect the app first."], status: "completed", startedAt: 2 }],
    toolActivities: [readTool({ streamSeq: 2 })],
    plan: plan2(3, "1. Inspect the current app structure\n2. Render the generated plan visibly"),
    streamItems: [{ streamSeq: 1, kind: "response", refId: "response-2-1" }, { streamSeq: 2, kind: "action", refId: "tool-1" }, { streamSeq: 3, kind: "plan", refId: "plan-2" }],
    lastStreamSeq: 3,
  }), 298);
  assert.match(joined, /Let me inspect the app first\./);
  assert.doesNotMatch(joined, /│ Let me inspect the app first\./);
  assert.match(joined, /╭── Plan/);
  assert.ok(joined.indexOf("Let me inspect the app first.") < joined.indexOf("Read file"));
  assert.ok(joined.indexOf("Read file") < joined.indexOf("╭── Plan"));
}
{
  const approved = "1. Apply the selected changes\n2. Run tests";
  const joined = joinedTurn("approved_plan_has_a_badge", chronological(9305, {
    plan: plan2(1, approved), approvedPlan: approved, streamItems: [{ streamSeq: 1, kind: "plan", refId: "plan-2" }], lastStreamSeq: 1,
  }), 9305);
  assert.match(joined, /╭── Plan/);
  assert.match(joined, /approved/);
  assert.doesNotMatch(joined, /Review Plan/);
  assert.doesNotMatch(joined, /Implementation Plan/);
}
{
  const parts = one("plan_card_rows_carry_frame_metadata", staticItemsOf(chronological(9307, {
    plan: plan2(1, "1. Apply the selected changes\n2. Run tests"), streamItems: [{ streamSeq: 1, kind: "plan", refId: "plan-2" }], lastStreamSeq: 1,
  }), 9307), { totalWidth: 90 });
  const framed = allRows(parts).filter((row) => row.frame);
  const frameId = framed.find((row) => text(row).includes("\u256d\u2500\u2500 Plan"))?.frame?.id;
  assert.ok(frameId);
  const planRows = framed.filter((row) => row.frame?.id === frameId);
  assert.equal(planRows[0]!.frame?.role, "top");
  assert.equal(planRows.at(-1)!.frame?.role, "bottom");
  assert.ok(planRows.slice(1, -1).every((row) => row.frame?.role === "content"));
}
{
  const joined = joinedTurn("workspace_paths_are_hidden_in_plans", chronological(9306, {
    plan: plan2(1, "Files:\n- C:\\Development\\Project\\src\\app.tsx"), streamItems: [{ streamSeq: 1, kind: "plan", refId: "plan-2" }], lastStreamSeq: 1,
  }), 9306, 90, "C:\\Development\\Project");
  assert.match(joined, /src\/app\.tsx/);
  assert.doesNotMatch(joined, /C:\\Development/);
}
{
  const longPlan = ["Files:", ...Array.from({ length: 36 }, (_, i) => `- src/file-${i + 1}.ts Wire file ${i + 1}.`), "", "Steps:", ...Array.from({ length: 36 }, (_, i) => `${i + 1}. Complete step ${i + 1}.`)].join("\n");
  const parts = one("long_plan_adds_rows", staticItemsOf(chronological(9307, {
    plan: plan2(1, longPlan), streamItems: [{ streamSeq: 1, kind: "plan", refId: "plan-2" }], lastStreamSeq: 1,
  }), 9307), { totalWidth: 100 });
  assert.ok(allRows(parts).length > 72);
  assert.match(joinedOf(parts), /Plan/);
  assert.match(joinedOf(parts), /src\/file-/);
  assert.match(joinedOf(parts), /36\. Complete step 36\./);
}
{
  const joined = joinedTurn("action_before_response", chronological(300, {
    toolActivities: [{ id: "tool-1", command: "rg --files", status: "completed", startedAt: 10, completedAt: 429, streamSeq: 1 }],
    responseSegments: [{ id: "response-1", streamSeq: 2, chunks: ["Purpose\n5-Date Verification explains the two-block calendar puzzle."], status: "completed", startedAt: 20 }],
    streamItems: [{ streamSeq: 1, kind: "action", refId: "tool-1" }, { streamSeq: 2, kind: "response", refId: "response-1" }], lastStreamSeq: 2,
  }), 300);
  assert.ok(joined.indexOf("List files") < joined.indexOf("Purpose"));
  assert.match(joined, /List files/);
  assert.match(joined, /Ubume/);
  assert.doesNotMatch(joined, /^\s*response\b/m);
}
{
  const joined = joinedTurn("thinking_action_response_order", chronological(301, {
    progressEntries: [{ id: "reason-1", source: "reasoning", text: "I need to inspect the project files.", sequence: 1, createdAt: 1, updatedAt: 1, pendingNewlineCount: 0,
      blocks: [{ id: "reason-1-block-1", text: "I need to inspect the project files.", sequence: 1, createdAt: 1, updatedAt: 1, status: "completed", streamSeq: 1 }] }],
    toolActivities: [{ id: "tool-1", command: "Get-Content README.md", status: "completed", startedAt: 10, completedAt: 426, streamSeq: 2 }],
    responseSegments: [{ id: "response-1", streamSeq: 3, chunks: ["Purpose\n5-Date Verification is an interactive math app."], status: "completed", startedAt: 20 }],
    streamItems: [{ streamSeq: 1, kind: "thinking", refId: "reason-1-block-1" }, { streamSeq: 2, kind: "action", refId: "tool-1" }, { streamSeq: 3, kind: "response", refId: "response-1" }], lastStreamSeq: 3,
  }), 301);
  assert.ok(joined.indexOf("I need to inspect") < joined.indexOf("Read file"));
  assert.ok(joined.indexOf("Read file") < joined.indexOf("Purpose"));
  assert.match(joined, /Ubume/);
  assert.doesNotMatch(joined, /^\s*response\b/m);
}
{
  const joined = joinedTurn("response_action_response_interleaving", chronological(302, {
    toolActivities: [{ id: "tool-1", command: "Get-Content src\\App.tsx", status: "completed", startedAt: 10, completedAt: 428, streamSeq: 2 }],
    responseSegments: [{ id: "response-1", streamSeq: 1, chunks: ["First segment."], status: "completed", startedAt: 1 }, { id: "response-2", streamSeq: 3, chunks: ["Second segment."], status: "completed", startedAt: 2 }],
    streamItems: [{ streamSeq: 1, kind: "response", refId: "response-1" }, { streamSeq: 2, kind: "action", refId: "tool-1" }, { streamSeq: 3, kind: "response", refId: "response-2" }], lastStreamSeq: 3,
  }), 302);
  assert.ok(joined.indexOf("First segment") < joined.indexOf("Read file"));
  assert.ok(joined.indexOf("Read file") < joined.indexOf("Second segment"));
  assert.doesNotMatch(joined, /^\s*response\b/m);
}
{
  const joined = joinedTurn("text_stays_outside_compact_action_rows", chronological(305, {
    toolActivities: [{ id: "tool-1", command: "Get-Content README.md", status: "completed", startedAt: 10, completedAt: 426, streamSeq: 2 }],
    responseSegments: [{ id: "response-1", streamSeq: 1, chunks: ["I am checking the README."], status: "completed", startedAt: 1 }, { id: "response-2", streamSeq: 3, chunks: ["Purpose: this project wraps Codex in a terminal UI."], status: "completed", startedAt: 2 }],
    streamItems: [{ streamSeq: 1, kind: "response", refId: "response-1" }, { streamSeq: 2, kind: "action", refId: "tool-1" }, { streamSeq: 3, kind: "response", refId: "response-2" }], lastStreamSeq: 3,
  }), 305);
  const codexLine = joined.split("\n").find((line) => line.includes("I am checking the README."));
  const actionLine = joined.split("\n").find((line) => line.includes("Read file"));
  assert.match(joined, /Codex/);
  assert.match(joined, /Read file/);
  assert.ok(codexLine && !codexLine.includes("│"));
  assert.ok(actionLine && actionLine.includes("✓"));
  assert.doesNotMatch(joined, /^\s*response\b/m);
}
{
  const joined = joinedTurn("consecutive_actions_are_separate_rows", chronological(306, {
    toolActivities: [{ id: "tool-1", command: "Get-ChildItem -Force", status: "completed", startedAt: 10, completedAt: 488, streamSeq: 1 }, { id: "tool-2", command: "Get-Content src\\App.tsx", status: "completed", startedAt: 20, completedAt: 452, streamSeq: 2 }],
    streamItems: [{ streamSeq: 1, kind: "action", refId: "tool-1" }, { streamSeq: 2, kind: "action", refId: "tool-2" }], lastStreamSeq: 2,
  }), 306);
  assert.equal((joined.match(/✓ /g) ?? []).length, 2);
  assert.match(joined, /List files/);
  assert.match(joined, /Read file/);
}
{
  const joined = joinedTurn("final_response_is_not_forced_above_actions", chronological(303, {
    toolActivities: [{ id: "tool-1", command: "git status", status: "completed", startedAt: 10, completedAt: 20, streamSeq: 1 }],
    responseSegments: [{ id: "response-1", streamSeq: 2, chunks: ["Done after checking status."], status: "completed", startedAt: 30 }],
    streamItems: [{ streamSeq: 1, kind: "action", refId: "tool-1" }, { streamSeq: 2, kind: "response", refId: "response-1" }], lastStreamSeq: 2,
  }), 303);
  assert.ok(joined.indexOf("Check git status") < joined.indexOf("Done after checking status"));
}
{
  const joined = joinedTurn("read_file_rows_stay_before_the_final_response", chronological(307, {
    toolActivities: [{ id: "tool-1", command: "Get-Content 5-Date-Verification.md", status: "completed", startedAt: 10, completedAt: 20, streamSeq: 1 }, { id: "tool-2", command: "Get-Content README.md", status: "completed", startedAt: 21, completedAt: 30, streamSeq: 2 }],
    responseSegments: [{ id: "response-1", streamSeq: 3, chunks: ["Final answer: 5-Date Verification explains the date-checking rule."], status: "completed", startedAt: 40 }],
    streamItems: [{ streamSeq: 1, kind: "action", refId: "tool-1" }, { streamSeq: 2, kind: "action", refId: "tool-2" }, { streamSeq: 3, kind: "response", refId: "response-1" }], lastStreamSeq: 3,
  }), 307);
  assert.equal((joined.match(/✓ Read file/g) ?? []).length, 2);
  assert.ok(joined.indexOf("Read file") < joined.indexOf("Final answer"));
}
{
  const joined = joinedTurn("raw_stdout_is_not_thinking", chronological(304, {
    progressEntries: [{ id: "stdout-1", source: "stdout", text: 'Directory: C:\\Users\\Example\\Project\n\nvitest.config.ts\nimport { useMemo } from "react";', sequence: 1, createdAt: 1, updatedAt: 1, pendingNewlineCount: 0,
      blocks: [{ id: "stdout-1-block-1", text: 'Directory: C:\\Users\\Example\\Project\n\nvitest.config.ts\nimport { useMemo } from "react";', sequence: 1, createdAt: 1, updatedAt: 1, status: "completed" }] }],
    responseSegments: [{ id: "response-1", streamSeq: 1, chunks: ["Done."], status: "completed", startedAt: 2 }],
  }), 304);
  assert.doesNotMatch(joined, /thinking/);
  assert.doesNotMatch(joined, /Directory: C:\\Users/);
  assert.doesNotMatch(joined, /import \{ useMemo \}/);
}
const withTool = (name: string, turnId: number, command: string, width: number): Json => one(name, staticItemsOf(completedRunWithTool(turnId, command), turnId), { totalWidth: width });
{
  const joined = joinedOf(withTool("wrapper_powershell_full_path", 200, `"C:\\Program Files\\PowerShell\\7\\pwsh.exe" -Command 'Get-ChildItem -Force | Select-Object Name,Mode,Length'`, 80));
  assert.match(joined, /List files/);
  assert.doesNotMatch(joined, /Program Files/);
  assert.doesNotMatch(joined, /pwsh\.exe/);
  assert.doesNotMatch(joined, /-Command/);
}
{
  const joined = joinedOf(withTool("wrapper_pwsh", 201, `pwsh.exe -Command 'git status'`, 80));
  assert.match(joined, /Check git status/);
  assert.doesNotMatch(joined, /pwsh\.exe/);
}
{
  const joined = joinedOf(withTool("wrapper_cmd", 202, `cmd.exe /c "dir /b"`, 80));
  assert.match(joined, /List files/);
  assert.doesNotMatch(joined, /cmd\.exe/);
}
{
  const joined = joinedOf(withTool("wrapper_bash", 203, `bash -lc 'git diff HEAD~1'`, 80));
  assert.match(joined, /Inspect changes/);
  assert.doesNotMatch(joined, /bash -lc/);
}
{
  const joined = joinedOf(withTool("wrapper_no_friendly_label", 204, `pwsh.exe -Command 'python -m pytest tests/'`, 80));
  assert.match(joined, /python -m pytest/);
  assert.doesNotMatch(joined, /pwsh\.exe/);
}
{
  const parts = withTool("action_inside_the_turn", 205, `"C:\\Program Files\\PowerShell\\7\\pwsh.exe" -Command 'Get-ChildItem'`, 80);
  assert.match(joinedOf(parts), /List files/);
  assert.doesNotMatch(joinedOf(parts), /Processing/);
}
{
  const longCmd = `pwsh.exe -Command 'Write-Host "A very long command that goes on and on and on and would overflow if not wrapped properly within the card border"'`;
  const parts = withTool("long_command_is_clipped", 206, longCmd, 60);
  const rows = allRows(parts).filter((row) => row.spans.some((span: Json) => span.text.includes("Write-Host")));
  assert.ok(rows.length >= 1);
  for (const row of rows) assert.doesNotMatch(text(row), /would overflow if not wrapped properly within the card border/);
  assert.doesNotMatch(joinedOf(parts), /╭── action/);
}
const LONG_ACTION_COMMAND = `/usr/bin/zsh -lc 'pwd && rg -n "13-Custom-CLI-Normal|ubume|purpose|description" -S README* package.json docs src bin . 2>/dev/null'`;
for (const [name, width] of [["long_action_command_80", 80], ["long_action_command_30", 30], ["long_action_command_100", 100], ["long_action_command_40", 40], ["long_action_command_60", 60]] as const) {
  withTool(name, 900, LONG_ACTION_COMMAND, width);
}
withTool("ansi_command_70", 900, `echo \u001b[31mred-text-that-is-quite-long-and-should-wrap-cleanly\u001b[0m && ls -la /tmp`, 70);
{
  // /clear: a pre-clear turn, then a post-clear turn built on the same caches.
  const outputs = scenario("clear_then_new_action", [
    native(staticItemsOf(completedRunWithTool(920, "cat OLD-pre-clear-file.txt"), 920), 72),
    native(staticItemsOf(completedRunWithTool(921, LONG_ACTION_COMMAND), 921), 72),
  ]);
  const rows = allRows(outputs[1]!).filter((row) => row.key.includes("-action-"));
  assert.equal(rows.length, 1);
  assert.doesNotMatch(joinedOf(outputs[1]!), /OLD-pre-clear-file/);
  assert.match(joinedOf(outputs[1]!), /usr\/bin\/zsh/);
}
{
  const events = [
    { id: 100, type: "user", createdAt: 1, prompt: "Cache test prompt", turnId: 99 },
    run({ id: 101, durationMs: 100, prompt: "Cache test prompt", summary: "Done", turnId: 99 }),
    { id: 102, type: "assistant", createdAt: 3, content: "Cached answer", contentChunks: [], turnId: 99 },
  ];
  const items = staticItemsOf(events, 99);
  const [first, second] = scenario("repeated_build_of_a_completed_turn", [native(items, 80), native(items, 80)]) as [Json, Json];
  assert.deepEqual(first, second);
}

writeGolden("ui", "stream_rows_reference.json", { runtime: runtimeInfo(), runRuntime: runtime, scenarios });

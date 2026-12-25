/**
 * Goldens for the `agy --output-format stream-json` parser: generated streams of `result`
 * and `step_update` envelopes, unknown events, plain text, malformed and odd lines, cut into
 * chunks at arbitrary positions (never inside a surrogate pair: the runner decodes bytes
 * before the parser sees them). Every handler call is recorded in order, with the parser's
 * state after each chunk and at the end.
 *
 * `Date.now()` advances by 7 ms on every call, starting from the same value for every case,
 * so the times tool activity carries show how often and when the clock was read.
 *
 * Token counts are whole and non-negative here: the port keeps them as 64-bit whole numbers.
 * Lone surrogate escapes are left out: a Rust string cannot hold half a pair.
 */
import { int, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const stream = await load("src/core/providerRuntime/antigravityStream.ts");

const random = rng(20261217);
const chance = (probability: number) => random() < probability;
const CLOCK_START = 1_765_000_000_000;
let clock = CLOCK_START;
Date.now = () => {
  clock += 7;
  return clock;
};

const TEXTS = ["", "Hello", " world", "héllo", "😀", "日本語", "line\nbreak", "tab\tx", "quote\"", "  ", "\u2028", "a".repeat(250)];
const ODD = [null, true, false, 0, 1, -1, 1.5, "", "x", [], ["a", null, ["b"]], {}, { k: 1 }];
const IDS = ["conv-1", "conv-2", "", "😀", "id with space"];

function some<T>(items: readonly T[]): T {
  return pick(random, items);
}

function resultRecord(): Record<string, unknown> {
  const result: Record<string, unknown> = {};
  const status = random();
  if (status < 0.55) result.status = "SUCCESS";
  else if (status < 0.75) result.status = some(["FAILED", "ERROR", "success", "CANCELLED"]);
  else if (status < 0.85) result.status = some(ODD);
  if (chance(0.7)) result.response = chance(0.85) ? some(TEXTS) : some(ODD);
  if (chance(0.3)) result.error = chance(0.7) ? some(["quota exceeded", "Session not found", "", "boom"]) : some(ODD);
  if (chance(0.4)) result.conversation_id = chance(0.8) ? some(IDS) : some(ODD);
  if (chance(0.5)) {
    const usage: Record<string, unknown> = {};
    if (chance(0.85)) usage.input_tokens = chance(0.85) ? int(random, 0, 200000) : some(["12", null, true]);
    if (chance(0.85)) usage.output_tokens = chance(0.85) ? int(random, 0, 9000) : some(["3", null, []]);
    result.usage = chance(0.9) ? usage : some(ODD);
  }
  const record: Record<string, unknown> = { event: "result", result: chance(0.9) ? result : some(ODD) };
  if (chance(0.2)) record.conversation_id = chance(0.8) ? some(IDS) : some(ODD);
  return record;
}

function toolInfo(): unknown {
  if (chance(0.1)) return some(ODD);
  const info: Record<string, unknown> = {};
  if (chance(0.6)) info.name = chance(0.8) ? some(["run_command", "view_file", "write"]) : some(ODD);
  if (chance(0.8)) {
    const params: Record<string, unknown> = {};
    if (chance(0.5)) params.CommandLine = chance(0.85) ? some(["ls -la", "npm test", "echo 😀", ""]) : some(ODD);
    if (chance(0.4)) params.AbsolutePath = some(["/tmp/a.txt", "C:\\x", "é"]);
    if (chance(0.2)) params.Count = some([1, 2.5, -0, 1e21]);
    info.parameters = chance(0.9) ? params : some(ODD);
  }
  if (chance(0.5))
    info.output = chance(0.85)
      ? some(["", "ok", "line one\nline two", "x".repeat(300), "😀".repeat(120) + "\nrest", "\nleading"])
      : some(ODD);
  if (chance(0.3)) info.error = some([...ODD, "failed", "denied"]);
  return info;
}

function stepRecord(): Record<string, unknown> {
  const step: Record<string, unknown> = {};
  const type = random();
  if (type < 0.5) {
    step.step_type = "agent_response";
    step.text_delta = chance(0.9) ? some(TEXTS) : some(ODD);
  } else if (type < 0.85) {
    step.step_type = "tool";
    if (chance(0.9)) step.tool_info = toolInfo();
    if (chance(0.3)) step.tool_name = chance(0.7) ? some(["shell", "edit"]) : some(ODD);
    const state = random();
    if (state < 0.45) step.state = "DONE";
    else if (state < 0.8) step.state = some(["RUNNING", "PENDING", "done"]);
    if (chance(0.5)) step.duration_seconds = chance(0.85) ? some([0, 0.25, 1.5, 12, 1e-3]) : some(["2", null, true]);
  } else {
    step.step_type = some(["planner", "thinking", null, 5]);
    if (chance(0.5)) step.text_delta = some(TEXTS);
  }
  const index = random();
  if (index < 0.8) step.step_index = int(random, 0, 4);
  else if (index < 0.9) step.step_index = some(ODD);
  if (chance(0.3)) step.conversation_id = chance(0.8) ? some(IDS) : some(ODD);
  const record: Record<string, unknown> = { event: "step_update", step_update: chance(0.93) ? step : some(ODD) };
  if (chance(0.2)) record.conversation_id = chance(0.8) ? some(IDS) : some(ODD);
  return record;
}

function otherRecord(): Record<string, unknown> {
  return some([
    { event: "init", conversation_id: some(IDS) },
    { event: "heartbeat" },
    { type: "message", text: "not agy" },
    { event: "RESULT", result: { status: "SUCCESS", response: "case matters" } },
    { event: 5 },
    {},
    { conversation_id: some(IDS) },
    { event: "result", result: null },
    { event: "result", result: ["SUCCESS"] },
    { event: "step_update", step_update: null },
  ]);
}

function line(): string {
  const roll = random();
  const pad = () => some(["", "", "", " ", "\t", "\r", "  \u00a0", "\ufeff"]);
  if (roll < 0.35) return pad() + JSON.stringify(stepRecord()) + pad();
  if (roll < 0.5) return pad() + JSON.stringify(resultRecord()) + pad();
  if (roll < 0.58) return pad() + JSON.stringify(otherRecord()) + pad();
  if (roll < 0.72) return pad() + some(["Loading…", "warning: deprecated flag", "😀 progress", "[1,2]", "42", '"text"', "null", "Error: unknown flag: --mode"]) + pad();
  if (roll < 0.8) return pad();
  if (roll < 0.83) return some(['{"event":', '{"event":"result",}', "{'a':1}", '{"a":1}}', '{"a":NaN}', "{bad"]);
  return JSON.stringify({ event: "step_update", step_update: { step_type: "agent_response", step_index: int(random, 0, 3), text_delta: "y".repeat(int(random, 0, 80)) } });
}

function chop(text: string): string[] {
  const chunks: string[] = [];
  let offset = 0;
  while (offset < text.length) {
    const size = some([1, 2, 3, 5, 9, 16, 64, 200, 5000]);
    let end = Math.min(text.length, offset + size);
    const code = text.charCodeAt(end - 1);
    if (end < text.length && code >= 0xd800 && code <= 0xdbff) end++;
    chunks.push(text.slice(offset, end));
    offset = end;
  }
  return chunks;
}

interface Snapshot {
  error: string | null;
  failure: string | null;
  sessionId: string | null;
  productive: boolean;
  finalText: string;
}

function snapshot(parser: ReturnType<typeof stream.createAntigravityStreamParser>): Snapshot {
  return {
    error: parser.error ?? null,
    failure: parser.failure ?? null,
    sessionId: parser.sessionId ?? null,
    productive: parser.productive,
    finalText: parser.finalText(),
  };
}

const FIXED: string[] = [
  "",
  "plain only\nsecond line\n",
  `${JSON.stringify({ event: "step_update", step_update: { step_type: "agent_response", step_index: 0, text_delta: "Hi" } })}\n`,
  [
    { event: "init", conversation_id: "c-1" },
    { event: "step_update", step_update: { step_type: "agent_response", step_index: 1, text_delta: "Hello " } },
    { event: "step_update", step_update: { step_type: "tool", step_index: 2, state: "RUNNING", tool_info: { name: "run_command", parameters: { CommandLine: "ls" } } } },
    { event: "step_update", step_update: { step_type: "tool", step_index: 2, state: "DONE", duration_seconds: 1.5, tool_info: { name: "run_command", parameters: { CommandLine: "ls" }, output: "a\nb" } } },
    { event: "step_update", step_update: { step_type: "agent_response", step_index: 3, text_delta: "world" } },
    { event: "result", result: { status: "SUCCESS", response: "Hello world", conversation_id: "c-1", usage: { input_tokens: 120, output_tokens: 7 } } },
  ].map((record) => JSON.stringify(record)).join("\n"),
  `${JSON.stringify({ event: "result", result: { status: "FAILED" } })}\n`,
  `${JSON.stringify({ event: "result", result: { status: "FAILED", error: "Session not found" } })}\n`,
  `${JSON.stringify({ event: "step_update", step_update: { step_type: "agent_response", step_index: 0, text_delta: "partial" } })}\n`,
  `noise\n${"z".repeat(70000)}\nmore noise\n`,
  `${"q".repeat(65534)}\n${"😀".repeat(4)}\nlast\n`,
  `{"event":"step_update","step_update":{"step_type":"agent_response","step_index":0,"text_delta":"ok"}}\n{bad\n${JSON.stringify({ event: "result", result: { status: "SUCCESS", response: "after" } })}\n`,
  `{"event":"result","result":{"status":"SUCCESS","response":"no newline"}}`,
  `{"event":"step_update","step_update":{"step_type":"tool","step_index":0,"state":"DONE","duration_seconds":1e308,"tool_info":{}}}\n`,
  `{"event":"step_update","step_update":{"step_type":"tool","step_index":0,"state":"DONE","tool_info":{"parameters":{"b":1,"a":[1,{"c":null}],"10":"x","2":true}}}}\n`,
  `{"event":"step_update","step_update":{"step_type":"tool","step_index":1,"state":"DONE","tool_info":{"error":0,"output":"${"é".repeat(250)}"}}}\n`,
];

const cases: unknown[] = [];
const texts = [...FIXED];
for (let index = 0; index < 1400; index++) {
  const lines = Array.from({ length: int(random, 0, 12) }, line);
  const separator = () => some(["\n", "\n", "\r\n", "\n\n"]);
  let text = lines.map((item) => item + separator()).join("");
  if (chance(0.3)) text += line();
  texts.push(text);
}
for (const text of texts) {
  clock = CLOCK_START;
  const chunks = chop(text);
  const flush = chance(0.85);
  const events: unknown[] = [];
  const parser = stream.createAntigravityStreamParser({
    onAssistantDelta: (delta: string) => events.push(["delta", delta]),
    onToolActivity: (tool: unknown) => events.push(["tool", tool]),
    onContextUsage: (usage: unknown) => events.push(["usage", usage]),
    onResponse: () => events.push(["unexpected-response"]),
    onError: () => events.push(["unexpected-error"]),
  });
  const after: Snapshot[] = [];
  for (const chunk of chunks) {
    parser.push(chunk);
    after.push(snapshot(parser));
  }
  if (flush) parser.flush();
  // Long cases keep only the final state, to keep the golden small.
  const long = after.length > 40 || text.length > 5000;
  cases.push({ chunks, flush, events, after: long ? null : after, end: snapshot(parser), clock });
}

writeGolden("core", "antigravity_stream.json", { runtime: runtimeInfo(), clockStart: CLOCK_START, step: 7, cases });

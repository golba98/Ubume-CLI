/**
 * Goldens for `core/providers/codexJsonStream.ts`: generated Codex JSONL event streams fed one
 * line at a time, with every handler call in order, each line's return value (or the error it
 * threw), and the final state.
 *
 * Lines are recorded-looking Codex events and synthetic hostile ones: malformed JSON,
 * non-object JSON, unknown event and item types, missing items, blank lines, Unicode, lone
 * surrogate escapes, duplicate keys and very long text. Field values keep the JSON types the
 * reference declares; `Date.now` is replaced by a counter that moves 13 ms per call.
 */
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";

isolate();
const { createCodexJsonStreamParser } = await import(oracle("src/core/providers/codexJsonStream.ts"));

let now = 1_700_000_000_000;
Date.now = () => {
  now += 13;
  return now;
};

const random = rng(4_242_026);
const bool = () => random() < 0.5;

const IDS = ["item_0", "item_1", "item_2", "msg", "cmd", "", "日本", "id with space"];
const TEXT_PIECES = [
  "Hello", " world", "!", "\n", "\r\n", "\r", "  \n", "\t\n", " \t \n", "line", "日本語", "👩🏽‍💻",
  "e\u0301", "\u00a0", "\u2028", "\ufeff", "`code`", "**bold**", "<proposed_plan>", "", " ",
  "\u001b[31mred\u001b[0m", "\u0007", "tab\there", "{\"json\":1}",
];
const COMMANDS = ["rg --files", "ls -la", "bash -lc 'echo hi'", "", "日本", "a\nb"];
const OUTPUTS = [
  undefined, "", "   ", "src/app.tsx\nsrc/ui/Timeline.tsx\n", "\n\n  first meaningful  \nsecond",
  "error: boom\r\nmore", "\r\n\r\n", "only line", "日本語\n", "  \t  ",
];
const EXIT_CODES = [undefined, null, 0, 1, -1, 127, 1.5, 1e21];
const SERVERS = ["github", "fs", "", "日本"];
const TOOLS = ["search", "read_file", "", "x:y"];
const RESULTS = [
  undefined, null, "plain result", "", { content: [{ type: "text", text: "ok" }] }, [1, "two", null],
  42, 1.25, true, { "2": "b", "1": "a", z: 0 }, { nested: { deep: [1e21, 1e-7, -0] } },
];
const ERRORS = [undefined, null, {}, { message: "Tool failed" }, { message: null }, { message: "" }, "oops"];
const QUERIES = ["rust regex", "", "日本語", "a\nb"];
const KINDS = ["add", "delete", "update", "rename"];
const PATHS = ["src/a.ts", "/abs/b.rs", "C:\\c.md", "", "日本.txt"];

function text(maxPieces = 5): string {
  let value = "";
  const count = int(random, 0, maxPieces);
  for (let index = 0; index < count; index += 1) value += pick(random, TEXT_PIECES);
  return value;
}

function maybe<T>(target: Record<string, unknown>, key: string, values: readonly T[]) {
  const value = pick(random, values);
  if (value !== undefined) target[key] = value;
}

// Cumulative assistant text per id, so updates usually extend what came before.
const assistantSoFar = new Map<string, string>();

function item(): Record<string, unknown> {
  const id = pick(random, IDS);
  const kind = random();
  if (kind < 0.25) {
    const previous = assistantSoFar.get(id) ?? "";
    const roll = random();
    let value: string;
    if (roll < 0.65) value = previous + text(3);
    else if (roll < 0.8) value = text(4);
    else if (roll < 0.9) value = previous.slice(0, Math.max(0, previous.length - 2));
    else value = previous;
    assistantSoFar.set(id, value);
    const entry: Record<string, unknown> = { id, type: "agent_message" };
    if (random() < 0.95) entry.text = value;
    else if (bool()) entry.text = null;
    return entry;
  }
  if (kind < 0.37) {
    const entry: Record<string, unknown> = { id, type: "reasoning" };
    if (random() < 0.9) entry.text = text(6);
    return entry;
  }
  if (kind < 0.5) {
    const entry: Record<string, unknown> = {
      id,
      type: "command_execution",
      command: pick(random, COMMANDS),
      status: pick(random, ["in_progress", "completed", "failed", "declined"]),
    };
    maybe(entry, "aggregated_output", OUTPUTS);
    maybe(entry, "exit_code", EXIT_CODES);
    return entry;
  }
  if (kind < 0.62) {
    const entry: Record<string, unknown> = {
      id,
      type: "mcp_tool_call",
      server: pick(random, SERVERS),
      tool: pick(random, TOOLS),
      status: pick(random, ["in_progress", "completed", "failed", "declined"]),
    };
    maybe(entry, "error", ERRORS);
    maybe(entry, "result", RESULTS);
    return entry;
  }
  if (kind < 0.7) return { id, type: "web_search", query: pick(random, QUERIES) };
  if (kind < 0.8) {
    const items = [];
    const count = int(random, 0, 4);
    for (let index = 0; index < count; index += 1) {
      items.push(random() < 0.03 ? null : { text: text(2), completed: bool() });
    }
    const entry: Record<string, unknown> = { id, type: "todo_list" };
    if (random() < 0.97) entry.items = items;
    return entry;
  }
  if (kind < 0.9) {
    const changes = [];
    const count = int(random, 0, 3);
    for (let index = 0; index < count; index += 1) {
      changes.push({ path: pick(random, PATHS), kind: pick(random, KINDS) });
    }
    const entry: Record<string, unknown> = {
      id,
      type: "file_change",
      status: pick(random, ["completed", "failed"]),
    };
    if (random() < 0.97) entry.changes = changes;
    return entry;
  }
  if (kind < 0.96) return { id, type: "error", message: text(3) };
  return { id, type: pick(random, ["unknown_item", "Agent_Message", "", "plan_update"]) };
}

const MALFORMED = [
  "not json",
  "assistant",
  "{",
  '{"type":',
  '{"type":"turn.completed"',
  "[1,2,3]",
  "[]",
  "null",
  "true",
  "false",
  "0",
  "42",
  '"type"',
  "{}",
  '{"type":5}',
  '{"type":null}',
  '{"type":["turn.completed"]}',
  "",
  "   ",
  "\t\r",
  "\u00a0\u2028",
  "{'type':'turn.completed'}",
  '{"type":"turn.completed",}',
  '{"type":"turn.completed"} trailing',
  '{"type":"turn.completed"}{"type":"turn.completed"}',
  "NaN",
  '{"type":"x","n":01}',
  '{"type":"x","s":"\\x41"}',
  '{"type":"x","s":"unterminated}',
  '{"type":"x","s":"tab\tinside"}',
];

function eventLine(): string {
  const roll = random();
  let event: unknown;
  if (roll < 0.55) {
    event = { type: pick(random, ["item.started", "item.updated", "item.completed"]), item: item() };
  } else if (roll < 0.6) {
    const started: Record<string, unknown> = { type: "thread.started" };
    maybe(started, "thread_id", ["019d4984-90c0-7402-80c9-3d55a8e0373f", "", 42, null, undefined]);
    event = started;
  } else if (roll < 0.63) {
    event = { type: "turn.started" };
  } else if (roll < 0.7) {
    const completed: Record<string, unknown> = { type: "turn.completed" };
    if (bool()) completed.usage = { input_tokens: 10, cached_input_tokens: 2, output_tokens: 5 };
    event = completed;
  } else if (roll < 0.74) {
    const failed: Record<string, unknown> = { type: "turn.failed" };
    maybe(failed, "error", ERRORS);
    event = failed;
  } else if (roll < 0.77) {
    const error: Record<string, unknown> = { type: "error" };
    maybe(error, "message", ["Fatal", "", null, undefined, "Reconnecting... 1/5"]);
    event = error;
  } else if (roll < 0.8) {
    event = { type: pick(random, ["item.started", "item.completed"]), ...(bool() ? { item: null } : {}) };
  } else if (roll < 0.83) {
    event = { type: "item.updated", item: pick(random, [5, "string item", true, [1, 2]]) };
  } else if (roll < 0.86) {
    event = { type: pick(random, ["session.configured", "Turn.Completed", "", "turn.completed "]) };
  } else {
    return pick(random, MALFORMED);
  }
  let line = JSON.stringify(event);
  const decorate = random();
  if (decorate < 0.05) line = `  ${line}\t`;
  else if (decorate < 0.08) line = `\u00a0${line}\ufeff`;
  else if (decorate < 0.1) line = `${line}\r`;
  else if (decorate < 0.12) line = JSON.stringify(event, null, 1).replace(/\n/g, " ");
  return line;
}

const SPECIAL_LINES = [
  // Duplicate keys: the last one wins, in the first one's position.
  '{"type":"turn.failed","type":"error","message":"second wins"}',
  '{"type":"item.completed","item":{"id":"d","type":"agent_message","text":"one","text":"two"}}',
  // Lone surrogate escapes in text. The port drops a lone surrogate (DIVERGENCES.md, entry 4),
  // so one standing next to whitespace that `trim` would then reach is not replayed here; the
  // Rust test `a_lone_surrogate_is_dropped_before_trimming` records that difference.
  '{"type":"item.completed","item":{"id":"s","type":"agent_message","text":"a\\ud800b"}}',
  '{"type":"item.completed","item":{"id":"s2","type":"reasoning","text":"\\udc00low first"}}',
  '{"type":"item.completed","item":{"id":"s3","type":"agent_message","text":"pair \\ud83d\\ude00 ok"}}',
  // Escapes of every kind.
  '{"type":"item.completed","item":{"id":"e","type":"agent_message","text":"\\"\\\\\\/\\b\\f\\n\\r\\t\\u0041\\u00e9"}}',
  // Numbers JavaScript reads differently from a strict parser.
  '{"type":"turn.completed","usage":{"input_tokens":1e400}}',
  '{"type":"item.completed","item":{"id":"n","type":"command_execution","command":"x","status":"failed","exit_code":-0}}',
  '{"type":"item.completed","item":{"id":"n2","type":"command_execution","command":"x","status":"failed","exit_code":12345678901234567890}}',
  '{"type":"item.completed","item":{"id":"n3","type":"command_execution","command":"x","status":"completed","exit_code":0.1}}',
  '{"type":"item.completed","item":{"id":"n4","type":"command_execution","command":"x","status":"completed","exit_code":1e-7}}',
  // Very long lines.
  JSON.stringify({ type: "item.completed", item: { id: "long", type: "agent_message", text: "x".repeat(200_000) } }),
  JSON.stringify({ type: "item.updated", item: { id: "long-r", type: "reasoning", text: `${"word ".repeat(20_000)}\n` } }),
  // Deep nesting in a field nobody reads.
  `{"type":"turn.started","deep":${"[".repeat(300)}${"]".repeat(300)}}`,
  `{"type":"turn.started","deep":${'{"a":'.repeat(150)}1${"}".repeat(150)}}`,
];

interface Recorded {
  line: number;
  kind: string;
  value: unknown;
}

function run(lines: string[]) {
  const events: Recorded[] = [];
  let current = 0;
  const parser = createCodexJsonStreamParser({
    onThreadStarted: (id: string) => events.push({ line: current, kind: "threadStarted", value: id }),
    onAssistantDelta: (chunk: string) => events.push({ line: current, kind: "assistantDelta", value: chunk }),
    onFinalAnswerObserved: (response: string) =>
      events.push({ line: current, kind: "finalAnswerObserved", value: response }),
    onProgress: (update: unknown) => events.push({ line: current, kind: "progress", value: update }),
    onToolActivity: (activity: unknown) => events.push({ line: current, kind: "toolActivity", value: activity }),
  });
  const results = [];
  for (const [index, line] of lines.entries()) {
    current = index;
    try {
      results.push({ parsed: parser.feedLine(line) });
    } catch (error) {
      results.push({ threw: String((error as Error).message) });
    }
  }
  return {
    lines,
    results,
    events,
    finalResponse: parser.getFinalResponse(),
    failureMessage: parser.getFailureMessage(),
    structured: parser.hasStructuredEvents(),
  };
}

const streams = [];
now = 1_700_000_000_000;
const start = now;
for (const line of SPECIAL_LINES) streams.push({ start: now, ...run([line]) });
for (let index = 0; index < 700; index += 1) {
  assistantSoFar.clear();
  const lines = [];
  const count = int(random, 1, 30);
  for (let l = 0; l < count; l += 1) lines.push(eventLine());
  const begin = now;
  streams.push({ start: begin, ...run(lines) });
}
// Mixed special lines inside ordinary streams.
for (let index = 0; index < 40; index += 1) {
  const lines = [];
  const count = int(random, 2, 10);
  for (let l = 0; l < count; l += 1) lines.push(random() < 0.3 ? pick(random, SPECIAL_LINES.slice(0, 11)) : eventLine());
  const begin = now;
  streams.push({ start: begin, ...run(lines) });
}

writeGolden("core", "codex_wire_json_stream.json", { tick: 13, origin: start, streams });

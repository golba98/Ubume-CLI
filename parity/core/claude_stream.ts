/**
 * Goldens for reading Claude Code's stream-json output: single-line deltas, the tool transcript
 * parser, and whole streams fed to the stream parser in randomly chopped chunks, with hostile
 * input mixed in (non-JSON lines, malformed and oversized records, odd field types).
 *
 * `Date.now` is fixed, so tool activity times are the same on both sides. A control record is
 * handled when its request id is `handled`.
 */
import { setSystemTime } from "bun:test";
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

isolate();
const NOW = 1_765_000_000_000;
setSystemTime(new Date(NOW));
const stream = await load("src/core/providerRuntime/claudeStream.ts");
const permissions = await load("src/core/providerRuntime/claudePermissions.ts");

const random = rng(20261211);
const chance = (probability: number) => random() < probability;

function handlers(events: unknown[]) {
  return {
    onProgress: (update: unknown) => events.push(["progress", update]),
    onAssistantDelta: (text: string) => events.push(["delta", text]),
    onToolActivity: (activity: unknown) => events.push(["tool", activity]),
    onResponse: () => undefined,
    onError: () => undefined,
  };
}

// ── Pieces of records ────────────────────────────────────────────────────────────────────
const TEXTS = ["Hello", " world", "", "é😀", "line\nbreak", "  ", "Done.", "日本語"];
const IDS = ["msg_1", "msg_2", "msg_3", "", "tool-1", "tool-2"];
const ODD = [null, 0, 2.5, true, "", "x", [], ["a", null, 1], {}, { text: "inner" }];
const odd = () => pick(random, ODD);
const text = () => pick(random, TEXTS);

function bigJson(): string {
  const path = pick(random, ["/work/site/index.html", "src/a b.ts", "", "notes"]);
  const head = pick(random, [
    `{"file_path": "${path}", "content": "`,
    `{"notebook_path" :"${path}","cells":"`,
    `{"content":"`,
    `{"path":\n"${path}", "x": "`,
  ]);
  return head + "x".repeat(int(random, 0, 12000));
}

function toolResultContent(): unknown {
  const roll = random();
  if (roll < 0.4)
    return pick(random, [
      "ok",
      "line one\nline two",
      permissions.CLAUDE_USER_DENIED_MESSAGE,
      "Permission to use Bash with command rm -rf / has been denied.",
      "x".repeat(260),
      "",
    ]);
  if (roll < 0.8)
    return Array.from({ length: int(random, 0, 3) }, () =>
      chance(0.6) ? { type: "text", text: chance(0.8) ? text() : odd() } : odd(),
    );
  return odd();
}

function block(): unknown {
  const roll = random();
  if (roll < 0.3) return { type: "text", text: chance(0.9) ? text() : odd() };
  if (roll < 0.6) {
    const value: Record<string, unknown> = { type: "tool_use", id: chance(0.9) ? pick(random, ["tool-1", "tool-2", "tool-3"]) : odd() };
    if (chance(0.8)) value.name = chance(0.8) ? pick(random, ["Bash", "Write", "Read"]) : odd();
    if (chance(0.85))
      value.input = chance(0.8) ? pick(random, [{ command: "ls -la" }, { file_path: "a.txt", content: "x" }, {}, { command: 5 }]) : odd();
    return value;
  }
  if (roll < 0.9) {
    const value: Record<string, unknown> = {
      type: "tool_result",
      tool_use_id: chance(0.9) ? pick(random, ["tool-1", "tool-2", "tool-9"]) : odd(),
      content: toolResultContent(),
    };
    if (chance(0.5)) value.is_error = chance(0.7) ? pick(random, [true, false]) : odd();
    return value;
  }
  return odd();
}

function streamEvent(): Record<string, unknown> {
  const roll = random();
  const index = chance(0.85) ? int(random, 0, 2) : odd();
  if (roll < 0.12) return { type: "message_start", message: chance(0.9) ? { id: chance(0.8) ? pick(random, IDS) : odd() } : odd() };
  if (roll < 0.3)
    return {
      type: "content_block_start",
      index,
      content_block: chance(0.9)
        ? pick(random, [{ type: "thinking" }, { type: "redacted_thinking" }, { type: "text" }, { type: "tool_use", name: "Write" }, { type: "tool_use", name: 4 }])
        : odd(),
    };
  if (roll < 0.6) return { type: "content_block_delta", index, delta: { type: "text_delta", text: chance(0.9) ? text() : odd() } };
  if (roll < 0.72)
    return { type: "content_block_delta", index, delta: { type: "thinking_delta", thinking: chance(0.9) ? pick(random, ["", "Let me think", " more"]) : odd() } };
  if (roll < 0.85) return { type: "content_block_delta", index, delta: { type: "input_json_delta", partial_json: chance(0.95) ? bigJson() : odd() } };
  if (roll < 0.95) {
    const value: Record<string, unknown> = { type: "message_delta", delta: { stop_reason: pick(random, ["max_tokens", "end_turn"]) } };
    if (chance(0.7)) value.usage = { output_tokens: pick(random, [128000, 1234567.891, 0, 5, -3.5, "12"]) };
    return value;
  }
  return { type: "message_stop" };
}

function record(): Record<string, unknown> {
  const roll = random();
  let value: Record<string, unknown>;
  if (roll < 0.05) value = { type: "system", subtype: "init", session_id: pick(random, ["sess-1", "sess-2"]) };
  else if (roll < 0.45) value = { type: "stream_event", event: chance(0.95) ? streamEvent() : odd() };
  else if (roll < 0.6) {
    const message: Record<string, unknown> = { content: chance(0.9) ? Array.from({ length: int(random, 0, 3) }, block) : odd() };
    if (chance(0.6)) message.id = chance(0.8) ? pick(random, IDS) : odd();
    value = { type: "assistant", message: chance(0.95) ? message : odd() };
  } else if (roll < 0.68) value = { type: "user", message: { content: Array.from({ length: int(random, 1, 2) }, block) } };
  else if (roll < 0.73) {
    value = { type: "system", subtype: "api_retry" };
    for (const [key, sample] of [
      ["attempt", () => pick(random, [2, 1.5, "3"])],
      ["max_retries", () => pick(random, [10, 0])],
      ["retry_delay_ms", () => pick(random, [2000, 400, 1499, 1500, 2500, 0])],
      ["error_status", () => pick(random, [529, 429, "500"])],
      ["error", () => pick(random, ["overloaded", "", 7])],
    ] as const)
      if (chance(0.7)) value[key] = sample();
  } else if (roll < 0.76) value = { type: "system", subtype: "permission_denied" };
  else if (roll < 0.84) {
    value = { type: "result" };
    if (chance(0.8)) value.subtype = pick(random, ["success", "error_during_execution", "error_max_turns", 5]);
    if (chance(0.3)) value.is_error = pick(random, [true, false, 1]);
    if (chance(0.8)) value.result = chance(0.8) ? pick(random, ["Final answer.", "", "Fail\nreason"]) : odd();
    if (chance(0.3)) value.errors = pick(random, [["boom", 3, "bang"], [], "x"]);
    if (chance(0.5))
      value.permission_denials = chance(0.9)
        ? Array.from({ length: int(random, 0, 3) }, () => (chance(0.8) ? { tool_name: pick(random, ["Bash", "ExitPlanMode", 3]) } : odd()))
        : odd();
  } else if (roll < 0.9) {
    value = {
      type: pick(random, ["control_request", "control_cancel_request", "control_response"]),
      request_id: pick(random, ["handled", "other"]),
      request: { subtype: "can_use_tool" },
    };
  } else value = { type: pick(random, ["rate_limit_event", "system", "unknown"]), subtype: "status" };
  if (chance(0.1)) value.parent_tool_use_id = pick(random, ["tool-1", "", null, 0]);
  if (chance(0.15) && value.session_id === undefined) value.session_id = chance(0.8) ? pick(random, ["sess-1", "sess-3"]) : odd();
  return value;
}

function line(): string {
  const roll = random();
  if (roll < 0.86) return JSON.stringify(record());
  if (roll < 0.93) return pick(random, ["Loading…", "warning: retrying", "plain text answer", "é😀 progress", ""]);
  if (roll < 0.97) return pick(random, ['{"type":', '{"type":"x",}', "[1,2]", '"text"', "42", "null"]);
  return `{"type":"assistant","message":{"content":[{"type":"text","text":"${"y".repeat(int(random, 100, 300))}"}]}}`;
}

function chop(text: string): string[] {
  const chunks: string[] = [];
  let offset = 0;
  while (offset < text.length) {
    let end = Math.min(text.length, offset + pick(random, [1, 3, 17, 64, 512, 4096, 100000]));
    const code = text.charCodeAt(end - 1);
    if (end < text.length && code >= 0xd800 && code <= 0xdbff) end++;
    chunks.push(text.slice(offset, end));
    offset = end;
  }
  return chunks;
}

// ── Whole streams ────────────────────────────────────────────────────────────────────────
const streams: unknown[] = [];
for (let index = 0; index < 700; index++) {
  const lines = Array.from({ length: int(random, 0, 14) }, line);
  let text = lines.map((item) => item + pick(random, ["\n", "\n", "\r\n"])).join("");
  if (chance(0.3)) text += line();
  const chunks = chop(text);
  const approvals = pick(random, [undefined, "interactive", "none"]);
  const hostHandled = chance(0.3) ? ["ExitPlanMode"] : undefined;
  const withControl = chance(0.6);
  const flush = chance(0.85);
  const events: unknown[] = [];
  const options: Record<string, unknown> = {};
  if (approvals) options.approvals = approvals;
  if (hostHandled) options.hostHandledTools = hostHandled;
  if (withControl) {
    options.onControl = (control: Record<string, unknown>) => {
      events.push(["control", control.type, control.request_id]);
      return control.request_id === "handled";
    };
    options.onResult = () => events.push(["result"]);
  }
  const parser = stream.createClaudeStreamParser(handlers(events), options);
  for (const chunk of chunks) parser.push(chunk);
  if (flush) parser.flush();
  streams.push({
    chunks,
    approvals: approvals ?? null,
    hostHandled: hostHandled ?? null,
    withControl,
    flush,
    events,
    records: parser.records,
    error: parser.error ?? null,
    failure: parser.failure ?? null,
    sessionId: parser.sessionId ?? null,
    productive: parser.productive,
    finalText: parser.finalText(),
  });
}

// ── Single lines ─────────────────────────────────────────────────────────────────────────
const deltas: unknown[] = [];
for (let index = 0; index < 600; index++) {
  const value = chance(0.85) ? line() : pick(random, ["  ", "\t\n", "", " {} "]);
  deltas.push({ line: value, result: stream.tryParseStreamJsonDelta(value) });
}

// ── The tool transcript parser ───────────────────────────────────────────────────────────
const tools: unknown[] = [];
for (let index = 0; index < 400; index++) {
  const lines = Array.from({ length: int(random, 1, 6) }, () =>
    chance(0.9) ? JSON.stringify(chance(0.5) ? { type: "assistant", message: { content: Array.from({ length: int(random, 1, 3) }, block) } } : record()) : pick(random, ["not json", "{", "null", "[]"]),
  );
  const events: unknown[] = [];
  const parse = stream.createClaudeToolParser(handlers(events));
  for (const item of lines) parse(item);
  tools.push({ lines, events });
}

writeGolden("core", "claude_stream.json", { runtime: runtimeInfo(), now: NOW, streams, deltas, tools });

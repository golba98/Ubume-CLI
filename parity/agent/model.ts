/**
 * Records what the reference's model client sends and which chunks it hands over, behind Ubume's
 * guard. The stack itself runs under Node (`model_record.ts`), as the harness does.
 */
import { join } from "node:path";
import { int, ORACLE, pick, rng, writeGolden } from "../lib.ts";

const random = rng(20261222);
const chance = (p: number) => random() < p;
const P = <T>(items: readonly T[]) => pick(random, items);
const b64 = (data: string | Uint8Array) => Buffer.from(data).toString("base64");

// ---------------------------------------------------------------- pictures

const le = (value: number, size: number) => Array.from({ length: size }, (_, i) => (value >>> (8 * i)) & 255);
const be = (value: number, size: number) => le(value, size).reverse();
const ascii = (text: string) => [...Buffer.from(text, "latin1")];
/** A header that states the size; the model server is never asked to decode it. */
function picture(type: string, width: number, height: number, variant: number): Uint8Array {
  const bytes = {
    "image/png": () => [137, 80, 78, 71, 13, 10, 26, 10, ...be(13, 4), ...ascii("IHDR"), ...be(width, 4), ...be(height, 4), 8, 6, 0, 0, 0],
    "image/jpeg": () => [255, 216, 255, 224, 0, 4, 0, 0, 255, 192 + (variant % 3), 0, 11, 8, ...be(height, 2), ...be(width, 2), 1, 1, 0x11, 0, 255, 217],
    "image/gif": () => [...ascii("GIF89a"), ...le(width, 2), ...le(height, 2), 0, 0, 0],
    "image/webp": () => [
      ...ascii("RIFF"), ...le(30, 4), ...ascii("WEBP"),
      ...(variant % 3 === 0 ? [...ascii("VP8X"), ...le(10, 4), 0, 0, 0, 0, ...le(width - 1, 3), ...le(height - 1, 3)]
        : variant % 3 === 1 ? [...ascii("VP8 "), ...le(10, 4), 0, 0, 0, 0x9d, 1, 0x2a, ...le(width, 2), ...le(height, 2)]
        : [...ascii("VP8L"), ...le(5, 4), 0x2f, ...le((width - 1) | ((height - 1) << 14), 4)]),
    ],
  }[type]!();
  return Uint8Array.from(bytes);
}

const pictures: Record<string, any> = {};
const attachments: any[] = [];
for (let i = 0; i < 12; i++) {
  const mediaType = ["image/png", "image/jpeg", "image/gif", "image/webp"][i % 4]!;
  const width = int(random, 1, 4000), height = int(random, 1, 4000);
  const id = `sha256:${Array.from({ length: 64 }, () => "0123456789abcdef"[int(random, 0, 15)]).join("")}`;
  const data = picture(mediaType, width, height, Math.floor(i / 4));
  pictures[id] = { mediaType, width, height, data: b64(data) };
  attachments.push({
    attachmentId: id, mediaType, width, height,
    // Some claim a size near the request limit, so that the oldest are left out.
    bytes: i % 3 === 0 ? 9_000_000 : data.length,
    ...(i % 2 ? {} : { name: P(["shot.png", 'a "b".png', "漢字 😀.jpg", "x\ny"]) }),
  });
}

// ---------------------------------------------------------------- conversations

const WORDS = ["", " ", "\n\t", "ok", "Hello there.", "line one\nline two\r\nend", "漢字かな交じり文", "👩‍👩‍👧 👍🏽",
  "e\u0301", "\u001b[31mred\u001b[0m \u0007 \u0000", 'quote " back \\ slash /', "</system-reminder>", "\u2028\u2029\ufeff",
  "x".repeat(400), "漢".repeat(300)];
const text = () => (chance(0.8) ? P(WORDS) : `${P(WORDS)} ${P(WORDS)}`);
const ARGS = ['{"command":"ls -la"}', "{}", "", "  ", "not json", "[1]", "null", "7", '{"a":1.50,"2":1e21,"1":-0}',
  '{"path":"/tmp/\\u00e9","n":1e400}', '{"a":{"b":[true,false,null]},"a":2}', '{"text":"\\ud83d\\ude00 \\u2028"}', '{"x":', "\ufeff{}"];
const IDS = ["call_1", "c2", "tu_01", "a|b c+/=", `long|${"z".repeat(60)}`, "id with space", "😀id", "y".repeat(70)];
const NAMES = ["bash", "read", "Read", "write", "todo_write", "x"];

const text_block = () => ({ type: "text", text: text() });
const image_block = () => ({ type: "image", attachment: P(attachments) });

let serial = 0;
const message = (role: string, content: unknown[], source: unknown = { kind: "user" }) => ({ id: `m${serial++}`, role, content, source });

function replayFor(content: any[], api: string, model: string) {
  const signature = () => P([undefined, "reasoning_content", "reasoning", "reasoning_text", "", "other", "sig==",
    JSON.stringify([{ type: "reasoning.text", text: "t", id: "r1", format: "f", index: 0 }, { type: "reasoning.encrypted", data: "d", id: "e" }]),
    JSON.stringify([{ type: "reasoning.summary", summary: "s" }]), "[]", '{"type":"reasoning.encrypted","id":"i","data":"d"}']);
  const state: any = {
    response: {
      kind: "pi-ai", version: 2, api, provider: "ubume-local", model,
      ...(chance(0.3) ? { responseModel: "served" } : {}), ...(chance(0.5) ? { responseId: "r" } : {}),
      stopReason: P(["stop", "stop", "stop", "toolUse", "length", "error", "aborted"]),
    },
    blocks: content.map((block) =>
      block.type === "reasoning" ? { type: "reasoning", thinkingSignature: signature(), ...(chance(0.15) ? { redacted: chance(0.8) } : {}) }
        : block.type === "tool-call" ? { type: "tool-call", ...(chance(0.15) ? { thoughtSignature: signature() } : {}) }
        : { type: block.type, ...(chance(0.2) ? { textSignature: "ts" } : {}) }),
  };
  // Broken states degrade the message to one from elsewhere.
  if (chance(0.15)) P([() => (state.response.version = 1), () => state.blocks.pop(), () => (state.response.kind = "other"),
    () => (state.response.model = "else"), () => (state.response.stopReason = "pending"), () => (state.blocks = "x"),
    () => (state.response.api = "")])();
  return state;
}

function conversation(api: string, model: string, options: { images: boolean; size?: number }) {
  const messages: any[] = [];
  const turns = options.size ?? int(random, 1, 5);
  for (let turn = 0; turn < turns; turn++) {
    const roll = random();
    if (roll < 0.06) messages.push(message("system", [text_block()], { kind: "plugin", plugin: "p" }));
    const content: any[] = [text_block()];
    if (chance(0.2)) content.push(text_block());
    if (options.images && chance(0.5)) content.push(image_block(), ...(chance(0.3) ? [image_block()] : []));
    if (chance(0.05)) content.length = 0;
    messages.push(message("user", content));
    if (chance(0.2)) messages.push(message("user", [text_block()]));
    for (let step = int(random, 0, 2); step >= 0 && chance(0.85); step--) {
      const parts: any[] = [];
      if (chance(0.45)) parts.push({ type: "reasoning", text: text() });
      if (chance(0.1)) parts.push({ type: "reasoning", text: text() });
      if (chance(0.7)) parts.push(text_block());
      const calls = chance(0.5) ? Array.from({ length: int(random, 1, 3) }, () => ({ type: "tool-call", id: P(IDS), name: P(NAMES), arguments: P(ARGS) })) : [];
      parts.push(...calls);
      const kind = random();
      const source = kind < 0.6 ? { kind: "model", provider: "ubume-local", model, replayState: replayFor(parts, api, model) }
        : kind < 0.7 ? { kind: "model", provider: "ubume-local", model, replayState: replayFor(parts, chance(0.5) ? "openai-completions" : "anthropic-messages", model) }
        : kind < 0.8 ? { kind: "model", provider: "other", model: "other" }
        : kind < 0.9 ? { kind: "model", provider: "ubume-local", model }
        : { kind: "plugin", plugin: "p" };
      messages.push(message("assistant", parts, source));
      const results = calls.filter(() => chance(0.9)).map((call) => {
        const inner: any[] = chance(0.1) ? [] : [text_block()];
        if (chance(0.15)) inner.push(text_block());
        if (options.images && chance(0.3)) inner.push(image_block());
        if (chance(0.1)) inner.length = 0;
        if (chance(0.05)) inner.push({ type: "tool-result", toolCallId: "n", content: [text_block()] });
        return { type: "tool-result", toolCallId: call.id, content: inner, ...(chance(0.8) ? { isError: chance(0.3) } : {}) };
      });
      if (results.length) {
        if (chance(0.3)) messages.push(message("user", [...results, ...(chance(0.6) ? [text_block()] : [])], { kind: "tool", callId: "c" }));
        else for (const result of results) messages.push(message("user", [result], { kind: "tool", callId: result.toolCallId }));
      }
      if (!calls.length) break;
    }
  }
  return messages;
}

const TOOLS = [
  { name: "bash", description: "Run a command.", parameters: { type: "object", properties: { command: { type: "string" }, timeout: { type: "integer", minimum: 1 } }, required: ["command"], additionalProperties: false } },
  { name: "read", description: "Read 漢字 \"quoted\"\n", parameters: { type: "object", properties: { path: { type: "string" } } } },
  { name: "todo_write", description: "", parameters: { type: "object" } },
  { name: "write", description: "w", parameters: {} },
];
const someTools = () => (chance(0.2) ? [] : TOOLS.slice(0, int(random, 1, 4)));

// ---------------------------------------------------------------- answers

type Protocol = "openai-completions" | "anthropic-messages";
const baseConfig = {
  protocol: "openai-completions" as Protocol, path: "/v1", apiKey: "secret-key", model: "fixture",
  contextWindow: 32768, maxTokens: 8192, streaming: true, tools: true, vision: false, reasoningEffort: null as string | null,
};

const SSE = "text/event-stream";
const data = (value: unknown) => `data: ${typeof value === "string" ? value : JSON.stringify(value)}\n\n`;
const event = (name: string, value: unknown) => `event: ${name}\ndata: ${typeof value === "string" ? value : JSON.stringify(value)}\n\n`;
const d = (delta: unknown, finish: unknown = null, extra: object = {}) => ({ choices: [{ index: 0, delta, finish_reason: finish }], ...extra });
const usage = { choices: [], usage: { prompt_tokens: 100, completion_tokens: 5, total_tokens: 105 } };
const stream = (pieces: (string | Uint8Array)[], extra: object = {}) => ({ status: 200, contentType: SSE, pieces: pieces.map(b64), ...extra });
const json = (status: number, body: unknown) => ({ status, contentType: "application/json", pieces: [b64(typeof body === "string" ? body : JSON.stringify(body))] });
const textBody = (status: number, body: string) => ({ status, contentType: "text/plain", pieces: body ? [b64(body)] : [] });

const a = {
  start: (usageValue: unknown = { input_tokens: 10, output_tokens: 1 }, model = "fixture") => event("message_start", { type: "message_start", message: { id: "msg_1", model, content: [], usage: usageValue } }),
  block: (index: number, content_block: unknown) => event("content_block_start", { type: "content_block_start", index, content_block }),
  delta: (index: number, delta: unknown) => event("content_block_delta", { type: "content_block_delta", index, delta }),
  end: (index: number) => event("content_block_stop", { type: "content_block_stop", index }),
  stop: (reason: unknown, more: object = {}) => event("message_delta", { type: "message_delta", delta: { stop_reason: reason, ...more }, usage: { output_tokens: 9 } }),
  done: event("message_stop", { type: "message_stop" }),
};

const simpleAnswer = (config: typeof baseConfig) =>
  config.streaming === false
    ? json(200, { choices: [{ message: { content: "ok" }, finish_reason: "stop" }] })
    : config.protocol === "anthropic-messages" && config.tools
      ? stream([a.start(), a.block(0, { type: "text", text: "" }), a.delta(0, { type: "text_delta", text: "ok" }), a.end(0), a.stop("end_turn"), a.done])
      : stream([data(d({ content: "ok" })), data(d({}, "stop")), data(usage), data("[DONE]")]);

// ---------------------------------------------------------------- cases

const groups: Record<string, any[]> = { model_requests: [], model_answers: [], model_errors: [], model_texts: [], model_cancel: [] };
const plain = () => ({ messages: [message("user", [{ type: "text", text: "Hi" }])], tools: TOOLS, system: "You help." });
const add = (group: string, name: string, config: Partial<typeof baseConfig>, answer?: any, more: any = {}) => {
  const full = { ...baseConfig, ...config };
  groups[group]!.push({ name, config: full, request: more.request ?? plain(), answer: answer ?? simpleAnswer(full), ...(more.cancel === undefined ? {} : { cancel: more.cancel }) });
};

// Requests.
const modes: [string, Partial<typeof baseConfig>][] = [
  ["openai", {}], ["whole", { streaming: false }], ["chat", { tools: false }], ["whole chat", { streaming: false, tools: false }],
  ["anthropic", { protocol: "anthropic-messages", path: "" }],
];
for (const [mode, config] of modes) {
  const count = mode === "openai" || mode === "anthropic" ? 75 : 25;
  for (let i = 0; i < count; i++) {
    const vision = chance(0.3), reasoningEffort = chance(0.3) ? P(["low", "medium", "high"]) : null;
    const contextWindow = P([32768, 32768, 8192, 131072, 6000]);
    const maxTokens = P([8192, 2048, 32768, 1024, 500]);
    const full = { ...config, vision, reasoningEffort, contextWindow, maxTokens };
    const api = full.protocol ?? "openai-completions";
    const whole = mode.startsWith("whole") || mode === "chat";
    add("model_requests", `${mode} ${i}`, full, undefined, { request: {
      messages: conversation(api, "fixture", { images: chance(whole ? 0.05 : vision ? 0.6 : 0.1) }),
      tools: someTools(),
      ...(chance(0.85) ? { system: chance(0.9) ? `System ${text()}` : "" } : {}),
      ...(chance(0.1) ? { maxTokens: P([100, 8192, 1_000_000]) } : {}),
      ...(chance(0.08) ? { purpose: "compaction", maxTokens: 8192 } : {}),
    } });
  }
}
// Long conversations near the limit of the window.
for (let i = 0; i < 30; i++) {
  const [mode, config] = modes[i % modes.length]!;
  const contextWindow = P([8192, 6000, 12000]);
  const api = config.protocol ?? "openai-completions";
  const request = { ...plain(), messages: conversation(api, "fixture", { images: false, size: 2 }) };
  // About chars/4 (pi) or chars/3 (own client) tokens, on both sides of the limit.
  request.messages.push(message("user", [{ type: "text", text: P(["y", "漢", "😀"]).repeat(int(random, 1, 44) * 500) }]));
  add("model_requests", `long ${mode} ${i}`, { ...config, contextWindow, maxTokens: 4000, reasoningEffort: chance(0.4) ? "high" : null }, undefined, { request });
}
// Servers the SDK treats differently, known by their address.
for (const host of ["api.cerebras.ai", "api.x.ai", "api.together.xyz", "chutes.ai", "deepseek.com", "DeepSeek.com", "api.z.ai",
  "open.bigmodel.cn", "api.moonshot.cn", "opencode.ai", "api.cloudflare.com", "gateway.ai.cloudflare.com", "integrate.api.nvidia.com",
  "api.ant-ling.com", "openrouter.ai"]) {
  for (const reasoningEffort of [null, "medium"]) {
    add("model_requests", `address ${host} ${reasoningEffort}`, { path: `/${host}/v1`, reasoningEffort }, undefined, { request: {
      ...plain(), messages: conversation("openai-completions", "fixture", { images: false, size: 3 }),
    } });
  }
}
// Tool history without tools, on each path.
for (const [mode, config] of modes) {
  add("model_requests", `history without tools ${mode}`, config, undefined, { request: { system: "s", tools: [], messages: [
    message("user", [{ type: "text", text: "go" }]),
    message("assistant", [{ type: "tool-call", id: "c1", name: "bash", arguments: '{"command":"ls"}' }], { kind: "model", provider: "ubume-local", model: "fixture" }),
    message("user", [{ type: "tool-result", toolCallId: "c1", content: [{ type: "text", text: "out" }] }], { kind: "tool", callId: "c1" }),
  ] } });
}
add("model_requests", "an image in an assistant message", { vision: true }, undefined, { request: { tools: [], messages: [
  message("assistant", [{ type: "image", attachment: attachments[1] }], { kind: "plugin", plugin: "p" }),
] } });

// OpenAI's own server gets the session as the key of its cache.
add("model_requests", "address api.openai.com", { path: "/api.openai.com/v1" });
// A result inside a result, beside a picture: its texts become one.
for (const [mode, config] of modes) {
  add("model_requests", `nested results ${mode}`, { ...config, vision: true }, undefined, { request: { tools: [], messages: [
    message("assistant", [{ type: "tool-call", id: "c1", name: "read", arguments: "{}" }], { kind: "model", provider: "ubume-local", model: "fixture" }),
    message("user", [{ type: "tool-result", toolCallId: "c1", content: [
      { type: "tool-result", toolCallId: "n", content: [{ type: "text", text: "a" }, { type: "text", text: "b" }] },
      ...(config.streaming === false || config.tools === false ? [] : [{ type: "image", attachment: attachments[1] }]),
      { type: "tool-result", toolCallId: "o", content: [{ type: "text", text: "" }] },
    ] }], { kind: "tool", callId: "c1" }),
  ] } });
}

// More pictures than one request carries: the oldest are left out. Each is taken as a mebibyte
// at most, and the last ones claim less.
for (const [mode, config] of modes) {
  const many = Array.from({ length: 19 }, (_, i) => ({ type: "image", attachment: { ...attachments[1], bytes: i < 17 ? 1_500_000 : 600_000 } }));
  add("model_requests", `pictures past the limit ${mode}`, { ...config, vision: true }, undefined, { request: { tools: [], messages: [
    message("user", many.slice(0, 2)),
    message("assistant", [{ type: "tool-call", id: "c1", name: "read", arguments: "{}" }], { kind: "model", provider: "ubume-local", model: "fixture" }),
    message("user", [{ type: "tool-result", toolCallId: "c1", content: many.slice(2, 5) }], { kind: "tool", callId: "c1" }),
    message("user", many.slice(5)),
  ] } });
}

// Answers over the pi-ai completions path.
const call = (index: number | undefined, id: unknown, name: unknown, args: unknown) => d({ tool_calls: [{ ...(index === undefined ? {} : { index }), ...(id === undefined ? {} : { id }), type: "function", function: { ...(name === undefined ? {} : { name }), ...(args === undefined ? {} : { arguments: args }) } }] });
const end = [data(d({}, "tool_calls")), data(usage), data("[DONE]")];
const stop = [data(d({}, "stop")), data(usage), data("[DONE]")];
const openai: Record<string, (string | Uint8Array)[]> = {
  "plain text": [data({ id: "r1", model: "fixture", ...d({ role: "assistant", content: "" }) }), data(d({ content: "Hel" })), data(d({ content: "lo 漢字 👍" })), ...stop],
  "another model answers": [data({ id: "r1", model: "served-model", ...d({ content: "x" }) }), ...stop],
  "reasoning_content": [data(d({ reasoning_content: "think " })), data(d({ reasoning_content: "more" })), data(d({ content: "answer" })), ...stop],
  "reasoning": [data(d({ reasoning: "think" })), data(d({ content: "answer" })), ...stop],
  "reasoning_text": [data(d({ reasoning_text: "think" })), ...stop],
  "two reasoning fields": [data(d({ reasoning_content: "", reasoning: "b", reasoning_text: "c" })), data(d({ content: "a" })), ...stop],
  "reasoning after text": [data(d({ content: "a" })), data(d({ reasoning_content: "t" })), data(d({ content: "b" })), ...stop],
  "reasoning details": [data(d({ reasoning_details: [{ type: "reasoning.text", text: "a", format: "f" }] })), data(d({ reasoning: "x", reasoning_details: [{ type: "reasoning.text", text: "b", id: "i", index: 0, signature: "s" }, { type: "reasoning.encrypted", data: "d" }, { type: "bad" }, { type: "reasoning.summary", summary: "s1", id: null }, { type: "reasoning.summary", summary: "s2", format: "g" }] })), ...stop],
  "one tool call": [data(call(0, "c1", "bash", '{"command":')), data(call(0, undefined, undefined, '"ls"}')), ...end],
  "arguments in small pieces": [data(call(0, "c1", "bash", "")), ...[...'{"command":"echo 漢 \\u00e9"}'].map((c) => data(call(0, undefined, undefined, c))), ...end],
  "several calls interleaved": [data(d({ content: "Doing." })), data(call(0, "c1", "bash", '{"command"')), data(call(1, "c2", "read", '{"path"')), data(call(0, undefined, undefined, ':"a"}')), data(call(1, undefined, undefined, ':"b"}')), ...end],
  "several calls in one frame": [data(d({ tool_calls: [{ index: 0, id: "c1", function: { name: "bash", arguments: "{}" } }, { index: 1, id: "c2", function: { name: "read", arguments: "{}" } }] })), ...end],
  "calls without an index": [data(call(undefined, "c1", "bash", '{"a"')), data(call(undefined, "c1", undefined, ":1}")), data(call(undefined, "c2", "read", "{}")), ...end],
  "a repeated id": [data(call(0, "c1", "bash", "{}")), data(call(1, "c1", "read", "{}")), ...end],
  "an id used twice": [data(call(0, "c1", "bash", "{}")), data(call(1, "c2", "read", "{}")), data(call(2, "c1", "read", "{}")), ...end],
  "a changed id": [data(call(0, "c1", "bash", '{"a"')), data(call(0, "c9", undefined, ":1}")), ...end],
  "a changed name": [data(call(0, "c1", "bash", '{"a"')), data(call(0, undefined, "read", ":1}")), ...end],
  "the id comes late": [data(call(0, undefined, "bash", '{"a"')), data(call(0, "c1", undefined, ":1}")), ...end],
  "the name comes late": [data(call(0, "c1", undefined, '{"a"')), data(call(0, undefined, "bash", ":1}")), ...end],
  "no id at all": [data(call(0, undefined, "bash", "{}")), ...end],
  "no name": [data(call(0, "c1", undefined, "{}")), ...end],
  "no arguments": [data(call(0, "c1", "bash", undefined)), ...end],
  "an unoffered tool": [data(call(0, "c1", "delete_everything", "{}")), ...end],
  "malformed arguments": [data(call(0, "c1", "bash", '{"command":"ls"')), ...end],
  "arguments with a trailing comma": [data(call(0, "c1", "bash", '{"a":1,}')), ...end],
  "array arguments": [data(call(0, "c1", "bash", "[1]")), ...end],
  "number arguments": [data(call(0, "c1", "bash", "5")), ...end],
  "null arguments": [data(call(0, "c1", "bash", "null")), ...end],
  "control characters in arguments": [data(call(0, "c1", "bash", '{"a":"x\ny"}')), ...end],
  "arguments as an object": [data(call(0, "c1", "bash", { command: "ls" })), ...end],
  "a good call then a bad one": [data(call(0, "c1", "bash", "{}")), data(call(1, "c2", "bash", "{")), ...end],
  "a call cut at the token limit": [data(call(0, "c1", "bash", '{"command":"ls')), data(d({}, "length")), data("[DONE]")],
  "a whole call at the token limit": [data(call(0, "c1", "bash", "{}")), data(d({}, "length")), data("[DONE]")],
  "a call and then stop": [data(call(0, "c1", "bash", "{}")), ...stop],
  "a call and a filter": [data(call(0, "c1", "bash", "{}")), data(d({}, "content_filter")), data("[DONE]")],
  "a call and no finish": [data(call(0, "c1", "bash", "{}")), data("[DONE]")],
  "no finish": [data(d({ content: "partial" })), data("[DONE]")],
  "no finish and no done": [data(d({ content: "partial" }))],
  "done missing": [data(d({ content: "x" })), data(d({}, "stop"))],
  "nothing at all": [],
  "only done": [data("[DONE]")],
  "content after the finish": [data(d({ content: "a" })), data(d({}, "stop")), data(d({ content: "b" })), data("[DONE]")],
  "content after done": [data(d({ content: "a" }, "stop")), data("[DONE] "), data(d({ content: "b" }))],
  "an empty answer": [...stop],
  "length with nothing": [data(d({}, "length")), data("[DONE]")],
  "usage fills the window": [data(d({ content: "a" })), data(d({}, "stop")), data({ choices: [], usage: { prompt_tokens: 40000, completion_tokens: 1 } }), data("[DONE]")],
  "no room left for output": [data(d({}, "length")), data({ choices: [], usage: { prompt_tokens: 32700, completion_tokens: 0 } }), data("[DONE]")],
  "usage in the choice": [data(d({ content: "a" })), data({ choices: [{ delta: {}, finish_reason: "stop", usage: { prompt_tokens: 7, completion_tokens: 2 } }] }), data("[DONE]")],
  "usage beside content": [data(d({ content: "a" }, null, { usage: { prompt_tokens: 3, completion_tokens: 1 } })), data(d({}, "stop", { usage: null })), data("[DONE]")],
  "cached tokens": [data(d({ content: "a" }, "stop")), data({ choices: [], usage: { prompt_tokens: 50, completion_tokens: 4, prompt_tokens_details: { cached_tokens: 20, cache_write_tokens: 5 }, completion_tokens_details: { reasoning_tokens: 2 } } })],
  "cache hit tokens": [data(d({ content: "a" }, "stop")), data({ choices: [], usage: { prompt_tokens: 50, completion_tokens: 4, prompt_cache_hit_tokens: 60 } })],
  "top cached tokens": [data(d({ content: "a" }, "stop")), data({ usage: { prompt_tokens: 50, cached_tokens: 10 } })],
  "an error in the stream": [data(d({ content: "a" })), data({ error: { message: "model crashed", code: 500 } })],
  "an error with raw metadata": [data({ error: { message: "upstream", metadata: { raw: "the raw reason" } } })],
  "an error without a message": [data({ error: { code: 7 } })],
  "an error as text": [data({ error: "boom" })],
  "an error with an object message": [data({ error: { message: { detail: "x" } } })],
  "an error after a call": [data(call(0, "c1", "bash", "{}")), data({ error: { message: "socket hang up" } })],
  "odd frames": [": comment\n\n", "event: ping\ndata: {}\n\n", data("5"), data("null"), data("[]"), data({}), data({ choices: [] }), data({ choices: [{}] }), "data:{\"choices\":\ndata: [{\"delta\":{\"content\":\"joined\"}}]}\n\n", "retry: 5\nid: 3\n\n", ...stop],
  "other line ends": [`data: ${JSON.stringify(d({ content: "a" }))}\r\n\r\ndata: ${JSON.stringify(d({ content: "b" }))}\r\rdata: ${JSON.stringify(d({ content: "c" }, "stop"))}\n\n`],
  "no blank line at the end": [data(d({ content: "a" })), `data: ${JSON.stringify(d({}, "stop"))}\n`],
  "a byte order mark": [`\ufeff${data(d({ content: "a" }, "stop"))}`],
  "a large frame": [data(d({ content: "z".repeat(70_000) })), ...stop],
};
for (const reason of ["end", "function_call", "tool_calls", "content_filter", "network_error", "eos", "STOP", ""]) {
  openai[`finish ${reason}`] = [data(d({ content: "a" }, reason)), data(usage), data("[DONE]")];
}
openai["finish null"] = [data(d({ content: "a" }, null)), data("[DONE]")];
/** Cuts the whole answer at places that split lines, frames and characters. */
const resplit = (pieces: (string | Uint8Array)[]) => {
  const all = Buffer.concat(pieces.map((piece) => Buffer.from(piece)));
  const out: Buffer[] = [];
  for (let at = 0; at < all.length; ) {
    const next = Math.min(all.length, at + int(random, 1, Math.max(2, Math.ceil(all.length / 6))));
    out.push(all.subarray(at, next));
    at = next;
  }
  return out;
};
for (const [name, pieces] of Object.entries(openai)) {
  add("model_answers", `openai ${name}`, {}, stream(pieces));
  // Calls whose id or name arrives late depend on how frames reach the SDK.
  if (!/late|large|object|pieces/.test(name)) add("model_answers", `openai split ${name}`, {}, stream(resplit(pieces), { gap: 1 }));
}
add("model_answers", "a json answer to a streaming request", {}, json(200, { choices: [{ message: { content: "x" } }] }));
add("model_answers", "a redirect without a place", {}, textBody(302, ""));

// The Anthropic path.
const tool = (index: number, id: string, name: string, input: unknown = {}) => a.block(index, { type: "tool_use", id, name, input });
const args = (index: number, partial_json: string) => a.delta(index, { type: "input_json_delta", partial_json });
const textDelta = (index: number, value: string) => a.delta(index, { type: "text_delta", text: value });
const say = [a.block(0, { type: "text", text: "" }), textDelta(0, "Hi"), a.end(0)];
const anthropic: Record<string, (string | Uint8Array)[]> = {
  "plain text": [a.start(), ...say, a.stop("end_turn"), a.done],
  "starting text": [a.start(), a.block(0, { type: "text", text: "pre" }), textDelta(0, "fix"), a.end(0), a.stop("end_turn"), a.done],
  "thinking": [a.start(), a.block(0, { type: "thinking", thinking: "", signature: "" }), a.delta(0, { type: "thinking_delta", thinking: "hm" }), a.delta(0, { type: "signature_delta", signature: "s1" }), a.delta(0, { type: "signature_delta", signature: "s2" }), a.end(0), a.block(1, { type: "text", text: "" }), textDelta(1, "a"), a.end(1), a.stop("end_turn"), a.done],
  "redacted thinking": [a.start(), a.block(0, { type: "redacted_thinking", data: "opaque" }), a.end(0), a.stop("end_turn"), a.done],
  "a tool call": [a.start(), tool(0, "tu_1", "bash"), args(0, '{"command":'), args(0, '"ls"}'), a.end(0), a.stop("tool_use"), a.done],
  "two calls": [a.start(), tool(0, "tu_1", "bash"), tool(1, "tu_2", "read"), args(1, "{}"), args(0, '{"a":1}'), a.end(1), a.end(0), a.stop("tool_use"), a.done],
  "a call with its input at the start": [a.start(), tool(0, "tu_1", "bash", { command: "ls" }), a.end(0), a.stop("tool_use"), a.done],
  "a repeated id": [a.start(), tool(0, "tu_1", "bash"), a.end(0), tool(1, "tu_1", "bash"), a.end(1), a.stop("tool_use"), a.done],
  "an unoffered tool": [a.start(), tool(0, "tu_1", "Bash"), a.end(0), a.stop("tool_use"), a.done],
  "malformed arguments": [a.start(), tool(0, "tu_1", "bash"), args(0, '{"a":'), a.end(0), a.stop("tool_use"), a.done],
  "a block never closed": [a.start(), tool(0, "tu_1", "bash"), args(0, "{}"), a.stop("tool_use"), a.done],
  "a call cut at the token limit": [a.start(), tool(0, "tu_1", "bash"), args(0, '{"a":'), a.end(0), a.stop("max_tokens"), a.done],
  "deltas for nothing": [a.start(), textDelta(3, "x"), args(0, "{}"), a.end(7), ...say, textDelta(0, "after"), a.stop("end_turn"), a.done],
  "an unknown block": [a.start(), a.block(0, { type: "server_tool_use", id: "s", name: "n" }), a.end(0), a.block(1, { type: "text", text: "" }), textDelta(1, "a"), a.end(1), a.stop("end_turn"), a.done],
  "pings and unknown events": [event("ping", { type: "ping" }), a.start(), ": c\n\n", event("other", "not json"), ...say, a.stop("end_turn"), a.done],
  "usage with caches": [a.start({ input_tokens: 10, output_tokens: 1, cache_read_input_tokens: 4, cache_creation_input_tokens: 2 }), ...say, event("message_delta", { type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { input_tokens: 11, output_tokens: 3, cache_read_input_tokens: null, output_tokens_details: { thinking_tokens: 1 } } }), a.done],
  "a delta without usage": [a.start(), ...say, event("message_delta", { type: "message_delta", delta: { stop_reason: "end_turn" } }), a.done],
  "another model answers": [a.start(undefined, "served"), a.stop("end_turn"), a.done],
  "an empty answer": [a.start(), a.stop("end_turn"), a.done],
  "usage fills the window": [a.start({ input_tokens: 99999, output_tokens: 0 }), ...say, a.stop("end_turn"), a.done],
  "no message_stop": [a.start(), ...say, a.stop("end_turn")],
  "no stop reason": [a.start(), ...say, a.done],
  "nothing at all": [],
  "no message_start": [...say, a.stop("end_turn"), a.done],
  "a call and no message_stop": [a.start(), tool(0, "tu_1", "bash"), a.end(0), a.stop("tool_use")],
  "an error event": [a.start(), event("error", { type: "error", error: { type: "overloaded_error", message: "Overloaded" } })],
  "content after the stop": [a.start(), a.stop("end_turn"), a.done, ...say],
  "a call without arguments": [a.start(), tool(0, "tu_1", "bash"), a.end(0), a.stop("tool_use"), a.done],
  "repaired json in an event": [a.start(), a.block(0, { type: "text", text: "" }), "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"a\tb \\q\"}}\n\n", a.end(0), a.stop("end_turn"), a.done],
  "no blank line at the end": [a.start(), ...say, a.stop("end_turn"), "event: message_stop\ndata: {\"type\":\"message_stop\"}"],
  "other line ends": [`${a.start()}${a.stop("end_turn")}${a.done}`.replaceAll("\n", "\r\n")],
  "bare carriage returns": [`${a.start()}${say.join("")}${a.stop("end_turn")}${a.done}`.replaceAll("\n", "\r")],
};
for (const reason of ["pause_turn", "stop_sequence", "sensitive", "refusal", "max_tokens", "model_context_window_exceeded", "weird"]) {
  anthropic[`stop ${reason}`] = [a.start(), ...say, a.stop(reason), a.done];
}
anthropic["stop refusal explained"] = [a.start(), a.stop("refusal", { stop_details: { explanation: "I will not." } }), a.done];
const claude = { protocol: "anthropic-messages" as const, path: "" };
for (const [name, pieces] of Object.entries(anthropic)) {
  add("model_answers", `anthropic ${name}`, claude, stream(pieces));
  if (!/line ends|carriage/.test(name)) add("model_answers", `anthropic split ${name}`, claude, stream(resplit(pieces), { gap: 1 }));
}

// The client of its own: chat only, streamed.
const chat: Record<string, (string | Uint8Array)[]> = {
  "plain": [data(d({ content: "Hel" })), data(d({ content: "lo 👍" })), ...stop],
  "length": [data(d({ content: "a" }, "length")), data("[DONE]")],
  "reasoning is ignored": [data(d({ reasoning_content: "x", content: "" })), data(d({ content: "a" })), ...stop],
  "a tool call": [data(d({ content: "a" })), data(call(0, "c1", "bash", "{}")), ...end],
  "empty tool calls": [data(d({ tool_calls: [], content: "a" }, "stop"))],
  "no finish": [data(d({ content: "a" })), data("[DONE]")],
  "another finish": [data(d({ content: "a" }, "content_filter"))],
  "no content": [data(d({}, "stop"))],
  "nothing": [],
  "done stops reading": [data(d({ content: "a" }, "stop")), data("[DONE]"), data(d({ content: "b" }))],
  "content after the finish": [data(d({ content: "a" }, "stop")), data(d({ content: "b" }))],
  "an error": [data({ error: { message: "no memory" } })],
  "an error without a message": [data({ error: { code: 1 } })],
  "half usage": [data(d({ content: "a" }, "stop", { usage: { prompt_tokens: 1 } })), data({ usage: { prompt_tokens: 1, completion_tokens: "2" } }), data({ usage: { prompt_tokens: 4, completion_tokens: 2 } })],
  "odd frames": [": c\r\n\r\n", "event: x\n\n", "data:  \n\n", "data:{\"choices\":\r\ndata:[{\"delta\":{\"content\":\"j\"},\"finish_reason\":\"stop\"}]}\r\n\r\n", "data: [DONE]\n\n"],
  "an unfinished frame": [data(d({ content: "a" }, "stop")), "data: {"],
};
for (const [name, pieces] of Object.entries(chat)) {
  add("model_answers", `chat ${name}`, { tools: false }, stream(pieces));
  add("model_answers", `chat split ${name}`, { tools: false }, stream(resplit(pieces), { gap: 1 }));
}
// Five pieces of a mebibyte each, written out by the recorder and the replay alike.
add("model_answers", "chat byte order mark", { tools: false }, stream([new Uint8Array([0xef, 0xbb]), new Uint8Array([0xbf]), data(d({ content: "a" })), ...stop], { gap: 20 }));
add("model_answers", "chat oversized frame", { tools: false }, stream([], { filler: 5, gap: 1 }));
add("model_answers", "chat anthropic protocol", { ...claude, tools: false, path: "/base" });

// Whole answers.
const whole = (message: unknown, finish: unknown = "stop", more: object = {}) => json(200, { choices: [{ message, finish_reason: finish }], ...more });
const fn = (id: unknown, name: unknown, argsText: unknown) => ({ id, type: "function", function: { name, arguments: argsText } });
const wholeAnswers: Record<string, any> = {
  "text": whole({ content: "done 漢" }, "stop", { usage: { prompt_tokens: 5, completion_tokens: 2 } }),
  "reasoning and text": whole({ reasoning_content: "why", content: "a", reasoning: "ignored" }),
  "length": whole({ content: "a" }, "length"),
  "nothing": whole({}),
  "calls": whole({ content: null, tool_calls: [fn("c1", "bash", "{}"), fn("c2", "read", '{"a":1}')] }, "tool_calls"),
  "calls and stop": whole({ tool_calls: [fn("c1", "bash", "{}")] }, "stop"),
  "calls cut": whole({ tool_calls: [fn("c1", "bash", "{}")] }, "length"),
  "a repeated id": whole({ tool_calls: [fn("c1", "bash", "{}"), fn("c1", "bash", "{}")] }, "tool_calls"),
  "no id": whole({ tool_calls: [fn("", "bash", "{}")] }, "tool_calls"),
  "no arguments": whole({ tool_calls: [fn("c", "bash", undefined)] }, "tool_calls"),
  "bad arguments": whole({ tool_calls: [fn("c", "bash", "{")] }, "tool_calls"),
  "array arguments": whole({ tool_calls: [fn("c", "bash", "[]")] }, "tool_calls"),
  "unoffered": whole({ tool_calls: [fn("c", "rm", "{}")] }, "tool_calls"),
  "calls not a list": whole({ tool_calls: {} }),
  "calls null": whole({ content: "a", tool_calls: null }),
  "no choices": json(200, {}),
  "empty choices": json(200, { choices: [] }),
  "not an object": json(200, [1]),
  "no message": json(200, { choices: [{}] }),
  "no finish": whole({ content: "a" }, null),
  "no finish field": json(200, { choices: [{ message: { content: "a" } }] }),
  "a filter": whole({ content: "a" }, "content_filter"),
  "a numeric finish": whole({ content: "a" }, 3),
  "half usage": whole({ content: "a" }, "stop", { usage: { prompt_tokens: 5 } }),
};
for (const [name, answer] of Object.entries(wholeAnswers)) add("model_answers", `whole ${name}`, { streaming: false }, answer);
add("model_answers", "whole images are refused", { streaming: false, vision: true }, undefined, { request: { tools: [], messages: [message("user", [{ type: "image", attachment: attachments[0] }])] } });
add("model_answers", "chat images are refused", { tools: false }, undefined, { request: { tools: [], messages: [message("user", [{ type: "image", attachment: attachments[0] }])] } });

// Failures by status, on every path.
const paths: [string, Partial<typeof baseConfig>][] = [["openai", {}], ["anthropic", claude], ["chat", { tools: false }], ["whole", { streaming: false }]];
const bodies: [string, (status: number) => any][] = [
  ["object", (s) => json(s, { error: { message: "It failed.", type: "x", code: "y" } })],
  ["anthropic shape", (s) => json(s, { type: "error", error: { type: "api_error", message: "It failed." } })],
  ["no error field", (s) => json(s, { detail: "nope" })],
  ["top message", (s) => json(s, { message: "top level" })],
  ["error text", (s) => json(s, { error: "just text" })],
  ["error list", (s) => json(s, { error: [1, 2] })],
  ["empty error", (s) => json(s, { error: {} })],
  ["number", (s) => json(s, "5")],
  ["null", (s) => json(s, "null")],
  ["zero", (s) => json(s, "0")],
  ["text", (s) => textBody(s, "  plain words  ")],
  ["empty", (s) => textBody(s, "")],
  ["long", (s) => json(s, { error: { note: "n".repeat(5000) } })],
  ["long text", (s) => textBody(s, `${"漢".repeat(1500)}😀`)],
  ["metadata", (s) => json(s, { error: { message: "m", metadata: { raw: "raw detail" } } })],
];
for (const [path, config] of paths) {
  for (const status of [400, 401, 403, 404, 413, 429, 500, 502, 503]) {
    for (const [name, body] of bodies) {
      // Each body shape at two statuses, and each status with the plain shapes.
      if (!["object", "text", "empty"].includes(name) && status !== 400 && status !== 500) continue;
      add("model_errors", `${path} ${status} ${name}`, config, body(status));
    }
  }
  add("model_errors", `${path} closed before the headers`, config, { status: 200, contentType: SSE, pieces: [], ending: "hangup" });
  add("model_errors", `${path} closed early`, config, stream(path === "anthropic" ? [a.start(), a.block(0, { type: "text", text: "" }), textDelta(0, "par")] : [data(d({ content: "par" }))], { ending: "drop" }));
  add("model_errors", `${path} closed during a call`, config, stream(path === "anthropic" ? [a.start(), tool(0, "t", "bash"), args(0, "{}"), a.end(0)] : [data(call(0, "c1", "bash", "{}"))], { ending: "drop" }));
  add("model_errors", `${path} error body cut`, config, { ...json(500, '{"error":{"message":"half'), ending: "drop" });
}

// Overflow and quota wording, as the text of an error inside the stream.
const wording = [
  "prompt is too long: 213462 tokens > 200000 maximum", "request_too_large", "input is too long for requested model",
  "Your input exceeds the context window of this model", "exceeds the model's maximum context length of 131,072 tokens",
  "Input length (265330) exceeds model's maximum context length (262144).", "exceeds maximum context length of 4096 token",
  "The input token count (1196265) exceeds the maximum number of tokens allowed", "maximum prompt length is 131072",
  "Please reduce the length of the messages or completion", "maximum context length is 8192 tokens",
  "Input length 9 exceeds the maximum allowed input length of 8,000 tokens.", "The input (5 tokens) is longer than the model's context length (3 tokens).",
  "prompt token count of 9 exceeds the limit of 8", "the request exceeds the available context size, try increasing it",
  "tokens to keep from the initial prompt is greater than the context length", "context window exceeds limit",
  "Your request exceeded model token limit: 1", "too large for model with 32768 maximum context length",
  "Prompt has 1,000 tokens, but the configured context size is 500 tokens", "model_context_window_exceeded",
  "prompt too long; exceeded max context length by 4 tokens", "Range of input length should be [1, 100]", "context_length_exceeded",
  "context length exceeded", "too many tokens", "token limit exceeded", "400 status code (no body)", "413 (no body)",
  "Throttling error: too many tokens", "Service unavailable: too many tokens", "rate limit: too many tokens", "too many requests, too many tokens",
  "context-window-overflowed", "context window limit exceeded", "maximum supported context window", "max context length",
  "request is too large for the model's context window", "messages are too long for this context", "input too long for this model",
  "the prompt overflows the context", "request is larger than the model context length",
  "insufficient_quota", "insufficient balance", "Insufficient credits", "quota exceeded", "usage limit reached", "quota-exhausted",
  "You exceeded your current quota", "exceeds the quota", "balance depleted", "credits exhausted", "out of credits", "out of budget",
  "429 slow down", "rate-limit", "RateLimit", "ratelimited", "401 Unauthorized", "code 403.", "1401 is a number", "failed to buffer the request body: length limit exceeded",
  "payload too large", "request body too large", "413", "400", "invalid request", "Invalid_Request_Error", "500", "529 overloaded", "5000 tokens", "time out", "timed out",
  "Timeout", "stream ended before message_stop", "stream ended without done", "network down", "connection reset", "socket hang up",
  "fetch failed", "ECONNREFUSED", "econnrefused", "other side closed", "HTTP2 request did not get a response", "WebSocket closed unexpectedly",
  "terminated", "premature close", "disconnected", "something else", "prompt is short", "context", "quota", "a balance", "exceeds",
  "maximum context length is many tokens", "exceeds the maximum context length", "too long", "the answer is too large for the screen",
  "PROMPT IS TOO LONG", "noncontext length exceeded", "context length exceededness",
];
for (const [index, words] of wording.entries()) add("model_texts", `${index} ${words}`, {}, stream([data({ error: { message: words } })]));
for (const words of ["", "xcontext window", "ſtream ended before", "K tokens ınvalid request", "out of credıts", "ratelımit",
  "exceeds the context\nwindow", "input token count\nexceeds the maximum", "the input exceeds\u2028the model context"]) {
  add("model_texts", `edge ${JSON.stringify(words)}`, {}, stream([data({ error: { message: words || "x" } })]));
}

// Cancellation.
for (const [path, config] of paths) {
  const partial = path === "anthropic"
    ? [a.start(), a.block(0, { type: "text", text: "" }), textDelta(0, "a"), textDelta(0, "b")]
    : [data(d({ content: "a" })), data(d({ content: "b" }))];
  const calls = path === "anthropic" ? [a.start(), tool(0, "t", "bash"), args(0, '{"a":'), args(0, "1")] : [data(call(0, "c1", "bash", '{"a":')), data(call(0, undefined, undefined, "1"))];
  const complete = path === "anthropic" ? [a.start(), tool(0, "t", "bash"), args(0, "{}"), textDelta(0, "")] : [data(call(0, "c1", "bash", "{}")), data(call(0, undefined, undefined, ""))];
  add("model_cancel", `${path} before the start`, config, undefined, { cancel: "start" });
  add("model_cancel", `${path} before the headers`, config, { status: 200, contentType: SSE, pieces: [], ending: "silent" }, { cancel: "before-headers" });
  add("model_cancel", `${path} after the end`, config, undefined, { cancel: "end" });
  if (path === "whole") continue;
  add("model_cancel", `${path} in text`, config, stream(partial, { ending: "stall" }), { cancel: path === "chat" ? 2 : 3 });
  add("model_cancel", `${path} at the first chunk`, config, stream(partial, { ending: "stall" }), { cancel: 1 });
  if (path === "chat") continue;
  add("model_cancel", `${path} in a call`, config, stream(calls, { ending: "stall" }), { cancel: 3 });
  add("model_cancel", `${path} after a whole call`, config, stream(complete, { ending: "stall" }), { cancel: path === "openai" ? 3 : 2 });
}

// ---------------------------------------------------------------- record

const node = Bun.spawnSync(["node", join(import.meta.dir, "model_record.ts")], {
  stdin: Buffer.from(JSON.stringify({ oracle: ORACLE, cases: Object.values(groups).flat().map((c) => ({ ...c, images: pictures })) })),
  stderr: "inherit",
  maxBuffer: 1 << 29,
});
if (node.exitCode !== 0) throw new Error(`the recorder ended with ${node.exitCode}`);
const recorded = JSON.parse(node.stdout.toString());
let at = 0;
for (const [group, cases] of Object.entries(groups)) {
  const done = cases.map((testCase) => ({ ...testCase, ...recorded.results[at++] }));
  const text = JSON.stringify(done);
  if (text.includes(recorded.origin)) throw new Error(`${group} names this machine's server`);
  writeGolden("agent", `${group}.json`, { pictures: group === "model_requests" || group === "model_answers" ? pictures : {}, cases: done });
}

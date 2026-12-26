/**
 * Records what the harness's token meter, tool result pruner and compaction engine make of
 * seeded sessions, and the small texts of the prompt, runtime context, reminders and spill
 * policy. `crates/ubume-agent/tests/context.rs` replays them.
 */
import { int, pick, rng, writeGolden } from "../lib.ts";
import { Context, Service, dsh, internals, pack, url } from "./context_lib.ts";

const sessionModule = await dsh("dsh-session");
const projections = await dsh("dsh-session-projection");
const meterModule = await dsh("dsh-token-meter");
const prunerModule = await dsh("dsh-compaction-tool-result-pruner");
const compactionModule = await dsh("dsh-compaction-basic");
const systemPromptModule = await dsh("dsh-system-prompt");
const repeatModule = await dsh("dsh-repeat-tool-reminder");
const spillPolicy = await dsh("dsh-spill-policy");
const spillLocal = await dsh("dsh-spill-local");

const random = rng(20261222);
const chance = (p: number) => random() < p;

// What the fake model answers the next summary request with, and what it was asked.
let reply: unknown[] = [];
let asked: any[] = [];
let contextWindow = 32000;
class Llm extends Service {
  constructor(ctx: unknown) {
    super(ctx, "llm");
  }
  async *stream(options: any) {
    asked.push(options);
    for (const chunk of reply) yield chunk;
  }
  async resolveModelInfo() {
    return { context: { contextWindow } };
  }
  imageRequestPricing() {}
}

const ctx = new Context();
await ctx.plugin(projections.default ?? projections);
await ctx.plugin(sessionModule.default);
await ctx.plugin(Llm);
await ctx.plugin(meterModule.default);
await ctx.plugin(prunerModule.default, { thresholdChars: 8192, headChars: 4096, tailChars: 1024 });
await ctx.plugin(compactionModule.default, {});
const meter = ctx.get("tokenMeter");
const pruner = ctx.get("toolResultPruner");
const compaction = ctx.get("compaction");

const units = ["a", "word ", "漢字かな", "👍", "👩‍👩‍👧", "e\u0301", "line\r\n", "\u001b[31m", "\u0007", '"\\', "x y\tz ", "\u2028"];
const text = (length: number) => {
  const unit = pick(random, units);
  return unit.repeat(Math.max(1, Math.round(length / unit.length)));
};
const someLength = () =>
  pick(random, [0, 1, 3, 4, 5, 40, 200, 1000, 3000, 8191, 8192, 8193, 9000, 12000, 30000]);
/** A text whose cut at the head or tail budget falls on an emoji. */
const cutAtBudget = () =>
  pick(random, [
    () => `${"a".repeat(4095)}👍${"b".repeat(5000)}`,
    () => `${"a".repeat(4096)}👍${"b".repeat(5000)}`,
    () => `${"c".repeat(6000)}👍${"d".repeat(1023)}`,
    () => `${"c".repeat(6000)}👍${"d".repeat(1024)}`,
  ])();

let ids = 0;
const nextId = () => `m${++ids}`;
const userData = (content: unknown[], source: unknown = { kind: "user" }) => ({ content, source, role: "user", id: nextId() });

interface Plan {
  turns: number;
  steps: number;
  long: number;
  head: boolean;
}

/** One entry to append: type, data and surface options. */
type Entry = [string, any, { surfaceOp?: unknown; sourceEventSeqs?: number[] }?];

/** A session's entries, built step by step the way the agent loop writes them. */
function build(plan: Plan) {
  const entries: Entry[] = [];
  const push = (type: string, data: any, options?: Entry[2]) => entries.push([type, data, options]) - 1;
  const system = text(pick(random, [0, 20, 400, 3000]));
  const toolList = Array.from({ length: int(random, 0, 4) }, (_, i) => ({
    name: `tool_${i}`,
    description: text(int(random, 1, 300)),
    parameters: { type: "object", properties: { a: { type: "string" } }, required: ["a"] },
  }));
  let config: Record<string, unknown> = { provider: "ubume-local", model: "fixture", maxTokens: 8192 };
  if (chance(0.2)) config.reasoningEffort = "low";
  let logged = false;
  let call = 0;
  if (plan.head && chance(0.15)) push("session/end-seed", {});
  const append = { surfaceOp: "append" } as const;
  for (let turn = 1; turn <= plan.turns; turn += 1) {
    push("turn/start", { turn });
    const steps = int(random, 1, plan.steps);
    for (let step = 1; step <= steps; step += 1) {
      const last = turn === plan.turns && step === steps;
      push("step/start", { turn, step });
      if (step === 1) {
        push("user/message", userData([{ type: "text", text: text(chance(plan.long) ? someLength() : int(random, 1, 80)) }]), append);
        if (chance(0.4)) {
          push("user/message", userData([{ type: "text", text: `Current runtime context. ${text(100)}` }], { kind: "plugin", plugin: "@deepseek-ai/dsh-system-prompt" }), append);
        }
      }
      if (plan.head && (!logged || chance(0.06))) {
        if (logged) config = { ...config, maxTokens: int(random, 100, 9000) };
        const header: any = { config };
        if (system) header.system = system;
        if (toolList.length) header.tools = toolList;
        if (chance(0.1)) header.adapterDefaults = pick(random, [{ maxTokens: true }, config.reasoningEffort ? { reasoningEffort: true } : {}]);
        push("request/header", { header, reason: logged ? "change" : "initial" });
        logged = true;
      }
      // The last step may be one whose request has just been refused.
      if (last && chance(0.2)) return { entries, turn };
      const calls = chance(0.6) ? int(random, 1, 3) : 0;
      const content: any[] = [];
      if (chance(0.3)) content.push({ type: "reasoning", text: text(int(random, 1, 500)) });
      if (chance(0.5) || !calls) content.push({ type: "text", text: text(int(random, 1, chance(plan.long) ? 6000 : 200)) });
      for (let i = 0; i < calls; i += 1) {
        content.push({ type: "tool-call", id: `call-${++call}`, name: pick(random, ["bash", "read", "漢"]), arguments: JSON.stringify({ a: text(int(random, 1, 100)) }) });
      }
      if (chance(0.04)) content.length = 0;
      const chunks: number[] = [];
      for (const [index, block] of content.entries()) {
        chunks.push(push("assistant/chunk", { turn, step, chunk: { type: "block-end", index, block } }));
      }
      // Some servers report no usage, some far less and some far more than the estimate.
      const usage = pick(random, [
        undefined,
        { inputTokens: int(random, 1, 50), outputTokens: 1 },
        { inputTokens: int(random, 3000, 60000), outputTokens: int(random, 1, 900), totalTokens: 7 },
        { inputTokens: int(random, 100, 9000), outputTokens: 20, cacheReadTokens: int(random, 1, 9000), cacheWriteTokens: 3 },
      ]);
      const interrupted = chance(0.05);
      push(
        "assistant/message",
        { turn, step, message: { role: "assistant", content, source: { kind: "model", provider: "ubume-local", model: "fixture" }, id: nextId() }, ...(usage ? { usage } : {}), ...(interrupted ? { interrupted } : {}) },
        { surfaceOp: "append", ...(chance(0.9) ? { sourceEventSeqs: chunks } : {}) },
      );
      const results = content.filter((block) => block.type === "tool-call");
      for (const [i, block] of results.entries()) {
        const length = chance(plan.long) ? someLength() : int(random, 0, 300);
        const blocks: any[] = [{ type: "text", text: chance(plan.long / 3) ? cutAtBudget() : text(length) }];
        if (length === 0) blocks.length = 0;
        if (chance(0.15)) blocks.push({ type: "image", attachment: { id: "i", mediaType: "image/png", bytes: 5 } });
        if (chance(0.25)) blocks.push({ type: "text", text: text(chance(plan.long) ? someLength() : 30) });
        push("tool/call", { turn, step, callId: block.id, name: block.name, arguments: block.arguments });
        // A call without a result is what an interrupted session holds.
        if (i === results.length - 1 && last && chance(0.1)) continue;
        push(
          "tool/result",
          { turn, step, message: { source: { kind: "tool", callId: block.id }, content: [{ type: "tool-result", toolCallId: block.id, content: blocks, isError: chance(0.1) }], role: "user", id: nextId() } },
          append,
        );
      }
      push("step/end", { turn, step });
    }
    if (turn < plan.turns || chance(0.12)) push("turn/end", { turn, reason: { kind: "completed" } });
  }
  return { entries, turn: plan.turns };
}

let sessions = 0;
function open(entries: Entry[]) {
  const session = ctx.sessions.create(`s${++sessions}`);
  for (const [type, data, options] of entries) session.append(type, structuredClone(data), ...(options ? [options] : []));
  return session;
}

const record = (event: any) => ({ type: event.type, data: event.data, sourceEventSeqs: event.sourceEventSeqs, surfaceOp: event.surfaceOp });
const appended = (session: any, from: number) => {
  const events = [];
  for (let seq = from; seq < session.seq; seq += 1) events.push(record(session.eventAt(seq)));
  // Ids of this run are replaced by fixed words.
  let out = JSON.stringify(events);
  for (const [, id] of out.matchAll(/"(?:compactionId|id)":"([0-9a-f]{8}-[0-9a-f-]{27})"/g)) out = out.replaceAll(id as string, "<id>");
  return JSON.parse(out);
};

const summaries: (() => unknown[])[] = [];
const textReply = (value: string, finish: unknown = { kind: "stop" }, usage = chance(0.7)) => [
  { type: "block-start", index: 0, blockType: "text" },
  { type: "text-delta", index: 0, text: value },
  ...(usage ? [{ type: "usage", usage: { inputTokens: 90, outputTokens: 9, totalTokens: 99 } }] : []),
  { type: "finish", reason: finish },
];
summaries.push(
  () => textReply("## Primary Request and Intent\n- short"),
  () => textReply("## Primary Request and Intent\n- short"),
  () => textReply("s"),
  () => textReply(text(int(random, 100, 2000))),
  () => [{ type: "reasoning-delta", index: 0, text: "thinking" }, ...textReply("done").map((c: any) => ("index" in c ? { ...c, index: 1 } : c))],
  () => textReply(text(60000)),
  () => textReply("  \n "),
  () => [{ type: "finish", reason: { kind: "stop" } }],
  () => textReply("cut", { kind: "max-tokens" }),
  () => textReply("x", { kind: "error", failure: { message: "400 context too long", code: "CONTEXT_WINDOW_EXCEEDED" } }),
  () => [{ type: "finish", reason: { kind: "aborted", failure: { message: "pi-ai request aborted by caller", code: "ABORTED" } } }],
  () => [{ type: "block-end", index: 0, block: { type: "image", attachment: { id: "i" } } }, { type: "finish", reason: { kind: "stop" } }],
);

const agentOf = (session: any) => ({ session, options: { provider: "ubume-local", model: "fixture" } });
const signal = new AbortController().signal;

const cases = [];
for (let index = 0; index < 330; index += 1) {
  const plan: Plan = {
    turns: int(random, 1, pick(random, [1, 2, 3, 6])),
    steps: int(random, 1, 4),
    long: pick(random, [0, 0.1, 0.35]),
    head: chance(0.96),
  };
  ids = 0;
  const { entries, turn } = build(plan);
  // Some sessions have been compacted before, and go on.
  if (chance(0.2)) {
    const session = open(entries);
    reply = textReply("## Primary Request and Intent\n- earlier", { kind: "stop" }, true);
    contextWindow = 1000;
    try {
      const result = await compaction.compactIfNeeded(agentOf(session), "context-overflow", signal);
      if (result) {
        const more = appended(session, entries.length);
        for (const event of more) entries.push([event.type, event.data, event.surfaceOp ? { surfaceOp: event.surfaceOp, sourceEventSeqs: event.sourceEventSeqs } : undefined]);
      }
    } catch {}
  }
  if (chance(0.04)) entries.push(["compaction/start", { compactionId: "left-open", turn }]);

  const base = open(entries);
  const measured = meter.measure(base);
  const measure = (value: any) => ({
    total: value.totalTokens,
    surface: value.surfaceTokens,
    baseline: value.baseline.tokens,
    delta: value.surfaceDeltaTokens,
    usage: value.baseline.kind === "usage",
    nodes: value.nodes.map((node: any) => [node.seq, node.tokens]),
  });
  const header = base.requestHeader();
  let override;
  if (header && chance(0.3)) {
    const changed = structuredClone(header) as any;
    pick(random, [
      () => {},
      () => (changed.system = "another"),
      () => (changed.config.maxTokens = 1),
      () => (changed.adapterDefaults = { maxTokens: true }),
      () => (changed.tools = []),
    ])();
    override = { header: changed, measured: measure(meter.measure(base, changed)) };
  }

  const ops = [];
  {
    const session = open(entries);
    pruner.pruneSession(session);
    ops.push({ op: "prune", appended: appended(session, entries.length), after: measure(meter.measure(session)) });
  }
  for (const op of ["pressure", chance(0.5) ? "overflow" : "pressure"]) {
    const session = open(entries);
    asked = [];
    const picked = pick(random, summaries)();
    reply = picked;
    // Around the point where compaction starts.
    const share = pick(random, [0.3, 0.7, 0.99, 1, 1.01, 1.4, 3, 8]);
    contextWindow = Math.max(2, Math.round(measured.totalTokens / 0.8 / share) + int(random, -2, 2));
    const generation = session.surface.replaceGeneration;
    let result: string;
    try {
      const value = await compaction.compactIfNeeded(agentOf(session), op === "overflow" ? "context-overflow" : "pressure", signal);
      result = value ? "compacted" : "nothing";
    } catch (error: any) {
      result = `failed: ${error.message}`;
    }
    ops.push({
      op,
      contextWindow,
      reply: picked,
      result,
      retry: session.surface.replaceGeneration > generation,
      requests: asked.map((request) => ({
        provider: request.provider,
        model: request.model,
        system: request.system ?? null,
        tools: request.tools ?? [],
        maxTokens: request.maxTokens,
        purpose: request.purpose,
        // A summary made earlier in the session has an id of its own.
        messages: request.messages.slice(0, -1).map((message: any) => (/^m\d+$/.test(message.id) ? message.id : "<id>")),
        instruction: { content: request.messages.at(-1).content, source: request.messages.at(-1).source },
      })),
      appended: appended(session, entries.length),
    });
  }
  cases.push({
    events: entries.map(([type, data, options]) => ({ type, data, sourceEventSeqs: options?.sourceEventSeqs, surfaceOp: options?.surfaceOp })),
    measured: measure(measured),
    override,
    ops,
  });
}

// The instruction text is the same in every request.
const instructions = new Set<string>();
for (const item of cases) for (const op of item.ops) for (const request of (op as any).requests ?? []) instructions.add(JSON.stringify(request.instruction));
if (instructions.size !== 1) throw new Error("expected one compaction instruction");
const instruction = JSON.parse([...instructions][0] as string);
for (const item of cases) for (const op of item.ops) for (const request of (op as any).requests ?? []) delete request.instruction;

for (let part = 0; part < 3; part += 1) {
  writeGolden("agent", `context_sessions_${part}.json`, pack({ instruction, cases: cases.filter((_, i) => i % 3 === part) }));
}

// ---- prompt and runtime context ----

const { renderPrompt, renderContextSections, joinContextSections } = systemPromptModule;
const { RuntimeContextProjection } = await internals(
  "dsh-agent-loop",
  "const SOURCE = \"@deepseek-ai/dsh-system-prompt\"",
  "//#endregion",
  ["RuntimeContextProjection"],
  `import { createUserMessage } from ${url("dsh-llm")};\nimport { SessionSeq, isReplacementSurfaceEvent } from ${url("dsh-session")};`,
);
const { renderPolicyContext } = await internals("dsh-sandbox-policy", "function renderPolicyContext", "/** The sandbox-mode", ["renderPolicyContext"]);
const approvalTexts = await internals("dsh-user-approval", "const NEVER_SENTENCE", "function hasOpenTurn", ["NEVER_SENTENCE", "ASK_SENTENCE"]);

const pieces = ["", "plain", "{{provider}}", "{{model}}", "{{cwd}}", "{{", "}}", "{", "}", "{{nope}}", "{{Model}}", "{{ model }}", "{{}}", "{{a{b}}", "{{{model}}}", "a\n\nb", "漢字👍", "}} then {{ and a long tail of text"];
const sectionText = () => (chance(0.3) ? "" : Array.from({ length: int(random, 1, 4) }, () => (chance(0.6) ? pick(random, ["plain ", "{{model}}", "{", "漢"]) : pick(random, pieces))).join(""));
const prompts = [];
for (let index = 0; index < 400; index += 1) {
  const sections = Array.from({ length: int(random, 0, 4) }, (_, i) => ({ name: `${pick(random, ["b", "a", "tool:x", "Z"])}${i}`, order: pick(random, [-1000, 0, 0, 500, 1000]), text: sectionText() }));
  const variables: Record<string, string | undefined> = { provider: "ubume-local", model: pick(random, ["m", "{{cwd}}"]), cwd: chance(0.2) ? undefined : "/work" };
  const assembled = [...sections].sort((a, b) => a.order - b.order || (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
  const out = (run: () => unknown) => {
    try {
      return { ok: run() };
    } catch (error: any) {
      return { error: error.message };
    }
  };
  const byOrder = [...sections].sort((a, b) => a.order - b.order);
  prompts.push({
    sections,
    variables,
    prompt: out(() => renderPrompt({ sections: assembled, variables })),
    context: out(() => joinContextSections(renderContextSections({ contexts: byOrder, variables }))),
  });
}

// The snapshot the model is sent, over sessions in which earlier ones stay, are compacted away
// or were never there.
const contexts = [];
for (let index = 0; index < 120; index += 1) {
  const session = ctx.sessions.create(`p${index}`);
  const projection = new RuntimeContextProjection({ on: ctx.on.bind(ctx) }, session);
  const steps = [];
  for (let step = 0; step < int(random, 2, 9); step += 1) {
    if (chance(0.35) && session.surface.nodes.length) {
      const nodes = [...session.surface.nodes];
      const count = int(random, 1, nodes.length);
      session.append("user/message", userData([{ type: "text", text: "summary" }], { kind: "plugin", plugin: "compact" }), {
        surfaceOp: { op: "replace", start: nodes[0], end: nodes[count - 1] },
        sourceEventSeqs: nodes.slice(0, count),
      });
      steps.push({ compact: count });
      continue;
    }
    const sections = chance(0.25) ? [] : [{ name: "sandbox:policy", text: pick(random, ["one", "two"]) }, { name: "approval:policy", text: "ask" }];
    const current = joinContextSections(sections);
    // A projection made later, as a resumed session makes it, answers the same.
    const resumed = new RuntimeContextProjection({ on: () => {} }, session).project(current, sections);
    const message = projection.project(current, sections);
    if (!!message !== !!resumed) throw new Error("resumed projection differs");
    steps.push({ sections, message: message ? { content: message.content, source: message.source } : null });
    if (message) session.append("user/message", message, { surfaceOp: "append" });
  }
  contexts.push(steps);
}

// ---- reminders ----

const listeners: Record<string, any> = {};
repeatModule.apply({ on: (name: string, listener: unknown) => (listeners[name] = listener) }, { thresholds: [3, 5, 8], include: [], exclude: [], argumentsPreviewChars: 500 });
const argumentsOf = () =>
  pick<() => unknown>(random, [
    () => ({}),
    () => ({ b: 1, a: [true, null, { z: 0, y: -0 }] }),
    () => ({ a: [true, null, { y: 0, z: 0 }], b: 1 }),
    () => ({ "10": 1, "2": 2, b: 3, a: 4, ﬁ: 1, "😀": 2 }),
    () => JSON.parse('{"__proto__": 1, "a": 1e21, "b": 0.1}'),
    () => "not json {",
    () => ({ command: "x".repeat(pick(random, [480, 486, 487, 488, 600])) }),
    () => ({ command: `${"y".repeat(487)}👍${"z".repeat(40)}` }),
    () => ({ command: "漢".repeat(900) }),
  ])();
const repeats = [];
for (let index = 0; index < 60; index += 1) {
  const agent = {};
  const steps = [];
  let call = { name: "bash", args: argumentsOf() };
  for (let step = 0; step < int(random, 3, 14); step += 1) {
    if (chance(0.07)) {
      await listeners["agent/pre-step"]({ agent, messages: [{ source: { kind: "user" } }] }, async () => {});
      steps.push({ reset: true });
    }
    if (chance(0.15)) call = { name: pick(random, ["bash", "read"]), args: argumentsOf() };
    const decision = await listeners["tools/post-execute"]({ agent, name: call.name, arguments: call.args }, {}, async () => ({ kind: "accept" }));
    const message = decision.additionalContexts?.[0];
    steps.push({ tool: call.name, arguments: JSON.stringify(call.args), message: message ? { content: message.content, source: message.source } : null });
  }
  repeats.push(steps);
}

// ---- spilled results ----

let spillPath = "";
let spillFails = false;
let saved: any = null;
let post: any;
spillPolicy.apply(
  {
    on: (name: string, listener: unknown) => {
      if (name === "tools/post-execute") post = listener;
    },
    get: () => ({
      saveText: async (input: any) => {
        saved = { session: input.owner.sessionId, name: input.suggestedName, content: input.content };
        if (spillFails) throw new Error("disk full");
        return { locator: spillPath, retrievalHint: "Use read with offset/limit, or grep this path to search within it." };
      },
    }),
    logger: { warn: () => {} },
  },
  { maxInlineBytes: 50000 },
);
const spills = [];
for (let index = 0; index < 120; index += 1) {
  const block = () => {
    // A byte order mark is dropped from the start of each end that is kept.
    const unit = pick(random, ["a", "é", "漢", "👍", "ab\n", "\ufeff", "\ufeffa"]);
    const bytes = pick(random, [0, 10, 24999, 49999, 50000, 50001, 50003, 80000, 200000]);
    return { type: "text", text: unit.repeat(Math.ceil(bytes / Buffer.byteLength(unit))) };
  };
  const content: any[] = Array.from({ length: int(random, 0, 3) }, block);
  if (chance(0.1)) content.push({ type: "image", attachment: { id: "i" } });
  const tool = pick(random, ["bash", "bash", "grep", "read"]);
  spillPath = `/tmp/dsh-spill-AbC123/session-0123456789ab/${"f".repeat(12)}-${tool}.txt${pick(random, ["", "", "x".repeat(300), "x".repeat(49900), "x".repeat(51000)])}`;
  spillFails = chance(0.1);
  saved = null;
  const decision = await post(
    { agent: { session: { header: { id: "session-1" } } }, name: tool, callId: "c" },
    { content, isError: false },
    async () => ({ kind: "accept" }),
  );
  spills.push({ content, tool, path: spillPath, fails: spillFails, result: decision.content ?? content, saved });
}

for (const lead of ["\ufeff", "\ufeff\ufeff"]) {
  for (const body of ["a".repeat(60000), `${"b".repeat(30000)}${"\ufeff".repeat(9000)}${"c".repeat(100)}`, "short"]) {
    const content = [{ type: "text", text: `${lead}${body}` }];
    spillPath = "/tmp/dsh-spill-AbC123/session-0123456789ab/ffffffffffff-bash.txt";
    spillFails = false;
    saved = null;
    const decision = await post({ agent: { session: { header: { id: "session-1" } } }, name: "bash", callId: "c" }, { content, isError: false }, async () => ({ kind: "accept" }));
    spills.push({ content, tool: "bash", path: spillPath, fails: false, result: decision.content ?? content, saved });
  }
}

const names = ["", ".", "..", "bash.txt", "a b~c/d\\e", "漢👍.txt", "A-z_0.9"];
const store = {
  names: names.map((name) => [name, spillLocal.encodeSegment(name)]),
  sessions: ["", "session-1", "11111111-1111-4111-8111-111111111111", "漢"].map((id) => [id, spillLocal.sessionDir("/r", id)]),
};

writeGolden(
  "agent",
  "context_texts.json",
  pack({
    prompts,
    contexts,
    repeats,
    spills,
    store,
    policies: ["read-only", "workspace-write", "danger-full-access"].map((mode) => ({
      mode,
      root: '/work/a "b"\\c\n漢',
      text: renderPolicyContext({ mode, workspaceRoot: '/work/a "b"\\c\n漢' }),
    })),
    approvals: { ask: approvalTexts.ASK_SENTENCE, never: approvalTexts.NEVER_SENTENCE },
  }),
);
process.exit(0);

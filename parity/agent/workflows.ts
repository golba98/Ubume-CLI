/**
 * Records what the harness's workflow engine, `workflow` tool and `ralph` tool do, for
 * `crates/ubume-agent/tests/workflows.rs`. Everything runs in Node, as the harness does: the
 * engine's behaviour is V8's.
 *
 * Run: `bun parity/agent/workflows.ts` (needs `node` on PATH).
 */
import { spawnSync } from "node:child_process";
import { oracle, rng, int, pick, writeGolden } from "../lib.ts";

/** A script for both engines. `words`: how an engine words the error differs, only its name is compared. */
type Case = { id: string; script: string; args?: unknown; limits?: Record<string, number>; words?: boolean };

const agents = (n: number) => `Array.from({ length: ${n} }, (_, i) => () => agent('task ' + i))`;
const scripts: Case[] = [
  { id: "returns nothing", script: "log('hello')" },
  { id: "returns a value", script: "return { a: 1, b: [true, null, 'x'], c: 1.5e21, d: -0, e: 0.1 + 0.2, f: 1e-7 }" },
  { id: "key order", script: "return { z: 1, '10': 2, '2': 3, a: 4, ['__proto__']: 5 }" },
  { id: "args verbatim", script: "return args", args: { files: ["a", "b"], n: 3, deep: { x: null } } },
  { id: "no args", script: "return typeof args" },
  { id: "args mutated", script: "args.files.push('c'); return args", args: { files: [] } },
  { id: "one agent", script: "return await agent('say hi')" },
  { id: "labels", script: "await agent('a'.repeat(48)); await agent('b'.repeat(49)); await agent('first line\\nsecond'); await agent('p', { label: 'mine' }); return 1" },
  { id: "label cut in a pair", script: "return await agent('x'.repeat(46) + '\u{1F600}' + 'tail')" },
  { id: "phases", script: "phase('one'); await agent('a'); phase('two'); await agent('b'); await agent('c', { phase: 'other' }); log('done'); return 0" },
  { id: "structured", script: "return await agent('struct:{\"count\":3}', { schema: { type: 'object', properties: { count: { type: 'integer' } }, required: ['count'] } })" },
  { id: "no structured result", script: "return await agent('plain', { schema: { type: 'object' } })" },
  { id: "provider and model", script: "return await agent('a', { provider: 'p', model: 'm' })" },
  { id: "failed child", script: "const r = await agent('fail'); return [r, await agent('max'), await agent('aborted')]" },
  { id: "filter failed", script: "return (await parallel([() => agent('a'), () => agent('fail'), () => agent('b')])).filter(Boolean)" },
  { id: "start refused", script: "return await agent('boom')" },
  { id: "start refused in parallel", script: "return await parallel([() => agent('boom')])" },
  { id: "parallel order", script: "return await parallel(" + agents(6) + ")", limits: { concurrent: 2 } },
  { id: "parallel throwing thunk", script: "return await parallel([() => { throw new Error('x') }, async () => 2, () => 3, () => Promise.reject(new Error('y'))])" },
  { id: "parallel empty and sparse", script: "return [await parallel([]), await parallel([, () => 1]).then((r) => r.length)]" },
  { id: "parallel not an array", script: "return await parallel(5)" },
  { id: "parallel not a function", script: "return await parallel([() => 1, 2])" },
  { id: "parallel over the cap", script: "return await parallel(" + agents(4) + ")", limits: { items: 3 } },
  { id: "pipeline", script: "return await pipeline(['a', 'b'], (p, item, i) => agent(item + ':' + p + ':' + i), (p, item, i) => p + '|' + item + i)" },
  { id: "pipeline drops an item", script: "return await pipeline([1, 2, 3], (p) => { if (p === 2) throw new Error('no'); return p }, (p) => p * 10)" },
  { id: "pipeline misuse passes through", script: "return await pipeline([1], () => agent(''))" },
  { id: "pipeline needs items", script: "return await pipeline('a', (x) => x)" },
  { id: "pipeline needs stages", script: "return await pipeline([1])" },
  { id: "pipeline stage not a function", script: "return await pipeline([1], (x) => x, 'y')" },
  { id: "pipeline over the cap", script: "return await pipeline([1, 2], (x) => x)", limits: { items: 1 } },
  { id: "total cap", script: "return await parallel(" + agents(3) + ")", limits: { total: 2 } },
  { id: "total cap caught", script: "await agent('a'); try { await agent('b') } catch (e) { return [e.name, e.message] } return 'no'", limits: { total: 1 } },
  { id: "empty prompt", script: "return await agent('')" },
  { id: "prompt not a string", script: "return await agent(5)" },
  { id: "options not an object", script: "return await agent('a', [1])" },
  { id: "options null", script: "return await agent('a', null)" },
  { id: "options a date", script: "return await agent('a', new Date(0))" },
  { id: "options with a function", script: "return await agent('a', { label: () => 1 })" },
  { id: "options with undefined", script: "return await agent('a', { label: undefined })" },
  { id: "deferred option", script: "return await agent('a', { effort: 'high' })" },
  { id: "unknown option", script: "return await agent('a', { colour: 'red' })" },
  { id: "label not a string", script: "return await agent('a', { label: 3 })" },
  { id: "schema refused", script: "return await agent('a', { schema: { type: 'string', pattern: 'x' } })" },
  { id: "phase misuse", script: "phase('')" },
  { id: "log misuse", script: "log(1)" },
  { id: "throws an error", script: "const a = 1\nthrow new Error('boom')" },
  { id: "throws a type error", script: "throw new TypeError('bad type')" },
  { id: "throws a named class", script: "class E extends Error { constructor() { super('q'); this.name = 'Z' } }\nthrow new E()" },
  { id: "throws no message", script: "throw new Error()" },
  { id: "throws a string", script: "throw 'plain'" },
  { id: "throws a number", script: "throw 5" },
  { id: "throws null", script: "throw null" },
  { id: "throws undefined", script: "throw undefined" },
  { id: "throws an object", script: "throw { message: 'from message' }" },
  { id: "throws a stack", script: "throw { stack: 'my stack' }" },
  { id: "throws a bare object", script: "throw {}" },
  { id: "engine error", script: "const x = null\nreturn x.y", words: true },
  { id: "unknown name", script: "return require('fs')", words: true },
  { id: "return function", script: "return () => 1" },
  { id: "return nested function", script: "return { a: [1, { b: () => 1 }] }" },
  { id: "return nan", script: "return { a: NaN }" },
  { id: "return infinity", script: "return [-Infinity]" },
  { id: "return bigint", script: "return 1n" },
  { id: "return symbol", script: "return Symbol('s')" },
  { id: "return nested undefined", script: "return { a: undefined }" },
  { id: "return cycle", script: "const a = {}; a.self = a; return a" },
  { id: "return shared twice", script: "const a = [1]; return [a, a]" },
  { id: "return sparse", script: "return [1, , 3]" },
  { id: "return array with property", script: "const a = [1]; a.extra = 2; return a" },
  { id: "return symbol key", script: "return { [Symbol('k')]: 1 }" },
  { id: "return array symbol key", script: "const a = []; a[Symbol('k')] = 1; return a" },
  { id: "return date", script: "return new Date(0)" },
  { id: "return map", script: "return { m: new Map() }" },
  { id: "return class instance", script: "class P {}\nreturn new P()" },
  { id: "return null prototype", script: "const a = Object.create(null); a.x = 1; return a" },
  { id: "return throwing getter", script: "return { get a() { throw 'no' } }" },
  { id: "return lone surrogate key", script: "return 'ok \\u{1F600}'" },
  { id: "toJSON added by the script", script: "Object.prototype.toJSON = () => 'changed'; Array.prototype.toJSON = () => 'changed'; const r = await agent('a', { label: 'l' }); return { r, list: [1, { x: 2 }] }" },
  { id: "replaced promise", script: "globalThis.Promise = null; return await parallel([() => agent('a')])" },
  { id: "console", script: "console.log('x'); console.error('y'); return typeof console.table" },
  { id: "globals", script: "return ['require', 'process', 'std', 'os', 'fetch', 'setTimeout', 'setInterval', 'Deno', 'module', 'performance', 'atob', 'queueMicrotask', 'XMLHttpRequest'].filter((n) => typeof globalThis[n] !== 'undefined')" },
  { id: "sloppy mode", script: "leak = 1; return leak" },
  { id: "top level await", script: "const a = await Promise.resolve(2); return a * 2" },
  { id: "dropped agent", script: "agent('dropped'); return 1" },
  { id: "locale order", script: "return ['b', 'a', 'B', 'a10', 'a2', 'Z', '_x', '1', 'e', '\\u00e9', '\\u00e4', 'ab', 'a-b', 'a b', ''].sort((x, y) => x.localeCompare(y))" },
];

const report = (status: string, extra: Record<string, unknown> = {}) => ({
  status,
  summary: "did it",
  evidence: status === "complete" ? ["seen"] : [],
  nextSteps: status === "continue" ? ["more"] : [],
  blocker: status === "blocked" ? "stuck" : "",
  ...extra,
});
const rounds = (id: string, reports: unknown[], maxRounds = 4, maxHandoffChars = 16384) => ({
  id,
  args: { objective: "Do the thing.\nWell — \u{1F600}", maxRounds, maxHandoffChars },
  reports,
});
const ralphRuns = [
  rounds("complete at once", [report("complete")]),
  rounds("complete later", [report("continue"), report("continue", { summary: "é \u{1F600} \" \\" }), report("complete")]),
  rounds("blocked", [report("continue"), report("blocked")]),
  rounds("budget", [report("continue"), report("continue")], 2),
  rounds("first round fails", [null]),
  rounds("later round fails", [report("continue"), null]),
  rounds("no summary", [report("complete", { summary: "" })]),
  rounds("summary with spaces", [report("complete", { summary: " x" })]),
  rounds("summary with a no-break space", [report("complete", { summary: "x " })]),
  rounds("empty evidence entry", [report("complete", { evidence: [""] })]),
  rounds("evidence not a list", [report("complete", { evidence: "e" })]),
  rounds("blocker with spaces", [report("continue", { blocker: " " })]),
  rounds("continuing without steps", [report("continue", { nextSteps: [] })]),
  rounds("continuing with blocker", [report("continue", { blocker: "b" })]),
  rounds("complete without evidence", [report("complete", { evidence: [] })]),
  rounds("complete with steps", [report("complete", { nextSteps: ["n"] })]),
  rounds("blocked without blocker", [report("blocked", { blocker: "" })]),
  rounds("unknown status", [report("continue", { status: "later" })]),
  rounds("oversized", [report("complete")], 4, 20),
  rounds("an array", [[]]),
];

const schemaCorpus = (): unknown[] => {
  const fixed: unknown[] = [
    {}, [], null, 5, "s", { type: "object" }, { type: "string" }, { type: ["object"] }, { type: "any" }, { type: 1 },
    { type: "object", oneOf: [] }, { oneOf: [] }, { oneOf: [{ type: "object" }] }, { oneOf: [{ type: "string" }, { type: "object" }] },
    { oneOf: [{}, 3], required: [], enum: [1] }, { properties: {} }, { description: "d" }, { description: 3, title: null, type: "object" },
    { type: "object", default: 1, examples: [1], pattern: "x", format: "y" }, { type: "object", properties: 5 },
    { type: "object", properties: [] }, { type: "object", properties: { a: 1, b: { type: "nope" } }, required: ["a", "c"] },
    { type: "object", required: "a" }, { type: "object", required: [1] }, { type: "object", additionalProperties: {} },
    { type: "object", items: {}, enum: [1], const: 1 }, { type: "array", properties: {}, required: [] },
    { type: "object", properties: { a: { type: "array", items: { type: "string", enum: [] } } } },
    { type: "object", properties: { a: { type: "string", enum: ["x", 1] }, b: { type: "integer", enum: [1, 1.5] } } },
    { type: "object", properties: { a: { type: "integer", const: 1.5 }, b: { type: "number", enum: [1], const: 2 } } },
    { type: "object", properties: { a: { type: "null", const: null }, b: { type: "boolean", const: "true" } } },
    { type: "object", properties: { "a.b": { type: "string", enum: 1, const: 2 }, "2": { x: 1 }, z: { y: 1 } } },
  ];
  const random = rng(0x5c4e3a);
  const leaf = () => pick(random, [1, "a", null, true, [], {}, 2.5, ["a"]]);
  const node = (depth: number): unknown => {
    if (depth > 2 || random() < 0.1) return leaf();
    const out: Record<string, unknown> = {};
    for (let i = int(random, 0, 4); i > 0; i--) {
      const key = pick(random, ["type", "type", "type", "oneOf", "properties", "required", "additionalProperties", "items", "enum", "const", "description", "title", "default", "minimum"]);
      out[key] =
        key === "type" ? pick(random, ["object", "object", "array", "string", "number", "integer", "boolean", "null", "x", ["string"]])
        : key === "oneOf" ? (random() < 0.8 ? [node(depth + 1), node(depth + 1)] : leaf())
        : key === "properties" ? (random() < 0.8 ? { p: node(depth + 1), q: node(depth + 1) } : leaf())
        : key === "required" ? pick(random, [["p"], ["p", "z"], [], [1], "p"])
        : key === "items" ? node(depth + 1)
        : key === "enum" ? pick(random, [["a"], [1, 2], [null], [true], [], [1.5], "a"])
        : leaf();
    }
    return out;
  };
  return [...fixed, ...Array.from({ length: 600 }, () => node(0))];
};

const metas: unknown[] = [
  null, [], "m", {}, { name: "a", description: "b" }, { name: "", description: "" }, { name: 1, description: [] },
  { name: "a", description: "b", extra: 1, other: 2 }, { name: "a", description: "b", whenToUse: 1 },
  { name: "a", description: "b", whenToUse: "w", phases: [] }, { name: "a", description: "b", phases: {} },
  { name: "a", description: "b", phases: [1, [], {}, { title: "" }, { title: "t", detail: 1, provider: 2, model: 3, x: 4 }] },
  { name: "a", description: "b", phases: [{ title: "t", detail: "d", provider: "p", model: "m" }] },
];

const bodies = [
  "", "return 1", "const a = {;", "return )", "export const meta = {}", "  export\n const\tmeta = 1", "export const metadata = 1",
  "export const x = 1", "return 1\n})(); (async () => {", "})", "await 1; return await Promise.all([])", "let a; let a",
  "return 'unterminated", "/* open", "for (;;) {}", "throw new Error('not run')", "yield 1", "var await = 1", "with (Math) { return PI }",
  "return 010", "import x from 'y'", "return import('x')", "function f() { 'use strict'; return this }\nreturn f()", "break", "return new.target",
  "\"use strict\"; delete x", "// comment only", "}); (() => {", "a?.b ?? c", "class A { #x; static { } }", "return 1_000n ** 2n",
  "return /(?<n>a)\\k<n>/v", "using x = null", "const x = <div/>", "let x: number = 1",
];

const node = `
const chunks = []; for await (const c of process.stdin) chunks.push(c);
const input = JSON.parse(Buffer.concat(chunks).toString());
const load = async (p) => await import(input.packages + p + "/lib/index.js");
const { default: Engine, validateMeta } = await load("dsh-workflow-worker-thread");
const { assertObjectJsonSchema } = await load("dsh-tools");
const workflowTool = await load("dsh-tool-workflow");
const ralphTool = await load("dsh-tool-ralph");
const attempt = (run) => { try { return { ok: run() ?? null } } catch (e) { return { error: e.message } } };

const provider = (requests, reply) => ({
  getProvider: () => ({ capabilities: { outputSchema: true }, inheritsParentContext: false }),
  start: async (_name, request) => {
    const prompt = request.prompt[0].text;
    const asked = { prompt };
    if (request.outputSchema !== undefined) asked.schema = request.outputSchema;
    if (request.agentOptions !== undefined) Object.assign(asked, request.agentOptions);
    requests.push(asked);
    const answer = reply(prompt, requests.length - 1);
    return { id: "child-" + requests.length, result: Promise.resolve(answer), dispose: async () => {} };
  },
});
const stub = (prompt) => {
  if (prompt === "boom") throw new Error("no room");
  if (prompt.startsWith("fail")) return { stopReason: "error", output: [] };
  if (prompt === "max") return { stopReason: "max-tokens", output: [{ type: "text", text: "half" }] };
  if (prompt === "aborted") return { stopReason: "aborted", output: [] };
  const output = [{ type: "thinking", text: "no" }, { type: "text", text: "re:" }, { type: "text", text: prompt }];
  if (prompt.startsWith("struct:")) return { stopReason: "completed", output, structured: JSON.parse(prompt.slice(7)) };
  return { stopReason: "completed", output };
};

const run = async (script, args, limits, reply) => {
  const requests = [], logs = [], members = [], ends = [];
  const subagents = provider(requests, reply);
  const engine = Object.create(Engine.prototype);
  Object.defineProperty(engine, "ctx", { value: { subagents, logger: { warn: (m) => { throw new Error(m) } } } });
  engine.config = { provider: "spawn", maxConcurrentAgents: limits.concurrent ?? 4, maxTotalAgents: limits.total ?? 1000,
    maxItemsPerCall: limits.items ?? 4096, syncTimeoutMs: 5000, disposeGraceMs: 5000 };
  engine.emitWorkflowEvent = (name, _info, value) => {
    if (name === "workflow/log") logs.push("log " + value);
    if (name === "workflow/phase") logs.push("phase " + value);
    if (name === "workflow/agent-start") members.push({ seq: value.seq, label: value.label, phase: value.phase ?? null });
    if (name === "workflow/agent-end") ends.push([value.seq, value.outcome]);
  };
  const handle = engine.start({ script, meta: { name: "golden", description: "d" }, args, parent: {} });
  const result = await handle.result;
  await handle.dispose();
  members.sort((a, b) => a.seq - b.seq);
  ends.sort((a, b) => a[0] - b[0]);
  return { result, requests, logs, members, ends };
};

// As the harness is configured (cordis.patch.yml).
const ralphConfig = { maxRounds: 64 };

const runs = [];
for (const c of input.scripts) runs.push({ ...c, ...(await run(c.script, c.args, c.limits ?? {}, stub)) });

let ralphScript;
const ralphRuns = [];
for (const c of input.ralphRuns) {
  // The script itself is taken from the tool, by letting it start a run.
  if (ralphScript === undefined) {
    let tool;
    ralphTool.apply({ systemPrompt: { section() {}, getSectionOrder: () => 0 }, tools: { register: (t) => { tool = t } },
      subagents: provider([], stub), workflowEngine: { start: (r) => { ralphScript = r.script; throw new Error("enough") } } }, ralphConfig);
    await tool.execute({ objective: "o" }, { agent: {}, signal: new AbortController().signal }).catch(() => {});
  }
  const reply = (_prompt, index) => c.reports[index] === null ? { stopReason: "error", output: [] }
    : { stopReason: "completed", output: [], structured: c.reports[index] };
  ralphRuns.push({ ...c, ...(await run(ralphScript, c.args, { total: c.args.maxRounds }, reply)) });
}

// The ralph tool over results its script could not make, too.
const good = (status) => ({ status, summary: "s", evidence: status === "complete" ? ["e"] : [], nextSteps: status === "continue" ? ["n"] : [],
  blocker: status === "blocked" ? "b" : "" });
const values = [null, 1, [], {}, { status: "complete" }, { status: "complete", roundsStarted: 0, report: good("complete") },
  { status: "complete", roundsStarted: 1.5, report: good("complete") }, { status: "complete", roundsStarted: 65, report: good("complete") },
  { status: "other", roundsStarted: 1 }, { status: "complete", roundsStarted: 1, report: good("complete") },
  { status: "complete", roundsStarted: 2, report: good("complete") }, { status: "complete", roundsStarted: 1, report: good("complete"), x: 1 },
  { status: "complete", roundsStarted: 1, report: good("continue") }, { status: "complete", roundsStarted: 1, report: null },
  { status: "complete", roundsStarted: 1, report: { ...good("complete"), x: 1 } },
  { status: "complete", roundsStarted: 1, report: { ...good("complete"), evidence: [] } },
  { status: "blocked", roundsStarted: 3, report: good("blocked") }, { status: "blocked", roundsStarted: 1, report: { ...good("blocked"), blocker: "" } },
  { status: "budget-limited", roundsStarted: 64, report: good("continue") }, { status: "budget-limited", roundsStarted: 63, report: good("continue") },
  { status: "budget-limited", roundsStarted: 64, report: { ...good("continue"), nextSteps: [] } },
  { status: "round-failed", roundsStarted: 1, lastReport: null }, { status: "round-failed", roundsStarted: 1, lastReport: good("continue") },
  { status: "round-failed", roundsStarted: 2, lastReport: null }, { status: "round-failed", roundsStarted: 2, lastReport: good("continue") },
  { status: "complete", roundsStarted: 1, report: { ...good("complete"), summary: "y".repeat(16200) } },
  { status: "complete", roundsStarted: 1, report: { ...good("complete"), summary: "y".repeat(16300) } },
  { status: "complete", roundsStarted: 1, report: { ...good("complete"), summary: "\\u{1F600}".repeat(8100) } },
  { status: "round-failed", roundsStarted: 2, lastReport: { ...good("continue"), summary: "z".repeat(16250) } },
];
const ralphResults = [];
for (const value of values) {
  let tool;
  ralphTool.apply({ systemPrompt: { section() {}, getSectionOrder: () => 0 }, tools: { register: (t) => { tool = t } },
    subagents: provider([], stub), workflowEngine: { start: () => ({ id: "r", cancel() {}, dispose: async () => {},
      result: Promise.resolve({ stopReason: "completed", value, agentsStarted: 1 }) }) } }, ralphConfig);
  let outcome;
  try {
    const out = await tool.execute({ objective: "o" }, { agent: {}, signal: new AbortController().signal });
    outcome = { ok: tool.output.render({}, out)[0].text };
  } catch (e) { outcome = { error: e.message } }
  ralphResults.push({ value, ...outcome });
}

const roundCaps = [];
for (const requested of [null, 1, 64, 65, 0, -1, 1.5, 1e21, 9007199254740992, 100.0, 2]) {
  let tool, seen = null;
  ralphTool.apply({ systemPrompt: { section() {}, getSectionOrder: () => 0 }, tools: { register: (t) => { tool = t } },
    subagents: provider([], stub), workflowEngine: { start: (r) => { seen = r.args.maxRounds; throw new Error("started") } } }, ralphConfig);
  const args = requested === null ? { objective: "o" } : { objective: "o", maxRounds: requested };
  const error = await tool.execute(args, { agent: {}, signal: new AbortController().signal }).catch((e) => e.message);
  roundCaps.push({ requested, ...(error === "started" ? { ok: seen } : { error }) });
}

let tool;
const render = {};
const renders = [];
for (const max of [50000, 40, 7]) {
  workflowTool.apply({ systemPrompt: { section() {}, getSectionOrder: () => 0 }, tools: { register: (t) => { tool = t } }, on() {} },
    { toolName: "workflow", maxResultChars: max });
  for (const [agents, result] of [[0, null], [1, "text"], [2, { a: [1, 2], b: {} , c: []}], [3, "\\u{1F600}".repeat(30)], [1, "x".repeat(50001)], [4, 1e21]]) {
    if (max === 50000 && typeof result !== "string") renders.push({ max, agents, result, text: tool.output.render({ meta: { name: "n-1" } }, { agentsStarted: agents, result })[0].text });
    else renders.push({ max, agents, result, text: tool.output.render({ meta: { name: "n-1" } }, { agentsStarted: agents, result })[0].text });
  }
}

const parses = input.bodies.map((body) => {
  try {
    Engine.prototype.start.call({ config: {}, ctx: { subagents: { getProvider: () => undefined } } }, { script: body, meta: { name: "b", description: "d" } });
  } catch (e) {
    if (e.code === "SCRIPT_PARSE") return { body, error: e.message };
  }
  return { body, error: null };
});

process.stdout.write(JSON.stringify({
  runs, ralphRuns, ralphResults, roundCaps, renders, parses,
  metas: input.metas.map((meta) => ({ meta, ...attempt(() => validateMeta(meta).name) })),
  schemas: input.schemas.map((schema) => ({ schema, error: attempt(() => assertObjectJsonSchema(schema)).error ?? null })),
}));
`;

const input = { packages: oracle("node_modules/@deepseek-ai/"), scripts, ralphRuns, bodies, metas, schemas: schemaCorpus() };
const child = spawnSync("node", ["--input-type=module", "-e", node], {
  input: JSON.stringify(input),
  encoding: "utf8",
  maxBuffer: 64 << 20,
});
if (child.status !== 0) throw new Error(child.stderr);
// Frames of the harness's own files name this machine: only the script's are kept.
const scrub = (text: string) =>
  text
    .split("\n")
    .filter((line) => !line.startsWith("    at ") || /workflow:(golden|ralph-loop):/.test(line))
    .join("\n");
const out = JSON.parse(child.stdout);
for (const run of [...out.runs, ...out.ralphRuns]) {
  if (typeof run.result.error === "string") run.result.error = scrub(run.result.error);
}
writeGolden("agent", "workflows.json", out);

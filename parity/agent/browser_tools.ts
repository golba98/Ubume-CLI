/**
 * Records the reference's `browser_*` tools: what a model is offered, and what a call answers for
 * what the browser worker replies. `crates/ubume-agent/tests/browser_tools.rs` replays it.
 */
import { load, writeGolden } from "../lib.ts";

const { registerBrowserTools } = await load("bin/ubume-local-browser-tools.js");
const { ToolOutputError, validateJsonSchemaValue } = await load("node_modules/@deepseek-ai/dsh-tools/lib/index.js");

type Reply = { result?: unknown; fails?: string };
type Case = { name: string; tool: string; arguments: Record<string, unknown>; vision?: boolean; reply?: Reply; aborted?: boolean };

let sent: unknown[] = [];
let reply: Reply = {};
const transport = {
  notify: () => {},
  request: async (method: string, params: unknown) => {
    sent.push({ method, params });
    if (reply.fails !== undefined) throw new Error(reply.fails);
    return reply.result;
  },
};
const register = (vision: boolean) => {
  const tools = new Map<string, any>();
  registerBrowserTools({ tools: { register: (tool: any) => (tools.set(tool.name, tool), () => {}) } }, transport, "s1", vision);
  return tools;
};
const plain = register(false);
const seeing = register(true);

const value = {
  summary: "Page inspected: 1 element.",
  page: { url: "http://localhost:3000/", title: "T \u00e9\u2028\ud83d\ude00 \"q\"", loadState: "load" },
  elements: [{ element: "e1", role: "button", name: "Go", level: 1.5, checked: "mixed" }],
  visibleText: "one\ntwo\t\u0001",
  truncated: false,
};
const image = { attachmentId: "a1", mediaType: "image/png", bytes: 12, width: 2, height: 3 };
const ok = (more: object = {}) => ({ result: { ok: true, value: { ...value, ...more } } });

const cases: Case[] = [];
const add = (name: string, tool: string, args: Record<string, unknown>, extra: Partial<Case> = {}) =>
  cases.push({ name, tool, arguments: args, reply: ok(), ...extra });

const valid: [string, Record<string, unknown>][] = [
  ["browser_open", {}],
  ["browser_open", { url: "http://localhost:3000", mode: "headless", timeoutMs: 30000 }],
  ["browser_navigate", { url: "https://example.invalid/a?b" }],
  ["browser_inspect", {}],
  ["browser_click", { element: "e7" }],
  ["browser_click", { role: "button", name: "Save", index: 2 }],
  ["browser_type", { selector: "#a", text: "" }],
  ["browser_type", { element: "e8", text: "x".repeat(16384), append: true, sensitive: true }],
  ["browser_press", { key: "Control+Shift+A" }],
  ["browser_select", { element: "e9", values: ["a", ""], by: "label" }],
  ["browser_scroll", { direction: "down", pixels: 10000 }],
  ["browser_back", {}],
  ["browser_forward", {}],
  ["browser_reload", { timeoutMs: 1 }],
  ["browser_screenshot", { text: "Hero" }],
  ["browser_wait", { delayMs: 5000 }],
  ["browser_close", {}],
];
valid.forEach(([tool, args], index) => add(`a good call ${index} of ${tool}`, tool, args));

const bad: [string, Record<string, unknown>][] = [
  ["browser_open", { mode: "windowed" }],
  ["browser_open", { url: 5 }],
  ["browser_navigate", {}],
  ["browser_navigate", { url: "  " }],
  ["browser_navigate", { url: "u".repeat(2049) }],
  ["browser_click", {}],
  ["browser_click", { role: "button" }],
  ["browser_click", { element: "e1", text: "a" }],
  ["browser_click", { element: "e0" }],
  ["browser_click", { element: "e1", index: 1 }],
  ["browser_click", { selector: "a", index: 101 }],
  ["browser_click", { selector: "a", index: 1.5 }],
  ["browser_click", { element: "e1", extra: true }],
  ["browser_type", { element: "e1" }],
  ["browser_type", { element: "e1", text: "x".repeat(16385) }],
  ["browser_type", { text: "a", role: "textbox", name: "n", selector: "a" }],
  ["browser_type", { element: "e1", text: 4, append: "yes" }],
  ["browser_press", {}],
  ["browser_press", { key: "Hyper+A" }],
  ["browser_select", { element: "e1", values: [] }],
  ["browser_select", { element: "e1", values: "a" }],
  ["browser_select", { element: "e1", values: [1, "a", null] }],
  ["browser_select", { element: "e1", values: ["v".repeat(2049)] }],
  ["browser_scroll", {}],
  ["browser_scroll", { direction: "sideways" }],
  ["browser_scroll", { direction: "up", pixels: 0 }],
  ["browser_wait", {}],
  ["browser_wait", { text: "a", delayMs: 1 }],
  ["browser_wait", { delayMs: 5001 }],
  ["browser_wait", { loadState: "idle" }],
  ["browser_back", { timeoutMs: 30001 }],
  ["browser_close", { timeoutMs: 1 }],
];
bad.forEach(([tool, args], index) => add(`a refused call ${index} of ${tool}`, tool, args));

for (const vision of [false, true]) {
  const sees = vision ? "a model that sees" : "a model that reads only";
  add(`a screenshot for ${sees}`, "browser_screenshot", {}, { vision, reply: ok({ image }) });
  add(`no picture for ${sees}`, "browser_screenshot", {}, { vision });
  add(`an empty picture for ${sees}`, "browser_screenshot", {}, { vision, reply: ok({ image: null }) });
}
for (const [name, picture] of [["false", false], ["zero", 0], ["empty text", ""], ["an empty object", {}], ["an empty list", []], ["one", 1]] as const) {
  add(`a picture that is ${name}`, "browser_screenshot", {}, { vision: true, reply: ok({ image: picture }) });
}
const replies: [string, Reply][] = [
  ["a failure", { result: { ok: false, error: { code: "BROWSER_STALE_REFERENCE", message: "Stale." } } }],
  ["a failure without words", { result: { ok: false, error: {} } }],
  ["a failure without a reason", { result: { ok: false } }],
  ["a cancelled action", { result: { ok: false, error: { code: "ABORTED", message: "Browser action cancelled." } } }],
  ["no answer", { result: null }],
  ["an answer without a summary", { result: { ok: true, value: { page: null } } }],
  ["a value that is no object", { result: { ok: true, value: "text" } }],
  ["a value that is a list", { result: { ok: true, value: [1] } }],
  ["a value that is nothing", { result: { ok: true, value: null } }],
  ["no value", { result: { ok: true } }],
  ["a lost worker", { fails: "Browser worker disconnected." }],
];
for (const [name, given] of replies) add(name, "browser_inspect", {}, { reply: given });
add("a call cancelled before it starts", "browser_inspect", {}, { aborted: true });

const recorded = [];
for (const each of cases) {
  const tool = (each.vision ? seeing : plain).get(each.tool);
  sent = [];
  reply = each.reply ?? {};
  const signal = each.aborted ? AbortSignal.abort() : new AbortController().signal;
  let expect: Record<string, unknown>;
  try {
    const result = await tool.execute(each.arguments, { agent: { id: "s1" }, callId: "c1", signal });
    // The harness refuses a value that does not fit the output schema before it renders it.
    const violations = result === undefined ? ["value is not lossless JSON"] : validateJsonSchemaValue(tool.output.schema, result, "value");
    if (violations.length > 0) {
      const error = new ToolOutputError(each.tool, violations);
      expect = { error: error.message, info: [error.name, error.code] };
    } else {
      const meta = JSON.parse(JSON.stringify(tool.output.presentationMeta(each.arguments, result)));
      expect = { content: tool.output.render(each.arguments, result), meta };
    }
  } catch (error: any) {
    expect = { error: error.message, info: error.code === undefined ? null : [error.name, error.code] };
  }
  recorded.push({ ...each, sent, expect });
}

const schemas = [...plain.values()]
  .map(({ name, description, parameters }) => ({ name, description, parameters }))
  .sort((a, b) => (a.name < b.name ? -1 : 1));
writeGolden("agent", "browser_tools.json", { schemas, cases: recorded });

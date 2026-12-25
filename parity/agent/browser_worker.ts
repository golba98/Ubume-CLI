/**
 * Records conversations with the reference's browser worker, run under Node with a stand-in for
 * its browser backend. `crates/ubume-agent/tests/browser_worker.rs` holds the same stand-in and
 * replays them.
 */
import { spawn } from "node:child_process";
import { copyFileSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { oracle, writeGolden } from "../lib.ts";

/** What the stand-in does is asked for in a call's arguments. */
const backend = `
const note = (text) => process.stderr.write(text + "\\n");
const aborted = (signal) => new Promise((done) => {
  if (signal.aborted) return done();
  signal.addEventListener("abort", done, { once: true });
});
export class BrowserManager {
  constructor(capability, onProcess) {
    this.onProcess = onProcess;
    note("capability " + JSON.stringify(capability));
  }
  async execute(request, policy) {
    // As the reference's backend, which refuses these before it acts.
    if (request.tool === "browser_nothing") return { ok: false, error: { code: "BROWSER_FAILED", message: "Browser action failed. Inspect the page and check the target; no action was retried automatically." } };
    const args = request.arguments;
    if (args === null || typeof args !== "object" || Array.isArray(args)) return { ok: false, error: { code: "BROWSER_INVALID_ARGUMENTS", message: "Invalid browser arguments." } };
    if (args.spawn) this.onProcess(4321);
    if (args.die) this.onProcess(4321, true);
    if (args.throw) throw new Error("raw " + args.throw);
    if (args.hang) {
      await aborted(policy.signal);
      note("aborted " + request.callId);
      return { ok: false, error: { code: "ABORTED", message: "Browser action cancelled." } };
    }
    return { ok: true, value: { tool: request.tool, sessionId: request.sessionId, callId: request.callId, networkAccess: policy.networkAccess, dshHome: policy.dshHome } };
  }
  async approvalState(sessionId, args, typing, signal) {
    args.element;
    if (args.hang) {
      await aborted(signal);
      note("aborted approval");
      throw new Error("raw");
    }
    if (args.throw) throw new Error("raw " + args.throw);
    return { description: sessionId + " " + typing, identity: args.element ?? null };
  }
  async closeSession(sessionId) {
    if (sessionId === "throw") throw new Error("raw close");
    note("close " + sessionId);
  }
  async shutdown() { note("shutdown"); }
}
`;

const folder = mkdtempSync(join(tmpdir(), "ubume-worker-"));
copyFileSync(oracle("bin/ubume-browser-worker.js"), join(folder, "worker.mjs"));
writeFileSync(join(folder, "ubume-browser-backend.js"), backend);
writeFileSync(join(folder, "package.json"), '{"type":"module"}');
symlinkSync(oracle("node_modules"), join(folder, "node_modules"));

/** A line to write, and how many lines of output to wait for before the next one. */
type Step = { send: string[]; await: number } | { end: "input" | "SIGTERM" | "SIGINT"; await: number };

let id = 0;
const request = (method: string, params?: unknown, requestId: string | number = `req_${++id}`) =>
  JSON.stringify({ jsonrpc: "2.0", id: requestId, method, ...(params === undefined ? {} : { params }) });
const notify = (method: string, params: unknown) => JSON.stringify({ jsonrpc: "2.0", method, params });
const one = (...send: string[]): Step => ({ send, await: 1 });
const execute = (callId: unknown, args: object = {}, more: object = {}) =>
  request("browser/execute", { sessionId: "s", callId, tool: "browser_inspect", arguments: args, networkAccess: false, dshHome: "/dsh", ...more });
const approval = (callId: unknown, args: object = {}, more: object = {}) =>
  request("browser/approval-state", { sessionId: "s", callId, arguments: args, typing: false, ...more });
const cancel = (callId: unknown) => notify("browser.cancel", { sessionId: "s", callId });
const initialize = () => request("initialize", { capability: { kind: "browser", mode: "auto", reason: "found" } });

const conversations: [string, Step[]][] = [
  ["before it is initialized", [
    one(execute("a")),
    one(request("browser/close-session", { sessionId: "s" })),
    one(request("shutdown", {})),
    one(request("anything")),
    { end: "input", await: 0 },
  ]],
  ["calls and their failures", [
    one(initialize()),
    one(initialize()),
    one(execute("a")),
    one(execute("b", {}, { networkAccess: true })),
    one(execute("c", {}, { networkAccess: "true", dshHome: undefined })),
    { send: [execute("d", { spawn: true })], await: 2 },
    { send: [execute("e", { die: true })], await: 2 },
    one(execute("f", { throw: "one" })),
    one(request("browser/other", { callId: "g" })),
    one(request("browser/other", {})),
    one(approval("h", { element: "e7" })),
    one(approval("i", {}, { typing: true, sessionId: 5 })),
    one(approval("j", {}, { typing: "true" })),
    one(approval("k", { throw: "two" })),
    one(request("browser/close-session", { sessionId: "s" })),
    one(request("browser/close-session", {})),
    one(request("browser/close-session", [1])),
    { end: "input", await: 0 },
  ]],
  ["arguments that are no object", [
    one(initialize()),
    ...[undefined, null, [], [1], "x", "", 0, 5, true].flatMap((args, index) => [
      one(execute(`n${index}`, {}, { arguments: args })),
      one(execute(`t${index}`, {}, { arguments: args, tool: "browser_nothing" })),
      one(approval(`p${index}`, {}, { arguments: args })),
    ]),
    one(execute("u", {}, { tool: "browser_nothing" })),
    { end: "input", await: 0 },
  ]],
  ["a session that fails to close", [
    one(initialize()),
    one(request("browser/close-session", { sessionId: "throw" })),
    one(request("browser/close-session", { sessionId: "s" })),
    { end: "input", await: 0 },
  ]],
  ["cancelling", [
    one(initialize()),
    { send: [execute("a", { hang: true }), execute("a"), cancel("a")], await: 2 },
    { send: [execute(12, { hang: true }), cancel("12")], await: 1 },
    { send: [approval("b", { hang: true }), approval("b"), cancel("b")], await: 2 },
    { send: [cancel("nobody"), execute("c")], await: 1 },
    one(execute("a")),
    { end: "input", await: 0 },
  ]],
  ["deadlines", [
    one(initialize()),
    one(execute("a", { hang: true, timeoutMs: 100 })),
    one(execute("b", { hang: true, timeoutMs: "150" })),
    one(execute("c", { hang: true, timeoutMs: 0 })),
    one(execute("d", { hang: true, timeoutMs: -5 })),
    one(execute("e", { hang: true, timeoutMs: {} })),
    one(execute("f", { hang: true, timeoutMs: true })),
    { end: "input", await: 0 },
  ]],
  ["lines that are not requests", [
    { send: ["not json", "[]", "null", "5", '"x"', "", "   ", "{}", '{"id":1}', '{"id":{},"method":"initialize"}', '{"method":"initialize"}', '{"id":"r","result":{}}', `  ${initialize()}  `], await: 1 },
    one(request("browser/close-session", { sessionId: "n" }, 42)),
    one(request("browser/close-session", { sessionId: "m" }, 1.5)),
    { send: [notify("shutdown", {}), execute("after")], await: 1 },
    { end: "input", await: 0 },
  ]],
  ["shutting down", [
    one(initialize()),
    { send: [execute("a", { hang: true })], await: 0 },
    { send: [request("shutdown", {})], await: 2 },
    { end: "input", await: 0 },
  ]],
  ...(["input", "SIGTERM", "SIGINT"] as const).map((end): [string, Step[]] => [
    `ended by ${end}`,
    [one(initialize()), { send: [execute("a", { hang: true })], await: 0 }, { end, await: 0 }],
  ]),
];

async function run(steps: Step[]) {
  const child = spawn("node", [join(folder, "worker.mjs")], { stdio: ["pipe", "pipe", "pipe"] });
  const output: string[] = [];
  let buffered = "";
  let notes = "";
  child.stdout.on("data", (data) => {
    buffered += data;
    const lines = buffered.split("\n");
    buffered = lines.pop() ?? "";
    output.push(...lines);
  });
  child.stderr.on("data", (data) => (notes += data));
  const exit = new Promise<number | null>((done) => child.on("close", (code) => done(code)));
  const pause = (ms: number) => new Promise((done) => setTimeout(done, ms));
  await pause(300);
  const recorded = [];
  for (const step of steps) {
    const from = output.length;
    if ("send" in step) for (const line of step.send) child.stdin.write(`${line}\n`);
    else if (step.end === "input") child.stdin.end();
    else child.kill(step.end);
    const started = Date.now();
    while (output.length < from + step.await && Date.now() - started < 3000) await pause(5);
    await pause(60);
    // Which of two answers comes first is not promised.
    recorded.push({ ...step, got: output.slice(from).sort() });
  }
  const code = await Promise.race([exit, pause(3000).then(() => "still running")]);
  child.kill("SIGKILL");
  return { steps: recorded, code, backend: notes.split("\n").filter(Boolean).sort() };
}

const recorded = [];
for (const [name, steps] of conversations) recorded.push({ name, ...(await run(steps)) });
rmSync(folder, { recursive: true, force: true });
writeGolden("agent", "browser_worker.json", recorded);

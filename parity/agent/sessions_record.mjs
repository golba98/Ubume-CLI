/**
 * Records what the reference's persistence does with session logs: the ones it writes itself,
 * older and refused shapes, damage, and interrupted turns.
 *
 * Run with Node 22.15 or later: `node parity/agent/sessions_record.mjs`.
 */
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, relative, resolve } from "node:path";
import { constants, zstdCompressSync, zstdDecompressSync } from "node:zlib";
import { reference, restore, sha256 } from "./sessions_lib.mjs";

const REPO = resolve(import.meta.dirname, "../..");
function findReference() {
  for (let folder = dirname(REPO); ; folder = dirname(folder)) {
    const candidate = join(folder, ".cache", "ubume-ts-ref");
    if (existsSync(candidate)) return realpathSync(candidate);
    if (folder === dirname(folder)) throw new Error("set UBUME_TS_ORACLE");
  }
}
const ref = await reference(process.env.UBUME_TS_ORACLE ?? findReference());
const scratch = realpathSync(mkdtempSync(join(tmpdir(), "ubume-sessions-")));
let folders = 0;
const newRoot = () => join(scratch, `${folders++}`, "sessions");

const frame = (text) => zstdCompressSync(Buffer.from(text), { params: { [constants.ZSTD_c_checksumFlag]: 1 } });
const lines = (records) => records.map((record) => (typeof record === "string" ? record : JSON.stringify(record)) + "\n").join("");
const ID = "s1";
const CWD = "/work/project";
const AT = "--work-project--/s1/session.jsonl.zstd";
const header = (extra = {}) => ({ type: "session", version: 0, id: ID, createdAt: 1000, cwd: CWD, delegationDepth: 0, ...extra });
/** A log of a header frame and one frame for each batch. */
const log = (batches, head = header()) => Buffer.concat([frame(lines([head])), ...batches.map((batch) => frame(lines(batch)))]);

const ev = (type, seq, data, extra = {}) => ({ type, seq, time: 2000 + seq, data, ...extra });
const append = { surfaceOp: "append" };
const user = (seq, text, extra = append) =>
  ev("user/message", seq, { content: [{ type: "text", text }], source: { kind: "user" }, role: "user", id: `u${seq}` }, extra);
const assistant = (seq, content, extra = append, turn = 1, step = 1) =>
  ev("assistant/message", seq, { turn, step, message: { role: "assistant", content, source: { kind: "model", provider: "p", model: "m" }, id: `a${seq}` } }, extra);
const result = (seq, callId, text, extra = append, turn = 1, step = 1) =>
  ev("tool/result", seq, { turn, step, message: { source: { kind: "tool", callId }, content: [{ type: "tool-result", toolCallId: callId, content: [{ type: "text", text }], isError: false }], role: "user", id: `r-${callId}` } }, extra);
const call = (id, name = "read") => ({ type: "tool-call", id, name, arguments: '{"file_path":"a.txt"}' });
const chunk = (seq, value, turn = 1, step = 1) => ev("assistant/chunk", seq, { turn, step, chunk: value });
const text = (value) => [{ type: "text", text: value }];
const odd = "漢字 👩‍👩‍👧 e\u0301 \r\n \u001b[31m\u0007\u2028 \"\\";

/** A whole turn with every packing and surface feature, in the batches it was written in. */
function conversation() {
  let seq = 0;
  const next = (make) => make(seq++);
  const first = [
    next((s) => ev("permission/preset", s, { preset: "workspace-write" })),
    next((s) => ev("turn/start", s, { turn: 1 })),
    next((s) => user(s, `Work ${odd}`)),
    next((s) => ev("step/start", s, { turn: 1, step: 1 })),
    next((s) => ev("request/header", s, { header: { config: { provider: "p", model: "m", maxTokens: 8, reasoningEffort: "high" }, system: "sys", adapterDefaults: { maxTokens: true } }, reason: "initial" })),
    next((s) => ev("request/context", s, { provider: "p", model: "m", contextWindow: 131072 })),
  ];
  const start = seq;
  const stream = [
    next((s) => chunk(s, { type: "block-start", index: 0, blockType: "reasoning" })),
    ...["a", "b", "c", "d"].map((t) => next((s) => chunk(s, { type: "reasoning-delta", index: 0, text: t }))),
    ...[odd, "", "z"].map((t) => next((s) => chunk(s, { type: "text-delta", index: 1, text: t }))),
    ...["{", '"x"', ":1}"].map((t) => next((s) => chunk(s, { type: "tool-call-delta", index: 2, id: "c1", name: "read", argumentsDelta: t }))),
    ...["1", "2", "3", "4"].map((t) => next((s) => chunk(s, { type: "tool-call-delta", index: 3, id: "c2", argumentsDelta: t }))),
    ...["two", "only"].map((t) => next((s) => chunk(s, { type: "text-delta", index: 4, text: t }))),
    next((s) => chunk(s, { type: "finish", reason: { kind: "tool-calls" } })),
  ];
  const sources = Array.from({ length: seq - start }, (_, i) => start + i);
  const answer = next((s) => assistant(s, [call("c1"), call("c2")], { sourceEventSeqs: [...sources, 0, 2].sort((a, b) => a - b), surfaceOp: "append" }));
  const one = next((s) => ev("tool/call", s, { turn: 1, step: 1, callId: "c1", name: "read", arguments: "{}" }));
  const oneResult = next((s) => result(s, "c1", "x".repeat(300), { sourceEventSeqs: [one.seq], surfaceOp: "append" }));
  const two = next((s) => result(s, "c2", "y"));
  const hollow = next((s) => assistant(s, [], { sourceEventSeqs: [], surfaceOp: "append" }));
  const ends = [next((s) => ev("step/end", s, { turn: 1, step: 1 })), next((s) => ev("turn/end", s, { turn: 1, reason: { kind: "completed" } }))];
  const prune = [
    next((s) => ev("compaction/prune", s, { shadowedRange: { start: oneResult.seq, end: oneResult.seq } })),
    next((s) => result(s, "c1", "[pruned]", { sourceEventSeqs: [oneResult.seq], surfaceOp: { op: "replace", start: oneResult.seq, end: oneResult.seq } })),
  ];
  const pruned = prune[1].seq;
  const summary = [
    next((s) => user(s, "summary", { sourceEventSeqs: [answer.seq, pruned, two.seq, hollow.seq], surfaceOp: { op: "replace", start: answer.seq, end: hollow.seq } })),
    next((s) => ev("x/other", s, { keep: [1.5, -7, 1e21, null, true], 10: 1, 2: 2 }, { ignorable: true })),
    next((s) => ev("todo/write", s, { todos: [] })),
    next((s) => ev("session/end-seed", s, {})),
  ];
  return [first, [...stream, answer], [one, oneResult, two, hollow, ...ends], prune, summary];
}

/** An open turn after a finished one. */
function interrupted(kind) {
  const head = [
    ev("turn/start", 0, { turn: 1 }),
    ev("step/start", 1, { turn: 1, step: 1 }),
    assistant(2, [call("old")]),
    ev("step/end", 3, { turn: 1, step: 1 }),
    ev("turn/end", 4, { turn: 1, reason: { kind: "completed" } }),
    ev("turn/start", 5, { turn: 2 }),
  ];
  const step = ev("step/start", 6, { turn: 2, step: 1 });
  const answer = assistant(7, [call("c1"), call("c2"), { type: "text", text: "t" }, call("c3")], append, 2);
  const started = (seq, id) => ev("tool/call", seq, { turn: 2, step: 1, callId: id, name: "read", arguments: "{}" });
  const tails = {
    "no step": [],
    "open step": [step],
    "calls not started": [step, answer],
    "calls started": [step, answer, started(8, "c1"), started(9, "c2"), started(10, "c3")],
    "partly answered": [step, answer, started(8, "c1"), result(9, "c1", "ok", append, 2), started(10, "c2")],
    "step ended with calls open": [step, answer, ev("step/end", 8, { turn: 2, step: 1 })],
  };
  return [[...head, ...tails[kind]]];
}

const cases = [];

/** The decoded text of every frame, and whatever does not make a frame. */
function frames(buffer) {
  const out = [];
  for (let start = 0; start < buffer.length; ) {
    let end = start + 4;
    const descriptor = buffer[end++];
    const single = (descriptor & 32) !== 0;
    end += (single ? 0 : 1) + [0, 1, 2, 4][descriptor & 3] + [single ? 1 : 0, 2, 4, 8][descriptor >> 6];
    for (;;) {
      const block = buffer.readUIntLE(end, 3);
      end += 3 + (((block >> 1) & 3) === 1 ? 1 : block >>> 3);
      if (block & 1) break;
    }
    if (descriptor & 4) end += 4;
    out.push(zstdDecompressSync(buffer.subarray(start, end)).toString("utf8"));
    start = end;
  }
  return out;
}

const walk = (root) => readdirSync(root, { recursive: true }).map(String).filter((name) => statSync(join(root, name)).isFile()).sort();

/** Puts `files` in a fresh root, opens `id` with the reference and records what happened. */
async function record(name, files, { id = ID, large = false } = {}) {
  const root = newRoot();
  mkdirSync(root, { recursive: true });
  for (const [path, data] of Object.entries(files)) {
    mkdirSync(dirname(join(root, path)), { recursive: true });
    writeFileSync(join(root, path), data);
  }
  const outcome = await restore(ref, root, id);
  const after = {};
  for (const path of walk(root)) {
    const now = readFileSync(join(root, path));
    if (files[path] === undefined || !now.equals(files[path])) {
      const decoded = frames(now);
      after[path] = large ? { sha256: sha256(JSON.stringify(decoded)) } : decoded;
    }
  }
  cases.push({
    name,
    id,
    files: Object.fromEntries(Object.entries(files).map(([path, data]) => [path, data.toString("base64")])),
    outcome: large && !outcome.error ? { sha256: sha256(JSON.stringify(outcome)) } : outcome,
    after,
  });
  return outcome;
}

/** The bytes the reference's own persistence writes for a session. */
async function written(meta, batches, inherited) {
  const root = newRoot();
  const persistence = await ref.open(root);
  await persistence.create(meta, inherited);
  let last;
  for (const batch of batches) {
    await persistence.append(meta.id, batch);
    last = persistence.locate(meta).path;
  }
  return { [relative(root, last)]: readFileSync(last) };
}
const meta = (extra = {}) => JSON.parse(JSON.stringify({ version: 0, id: ID, createdAt: 1000, cwd: CWD, isSeeded: false, delegationDepth: 0, ...extra }, (_, value) => value ?? undefined));
const one = (data) => ({ [AT]: data });

// What the reference writes.
const whole = await written(meta(), conversation());
await record("a conversation in several frames, with packed runs and replacements", whole);
await record("the same conversation in one batch", await written(meta(), [conversation().flat()]));
await record("a subagent's session", await written(meta({ parentSession: "parent", origin: "subagent", delegationDepth: 2, agentPreset: "explore" }), [[ev("turn/start", 0, { turn: 1 }), ev("turn/end", 1, { turn: 1, reason: { kind: "completed" } })]]));
const inherited = [ev("turn/start", 0, { turn: 1 }), ev("turn/end", 1, { turn: 1, reason: { kind: "completed" } })];
await record("a forked session", await written(meta({ parentSession: "parent", isSeeded: true }), [[...inherited, ev("session/end-seed", 2, {})]], 2));
await record("a session without a folder", await written(meta({ cwd: null }), [inherited]));
await record("only a header", one(log([])));
await record("no such session", one(log([])), { id: "other" });

// Older shapes the reference upgrades.
const open = ev("turn/start", 0, { turn: 1, trigger: { kind: "user" } });
const reasons = [
  { kind: "completed" }, { kind: "aborted" }, { kind: "aborted", reason: { kind: "user" } }, { kind: "disposed" },
  { kind: "error", step: 1, message: "m" }, { kind: "error", step: 0, message: "m", code: "C" },
  { kind: "error", step: 1, failure: { message: "m", code: "C", status: 500, requestId: "r" } },
  { kind: "error", error: { message: "m" } }, { kind: "novel", extra: 1 },
];
for (const [index, reason] of reasons.entries()) {
  await record(`an old turn ending ${index}`, one(log([[open, ev("turn/end", 1, { turn: 1, reason })]])));
}
const legacyContent = { content: text("steer"), source: { kind: "user" } };
await record("old steering and messages without identities", one(log([[
  open,
  ev("steering/message", 1, { turn: 1, ...legacyContent }, append),
  ev("steering/message", 2, { turn: 1, message: { ...legacyContent, id: "kept", role: "user" } }, append),
  ev("user/message", 3, legacyContent, append),
  ev("step/start", 4, { turn: 1, step: 1 }),
  ev("assistant/message", 5, { turn: 1, step: 1, content: [call("c1")], provenance: { provider: "p", model: "m" } }, append),
  ev("tool/result", 6, { turn: 1, step: 1, callId: "c1", content: text("r"), isError: false }, append),
  ev("tool/result", 7, { turn: 1, step: 1, callId: "c1", content: text("s"), isError: false }, { sourceEventSeqs: [6], surfaceOp: { op: "replace", start: 6, end: 6 } }),
]])));

// Refused shapes.
const refuse = (name, records, head) => record(`refused: ${name}`, one(log([records], head)));
const good = ev("turn/start", 0, { turn: 1 });
const done = ev("turn/end", 1, { turn: 1, reason: { kind: "completed" } });
for (const version of [1, -1, 1.5]) await refuse(`header version ${version}`, [good, done], header({ version }));
await refuse("a header without a depth", [], header({ delegationDepth: undefined }));
await refuse("a header with a bad origin", [], header({ origin: "other" }));
await refuse("a header with a retired field", [], header({ sandboxMode: "read-only" }));
await refuse("a header with a bad preset", [], header({ agentPreset: 4 }));
await refuse("a header with a bad parent", [good, done], header({ parentSession: 4 }));
await refuse("a header of another kind", [], header({ type: "note" }));
await refuse("a header that is not JSON", [], "{not json");
await refuse("a header for another id", [good, done], header({ id: "s2" }));
await refuse("a header for another folder", [good, done], header({ cwd: "/elsewhere" }));
await refuse("a header without its folder", [good, done], header({ cwd: undefined }));
await refuse("more inherited entries than entries", [good, done], header({ seedLength: 3 }));
await record("refused: a relative folder", { "--work--/s1/session.jsonl.zstd": log([[good, done]], header({ cwd: "work" })) });
await refuse("a header delta", [good, ev("request/header-delta", 1, {})]);
await refuse("a mode entry", [good, ev("mode/set", 1, {})]);
await refuse("a fallback request header", [good, ev("request/header", 1, { reason: "fallback" })]);
await refuse("an unknown entry", [good, ev("x/new", 1, {}), { ...done, seq: 2 }]);
await refuse("an envelope with another key", [{ ...good, extra: 1 }]);
await refuse("ignorable false", [{ ...good, ignorable: false }]);
await refuse("a time with a fraction", [{ ...good, time: 1.5 }]);
await refuse("no data", [{ type: "turn/start", seq: 0, time: 1 }]);
await refuse("a request header without a model", [ev("request/header", 0, { header: { config: { provider: "p" } } })]);
await refuse("an empty effort", [ev("request/header", 0, { header: { config: { provider: "p", model: "m", reasoningEffort: "" } } })]);
await refuse("a marker without its value", [ev("request/header", 0, { header: { config: { provider: "p", model: "m" }, adapterDefaults: { maxTokens: true } } })]);
const broken = (seq, change) => {
  const event = structuredClone(result(seq, "c1", "r"));
  change(event.data.message);
  return event;
};
await refuse("a message without an id", [broken(0, (m) => delete m.id)]);
await refuse("a tool message with the wrong role", [broken(0, (m) => (m.role = "assistant"))]);
await refuse("a message without a source", [broken(0, (m) => delete m.source)]);
await refuse("content that is not a list", [broken(0, (m) => (m.content = "x"))]);
await refuse("a tool result from a user source", [broken(0, (m) => (m.source = { kind: "user" }))]);
await refuse("two result blocks", [broken(0, (m) => m.content.push(m.content[0]))]);
await refuse("a result for another call", [broken(0, (m) => (m.content[0].toolCallId = "c2"))]);
const bare = assistant(0, []);
delete bare.data.message.source.model;
await refuse("an answer without a model", [bare]);
await refuse("a boundary on the surface", [{ ...good, surfaceOp: "append" }]);
await refuse("a boundary with sources", [{ ...good, sourceEventSeqs: [] }]);
await refuse("a message off the surface", [user(0, "a", {})]);
for (const [name, surfaceOp] of [["a word", "prepend"], ["a short object", { op: "replace", start: 0 }], ["null", null]]) {
  await refuse(`a surface operation that is ${name}`, [user(0, "a", { surfaceOp })]);
}
const two = [user(0, "a"), user(1, "b")];
const replace = (start, end, sourceEventSeqs, make = user) => make(2, "c", { sourceEventSeqs, surfaceOp: { op: "replace", start, end } });
await refuse("a replacement of nothing", [...two, replace(5, 5, [0])]);
await refuse("a replacement to nothing", [...two, replace(0, 5, [0])]);
await refuse("a replacement backwards", [...two, replace(1, 0, [0, 1])]);
await refuse("a replacement that misses a source", [...two, replace(0, 1, [0])]);
await refuse("sources twice", [...two, replace(0, 0, [0, 0])]);
await refuse("a later source", [...two, replace(0, 0, [0, 2])]);
await refuse("empty sources", [...two, user(2, "c", { sourceEventSeqs: [], surfaceOp: "append" })]);
const results = [result(0, "c1", "a"), result(1, "c2", "b")];
await refuse("two results rewritten", [...results, result(2, "c1", "c", { sourceEventSeqs: [0, 1], surfaceOp: { op: "replace", start: 0, end: 1 } })]);
await refuse("a message rewritten as a result", [user(0, "a"), result(1, "c1", "c", { sourceEventSeqs: [0], surfaceOp: { op: "replace", start: 0, end: 0 } })]);
await refuse("a rewrite that changes more", [results[0], result(1, "c2", "c", { sourceEventSeqs: [0], surfaceOp: { op: "replace", start: 0, end: 0 } })]);
for (const [index, sourceEventSeqs] of [[[1, 0]], [[0]], [[0, 0], 0], [[0, 5]], [-1], "x", null].entries()) {
  await refuse(`stored sources ${index}`, [user(0, "a"), user(1, "b", { sourceEventSeqs, surfaceOp: "append" })]);
}
for (const [index, data] of [{ turn: 0, trigger: { kind: "u" } }, { turn: 1, trigger: {} }, { turn: 1, trigger: { kind: "u" }, x: 1 }].entries()) {
  await refuse(`a malformed old turn start ${index}`, [ev("turn/start", 0, data)]);
}
for (const [index, reason] of [{ kind: "completed", x: 1 }, { kind: "disposed", x: 1 }, { kind: "error", message: "m" }, { kind: "error", step: 1, message: 4 }, {}].entries()) {
  await refuse(`a malformed old turn ending ${index}`, [good, ev("turn/end", 1, { turn: 1, reason })]);
}
await refuse("malformed steering", [ev("steering/message", 0, { turn: 1 }, append)]);
const row = { type: "text-chunks", seq0: 0, time0: 1, data: { turn: 1, step: 1, index: 0, dt: [1], texts: ["a", "b"] } };
await record("a packed row written by hand", one(log([[row]])));
for (const [name, changed] of [["with a short gap list", { data: { ...row.data, dt: [] } }], ["with another key", { extra: 1 }], ["without texts", { data: { ...row.data, texts: [] } }]]) {
  await refuse(`a packed row ${name}`, [{ ...row, ...changed }]);
}

// Damage.
const base = log([[good, user(1, "first")], [ev("step/start", 2, { turn: 1, step: 1 }), assistant(3, text("an answer")), ev("step/end", 4, { turn: 1, step: 1 })]]);
const lastStart = log([[good, user(1, "first")]]).length;
for (let length = lastStart + 1; length < base.length; length++) {
  await record(`the last frame cut at byte ${length - lastStart}`, one(base.subarray(0, length)));
}
for (const length of [0, 1, 4, 6, 20, log([]).length - 1]) {
  await record(`only ${length} bytes`, one(base.subarray(0, length)));
}
// A frame of several blocks, so that a cut leaves whole lines to recover.
let state = 1;
const noise = (length) => Array.from({ length }, () => ((state = (Math.imul(state, 48271) >>> 0) % 2147483647), (state % 36).toString(36))).join("");
const long = log([[good], [user(1, noise(100_000)), user(2, noise(100_000)), user(3, noise(100_000))]]);
for (const part of [0.3, 0.5, 0.9, 0.999]) {
  await record(`a long frame cut at ${part}`, one(long.subarray(0, Math.floor(long.length * part))), { large: true });
}
const flipped = Buffer.from(base);
flipped[flipped.length - 1] ^= 1;
await record("a wrong checksum", one(flipped));
await record("garbage between frames", one(Buffer.concat([log([]), Buffer.from("garbage!"), frame(lines([good]))])));
await record("garbage at the end", one(Buffer.concat([base, Buffer.from("garbage!")])));
await record("three bytes of garbage at the end", one(Buffer.concat([base, Buffer.from("zzz")])));
await record("a partial line in a whole frame", one(Buffer.concat([log([]), frame(JSON.stringify(good))])));
await record("a bad line in a whole frame", one(log([[good, "{oops"]])));
await record("a gap in the numbers", one(log([[good, user(2, "x")]])));
await record("a number repeated", one(log([[good, user(0, "x")]])));
await record("a gap before a turn ends", one(log([[good, user(2, "x"), { ...done, seq: 3 }]])));
await record("a header frame with two lines", one(frame(lines([header(), good]))));
await record("a header frame without a newline", one(frame(JSON.stringify(header()))));
const tornAfter = (records) => {
  const complete = log([[good]]);
  const last = frame(lines(records));
  // Only the checksum is cut off, so every line can still be read.
  return Buffer.concat([complete, last.subarray(0, last.length - 2)]);
};
await record("a bad line in a cut frame", one(tornAfter([user(1, "kept"), "{oops", user(2, "lost")])));
await record("a gap in a cut frame", one(tornAfter([user(1, "kept"), user(3, "lost")])));
await record("a turn ending after a gap in a cut frame", one(tornAfter([user(1, "kept"), user(3, "x"), { ...done, seq: 4 }])));
await record("a cut frame holding a packed run", one(tornAfter([{ ...row, seq0: 1, data: { ...row.data, dt: [1, 1], texts: ["a", "b", "c"] } }])));
await record("two logs of one id", { [AT]: log([[good, done]]), "--other--/s1/session.jsonl.zstd": log([[good, done]], header({ cwd: "/other" })) });
await record("an uncompressed log beside it", { [AT]: log([[good, done]]), "--work-project--/s1/session.jsonl": Buffer.from("") });
await record("a flat log in a project", { [AT]: log([[good, done]]), "--work-project--/old.jsonl.zstd": log([]) });

// Interrupted turns, whole and cut off.
for (const kind of ["no step", "open step", "calls not started", "calls started", "partly answered", "step ended with calls open"]) {
  await record(`interrupted: ${kind}`, one(log(interrupted(kind))));
}
const half = log([interrupted("calls started")[0].slice(0, 6), interrupted("calls started")[0].slice(6)]);
await record("interrupted and cut off", one(half.subarray(0, half.length - 3)));
await refuse("an interrupted call without an id", [good, ev("step/start", 1, { turn: 1, step: 1 }), assistant(2, [call("")])]);

// Where logs go.
const locator = await ref.open(newRoot());
const names = ["a", ".", "..", "...", "~", "a~b", "../../etc", "/abs", "nul\u0000", "sp ace", "A.b_c-d", "😀", "é", "漢", "x".repeat(300), "\uFFFF", "con", "a\\b:c"];
const folderNames = ["/", "/work/project", "/private/tmp/x/", "C:\\Users\\a b\\proj", "\\\\server\\share\\x", "relative", "---", "/a//b::c", "/😀/é/~", `/${"p".repeat(400)}`, ".", ".."];
const where = (cwd, id) => relative(locator.root, locator.locate({ cwd, id }).path);
const paths = [
  ...names.map((id) => ({ id, cwd: CWD, at: where(CWD, id) })),
  ...folderNames.map((cwd) => ({ id: ID, cwd, at: where(cwd, ID) })),
  { id: ID, at: where(undefined, ID) },
];

const golden = JSON.stringify({ cases, paths }).replaceAll(scratch, "$SCRATCH") + "\n";
if (golden.includes(tmpdir())) throw new Error("a path of this machine is in the recording");
writeFileSync(join(REPO, "golden/agent/sessions.json"), golden);
console.log(`${cases.length} cases, ${golden.length} bytes`);
rmSync(scratch, { recursive: true, force: true });

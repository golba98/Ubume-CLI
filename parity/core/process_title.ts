/**
 * Goldens for `core/terminal/terminalTitle.ts`: title sanitizing and sequences, removal of
 * title sequences from whole strings and from streams split at arbitrary byte positions
 * (including invalid UTF-8), the guarded write, the deduplicating title writer and the
 * title-mode mapping. Runs with the real (POSIX) path module.
 */
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";

isolate();
delete process.env.UBUME_DEBUG_TERMINAL_TITLE;
const title = await import(oracle("src/core/terminal/terminalTitle.ts"));

const random = rng(81226);

const TITLE_PIECES = [
  "Ubume",
  "13-Custom-CLI-Normal",
  " ",
  "  ",
  "\t",
  "\n",
  "\r",
  "\u0000",
  "\u0007",
  "\u001b",
  "\u001b]0;",
  "\u007f",
  "\u0085",
  "\u00a0",
  "\ufeff",
  "C:\\WINDOWS\\system",
  "c:/Users/example",
  "\\\\server\\share",
  "\\\\",
  "D:",
  "Z:\\",
  "é",
  "日本語",
  "👩🏽‍💻",
  "e\u0301",
  "/home/user",
  "",
];

function titleText(): string {
  let text = "";
  const count = int(random, 0, 4);
  for (let index = 0; index < count; index += 1) text += pick(random, TITLE_PIECES);
  return text;
}

const titles = [];
for (let index = 0; index < 1500; index += 1) {
  const value = titleText();
  titles.push({
    value,
    sanitized: title.sanitizeTerminalTitle(value),
    normalized: title.normalizeTerminalTitle(value),
    sequence: title.buildTerminalTitleSequence(value),
  });
}
const absent = { undefined: title.normalizeTerminalTitle(undefined), null: title.normalizeTerminalTitle(null) };

const STREAM_PIECES = [
  "hello",
  "world",
  " ",
  "\n",
  "\r\n",
  "\u001b]0;",
  "\u001b]2;",
  "\u001b]1;",
  "\u001b]",
  "\u001b]0",
  "\u001b]02;",
  "\u0007",
  "\u001b\\",
  "\u001b",
  "\\",
  "C:\\WINDOWS\\system",
  "\u001b[31m",
  "\u001b[0m",
  "title",
  "é",
  "👩🏽‍💻",
  "日本",
  "\u0000",
];

function streamText(maxPieces: number): string {
  let text = "";
  const count = int(random, 0, maxPieces);
  for (let index = 0; index < count; index += 1) text += pick(random, STREAM_PIECES);
  return text;
}

const strips = [];
for (let index = 0; index < 2500; index += 1) {
  const text = streamText(12);
  const context = { source: "test", stream: "stdout", origin: "child" };
  strips.push({
    text,
    stripped: title.stripTerminalTitleSequences(text),
    found: title.traceTerminalTitleSequences(text, context),
  });
}

const INVALID = [[0xff], [0xc0, 0x80], [0xe2, 0x82], [0xed, 0xa0, 0x80], [0xf4, 0x90, 0x80, 0x80], [0x80], [0xf0, 0x9f], [0xe0, 0x80, 0x80], [0xc3]];

function streamBytes(): number[] {
  const bytes: number[] = [];
  const count = int(random, 0, 10);
  for (let index = 0; index < count; index += 1) {
    if (random() < 0.2) bytes.push(...pick(random, INVALID));
    else bytes.push(...Buffer.from(pick(random, STREAM_PIECES)));
  }
  return bytes;
}

const streams = [];
for (let index = 0; index < 2500; index += 1) {
  const bytes = streamBytes();
  const chunks: number[][] = [];
  let offset = 0;
  while (offset < bytes.length) {
    const size = int(random, 1, 6);
    chunks.push(bytes.slice(offset, offset + size));
    offset += size;
  }
  if (random() < 0.2) chunks.splice(int(random, 0, chunks.length), 0, []);
  const stripper = title.createTerminalTitleSequenceStripper({ source: "test", stream: "stdout", origin: "shell" });
  const outputs = chunks.map((chunk) => stripper.process(Buffer.from(chunk)));
  streams.push({ chunks, outputs, flush: stripper.flush() });
}

const textStreams = [];
for (let index = 0; index < 800; index += 1) {
  const chunks = Array.from({ length: int(random, 0, 6) }, () => streamText(4));
  const stripper = title.createTerminalTitleSequenceStripper({ source: "test", stream: "stderr", origin: "child" });
  const outputs = chunks.map((chunk) => stripper.process(chunk));
  textStreams.push({ chunks, outputs, flush: stripper.flush() });
}

// Long pending sequences around the 65536-unit carryover limit.
const longStreams = [];
for (const [prefix, size, chunkSize] of [
  ["\u001b]0;", 65530, 4096],
  ["\u001b]0;", 65532, 65532],
  ["\u001b]2;", 65533, 1000],
  ["\u001b]0;", 70000, 16384],
  ["\u001b]0;", 65520, 7],
] as const) {
  const body = `${prefix}${"é".repeat(3)}${"x".repeat(size)}`;
  const tail = random() < 0.5 ? "\u0007after" : "after";
  const whole = `before${body}${tail}`;
  const chunks: string[] = [];
  for (let offset = 0; offset < whole.length; offset += chunkSize) chunks.push(whole.slice(offset, offset + chunkSize));
  const stripper = title.createTerminalTitleSequenceStripper({ source: "test", stream: "stdout", origin: "shell" });
  const lengths = chunks.map((chunk) => stripper.process(chunk).length);
  const flushed = stripper.flush().length;
  longStreams.push({ prefix, size, chunkSize, tail, lengths, flushed });
}

const guarded = [];
for (let index = 0; index < 600; index += 1) {
  const text = streamText(6);
  const action = pick(random, [undefined, "observed", "stripped", "allowed"]);
  const accept = pick(random, [true, false, undefined]);
  const writes: string[] = [];
  const result = title.writeGuardedTerminalOutput(
    (chunk: string) => {
      writes.push(chunk);
      return accept;
    },
    text,
    { source: "test", stream: "stdout", origin: "child", action },
  );
  guarded.push({ text, action: action ?? null, accept: accept ?? null, writes, result });
}

const WRITE_TITLES = ["Ubume", "Other", "", "C:\\WINDOWS\\system", " Ubume ", "13-Custom-CLI-Normal", "a\u0007b"];
const writers = [];
for (let index = 0; index < 300; index += 1) {
  title.__resetTerminalTitleCache();
  const steps = [];
  const count = int(random, 1, 8);
  for (let step = 0; step < count; step += 1) {
    const kind = pick(random, ["set", "setIntended", "reassert", "write"]);
    const value = pick(random, WRITE_TITLES);
    const force = pick(random, [undefined, true, false]);
    const writes: string[] = [];
    // Callers leave `force` out rather than passing `undefined`, which the spread in
    // `reassertIntendedTerminalTitle` would let override its default.
    const options = {
      ...(force === undefined ? {} : { force }),
      reason: "test",
      write: (chunk: string) => writes.push(chunk),
    };
    let returned: string | null = null;
    if (kind === "set") title.setTerminalTitle(value, options);
    else if (kind === "write") title.writeUbumeTerminalTitle(value, options);
    else if (kind === "setIntended") returned = title.setIntendedTerminalTitle(value, options);
    else title.reassertIntendedTerminalTitle(options);
    steps.push({ kind, value, force: force ?? null, writes, returned, intended: title.getIntendedTerminalTitle() });
  }
  writers.push(steps);
}

const MODES = ["dir", "name", "simple"];
const computed = [];
for (const mode of MODES) {
  for (const workspaceName of [undefined, "", "proj", " x "]) {
    for (const appName of [undefined, "", "Other"]) {
      computed.push({
        mode,
        workspaceName: workspaceName ?? null,
        appName: appName ?? null,
        title: title.computeTerminalTitle({ terminalTitleMode: mode, workspaceName, appName }),
      });
    }
  }
}
const ROOTS = ["", " ", "/", "/home/u/proj", "/home/u/proj/", "C:\\Development\\1-JavaScript\\13-Custom-CLI-Normal", "C:\\", "proj", "\\\\server\\share\\x"];
const derived = [];
for (const root of ROOTS) {
  for (const mode of MODES) {
    derived.push({ root, mode, label: title.formatTerminalTitleLabel(root, mode), title: title.deriveTerminalTitle(root, mode) });
  }
}
const reasserted: string[] = [];
title.reassertTerminalTitle(undefined, (chunk: string) => reasserted.push(chunk));
title.reassertTerminalTitle("Other\u0007", (chunk: string) => reasserted.push(chunk));

// Hardening cases (C1 controls, BiDi overrides, OSC 1, C1 OSC and split prefixes), drawn
// without the seeded generator so the seeded cases above do not shift.
const hardTitles = [
  "ok\u009b31m\u202Etitle\u007f", "a\u001bb", "\u001b]0;x\u0007", "\u061c\u200e\u200f\u202a\u202e\u2066\u2069", "\u0080\u009f", "\u00a0x\u200b",
  " \u202Eevil\u202C ", "C:\\x\u202e", "\u2065\u202f\u206a", "a\u0085b", "é\u0300",
].map((value) => ({
  value,
  sanitized: title.sanitizeTerminalTitle(value),
  normalized: title.normalizeTerminalTitle(value),
  sequence: title.buildTerminalTitleSequence(value),
}));
const hardTexts = [
  "x\u009d1;hidden\u009cy", "x\u009d0;t\u0007y", "x\u009d2;t\u001b\\y", "x\u001b]1;t\u0007y", "x\u001b]1;t\u009cy", "\u009d3;keep\u009c", "a\u009d0;unterminated",
  "\u009d0;a\u009c\u009d1;b\u009c", "\u001b]0;a\u009db", "\u001b]3;no\u0007", "\u009d0", "\u009d0;", "é\u009d0;é\u009cé", "👍\u001b]2;t\u0007👍",
];
const hardStrips = hardTexts.map((text) => ({
  text,
  stripped: title.stripTerminalTitleSequences(text),
  found: title.traceTerminalTitleSequences(text, { source: "test", stream: "stdout", origin: "child" }),
}));
const hardChunkLists = [
  ["A\u001b]1", ";hidden\u009cB\u009d2", ";more\u0007C"],
  ["a\u001b", "]0;t", "\u0007b"], ["a\u001b]", "0;t\u0007b"], ["a\u001b]0", ";t\u0007b"], ["a\u009d", "0;t\u009cb"], ["a\u009d0", ";t\u009cb"], ["a\u009d1", ";t\u0007b"],
  ["a\u001b]1", "x"], ["a\u009d", "x"], ["a\u001b", "x"], ["a\u001b]", "x"], ["a\u001b]3", "x"], ["a\u009d0;t", "itle\u009c", "b"],
  ["a\u001b]0;t\u0007\u001b", "]2;u", "\u0007z"], ["\u001b", "\u001b", "]0;t\u0007"], ["x\u009d", "\u009d0;t\u009c"],
];
const hardStreams = hardChunkLists.map((chunks) => {
  const stripper = title.createTerminalTitleSequenceStripper({ source: "test", stream: "stderr", origin: "child" });
  const outputs = chunks.map((chunk) => stripper.process(chunk));
  return { chunks, outputs, flush: stripper.flush() };
});
const hardByteStreams = [
  ["A\u001b]1;hidden\u009cB\u009d2;more\u0007C", 1], ["A\u001b]1;hidden\u009cB\u009d2;more\u0007C", 2], ["A\u001b]1;hidden\u009cB\u009d2;more\u0007C", 3],
  ["x\u009d1;hidden\u009cy", 1], ["é\u009d0;日本\u009c👍", 1], ["é\u009d0;日本\u009c👍", 2],
].map(([text, size]) => {
  const bytes = [...Buffer.from(text as string)];
  const chunks: number[][] = [];
  for (let offset = 0; offset < bytes.length; offset += size as number) chunks.push(bytes.slice(offset, offset + (size as number)));
  const stripper = title.createTerminalTitleSequenceStripper({ source: "test", stream: "stdout", origin: "shell" });
  const outputs = chunks.map((chunk) => stripper.process(Buffer.from(chunk)));
  return { chunks, outputs, flush: stripper.flush() };
});

writeGolden("core", "process_title.json", {
  hardTitles,
  hardStrips,
  hardStreams,
  hardByteStreams,
  titles,
  absent,
  strips,
  streams,
  textStreams,
  longStreams,
  guarded,
  writers,
  computed,
  derived,
  reasserted,
});

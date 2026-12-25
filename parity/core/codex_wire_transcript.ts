/**
 * Goldens for `core/providers/codexTranscript.ts`: ANSI and control stripping, the noise
 * classifiers, whole-transcript cleaning, the chunked stdout sanitizer, and the streaming
 * transcript parser fed chunks cut anywhere, with its two timers.
 *
 * `setTimeout`, `clearTimeout` and `Date.now` are replaced by a virtual clock: time moves only
 * through `advance` operations, which run due timers in deadline order (ties in the order they
 * were set), as the event loop would between chunks.
 */
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";

isolate();

// ─── Virtual clock ──────────────────────────────────────────────────────────────────────
let now = 1_700_000_000_000;
let timerSeq = 0;
const timers = new Map<number, { due: number; seq: number; fn: () => void }>();
Date.now = () => now;
// biome-ignore lint/suspicious/noExplicitAny: replacing the global timer functions.
(globalThis as any).setTimeout = (fn: () => void, ms: number) => {
  timerSeq += 1;
  timers.set(timerSeq, { due: now + ms, seq: timerSeq, fn });
  return timerSeq;
};
// biome-ignore lint/suspicious/noExplicitAny: replacing the global timer functions.
(globalThis as any).clearTimeout = (id: number) => {
  timers.delete(id);
};
function advance(ms: number) {
  const target = now + ms;
  while (true) {
    let next: { id: number; due: number; seq: number; fn: () => void } | null = null;
    for (const [id, timer] of timers) {
      if (timer.due > target) continue;
      if (!next || timer.due < next.due || (timer.due === next.due && timer.seq < next.seq)) {
        next = { id, ...timer };
      }
    }
    if (!next) break;
    timers.delete(next.id);
    now = Math.max(now, next.due);
    next.fn();
  }
  now = target;
}

const transcript = await import(oracle("src/core/providers/codexTranscript.ts"));
const random = rng(9_020_261);

const LINES = [
  "assistant", "Assistant", "  codex  ", "CODEX", "user", "User", "Task:", "task:", "TASK:",
  "tokens used", "Tokens Used", "tokens used: 1,390", "1,390", "--------", "---", "-", " - ",
  "Reading additional input from stdin...", "OpenAI Codex v0.118.0 (research preview)",
  "workdir: C:\\repo", "model: gpt-5.4", "provider: openai", "approval: never",
  "sandbox: read-only", "reasoning effort: xhigh", "reasoning summaries: none",
  "session id: 019d4984-90c0-7402-80c9-3d55a8e0373f", "auth: chatgpt",
  "Act with strong autonomy: inspect", "act like a coding agent", "hidden workflow notes",
  "the user request below is the task to handle now.", "Summary:", "analysis", "no code changes are needed.",
  "if you are truly blocked on one critical missing fact, end the response with exactly one line in this format: [QUESTION]: <your question>",
  "Hello. What do you need help with?", "First useful line", "Second useful line", "Done.",
  "I have analyzed the codebase and here is a comprehensive summary of the changes needed.",
  "Checking src/app.tsx and many other files in this repository right now ok",
  "Loading the configuration for the workspace and the providers now please",
  "short line", "Implemented the fix and assumed src/app.tsx was the target entrypoint.",
  "$ rg --files", "$ ls -la", "> Get-ChildItem -Recurse", "$x", "$ ", "tool_call: shell",
  "TOOL_CALL : read", "```bash", "```shell ", "```ts", "```", "  ```  ", "```Output",
  "[running: Get-ChildItem]", "[exec: rg --files]", "[executing: npm test]", "executing: dir",
  "reading file src/a.ts", "Reading from stdin", "scanning directory", "searching for x",
  "writing to file a.txt", "writing file b.txt", "creating file c.txt", "deleting file d.txt",
  "[tool: read_file]", "[function: search]", "tool_use: read", "function_call: write",
  "rg 'TODO' src", "grep -n x", "dir", "src/app.tsx", "src/ui/BottomComposer.tsx", "README.md",
  "C:\\repo\\file.ts", "plain output line", "error: something failed", "Permission denied",
  "'foo' is not recognized", "fatal: not a git repository", "notes.TXT", "file.with-dash_1",
  "", " ", "   ", "\t", "\u00a0", "\u3000",
  "\u001b[32mgreen text\u001b[0m", "\u001b[2K\u001b[1Gspinner", "\u001b]0;title\u0007after",
  "bell\u0007 here", "nul\u0000byte", "del\u007fete", "esc\u001b", "\u001bM reverse",
  "⠋ Working", "⠙⠹⠸", "[3/10]", "3/10", " 45.2% ", "####", "====...", "-\\|/",
  "(node:1234) Warning: x", "DeprecationWarning: old", "experimentalwarning: new", "  Warning: careful",
  "─────────", "│ box │", "╭──╮", "▀▄█", "日本語のテキスト", "👩🏽‍💻 emoji", "e\u0301", "wide　space",
  "Ｆｕｌｌｗｉｄｔｈ", "\u2028sep", "trailing spaces   ", "tab\tinside",
];
const SEPARATORS = ["\n", "\n", "\n", "\r\n", "\r", "\n\n"];

function document(min = 1, max = 18): string {
  let text = "";
  const count = int(random, min, max);
  for (let index = 0; index < count; index += 1) {
    if (index > 0) text += pick(random, SEPARATORS);
    text += pick(random, LINES);
  }
  if (random() < 0.4) text += pick(random, SEPARATORS);
  return text;
}

/** Cuts text at random code point boundaries. */
function chop(text: string, maxPieces: number): string[] {
  const points = Array.from(text);
  const cuts = new Set<number>();
  const count = int(random, 0, maxPieces);
  for (let index = 0; index < count; index += 1) cuts.add(int(random, 0, points.length));
  const sorted = [...cuts].sort((a, b) => a - b);
  const pieces: string[] = [];
  let from = 0;
  for (const cut of sorted) {
    pieces.push(points.slice(from, cut).join(""));
    from = cut;
  }
  pieces.push(points.slice(from).join(""));
  return pieces;
}

// ─── Line classifiers ───────────────────────────────────────────────────────────────────
const lines = [];
for (const line of LINES) lines.push(line);
for (let index = 0; index < 1500; index += 1) {
  let line = pick(random, LINES);
  if (random() < 0.5) line = `${pick(random, ["", " ", "\t", "\u00a0", "\u001b[1m"])}${line}${pick(random, ["", " ", "\u001b[0m", "\r", "x"])}`;
  if (random() < 0.2) line = `${line}${pick(random, LINES)}`;
  lines.push(line);
}
const classified = lines.map((line) => ({
  line,
  stripAnsi: transcript.stripAnsi(line),
  stripControls: transcript.stripNonPrintableControls(line),
  noise: transcript.isNoiseLine(line),
  stderrNoise: transcript.isStderrNoise(line),
}));

// ─── Whole transcripts ──────────────────────────────────────────────────────────────────
const fixed = [
  [
    "Reading additional input from stdin...", "OpenAI Codex v0.118.0 (research preview)", "--------",
    "workdir: C:\\Development\\1-JavaScript\\13-Custom CLI", "model: gpt-5.4", "user", "Hello", "codex",
    "Hello. What do you need help with?", "tokens used", "1,390", "Hello. What do you need help with?",
  ].join("\n"),
  ["assistant", "$ rg --files", "src/app.tsx", "", "I found the files.", "I found the files.", "I found the files."].join("\n"),
  ["Task:", "Refactor", "the CLI", "", "Result line", "model: x", "", "Result line", "Result line"].join("\n"),
  "",
  "\n\n\n",
  "assistant\n\n\n",
  "codex\nuser\nassistant\nanswer\ncodex\n",
];
const transcripts = [];
for (const raw of fixed) transcripts.push({ raw, clean: transcript.sanitizeCodexTranscript(raw) });
for (let index = 0; index < 1500; index += 1) {
  const raw = document(0, 25);
  transcripts.push({ raw, clean: transcript.sanitizeCodexTranscript(raw) });
}

// ─── Stdout sanitizer ───────────────────────────────────────────────────────────────────
const ESCAPES = [
  "\u001b[31m", "\u001b[0m", "\u001b[38;5;196m", "\u001b[2K", "\u001b]0;title\u0007", "\u001b]8;;http://x\u001b\\",
  "\u001b", "\u001b[", "\u001b[3", "\u001b]0;unterminated", "\u001bM", "\u001bP1;2|data\u001b\\", "\u009b31m",
];
const sanitizerStreams = [];
for (let index = 0; index < 900; index += 1) {
  let text = "";
  const count = int(random, 1, 14);
  for (let piece = 0; piece < count; piece += 1) {
    text += random() < 0.4 ? pick(random, ESCAPES) : pick(random, LINES);
    if (random() < 0.3) text += pick(random, SEPARATORS);
  }
  if (random() < 0.1) text = `${"x".repeat(int(random, 0, 30))}${text}`;
  const chunks = chop(text, 8);
  const sanitizer = transcript.createStdoutSanitizer();
  const outputs = chunks.map((chunk) => sanitizer.process(chunk));
  sanitizerStreams.push({ chunks, outputs, flush: sanitizer.flush() });
}

// ─── Streaming parser ───────────────────────────────────────────────────────────────────
interface Op {
  op: "feed" | "advance" | "flush";
  text?: string;
  ms?: number;
}
const parserRuns = [];
const scripted: string[][] = [
  ["OpenAI Codex v0.118.0\nChecking src/app.tsx\nTask:\nRefactor the CLI\n\nassistant\nFirst line\nSecond line"],
  ["assistant\n```ts\n", "const value = 1;\n", "```\n"],
  ["assistant\n$ rg --files\nsrc/app.tsx\nsrc/ui/BottomComposer.tsx\n\nI found the relevant files."],
  ["assistant\nHere is the code:\n```ts\nconst x = 1;\n```\nDone.\n"],
  ["assistant\n```ts\nconst x = 1;\n"],
  ["I have analyzed the codebase and here is a comprehensive summary of all the changes that need to be made to fix this issue."],
  ["Checking src/app.tsx\n"],
  ["assistant\nHello\u0007 world\u0001\n"],
];
for (const chunks of scripted) {
  const ops: Op[] = chunks.map((text) => ({ op: "feed", text }));
  ops.push({ op: "flush" });
  parserRuns.push(ops);
}
parserRuns.push([{ op: "feed", text: "assistant\n" }, { op: "feed", text: "Hello wor" }, { op: "advance", ms: 150 }, { op: "flush" }]);
parserRuns.push([
  { op: "feed", text: "assistant\n" }, { op: "feed", text: "Start of line" }, { op: "advance", ms: 150 },
  { op: "feed", text: " and the rest\n" }, { op: "flush" },
]);
parserRuns.push([{ op: "feed", text: "assistant\n```ts\nconst x = 1;\n" }, { op: "advance", ms: 3000 }, { op: "flush" }]);
parserRuns.push([{ op: "feed", text: "assistant\n```ts\nconst x = 1;\npartial" }, { op: "advance", ms: 2999 }, { op: "advance", ms: 1 }, { op: "advance", ms: 200 }, { op: "flush" }]);
for (let index = 0; index < 1100; index += 1) {
  const text = document(1, 22);
  const chunks = chop(text, 10);
  const ops: Op[] = [];
  for (const chunk of chunks) {
    ops.push({ op: "feed", text: chunk });
    const roll = random();
    if (roll < 0.15) ops.push({ op: "advance", ms: pick(random, [50, 99, 100, 101, 150, 2999, 3000, 3100, 5000]) });
    else if (roll < 0.4) ops.push({ op: "advance", ms: int(random, 0, 40) });
  }
  if (random() < 0.3) ops.push({ op: "advance", ms: pick(random, [100, 3000, 4000]) });
  ops.push({ op: "flush" });
  if (random() < 0.1) ops.push({ op: "feed", text: "after flush\n" }, { op: "flush" });
  parserRuns.push(ops);
}

const runs = [];
for (const ops of parserRuns) {
  timers.clear();
  const start = now;
  const events: { op: number; kind: string; value: unknown }[] = [];
  let current = 0;
  const parser = transcript.createCodexTranscriptStreamParser({
    onThinkingLine: (line: string) => events.push({ op: current, kind: "thinking", value: line }),
    onAssistantDelta: (chunk: string) => events.push({ op: current, kind: "assistant", value: chunk }),
    onToolActivity: (activity: unknown) => events.push({ op: current, kind: "tool", value: activity }),
  });
  for (const [index, op] of ops.entries()) {
    current = index;
    if (op.op === "feed") parser.feed(op.text);
    else if (op.op === "advance") advance(op.ms ?? 0);
    else parser.flush();
  }
  runs.push({ start, ops, events, pendingTimers: timers.size });
  // Leave a gap so runs never share a timestamp.
  now += 1_000_000;
}

writeGolden("core", "codex_wire_transcript.json", {
  lines: classified,
  transcripts,
  sanitizer: sanitizerStreams,
  runs,
});

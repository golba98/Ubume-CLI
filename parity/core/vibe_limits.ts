/**
 * Goldens for the size limits of Vibe's output handling, which the seeded corpora never reach:
 * the 64 Ki-unit cap on plain headless output, the 8 MiB cap on one protocol record (headless
 * stream and `vibe-acp` alike), and the cuts that shorten tool labels and summaries, including
 * cuts through an emoji. Inputs are described by compact piece lists that the Rust test builds
 * the same way; long outputs are recorded as digests. Unpaired surrogates are removed from the
 * outputs before recording (DIVERGENCES.md, entry 4). `Date.now` is a counter.
 */
import { createHash } from "node:crypto";
import { isolate, load, runtimeInfo, writeGolden } from "../lib.ts";

isolate();
const vibe = await load("src/core/providerRuntime/mistralVibe.ts");
const acp = await load("src/core/providerRuntime/vibeAcp.ts");

let tick = 0;
Date.now = () => {
  tick += 1;
  return 3_000_000 + tick * 10;
};
const drain = () => new Promise<void>((resolve) => setImmediate(resolve));

/** One piece of an input: literal text, or `text` repeated `count` times. */
type Piece = { text: string; count?: number };
const build = (pieces: Piece[]) => pieces.map((piece) => piece.text.repeat(piece.count ?? 1)).join("");

const UNPAIRED = /[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/g;
/** A string with unpaired surrogates removed; a long one as its length, hash and ends. */
function digest(text: string): unknown {
  const clean = text.replace(UNPAIRED, "");
  if (clean.length <= 200) return clean;
  const points = Array.from(clean);
  return {
    length: clean.length,
    sha256: createHash("sha256").update(clean, "utf8").digest("hex"),
    head: points.slice(0, 20).join(""),
    tail: points.slice(-20).join(""),
  };
}
function digestAll(value: unknown): unknown {
  if (typeof value === "string") return digest(value);
  if (Array.isArray(value)) return value.map(digestAll);
  if (value && typeof value === "object")
    return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, digestAll(item)]));
  return value;
}

function recorder(events: unknown[]) {
  return {
    onResponse: () => undefined,
    onError: () => undefined,
    onAssistantDelta: (delta: string) => events.push(["delta", delta]),
    onProgress: (update: unknown) => events.push(["progress", update]),
    onToolActivity: (activity: unknown) => events.push(["tool", activity]),
  };
}

const MIB8 = 8 * 1024 * 1024;
const record = (value: unknown) => JSON.stringify(value);
/** A JSON record split around its long content, as pieces. */
function assistantWith(content: Piece[]): Piece[] {
  return [{ text: '{"role":"assistant","content":"' }, ...content, { text: '"}' }];
}

interface StreamCase {
  name: string;
  chunks: Piece[][];
  flush: boolean;
}
const streamCases: StreamCase[] = [
  {
    name: "plain-lines-over-cap",
    chunks: [[{ text: "a", count: 30000 }, { text: "\n" }, { text: "b", count: 30000 }, { text: "\n" }, { text: "c", count: 10000 }, { text: "\nddddd\n" }]],
    flush: true,
  },
  { name: "one-plain-line-over-cap", chunks: [[{ text: "xyz", count: 23400 }]], flush: true },
  { name: "cap-cuts-an-emoji", chunks: [[{ text: "a", count: 65535 }, { text: "😀tail\n" }]], flush: true },
  { name: "cap-cuts-an-emoji-on-a-later-line", chunks: [[{ text: "a", count: 65534 }, { text: "\nb😀c\n" }]], flush: true },
  { name: "emoji-fits-the-cap", chunks: [[{ text: "a", count: 65534 }, { text: "\n😀c\n" }]], flush: true },
  { name: "padded-plain-lines", chunks: [[{ text: "  " }, { text: "p", count: 40000 }, { text: "  \n\t" }, { text: "q", count: 40000 }, { text: "\n" }]], flush: true },
  {
    name: "record-over-limit",
    chunks: [[{ text: record({ role: "assistant", content: "before" }) }, { text: "\n" }, ...assistantWith([{ text: "x", count: MIB8 }]), { text: "\n" }, { text: record({ role: "assistant", content: "after" }) }, { text: "\n" }]],
    flush: true,
  },
  {
    name: "record-exactly-at-limit",
    chunks: [[...assistantWith([{ text: "y", count: MIB8 - '{"role":"assistant","content":""}'.length }]), { text: "\n" }]],
    flush: true,
  },
  {
    name: "pending-over-limit-without-a-line-break",
    chunks: [assistantWith([{ text: "z", count: MIB8 / 2 }]), [{ text: "z", count: MIB8 / 2 + 10 }], [{ text: '"}\n' }]],
    flush: true,
  },
  {
    name: "tool-command-cut-between-two-emoji",
    chunks: [[{ text: '{"role":"assistant","content":"","tool_calls":[{"id":"t1","function":{"name":"bash","arguments":"' }, { text: "w", count: 112 }, { text: "😀😀" }, { text: 'end"}}]}\n' }]],
    flush: true,
  },
  {
    name: "tool-command-cut-through-an-emoji",
    chunks: [[{ text: '{"role":"assistant","content":"","tool_calls":[{"id":"t1","function":{"name":"bash","arguments":"' }, { text: "w", count: 111 }, { text: "😀😀" }, { text: 'end"}}]}\n' }]],
    flush: true,
  },
  {
    name: "tool-result-summary-cut-through-an-emoji",
    chunks: [
      [{ text: '{"role":"assistant","content":"","tool_calls":[{"id":"t1","function":{"name":"bash","arguments":"ls"}}]}\n' }],
      [{ text: '{"role":"tool","tool_call_id":"t1","content":"' }, { text: "v", count: 118 }, { text: "😀 rest" }, { text: '"}\n' }],
    ],
    flush: true,
  },
  {
    name: "effect-summary-cut-through-an-emoji",
    chunks: [[{ text: '{"type":"effect","id":"e1","title":"t","state":{"status":"completed","outputText":"' }, { text: "o", count: 199 }, { text: "😀more" }, { text: '"}}\n' }]],
    flush: true,
  },
];

const streams = streamCases.map((testCase) => {
  tick = 0;
  const events: unknown[] = [];
  const parser = vibe.createVibeStreamParser(recorder(events));
  for (const pieces of testCase.chunks) parser.push(build(pieces));
  if (testCase.flush) parser.flush();
  return {
    ...testCase,
    out: digestAll({
      events,
      error: parser.error ?? null,
      finalText: parser.finalText(),
      assistantText: parser.assistantText(),
      productive: parser.productive,
    }),
  };
});

/** A `vibe-acp` turn driven to its prompt, then fed `chunks`. */
interface AcpCase {
  name: string;
  beforePrompt: boolean;
  chunks: Piece[][];
}
const update = (body: string) => `{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":${body}}}\n`;
const acpCases: AcpCase[] = [
  { name: "record-over-limit-before-the-prompt", beforePrompt: true, chunks: [[{ text: '{"jsonrpc":"2.0","method":"session/update","params":{"x":"' }, { text: "x", count: MIB8 }, { text: '"}}\n' }]] },
  { name: "record-over-limit-during-the-turn", beforePrompt: false, chunks: [[{ text: update('{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hi"}}') }, { text: '{"jsonrpc":"2.0","method":"session/update","params":{"x":"' }, { text: "x", count: MIB8 + 1 }, { text: '"}}\n' }]] },
  {
    name: "tool-label-and-summary-cut-through-emoji",
    beforePrompt: false,
    chunks: [
      [{ text: update(`{"sessionUpdate":"tool_call","toolCallId":"c1","title":"${"t".repeat(118)}😀😀 end","status":"pending"}`) }],
      [{ text: '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"tool_call_update","toolCallId":"c1","status":"completed","content":[{"type":"content","content":{"type":"text","text":"' }, { text: "u", count: 199 }, { text: "😀 rest" }, { text: '"}}]}}}\n' }],
      [{ text: '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}\n' }],
    ],
  },
  {
    name: "long-command-label",
    beforePrompt: false,
    chunks: [
      [{ text: update(`{"sessionUpdate":"tool_call","toolCallId":"c2","rawInput":{"command":"${"c".repeat(119)}😀"},"status":"in_progress"}`) }],
      [{ text: update(`{"sessionUpdate":"tool_call_update","toolCallId":"c2","status":"failed","rawOutput":"${"r".repeat(250)}"}`) }],
      [{ text: '{"jsonrpc":"2.0","id":3,"result":{}}\n' }],
    ],
  },
];

const acpTurns = [];
for (const testCase of acpCases) {
  tick = 0;
  const events: unknown[] = [];
  const writes: string[] = [];
  const outcomes: unknown[] = [];
  const turn = acp.createVibeAcpTurn({
    workspaceRoot: "/ws",
    mode: "accept-edits",
    freshPrompt: "Go",
    resumePrompt: "Go",
    resumeSessionId: null,
    handlers: recorder(events),
    write: (line: string) => {
      writes.push(line);
      return true;
    },
    onTurnEnd: (result: unknown) => outcomes.push(["end", result]),
    onFailure: (failure: unknown) => outcomes.push(["failure", failure]),
  });
  writes.push(turn.initialLine);
  if (!testCase.beforePrompt) {
    turn.push('{"jsonrpc":"2.0","id":1,"result":{"agentCapabilities":{}}}\n');
    await drain();
    turn.push('{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1","modes":{"currentModeId":"accept-edits"}}}\n');
    await drain();
  }
  for (const pieces of testCase.chunks) {
    turn.push(build(pieces));
    await drain();
  }
  turn.flush();
  await drain();
  acpTurns.push({
    ...testCase,
    out: digestAll({ writes, events, outcomes, promptSent: turn.promptSent, text: turn.text }),
  });
}

writeGolden("core", "vibe_limits.json", { runtime: runtimeInfo(), streams, acpTurns });

/**
 * Goldens for the headless Vibe stream parser: seeded hostile `vibe -p --output streaming`
 * output (public history entries, legacy chat messages, tool calls, todo lists, plain text and
 * malformed records), chopped at random, with `Date.now` replaced by a counter so tool times
 * replay exactly.
 */
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

isolate();
const vibe = await load("src/core/providerRuntime/mistralVibe.ts");
const random = rng(20261211);
const chance = (probability: number) => random() < probability;

let tick = 0;
Date.now = () => {
  tick += 1;
  return 1_000_000 + tick * 10;
};

const TEXTS = ["Hello", "  ", "", "line one\nline two", "😀 emoji", "tab\there", "a".repeat(130)];
function content(): unknown {
  const roll = random();
  if (roll < 0.5) return pick(random, TEXTS);
  if (roll < 0.8)
    return Array.from({ length: int(random, 0, 3) }, () =>
      pick(random, ["part", "", { type: "text", text: pick(random, TEXTS) }, { text: 5 }, null, 3]),
    );
  return pick(random, [null, 4, { text: "x" }]);
}
function todos(): unknown {
  return Array.from({ length: int(random, 0, 3) }, () => ({
    content: pick(random, ["Read", " Write ", "", "Test 😀"]),
    status: pick(random, ["pending", "completed", "cancelled", "in_progress", undefined]),
  }));
}
const IDS = ["e1", "e2", "e3", "call-1", "call-2", ""];
function message(): unknown {
  const roll = random();
  const session = chance(0.15)
    ? chance(0.5)
      ? { sessionId: pick(random, ["sess-1", "", 5]) }
      : { session_id: pick(random, ["sess-old", ""]) }
    : {};
  if (roll < 0.35) {
    const type = pick(random, ["reasoning", "effect", "callback", "message", "other"]);
    const record: Record<string, unknown> = { ...session, type, id: pick(random, IDS) };
    if (chance(0.25)) record[chance(0.5) ? "generationStatus" : "generation_status"] = pick(random, ["completed", "streaming", "", null, 0]);
    if (type === "reasoning" && chance(0.85)) record.text = pick(random, TEXTS);
    if (type === "effect") {
      if (chance(0.9))
        record.state = chance(0.1)
          ? pick(random, [null, [], "x"])
          : {
              status: pick(random, ["completed", "failed", "rejected", undefined, null]),
              ...(chance(0.6) ? { [chance(0.5) ? "durationMs" : "duration_ms"]: pick(random, [0, 25, 12.5, "9", -3]) } : {}),
              ...(chance(0.6) ? { [chance(0.5) ? "outputText" : "output_text"]: pick(random, ["out", "", "x".repeat(250), 3]) } : {}),
              ...(chance(0.3) ? { reason: pick(random, ["denied", null, 4]) } : {}),
            };
      if (chance(0.7))
        record.detail = chance(0.1)
          ? pick(random, [null, "x"])
          : {
              ...(chance(0.4) ? { kind: pick(random, ["todo", "shell", 3]) } : {}),
              ...(chance(0.6) ? { command: pick(random, ["ls", "", 4]) } : {}),
              ...(chance(0.4) ? { input: chance(0.8) ? { todos: todos() } : "x" } : {}),
            };
      if (chance(0.5)) record.title = pick(random, ["Run tool", 7, null, { a: 1 }, ""]);
    }
    if (type === "message") record.role = pick(random, ["assistant", "user"]);
    if (type === "message") record.content = content();
    return record;
  }
  const role = pick(random, ["assistant", "assistant", "assistant", "tool", "user", "system", undefined]);
  const record: Record<string, unknown> = { ...session, ...(role !== undefined ? { role } : {}) };
  if (chance(0.8)) record.content = content();
  if (role === "assistant") {
    if (chance(0.3)) record.reasoning_content = content();
    if (chance(0.4))
      record.tool_calls = chance(0.1)
        ? "x"
        : Array.from({ length: int(random, 0, 3) }, () =>
            chance(0.1)
              ? pick(random, [null, 3, []])
              : {
                  ...(chance(0.8) ? { id: pick(random, ["call-1", "call-2", 9]) } : {}),
                  ...(chance(0.9)
                    ? {
                        function: chance(0.1)
                          ? pick(random, [null, "x"])
                          : {
                              name: pick(random, ["bash", "todo", "vibe.todo", "mytodo", 5, undefined]),
                              arguments: pick(random, [
                                "",
                                '{"command":"ls"}',
                                JSON.stringify({ todos: todos() }),
                                "{partial",
                                `{"x":"${"y".repeat(150)}"}`,
                                3,
                              ]),
                            },
                      }
                    : {}),
                },
          );
  }
  if (role === "tool" && chance(0.85)) record.tool_call_id = pick(random, ["call-1", "call-2", "", 4, "vibe-tool-1"]);
  return record;
}
function line(): string {
  const roll = random();
  if (roll < 0.8) return JSON.stringify(message());
  if (roll < 0.93) return pick(random, ["Final answer text", "  plain  ", "", "😀 plain", "[1,2]"]);
  if (roll < 0.97) return pick(random, ["{broken", '{"a":1}}']);
  return JSON.stringify({ role: "assistant", content: "z".repeat(int(random, 0, 40)) });
}
function chop(text: string): string[] {
  const chunks: string[] = [];
  let offset = 0;
  while (offset < text.length) {
    let end = Math.min(text.length, offset + pick(random, [1, 2, 5, 17, 64, 4096]));
    const code = text.charCodeAt(end - 1);
    // A chunk never splits a surrogate pair: Rust strings cannot hold half of one.
    if (end < text.length && code >= 0xd800 && code <= 0xdbff) end++;
    chunks.push(text.slice(offset, end));
    offset = end;
  }
  return chunks;
}

const cases: unknown[] = [];
for (let index = 0; index < 1200; index++) {
  const lines = Array.from({ length: int(random, 0, 10) }, line);
  if (chance(0.3)) lines.push(pick(random, ["Final answer text", "Done.\nTwo lines"]));
  const text = lines.join(pick(random, ["\n", "\r\n"])) + (chance(0.7) ? "\n" : "");
  const chunks = chop(text);
  const resume = chance(0.25) ? pick(random, ["Fix it", "  Fix it  ", "", "Other"]) : undefined;
  if (resume !== undefined && chance(0.7))
    chunks.unshift(`${JSON.stringify({ role: "user", content: pick(random, ["Fix it", " Fix it ", "Nope"]) })}\n`);
  tick = 0;
  const events: unknown[] = [];
  const parser = vibe.createVibeStreamParser(
    {
      onProgress: (update: unknown) => events.push(["progress", update]),
      onToolActivity: (activity: unknown) => events.push(["tool", activity]),
      onAssistantDelta: (delta: string) => events.push(["delta", delta]),
      onResponse: () => {},
      onError: () => {},
    },
    resume === undefined ? undefined : { startAfterUserPrompt: resume },
  );
  for (const chunk of chunks) parser.push(chunk);
  const flush = chance(0.85);
  if (flush) parser.flush();
  cases.push({
    chunks,
    resume: resume ?? null,
    flush,
    events,
    finalText: parser.finalText(),
    assistantText: parser.assistantText(),
    planSteps: parser.planSteps(),
    error: parser.error ?? null,
    sessionId: parser.sessionId ?? null,
    productive: parser.productive,
  });
}

writeGolden("core", "vibe_streams.json", { runtime: runtimeInfo(), cases });

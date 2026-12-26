/**
 * Shared pieces of the `stream_rows` parity scripts: a clock the reference reads, generators for
 * tool commands and run events, a row pool that keeps goldens small, and a driver that runs the
 * reference's real session reducer through generated event sequences.
 */
import { int, pick } from "../lib.ts";
import { encodeRows, hostile, HOSTILE_TEXT } from "./cards_corpus.ts";
import { codePoints, documentText, inlineText, interestingCut, type Random } from "./markdown_corpus.ts";

export type Json = Record<string, any>;

/** The clock the reference reads through `Date.now()`; scripts move it explicitly. */
export const clock = { now: 1_700_000_000_000 };
Date.now = () => clock.now;

/** Rows and events written once, referred to by index. */
export class Pool {
  rows: unknown[] = [];
  events: unknown[] = [];
  private rowIndex = new Map<string, number>();
  private eventIndex = new Map<string, number>();

  row(encoded: unknown): number {
    const text = JSON.stringify(encoded);
    let index = this.rowIndex.get(text);
    if (index === undefined) {
      index = this.rows.length;
      this.rows.push(encoded);
      this.rowIndex.set(text, index);
    }
    return index;
  }

  event(event: Json): number {
    const plain = event.type === "run" ? { ...event, runtime: undefined } : event;
    const text = JSON.stringify(plain);
    let index = this.eventIndex.get(text);
    if (index === undefined) {
      index = this.events.length;
      this.events.push(JSON.parse(text));
      this.eventIndex.set(text, index);
    }
    return index;
  }

  /** Native transcript parts as pooled row indexes. */
  parts(parts: { staticItems: { key: string; rows: any[] }[]; liveRows: any[] }): Json {
    return {
      st: parts.staticItems.map((item) => [item.key, encodeRows(item.rows).map((row) => this.row(row))]),
      live: encodeRows(parts.liveRows).map((row) => this.row(row)),
    };
  }
}

export const COMMANDS = [
  "cat src/app.ts", "cat file1.txt", "cat file2.txt", "ls -la", "ls", "rg foo src", "git status", "git diff --stat",
  "sed -n 1,40p README.md", "head -n 5 a.txt", "find . -name '*.rs'", "tree src", "bun test", "bun run build && bun test",
  "npm install", "node script.js", "python3 -c 'print(1)'", "exec_command: ls", "shell: cat a.txt", "apply_patch",
  'powershell.exe -Command "Get-Content a.txt"',
  'C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe -NoProfile -Command "Get-ChildItem"',
  "pwsh.exe -Command ls", "cmd.exe /c dir", "bash -lc 'ls -la'", "/bin/zsh -lc \"sed -n 1,20p x\"",
  "web_search: rust ownership", "mcp__github__list_issues", "Read src/main.rs", "Edit src/main.rs", "Bash: ls",
  "", " ", "  leading and trailing  ", "x".repeat(300), "漢字を読む 日本語", "👩🏽‍💻 emoji command", "e\u0301 combining",
  "\u001b[31mred\u001b[0m command", "\u001b]52;c;attack\u0007after", "multi\nline command", "tab\tseparated\tcommand",
  "echo 'a  b'", "cat \"my file.txt\"", "ls ../../..", "a\r\nb", "zero\u200bwidth", "ｆｕｌｌｗｉｄｔｈ", "C:\\Users\\x\\proj\\file.ts",
];

export const SUMMARIES = [
  "Read file", "Completed", "Failed", "exit code 1", "", " ", "  padded  ", "漢字 summary", "x".repeat(200), "multi\nline",
  "\u001b[31mred\u001b[0m", "tab\tsummary", "👩🏽‍💻", "word ".repeat(40),
];

export const WIDTHS = [1, 2, 4, 5, 8, 9, 10, 11, 12, 13, 14, 15, 16, 20, 24, 30, 33, 40, 47, 48, 49, 60, 71, 72, 73, 80, 100, 120, 160, 200];

/** The compact JSON of one reasoning text that grows by cuts at awkward places. */
export function reasoningText(random: Random): string {
  const pieces = Array.from({ length: int(random, 1, 8) }, () => (random() < 0.35 ? pick(random, HOSTILE_TEXT) : inlineText(random, 6)));
  return pieces.join(pick(random, ["\n\n", "\n", " ", "\n\n\n", "\r\n"]));
}

export function sampleText(random: Random): string {
  const roll = random();
  if (roll < 0.35) return hostile(random);
  if (roll < 0.55) return inlineText(random, 6);
  return documentText(random, 3);
}

export function planText(random: Random): string {
  const lines = ["# Plan", "", ...Array.from({ length: int(random, 1, 6) }, (_, i) => `${i + 1}. ${inlineText(random, 4)}`)];
  if (random() < 0.4) lines.push("", "Touches /work/space/src/a.ts and /work/space/README.md", "`/work/space/src/b.ts`");
  if (random() < 0.3) lines.push("", "```ts", "const x = 1;", "```");
  return lines.join("\n");
}

/** Splits `text` into deltas at code point boundaries, so streaming never splits a surrogate pair. */
export function deltas(random: Random, text: string): string[] {
  const points = codePoints(text);
  const out: string[] = [];
  let at = 0;
  while (at < points.length) {
    const size = int(random, 1, Math.max(1, Math.min(60, points.length)));
    out.push(points.slice(at, at + size).join(""));
    at += size;
  }
  return out;
}

export function streamCut(random: Random, text: string): string {
  return interestingCut(random, text);
}

/** Generators of run events and turn items built from the reference's lifecycle functions. */
export function makeGenerators(random: Random, lifecycle: any, runtime: unknown) {
  const chance = (probability: number) => random() < probability;
const AUTHORIZATIONS = [undefined, undefined, "requested", "pending", "approved", "denied", "cancelled", "executing"];
const SOURCES = ["reasoning", "reasoning", "todo", "stdout", "tool", "stderr", "transcript", "activity"];

function randomRun(turnId: number, mode: "running" | "done"): Json {
  const planMode = chance(0.2);
  let run: Json = lifecycle.createRunEvent({
    id: turnId * 10 + 2,
    backendId: "codex-subprocess",
    backendLabel: "Ubume",
    runtime,
    prompt: sampleText(random),
    turnId,
    responsePresentation: planMode ? "plan" : "assistant",
    approvedPlan: !planMode && chance(0.15) ? planText(random) : undefined,
    startedAtMs: clock.now,
  });
  const operations = int(random, 0, 14);
  let tool = 0;
  let progress = 0;
  for (let i = 0; i < operations; i += 1) {
    clock.now += pick(random, [1, 5, 999, 1000, 61000]);
    const roll = random();
    if (roll < 0.25) {
      const burst = pick(random, [1, 1, 1, 5, 6, 7]);
      const base = pick(random, ["cat", "ls", "rg x"]);
      for (let b = 0; b < burst; b += 1) {
        tool += 1;
        const status = pick(random, ["running", "completed", "completed", "completed", "failed", "declined"]);
        const t: Json = {
          id: `tool-${tool}`,
          command: burst > 1 ? `${base} file${b}.txt` : pick(random, COMMANDS),
          status,
          startedAt: clock.now,
        };
        if (status !== "running") t.completedAt = clock.now + pick(random, [0, 1, 999, 1500, 61000, 3_723_000]);
        if (chance(0.5)) t.summary = pick(random, SUMMARIES);
        if (chance(0.2)) t.authorization = pick(random, AUTHORIZATIONS);
        run = lifecycle.upsertRunToolActivity(run, t);
      }
    } else if (roll < 0.45) {
      progress += 1;
      run = lifecycle.appendRunThinking(run, [{ id: `p-${progress}`, source: pick(random, SOURCES), text: reasoningText(random) }]);
    } else if (roll < 0.75) {
      const text = chance(0.5) ? streamCut(random, documentText(random, 4)) : sampleText(random);
      for (const chunk of deltas(random, text)) run = lifecycle.appendRunResponseChunk(run, chunk);
    } else if (roll < 0.85 && planMode) {
      for (const chunk of deltas(random, planText(random))) run = lifecycle.appendRunPlanChunk(run, chunk);
    } else if (roll < 0.92) {
      run = lifecycle.appendRunActivity(run, [{ path: "src/a.ts", operation: pick(random, ["created", "modified", "deleted"]), detectedAt: clock.now }]);
    }
  }
  if (mode === "done") {
    const how = pick(random, ["completed", "completed", "failed", "canceled"]);
    run = lifecycle.finalizeResponseSegments(run, chance(0.3) ? documentText(random, 2) : undefined);
    if (planMode && chance(0.6)) run = lifecycle.finalizePlanBlock(run, planText(random));
    if (how === "completed") run = lifecycle.completeRunEvent(run, pick(random, [0, 999, 61000]));
    else if (how === "failed") run = lifecycle.failRunEvent(run, "Run failed", chance(0.7) ? hostile(random) : undefined, 1500);
    else run = lifecycle.cancelRunEvent(run, 2000);
  }
  // Variations a stored session can have that the lifecycle never makes.
  if (chance(0.12)) {
    run = { ...run, streamItems: undefined, responseSegments: chance(0.5) ? undefined : run.responseSegments };
  }
  if (chance(0.06)) run = { ...run, streamItems: [], toolActivities: [], responseSegments: [], progressEntries: [] };
  if (chance(0.08) && run.streamItems?.length) run = { ...run, streamItems: [...run.streamItems].reverse() };
  if (chance(0.05)) run = { ...run, touchedFileCount: int(random, 0, 4) };
  return run;
}

function turnItem(turnId: number, mode: "running" | "done"): Json {
  const withRun = chance(0.92);
  const run = withRun ? randomRun(turnId, mode) : null;
  const user = chance(0.9) ? { id: turnId * 10 + 1, type: "user", createdAt: 1, prompt: sampleText(random), turnId } : null;
  const content = chance(0.5) ? sampleText(random) : "";
  const assistant = chance(withRun ? 0.5 : 0.9)
    ? { id: turnId * 10 + 3, type: "assistant", createdAt: 1, content: chance(0.5) ? content : "", contentChunks: chance(0.3) ? deltas(random, content || "chunk") : [], turnId }
    : null;
  const phase = pick(random, ["none", "thinking", "streaming", "final"]);
  return {
    key: `turn-${turnId}`,
    type: "turn",
    padded: chance(0.4),
    item: { type: "turn", turnId, turnIndex: turnId, user, run, assistant },
    renderState: {
      opacity: pick(random, ["active", "recent", "dim"]),
      question: chance(0.2) ? pick(random, ["Proceed?", "Delete the old files?\n\nThey are unused.", "x".repeat(150), hostile(random)]) : null,
      runPhase: mode === "running" && withRun && chance(0.8) ? pick(random, ["thinking", "streaming"]) : phase,
    },
  };
}

function eventItem(id: number): Json {
  const roll = random();
  const event: Json =
    roll < 0.4
      ? { id, type: "shell", createdAt: 1, command: pick(random, COMMANDS), lines: ["out", hostile(random)], stderrLines: chance(0.4) ? ["err"] : [], status: pick(random, ["running", "completed", "failed", "declined"]), exitCode: pick(random, [null, 0, 1]), durationMs: pick(random, [null, 5, 1500]), ...(chance(0.5) ? { summary: pick(random, SUMMARIES) } : {}) }
      : { id, type: roll < 0.7 ? "system" : "error", createdAt: 1, title: hostile(random), content: hostile(random, 6) };
  return { key: `event-${id}`, type: "event", padded: chance(0.5), event };
}


  return { randomRun, turnItem, eventItem };
}

export { encodeRows, hostile, int, pick };

/**
 * Shared generators for the session-reducer parity scripts: reply and thinking text, tool and
 * file activity, progress updates, and a clock that ticks on every read so the goldens catch a
 * time read in the wrong place or of the wrong count.
 *
 * Generated objects never hold keys set to `undefined`: a golden cannot carry that difference
 * from a missing key, so the corpus leaves such keys out.
 */
import { createHash } from "node:crypto";
import { int, pick } from "../lib.ts";
import { text } from "./session_model_corpus.ts";

/** A wall clock that moves `TICK` milliseconds on every read, set per step by the script. */
export const clock = { now: 1_700_000_000_000 };
export const TICK = 7;
export function installTickingClock(): void {
  Date.now = () => {
    clock.now += TICK;
    return clock.now;
  };
}

/** The value as JSON with keys sorted at every depth, then hashed: equal values, equal hash. */
export function canonical(value: unknown): string {
  const sort = (item: unknown): unknown => {
    if (Array.isArray(item)) return item.map(sort);
    if (item && typeof item === "object") {
      const out: Record<string, unknown> = {};
      for (const key of Object.keys(item).sort()) {
        const child = (item as Record<string, unknown>)[key];
        if (child !== undefined) out[key] = sort(child);
      }
      return out;
    }
    return item;
  };
  return JSON.stringify(sort(JSON.parse(JSON.stringify(value))));
}

export function digest(value: unknown): string {
  return createHash("sha256").update(canonical(value)).digest("hex").slice(0, 20);
}

/** Drops the resolved runtime, which is the same large object in every run. */
export function withoutRuntime(run: Record<string, unknown>): Record<string, unknown> {
  const { runtime: _runtime, ...rest } = run;
  return rest;
}

const SENTENCES = [
  "Inspecting the workspace layout first.",
  "I'll check the config loader next.",
  "I’m going to read the tests.",
  "I found two candidates in src.",
  "I'm checking the renderer.",
  "I am checking the lockfile.",
  "Next, compare the snapshots.",
  "Next step is obvious",
  "The highest-value improvements are listed below.",
  "the highest value improvements:",
  "Done!",
  "Why does this fail?",
  "Short.",
  "i'll lower-case this one.",
  "I'llx is not a phrase.",
  "NEXT, shouting.",
  "Next,tight comma.",
  "x".repeat(40),
  "漢字のテキストで説明します。",
  "Emoji 😀 thinking about it.",
  "é combining marks in prose.",
];

const LIST_ITEMS = ["- item one", "* item two", "+ item three", "1. first", "2) second", "10. tenth", "-not a list", "3 not a list"];

/** A piece of thinking text: sentences, list items and line breaks in realistic mixes. */
export function thinkingPiece(random: () => number): string {
  const roll = random();
  if (roll < 0.35) return `${pick(random, SENTENCES)} `;
  if (roll < 0.45) return pick(random, SENTENCES);
  if (roll < 0.55) return `\n${pick(random, LIST_ITEMS)}`;
  if (roll < 0.65) return pick(random, ["\n", "\n\n", "\n\n\n", " \n", "\t\n", "\r\n", "\r", "  "]);
  if (roll < 0.75) return `\n${pick(random, SENTENCES)}`;
  if (roll < 0.85) return pick(random, ["I", "'", "ll", " ", "Ne", "xt", ",", ".", " I'm", " checking"]);
  return text(random);
}

export function thinkingText(random: () => number, pieces = int(random, 1, 12)): string {
  return Array.from({ length: pieces }, () => thinkingPiece(random)).join("");
}

export const SOURCES = ["reasoning", "todo", "stdout", "tool", "activity", "stderr", "transcript"] as const;

/** Tool activity with optional keys present or left out, `null` where the type allows it. */
export function toolActivity(random: () => number, id: string): Record<string, unknown> {
  const status = pick(random, ["running", "running", "completed", "failed"] as const);
  const activity: Record<string, unknown> = {
    id,
    command: pick(random, ["ls -la", "Get-Content README.md", "rg --files", "cargo test", text(random)]),
    status,
    startedAt: 1_700_000_000_000 + int(random, 0, 10_000),
  };
  if (random() < 0.4) activity.completedAt = random() < 0.3 ? null : 1_700_000_000_000 + int(random, 0, 20_000);
  if (random() < 0.4) activity.summary = random() < 0.25 ? null : pick(random, ["Read 42 lines", "", text(random)]);
  if (random() < 0.25) activity.authorization = pick(random, ["requested", "pending", "approved", "denied", "cancelled", "executing"]);
  if (random() < 0.2) activity.output = text(random);
  if (random() < 0.15) activity.outputTruncated = random() < 0.5;
  if (random() < 0.05) activity.streamSeq = int(random, 1, 40);
  return activity;
}

const PATHS = ["src/a.ts", "src/b.ts", "README.md", "docs/x y.md", "漢字.txt"];

export function fileActivity(random: () => number): Record<string, unknown>[] {
  return Array.from({ length: int(random, 0, 4) }, () => {
    const item: Record<string, unknown> = {
      path: pick(random, PATHS),
      operation: pick(random, ["created", "modified", "modified", "deleted"]),
      detectedAt: 1_700_000_000_000 + int(random, 0, 50_000),
    };
    if (random() < 0.4) {
      item.addedLines = int(random, 0, 30);
      item.removedLines = int(random, 0, 30);
    }
    if (random() < 0.2) item.diffLines = [{ kind: "added", text: text(random) }, { kind: "removed", text: "old" }];
    return item;
  });
}

/** Progress updates for a few ids; texts mostly grow by appending, sometimes rewrite. */
export function progressUpdater(random: () => number) {
  const texts = new Map<string, string>();
  return (): { id: string; source: string; text: string } => {
    const id = pick(random, ["p1", "p2", "p3", "think-1", "todo-1"]);
    const previous = texts.get(id) ?? "";
    const roll = random();
    const next =
      roll < 0.75
        ? previous + thinkingText(random, int(random, 1, 4))
        : roll < 0.85
          ? previous
          : roll < 0.95
            ? thinkingText(random)
            : pick(random, ["", "   ", "\n\n"]);
    texts.set(id, next);
    return { id, source: random() < 0.8 ? (id.startsWith("todo") ? "todo" : "reasoning") : pick(random, SOURCES), text: next };
  };
}

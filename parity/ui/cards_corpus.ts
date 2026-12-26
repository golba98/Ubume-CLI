/**
 * Shared pieces of the `cards` parity scripts: a compact, lossless encoding of measured rows
 * (so goldens at every width stay small) and generators for hostile run events and turn items.
 *
 * Row encoding: `[key, spans, frame?]`, each span `[text]` or `[text, style]`, where `style` is
 * `tone|backgroundTone|BIUS` and each of the four flag characters is `-` (unset), `0` (false) or
 * `1` (true). The default style `||----` is left out. A frame is `[id, role]`.
 */
import { int, pick } from "../lib.ts";
import { inlineText, type Random } from "./markdown_corpus.ts";

type Span = {
  text: string;
  tone?: string;
  backgroundTone?: string;
  bold?: boolean;
  italic?: boolean;
  underline?: boolean;
  strikethrough?: boolean;
};
type Row = { key: string; spans: Span[]; frame?: { id: string; role: string } };

const flag = (value: boolean | undefined) => (value === undefined ? "-" : value ? "1" : "0");

export function encodeSpan(span: Span): unknown[] {
  const style = `${span.tone ?? ""}|${span.backgroundTone ?? ""}|${flag(span.bold)}${flag(span.italic)}${flag(span.underline)}${flag(span.strikethrough)}`;
  return style === "||----" ? [span.text] : [span.text, style];
}

export function encodeSpans(spans: Span[]): unknown[] {
  return spans.map(encodeSpan);
}

export function encodeRow(row: Row): unknown[] {
  const encoded: unknown[] = [row.key, encodeSpans(row.spans)];
  if (row.frame) encoded.push([row.frame.id, row.frame.role]);
  return encoded;
}

export function encodeRows(rows: Row[]): unknown[] {
  return rows.map(encodeRow);
}

export const TONES = [
  "text", "dim", "muted", "accent", "info", "error", "warning", "success", "borderSubtle", "borderActive", "panel",
  "star", "provider", "model", "logoPrimary", "logoSecondary", "logoShadow",
];

/** Hostile one-line and multi-line text pieces. */
export const HOSTILE_TEXT = [
  "", " ", "x", "漢字", "日本語のテキスト", "👩🏽‍💻", "e\u0301", "a b c", "x".repeat(40), "y".repeat(200), "word ".repeat(30),
  "\u00a0nbsp", "Ⅻ", "\t", "tab\there", "\u001b[31mred\u001b[0m", "\u001b]52;c;attack\u0007after", "zero\u200bwidth",
  "C:\\Users\\x\\proj", "/home/u/project/", "🎉🎉🎉", "ｆｕｌｌ", "trailing   ", "line one\nline two", "a\r\nb", "\r\n",
  "\n\n\n", "line\u2028sep", "para\u2029sep", "null\u0000byte", "back\bspace", "\ufeffbom", "c1\u0085next\u009bx",
  "  leading", "ΣΑΣ", "İstanbul", "ß", "─╭│╮", "⋯",
];

export function hostile(random: Random, maxPieces = 4): string {
  if (random() < 0.5) return pick(random, HOSTILE_TEXT);
  const count = int(random, 1, maxPieces);
  let text = "";
  for (let i = 0; i < count; i += 1) {
    const piece = random() < 0.5 ? pick(random, HOSTILE_TEXT) : inlineText(random, 4);
    text += (text ? pick(random, [" ", "\n", "", "\n\n", "\r\n", "  "]) : "") + piece;
  }
  return text;
}

export const PATHS = [
  "src/app.tsx", "README.md", "old.txt", "a/b/c/d/e/f/g/h.ts", "漢字/ファイル.ts", "space name.md", "👩🏽‍💻.txt",
  "C:\\win\\path.ts", "x".repeat(150), "", "\u001b[31mred.ts", "tab\tname.ts", "new\nline.ts",
];

export function fileActivity(random: Random, index: number): Record<string, unknown> {
  const entry: Record<string, unknown> = {
    path: random() < 0.8 ? `${pick(random, PATHS)}${random() < 0.5 ? `-${index}` : ""}` : `src/file-${index}.ts`,
    operation: pick(random, ["created", "modified", "deleted"]),
    detectedAt: index,
  };
  if (random() < 0.4) entry.addedLines = int(random, 0, 500);
  if (random() < 0.4) entry.removedLines = int(random, 0, 500);
  return entry;
}

/** A run event without its runtime (the replay puts the shared runtime back). */
export function runWithoutRuntime(
  random: Random,
  summarize: (activity: unknown[]) => unknown,
): Record<string, unknown> {
  const activity = Array.from({ length: int(random, 0, 12) }, (_, index) => fileActivity(random, index));
  const toolActivities = Array.from({ length: int(random, 0, 4) }, (_, index) => ({
    id: `tool-${index}`,
    command: "ls",
    status: pick(random, ["running", "completed", "failed"]),
    startedAt: 0,
  }));
  const run: Record<string, unknown> = {
    id: 1,
    type: "run",
    createdAt: 1,
    startedAt: 1,
    durationMs: pick(random, [null, null, 0, 1, 999, 1000, 1500, 59999, 61000, 3600000, 3723456, 86400000, 1.5]),
    backendId: "codex-subprocess",
    backendLabel: "Codex CLI",
    prompt: "Build something",
    progressEntries: [],
    status: pick(random, ["running", "completed", "failed", "canceled"]),
    summary: "Running",
    truncatedOutput: false,
    toolActivities,
    activity,
    touchedFileCount: random() < 0.2 ? int(random, 0, 3) : new Set(activity.map((item) => item.path)).size,
    errorMessage: null,
    turnId: 1,
  };
  const summary = summarize(activity);
  if (random() < 0.15) {
    const recent = Array.from({ length: int(random, 0, 9) }, (_, index) => fileActivity(random, index + 50));
    run.activitySummary = {
      created: int(random, 0, 3),
      modified: int(random, 0, 3),
      deleted: int(random, 0, 2),
      totalActivityCount: recent.length,
      recent,
    };
  } else if (summary && random() < 0.85) {
    run.activitySummary = summary;
  }
  if (random() < 0.6) {
    run.streamItems = toolActivities
      .filter(() => random() < 0.5)
      .map((tool, index) => ({
        streamSeq: index,
        kind: pick(random, ["action", "action", "thinking", "response"]),
        refId: tool.id,
      }));
  }
  return run;
}

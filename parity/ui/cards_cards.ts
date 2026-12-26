/**
 * Goldens for the bordered-card builders: dash cards, the live window's elision row, panels,
 * the user prompt card, shell failure excerpts and the impact summary. Every width from 1 to
 * 170 is covered, with hostile titles, badges and content.
 */
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { inlineText } from "./markdown_corpus.ts";

isolate();
const cards = await load("src/ui/timeline/measure/cards.ts");
const rows = await load("src/ui/timeline/measure/rows.ts");
const { getTextWidth } = await load("src/core/shared/text.ts");
const { summarizeRunActivity } = await load("src/core/workspace/workspaceActivity.ts");
const { createTestRuntime } = await load("src/test/runtimeTestUtils.ts");

const random = rng(16122026);
const chance = (probability: number) => random() < probability;
let serial = 0;
const nextKey = (name: string) => `${name}${serial++}`;

const TONES = [
  "text", "dim", "muted", "accent", "info", "error", "warning", "success", "borderSubtle", "borderActive", "panel",
  "star", "provider", "model", "logoPrimary", "logoSecondary", "logoShadow",
];
const TEXTS = [
  "", " ", "x", "PROMPT", "Scanning workspace ...", "ACTION", "漢字", "日本語のテキスト", "👩🏽‍💻", "e\u0301", "a b c",
  "x".repeat(40), "y".repeat(200), "word ".repeat(30), "─", "╭", "│", "⋯", "\u00a0nbsp", "Ⅻ", "\t", "tab\there",
  "\u001b[31mred", "zero\u200bwidth", "C:\\Users\\x", "🎉🎉🎉", "ｆｕｌｌ", "trailing   ",
];
const WIDTHS = Array.from({ length: 170 }, (_, index) => index + 1);

function text(): string {
  return chance(0.5) ? pick(random, TEXTS) : inlineText(random, 4);
}

function span(): Record<string, unknown> {
  const options: Record<string, unknown> = {};
  if (chance(0.2)) options.bold = chance(0.8);
  if (chance(0.1)) options.italic = true;
  if (chance(0.05)) options.underline = true;
  if (chance(0.05)) options.strikethrough = true;
  if (chance(0.05)) options.backgroundTone = pick(random, TONES);
  return rows.createSpan(text(), chance(0.8) ? pick(random, TONES) : undefined, options);
}

function contentRows(): unknown[][] {
  return Array.from({ length: int(random, 0, 4) }, () => Array.from({ length: int(random, 0, 4) }, span));
}

// ── Dash cards ───────────────────────────────────────────────────────────────────────────────
const dash: unknown[] = [];
function addDash(params: Record<string, unknown>) {
  dash.push({ params, rows: cards.buildDashCardRows(params) });
}
for (const width of [...WIDTHS, 0, 2, 3, 4, 5]) {
  for (let i = 0; i < 2; i += 1) {
    const params: Record<string, unknown> = {
      keyPrefix: nextKey("dash"),
      width,
      title: text(),
      contentRows: contentRows(),
    };
    if (chance(0.6)) params.rightBadge = chance(0.15) ? "" : text();
    if (chance(0.3)) params.borderTone = pick(random, TONES);
    if (chance(0.3)) params.titleTone = pick(random, TONES);
    if (chance(0.3)) params.badgeTone = pick(random, TONES);
    addDash(params);
  }
}
// Titles and badges around the border arithmetic: exactly fitting, one over, far over.
for (const width of [4, 8, 12, 20, 21, 40, 80]) {
  for (let titleWidth = Math.max(0, width - 14); titleWidth <= width; titleWidth += 1) {
    for (const badge of [undefined, "", "1 file", "x"]) {
      addDash({ keyPrefix: nextKey("edge"), width, title: "t".repeat(titleWidth), rightBadge: badge, contentRows: [[rows.createSpan("c")]] });
    }
  }
}

// ── Elision rows ─────────────────────────────────────────────────────────────────────────────
const elision: unknown[] = [];
const HIDDEN = [0, 1, 2, 7, 100, 123456];
for (const width of WIDTHS) {
  const built = cards.buildDashCardRows({ keyPrefix: nextKey("frame"), width, title: text(), rightBadge: chance(0.5) ? text() : undefined, borderTone: pick(random, TONES), contentRows: [] });
  const top = built[0];
  const padded = rows.wrapRows(built, width + 2, true, nextKey("wrap"), false)[0];
  const panel = cards.buildPanelRows({ keyPrefix: nextKey("panel"), width, title: text(), contentRows: [] })[0];
  for (const row of [top, padded, panel]) {
    const hiddenRows = pick(random, HIDDEN);
    elision.push({ row, hiddenRows, elided: cards.buildFrameElisionRow(row, hiddenRows) });
  }
}
const SYNTHETIC = [
  { key: "plain", spans: [rows.createSpan("no corner here")] },
  { key: "toneless", spans: [rows.createSpan("  "), rows.createSpan("╭──╮")] },
  { key: "framed", spans: [rows.createSpan("╭"), rows.createSpan("──────────╮", "accent")], frame: { id: "f", role: "top" } },
  { key: "late", spans: [rows.createSpan("abc"), rows.createSpan("x╭y", "error"), rows.createSpan("z")], frame: { id: "g", role: "content" } },
  { key: "wide", spans: [rows.createSpan("漢字"), rows.createSpan("╭────────────────────╮", "borderActive")] },
  { key: "tiny", spans: [rows.createSpan("╭╮")] },
  { key: "empty", spans: [] },
];
for (const row of SYNTHETIC) {
  for (const hiddenRows of HIDDEN) {
    elision.push({ row, hiddenRows, elided: cards.buildFrameElisionRow(row, hiddenRows) });
  }
}

// ── Panels ───────────────────────────────────────────────────────────────────────────────────
const panels: unknown[] = [];
for (const width of [...WIDTHS, 0]) {
  const params: Record<string, unknown> = { keyPrefix: nextKey("panel"), width, title: text(), contentRows: contentRows() };
  if (chance(0.6)) params.rightTitle = chance(0.15) ? "" : text();
  panels.push({ params, rows: cards.buildPanelRows(params) });
}

// ── Turns ────────────────────────────────────────────────────────────────────────────────────
const runtime = createTestRuntime();
const PROMPTS = [
  "", " ", "fix the bug", "line one\nline two\n\nline four", "\u001b[31mred\u001b[0m prompt\twith tab", "漢字 👩🏽‍💻 e\u0301",
  "word ".repeat(60), "x".repeat(300), "\r\n\r\n", "trailing   \n", "\u2028sep\u2029", "a\u0000b\u0007c",
];
const PATHS = [
  "src/app.tsx", "README.md", "old.txt", "a/b/c/d/e/f/g/h.ts", "漢字/ファイル.ts", "space name.md", "👩🏽‍💻.txt",
  "C:\\win\\path.ts", "x".repeat(150), "",
];

function fileActivity(index: number) {
  const entry: Record<string, unknown> = {
    path: `${pick(random, PATHS)}${chance(0.5) ? `-${index}` : ""}`,
    operation: pick(random, ["created", "modified", "deleted"]),
    detectedAt: index,
  };
  if (chance(0.4)) entry.addedLines = int(random, 0, 500);
  if (chance(0.4)) entry.removedLines = int(random, 0, 500);
  return entry;
}

function makeRun() {
  const activity = Array.from({ length: int(random, 0, 10) }, (_, index) => fileActivity(index));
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
    touchedFileCount: chance(0.2) ? int(random, 0, 3) : new Set(activity.map((item) => item.path)).size,
    errorMessage: null,
    turnId: 1,
  };
  const summary = summarizeRunActivity(activity);
  if (chance(0.15)) {
    const recent = Array.from({ length: int(random, 0, 8) }, (_, index) => fileActivity(index + 50));
    run.activitySummary = { created: 0, modified: 0, deleted: int(random, 0, 2), totalActivityCount: recent.length, recent };
  } else if (summary && chance(0.85)) {
    run.activitySummary = summary;
  }
  if (chance(0.6)) {
    run.streamItems = toolActivities
      .filter(() => chance(0.5))
      .map((tool, index) => ({ streamSeq: index, kind: pick(random, ["action", "action", "thinking", "response"]), refId: tool.id }));
  }
  return run;
}

function turnItem(width: number, run: Record<string, unknown> | null) {
  const turnIndex = int(random, 1, 120);
  return {
    key: nextKey("turn"),
    type: "turn",
    padded: chance(0.5),
    item: {
      type: "turn",
      turnId: turnIndex,
      turnIndex,
      user: { id: 1, type: "user", createdAt: 1, prompt: chance(0.6) ? pick(random, PROMPTS) : inlineText(random, 12), turnId: turnIndex },
      run,
      assistant: null,
    },
    renderState: {
      opacity: pick(random, ["active", "recent", "dim"]),
      question: null,
      runPhase: pick(random, ["none", "thinking", "streaming", "final"]),
    },
    width,
  };
}

/** The item as the replay reads it: the shared runtime is left out of runs. */
function stored(item: ReturnType<typeof turnItem>) {
  const run = item.item.run as Record<string, unknown> | null;
  if (!run) return item;
  const { runtime: _runtime, ...rest } = run;
  return { ...item, item: { ...item.item, run: rest } };
}

const userInput: unknown[] = [];
for (const width of [...WIDTHS, 0]) {
  const item = turnItem(width, null);
  userInput.push({ item, rows: cards.buildUserInputRows(item, width) });
}

const impact: unknown[] = [];
for (const width of WIDTHS) {
  for (let i = 0; i < 3; i += 1) {
    const run = { ...makeRun(), runtime };
    const item = turnItem(width, run);
    impact.push({ item: stored(item), rows: cards.buildImpactSummaryRows(item, width) });
  }
}

// ── Shell failure excerpts ───────────────────────────────────────────────────────────────────
const OUTPUT_LINES = [
  "", " ", "error: boom", "Error: Boom", "ERROR: BOOM", "  indented  ", "\u001b[31mred\u001b[0m", "line\twith tab",
  "漢字", "ΣΑΣ", "İstanbul", "ß", "a\r\nb", "\u2028", "last",
];
const excerpts: unknown[] = [];
for (let i = 0; i < 300; i += 1) {
  const event: Record<string, unknown> = {
    id: i,
    type: "shell",
    createdAt: 1,
    command: "make",
    lines: Array.from({ length: int(random, 0, 6) }, () => pick(random, OUTPUT_LINES)),
    stderrLines: chance(0.5) ? [] : Array.from({ length: int(random, 0, 6) }, () => pick(random, OUTPUT_LINES)),
    status: "failed",
    exitCode: 1,
    durationMs: null,
  };
  if (chance(0.7)) event.summary = chance(0.2) ? null : pick(random, OUTPUT_LINES);
  excerpts.push({ event, excerpt: cards.getShellFailureExcerpt(event) });
}

writeGolden("ui", "cards_cards.json", {
  runtime: runtimeInfo(),
  runRuntime: runtime,
  widthCheck: getTextWidth("╭── ⋯ ╮"),
  dash,
  elision,
  panels,
  userInput,
  impact,
  excerpts,
});

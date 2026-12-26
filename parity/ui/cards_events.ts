/**
 * Goldens for `timeline/measure/eventRows.ts`: the verbose file-scan card, the action-required
 * card, standalone shell, error and system events, and the startup intro (every header mode,
 * header allocations, the logo overrides and the compact styles it hands off to). Widths 0 to
 * 170 are all covered. Rows use the compact encoding of `cards_corpus.ts`. The intro cases go to
 * `cards_intro.json`, the rest to `cards_events.json`.
 */
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { encodeRows, hostile, HOSTILE_TEXT, runWithoutRuntime } from "./cards_corpus.ts";
import { inlineText } from "./markdown_corpus.ts";

isolate();
const events = await load("src/ui/timeline/measure/eventRows.ts");
const header = await load("src/ui/render/responsiveHeader.ts");
const { summarizeRunActivity } = await load("src/core/workspace/workspaceActivity.ts");
const { createTestRuntime } = await load("src/test/runtimeTestUtils.ts");

const random = rng(20261217);
const chance = (probability: number) => random() < probability;
const runtime = createTestRuntime();
let serial = 0;
const nextKey = (name: string) => `${name}${serial++}`;
const WIDTHS = Array.from({ length: 171 }, (_, index) => index);

// ── File scan cards ──────────────────────────────────────────────────────────────────────────
const fileScan: unknown[] = [];
for (const width of WIDTHS) {
  for (let i = 0; i < 3; i += 1) {
    const run = runWithoutRuntime(random, summarizeRunActivity);
    const item = {
      key: nextKey("scan"),
      type: "turn",
      padded: chance(0.5),
      item: { type: "turn", turnId: 1, turnIndex: 1, user: null, run, assistant: null },
      renderState: { opacity: "active", question: null, runPhase: "final" },
    };
    const live = { ...item, item: { ...item.item, run: { ...run, runtime } } };
    fileScan.push({ item, width, rows: encodeRows(events.buildFileScanRows(live, width)) });
  }
}

// ── Action-required cards ────────────────────────────────────────────────────────────────────
const QUESTIONS = [
  null, "", " ", "Proceed?", "Should I delete the old migrations?\n\nThey are unused.", "line one\nline two\n\n\nline five",
  "x".repeat(300), "word ".repeat(60), "漢字 日本語 👩🏽‍💻 e\u0301", "\ttabbed\tquestion", "\u001b[31mred\u001b[0m question",
  "trailing   \n", "\n", "\n\n", "a\r\nb", "⚡ already", "[1] ACTION REQUIRED",
];
const actionRequired: unknown[] = [];
for (const width of WIDTHS) {
  for (let i = 0; i < 3; i += 1) {
    const question = chance(0.6) ? pick(random, QUESTIONS) : hostile(random, 6);
    const turnIndex = pick(random, [1, 2, 9, 10, 99, 100, 12345, int(random, 1, 1000)]);
    const item = {
      key: nextKey("ask"),
      type: "turn",
      padded: chance(0.5),
      item: { type: "turn", turnId: turnIndex, turnIndex, user: null, run: null, assistant: null },
      renderState: { opacity: "active", question, runPhase: "none" },
    };
    actionRequired.push({ item, width, rows: encodeRows(events.buildActionRequiredRows(item, width)) });
  }
}

// ── Standalone events ────────────────────────────────────────────────────────────────────────
const OUTPUT = [
  "", " ", "error: boom", "Error: Boom", "  indented  ", "\u001b[31mred\u001b[0m", "line\twith tab", "漢字", "ΣΑΣ",
  "İstanbul", "a\r\nb", "\u2028", "x".repeat(200), "word ".repeat(40), "last",
];
const COMMANDS = [
  "ls", "git status", "", " ", "make test", "echo 'a  b'", "x".repeat(250), "bun run build && bun test", "漢字 👩🏽‍💻",
  "\u001b[31mred\u001b[0m", "multi\nline", "tab\tcommand",
];

function shellEvent(): Record<string, unknown> {
  const event: Record<string, unknown> = {
    id: int(random, 1, 1000),
    type: "shell",
    createdAt: 1,
    command: chance(0.7) ? pick(random, COMMANDS) : hostile(random),
    lines: Array.from({ length: int(random, 0, 6) }, () => pick(random, OUTPUT)),
    stderrLines: chance(0.5) ? [] : Array.from({ length: int(random, 0, 6) }, () => pick(random, OUTPUT)),
    status: pick(random, ["running", "completed", "failed", "declined"]),
    exitCode: pick(random, [null, 0, 1, 2, 127, -1, 255]),
    durationMs: pick(random, [null, 0, 1, 5, 999, 1000, 1234.5, 61000, 3600000, 0.004, 0.005, 1e21]),
  };
  if (chance(0.8)) event.summary = chance(0.15) ? null : chance(0.5) ? pick(random, OUTPUT) : hostile(random);
  return event;
}

function noticeEvent(type: "error" | "system"): Record<string, unknown> {
  const lines = Array.from({ length: int(random, 0, 6) }, () => (chance(0.5) ? pick(random, HOSTILE_TEXT) : inlineText(random, 6)));
  return {
    id: int(random, 1, 1000),
    type,
    createdAt: 1,
    title: chance(0.8) ? hostile(random) : "",
    content: lines.join(pick(random, ["\n", "\r\n", "\n\n", "\n  \n"])),
  };
}

const standalone: unknown[] = [];
for (const width of WIDTHS) {
  for (let i = 0; i < 4; i += 1) {
    const roll = random();
    const event = roll < 0.45 ? shellEvent() : noticeEvent(roll < 0.7 ? "error" : "system");
    const item = { key: nextKey("event"), type: "event", padded: chance(0.5), event };
    standalone.push({ item, width, rows: encodeRows(events.buildStandaloneEventRows(item, width)) });
  }
}

// ── Intro rows ───────────────────────────────────────────────────────────────────────────────
const VERSIONS = ["0.1.18", "9.8.7-dev local", "", "1.0\n2", "x".repeat(80), "漢字", "\u001b[31m1.0\u001b[0m"];
const WORKSPACES = [
  "project", "/home/u/project", "/home/u/project/", "C:\\Users\\me\\proj", "C:\\Users\\me\\proj\\", "~/code/ubume", "/", "\\",
  "//", "", "   ", " a / b ", "漢字/日本語", "👩🏽‍💻", "x".repeat(120), "\u001b[31mred\u001b[0m/dir", "a\nb/c", "tab\tdir",
];
const LABELS = [
  "Example Provider", "Codex CLI", "Claude Code", "Local", "", " ", "Long provider ".repeat(10), "Prov\u001b[31mider\nnext",
  "漢字/👩🏽‍💻", "\t tabbed", "a\u2028b", "x".repeat(90),
];
const AUTH = ["Authenticated", "Not signed in", "", "API key (env)", "漢字", "x".repeat(100), "a\nb"];
const SIZES = [
  undefined, null, { columns: 12, rows: 3, gap: 2 }, { columns: 16, rows: 4, gap: 2 }, { columns: 24, rows: 6, gap: 3 },
];
const ENVS: Record<string, string>[] = [{}, {}, {}, {}, { UBUME_NO_ASCII_LOGO: "1" }, { UBUME_COMPACT_LOGO: "1" },
  { UBUME_NO_ASCII_LOGO: "0", UBUME_COMPACT_LOGO: "true" }, { UBUME_NO_ASCII_LOGO: "1", UBUME_COMPACT_LOGO: "1" }];

const optional = <T>(values: T[]) => (chance(0.3) ? undefined : pick(random, values));

function introItem(): Record<string, unknown> {
  const intro: Record<string, unknown> = {
    version: pick(random, VERSIONS),
    layoutMode: pick(random, ["compact", "regular", "expanded"]),
    authLabel: pick(random, AUTH),
    workspaceLabel: chance(0.8) ? pick(random, WORKSPACES) : hostile(random),
  };
  const set = (key: string, value: unknown) => {
    if (value !== undefined) intro[key] = value;
  };
  set("startupHeaderMode", optional(["large", "compact", "tiny"]));
  const provider = random();
  set("providerLabel", provider < 0.2 ? undefined : provider < 0.3 ? null : pick(random, LABELS));
  set("logoStyle", pick(random, [undefined, undefined, undefined, "normal", "normal", "minimal", "simple"]));
  if (intro.logoStyle === "minimal" || intro.logoStyle === "simple") {
    set("logoSize", pick(random, SIZES));
    set("middleLine", optional(["provider", "model", "provider-model", "usage", "hidden"]));
    set("modelLabel", optional([null, "gpt-5", "model ".repeat(10)]));
    set("workspacePath", optional([null, "~/project", "/very/long/".repeat(8)]));
  }
  if (chance(0.45)) {
    const style = chance(0.85) ? "normal" : pick(random, ["minimal", "simple"]);
    intro.headerLayout = header.computeResponsiveHeader({
      innerWidth: int(random, 0, 200),
      terminalRows: int(random, 1, 80),
      availableRows: int(random, 0, 40),
      metadataRows: pick(random, [0, 1, 2, 3, 4]),
      style,
      ...(chance(0.2) ? { hideLogo: true } : {}),
    });
  }
  return { key: nextKey("intro"), type: "intro", padded: chance(0.5), intro };
}

const intro: unknown[] = [];
const savedEnv = { ...process.env };
for (let i = 0; i < 1400; i += 1) {
  const item = introItem();
  const env = pick(random, ENVS);
  const widths = i < WIDTHS.length ? [WIDTHS[i]!] : [int(random, 0, 170), pick(random, [1, 2, 7, 10, 40, 47, 48, 49, 71, 72, 73, 80, 120])];
  for (const width of widths) {
    delete process.env.UBUME_NO_ASCII_LOGO;
    delete process.env.UBUME_COMPACT_LOGO;
    Object.assign(process.env, env);
    let result: Record<string, unknown>;
    try {
      result = { rows: encodeRows(events.buildIntroRows(item, width)) };
    } catch (error) {
      result = { error: (error as Error).message };
    }
    intro.push({ item, env, width, ...result });
  }
}
process.env = savedEnv;

const meta = { runtime: runtimeInfo(), runRuntime: runtime };
writeGolden("ui", "cards_events.json", { ...meta, fileScan, actionRequired, standalone });
writeGolden("ui", "cards_intro.json", { ...meta, intro });

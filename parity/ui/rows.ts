/**
 * Goldens for `ubume_ui::{theme, rows, paint}`: the palettes and tone map, both ways the
 * reference reads a color string, the span and row primitives, and the row serializer.
 */
import { int, load, oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const { THEMES, resolveThemeByName } = await load("src/ui/theme.tsx");
const { getToneColor } = await load("src/ui/timeline/TimelineRows.tsx");
const { measuredRowsToAnsi } = await load("src/ui/timeline/measuredAnsi.ts");
const rows = await load("src/ui/timeline/measure/rows.ts");
const colorize = (await import(oracle("node_modules/ink/build/colorize.js"))).default;
const chalk = (await import(oracle("node_modules/chalk/source/index.js"))).default;

const random = rng(8122026);
const chance = (probability: number) => random() < probability;

const tones = [
  "text", "dim", "muted", "accent", "info", "error", "warning", "success", "borderSubtle", "borderActive", "panel",
  "star", "provider", "model", "logoPrimary", "logoSecondary", "logoShadow",
];
const themeKeys = Object.keys(THEMES.dark);

// ── Themes and the tone map ────────────────────────────────────────────────────────────────
// A palette where every key has its own value shows which key each tone reads.
const probe = Object.fromEntries(themeKeys.map((key, index) => [key, `#0000${(index + 16).toString(16)}`]));
const toneKeys = Object.fromEntries(
  tones.map((tone) => [tone, themeKeys.find((key) => probe[key] === getToneColor(probe, tone)) ?? null]),
);

const colorStrings = [
  "#10B981", "#abc", "#ABC", "#12", "#", "#xyz", "#1234567", "#12345g", "#g12345", "# 123456", "#00ff00ff", "10B981",
  "red", "green", "yellow", "blue", "magenta", "cyan", "white", "black", "gray", "grey", "blackBright", "redBright",
  "greenBright", "yellowBright", "blueBright", "magentaBright", "cyanBright", "whiteBright", "RED", "Red", "orange",
  "transparent", "", " red", "bold", "dim", "italic", "underline", "inverse", "hidden", "strikethrough", "visible",
  "reset", "bgRed", "bgBlue", "ansi256(5)", "ansi256( 5 )", "ansi256(  5)", "ansi256(255)", "ansi256(256)",
  "ansi256(0)", "ansi256(16)", "ansi256(196)", "ansi256(244)", "ansi256(5", "ansi256()", "ansi256(-1)", "ansi256(1.5)",
  "ansi256 (5)", "ANSI256(5)", "rgb(1,2,3)", "rgb( 1, 2, 3 )", "rgb(1, 2, 3)", "rgb(1,2,3 )", "rgb(  1,2,3)",
  "rgb(1,  2,3)", "rgb(255,255,255)", "rgb(256,0,0)", "rgb(0,0,300)", "rgb(1,2)", "rgb(1,2,3,4)", "rgb(a,b,c)",
  "rgb(12,34,56", "RGB(1,2,3)", "rgb(1\t,2,3)", "rgb(1,\t2,3)", "rgb(10,200,30)", "rgb(128,128,128)", "rgba(1,2,3,1)",
  "hsl(1,2,3)", "#fff", "#000", "#F59E0B", "#808080", "#7f7f7f", "#0000ff", "#fe0101", "ansi256(7)", "ansi256(8)",
  "ansi256(15)", "ansi256(231)", "ansi256(232)", "ansi256(250)", "ansi256(21)", "ansi256(46)", "ansi256(100)",
];

/** What Ink's text coloring writes before the text at a chalk level, or how it fails. */
function inkCode(color: string, type: "foreground" | "background", level: number): string | null {
  chalk.level = level;
  try {
    const styled = colorize("X", color, type) as string;
    if (styled === "X") return null;
    const match = /^\x1b\[([\d;]*)mX/.exec(styled);
    return match ? match[1]! : `unexpected:${JSON.stringify(styled)}`;
  } catch {
    return "throws";
  }
}

const ink = colorStrings.map((color) => ({
  color,
  // A chalk property that is not a color name: the reference applies it as a text style or fails.
  chalkProperty: color !== "" && color in chalk,
  fg: [1, 2, 3].map((level) => inkCode(color, "foreground", level)),
  bg: [1, 2, 3].map((level) => inkCode(color, "background", level)),
}));

const customValues = [
  "#FF00AA", "#abc", "red", "ansi256(99)", "rgb(1,2,3)", "nonsense", "", "#12345", "#ABCDEF", "gray", null, 5, true,
];
const customThemes = Array.from({ length: 60 }, () => {
  const custom: Record<string, unknown> = {};
  for (const key of themeKeys) if (chance(0.3)) custom[key] = pick(random, customValues);
  if (chance(0.3)) custom.notAThemeKey = "#123456";
  const name = pick(random, ["custom", "custom", "custom", "dark", "ocean", "unknown-theme", ""]);
  return { name, custom: chance(0.1) ? null : custom, resolved: resolveThemeByName(name, chance(0.1) ? undefined : custom) };
}).map((entry) => ({ ...entry, resolved: resolveThemeByName(entry.name, entry.custom ?? undefined) }));

writeGolden("ui", "theme.json", { runtime: runtimeInfo(), themes: THEMES, toneKeys, ink, customThemes });

// ── Spans and rows ─────────────────────────────────────────────────────────────────────────
const words = [
  "a", "of", "the", "word", "wrapping", "supercalifragilisticexpialidocious", "漢字", "日本語のテキスト", "한국어",
  "👍", "👨‍👩‍👧‍👦", "🇿🇦", "é", "ｆｕｌｌ", "x".repeat(30), "foo-bar", "path/to/some/file.rs", "—", "…", "(ok)",
  "1.5", "ｗ", "🙂🙂🙂", "a‍b", "tab", "Ωmega", "नमस्ते", "ab", "c",
];
const gaps = [" ", " ", " ", " ", "  ", "   ", "\t", "\n", "\n\n", " \n ", "\t\n", "", "", ""];
const flag = () => (chance(0.7) ? undefined : chance(0.5));

function randomSpan(allowBreaks = true) {
  let text = "";
  const parts = int(random, 0, 5);
  for (let index = 0; index < parts; index += 1) {
    text += pick(random, words);
    const gap = pick(random, gaps);
    text += allowBreaks ? gap : gap.replace(/[\n\t]/g, " ");
  }
  if (chance(0.15)) text = ` ${text}`;
  return {
    text,
    tone: chance(0.4) ? undefined : pick(random, tones),
    bold: flag(),
    italic: flag(),
    underline: flag(),
    strikethrough: flag(),
    backgroundTone: chance(0.85) ? undefined : pick(random, tones),
  };
}
const randomSpans = (max: number, allowBreaks = true) => Array.from({ length: int(random, 0, max) }, () => randomSpan(allowBreaks));
const randomWidth = () => (chance(0.1) ? int(random, 0, 3) : int(random, 1, 60));
const frame = () => (chance(0.7) ? undefined : { id: `card-${int(random, 1, 9)}`, role: pick(random, ["top", "content", "bottom"]) });

const wrap = Array.from({ length: 2500 }, () => {
  const spans = randomSpans(7);
  const width = randomWidth();
  return { spans, width, rows: rows.__wrapStyledSpansForTests(spans, width) };
});

const pad = Array.from({ length: 1200 }, () => {
  const spans = randomSpans(5, false);
  const width = int(random, 0, 70);
  return {
    spans,
    width,
    spansWidth: rows.getSpansWidth(spans),
    padded: rows.padSpansToWidth(spans, width),
    fitted: rows.fitSpansToWidth(spans, width),
  };
});

const append = Array.from({ length: 600 }, () => {
  const spans = randomSpans(8, false);
  const target: unknown[] = [];
  for (const span of spans) rows.appendSpan(target, span);
  return { spans, merged: target };
});

const created = Array.from({ length: 900 }, (_, index) => {
  const spans = randomSpans(5, false);
  const width = int(random, 0, 70);
  const rowFrame = frame();
  return {
    key: `row-${index}`,
    spans,
    width,
    frame: rowFrame ?? null,
    row: rows.createRow(`row-${index}`, spans, width, rowFrame),
    blank: rows.createBlankRow(`blank-${index}`, width),
  };
});

const prefixed = Array.from({ length: 700 }, (_, index) => {
  const marker = chance(0.2) ? [] : [{ text: pick(random, ["• ", "1. ", "> ", "  ", "✧ ", "漢 "]), tone: pick(random, tones) }];
  const continuation = marker.length ? [{ text: " ".repeat(rows.getSpansWidth(marker)) }] : [];
  const content = randomSpans(6);
  const width = int(random, 1, 60);
  const indent = int(random, 0, 8);
  const wrapped = rows.__wrapStyledSpansForTests(content, Math.max(1, width - indent));
  return {
    key: `p-${index}`,
    marker,
    continuation,
    content,
    width,
    indent,
    prefixed: rows.buildPrefixedContentRows(`p-${index}`, marker, continuation, content, width),
    indented: rows.buildIndentedRows(`p-${index}`, wrapped, width, indent),
  };
});

const outer = Array.from({ length: 500 }, (_, index) => {
  const totalWidth = int(random, 1, 60);
  const padded = chance(0.5);
  const inner = Math.max(1, totalWidth - (padded ? 2 : 0));
  const source = Array.from({ length: int(random, 0, 4) }, (_, row) =>
    rows.createRow(`in-${index}-${row}`, randomSpans(4, false), chance(0.8) ? inner : int(random, 0, 70), frame()),
  );
  const margin = chance(0.5);
  const wrapped = rows.wrapRows(source, totalWidth, padded, `item-${index}`, margin);
  const itemRows = rows.wrapItemRows(source, totalWidth, padded, `item-${index}`);
  return {
    source,
    totalWidth,
    padded,
    keyPrefix: `item-${index}`,
    margin,
    wrapped,
    itemRows,
    snapshot: rows.rowsToSnapshot([
      { key: `item-${index}`, rows: wrapped, rowCount: wrapped.length },
      { key: `item-${index}-b`, rows: itemRows, rowCount: itemRows.length },
    ]),
  };
});

// ── The row serializer ─────────────────────────────────────────────────────────────────────
const paintThemes = [
  ...Object.keys(THEMES).map((name) => ({ name, custom: null as Record<string, unknown> | null })),
  { name: "custom", custom: { text: "red", accent: "#abc", warning: "rgb(1,2,3)", error: "#12ab34", border: "", surface: "#ABCDEF", info: null } },
];
const paint = Array.from({ length: 900 }, (_, index) => {
  const theme = pick(random, paintThemes);
  const row = rows.createRow(`paint-${index}`, randomSpans(6, false), int(random, 0, 50));
  const resolved = resolveThemeByName(theme.name, theme.custom ?? undefined);
  return {
    theme: theme.name,
    custom: theme.custom,
    row,
    ansi: [24, 8, 4, 0].map((depth) => measuredRowsToAnsi([row], resolved, depth)),
  };
});

writeGolden("ui", "rows.json", { wrap, pad, append, created, prefixed, outer, paint });

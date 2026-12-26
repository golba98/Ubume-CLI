/**
 * Goldens for `ubume-text`: widths for every Unicode scalar, grapheme units, wrapping,
 * truncation, text normalization and the JavaScript number helpers.
 */
import { int, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const text = await load("src/core/shared/text.ts");
const { default: stringWidth } = await load("node_modules/string-width/index.js");
const { default: stripAnsi } = await load("node_modules/strip-ansi/index.js");

// ─── Every scalar ────────────────────────────────────────────────────────────

const scalarRuns: [number, number, number, number][] = [];
for (let cp = 0; cp <= 0x10ffff; cp += 1) {
  if (cp >= 0xd800 && cp <= 0xdfff) continue;
  const char = String.fromCodePoint(cp);
  const a = stringWidth(char) as number;
  const b = text.getTextWidth(char) as number;
  const last = scalarRuns.at(-1);
  if (last && last[1] === cp - 1 && last[2] === a && last[3] === b) last[1] = cp;
  else scalarRuns.push([cp, cp, a, b]);
}
writeGolden("text", "scalar_width.json", { runtime: runtimeInfo(), runs: scalarRuns });

// ─── Corpus ──────────────────────────────────────────────────────────────────

const pools = {
  ascii: [
    "hello", "world", "a", "I", "The quick brown fox", "jumps over", "--flag=value", "/usr/local/bin",
    "C:\\path\\to", "foo_bar.baz", "x".repeat(30), "supercalifragilisticexpialidocious", "1,234", "~42%",
    "(High)", "Ask Ubume, run !shell, or use /command", "git commit -m", "\"quoted text\"", "{}", "0",
  ],
  space: [" ", " ", " ", "  ", "   ", "\t", " \t ", "\n", "\n", "\r\n", "\r", "\n\n", "\u00a0", "\u3000"],
  cjk: [
    "漢字", "日本語のテキスト", "한국어", "中文测试", "ｶﾞ", "ﾊﾟ", "ｰ", "Ａ", "ｱｲｳ", "こんにちは世界", "가각",
    "\u1100\u1161\u11A8", "ᄀ", "ㄱ",
  ],
  emoji: [
    "😀", "❤️", "❤", "👍🏽", "👍", "👨‍👩‍👧‍👦", "🏳️‍🌈", "🏳️‍⚧️", "🏴‍☠️", "🇿🇦", "🇺🇸", "🇦🇦", "🇺",
    "🇿🇦🇺", "1️⃣", "1⃣", "#️⃣", "*⃣", "9️⃣", "🏴󠁧󠁢󠁥󠁮󠁧󠁿", "🏴󠁧󠁢󠁳󠁣󠁴󠁿", "🏴󠁵󠁳󠁣󠁡󠁿", "👩🏻‍❤️‍💋‍👨🏼", "🧑‍🦰", "🐻‍❄️",
    "👁️‍🗨️", "🙂‍↔️", "⛓️‍💥", "🚶‍➡️", "🧑‍🤝‍🧑", "👨‍⚕️", "👩🏾‍💻", "❤️‍🔥", "☺", "☺️", "©", "©️", "™️", "™",
    "☀", "☀︎", "⌚", "⌛", "⏩", "🀄", "🅰", "🅰️", "🈁", "🧑🏿", "🏻", "👍🏽🏽", "😀\u0301", "👨‍", "‍👩",
    "🫩", "🪾", "🫟",
  ],
  glyph: [
    "✦", "✧", "❯", "›", "•", "…", "⋯", "✓", "✕", "⚡", "⚠", "✔", "◉", "◎", "○", "●", "▾", "▸", "☑",
    "☐", "↳", "⠋", "⠙", "·", "—", "–", "‘’", "“”", "→", "←", "≥", "×", "°", "±", "§", "¶",
  ],
  box: [
    "─", "│", "╭", "╮", "╰", "╯", "┌", "┐", "└", "┘", "█", "▀", "▄", "▌", "⟦", "⟧", "╗", "═", "║",
    "╭──", "──╮", "██╗", "╚═╝", "▟", "░",
  ],
  mark: [
    "e\u0301", "a\u0308\u0304", "\u0301", "क्ष", "क्\u200dष", "नमस्ते", "ก็", "กำ", "สวัสดี", "\u0600a",
    "ا\u064B", "עִבְרִית", "Z͑ͫ̓", "o\u20dd", "\u0d15\u0d4d\u200d", "ြ", "ကြ",
  ],
  invisible: [
    "\u200b", "\u200d", "\ufeff", "\u2060", "\u00ad", "\u2063\ufe00\u2063", "\u2063\ufe03\ufe09\u2063",
    "\u2063", "\ufe0f", "\ufe0e", "\x00", "\x07", "\x7f", "\u0085", "\u061c", "\u202e", "\u{e0001}",
    "\u{e0061}",
  ],
  ansi: [
    "\x1b[31m", "\x1b[0m", "\x1b[38;2;1;2;3m", "\x1b[1;4m", "\x1b]0;title\x07", "\x1b]8;;http://x\x1b\\",
    "\x1b]2;no terminator", "\x1b[K", "\x1b[?2026h", "\x1b", "\x1b[", "\x9b31m", "\x1b(B", "\x1b[2J\x1b[3J\x1b[H",
    "\x1b[38:5:196m", "\x1bM", "\x1b[12345m", "\x1b]", "\x9c",
  ],
} as const;

const plainPools = ["ascii", "ascii", "ascii", "space", "space", "cjk", "emoji", "glyph", "box", "mark"] as const;
const allPools = [...plainPools, "invisible", "ansi"] as const;

function build(random: () => number, names: readonly (keyof typeof pools)[], maxPieces: number): string {
  let out = "";
  for (let n = int(random, 1, maxPieces); n > 0; n -= 1) out += pick(random, pools[pick(random, names)]);
  return out;
}

const corpus = new Set<string>([""]);
for (const pool of Object.values(pools)) for (const piece of pool) corpus.add(piece);
{
  const random = rng(0x55b0_0e01);
  while (corpus.size < 2600) corpus.add(build(random, allPools, 10));
}
const strings = [...corpus];

writeGolden(
  "text",
  "units.json",
  strings.map((value) => ({
    text: value,
    width: text.getTextWidth(value),
    stringWidth: stringWidth(value),
    stripped: stripAnsi(value),
    units: text.getTextUnits(value).map((unit: { text: string; start: number; end: number; width: number }) => [
      unit.text,
      unit.start,
      unit.end,
      unit.width,
    ]),
  })),
);

// ─── Wrapping and truncation ─────────────────────────────────────────────────

const wrapTexts: string[] = [];
{
  const random = rng(0x55b0_0e02);
  const seen = new Set<string>(["", " ", "\n", "a", "a b", "  leading", "trailing  ", "a\n\nb", "x".repeat(50)]);
  while (seen.size < 420) seen.add(build(random, plainPools, 14));
  wrapTexts.push(...seen);
}
const breakCode = { soft: 0, hard: 1, end: 2 } as const;
const wrapWidths = [1, 2, 3, 5, 8, 13, 20, 40, 80];
writeGolden(
  "text",
  "wrap.json",
  wrapTexts.map((value) => ({
    text: value,
    rows: wrapWidths.flatMap((width) =>
      [undefined, Math.max(1, width - 2), width + 5].map((first) => ({
        width,
        first: first ?? null,
        rows: text
          .wrapTextRows(value, width, first)
          .map((row: { text: string; start: number; end: number; breakType: keyof typeof breakCode }) => [
            row.text,
            row.start,
            row.end,
            breakCode[row.breakType],
          ]),
      })),
    ),
    command: [0, 2, 3, 4, 5, 10, 20, 40].map((width) => [width, text.wrapCommandText(value, width)]),
    clamp: [0, 1, 2, 3, 5, 10, 20, 60].map((width) => [width, text.clampVisualText(value, width)]),
    split: [0, 1, 2, 3, 5, 10, 25].map((column) => {
      const part = text.splitTextAtColumn(value, column);
      return [column, part.before, part.current, part.after];
    }),
  })),
);

// ─── Normalization helpers ───────────────────────────────────────────────────

// A JavaScript slice can cut a surrogate pair and keep one half. Rust strings cannot hold a lone
// surrogate, so the port drops it; the goldens record the output with lone surrogates removed.
const dropLoneSurrogates = (value: string) =>
  value.replace(/[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/g, "");

const miscTexts: string[] = [];
{
  const random = rng(0x55b0_0e03);
  const seen = new Set<string>(["", "   ", "short", "😀".repeat(40), "a😀".repeat(40), "\u2063\ufe00\u2063x"]);
  while (seen.size < 300) seen.add(build(random, allPools, 16));
  miscTexts.push(...seen);
}
writeGolden(
  "text",
  "normalize.json",
  miscTexts.map((value) => ({
    text: value,
    lineBreaks: text.normalizeLineBreaks(value),
    stripIds: text.stripAttachmentIds(value),
    titles: [72, 10, 4, 3, 1].map((max) => [max, dropLoneSurrogates(text.titleFromText(value, max))]),
    clamps: [0, 1, 5, 40, 1000].map((max) => [max, dropLoneSurrogates(text.clampText(value, max))]),
  })),
);

// ─── JavaScript number semantics ─────────────────────────────────────────────

const numbers: number[] = [
  0, -0, 0.5, -0.5, 1.5, 2.5, -1.5, -2.5, 1.25, 1.35, 1.005, 1.45, 8.345, -1.25, 0.05, 0.15, 0.25, 0.35,
  0.045, 0.055, 999.95, 59.95, 0.000001, 1e-7, 123456.789, 1e21, 1.5e21, 1e20, 123456789012345680000,
  0.1, 0.2, 0.3, 0.7, 4.35, 4.345, 1000, 999.999, 1234.5675, 0.49999999999999994, 2 ** 53, 2 ** 53 + 2,
  1 / 3, 2 / 3, 5e-324, 1.7976931348623157e308, 12, 850, 999, 1000.4, 4200, 60000, 3599999, 0.0005,
  -0.0004, -0.04, 7.5, 6.5, 100.5, 1e6, 1.25e6, 999999, 1000000, 1049999, 1050000, 200000,
];
{
  const random = rng(0x55b0_0e04);
  for (let n = 0; n < 400; n += 1) {
    const magnitude = 10 ** int(random, -8, 12);
    const value = (random() - 0.3) * magnitude;
    numbers.push(value, Math.round(value * 100) / 100, Math.round(value * 20) / 20);
  }
}
writeGolden(
  "text",
  "numbers.json",
  numbers.map((value) => ({
    // A string keeps -0 and avoids any JSON number round trip.
    bits: new BigUint64Array(new Float64Array([value]).buffer)[0]?.toString(),
    string: String(value),
    fixed: [0, 1, 2, 3].map((digits) => value.toFixed(digits)),
    round: String(Math.round(value)),
    roundIsNegativeZero: Object.is(Math.round(value), -0),
    enUs: value.toLocaleString("en-US"),
    duration: text.formatDuration(value),
  })),
);

// ─── localeCompare ───────────────────────────────────────────────────────────
// Bun's default locale is always en-US, whatever LANG or the macOS region say, so one collation
// covers every `localeCompare` call in the reference.

if (new Intl.Collator().resolvedOptions().locale !== "en-US")
  throw new Error("the reference runtime's default collation is no longer en-US");

const collationPool: string[] = [
  "", " ", "a", "A", "b", "B", "z", "Z", "a b", "ab", "a-b", "a_b", "a.b", "a/b", "a\\b", "a10", "a9", "a09",
  "README.md", "readme.md", "Readme.MD", ".gitignore", ".env", "_private", "-dash", "Makefile", "makefile",
  "src/app/App.tsx", "src/app/app.test.tsx", "src/App.tsx", "src/ui/layout.ts", "src/ui/Layout.ts",
  "src/ui/layout.test.ts", "src/core/shared/text.ts", "docs/README.md", "Cargo.toml", "Cargo.lock",
  "package.json", "package-lock.json", "bun.lock", "node_modules/a/index.js", "a/b/c", "a/b", "a/B/c",
  "file 1.txt", "file 10.txt", "file 2.txt", "file-1.txt", "file_1.txt", "file1.txt", "File1.txt",
  "2026-12-08T13:05:09.000Z", "2026-12-08T13:05:09Z", "2026-12-08T13:05:09.123Z", "2026-12-08T13:05:10.000Z",
  "2026-12-07T23:59:59.999Z", "2026-12-08T15:05:09+02:00", "2026-12-08 13:05:09", "2025-01-01T00:00:00.000Z",
  "2026-12-08T13:05:09.000000Z", "1765199109", "1765199109000",
  "0b6e7c1e-8f1d-4c56-9a57-3f6f3d6c2a10", "0B6E7C1E-8F1D-4C56-9A57-3F6F3D6C2A10",
  "a3f1c2d4-0000-4000-8000-000000000000", "ffffffff-ffff-4fff-bfff-ffffffffffff", "rollout-2026-12-08T13-05-09-abc",
  "openai:abc", "anthropic:abc", "google:abc", "mistral:abc", "local:abc", "openai:ABC", "openai/abc",
  "devstral-medium-latest", "devstral-small-latest", "mistral-large-2411", "mistral-large-latest",
  "codestral-2508", "codestral-latest", "gpt-5.5", "gpt-5.5-codex", "gpt-5", "GPT-5", "claude-opus-5-5",
  "claude-sonnet-5-5", "claude-haiku-5-5", "claude-fable-5-2", "gemini-3-pro", "qwen3-coder:30b", "qwen3-coder",
  "é", "e", "f", "E", "É", "é", "ß", "ss", "ø", "o", "p", "ñ", "n", "ü", "u", "æ", "ae", "ǆ", "ﬁ", "fi",
  "漢字", "日本語", "한국어", "中文", "ｱ", "ア", "あ", "😀", "👍", "✓", "•", "─", "…", "'", "\"", "(", ")", "[", "]",
  "#", "$", "%", "&", "*", "+", ",", ":", ";", "<", "=", ">", "?", "@", "^", "`", "{", "|", "}", "~", "!",
  "0", "1", "2", "9", "10", "１", "①", "²", " ", "\t", "\n", "​", "­", "a​b", "a­b",
  "co-op", "coop", "co op", "CO-OP", "résumé", "resume", "Resume", "RESUME", "naïve", "naive",
];
{
  const random = rng(0x55b0_0e05);
  const parts = ["src", "app", "ui", "core", "test", "Index", "index", "a", "B", "10", "9", "_x", "-y", ".z", "é", "Z"];
  const joins = ["/", "/", "-", "_", ".", " ", ""];
  for (let n = 0; n < 500; n += 1) {
    let value = "";
    for (let k = int(random, 1, 5); k > 0; k -= 1) value += pick(random, parts) + (k > 1 ? pick(random, joins) : "");
    collationPool.push(value);
  }
}
{
  const random = rng(0x55b0_0e06);
  const pairs: [string, string, number][] = [];
  for (let n = 0; n < 30000; n += 1) {
    const left = pick(random, collationPool);
    const right = pick(random, collationPool);
    pairs.push([left, right, Math.sign(left.localeCompare(right))]);
  }
  writeGolden("text", "collate.json", pairs);
}

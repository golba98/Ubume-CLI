/**
 * Goldens for `ubume_text::ansi`: wrap-ansi, slice-ansi, cli-truncate and widest-line, run on
 * styled strings shaped like the ones Ink builds from nested `<Text>` nodes.
 */
import { int, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const { default: wrapAnsi } = await load("node_modules/wrap-ansi/index.js");
const { default: sliceAnsi } = await load("node_modules/slice-ansi/index.js");
const { default: cliTruncate } = await load("node_modules/cli-truncate/index.js");
const { default: widestLine } = await load("node_modules/widest-line/index.js");
const { default: stringWidth } = await load("node_modules/string-width/index.js");

const words = [
  "hello", "world", "a", "I", "The quick brown fox", "jumps over the lazy dog", "--flag=value",
  "/usr/local/bin/ubume", "foo_bar.baz", "x".repeat(30), "supercalifragilisticexpialidocious", "1,234",
  "(High)", "Ask Ubume, run !shell, or use /command", "git commit -m", "0 / 200K", "~42%", "fixture-model",
  "Esc to cancel", "Enter to confirm", "  indented", "trailing  ", "a b c d e f g", "Select a model",
] as const;
const spaces = [" ", " ", " ", " ", "  ", "   ", "\t", "\n", "\n", "\r\n", " ", "　"] as const;
const wide = [
  "漢字", "日本語のテキスト", "한국어", "ｶﾞ", "Ａ", "こんにちは世界", "😀", "❤️", "❤", "👍🏽",
  "👨‍👩‍👧‍👦", "🇿🇦", "1️⃣", "☀", "☀️", "⌚", "🏳️‍🌈",
] as const;
const glyphs = [
  "✦", "❯", "›", "•", "…", "✓", "✕", "⚠", "●", "○", "▸", "↳", "─", "│", "╭", "╮", "╰", "╯", "█", "⟦", "⟧", "→",
] as const;
const marks = [
  "é", "́", "क्‍ष", "ก็", "​", "‍", "️", "Å", "각",
  "Å", "ﬁ", "ȫ",
] as const;

// Open/close pairs as chalk emits them, plus the named colors Ink maps to SGR 31/33/90.
const pairs: readonly (readonly [string, string])[] = [
  ["\x1b[38;2;125;207;255m", "\x1b[39m"],
  ["\x1b[38;2;17;17;27m", "\x1b[39m"],
  ["\x1b[48;2;30;30;46m", "\x1b[49m"],
  ["\x1b[38;5;196m", "\x1b[39m"],
  ["\x1b[48;5;236m", "\x1b[49m"],
  ["\x1b[31m", "\x1b[39m"],
  ["\x1b[33m", "\x1b[39m"],
  ["\x1b[90m", "\x1b[39m"],
  ["\x1b[1m", "\x1b[22m"],
  ["\x1b[2m", "\x1b[22m"],
  ["\x1b[3m", "\x1b[23m"],
  ["\x1b[4m", "\x1b[24m"],
  ["\x1b[9m", "\x1b[29m"],
  ["\x1b[7m", "\x1b[27m"],
  ["\x1b[1;4;31m", "\x1b[0m"],
  ["\x1b[38;2;1;2;3;1m", "\x1b[m"],
  ["\x1b]8;;https://example.com/a\x07", "\x1b]8;;\x07"],
  ["\x1b]8;;https://example.com/b\x1b\\", "\x1b]8;;\x1b\\"],
];
// Sequences the libraries must pass through or tolerate.
const loose = [
  "\x1b[0m", "\x1b[39m", "\x1b[22m", "\x1b[K", "\x1b[2J", "\x1b[?25l", "\x1b]0;title\x07", "\x1b", "\x1b[",
  "\x9b31m", "\x9b0m", "\x1b[38:5:196m", "\x1b[58;5;4m", "\x1b[59m", "\x1b[53m", "\x1b[55m", "\x1b[38;5m",
  "\x1b[38;2;1;2m", "\x1b[;m", "\x1b[01;031m", "\x1bPq\x1b\\", "\x9d8;;https://c1\x9c", "\x9d8;;\x9c", "\x9c",
  "\x1b\\", "\x1b]8;id=1;https://example.com/c\x07", "\x1b]8;;unterminated",
] as const;

type Random = () => number;

function plain(random: Random, pieces: number): string {
  let out = "";
  for (let n = 0; n < pieces; n += 1) {
    const roll = random();
    if (roll < 0.5) out += pick(random, words);
    else if (roll < 0.74) out += pick(random, spaces);
    else if (roll < 0.86) out += pick(random, wide);
    else if (roll < 0.94) out += pick(random, glyphs);
    else out += pick(random, marks);
  }
  return out;
}

/** Nested spans, the way chalk-colored nested `<Text>` nodes concatenate. */
function styled(random: Random, depth: number): string {
  let out = "";
  for (let n = int(random, 1, 4); n > 0; n -= 1) {
    const roll = random();
    if (roll < 0.45 || depth >= 3) out += plain(random, int(random, 1, 4));
    else if (roll < 0.92) {
      const [open, close] = pick(random, pairs);
      out += open + styled(random, depth + 1) + close;
    } else out += pick(random, loose);
  }
  return out;
}

const corpus = new Set<string>(["", " ", "a", "\n", "a b", "\x1b[31mred\x1b[39m", "\x1b[1mbold text here\x1b[22m"]);
// An escape directly before a combining mark: the mark attaches to the escape's final byte.
corpus.add("e\x1b[31ḿx\x1b[39m");
corpus.add("\x1b[31ḿabc def\x1b[39m");
corpus.add("ab\x1b[1m️cd\x1b[22m ef");
corpus.add("👍\x1b[31m🏽 ok\x1b[39m");
{
  const random = rng(0x55b0_0e11);
  // Short strings keep the golden small; wrapping behavior does not depend on length.
  const add = (value: string) => {
    if (value.length <= 220) corpus.add(value);
  };
  while (corpus.size < 350) add(plain(random, int(random, 1, 10)));
  while (corpus.size < 1100) add(styled(random, 0));
}
const strings = [...corpus];

const wrapModes = [
  { trim: false, hard: true },
  { trim: false, hard: true, wordWrap: false },
  {},
  { hard: true },
  { wordWrap: false },
  { trim: false },
] as const;
const modeKey = (mode: { trim?: boolean; hard?: boolean; wordWrap?: boolean }) => [
  mode.trim !== false,
  mode.hard === true,
  mode.wordWrap !== false,
];

const columnChoices = [0, 1, 2, 3, 4, 5, 7, 8, 10, 13, 16, 20, 24, 30, 40, 58, 80, 120];

writeGolden("text", "ansi.json", {
  runtime: runtimeInfo(),
  modes: wrapModes.map(modeKey),
  cases: strings.map((value, caseIndex) => {
    const random = rng(0x55b0_0e12 + caseIndex);
    const width = stringWidth(value) as number;
    const columns = new Set<number>([pick(random, columnChoices), pick(random, columnChoices), int(random, 1, 12)]);
    const slices: [number, number | null, string][] = [];
    for (let n = 0; n < 5; n += 1) {
      const start = int(random, 0, Math.max(1, width + 1));
      const end = random() < 0.15 ? null : start + int(random, 0, Math.max(2, width));
      slices.push([start, end, sliceAnsi(value, start, end ?? undefined)]);
    }
    // cli-truncate is only ever given one line by Ink, but it accepts any string.
    const truncateColumns = new Set<number>([0, 1, 2, int(random, 3, 9), int(random, 10, 40), Math.max(0, width - 1)]);
    return {
      text: value,
      widest: widestLine(value),
      // Every case runs Ink's two modes; the first column also runs the library's other modes.
      wraps: [...columns].map((cols, index) => [
        cols,
        wrapModes.slice(0, index === 0 ? wrapModes.length : 2).map((mode) => wrapAnsi(value, cols, mode)),
      ]),
      slices,
      truncates: [...truncateColumns].map((cols) => [
        cols,
        cliTruncate(value, cols, { position: "start" }),
        cliTruncate(value, cols, { position: "middle" }),
        cliTruncate(value, cols, { position: "end" }),
      ]),
    };
  }),
});

/** Goldens for `ubume_text::sanitize`: the terminal sanitizer over hostile and ordinary text. */
import { int, load, pick, rng, writeGolden } from "../lib.ts";

const sanitize = await load("src/core/terminal/terminalSanitize.ts");
const random = rng(20261208);

const pieces = [
  "plain", "two words", "漢字", "👍", "tab\there", "\t", "\t\t", "\r\n", "\n", "\r", "\n\n", " ", "  trailing  ",
  "\x1b[31m", "\x1b[0m", "\x1b[1;38;2;1;2;3m", "\x1b[2J", "\x1b[H", "\x1b[?25l", "\x1b[?1049h", "\x1b[10;20H", "\x1b[K",
  "\x1b[", "\x1b[31", "\x1b[ q", "\x1b[>1u", "\x1b[=5;1u", "\x1b[!p", "\x1b]0;title\x07", "\x1b]8;;https://x.test\x1b\\",
  "\x1b]0;unterminated", "\x1b]52;c;AAAA\x07", "\x1b]\x07", "\x1bPq#0;2;0;0;0\x1b\\", "\x1b_Gf=100;AAAA\x1b\\",
  "\x1b^private\x1b\\", "\x1bXstring\x1b\\", "\x1bPunterminated", "\x1bM", "\x1b7", "\x1b8", "\x1bc", "\x1b=", "\x1b>",
  "\x1b\\", "\x1b]", "\x1b[[", "\x1b", "\x1b\x1b[31m", "\x9b31m", "\x9d0;t\x9c", "\x80", "\x85", "\x9f", "\xa0", "\x00",
  "\x07", "\x08", "\x0b", "\x0c", "\x0e", "\x1f", "\x7f", "\x1a", "é", "é", "​", "﻿", " ", "x\x1b[1my\x1b[0mz",
  "\x1b]0;a\x1b[31mb\x07", "\x1bP\n\nmulti\nline\x1b\\", "\x1b[38;5;196mred\x1b[39m", "\x1b(B", "\x1b#8", "\x1b[1;2;3;4;5;6;7;8;9m",
];
const text = (max: number) => Array.from({ length: int(random, 0, max) }, () => pick(random, pieces)).join("");
const options = [undefined, {}, { preserveTabs: true }, { preserveTabs: false, tabSize: 4 }, { tabSize: 0 }, { tabSize: 1 }, { preserveTabs: true, tabSize: 8 }, { tabSize: 3 }];

// Hardening cases are appended after the seeded corpus so the seeded cases do not shift.
const hardening = [
  "safe\u202Eevil\u2066test\u200F", "\u061c", "\u200e", "\u200f", "\u202a\u202b\u202c\u202d\u202e", "\u2066\u2067\u2068\u2069",
  "a\u2065b\u202fc\u200bd\u2060e", "\x1bPa\x1bb\x1b\\c", "\x1bPabc\nd\x1b\\e", "\x1b_x\x1b[31my\x1b\\z", "\x1bP\x1bP\x1b\\tail",
  "\x1bP".repeat(2000) + "tail", "\x1bPunterminated " + "x".repeat(5000), "\u202e\x1b[31m\u200f\x1b]0;t\x07\u2066",
];
const singles = [...pieces, "", ...Array.from({ length: 3500 }, () => text(9)), ...hardening];
writeGolden("text", "sanitize.json", {
  output: singles.map((raw) => ({
    raw,
    cases: options.map((option) => ({
      preserveTabs: option?.preserveTabs ?? false,
      tabSize: option?.tabSize ?? 2,
      out: sanitize.sanitizeTerminalOutput(raw, option),
    })),
    chunk: sanitize.sanitizeTerminalStreamChunk(raw),
    input: sanitize.sanitizeTerminalInput(raw),
  })),
  lines: Array.from({ length: 400 }, () => {
    const lines = Array.from({ length: int(random, 0, 6) }, () => text(5));
    return { lines, out: sanitize.sanitizeTerminalLines(lines) };
  }),
});

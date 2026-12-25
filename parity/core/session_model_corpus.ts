/**
 * Shared text corpus for the session-model parity scripts: ordinary, empty, padded, multi-line,
 * wide, combining, emoji and control-character strings. Strings never hold lone surrogates,
 * because a Rust string cannot; cuts the reference makes inside a surrogate pair are what the
 * goldens exercise instead.
 */
import { int, pick } from "../lib.ts";

export const TEXTS: string[] = [
  "",
  " ",
  "   ",
  "hello",
  "Build a hello world script",
  "  padded  ",
  "line one\nline two",
  "\nleading newline",
  "trailing newline\n",
  "crlf\r\nline",
  "tab\there",
  "\t\t",
  "emoji 😀🎉 party",
  "😀",
  "👨‍👩‍👧 family",
  "wide 漢字テスト",
  "combining e\u0301 and a\u0308",
  "\u001b[31mred\u001b[0m text",
  "\u001b]0;title\u0007after",
  "bell\u0007 and nul\u0000",
  "c1 \u0085 \u009b controls",
  "nbsp\u00a0and\u2028separator",
  "\ufeffbom start",
  "ideographic\u3000space",
  "x".repeat(79),
  "x".repeat(80),
  "x".repeat(81),
  `${"y".repeat(78)}😀tail`,
  `${"y".repeat(77)} 😀tail`,
  `${"z".repeat(198)}😀😀`,
  `${"w".repeat(197)} 😀 more`,
  "a".repeat(300),
  "multi\n\nparagraph\n\n\ntext",
  "   \n\t  \n",
  "C:\\Workspace\\.ubume\\last-plan.md",
  "/tmp/plan file.md",
];

export function text(random: () => number): string {
  const roll = random();
  if (roll < 0.7) return pick(random, TEXTS);
  if (roll < 0.85) return pick(random, TEXTS) + pick(random, TEXTS);
  const pieces = ["a", " ", "\n", "😀", "漢", "e\u0301", "\t", "\u001b[1m", "-", "x", "\r\n", "\u00a0"];
  return Array.from({ length: int(random, 0, 120) }, () => pick(random, pieces)).join("");
}

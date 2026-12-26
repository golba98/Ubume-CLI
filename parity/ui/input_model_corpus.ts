/**
 * Shared corpus for the `input_model_*` parity scripts: hostile text fragments for the composer's
 * editing model, and a guard that every dumped string is well-formed Unicode (Rust strings
 * cannot hold a lone surrogate, so a corpus that produced one would not be replayable).
 */
import { int, pick } from "../lib.ts";

/** Seed for the paste-id counter: `Date.now()` is pinned to this before the reference loads. */
export const PINNED_NOW = 1_765_000_000_000;

/** Pins `Date.now()` so `pastedContent.ts` seeds its id counter deterministically. */
export function pinClock(): void {
  Date.now = () => PINNED_NOW;
}

export const FRAGMENTS = [
  "a", "b", "z", "Q", "0", "7", "_", "-", ".", ",", "/", "\\", "@", "#", "[", "]", "(", ")", "'", '"',
  " ", " ", " ", "  ", "\t", "\n", "\n", "\r\n", "\r", "\n\n",
  "hello", "world", "git", "status", "foo_bar", "x1", "3.14", "don't", "e-mail", "path/to/file.ts",
  "é", "é", "ño", "à́̂", "Å", "ß", "ẞ", "İ", "ı", "Σ", "ΣΑΣ", "σς", "ǅ", "Ⅻ", "²", "½",
  "字", "漢字", "日本語", "한국어", "ｱ", "ﾊﾟ", "Ａ", "ไทย", "العربية", "עברית", "٣", "१२", "߁",
  "😀", "🚀", "👍🏽", "👩‍💻", "👨‍👩‍👧", "🇯🇵", "❤️", "1️⃣", "☺", "✓", "→", "─", "│", "⟦", "⟧", "©",
  "​", "‍", "⁣", "️", "︁", " ", "　", "﻿", " ", "\u0085", "­",
  "\u{10eeee}", "\u{1d11e}", "𝔘", "𝟘", "\u{20000}", "\u{e0041}",
  "\x1b[31m", "\x1b[0m", "\x1b]0;title\x07", "\x07", "\x08", "\x7f", "\x00", "\x1b", "\u009b",
  "[<0;26;24M", "\x1b[<64;83;19m", "[<0;1;2", "[200~", "[201~",
  "[Pasted Content 1,000 chars]", "[Pasted Content 22,703 chars]⁣︁︂⁣", "[Image: a.png]",
  "[Image: clipboard-image.png]⁣︀⁣", "[File: src/a.ts]⁣︉︃⁣", "[File: x]",
  "[Image: ]", "[Pasted Content  chars]", "[File: a\nb]", "⁣︀⁣",
  "/model", "/mo", "/provider", "/help", "/usage", "/pref", "/", "@src", "@", "@sr/a",
];

/** A random string of `count` fragments. */
export function randomText(random: () => number, count: number, fragments = FRAGMENTS): string {
  let text = "";
  for (let index = 0; index < count; index += 1) text += pick(random, fragments);
  return text;
}

/** UTF-16 offsets that start a code point (plus the end), so slicing never splits a pair. */
export function alignedOffsets(text: string): number[] {
  const offsets = [0];
  for (const char of text) offsets.push(offsets.at(-1)! + char.length);
  return offsets;
}

/** Every UTF-16 offset from 0 to the end, including ones inside surrogate pairs. */
export function allOffsets(text: string): number[] {
  return Array.from({ length: text.length + 1 }, (_, index) => index);
}

export function randomAligned(random: () => number, text: string): number {
  return pick(random, alignedOffsets(text));
}

export { int, pick };

/** Throws when any string inside `data` holds a lone surrogate. */
export function assertWellFormed(data: unknown, path = "$"): void {
  if (typeof data === "string") {
    if (!data.isWellFormed()) throw new Error(`lone surrogate at ${path}: ${JSON.stringify(data)}`);
  } else if (Array.isArray(data)) {
    data.forEach((item, index) => assertWellFormed(item, `${path}[${index}]`));
  } else if (data && typeof data === "object") {
    for (const [key, value] of Object.entries(data)) assertWellFormed(value, `${path}.${key}`);
  }
}

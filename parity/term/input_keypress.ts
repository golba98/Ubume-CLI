/**
 * Goldens for `ubume_term::input::keypress` and `ubume_term::input::use_input`: Ink's
 * `parseKeypress` result and the `(input, key)` pair `useInput` hands a handler, for single
 * input strings. Also the lower-case table the kitty key names depend on.
 *
 * Run: bun parity/term/input_keypress.ts
 */
import { int, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { compactInput, ESC, parseKeypress, vocabItem } from "./input_vocab.ts";

const random = rng(20261208);
const inputs = new Set<string>();

for (let code = 0; code < 0x80; code += 1) {
  inputs.add(String.fromCharCode(code));
  inputs.add(ESC + String.fromCharCode(code));
  inputs.add(ESC + ESC + String.fromCharCode(code));
}
for (const extra of ["", "é", "😀", "中", "ab", "AB", "Ab", "1a", "\r\n", `${ESC}é`, `${ESC}😀`, `${ESC}${ESC}${ESC}[A`, `${ESC}${ESC}${ESC}`, "ÿ", "\u0080", "\u009b", "İ", "Σ"]) {
  inputs.add(extra);
}
// Every final byte after CSI and SS3, with and without parameters.
for (let code = 0x20; code < 0x7f; code += 1) {
  const final = String.fromCharCode(code);
  inputs.add(`${ESC}[${final}`);
  inputs.add(`${ESC}O${final}`);
  inputs.add(`${ESC}N${final}`);
  inputs.add(`${ESC}[1;5${final}`);
  inputs.add(`${ESC}[3;2${final}`);
  inputs.add(`${ESC}[[${final}`);
  inputs.add(`${ESC}[97;5${final}`);
}
// Numeric edge cases in modifiers and codepoints.
for (const digits of ["0", "1", "2", "9", "10", "11", "16", "17", "33", "65", "129", "4294967296", "4294967297", "2147483648", "9007199254740993", "18446744073709551617", "123456789012345678901234567890", "9".repeat(400)]) {
  inputs.add(`${ESC}[1;${digits}A`);
  inputs.add(`${ESC}[${digits}~`);
  inputs.add(`${ESC}[5;${digits}~`);
  inputs.add(`${ESC}[${digits}A`);
  inputs.add(`${ESC}[${digits}u`);
  inputs.add(`${ESC}[97;${digits}u`);
  inputs.add(`${ESC}[97;5:${digits}u`);
  inputs.add(`${ESC}[97;1;${digits}u`);
  inputs.add(`${ESC}[1;${digits}:2A`);
  inputs.add(`${ESC}[3;5:${digits}~`);
}
for (let i = 0; i < 9000; i += 1) {
  const item = vocabItem(random);
  if (typeof item === "string") inputs.add(item);
  else inputs.add(Buffer.from(item).toString("utf8"));
}
// Random concatenations, as a paste or a coalesced chunk would deliver them.
for (let i = 0; i < 1500; i += 1) {
  const parts: string[] = [];
  for (let j = int(random, 2, 4); j > 0; j -= 1) {
    const item = vocabItem(random);
    parts.push(typeof item === "string" ? item : Buffer.from(item).toString("utf8"));
  }
  inputs.add(parts.join(""));
}
for (let i = 0; i < 300; i += 1) {
  inputs.add(`${ESC}[${int(random, 0, 0x10ffff)};${int(random, 1, 256)}u`);
  inputs.add(`${ESC}[${pick(random, ["1", "2", "3", "5", "6", "15", "24"])};${int(random, 1, 64)}:${int(random, 0, 4)}${pick(random, ["A", "~", "P", "H", "z"])}`);
}

const cases = [...inputs].map((input) => ({ input, keypress: parseKeypress(input), handler: compactInput(input) }));

// The lower-case mapping JS applies to one code point, wherever it changes the text.
const lower: [number, string][] = [];
for (let cp = 0; cp <= 0x10ffff; cp += 1) {
  if (cp >= 0xd800 && cp <= 0xdfff) continue;
  const text = String.fromCodePoint(cp);
  const mapped = text.toLowerCase();
  if (mapped !== text) lower.push([cp, mapped]);
}

writeGolden("term", "input_keypress.json", { runtime: runtimeInfo(), cases, lower });

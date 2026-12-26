/**
 * Goldens for `ubume_json::parse` and `ubume_json::validate`: what the reference runtime's
 * `JSON.parse` (JavaScriptCore, as Bun runs it) returns or throws for a large seeded corpus.
 *
 * Each case records the source and either the value (as `JSON.stringify` writes it, plus the
 * keys of every object in document pre-order, so a reordering cannot hide) or the
 * `SyntaxError` message.
 *
 * Three facts of the value model are applied here, as the port documents them:
 * - A string holding a surrogate without its partner cannot be a Rust string. Sources that
 *   would hold one are left out of the corpus (cutting or editing a document is done per code
 *   point, not per UTF-16 unit). Where an escape in a value encodes one, the half is removed
 *   from the recorded value (DIVERGENCES.md, entry 4); a case whose object keys would hold one
 *   is left out. Where a message quotes half a character, the half is recorded as U+FFFD
 *   (`toWellFormed`), which is how it reaches the screen.
 * - A value holding a number JavaScript reads as Infinity, or nested deeper than the port's
 *   limit, is recorded as JavaScript reads it, with `inf` or `depth` set; the replay expects
 *   the port's own refusal for those and checks that `validate` accepts them.
 *
 * Run: bun parity/json/json_exact_corpus.ts
 */
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { int, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

type Random = () => number;

// ─── Recording ───────────────────────────────────────────────────────────────

/** `v`: value text; `k`: keys of each object in pre-order; `e`: message. */
type Result = { v: string; k?: string[][]; inf?: true; depth?: number } | { e: string };

const LONE = /[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/g;
let skippedKeys = 0;

class LoneKey extends Error {}

/** The value with lone surrogates removed from strings, as the port holds it. */
function clean(value: unknown, keys: string[][], facts: { inf: boolean }): unknown {
  if (typeof value === "string") return value.replace(LONE, "");
  if (typeof value === "number") {
    if (!Number.isFinite(value)) facts.inf = true;
    return value;
  }
  if (Array.isArray(value)) return value.map((item) => clean(item, keys, facts));
  if (value !== null && typeof value === "object") {
    const own = Object.keys(value);
    if (own.some((key) => !key.isWellFormed())) throw new LoneKey();
    keys.push(own);
    const out: Record<string, unknown> = {};
    for (const key of own) {
      // defineProperty, so that `__proto__` becomes an own key as JSON.parse made it.
      const item = clean((value as Record<string, unknown>)[key], keys, facts);
      Object.defineProperty(out, key, { value: item, enumerable: true, writable: true, configurable: true });
    }
    return out;
  }
  return value;
}

/** Nesting depth, without recursion (documents can be very deep). */
function depthOf(source: string): number {
  // Only meaningful for documents JSON.parse accepted: brackets inside strings are skipped.
  let depth = 0;
  let max = 0;
  let inString = false;
  for (let i = 0; i < source.length; i += 1) {
    const c = source.charCodeAt(i);
    if (inString) {
      if (c === 0x5c) i += 1;
      else if (c === 0x22) inString = false;
    } else if (c === 0x22) inString = true;
    else if (c === 0x5b || c === 0x7b) {
      depth += 1;
      if (depth > max) max = depth;
    } else if (c === 0x5d || c === 0x7d) depth -= 1;
  }
  return max;
}

function result(source: string): Result | null {
  let value: unknown;
  try {
    value = JSON.parse(source);
  } catch (error) {
    return { e: (error as Error).message.toWellFormed() };
  }
  const keys: string[][] = [];
  const facts = { inf: false };
  let cleaned: unknown;
  try {
    // Values deeper than 1000 levels are recorded only by their facts; the replay expects a refusal for them.
    const depth = depthOf(source);
    if (depth > 1000) {
      // Walk for Infinity without recursion.
      const stack: unknown[] = [value];
      while (stack.length > 0) {
        const item = stack.pop();
        if (typeof item === "number" && !Number.isFinite(item)) facts.inf = true;
        else if (item !== null && typeof item === "object") stack.push(...Object.values(item));
      }
      return { v: "", depth, ...(facts.inf ? { inf: true as const } : {}) };
    }
    cleaned = clean(value, keys, facts);
  } catch (error) {
    if (error instanceof LoneKey) {
      skippedKeys += 1;
      return null;
    }
    throw error;
  }
  const out: Result = { v: JSON.stringify(cleaned) };
  if (keys.length > 0) out.k = keys;
  const depth = depthOf(source);
  if (depth > 100) out.depth = depth;
  if (facts.inf) out.inf = true;
  return out;
}

const seen = new Set<string>();
let total = 0;

/** A case for a source, or null when it cannot be part of the corpus. */
function sourceCase(source: string): { s: string; r: Result } | null {
  if (!source.isWellFormed() || seen.has(source)) return null;
  const r = result(source);
  if (r === null) return null;
  seen.add(source);
  total += 1;
  return { s: source, r };
}

/** Writes cases into numbered files, each under about 3 MB of text. */
function writeChunks(name: string, cases: unknown[]): void {
  const limit = 3_000_000;
  let chunk: unknown[] = [];
  let size = 0;
  let index = 1;
  const flush = () => {
    writeGolden("json", `json_exact_${name}_${index}.json`, { runtime: runtimeInfo(), cases: chunk });
    index += 1;
    chunk = [];
    size = 0;
  };
  for (const item of cases) {
    const length = JSON.stringify(item).length;
    if (size + length > limit && chunk.length > 0) flush();
    chunk.push(item);
    size += length;
  }
  if (chunk.length > 0) flush();
}

// ─── Pieces ──────────────────────────────────────────────────────────────────

const JSON_SPACE = [" ", "\t", "\n", "\r"];
/** White space JavaScript knows and JSON does not. */
const JS_ONLY_SPACE = [
  "\v", "\f", "\u00a0", "\ufeff", "\u1680", "\u2000", "\u2001", "\u2005", "\u200a", "\u2028", "\u2029", "\u202f",
  "\u205f", "\u3000", "\u180e", "\u200b",
];

function space(random: Random): string {
  const roll = random();
  if (roll < 0.55) return "";
  let out = "";
  const count = int(random, 1, 3);
  for (let n = 0; n < count; n += 1) out += pick(random, JSON_SPACE);
  return out;
}

const NUMBER_SPECIALS = [
  "0", "-0", "0.0", "-0.0", "0e0", "-0E-0", "1", "-1", "1e21", "1e+21", "1E21", "1e20", "123456789012345680000",
  "5e-324", "4.9e-324", "2.4703282292062328e-324", "2.4703282292062327e-324", "2.2250738585072011e-308",
  "2.2250738585072014e-308", "1.7976931348623157e308", "1.7976931348623158e308", "1.7976931348623159e308", "1e308",
  "1e309", "-1e309", "1e999", "-1e999", "1e-999", "-1e-400", "9007199254740991", "9007199254740992",
  "9007199254740993", "-9007199254740993", "9007199254740995", "18446744073709551615", "18446744073709551616",
  "9223372036854775807", "9223372036854775808", "-9223372036854775809", "0.1", "0.2", "0.30000000000000004",
  "0.1000000000000000055511151231257827021181583404541015625", "0.10000000000000000555111512312578270211815834045410156250001",
  "123456789", "-12345678", "1234567890", "-123456789", "999999999", "-99999999", "4294967295", "4294967296",
  "1.5e-7", "1e-7", "0.000001", "0.0000001", "100000000000000000000", "1e+0", "1e-0", "1E+00", "12e000000000000000001",
  `1${"0".repeat(308)}`, `1${"0".repeat(309)}`, `0.${"0".repeat(330)}1`, `${"9".repeat(400)}`, `0.${"9".repeat(400)}`,
  "3.141592653589793", "2.718281828459045", "1765199109000", "1765199109.123", "8.98846567431158e307", "1e-323",
];

function randomDigits(random: Random, min: number, max: number, leading = true): string {
  const count = int(random, min, max);
  let out = "";
  for (let n = 0; n < count; n += 1) out += String(n === 0 && !leading ? int(random, 1, 9) : int(random, 0, 9));
  return out;
}

function randomNumber(random: Random): string {
  if (random() < 0.25) return pick(random, NUMBER_SPECIALS);
  let out = random() < 0.3 ? "-" : "";
  const intRoll = random();
  out += intRoll < 0.2 ? "0" : randomDigits(random, 1, intRoll < 0.9 ? 6 : 25, false);
  if (random() < 0.4) out += `.${randomDigits(random, 1, random() < 0.8 ? 4 : 25)}`;
  if (random() < 0.3) {
    out += pick(random, ["e", "E"]) + pick(random, ["", "+", "-"]);
    out += randomDigits(random, 1, random() < 0.9 ? 2 : 4);
  }
  return out;
}

const SIMPLE_ESCAPES = ['\\"', "\\\\", "\\/", "\\b", "\\f", "\\n", "\\r", "\\t"];
const RAW_CHARS = [
  "a", "Z", "0", " ", "é", "ß", "漢", "字", "😀", "👩‍💻", "🇯🇵", "\u0301", "\u2028", "\u2029", "\ufeff", "\u00a0", "\u007f",
  "\u0080", "\u00ff", "\u0100", "\uffff", "\ufffd", "𝄞", "\u{10ffff}", "'", "/", "<", ">", "&", "{", "}", "[", "]",
  ",", ":", "\u200c", "\u200d", "\u3000", "\ue000",
];

function hex4(value: number, upper: boolean): string {
  const text = value.toString(16).padStart(4, "0");
  return upper ? text.toUpperCase() : text;
}

function randomEscape(random: Random): string {
  const roll = random();
  if (roll < 0.4) return pick(random, SIMPLE_ESCAPES);
  const upper = random() < 0.3;
  if (roll < 0.6) return `\\u${hex4(int(random, 0, 0x7f), upper)}`;
  if (roll < 0.75) return `\\u${hex4(int(random, 0x80, 0xd7ff), upper)}`;
  if (roll < 0.85) {
    const cp = int(random, 0x10000, 0x10ffff) - 0x10000;
    return `\\u${hex4(0xd800 + (cp >> 10), upper)}\\u${hex4(0xdc00 + (cp & 0x3ff), upper)}`;
  }
  if (roll < 0.92) return `\\u${hex4(int(random, 0xd800, 0xdfff), upper)}`;
  return `\\u${hex4(int(random, 0xe000, 0xffff), upper)}`;
}

function randomStringBody(random: Random, max: number): string {
  const count = int(random, 0, max);
  let out = "";
  for (let n = 0; n < count; n += 1) {
    const roll = random();
    if (roll < 0.5) out += String.fromCharCode(int(random, 0x20, 0x7e)).replace(/["\\]/, "x");
    else if (roll < 0.75) out += randomEscape(random);
    else if (roll < 0.95) out += pick(random, RAW_CHARS);
    else out += String.fromCodePoint(int(random, 0xa0, 0x2ffff)).replace(LONE, "");
  }
  return out;
}

const KEYS = [
  "a", "b", "id", "name", "0", "1", "2", "10", "9", "01", "-1", "1.0", "1e3", "4294967294", "4294967295",
  "4294967296", "00", "", " ", "é", "😀", "__proto__", "constructor", "toString", "length", "hasOwnProperty",
  "a\\u0062", "\\u0030", "\\u0031\\u0030", "\\ud83d\\ude00", "\\n", "\\\"", "42", "007", "3", "7", "999999999999",
];

function randomKey(random: Random): string {
  return random() < 0.7 ? pick(random, KEYS) : randomStringBody(random, 6);
}

function randomValue(random: Random, depth: number, maxDepth: number, width: number): string {
  const roll = random();
  if (depth >= maxDepth || roll < 0.35) {
    const leaf = random();
    if (leaf < 0.4) return randomNumber(random);
    if (leaf < 0.8) return `"${randomStringBody(random, 12)}"`;
    return pick(random, ["true", "false", "null"]);
  }
  if (roll < 0.68) {
    const count = int(random, 0, width);
    const members: string[] = [];
    for (let n = 0; n < count; n += 1) {
      members.push(
        `${space(random)}"${randomKey(random)}"${space(random)}:${space(random)}${randomValue(random, depth + 1, maxDepth, width)}${space(random)}`,
      );
    }
    return `{${members.join(",") || space(random)}}`;
  }
  const count = int(random, 0, width);
  const items: string[] = [];
  for (let n = 0; n < count; n += 1) items.push(`${space(random)}${randomValue(random, depth + 1, maxDepth, width)}${space(random)}`);
  return `[${items.join(",") || space(random)}]`;
}

function randomDocument(random: Random): string {
  const shape = random();
  const body =
    shape < 0.5
      ? randomValue(random, 0, 4, 5)
      : shape < 0.8
        ? randomValue(random, 0, 8, 3)
        : shape < 0.95
          ? randomValue(random, 0, 2, 12)
          : randomValue(random, 0, 0, 0);
  return `${space(random)}${body}${space(random)}`;
}

function nestedArrays(depth: number, inner = ""): string {
  return `${"[".repeat(depth)}${inner}${"]".repeat(depth)}`;
}

function nestedObjects(depth: number, inner = "1"): string {
  return `${'{"a":'.repeat(depth)}${inner}${"}".repeat(depth)}`;
}

// ─── Valid documents ─────────────────────────────────────────────────────────

const valid: unknown[] = [];
{
  const add = (source: string) => {
    const item = sourceCase(source);
    if (item) valid.push(item);
  };
  for (const number of NUMBER_SPECIALS) {
    add(number);
    add(`[${number}]`);
    add(`{"n":${number}}`);
  }
  for (const space of [...JSON_SPACE, " \t\n\r"]) add(`${space}{${space}"a"${space}:${space}[${space}1${space},${space}2${space}]${space}}${space}`);
  for (const char of [...JS_ONLY_SPACE, ...RAW_CHARS]) add(JSON.stringify(char).replace(LONE, ""));
  for (let cp = 0; cp < 0x80; cp += 1) add(`"\\u${hex4(cp, false)}"`);
  for (const escape of SIMPLE_ESCAPES) add(`"${escape}"`);
  add('{"b":1,"2":2,"1":3,"a":4}');
  add('{"a":1,"a":2}');
  add('{"2":"x","a":1,"2":"y"}');
  add('{"a":1,"b":2,"a":3}');
  add('{"__proto__":1,"__proto__":{"x":2}}');
  add('{"__proto__":[]}');
  add('{"constructor":{"prototype":1}}');
  add('{"4294967295":1,"4294967294":2,"0":3}');
  add('{"\\u0031":1,"0":2}');
  add('"\\ud83d\\ude00\\ud83d"');
  add('"\\udc00\\ud800"');
  add('"\\ud800\\ud800\\udc00"');
  add('"\\uD83D\\uDE00"');
  add('["\\ud83d", "x\\ude00y"]');
  for (const depth of [1, 10, 100, 127, 128, 256, 512, 900, 999, 1000, 1001, 1500, 5000, 20000]) {
    add(nestedArrays(depth));
    add(nestedObjects(depth));
    add(nestedArrays(depth, "1e999"));
  }
  // Wide and large documents.
  {
    const random = rng(0x0b1d_5eed);
    add(`[${Array.from({ length: 5000 }, (_, n) => String(n)).join(",")}]`);
    add(`{${Array.from({ length: 3000 }, (_, n) => `"k${n}":${n}`).join(",")}}`);
    add(`{${Array.from({ length: 3000 }, (_, n) => `"${2999 - n}":${n}`).join(",")}}`);
    add(`[${Array.from({ length: 2000 }, () => randomNumber(random)).join(",")}]`);
    add(`"${"x".repeat(100_000)}"`);
    add(`"${"\\n\\u00e9😀".repeat(20_000)}"`);
    for (let n = 0; n < 3; n += 1) add(`[${Array.from({ length: 300 }, () => randomValue(random, 0, 5, 4)).join(",\n")}]`);
  }
  const random = rng(0x0e1a_c0de);
  while (valid.length < 16_000) add(randomDocument(random));
}

// ─── Hostile forms ───────────────────────────────────────────────────────────

const hostile: unknown[] = [];
{
  const add = (source: string) => {
    const item = sourceCase(source);
    if (item) hostile.push(item);
  };
  const fixed = [
    "", " ", "\n", " \t\n\r ", "{", "}", "[", "]", "[1,]", "[,]", "[,1]", "[1,,2]", '{"a":1,}', "{,}", '{"a":1,,"b":2}', "{'a':1}",
    "'a'", "{a:1}", '{"a" 1}', '{"a"::1}', '{"a":1 "b":2}', "01", "-01", "00", "-", "+1", ".5", "1.", "1.e5", "-.5", "0x10",
    "0X1F", "0b1", "0o7", "1_000", "NaN", "-NaN", "Infinity", "-Infinity", "+Infinity", "undefined", "null", "nul", "True",
    "FALSE", "tru", "truex", "true1", "nulll", "falsey", '"unterminated', '"bad \\x escape"', '"tab\tinside"', '"nl\ninside"',
    '"\\u12"', '"\\u12G4"', '"\\u"', '"\\', '"\\u00e"', "[1 2]", "{}{}", "[] x", "[]]", "{}}", "1 2", "1;", "(1)", "[1];",
    "\ufeff{}", "\ufeff", "{}\ufeff", "// comment\n{}", "/* c */ {}", '{"a":1} // trailing', "# hash\n{}", "{\"a\":1}#",
    "<!DOCTYPE html>", "<html><body>Bad Gateway</body></html>", "Internal Server Error", "ok", "OK", "a", "$", "_", "x".repeat(250),
    "x".repeat(200), "x".repeat(201), "a\u200cb", "a\u200d", "\u200c", '{"a":undefined}', "[undefined]", "[NaN]", "[Infinity]",
    '{"a":01}', '{"a":-}', '{"a":1e}', '{"a":1e+}', "[1e]", "[1E-]", "[1ee5]", "[1.5.5]", "[--1]", "[-+1]", "[1+1]", "[1-1]",
    "\u0000", "\u0000{}", "{}\u0000", '"\u0000"', '"\u001f"', '"\u007f"', "[\u000b1]", "[\f1]", "[\u00a01]", "[1\u2028]",
    "\u2028[]", "[\u3000]", "=", ";", ":", ",", ".", "(", ")", "@", "#", "%", "^", "&", "*", "~", "`", "|", "?", "!", "\\",
    "<", ">", "é", "ж", "漢", "😀", "\u{10ffff}", '"\\😀"', '"\\é"', '"\\ж"', '"\\u😀"', '"\\u1😀"', '"\\u12😀"',
    '"\\u123😀"', '"\\u1234😀"', "{\"a\":\"\\u123\"}", '{"a":"b"x}', '{"a":"b",}', '{"a"}', '{"a":}', "[{]", "{[}", "{]",
    "[}", '{"a":[}', '{"a":{]}', "[[[[", "]]]]", "{{{{", '{"a":{"b":{"c":', "[1,[2,[3,", '{"a",1}', "{1:2}", "{true:1}",
    "{null:1}", "{[1]:1}", '{"a":1:2}', "[1:2]", '[["a":1]]', '"a"x', '"a"1', '1"a"', 'true false', "[true false]", '""""',
    '"a""b"', "123abc", "-abc", "1.abc", "1e5x", "1e5.5", "0.0.0", "1/2", "1%", "$1", "€1", "１", "١", "[,,]", "[1,,]",
    "[\"a\",]", '{"":""}', '{"":1,"":2}', '[""]', '"\\/"', "\"\\'\"", '"\\a"', '"\\v"', '"\\0"', '"\\x41"', '"\\U0041"',
    '"\\u0041"', '"\\uD800"', '"\\uDBFF\\uDFFF"', '"\\uDFFF\\uDBFF"',
  ];
  for (const source of fixed) add(source);
  // Every white space character JavaScript accepts and JSON does not, in every position.
  for (const ws of JS_ONLY_SPACE) {
    for (const template of ["X1", "1X", "[X1]", "[1X]", "[1,X2]", '{X"a":1}', '{"a"X:1}', '{"a":X1}', '{"a":1X}', '"aXb"', "X"]) {
      add(template.replace("X", ws));
    }
  }
  for (const ws of JSON_SPACE) {
    for (const template of ["X1", "1X", "[X1]", "[1X]", "[1,X2]", '{X"a":1}', '{"a"X:1}', '{"a":X1}', '{"a":1X}', '"aXb"', "X"]) {
      add(template.replaceAll("X", ws));
    }
  }
  // Every character in a value position, a separator position and after an escape.
  for (let cp = 0; cp < 0x3000; cp += cp < 0x300 ? 1 : 37) {
    if (cp >= 0xd800 && cp <= 0xdfff) continue;
    const c = String.fromCodePoint(cp);
    for (const template of ["X", "[X]", "[1X]", "[1,X]", '{"a":X}', "{X}", '{"a"X}', '"\\X"', '"aXb"', "1X", "aX", "tX", "-X", "1.X", "1eX"]) {
      add(template.replace("X", c));
    }
  }
  for (const cp of [0x1f600, 0x10000, 0x10ffff, 0x1d11e, 0x20000]) {
    const c = String.fromCodePoint(cp);
    for (const template of ["X", "[X]", "[1X]", '{"a":X}', "{X}", '"\\X"', '"\\uX"', '"\\u1X"', '"\\u12X"', '"\\u123X"', '"\\u1234X"', "1X"]) {
      add(template.replace("X", c));
      add(template.replace("X", c + c));
    }
  }
  // Escapes that are cut by the end of the document.
  for (const tail of ["", "1", "12", "123", "1234", "12345", "é", "1é", "12é", "123é", "😀", "1😀", "12😀", "123😀"]) {
    add(`"\\u${tail}`);
    add(`"\\u${tail}"`);
    add(`["\\u${tail}"]`);
  }
  // Long identifiers, cut at 200 characters in the message.
  for (const length of [1, 2, 199, 200, 201, 202, 500]) {
    add("n".repeat(length));
    add(`[${"Q".repeat(length)}]`);
    add(`a${"\u200c".repeat(length)}`);
  }
  // Structural fragments combined at random.
  const random = rng(0x0bad_f00d);
  const fragments = [
    "{", "}", "[", "]", ",", ":", '"a"', '"', "1", "-", ".", "e", "true", "null", "x", " ", "\\", "'", "\n", "0", "\\u", "/",
    "1e5", '"\\u00', "é", "😀", "\ufeff", "\u0000", "NaN", "//", ";", "(", "=",
  ];
  while (hostile.length < 8_000) {
    const count = int(random, 1, 8);
    let source = "";
    for (let n = 0; n < count; n += 1) source += pick(random, fragments);
    add(source);
  }
}

// ─── Mutations of valid documents ────────────────────────────────────────────

/** Characters inserted or substituted into documents. */
const EDITS = [
  '"', "\\", ",", ":", "[", "]", "{", "}", " ", "\n", "0", "1", "-", "+", "e", ".", "a", "t", "n", "u", "x", "é", "😀",
  "\u0000", "\u001f", "'", "/", "\ufeff", "\u2028",
];

const mutations: unknown[] = [];
{
  const random = rng(0x00c0_ffee);
  const bases: string[] = [
    '{"id":"a1","n":-12.5e-3,"ok":true,"list":[1,2,{"x":null}],"s":"\\u00e9\\n😀"}',
    '[{"0":1,"b":[],"1":{}},"\\ud83d\\ude00",1e21,-0,0.5,"tab\\t"]',
    ' { "model" : "gpt-5.5" , "effort" : "high" , "n" : [ 10 , 20 ] } ',
    '{"a":{"b":{"c":[true,false,null,"z"]}},"é":"ж","num":123456789012}',
    '["\\"quoted\\"", "back\\\\slash", "\\/", "\\b\\f\\r", 0, -1, 1.5E+2]',
    '{"title":"Fix the build","updatedAt":"2026-12-08T13:05:09.000Z","tokens":{"input":1200,"output":34}}',
  ];
  while (bases.length < 26) bases.push(randomValue(random, 0, 4, 4));
  for (const base of bases) {
    const points = [...base];
    const ops: [string, number, string, Result][] = [];
    const push = (kind: string, index: number, char: string, source: string) => {
      if (!source.isWellFormed()) return;
      const r = result(source);
      if (r === null) return;
      total += 1;
      ops.push([kind, index, char, r]);
    };
    for (let i = 0; i <= points.length; i += 1) push("prefix", i, "", points.slice(0, i).join(""));
    for (let i = 0; i < points.length; i += 1) push("delete", i, "", [...points.slice(0, i), ...points.slice(i + 1)].join(""));
    for (let i = 0; i <= points.length; i += 1) {
      for (let n = 0; n < 2; n += 1) {
        const char = pick(random, EDITS);
        push("insert", i, char, [...points.slice(0, i), char, ...points.slice(i)].join(""));
      }
    }
    for (let i = 0; i < points.length; i += 1) {
      const char = pick(random, EDITS);
      push("replace", i, char, [...points.slice(0, i), char, ...points.slice(i + 1)].join(""));
    }
    mutations.push({ base, ops });
  }
}

// ─── Files as readFileSync(path, "utf8") delivers them ───────────────────────

const files: unknown[] = [];
{
  const dir = mkdtempSync(join(tmpdir(), "ubume-json-exact-"));
  const file = join(dir, "doc.json");
  const add = (bytes: Uint8Array) => {
    writeFileSync(file, bytes);
    const text = readFileSync(file, "utf8");
    const r = result(text);
    if (r === null) return;
    total += 1;
    files.push({ hex: Buffer.from(bytes).toString("hex"), r });
  };
  const encode = (text: string) => new TextEncoder().encode(text);
  const bom = [0xef, 0xbb, 0xbf];
  for (const doc of ["{}", '{"a":1}', "[1]", "1", '"x"', "", " {}"]) {
    add(encode(doc));
    add(new Uint8Array([...bom, ...encode(doc)]));
    add(new Uint8Array([...bom, ...bom, ...encode(doc)]));
    add(new Uint8Array([...encode(doc), ...bom]));
  }
  for (const bad of [[0xff], [0xfe, 0xff], [0xc3], [0xe2, 0x82], [0xf0, 0x9f, 0x98], [0xed, 0xa0, 0x80], [0xc0, 0x80], [0x80]]) {
    add(new Uint8Array([...encode('{"name":"caf'), ...bad, ...encode('"}')]));
    add(new Uint8Array([...encode("["), ...bad, ...encode("]")]));
    add(new Uint8Array(bad));
  }
  // Byte-level deletions, insertions and replacements of encoded documents.
  const random = rng(0x0f11_e5ed);
  const docs = ['{"s":"é漢😀","n":[1,-2.5e3]}', '["\\u00e9","ж",{"k":"\\ud83d\\ude00"}]', '{"emoji":"👩‍💻🇯🇵","x":null}'];
  for (const doc of docs) {
    const bytes = encode(doc);
    for (let i = 0; i < bytes.length; i += 1) {
      add(new Uint8Array([...bytes.slice(0, i), ...bytes.slice(i + 1)]));
      const copy = bytes.slice();
      copy[i] = int(random, 0, 255);
      add(copy);
      add(new Uint8Array([...bytes.slice(0, i), int(random, 0x80, 0xff), ...bytes.slice(i)]));
      add(bytes.slice(0, i));
    }
  }
  rmSync(dir, { recursive: true, force: true });
}

writeChunks("valid", valid);
writeChunks("hostile", hostile);
writeChunks("mutations", mutations);
writeChunks("files", files);
console.log(`${total} documents recorded; ${skippedKeys} left out for a lone surrogate in a key`);

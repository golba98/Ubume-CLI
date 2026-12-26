/**
 * Goldens for `config/tomlSerialize.ts`: `formatTomlKey`, `formatTomlPath` and
 * `serializeTomlDocument` over a seeded corpus of generated values (nested tables, arrays of
 * tables, inline arrays and tables, strings needing every escape, numbers, booleans, nulls,
 * empty tables, keys needing quotes, array-index keys), and over TOML documents read with
 * `Bun.TOML.parse` and written back, as the settings code does with `config.toml`.
 *
 * Cases built only from values TOML can hold are marked `friendly`, with whether the
 * reference's output reads back to the input. Text cases record `jsOnly` when the parsed
 * document holds a value a JSON value cannot carry (a date, `inf`, `nan`): the reference
 * writes those by their own rules, and the port never receives them.
 */
import { isDeepStrictEqual } from "node:util";
import { int, oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const toml = await import(oracle("src/config/tomlSerialize.ts"));

const random = rng(20_261_208);

const KEYS = [
  "model", "plan_mode", "danger-full-access", "a", "B", "x_1", "-", "_", "0", "1", "2", "10", "007",
  "4294967294", "4294967295", "-1", "1.5", "key with space", "key.with.dots", "", " ", "/home/user/path",
  "C:\\Workspace", "C:/Workspace", "tools.create_pull_request", 'quote"d', "back\\slash", "tab\there",
  "new\nline", "nul\u0000", "bell\u0007", "del\u007f", "é", "日本", "emoji😀", "e\u0301", "\u2028", "[x]",
  "a=b", "#", "__proto__", "constructor", "toString",
];

const STRINGS = [
  "", " ", "plain", "trusted", "danger-full-access", 'say "hi"', "back\\slash", "\\\\server\\share",
  "line\nbreak", "crlf\r\n", "tab\t", "\b\f", "\u0000\u0001\u001f", "\u007f", "\u0085", "\u00a0",
  "\u2028\u2029", "\ufeffbom", "日本語", "emoji 😀👨‍👩‍👧", "e\u0301", "'single'", "'''", '"""',
  "${x}", "#not a comment", "[table]", "x".repeat(300), "a = 1", "/", "</script>",
];

const NUMBERS = [
  0, 1, -1, 42, 7, 3.14, -2.5, 0.1 + 0.2, 1e21, 1e-7, 1.5e300, -1e-300, 5e-324, 1.7976931348623157e308,
  9007199254740991, -9007199254740991, 9007199254740993, 123456789012, 1e20, 0.000001, 100, 6, 2 ** 31,
];

// Values TOML holds exactly, so a correct writer's output reads back to the input. TOML
// refuses a raw DEL in a string, which JSON.stringify leaves unescaped.
const FRIENDLY_KEYS = KEYS.filter((key) => !key.includes("\u007f"));
const FRIENDLY_STRINGS = STRINGS.filter((text) => !text.includes("\u007f"));
const FRIENDLY_NUMBERS = [0, 1, -1, 42, 7, 3.14, -2.5, 1e21, 1e-7, 1.5e300, 9007199254740991, 100, 6];

function setOwn(target: Record<string, unknown>, key: string, value: unknown): void {
  Object.defineProperty(target, key, { value, enumerable: true, writable: true, configurable: true });
}

function scalar(friendly: boolean): unknown {
  const roll = random();
  if (roll < 0.4) return pick(random, friendly ? FRIENDLY_STRINGS : STRINGS);
  if (roll < 0.7) return pick(random, friendly ? FRIENDLY_NUMBERS : NUMBERS);
  if (roll < 0.9 || friendly) return random() < 0.5;
  return null;
}

function table(depth: number, friendly: boolean, width = int(random, 0, 5)): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (let index = 0; index < width; index += 1) {
    setOwn(out, pick(random, friendly ? FRIENDLY_KEYS : KEYS), value(depth + 1, friendly));
  }
  return out;
}

function array(depth: number, friendly: boolean): unknown[] {
  const length = int(random, 0, 4);
  const kind = random();
  const out: unknown[] = [];
  for (let index = 0; index < length; index += 1) {
    if (kind < 0.45) out.push(table(depth + 1, friendly, int(random, 0, 3)));
    else if (kind < 0.7) out.push(scalar(friendly));
    else if (kind < 0.85) out.push(random() < 0.5 ? scalar(friendly) : table(depth + 1, friendly, int(random, 0, 2)));
    else out.push(depth < 3 ? array(depth + 1, friendly) : scalar(friendly));
  }
  return out;
}

function value(depth: number, friendly: boolean): unknown {
  const roll = random();
  if (depth >= 4 || roll < 0.5) return scalar(friendly);
  if (roll < 0.75) return table(depth, friendly);
  return array(depth, friendly);
}

function isRecord(item: unknown): item is Record<string, unknown> {
  return typeof item === "object" && item !== null && !Array.isArray(item);
}

function isArrayOfTables(item: unknown): item is Record<string, unknown>[] {
  return Array.isArray(item) && item.length > 0 && item.every(isRecord);
}

function readsBack(text: string, input: unknown): boolean {
  try {
    return isDeepStrictEqual(JSON.parse(JSON.stringify(Bun.TOML.parse(text))), input);
  } catch {
    return false;
  }
}

const documents = [];
const fixed: Record<string, unknown>[] = [
  {},
  { sandbox_mode: "danger-full-access", approval_policy: "never", projects: { "/home/k9-vortex/Development/1-JavaScript(Type)/13-Ubume CLI": { trust_level: "trusted" }, "/simple/path": { trust_level: "trusted" } }, ubume: { mode: "full-auto", plan_mode: false } },
  { empty_list: [], tags: ["typescript", "cli", "ai"], numbers: [1, 2, 42], booleans: [true, false], inline_map: { a: "alpha", b: 123 }, array_of_tables: [{ name: "item1", score: 10 }, { name: "item2", score: 20 }] },
  { a: {} },
  { a: { b: { c: {} } } },
  { a: [{}] },
  { a: [{}, {}] },
  { a: [{ b: { c: 1 } }] },
  { a: [{ x: 1, b: { c: 1 } }] },
  { a: [{ b: [{ c: 1 }] }] },
  { a: [{ x: 1, b: [{ c: 1 }, { d: 2 }], e: { f: { g: 1 } } }], h: 1 },
  { t: { a: [{ b: { c: 1 } }] } },
  { a: [1, { b: 1 }] },
  { a: [[{ b: 1 }]] },
  { "10": 1, "2": 2, b: 3, "1": { "0": 1 } },
  { n: null, list: [null, 1] },
];
for (const data of fixed) documents.push(data);
for (let index = 0; index < 1400; index += 1) documents.push(table(0, false, int(random, 0, 7)));
// Appended after the seeded corpus, so its draws do not move: nulls, empty and nested shapes.
documents.push(
  { items: [{ name: "first", nested: { key: "value" } }], ignored_null: null },
  { a: [{ b: { c: { d: 1 } }, e: [{ f: 1 }, { g: null }], h: null }] },
  { a: [null, 1, null], b: [null], c: { x: null, y: [null, { z: null }] } },
  { a: [{ x: null }], b: [{}, { y: 1 }], c: [[{ d: null }]] },
  { only_null: null },
  { t: { n: null }, u: [{ n: null }] },
);

const cases = documents.map((data) => ({
  data,
  output: toml.serializeTomlDocument(data),
}));

const friendly = [];
for (let index = 0; index < 900; index += 1) {
  const data = table(0, true, int(random, 1, 6));
  const output = toml.serializeTomlDocument(data);
  friendly.push({ data, output, readsBack: readsBack(output, data) });
}
// Arrays of tables holding tables, built on purpose so the friendly set has many of them.
for (let index = 0; index < 300; index += 1) {
  const entries = [];
  for (let count = int(random, 1, 3); count > 0; count -= 1) {
    const entry = table(1, true, int(random, 0, 3));
    if (random() < 0.7) setOwn(entry, pick(random, FRIENDLY_KEYS), table(2, true, int(random, 0, 3)));
    if (random() < 0.4) setOwn(entry, pick(random, FRIENDLY_KEYS), [table(2, true, int(random, 0, 2))]);
    entries.push(entry);
  }
  const data: Record<string, unknown> = {};
  if (random() < 0.5) setOwn(data, pick(random, FRIENDLY_KEYS), scalar(true));
  const outer: Record<string, unknown> = {};
  setOwn(outer, pick(random, FRIENDLY_KEYS), entries);
  setOwn(data, pick(random, FRIENDLY_KEYS), random() < 0.3 ? outer : entries);
  const output = toml.serializeTomlDocument(data);
  friendly.push({ data, output, readsBack: readsBack(output, data) });
}

// TOML documents read with Bun's parser and written back. Dates come back as objects with no
// keys. `inf` and `nan` are left out: JavaScript writes them as `Infinity` and `NaN`, which
// a JSON value cannot carry.
const TEXTS = [
  "",
  'model = "kept-model"\n[ubume]\nbackend = "openai-native"\n',
  '[codexa]\nbackend = "codex-subprocess"\nmode = "suggest"\n',
  'a = 1\nb = "x"\n[t]\nc = [1, 2]\n[[arr]]\nx = 1\n[[arr]]\nx = 2\n',
  'd = 1979-05-27T07:32:00Z\nld = 1979-05-27\nlt = 07:32:00\nldt = 1979-05-27T07:32:00\n',
  'x = 0x10\ny = 0o17\nz = 0b101\nw = 1_000\nf = 6.626e-34\ng = -0.0\nh = +1.5\n',
  "s = '''\nmulti\nline'''\nb = \"\"\"\nbasic \\\n  continued\"\"\"\nesc = \"\\u00e9\\t\\e\\x41\"\n",
  '"quoted key" = 1\n"a.b" = 2\nc.d.e = 3\n[projects."/home/u/My Project"]\ntrust_level = "trusted"\n',
  'inline = { a = 1, b = { c = [1, { d = 2 }] } }\nempty = {}\nlist = []\n',
  '[a.b.c]\nx = 1\n[a]\ny = 2\n',
  '10 = 1\n2 = 2\nb = 3\n[1]\n0 = 1\n',
  'mixed = [1, "a", true, [2], { k = "v" }]\n',
  '[[a]]\nx = 1\n[[a]]\n',
  '[mcp_servers.github]\ncommand = "npx"\nargs = ["-y", "@modelcontextprotocol/server-github"]\n[mcp_servers.github.env]\nTOKEN = "x"\n',
  // Appended: values with no JSON form (dates, `inf`, `nan`) and tables inside arrays of tables.
  'a = inf\nb = -inf\nc = nan\nd = 1.5\n',
  'when = 2026-01-01T00:00:00Z\nday = 2026-01-01\n[[items]]\nname = "x"\nat = 1979-05-27T07:32:00Z\n',
  'list = [inf, 1, nan]\nt = { a = inf, b = 2 }\n',
  '[[items]]\nname = "first"\n[items.nested]\nkey = "value"\n',
];
/** Whether a parsed document holds a Date or a non-finite number, which JSON cannot carry. */
function hasJsOnlyValue(item: unknown): boolean {
  if (item instanceof Date) return true;
  if (typeof item === "number") return !Number.isFinite(item);
  if (Array.isArray(item)) return item.some(hasJsOnlyValue);
  if (isRecord(item)) return Object.values(item).some(hasJsOnlyValue);
  return false;
}
const texts = TEXTS.map((text) => {
  const parsed = Bun.TOML.parse(text) as Record<string, unknown>;
  return { text, output: toml.serializeTomlDocument(parsed), jsOnly: hasJsOnlyValue(parsed) };
});

const keys = KEYS.map((key) => ({ key, output: toml.formatTomlKey(key) }));
const paths = [];
for (let index = 0; index < 200; index += 1) {
  const path = [];
  for (let count = int(random, 0, 4); count > 0; count -= 1) path.push(pick(random, KEYS));
  paths.push({ path, output: toml.formatTomlPath(path) });
}

writeGolden("core", "config_files_toml.json", { runtime: runtimeInfo(), keys, paths, cases, friendly, texts });

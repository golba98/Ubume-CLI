/**
 * Goldens for `parseTomlDocument` in `config/layeredConfig.ts`, which hands the text to
 * `Bun.TOML.parse`: what a document parses to, or the exact message Bun throws.
 *
 * The corpus walks every TOML construct and every ASCII byte at the places a parser decides
 * something, then adds seeded documents built from valid and broken fragments.
 *
 * A parsed value is recorded as the reference sees it: dates and times are objects with no
 * keys of their own, and `inf`/`nan` are numbers JSON cannot hold, so they are written as
 * `{}` and `null`.
 */
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

isolate();
const { parseTomlDocument } = await load("src/config/layeredConfig.ts");

const docs = new Set<string>();
const add = (text: string) => docs.add(text);

// ─── Hand-written cases ──────────────────────────────────────────────────────

const VALUES = [
  "1", "-1", "+1", "0", "-0", "+0", "00", "-01", "01.5", "0_1", "0_", "1_000", "1__0", "1_", "_1",
  "1_.5", "1._5", "1.", "1.e5", "5.", "1..2", "0.0.0", "1.5", "-0.0", "0e0", "1e5", "1E5", "1e05",
  "1e+5", "1e-7", "1e", "1e+", "1e_5", "1.5e", "1.5e-", "1e5.0", "1e1x", "1.5x", "1.5_", "1_2.3_4e1_0",
  "1e400", "-1e400", "5e-324", "1.7976931348623157e308", "0.30000000000000004",
  "123456789012345678901234567890.0", "9007199254740991", "9007199254740992", "-9007199254740991",
  "-9007199254740992", "9007199254740991.0", "9007199254740993.0", "9223372036854775807",
  "9223372036854775808", "-9223372036854775808", "-9223372036854775809",
  "99999999999999999999999999999", "9223372036854775808x", "0x10", "0xabcdef", "0XAB", "0x", "0b",
  "0o", "0x_1", "0x1_", "0x1__2", "0xG", "0x1g", "0b2", "0b12", "0o8", "0o78", "0b1_0", "0o7_7",
  "+0x1", "-0x1", "+0b", "0b+1", "0x1.5", "0x1FFFFFFFFFFFFF", "0x20000000000000",
  "0x7FFFFFFFFFFFFFFF", "0x8000000000000000", "0x1_0000_0000_0000_0000", "1abc", "1 abc", "1-2",
  "12-34", "123-45-67", "1:23", "123:45", "1_2:00", "12_34-01-01", "-12:00", "+2026-01-01", "00-1",
  "inf", "-inf", "+inf", "nan", "-nan", "+nan", "infx", "+infx", "+in", "-nanx", "+i", "+n", "+t",
  "-", "+", "-abc", "+abc", "-.5", ".", "..", "nan1", "in", "na", "true", "false", "True", "t", "fals",
  "truee", "true1", "true_", "true-x", "true.x", "true x", "true,", "abc def", "abc.def", "abcé", "x\"",
  "Z", "e5", "é", "]", "}", ",", "=", "#", "_",
  "2026-12-08", "0000-01-01", "9999-12-31", "0012-01-01", "2000-02-29", "1900-02-29", "2100-02-29",
  "0000-02-29", "2026-02-29", "2024-02-30", "2026-04-31", "2026-12-32", "2026-00-10", "2026-12-00",
  "2026-13-08T25:00:00", "2026-13-0", "1234-56-78", "2026-1-08", "2026-01-8", "2026-", "2026-1",
  "2026-12", "2026-12-", "2026-12-0", "2026-123-08", "2026-12-081", "20261-12-08", "202-12-08",
  "2026-12-08Z", "2026-12-08x", "2026-12-08T", "2026-12-08T1", "2026-12-08T10", "2026-12-08T10:",
  "2026-12-08T10:0", "2026-12-08T10:00", "2026-12-08T10:00:", "2026-12-08T10:00:0",
  "2026-12-08T10:00:00", "2026-12-08t10:00:00", "2026-12-08T10:00:00z", "2026-12-08 10:00:00",
  "2026-12-08  10:00:00", "2026-12-08\t10:00:00", "2026-12-08 ", "2026-12-08 1", "2026-12-08 1x",
  "2026-12-08 10", "2026-12-08 10:", "2026-12-08 10:0", "2026-12-08 x",
  "2026-12-08T10:00:00.123456789123", "2026-12-08T10:00:00.", "2026-12-08T10:00:00.5Z",
  "2026-12-08T10:00:00-00:00", "2026-12-08T10:00:00+05:00", "2026-12-08T10:00:00+05:60",
  "2026-12-08T10:00:00+24:00", "2026-12-08T10:00:00+24:60", "2026-12-08T10:00:00+5:00",
  "2026-12-08T10:00:00+05:0", "2026-12-08T10:00:00+05", "2026-12-08T10:00:00+05:",
  "2026-12-08T10:00:00+", "2026-12-08T10:00:00+0", "2026-12-08T10:00:00-",
  "2026-12-08T10:00:00+05:00x", "2026-12-08T10:00:00+05:00.5", "2026-12-08T10:00:00Z.",
  "2026-12-08T10:00:00 Z", "2026-12-08T25:00:00", "2026-12-08T10:60:00", "2026-12-08T10:00:61",
  "1979-05-27T07:32:00Zx", "10:00", "10:00:00", "10:00:60", "10:00:61", "10:00:00.5", "10:00:00.",
  "10:00:0", "10:00:", "10:", "10:0", "10:0x", "10:00x", "10:00:00x", "10:00:00Z", "10:00:00+01:00",
  "12:34", "12:3", "08:00", "00:00", "01:00", "99:99", "24:00", "23:60", "25:0", "25:00:61",
  "25:00:00.", "25:00:0", "10:60:0", "10:00:6", "10:00:61.", "2026-12-08T25:00Z",
  "2026-12-08T10:00:61+",
  '""', '"x"', '"x",', '"x"y', '"x" y', '"\\u00e9"', '"\\r\\n\\t\\b\\f\\\\\\""', '"\\e"', '"\\x41"',
  '"\\x4"', '"\\xZZ"', '"\\x80"', '"\\xff"', '"\\u00"', '"\\uZZZZ"', '"\\uabcd"', '"\\uD800"',
  '"\\uDFFF"', '"\\U0001F600"', '"\\U001"', '"\\U0011FFFF"', '"\\U00110000"', '"\\q"', '"\\ "',
  '"\\\t"', '"\\é"', '"\\"', '"\\', '"x\r"', '"x\r\ny"', '"x\ny"', '"unterminated', "'x'", "''",
  "'x'y", "'x'''", "'a\nb'", "'\r'", "'''x", "'''a'''''", "'''a''''''", "''''''", "'''''''",
  "'''\n\n'''", "'''\r'''", "'''a\r\nb'''", '"""x""', '"""a"""""', '"""a""""""', '""""""',
  '"""""""', '""""""""', '"""\\""""', '"""\\"""', '"""\nx"""', '"""\r\nx"""', '"""a\r\nb"""',
  '"""\\  \n  x"""', '"""\\ x"""', '"""a\\\r\n  b"""', '"""a\\\t\n  b"""', '"""a\\ \t \n\n  \tb"""',
  '"""\\\n"""', '"""\r"""', '"""\r\n"""',
  "[]", "[  ]", "[\n\n]", "[1,]", "[1,2,]", "[1,,]", "[1,,2]", "[,]", "[", "[\n", "[1", "[1\n",
  "[1,\n", "[1 ", "[ ", "[1 # c", "[1 # c\n]", "[\n# c\n1,\n# d\n]", "[1\n,2]", "[1\r]", "[1\r\n]",
  "[\r]", "[1, # c\r\n 2]", '["x" "y"]', "['x' 1]", '[1 "y"]', "[[1] [2]]", "[{a=1} {b=2}]",
  "[true false]", "[[1,2],[3]]", "[{b=1},{c=[{d=2}]}]", "[1]]", "[] x", "[]x",
  "{}", "{}}", "{}x", "{", "{ ", "{,}", "{ , }", "{a=1,,b=2}", "{a=1", "{a=1 ", "{a=1,", "{a=1,}",
  "{ a = 1 , }", "{a", "{a=", "{a.b=1, a.b=2}", "{a=1, a=2}", "{a=1, a=2", "{a.b = 1}",
  "{a.b = 1, a = 2}", "{a.b = 1, a.c = 2}", "{a = {b=1}, a.c = 2}", "{b.c = 1, b = 2}",
  "{b = 1, b.c = 2}", "{\n}", "{\na = 1\n}", "{a = 1 # c\n}", "{ # c\n a = 1 }", "{a =\n1}",
  "{a\n= 1}", '{a=1 "b"=2}', "{a=1\nb=2}", "{a=1,\n,b=2}", "{a=1\r}", "{__proto__ = {x=1}}",
];
for (const value of VALUES) {
  add(`a = ${value}`);
  add(`a = [${value}]`);
  add(`t = { a = ${value} }`);
}

const DOCUMENTS = [
  "", "﻿", "﻿a = 1", "﻿﻿a = 1", "a = 1\n﻿b = 2", "a = 1", "a=1", "a\t=\t1",
  "a = 1 \t", "a = 1 # ok", "a = 1#ok", "a = 1\t", "a = 1\r", "a = 1\rb = 2", "a\r= 1", "\ra = 1",
  "a = 1\n\r", "a = 1\r\n\r\nb = 2", " \r\n", "\t\n", "a = 1 \n b = 2", "a = 1 , b = 2", "# x\ry",
  "# x\r\ny = 1", "# c\r", "a = 1 #\r", "# c\t", "# c\u0001", "# c\u007f", "a = 1 # \u0000",
  'a = "x" # \u0001', "[a] # \u0001", "model = \n", "model = \r\n", "model = # c", "model =",
  "model", "model\n", "model ", "a =\r", "a.b", "a.", "a . b = 1", "a. b = 1", "a .b = 1",
  '"é" = 1', "é = 1", "a = 1\né", '"a\nb" = 1', "'a\nb' = 1", '"a" "b" = 1', '"""a""" = 1',
  "'''a''' = 1", "'' = 1", '"" = 1', "\u000b = 1", "\f", "= 1", "a = 1\na = 2", "a = 1\na = 2 x",
  "a = 1\na = 2x", "a = 1\na = [", "a = 1\na = \"unterminated", "a = 1\na.b = \"unterminated",
  "a = {}\na = {", 'a = 1\na = 2\nb = "unterminated', 'b = "x\na = 1\na = 2', "__proto__ = 1",
  "[__proto__]\nx = 1", '[profiles.__proto__]\nmodel = "x"', "a.__proto__.b = 1",
  '"__proto__" = {x = 1}', "1 = 2\n0 = 1\nb = 3\n10 = 4", "[a]x", "[a] x", "[a] # c", "[[a]",
  "[[a] ]", "[[a]]]", "[[a]]x", "[ [a]]", "[ a . b ]", "[a b]", "[a.]", "[.a]", "[a", "[", "[[",
  "[]", "[[]]", "[[ a ]]", "[[ a ] ]", "[ a ]]", "[[a b]]", "[a\r]", "a\t\r\n= 1", '["a".b]\n[a.b]',
  '[a]\n"a" = 1\n\'a\' = 2', '["a.b"]\n["a.b"]', '[""]\n[""]', '"a b" = 1\n"a b" = 2',
  "'a\"b' = 1\n'a\"b' = 2", '"\\u00e9" = 1\n"é" = 2', "[a.b]\n[a]", "[a.b]\n[a]\n[a]",
  "[a]\nb.c=1\n[a.b]", "[a]\nb=1\n[a.b]", "a.b=1\n[a]", "a.b=1\n[a.b]", "[a]\nb.c=1\n[a.b.c]",
  "[[a]]\n[a.b]\n[a]", "[[a]]\na = 1", "[a]\n[[a]]", "[a.b]\n[a]\nb.c = 1", "[a.b.c]\n[a]\nb.d = 1",
  "[a]\nb.c = 1\n[a]", "[a]\nb.c = 1\nb.d = 2", "[a]\nb.c = 1\nb = 2", "[[a]]\nb.c=1\n[[a]]\nb.c=2",
  "[[a]]\n[a.b]\n[[a]]\n[a.b]", "[[a]]\n[a.b]\n[a.b]", "a = [{x=1}]\n[[a]]", "a = [{}]\n[a.x]",
  "[a]\nx = 1\n[a.x.y]", "x = {a = {b = 1}}\nx.a.c = 1", "x.a = {b=1}\nx.a.c = 1",
  "[x]\na = {b=1}\n[x.a.c]", "a.b = 1\na.b.c = 2", "a = 1\na.b = 2", "[a]\n[a.b]\n[a]",
  "[[x.a]]\n[x]\na.b = 1", "[a.b]\n[a]\nb = 1", "[[a]]\n[[a.b]]\n[a]", "[a]\nb.x = 1\n[a.b.c]",
  "a.b.c = 1\na.b = 2", "  [a]  \n  x = 1", "\t\t[a]\t\t# x\n", "a=1\nb=2\n[c]\nd=3\n[[e]]\nf=4",
  "x = 1\n\n\n[t]\n\n", "[a]\nb = {}\nb.c = 1", "[[a]]\n[[a.b]]\n[[a.b]]\n[a.b.c]",
  "[a.b]\n[[a.b.c]]\n[a.b.c.d]", "a = [1]\na = 1", "a.b = [1]\n[a.b.c]", "[a]\n[a.b]\n[a.b.c]\n[a.b]",
  "x = 1\n[x.y]", "[a]\n\"b\".c = 1\n'b'.d = 2", "[[x]]\n[[x]]\nk=1", "a.b = {c = 1}\n[a.d]",
  "a = 2026-01-01\n[a]", "a = 2026-01-01\na.b = 1", "a = 2026-01-01\n[[a]]", "a = 10:00\n[a.b]",
  'model = "gpt-5.4"\nmodel_reasoning_effort = "high"\n\n[profiles.review]\nmodel = "o3"\n',
  '[sandbox_workspace_write]\nnetwork_access = true\nwritable_roots = ["/tmp", "./x"]\n',
  '[ubume]\nbackend = "codex"\nmode = "suggest"\n[ubume]\nmode = "auto-edit"\n',
];
for (const doc of DOCUMENTS) add(doc);

// Every table shape followed by every way of adding to it.
const PRIORS = [
  "a = 1", "a = [1]", "a = []", "a = {}", "a = {x=1}", "[a]", "[a.x]", "[[a]]", "a.x = 1", "[[a.x]]",
  "a.x.y = 1", "[a.x.y]", "a = 2026-01-01", "a = 10:00",
];
const LATER = [
  "a = 2", "a.y = 2", "a.x = 2", "a.x.z = 1", "[a]", "[a.y]", "[a.x]", "[a.x.z]", "[[a]]", "[[a.y]]",
  "[[a.x]]", "[b]\n[a]", "[b]\n[a.x]", "[b]\n[[a.x]]", "x.y = 1",
];
for (const prior of PRIORS) for (const later of LATER) add(`${prior}\n${later}`);

// Every ASCII byte at the places the parser decides something.
const AFTER = [
  "1", "12", "1.5", "1e5", "0", "0x1", "0b1", "0o1", "10:00", "10:00:00", "10:00:00.5", "2026-12-08",
  "2026-12-08T10:00", "2026-12-08T10:00:00", "2026-12-08T10:00:00Z", "2026-12-08T10:00:00+05:00",
  "true", "inf", "+inf", '"x"', "[1]", "{}", "-", "+", "'x'", '"""x"""', "[1,", "{a=1",
];
for (let code = 0; code < 128; code += 1) {
  const ch = String.fromCharCode(code);
  for (const before of AFTER) add(`a = ${before}${ch}`);
  for (const template of [
    `${ch} = 1`, `a = ${ch}`, `a = "${ch}"`, `a = '${ch}'`, `a = "\\${ch}"`, `# ${ch}\n`, `[${ch}]`,
    `[a${ch}]`, `[[a]${ch}`, `a${ch}= 1`, `a = {${ch}}`, `a = [${ch}]`, `a = """${ch}"""`,
    `a = '''${ch}'''`, `a = 1${ch}`, `a = {a=1${ch}}`, `a = [1${ch}]`, `a${ch}b = 1`,
  ]) {
    add(template);
  }
}

// Nesting up to the limit the port keeps (Bun's own limit is its call stack).
for (const depth of [1, 2, 64, 255, 256]) {
  add(`a = ${"[".repeat(depth)}${"]".repeat(depth)}`);
  add(`a = ${"{b=".repeat(depth)}1${"}".repeat(depth)}`);
  add(`a = ${"[".repeat(depth)}`);
}

// ─── Seeded documents ────────────────────────────────────────────────────────

const random = rng(20_261_208);
const KEYS = ["model", "a", "b", "ubume", "profiles", '"q k"', "'lit'", "x-y", "_k", "1", "__proto__"];
const SCALARS = VALUES.filter((value) => !value.includes("\n")).slice(0, 220);

function key(): string {
  const parts = int(random, 1, 3);
  return Array.from({ length: parts }, () => pick(random, KEYS)).join(pick(random, [".", " . "]));
}

function value(depth: number): string {
  const roll = random();
  if (depth < 2 && roll < 0.12) {
    return `[${Array.from({ length: int(random, 0, 3) }, () => value(depth + 1)).join(", ")}]`;
  }
  if (depth < 2 && roll < 0.22) {
    const items = Array.from({ length: int(random, 0, 3) }, () => `${key()} = ${value(depth + 1)}`);
    return `{ ${items.join(", ")} }`;
  }
  return pick(random, SCALARS);
}

function line(): string {
  const roll = random();
  if (roll < 0.2) return `[${key()}]`;
  if (roll < 0.28) return `[[${key()}]]`;
  if (roll < 0.33) return `# ${pick(random, ["note", "", "x = 1"])}`;
  if (roll < 0.36) return "";
  return `${key()} = ${value(0)}`;
}

const NOISE = ["", " ", "\t", "\r", "\n", "\r\n", "=", "[", "]", "{", "}", ",", ".", '"', "'", "#", "\\", "\u0000", "é"];

function mutate(text: string): string {
  const at = int(random, 0, text.length);
  const roll = random();
  if (roll < 0.4) return text.slice(0, at) + pick(random, NOISE) + text.slice(at);
  if (roll < 0.7) return text.slice(0, at) + text.slice(at + 1);
  return text.slice(0, at);
}

for (let index = 0; index < 4000; index += 1) {
  const lines = Array.from({ length: int(random, 1, 6) }, line);
  let text = lines.join(pick(random, ["\n", "\n", "\r\n", "\n\n"]));
  const mutations = random() < 0.35 ? 0 : int(random, 1, 2);
  for (let step = 0; step < mutations; step += 1) text = mutate(text);
  add(text);
}

// Valid syntax over a few short keys, so headers, dotted keys and inline tables collide.
const SHORT_KEYS = ["a", "b", "c", '"a"', "'b'", "1", "0"];
const SHORT_VALUES = ["1", '"s"', "true", "2026-01-01", "10:00", "1.5", "inf", "-0.0", "0x1F", "1e3"];

function shortKey(): string {
  return Array.from({ length: int(random, 1, 3) }, () => pick(random, SHORT_KEYS)).join(".");
}

function shortValue(depth: number): string {
  const roll = random();
  if (depth < 2 && roll < 0.2) {
    const count = int(random, 0, 3);
    const items = Array.from({ length: count }, () => `${shortKey()} = ${shortValue(depth + 1)}`);
    return `{${items.join(", ")}}`;
  }
  if (depth < 2 && roll < 0.35) {
    return `[${Array.from({ length: int(random, 0, 3) }, () => shortValue(depth + 1)).join(", ")}]`;
  }
  return pick(random, SHORT_VALUES);
}

function shortLine(): string {
  const roll = random();
  if (roll < 0.3) return `[${shortKey()}]`;
  if (roll < 0.45) return `[[${shortKey()}]]`;
  return `${shortKey()} = ${shortValue(0)}`;
}

for (let index = 0; index < 3000; index += 1) {
  add(Array.from({ length: int(random, 1, 7) }, shortLine).join("\n"));
}

// ─── Recording ───────────────────────────────────────────────────────────────

/** A parsed value as the reference sees it, in JSON form. */
function seen(value: unknown): unknown {
  if (typeof value === "number") return Number.isFinite(value) ? value : null;
  if (Array.isArray(value)) return value.map(seen);
  if (value !== null && typeof value === "object") {
    if (Object.getPrototypeOf(value) !== Object.prototype) return {};
    return Object.fromEntries(Object.entries(value).map(([name, item]) => [name, seen(item)]));
  }
  return value;
}

const cases = [...docs].map((text) => {
  try {
    return { text, ok: true, value: JSON.stringify(seen(parseTomlDocument(text))) };
  } catch (error) {
    return { text, ok: false, error: (error as Error).message };
  }
});

writeGolden("json", "toml_documents.json", { runtime: runtimeInfo(), cases });

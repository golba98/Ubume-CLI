/**
 * Goldens for `ubume-json`: what `JSON.parse` + `JSON.stringify` do to a document (key order,
 * number spelling, escapes), and what `Bun.TOML.parse` returns.
 */
import { int, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

type Random = () => number;

// ─── JSON ────────────────────────────────────────────────────────────────────

const numberSpellings = [
  "0", "-0", "1", "-1", "1.0", "1.50", "0.1", "1e3", "1E+3", "1e-7", "1.5e21", "1e21", "1e20", "123456789012345680000",
  "9007199254740991", "9007199254740992", "9007199254740993", "-9007199254740993", "18446744073709551615",
  "18446744073709551616", "9223372036854775807", "-9223372036854775808", "0.000001", "0.0000001", "100000000000000000000",
  "1e300", "5e-324", "1.7976931348623157e308", "4.35", "0.30000000000000004", "2.5", "200000", "3.141592653589793",
  "1765199109000", "1765199109.123", "-0.0", "0e0", "0.0e-5", "12e0", "1.0e2",
] as const;
const keys = [
  "a", "b", "id", "name", "updatedAt", "0", "1", "2", "10", "9", "01", "-1", "1.0", "1e3", "4294967294", "4294967295",
  "4294967296", "00", "", " ", "é", "😀", "a b", "a\"b", "a\\b", "__proto__", "constructor", "toString", "length", "z",
  "Z", "_", "$", "42", "007", "3", "7",
] as const;
const stringBodies = [
  "", "plain", "with \\\"quotes\\\"", "back\\\\slash", "tab\\there", "line\\nbreak", "\\r\\n", "\\b\\f", "\\u0000", "\\u001b[31m",
  "\\u007f", "\\u0080", "\\u2028\\u2029", "\\u00e9", "é", "漢字", "😀", "\\ud83d\\ude00", "\\/slash", "/slash", "\\u003c\\u003e",
  "<script>", "a\\u0301", "\\uFFFD", "\\ufeff", "path/to/file.ts", "C:\\\\Users\\\\x", "2026-12-08T13:05:09.000Z",
] as const;

const jsonKey = (key: string) => JSON.stringify(key);

function jsonText(random: Random, depth: number): string {
  const roll = random();
  if (depth >= 4 || roll < 0.3) {
    const leaf = random();
    if (leaf < 0.4) return pick(random, numberSpellings);
    if (leaf < 0.8) return `"${pick(random, stringBodies)}"`;
    return pick(random, ["true", "false", "null"]);
  }
  const space = () => pick(random, ["", "", "", " ", "\n  ", "\t"]);
  if (roll < 0.62) {
    const count = int(random, 0, 6);
    const members: string[] = [];
    for (let n = 0; n < count; n += 1)
      members.push(`${space()}${jsonKey(pick(random, keys))}${space()}:${space()}${jsonText(random, depth + 1)}`);
    return `{${members.join(",")}${space()}}`;
  }
  const count = int(random, 0, 5);
  const items: string[] = [];
  for (let n = 0; n < count; n += 1) items.push(`${space()}${jsonText(random, depth + 1)}`);
  return `[${items.join(",")}${space()}]`;
}

const jsonDocs = new Set<string>([
  "{}", "[]", "null", "true", "0", '""', '{"b":1,"2":2,"1":3,"a":4}', '{"a":1,"a":2}', '{"2":"x","a":1,"2":"y"}',
  '{"a":{"10":1,"9":2,"x":3},"b":[{"1":1,"0":0}]}', "[1.0,1e21,-0,0.1]", '{"empty":{},"list":[],"nested":{"e":[]}}',
  ' \n{"spaced" : [ 1 , 2 ] }\n ',
  // Rejected by JSON.parse; the port must reject them too.
  "", " ", "{", "[1,]", '{"a":1,}', "{'a':1}", "01", "+1", ".5", "1.", "0x10", "NaN", "Infinity", "undefined",
  '"unterminated', '"bad \\x escape"', '"tab\tinside"', "[1 2]", '{"a" 1}', "nul", "tru", "{}{}", "[] x", "\ufeff{}",
  "// comment\n{}", '{"a":1} // trailing',
]);
{
  const random = rng(0x55b0_0e21);
  while (jsonDocs.size < 700) jsonDocs.add(jsonText(random, 0));
}

writeGolden("json", "roundtrip.json", {
  runtime: runtimeInfo(),
  cases: [...jsonDocs].map((source) => {
    try {
      const value = JSON.parse(source);
      return { source, compact: JSON.stringify(value), pretty: JSON.stringify(value, null, 2) };
    } catch {
      return { source, compact: null, pretty: null };
    }
  }),
});

// ─── TOML ────────────────────────────────────────────────────────────────────

const tomlDocs = new Set<string>([
  "",
  "# only a comment\n",
  `model = "gpt-5.5"
model_provider = "openai"
approval_policy = "on-request"
sandbox_mode = "workspace-write"
model_reasoning_effort = "high"
model_context_window = 200_000

[tui]
theme = "tokyo-night"
notifications = true

[features]
web_search = true
plan_mode = false

[profiles.fast]
model = "gpt-5.5-mini"
model_reasoning_effort = "low"

[profiles."my profile"]
model = "claude-opus-5-5"

[mcp_servers.playwright]
command = "npx"
args = ["-y", "@playwright/mcp@latest"]
env = { DEBUG = "1", PATH_EXTRA = "/opt/bin" }
startup_timeout_sec = 20.5

[projects."/Users/admin/Documents/Development/4-Rust/6-Ubume CLI"]
trust_level = "trusted"

[projects.'C:\\Users\\admin\\repo']
trust_level = "untrusted"
`,
  `[sandbox_workspace_write]
network_access = false
writable_roots = [
  "/tmp",
  "/var/folders",   # trailing comment
]

[[model_providers]]
name = "local"
base_url = "http://127.0.0.1:1234/v1"

[[model_providers]]
name = "unsloth"
base_url = "http://127.0.0.1:8080/v1"
[model_providers.headers]
"X-Api-Key" = "abc"
`,
  "a = 1\nb = 1.0\nc = 1e3\nd = -0.0\ne = 0x1F\nf = 1_000\ng = inf\nh = nan\ni = -inf\nj = +5\nk = +1.5\nl = 0o17\nm = 0b101\nn = 6.02e23\no = 1e-7",
  "d = 2026-12-08T13:05:09Z\nl = 2026-12-08\nt = 13:05:09\no = 2026-12-08T13:05:09+02:00\nf = 2026-12-08T13:05:09.123456Z\nloc = 2026-12-08T13:05:09",
  "big = 9223372036854775807",
  "big = 9007199254740993",
  "ok = 9007199254740991\nneg = -9007199254740991",
  "edge = 9007199254740992",
  '[b]\nx = 1\n["2"]\ny = 1\n["1"]\nz = 1\n[a]\nw = 1\n["10"]\nv = 1',
  'a = "x"\na = "y"',
  "[a]\nx = 1\n[a]\ny = 2",
  's = """\nmulti\nline"""\nl = \'raw\\n\'\nu = "\\u00e9\\t\\U0001F600"\nm = \'\'\'\nraw\nmulti\'\'\'\ne = ""\nc = """a \\\n   b"""',
  "[[p]]\nn = 1\n[[p]]\nn = 2\n[p.sub]\nk = true",
  'a.b.c = 1\na.b.d = [1, "x", {y = 2}]\na.e = "f"',
  "x = [1, 2,\n  3,\n]\ny = [[1, 2], [\"a\"]]\nz = []\nmixed = [1, \"two\", 3.0, true]",
  "\ufeffa = 1",
  "a = ",
  "a = 1 b = 2",
  "= 1",
  "a = [1, 2",
  "[unclosed",
  "a = 'unterminated",
  '"quoted key" = 1\n"" = 2\n1 = 3\n"é" = 4\nbare-key_1 = 5',
  "a = true\nb = false\nB = \"case\"",
  "[a.b]\nc = 1\n[a]\nd = 2",
  "t = { a = 1, b = { c = [1, 2] } }",
  "t = { a = 1,\n b = 2 }",
  "t = { a = 1, }",
  'esc = "\\e[31m"',
  'hex = "\\x41"',
  "time = 13:05",
  "a = 2026-12-08t13:05:09z\nb = 2026-12-08T13:05\nc = 13:05:09.123456789\nd = 2026-12-31T23:30:00-08:00",
  "bad = 2026-13-08",
  "bad = 2026-02-30",
  "bad = 25:00:00",
  "bad = 2026-12-08T13:05:09+25:00",
  "leap = 2024-02-29\nsecond = 2026-12-08T13:05:60Z",
  "date = 2026-12-08 13:05:09Z",
  "a = 1\r\nb = 2\r\n",
  "  indented = 1\n\t[ spaced . table ]\n\tk = \"v\"",
  "a = 0.1\nb = 1.5\nc = 100.0\nd = 1e21\ne = 123456789.125",
  "leading = 01",
  "under = 1__0",
  "float = 1.",
  "float = .5",
  'key with space = "x"',
  'dup.a = 1\ndup.a = 2',
  '[t]\na = 1\n[t.a]\nb = 2',
  'k = "tab\there"',
  'k = "line\nbreak"',
  "true = 1\nfalse = 2\ninf = 3\nnan = 4\n123 = 5",
]);

/**
 * Bun returns Temporal objects for TOML dates and times. The reference never reads them as
 * such: `isRecord` accepts them and they have no own keys, so they act as empty tables.
 */
function asReferenceSeesIt(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(asReferenceSeesIt);
  if (value === null || typeof value !== "object") return value;
  if (Object.prototype.toString.call(value).startsWith("[object Temporal.")) return {};
  return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, asReferenceSeesIt(item)]));
}

writeGolden("json", "toml.json", {
  runtime: runtimeInfo(),
  cases: [...tomlDocs].map((source) => {
    try {
      // Infinity and NaN have no JSON form; the port maps them to null as stringify does here.
      return { source, json: JSON.stringify(asReferenceSeesIt(Bun.TOML.parse(source))) };
    } catch (error) {
      return { source, json: null, error: String((error as Error).message) };
    }
  }),
});

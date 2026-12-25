/**
 * Goldens for `core/externalSessions/storeIo.ts` and the runtime behaviour the readers lean on:
 * schemaless protobuf text extraction, JSON-lines parsing, bounded head and tail reads,
 * streamed line reads, `stringField`, `resolveHome`/`envValue`, plus `fileURLToPath` (the
 * runtime's own on POSIX and Node's Windows rules), `Number(text)` and `encodeURI`.
 */
import { fileURLToPath } from "node:url";
import { join } from "node:path";
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";
import { build, type Entry, dropLoneSurrogates, errorMessage, HOSTILE, type Part, partBytes, scrub, unscrub } from "./external_sessions_lib.ts";

const base = isolate();
process.chdir(join(base, "project"));
const io = await import(oracle("src/core/externalSessions/storeIo.ts"));
const random = rng(26122026);

// ─── Protobuf ─────────────────────────────────────────────────────────────────

function varint(value: number): number[] {
  const bytes: number[] = [];
  let remaining = value;
  while (remaining > 0x7f) {
    bytes.push((remaining & 0x7f) | 0x80);
    remaining = Math.floor(remaining / 128);
  }
  bytes.push(remaining);
  return bytes;
}
const field = (n: number, payload: number[] | string) => {
  const bytes = typeof payload === "string" ? [...Buffer.from(payload, "utf8")] : payload;
  return [...varint(n * 8 + 2), ...varint(bytes.length), ...bytes];
};
const varintField = (n: number, value: number) => [...varint(n * 8), ...varint(value)];

function randomMessage(depth: number): number[] {
  const out: number[] = [];
  const count = int(random, 0, 6);
  for (let index = 0; index < count; index += 1) {
    const number = pick(random, [1, 2, 3, 15, 16, 300, 536870911]);
    switch (int(random, 0, 9)) {
      case 0:
        out.push(...varintField(number, pick(random, [0, 1, 300, 2 ** 31, 2 ** 53 - 1])));
        break;
      case 1:
        out.push(...varint(number * 8 + 1), ...Array.from({ length: 8 }, () => int(random, 0, 255)));
        break;
      case 2:
        out.push(...varint(number * 8 + 5), 1, 2, 3, 4);
        break;
      case 3:
        if (depth < 9) out.push(...field(number, randomMessage(depth + 1)));
        break;
      case 4:
        out.push(...field(number, Array.from({ length: int(random, 0, 6) }, () => int(random, 0, 255))));
        break;
      case 5:
        out.push(...varint(number * 8 + pick(random, [3, 4, 6, 7])));
        break;
      default:
        out.push(...field(number, pick(random, HOSTILE)));
    }
  }
  return out;
}

const protobuf: Array<{ bytes: string; maxDepth?: number; strings: string[] }> = [];
const addProtobuf = (bytes: number[], maxDepth?: number) =>
  protobuf.push({
    bytes: Buffer.from(bytes).toString("base64"),
    ...(maxDepth === undefined ? {} : { maxDepth }),
    strings: (maxDepth === undefined ? io.extractProtobufStrings(new Uint8Array(bytes)) : io.extractProtobufStrings(new Uint8Array(bytes), maxDepth)).map(dropLoneSurrogates),
  });
{
  const nested = field(3, [...field(1, "inner reply"), ...varintField(2, 300)]);
  addProtobuf([...varintField(1, 7), ...field(2, "What model are you?"), ...nested, ...field(4, "tail")]);
  addProtobuf([(5 << 3) | 1, 1, 2, 3, 4, 5, 6, 7, 8, (6 << 3) | 5, 1, 2, 3, 4, ...field(7, [0xff, 0xfe, 0x00, 0x01]), ...field(8, "kept")]);
  addProtobuf(field(1, "I'm running on **GPT**.\n\n- item ✓\n\tindented"));
  addProtobuf([...field(1, "complete"), ...varint((2 << 3) | 2), 50, 65, 66]);
  addProtobuf([0xff, 0xff, 0xff]);
  addProtobuf([]);
  let deep: number[] = field(1, "deep");
  for (let depth = 0; depth < 10; depth += 1) deep = field(1, deep);
  for (const maxDepth of [undefined, 0, 1, 3, 10, 11, 12, -1]) addProtobuf(deep, maxDepth);
  addProtobuf([...field(1, [0xef, 0xbb, 0xbf]), ...field(2, [0xef, 0xbb, 0xbf, 0x41]), ...field(3, [0x41, 0xef, 0xbb, 0xbf])]);
  addProtobuf([...field(1, "\u007f"), ...field(2, "\u0080 c1"), ...field(3, "\r\n\t ok"), ...field(4, "\u0000")]);
  addProtobuf([...field(1, [0xed, 0xa0, 0x80]), ...field(2, [0xc0, 0x80]), ...field(3, [0xf4, 0x90, 0x80, 0x80])]);
  addProtobuf([0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x01]);
  addProtobuf([0x0a, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f]);
  addProtobuf([...varint(2 ** 35 * 8 + 2), 1, 0x41]);
  addProtobuf([...varint(2 ** 32 * 8 + 2), 1, 0x41]);
  addProtobuf([0x02, 0x01, 0x41]);
  addProtobuf([...field(1, "a"), 0x09, 1, 2, 3]);
  addProtobuf([...field(1, "a"), 0x0d, 1, 2]);
  for (let index = 0; index < 1500; index += 1) {
    const bytes = randomMessage(0);
    if (random() < 0.15 && bytes.length > 0) bytes.splice(int(random, 0, bytes.length - 1), 1);
    if (random() < 0.1) bytes.push(int(random, 0, 255));
    addProtobuf(bytes, random() < 0.2 ? int(random, 0, 4) : undefined);
  }
}

// ─── JSON lines ───────────────────────────────────────────────────────────────

const LINES = [
  '{"a":1}',
  '{"b":"two","2":"int key","1":"first"}',
  "[1,2]",
  "null",
  "5",
  '"string"',
  "{broken",
  "",
  "   ",
  "\t",
  '{"x":"\\u00e9"}',
  '  {"padded": true}  ',
  '{"cr": 1}\r',
  '\uFEFF{"bom": 1}',
  '{"dup": 1, "dup": 2, "other": 3}',
  '{"__proto__": {"p": 1}}',
  '{"big": 12345678901234567890, "small": 1e-400, "neg": -0}',
  '{"nested": {"deep": [1, {"x": null}]}}',
  '{"u2028": "a\u2028b"}',
  '{"emoji": "😀"}',
  '{"pair": "\\ud83d\\ude00"}',
  '{"trailing": 1},',
  "{}",
];
const jsonLines: Array<{ text: string; dropFirst?: boolean; dropLast?: boolean; records: unknown[] }> = [];
for (let index = 0; index < 400; index += 1) {
  const text = Array.from({ length: int(random, 0, 6) }, () => pick(random, LINES)).join(pick(random, ["\n", "\n", "\r\n", "\r", "\n\n"]));
  const options = { ...(random() < 0.3 ? { dropFirst: true } : {}), ...(random() < 0.3 ? { dropLast: true } : {}) };
  jsonLines.push({ text, ...options, records: io.parseJsonLines(text, options) });
}

// ─── Fields and homes ─────────────────────────────────────────────────────────

const VALUES: unknown[] = [...HOSTILE, null, 5, 0, true, false, [], ["x"], { x: 1 }];
const stringFields = VALUES.map((value) => ({ value, field: io.stringField({ key: value }, "key") }));
stringFields.push({ value: "absent", field: io.stringField({}, "key") });

const homes = [
  {},
  { home: "/fixtures" },
  { env: { USERPROFILE: "C:\\Users\\tester" } },
  { home: "/fixtures", env: { USERPROFILE: "C:\\Users\\tester" } },
  { env: { HOME: "/home/a" } },
  { env: { HOME: "/home/a", USERPROFILE: "" } },
  { env: { HOME: "" } },
  { home: "", env: { HOME: "/home/a" } },
].map((options) => ({ options, home: io.resolveHome({ env: { HOME: "<default>" }, ...options }) }));
const envValues = [undefined, "", "  ", " value ", "\tx\n", "\u00a0nbsp\u00a0", "inner space"].map((value) => ({
  value: value ?? null,
  result: io.envValue({ env: value === undefined ? {} : { KEY: value } }, "KEY") ?? null,
}));

// ─── Head, tail and streamed reads ────────────────────────────────────────────

const READ_LINES = [...LINES, JSON.stringify({ text: "é😀日本" }), JSON.stringify({ long: "l".repeat(300) })];
type ReadCase = { tree: Entry[]; calls: Array<{ kind: "head" | "tail" | "stream"; bytes?: number; result: unknown }> };
const reads: ReadCase[] = [];
for (let index = 0; index < 120; index += 1) {
  const parts: Part[] = [];
  if (random() < 0.1) parts.push({ text: "\uFEFF" });
  const count = int(random, 0, 8);
  for (let n = 0; n < count; n += 1) {
    if (random() < 0.08) parts.push({ base64: Buffer.from([pick(random, [0xff, 0xc3, 0xe2, 0xf0])]).toString("base64") });
    parts.push({ text: pick(random, READ_LINES) + pick(random, ["\n", "\n", "\r\n", "\r", "\u2028", ""]) });
  }
  const tree: Entry[] = [{ path: "data.jsonl", kind: "file", parts }];
  build(base, tree);
  const path = join(base, "store", "data.jsonl");
  const size = partBytes(parts).length;
  const calls: ReadCase["calls"] = [];
  for (const bytes of [0, 1, int(random, 1, Math.max(1, size)), size, size + 5, 64]) {
    calls.push({ kind: "head", bytes, result: scrub(await io.readHeadJsonLines(path, size, bytes), base) });
    calls.push({ kind: "tail", bytes, result: scrub(await io.readTailJsonLines(path, size, bytes), base) });
  }
  const streamed: unknown[] = [];
  await io.forEachJsonLine(path, (record: unknown) => streamed.push(record));
  calls.push({ kind: "stream", result: scrub(streamed, base) });
  reads.push({ tree, calls });
}
{
  const tree: Entry[] = [{ path: "big.jsonl", kind: "file", parts: [{ text: `${JSON.stringify({ chunk: "c".repeat(1000), mark: "é😀" })}\n`, repeat: 300 }] }];
  build(base, tree);
  const streamed: unknown[] = [];
  await io.forEachJsonLine(join(base, "store", "big.jsonl"), (record: unknown) => streamed.push(record));
  reads.push({ tree, calls: [{ kind: "stream", result: streamed.length }] });
}
const streamErrors: Array<{ path: string; error: string }> = [];
build(base, [{ path: "folder", kind: "dir" }]);
for (const path of ["<base>/store/missing.jsonl", "<base>/store/folder"]) {
  try {
    await io.forEachJsonLine(unscrub(path, base), () => {});
    streamErrors.push({ path, error: "" });
  } catch (error) {
    streamErrors.push({ path, error: errorMessage(error, base) });
  }
}

// ─── Runtime helpers ──────────────────────────────────────────────────────────

const URLS = [
  "file:///a%20b/c", "file://localhost/x", "file:foo", "file:", "file:///C:/x", "file://host/x", "file:///a/../b",
  "file:///a%2fb", "file:///%zz", "file:///%ff", "file:///a?b#c", "file://LOCALHOST/y", "file:///a\\b", "file:/x/./y/%2e%2e/z",
  "file:///%c3%a9", "file:///%C3", "file:///%e2%82", "file:///%00x", "file:///a%2Fb", "file:///a%5cb", "file:///é", "file:///a b",
  "file:///a\tb", "file:///a\nb", "file:  ", "file:///a ", "file://ex%41mple/x", "file://local%68ost/x", "file://127.0.0.1/x",
  "file://a b/x", "file:///%", "file:///%2", "file:///%%41", "file:////x", "file://///x", "file:///c|/x", "file://C:/x", "file:///.%2e/x",
  "file:///a/%2E%2e/b", "file:///a/..%2f", "file:///😀", "file:///%F0%9F%98%80", "file:///%ED%A0%80", "file:///a#b", "file:///a?%2f",
  "file:\\\\x\\y", "file:///a/b/../../..", "file:///a/./b/.", "file:///a/..", "file:///C:/..", "file:///C:/../x", "file:///C:", "file:///C|",
  "file:///c:x", "file:///1:/x", "file:///%43:/x", "file:///C%3A/x", "file:///D:/a b/c", "file://server/share/dir", "file://Server.Example/S",
  "file://-host/x", "file://h_st/x", "file://h%20st/x", "file://[::1]/x", "file://xn--nxa/x", "file:///\u0001ctrl", " file:///lead",
  "file:///trail\u0000", "file:///%41%42", "file:///a//b", "file:/C:/x", "file:C:/x", "file:\\C:\\x", "file:///.", "file:///..",
  "file:///./a", "file:///%2e", "file:///.%2E/", "file:///{}|^`", "file:///a\"b<c>", "file:///\u00a0", "file:///\u2028",
];
const fileUrls = URLS.map((url) => {
  const run = (windows: boolean) => {
    try {
      return { ok: dropLoneSurrogates(windows ? (fileURLToPath as (u: string, o: object) => string)(url, { windows: true }) : fileURLToPath(url)) };
    } catch (error) {
      return { error: (error as { code?: string }).code ?? "error" };
    }
  };
  return { url, posix: run(false), win32: run(true) };
});

const NUMBERS = [
  "", " ", "0", "-0", "+5", "5.", ".5", ".", "1e3", "1E-3", "1e", "e5", " 12 ", "\n12\t", "\u00a012\u2028", "0x1F", "0X1f", "0o17", "0b101",
  "-0x10", "0x", "1_000", "Infinity", "-Infinity", "+Infinity", "infinity", "inf", "NaN", "1.2.3", "12abc", "١٢", "1e400", "-1e400",
  "9007199254740993", "0.1", "00012", "-.5e-2", "+.e1", "1790000000", "17e8", " 17e8 ", "soon", "\uFEFF7",
];
const numbers = NUMBERS.map((text) => ({ text, value: String(Number(text)) }));

const URI_TEXTS = ["/plain/path", "/a b/c", "/é/日本/😀", "/q?x#y", "/semi;colon,comma", "/%41", "/[brackets]", "/a\\b", "/tab\there", "/~tilde!*'()", "C:\\Users\\me"];
const encodeUris = URI_TEXTS.map((text) => ({ text, encoded: encodeURI(text) }));

console.log(`${protobuf.length} protobuf, ${jsonLines.length} json lines, ${reads.length} reads, ${fileUrls.length} urls`);
writeGolden("core", "external_sessions_store_io.json", {
  protobuf,
  jsonLines,
  stringFields,
  homes,
  envValues,
  reads,
  streamErrors,
  fileUrls,
  numbers,
  encodeUris,
});

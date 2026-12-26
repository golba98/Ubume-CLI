/**
 * Goldens for `core/externalSessions/antigravitySessions.ts`: synthetic Antigravity CLI stores
 * (`~/.gemini/antigravity-cli/conversation_summaries.db`, per-conversation step databases of
 * protobuf payloads, and `history.jsonl`) listed in several scopes and read back as
 * transcripts. Local times without an offset are read in Asia/Kolkata (+05:30).
 */
import { join } from "node:path";
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";
import { build, type Entry, errorMessage, HOSTILE, scrub, snapshot, type Statement, unscrub } from "./external_sessions_lib.ts";

const base = isolate();
process.env.TZ = "Asia/Kolkata";
process.chdir(join(base, "project"));
const agy = await import(oracle("src/core/externalSessions/antigravitySessions.ts"));
const random = rng(30092026);

const ROOT = "home/.gemini/antigravity-cli";
const WORK = "<base>/store/work";
const OPTIONS = { home: "<base>/store/home", env: {} };

type Call = { kind: "list"; scope: unknown; options: unknown } | { kind: "transcript"; summary: unknown; options: unknown };
type Case = { name: string; tree: Entry[]; calls: Call[] };
const cases: Case[] = [];

// ─── Protobuf payloads ────────────────────────────────────────────────────────

function varint(value: number): number[] {
  const bytes: number[] = [];
  let remaining = value;
  while (remaining > 0x7f) {
    bytes.push((remaining & 0x7f) | 0x80);
    remaining >>>= 7;
  }
  bytes.push(remaining);
  return bytes;
}
function field(fieldNumber: number, payload: number[] | string): number[] {
  const bytes = typeof payload === "string" ? [...Buffer.from(payload, "utf8")] : payload;
  return [...varint((fieldNumber << 3) | 2), ...varint(bytes.length), ...bytes];
}
function message(...strings: Array<string | number[]>): number[] {
  return strings.flatMap((value, index) => field(index + 1, value));
}
const blob = (bytes: number[]) => ({ base64: Buffer.from(bytes).toString("base64") });

const uuid = "3bbf88f9-ca08-4a09-ae3f-178193e8c5e3";

// ─── Databases ────────────────────────────────────────────────────────────────

const SUMMARY_SCHEMA =
  "CREATE TABLE conversation_summaries (conversation_id text, title text NOT NULL DEFAULT '', preview text NOT NULL DEFAULT '', step_count integer NOT NULL DEFAULT 0, last_modified_time datetime NOT NULL, workspace_uris text NOT NULL, nesting_depth integer NOT NULL DEFAULT 0, killed numeric NOT NULL DEFAULT false, PRIMARY KEY (conversation_id))";
const LOOSE_SUMMARY_SCHEMA =
  "CREATE TABLE conversation_summaries (conversation_id, title, preview, step_count, last_modified_time, workspace_uris, nesting_depth, killed)";

const fileUrl = (path: string) => `file://${path.split("/").map((part) => (part === "<base>" ? part : encodeURIComponent(part))).join("/")}`;

function summaries(rows: Array<Record<string, unknown>>, schema = SUMMARY_SCHEMA): Entry {
  const columns = ["conversation_id", "title", "preview", "step_count", "last_modified_time", "workspace_uris", "nesting_depth", "killed"].filter((column) => new RegExp(`\\b${column}\\b`).test(schema));
  const table = /CREATE TABLE (\w+)/.exec(schema)![1];
  const statements: Statement[] = [[schema]];
  for (const row of rows) {
    const present = columns.filter((column) => column in row);
    statements.push([`INSERT INTO ${table} (${present.join(", ")}) VALUES (${present.map(() => "?").join(", ")})`, ...present.map((column) => row[column] as string | number | null)]);
  }
  return { path: `${ROOT}/conversation_summaries.db`, kind: "sqlite", statements };
}

function steps(id: string, rows: Array<[unknown, unknown, number?]>, schema = "CREATE TABLE steps (idx integer, step_type integer NOT NULL DEFAULT 0, status integer NOT NULL DEFAULT 0, step_payload blob, PRIMARY KEY (idx))"): Entry {
  const statements: Statement[] = [[schema]];
  rows.forEach(([type, payload, idx], index) => {
    statements.push(["INSERT INTO steps (idx, step_type, step_payload) VALUES (?, ?, ?)", idx ?? index, type as number, payload as null]);
  });
  return { path: `${ROOT}/conversations/${id}.db`, kind: "sqlite", statements };
}

// ─── The reference tests' fixtures ────────────────────────────────────────────

{
  const row = (id: string, title: string, time: string, folders: string[], extra: Record<string, unknown> = {}) => ({
    conversation_id: id,
    title,
    preview: "",
    step_count: 3,
    last_modified_time: time,
    workspace_uris: JSON.stringify(folders.map(fileUrl)),
    nesting_depth: 0,
    killed: 0,
    ...extra,
  });
  const SPACED = "<base>/store/my app";
  cases.push({
    name: "reference listing",
    tree: [
      summaries([
        row("a1", "Model identity", "2026-09-30 02:59:07.896083311+00:00", [SPACED]),
        row("a2", "", "2026-09-30 04:00:00.5+00:00", ["/other", SPACED], { preview: "Preview title" }),
        row("a3", "Elsewhere", "2026-09-30 05:00:00+00:00", ["/other"]),
        row("empty", "Nothing", "2026-09-30 06:00:00+00:00", [SPACED], { step_count: 0 }),
        row("sub", "Subagent", "2026-09-30 06:00:00+00:00", [SPACED], { nesting_depth: 1 }),
        row("killed", "Killed", "2026-09-30 06:00:00+00:00", [SPACED], { killed: 1 }),
      ]),
      { path: "project-dirs/my app", kind: "dir" },
    ],
    calls: [
      { kind: "list", scope: { kind: "workspace", root: SPACED }, options: OPTIONS },
      { kind: "list", scope: { kind: "all" }, options: OPTIONS },
    ],
  });
  cases.push({ name: "no store", tree: [], calls: [{ kind: "list", scope: { kind: "all" }, options: OPTIONS }] });
  const summary = { source: "antigravity", id: "a1", title: "t", cwd: SPACED, updatedAt: "2026-09-30T00:00:00.000Z" };
  cases.push({
    name: "reference steps",
    tree: [
      steps("a1", [
        [14, blob(message(uuid, `\n$${uuid}"$${uuid}`, "hello there", "hello there", "command(*)", "command_assessor", "command_assessor"))],
        [15, blob(message("bot-d1cc57b2", "sessionID", "-3750763034362895579", uuid, "call_1170319", "run_command", '{"CommandLine":"ls"}'))],
        [132, blob(message("call_1170319", "run_command", '{"CommandLine":"ls","Cwd":"/work"}', uuid, "toolSummary", "List directory contents", "\nThe command exited with code 0.\nOutput:\na.txt", "type.googleapis.com/gemini_coder.Step"))],
        [101, blob(message("internal bookkeeping", "internal bookkeeping"))],
        [15, blob(message("bot-d1cc57b2", "sessionID", uuid, "I'm running on **GPT**.", "User asks which model; the reasoning is longer than the reply itself.", "I'm running on **GPT**."))],
        [14, blob(message(uuid, "/plan Rename the project", "plan", "<PLAN>expanded instructions</PLAN>", " Rename the project", "command(*)"))],
      ]),
    ],
    calls: [{ kind: "transcript", summary, options: OPTIONS }],
  });
  const history = [
    { display: "First prompt", timestamp: Date.parse("2026-09-30T10:00:00.000Z"), workspace: WORK, conversationId: "old" },
    { display: "/btw hello", timestamp: Date.parse("2026-09-30T10:01:00.000Z"), workspace: WORK, conversationId: "old", type: "slash_command" },
    { display: "Other conversation", timestamp: Date.parse("2026-09-30T10:02:00.000Z"), workspace: WORK, conversationId: "other" },
    { display: "Second prompt", timestamp: Date.parse("2026-09-30T10:03:00.000Z"), workspace: WORK, conversationId: "old" },
  ];
  cases.push({
    name: "reference history fallback",
    tree: [
      { path: `${ROOT}/conversations/old.pb`, kind: "file", parts: [{ text: "binary" }] },
      { path: `${ROOT}/history.jsonl`, kind: "file", parts: [{ text: history.map((record) => JSON.stringify(record)).join("\n") }] },
    ],
    calls: [{ kind: "transcript", summary: { ...summary, id: "old" }, options: OPTIONS }],
  });
}

// ─── Listing ──────────────────────────────────────────────────────────────────

const FOLDERS = [WORK, `${WORK}/`, "<base>/store/my app", "<base>/store/wörk 日本", "<base>/store/elsewhere", "<base>/project", "/"];
const URIS = [
  ...FOLDERS.map(fileUrl),
  "file://localhost<base>/store/work",
  "file://LOCALHOST<base>/store/elsewhere",
  "file://host.example/share",
  "file:///a%2Fb",
  "file:///a%5Cb",
  "file:<base>/store/work",
  "file:relative/path",
  "file:",
  "file:///%ff",
  "file:///%zz%",
  "file:///a/../b/./c",
  "file:///a?query#fragment",
  "file:///C:/Users/me",
  "file:///c|/x",
  "file://C:/x",
  "file:////double",
  "file:\\\\server\\share",
  "file:///tab\there",
  "file:///%00nul",
  "file:///%C3%A9t%C3%A9",
  "file:///é space",
  "file://a b/x",
  "file://[::1]/x",
  "file:/x/%2e%2E/y",
  "FILE:///upper",
  "http://example.test/x",
  "/plain/path",
];

function workspaceUris(): unknown {
  switch (int(random, 0, 9)) {
    case 0:
      return "not json";
    case 1:
      return JSON.stringify({ uris: [] });
    case 2:
      return JSON.stringify([5, null, fileUrl(WORK)]);
    case 3:
      return pick(random, [null, 7, ""]);
    case 4:
      return JSON.stringify([]);
    default:
      return JSON.stringify(Array.from({ length: int(random, 1, 3) }, () => pick(random, URIS)));
  }
}

const TIMES = [
  "2026-09-30 02:59:07.896083311+00:00",
  "2026-09-30 04:00:00.5+00:00",
  "2026-09-30 05:00:00+00:00",
  "2026-09-30 05:00:00+05:45",
  "2026-09-30 05:00:00",
  "2026-09-30T05:00:00.123456789Z",
  "  2026-10-01 05:00:00Z  ",
  "2026-10-01",
  "2026-10-02 23:59:59.9999-03:00",
  "2026-10-03 12:00:00.123+0100",
  "garbage",
  "",
  "2026-13-01 00:00:00+00:00",
  "+275760-09-13 00:00:00Z",
  1790000000,
  1790000000.5,
  null,
];

let clock = Date.parse("2026-09-30T10:00:00.000Z");
const nextTime = () => {
  clock += int(random, 1, 90) * 60_000 + int(random, 0, 999);
  return new Date(clock).toISOString().replace("T", " ").replace("Z", "+00:00");
};

function randomRows(count: number): Array<Record<string, unknown>> {
  const used = new Set<unknown>();
  return Array.from({ length: count }, (_, index) => {
    let id: unknown = pick(random, [`conv-${index}`, `conv-${index}`, `conv-${index}`, "", "  ", 12, null]);
    if (used.has(id)) id = `conv-${index}`;
    used.add(id);
    return {
      conversation_id: id,
      title: pick(random, ["", ...HOSTILE]),
      preview: pick(random, ["", "", ...HOSTILE]),
      step_count: pick(random, [3, 3, 3, 0, -1, "2"]),
      last_modified_time: random() < 0.7 ? nextTime() : pick(random, TIMES),
      workspace_uris: workspaceUris(),
      nesting_depth: pick(random, [0, 0, 0, 1]),
      killed: pick(random, [0, 0, 0, 1]),
    };
  });
}

const scopes = [
  { kind: "all" },
  { kind: "workspace", root: WORK },
  { kind: "workspace", root: `${WORK}/` },
  { kind: "workspace", root: "<base>/store/my app" },
  { kind: "workspace", root: "<base>/project" },
  { kind: "workspace", root: "." },
];

for (let index = 0; index < 40; index += 1) {
  cases.push({ name: `random listing ${index}`, tree: [summaries(randomRows(int(random, 0, 10)), LOOSE_SUMMARY_SCHEMA), { path: "work", kind: "dir" }], calls: scopes.map((scope) => ({ kind: "list", scope, options: OPTIONS })) });
}

{
  const rows = () => randomRows(6).map((row) => ({ ...row, step_count: 3, workspace_uris: JSON.stringify([fileUrl(WORK)]), conversation_id: `c-${String(row.conversation_id)}` }));
  const variants: Array<[string, string]> = [
    ["no optional columns", "CREATE TABLE conversation_summaries (conversation_id, title, step_count, last_modified_time, workspace_uris)"],
    ["no preview column", "CREATE TABLE conversation_summaries (conversation_id, title, step_count, last_modified_time, workspace_uris, nesting_depth, killed)"],
    ["a required column missing", "CREATE TABLE conversation_summaries (conversation_id, title, preview, step_count, workspace_uris)"],
    ["another table", "CREATE TABLE summaries (conversation_id, title, preview, step_count, last_modified_time, workspace_uris)"],
  ];
  for (const [name, schema] of variants) cases.push({ name, tree: [summaries(rows(), schema)], calls: [{ kind: "list", scope: { kind: "all" }, options: OPTIONS }] });
  cases.push({ name: "not a database", tree: [{ path: `${ROOT}/conversation_summaries.db`, kind: "file", parts: [{ text: "not a database" }] }], calls: [{ kind: "list", scope: { kind: "all" }, options: OPTIONS }] });
  cases.push({ name: "a folder named like the database", tree: [{ path: `${ROOT}/conversation_summaries.db`, kind: "dir" }], calls: [{ kind: "list", scope: { kind: "all" }, options: OPTIONS }] });
  cases.push({ name: "the home override", tree: [{ ...summaries(rows()), path: `other/.gemini/antigravity-cli/conversation_summaries.db` }], calls: [
    { kind: "list", scope: { kind: "all" }, options: { home: "<base>/store/other", env: { HOME: "<base>/store/home" } } },
    { kind: "list", scope: { kind: "all" }, options: { env: { HOME: "<base>/store/other" } } },
    { kind: "list", scope: { kind: "all" }, options: { env: { HOME: "<base>/store/home", USERPROFILE: "<base>/store/other" } } },
  ] });
}

cases.push({
  name: "every time spelling",
  tree: [summaries(TIMES.map((time, index) => ({ conversation_id: `t${index}`, title: `time ${index}`, preview: "", step_count: 1, last_modified_time: time, workspace_uris: JSON.stringify([fileUrl(WORK)]), nesting_depth: 0, killed: 0 })), LOOSE_SUMMARY_SCHEMA)],
  calls: [{ kind: "list", scope: { kind: "all" }, options: OPTIONS }],
});
cases.push({
  name: "every folder spelling",
  tree: [summaries(URIS.map((uri, index) => ({ conversation_id: `u${index}`, title: `uri ${index}`, preview: "", step_count: 1, last_modified_time: `2026-09-30 05:00:${String(index).padStart(2, "0")}+00:00`, workspace_uris: JSON.stringify([uri]), nesting_depth: 0, killed: 0 })), LOOSE_SUMMARY_SCHEMA), { path: "work", kind: "dir" }],
  calls: scopes.map((scope) => ({ kind: "list", scope, options: OPTIONS })),
});

// ─── Transcripts ──────────────────────────────────────────────────────────────

const STEP_STRINGS = [
  ...HOSTILE,
  uuid,
  `${uuid} with words`,
  "BOT-upper",
  "call_99",
  "run_command",
  "read-file",
  "9bad name",
  "toolSummary",
  "toolAction",
  '{"CommandLine":"git status","Cwd":"/w"}',
  '{"AbsolutePath":"/w/a.ts"}',
  '{"TargetFile":"/w/b.ts","Content":"x"}',
  '{"Url":"https://example.test"}',
  '{"Query":"search me"}',
  '{"Other":1}',
  "  {not json",
  "[1,2]",
  "file:///w/a.ts",
  "type.googleapis.com/x",
  "The command exited with code 0.\nOutput:\nok",
  "Reply text that repeats",
];

function randomPayload(): unknown {
  const strings: Array<string | number[]> = Array.from({ length: int(random, 0, 9) }, () => pick(random, STEP_STRINGS));
  if (random() < 0.3) {
    const reply = pick(random, HOSTILE.slice(3));
    strings.push(reply, pick(random, STEP_STRINGS), reply);
  }
  if (random() < 0.3) strings.splice(int(random, 0, strings.length), 0, "call_7", pick(random, ["run_command", "view_file", "bad name", "x"]));
  if (random() < 0.3) strings.push("toolSummary", pick(random, ["Summary of the tool", "", "  "]));
  if (random() < 0.2) strings.push(message("nested text", "nested text"));
  let bytes = message(...strings);
  switch (int(random, 0, 12)) {
    case 0:
      bytes = [...bytes, (9 << 3) | 0, 0x96, 0x01];
      break;
    case 1:
      bytes = [...bytes, (10 << 3) | 1, 1, 2, 3];
      break;
    case 2:
      bytes = [...bytes.slice(0, Math.max(0, bytes.length - 2))];
      break;
    case 3:
      bytes = [...field(1, [0xff, 0xfe]), ...bytes];
      break;
    case 4:
      bytes = [...field(2, [0xef, 0xbb, 0xbf, 0x41]), ...field(3, [0xef, 0xbb, 0xbf]), ...bytes];
      break;
    case 5:
      return pick(random, [null, "text payload", 5]);
  }
  return blob(bytes);
}

for (let index = 0; index < 50; index += 1) {
  const id = pick(random, ["conv", "conv", "with space", "é😀"]);
  const rows: Array<[unknown, unknown, number?]> = Array.from({ length: int(random, 0, 10) }, () => [pick(random, [14, 14, 15, 15, 15, 132, 132, 101, "14", 15.0, null, "x"]), randomPayload()]);
  if (random() < 0.3) rows.reverse().forEach((row, n) => (row[2] = rows.length - n));
  const tree: Entry[] = [];
  if (random() < 0.85) tree.push(random() < 0.1 ? { path: `${ROOT}/conversations/${id}.db`, kind: "sqlite", statements: [["CREATE TABLE other (x)"]] } : steps(id, rows, "CREATE TABLE steps (idx integer PRIMARY KEY, step_type, status, step_payload)"));
  if (random() < 0.6) {
    const lines = Array.from({ length: int(random, 0, 6) }, () =>
      pick(random, [
        JSON.stringify({ display: pick(random, HOSTILE), timestamp: pick(random, [Date.parse("2026-09-30T10:00:00Z") + int(random, 0, 1e7), undefined, "1", 1.5]), conversationId: pick(random, [id, id, "other"]) }),
        JSON.stringify({ display: "/cmd", conversationId: id, type: "slash_command" }),
        JSON.stringify({ display: 5, conversationId: id }),
        "{bad",
        ...(random() < 0.05 ? [JSON.stringify({ display: "far future", conversationId: id, timestamp: 9e15 })] : []),
      ]),
    );
    tree.push({ path: `${ROOT}/history.jsonl`, kind: "file", parts: [{ text: `${random() < 0.1 ? "\uFEFF" : ""}${lines.join(pick(random, ["\n", "\r\n"]))}` }] });
  }
  cases.push({ name: `random transcript ${index}`, tree, calls: [{ kind: "transcript", summary: { source: pick(random, ["antigravity", "google"]), id, title: "t", cwd: null, updatedAt: "2026-09-30T00:00:00.000Z" }, options: OPTIONS }] });
}

// Hardening: a conversation id that is not plain letters, digits, `_` and `-` reads nothing, not
// even the prompt history, however the path it names would resolve. Appended after the seeded
// cases so they do not shift.
{
  const hardenSummary = { source: "antigravity", title: "bad", cwd: null, updatedAt: "2026-09-30T00:00:00.000Z" };
  const hardenHistory = (id: string) => ({ path: `${ROOT}/history.jsonl`, kind: "file", parts: [{ text: JSON.stringify({ display: "A prompt", timestamp: Date.parse("2026-09-30T10:00:00Z"), conversationId: id }) }] });
  for (const id of ["../../etc/passwd", "../x", "a/b", "a\\b", ".", "..", "a.b", "with space", "a\n", "é", "ok_id-1", "OK"]) {
    cases.push({
      name: `hardened transcript id ${JSON.stringify(id)}`,
      tree: [
        steps("ok_id-1", [[14, blob(message("3bbf88f9-ca08-4a09-ae3f-178193e8c5e3", "typed text", "typed text", "command(*)"))]]),
        hardenHistory(id),
      ],
      calls: [{ kind: "transcript", summary: { ...hardenSummary, id }, options: OPTIONS }],
    });
  }
}

// ─── Run ──────────────────────────────────────────────────────────────────────

type Outcome = { ok: unknown } | { error: string };
async function outcome(run: () => Promise<unknown>): Promise<Outcome> {
  try {
    return { ok: scrub(await run(), base) };
  } catch (error) {
    return { error: errorMessage(error, base) };
  }
}

let checks = 0;
const out = [];
for (const testCase of cases) {
  build(base, unscrub(testCase.tree, base));
  const before = snapshot(base);
  const results: unknown[] = [];
  for (const call of testCase.calls) {
    results.push(
      await outcome(() =>
        call.kind === "list"
          ? agy.listAntigravitySessions(unscrub(call.scope, base), unscrub(call.options, base))
          : agy.readAntigravityTranscript(unscrub(call.summary, base), unscrub(call.options, base)),
      ),
    );
    checks += 1;
  }
  const after = snapshot(base);
  out.push({ ...testCase, results, touched: after.filter((line) => !before.includes(line)) });
}
console.log(`${cases.length} cases, ${checks} results`);
writeGolden("core", "external_sessions_antigravity.json", { cases: out });

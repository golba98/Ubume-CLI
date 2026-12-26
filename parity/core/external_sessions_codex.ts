/**
 * Goldens for `core/externalSessions/codexSessions.ts`: synthetic Codex homes (thread-index
 * databases with familiar and unfamiliar schemas, rollout trees with damaged, huge and hostile
 * JSONL) listed in several scopes, and every listed session read back as a transcript.
 */
import { join } from "node:path";
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";
import {
  build,
  type Entry,
  errorMessage,
  HOSTILE,
  type Part,
  scrub,
  snapshot,
  type Statement,
  unscrub,
} from "./external_sessions_lib.ts";

const base = isolate();
process.env.TZ = "Asia/Kolkata";
process.chdir(join(base, "project"));
const codex = await import(oracle("src/core/externalSessions/codexSessions.ts"));
const random = rng(20261208);

const WORK = "<base>/store/work";
const CWDS = [
  WORK,
  `${WORK}/`,
  "<base>/store/elsewhere",
  "<base>/store/wörk space/日本",
  "<base>/project",
  "project",
  "",
  "   ",
];
const IDS = ["019a-1", "019a-2", "019a-3", "019a-4", "019a-5", "-dash", "id with space", "é😀"];
let clock = Date.parse("2026-09-30T10:00:00.000Z");
const nextTime = () => {
  clock += int(random, 1, 90) * 60_000 + int(random, 0, 999);
  return clock;
};

type Call =
  | { kind: "list"; scope: unknown; options: unknown }
  | { kind: "transcript"; summary: unknown };
type Case = { name: string; tree: Entry[]; calls: Call[] };

const cases: Case[] = [];

// ─── Thread index ─────────────────────────────────────────────────────────────

const FULL_SCHEMA =
  "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, source TEXT NOT NULL, cwd TEXT NOT NULL, title TEXT NOT NULL, archived INTEGER NOT NULL DEFAULT 0, first_user_message TEXT NOT NULL DEFAULT '', model TEXT, name TEXT, updated_at_ms INTEGER)";

const LOOSE_SCHEMA =
  "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT, created_at INTEGER, updated_at INTEGER, source TEXT, cwd TEXT, title TEXT, archived INTEGER DEFAULT 0, first_user_message TEXT DEFAULT '', model TEXT, name TEXT, updated_at_ms INTEGER)";

function threadRows(count: number, rolloutPaths: string[]): Array<Record<string, unknown>> {
  const used = new Set<unknown>();
  return Array.from({ length: count }, (_, index) => {
    let id: unknown = pick(random, [`thread-${index}`, `thread-${index}`, `thread-${index}`, "", "  ", 42]);
    if (used.has(id)) id = `thread-${index}`;
    used.add(id);
    const ms = nextTime();
    const updatedMs = pick(random, [
      ms,
      ms,
      ms,
      ms + 0.5,
      null,
      -1500,
      0,
      ...(random() < 0.05 ? [9e15] : []),
    ]);
    return {
      id,
      rollout_path: pick(random, ["", ...rolloutPaths, "<base>/store/missing.jsonl"]),
      created_at: 0,
      updated_at: pick(random, [Math.floor(ms / 1000), `${Math.floor(ms / 1000)}`, " 17e8 ", "0x10", "soon", null]),
      source: pick(random, ["cli", "exec", "vscode"]),
      cwd: pick(random, CWDS),
      title: pick(random, HOSTILE),
      archived: random() < 0.15 ? 1 : 0,
      first_user_message: pick(random, HOSTILE),
      model: pick(random, [null, "gpt-6.1", " ", "o9"]),
      name: pick(random, [null, null, "Named thread", "", "  ", ...HOSTILE.slice(4, 9)]),
      updated_at_ms: updatedMs,
    };
  });
}

function stateDb(
  path: string,
  rows: Array<Record<string, unknown>>,
  schema = LOOSE_SCHEMA,
  wal = false,
): Entry {
  const columns = [...schema.matchAll(/(\w+) (?:TEXT|INTEGER)/g)].map((match) => match[1]!);
  const statements: Statement[] = [[schema]];
  for (const row of rows) {
    const present = columns.filter((column) => column in row);
    statements.push([
      `INSERT INTO ${/CREATE TABLE (\w+)/.exec(schema)![1]} (${present.join(", ")}) VALUES (${present.map(() => "?").join(", ")})`,
      ...present.map((column) => row[column] as string | number | null),
    ]);
  }
  return { path, kind: "sqlite", statements, wal };
}

const message = (role: string, text: unknown, timestamp: unknown = "2026-09-30T10:00:01.000Z") => ({
  timestamp,
  type: "response_item",
  payload: {
    type: "message",
    role,
    content:
      typeof text === "string"
        ? [{ type: role === "assistant" ? "output_text" : "input_text", text }]
        : text,
  },
});
const meta = (id: unknown, cwd: unknown) => ({
  timestamp: "2026-09-30T10:00:00.000Z",
  type: "session_meta",
  payload: { id, cwd, source: "cli", base_instructions: { text: "long instructions" } },
});

function randomRecord(): unknown {
  const callId = pick(random, ["c1", "c2", "c3", "", undefined]);
  const timestamp = pick(random, ["2026-09-30T10:00:02.000Z", "", "  ", 17, null, undefined, "yesterday"]);
  switch (int(random, 0, 17)) {
    case 0:
      return message("user", pick(random, HOSTILE), timestamp);
    case 1:
      return message("assistant", pick(random, HOSTILE), timestamp);
    case 2:
      return message("user", [
        { type: "input_text", text: pick(random, HOSTILE) },
        { type: "input_image", image_url: "data:" },
        { type: "input_text", text: pick(random, HOSTILE) },
        "loose",
      ]);
    case 3:
      return message(pick(random, ["assistant", "user"]), pick(random, HOSTILE), timestamp);
    case 4:
      return {
        timestamp,
        type: "response_item",
        payload: {
          type: "function_call",
          name: pick(random, ["exec_command", "shell", "", undefined, "日本"]),
          call_id: callId,
          arguments: pick(random, [
            JSON.stringify({ cmd: pick(random, HOSTILE) }),
            JSON.stringify({ command: ["bash", "-lc", pick(random, HOSTILE), 7, null] }),
            JSON.stringify({ cmd: null, command: "fallback command" }),
            JSON.stringify({ cmd: 5 }),
            JSON.stringify([1, 2]),
            "{broken",
            pick(random, HOSTILE),
            undefined,
          ]),
        },
      };
    case 5:
      return {
        timestamp,
        type: "response_item",
        payload: {
          type: "custom_tool_call",
          name: pick(random, ["apply_patch", "exec"]),
          call_id: callId,
          input: pick(random, [
            "*** Begin Patch\n*** End Patch",
            'const r = await tools.exec_command({cmd:"git status --short", yield_time_ms: 1000});',
            'tools.exec_command({ cmd : "echo \\"hi\\" \\u00e9 \\q" })',
            'x({cmd:"line\nbreak"})',
            'no_cmd({cmdx:"a"})',
            '({cmd:""})',
            pick(random, HOSTILE),
          ]),
        },
      };
    case 6:
      return {
        timestamp,
        type: "response_item",
        payload: {
          type: "local_shell_call",
          call_id: callId,
          action: pick(random, [
            { command: ["ls", "-la", 3, null, true, ["n", "e"], { o: 1 }] },
            { command: "not-array" },
            null,
          ]),
        },
      };
    case 7:
    case 8:
      return {
        timestamp,
        type: "response_item",
        payload: {
          type: pick(random, ["function_call_output", "custom_tool_call_output", "local_shell_call_output"]),
          call_id: callId,
          output: pick(random, [
            "plain output",
            JSON.stringify({ output: "wrapped output", metadata: { exit_code: 0 } }),
            JSON.stringify({ output: 5 }),
            { content: "content output", exit_code: pick(random, [0, 1, -0, "0"]) },
            { exit_code: 2 },
            [{ type: "input_text", text: "a" }, { type: "output_text", text: "b" }, { type: "other", text: "c" }],
            "   ",
            pick(random, HOSTILE),
            42,
          ]),
          ...(random() < 0.5 ? { exit_code: pick(random, [0, 1, 127, "1", null]) } : {}),
        },
      };
    case 9:
      return { timestamp, type: "compacted", payload: { message: pick(random, [...HOSTILE, 5]) } };
    case 10:
      return { timestamp, type: "event_msg", payload: { type: "agent_message", message: "dup" } };
    case 11:
      return { timestamp, type: "response_item", payload: { type: "reasoning", summary: [] } };
    case 12:
      return { timestamp, type: "response_item", payload: pick(random, [null, "string", [1]]) };
    case 13:
      return pick(random, ["{not json", "[1,2]", "null", "42", '"str"', "", "   ", "{\"type\":\"response_item\""]);
    case 14:
      return message("developer", "system rules");
    case 15:
      return { type: "response_item", payload: { type: "message", role: "assistant", content: "string content" } };
    case 16:
      return message("user", "# AGENTS.md instructions for /x\n\n<INSTRUCTIONS>r</INSTRUCTIONS>");
    default:
      return message("user", pick(random, HOSTILE));
  }
}

function jsonl(records: unknown[], options: { separator?: string; bom?: boolean; trailing?: boolean } = {}): Part[] {
  const separator = options.separator ?? "\n";
  const text = records
    .map((record) => (typeof record === "string" ? record : JSON.stringify(record)))
    .join(separator);
  return [{ text: `${options.bom ? "﻿" : ""}${text}${options.trailing === false ? "" : separator}` }];
}

function randomRollout(id: string): unknown[] {
  const records: unknown[] = [];
  if (random() < 0.15) records.push(randomRecord());
  if (random() < 0.9) records.push(meta(random() < 0.9 ? id : pick(random, ["", 5, null]), pick(random, CWDS)));
  else records.push({ type: "session_meta", payload: "not a record" });
  const count = int(random, 0, 14);
  for (let index = 0; index < count; index += 1) records.push(randomRecord());
  return records;
}

const SEPARATORS = ["\n", "\n", "\n", "\r\n", "\r", " "];

function rolloutTree(home: string, count: number): Entry[] {
  const entries: Entry[] = [];
  for (let index = 0; index < count; index += 1) {
    const id = random() < 0.85 ? `rollout-id-${index}` : pick(random, IDS);
    const day = pick(random, ["2026/09/30", "2026/10/01", "2025/01/02", "deep/a/b/c"]);
    const name = pick(random, [
      `rollout-2026-09-30T10-00-0${index}-${id}.jsonl`,
      `rollout-${index}.jsonl`,
      `rollout-${index} space é.jsonl`,
      `notes-${index}.jsonl`,
      `rollout-${index}.json`,
    ]);
    entries.push({
      path: `${home}/sessions/${day}/${name}`,
      kind: "file",
      parts: jsonl(randomRollout(id), {
        separator: pick(random, SEPARATORS),
        bom: random() < 0.08,
        trailing: random() < 0.8,
      }),
      mtime: nextTime(),
    });
  }
  return entries;
}

function sessionIndex(home: string, ids: string[]): Entry {
  const lines = ids.map((id) =>
    random() < 0.7
      ? JSON.stringify({ id, thread_name: pick(random, HOSTILE), updated_at: "2026-09-30T11:00:00Z" })
      : pick(random, ["{bad", JSON.stringify({ id, thread_name: 5 }), JSON.stringify({ thread_name: "no id" })]),
  );
  return {
    path: `${home}/session_index.jsonl`,
    kind: "file",
    parts: [{ text: `${random() < 0.2 ? "﻿" : ""}${lines.join("\n")}\n` }],
  };
}

const scopes = [
  { kind: "all" },
  { kind: "workspace", root: WORK },
  { kind: "workspace", root: `${WORK}/` },
  { kind: "workspace", root: "<base>/project" },
  { kind: "workspace", root: "." },
  { kind: "workspace", root: "<base>/store/wörk space/日本" },
];

function listAndRead(name: string, tree: Entry[], options: unknown, scopeList = scopes): Case {
  return {
    name,
    tree,
    calls: scopeList.map((scope) => ({ kind: "list" as const, scope, options })),
  };
}

// The reference tests' own fixtures.
{
  const home = "codex";
  const rows = [
    { id: "t-named", cwd: WORK, title: "Fix the build", name: "Build fix", first_user_message: "Fix the build", model: "gpt-6.1", updated_at_ms: Date.parse("2026-09-30T12:00:00.000Z") },
    { id: "t-plain", cwd: WORK, title: "Explain\nthe   parser", first_user_message: "Explain the parser", updated_at_ms: Date.parse("2026-09-30T11:00:00.000Z") },
    { id: "t-exec", cwd: WORK, source: "exec", title: "Ubume run", first_user_message: "Ubume run", updated_at_ms: Date.parse("2026-09-30T13:00:00.000Z") },
    { id: "t-archived", cwd: WORK, archived: 1, title: "Old", first_user_message: "Old", updated_at_ms: Date.parse("2026-09-30T14:00:00.000Z") },
    { id: "t-empty", cwd: WORK, title: "", first_user_message: "", updated_at_ms: Date.parse("2026-09-30T15:00:00.000Z") },
    { id: "t-other", cwd: "/elsewhere", title: "Other", first_user_message: "Other", updated_at_ms: Date.parse("2026-09-30T16:00:00.000Z") },
  ].map((row) => ({ rollout_path: "", created_at: 0, updated_at: Math.floor(row.updated_at_ms / 1000), source: "cli", archived: 0, ...row }));
  cases.push(
    listAndRead(
      "reference thread index",
      [stateDb(`${home}/state_5.sqlite`, rows, FULL_SCHEMA)],
      { env: { CODEX_HOME: "<base>/store/codex" } },
    ),
  );
  const fallback: Entry[] = [
    { path: `${home}/state_5.sqlite`, kind: "file", parts: [{ text: "not a database" }] },
    {
      path: `${home}/sessions/2026/09/30/rollout-2026-09-30T10-00-00-aaa.jsonl`,
      kind: "file",
      parts: jsonl([meta("aaa", WORK), message("user", "<environment_context>\n  <cwd>/work/app</cwd>\n</environment_context>"), message("user", "Add a settings page")]),
      mtime: Date.parse("2026-09-30T10:00:00.000Z"),
    },
    {
      path: `${home}/sessions/2026/09/30/rollout-2026-09-30T11-00-00-bbb.jsonl`,
      kind: "file",
      parts: jsonl([meta("bbb", WORK), message("user", "Rename things")]),
      mtime: Date.parse("2026-09-30T11:00:00.000Z"),
    },
    {
      path: `${home}/sessions/2026/09/30/rollout-2026-09-30T12-00-00-exec.jsonl`,
      kind: "file",
      parts: jsonl([meta("exec", WORK), message("user", "Ubume run")]),
      mtime: Date.parse("2026-09-30T10:30:00.000Z"),
    },
    {
      path: `${home}/sessions/2026/09/30/rollout-2026-09-30T13-00-00-empty.jsonl`,
      kind: "file",
      parts: jsonl([meta("empty", WORK)]),
      mtime: Date.parse("2026-09-30T13:00:00.000Z"),
    },
    {
      path: `${home}/session_index.jsonl`,
      kind: "file",
      parts: [{ text: `${JSON.stringify({ id: "bbb", thread_name: "Rename pass", updated_at: "2026-09-30T11:00:00Z" })}\n` }],
    },
  ];
  cases.push(listAndRead("reference rollout fallback", fallback, { env: { CODEX_HOME: "<base>/store/codex" } }));
  cases.push(listAndRead("missing store", [], { env: { CODEX_HOME: "<base>/store/codex/missing" } }));
}

// Store locations: CODEX_HOME, a blank CODEX_HOME, the home override and HOME.
{
  const tree = (home: string) => [
    {
      path: `${home}/sessions/2026/09/30/rollout-a.jsonl`,
      kind: "file" as const,
      parts: jsonl([meta("located", WORK), message("user", `found in ${home}`)]),
      mtime: nextTime(),
    },
  ];
  cases.push(listAndRead("CODEX_HOME wins", [...tree("codex"), ...tree("home/.codex")], { home: "<base>/store/home", env: { CODEX_HOME: " <base>/store/codex " } }, [{ kind: "all" }]));
  cases.push(listAndRead("blank CODEX_HOME falls back to the home override", tree("home/.codex"), { home: "<base>/store/home", env: { CODEX_HOME: "   " } }, [{ kind: "all" }]));
  cases.push(listAndRead("HOME from the environment", tree("h2/.codex"), { env: { HOME: "<base>/store/h2" } }, [{ kind: "all" }]));
  cases.push(listAndRead("USERPROFILE before HOME", tree("up/.codex"), { env: { HOME: "<base>/store/h2", USERPROFILE: "<base>/store/up" } }, [{ kind: "all" }]));
}

// Several state databases: the highest number wins; unfamiliar names are ignored.
{
  const rows = (label: string) => threadRows(3, []).map((row) => ({ ...row, first_user_message: label, title: label, archived: 0, id: `${label}-${String(row.id)}`, updated_at_ms: nextTime() }));
  cases.push(
    listAndRead(
      "newest state database",
      [
        stateDb("codex/state_3.sqlite", rows("three")),
        stateDb("codex/state_12.sqlite", rows("twelve")),
        stateDb("codex/state_x.sqlite", rows("x")),
        stateDb("codex/state_99.sqlite.bak", rows("bak")),
        stateDb("codex/state_٣٣.sqlite", rows("arabic digits")),
      ],
      { env: { CODEX_HOME: "<base>/store/codex" } },
      [{ kind: "all" }],
    ),
  );
  cases.push(
    listAndRead(
      "write-ahead-log database",
      [stateDb("codex/state_5.sqlite", rows("wal"), LOOSE_SCHEMA, true)],
      { env: { CODEX_HOME: "<base>/store/codex" } },
      [{ kind: "all" }],
    ),
  );
  cases.push(
    listAndRead(
      "a folder named like a database",
      [
        { path: "codex/state_7.sqlite", kind: "dir" },
        { path: "codex/sessions/rollout-1.jsonl", kind: "file", parts: jsonl([meta("from-rollout", WORK), message("user", "rollout")]), mtime: nextTime() },
      ],
      { env: { CODEX_HOME: "<base>/store/codex" } },
      [{ kind: "all" }],
    ),
  );
}

// Schemas: missing optional columns, a missing required column, another table.
{
  const schemas = [
    LOOSE_SCHEMA,
    "CREATE TABLE threads (id TEXT, rollout_path TEXT, updated_at INTEGER, source TEXT, cwd TEXT, title TEXT, archived INTEGER)",
    "CREATE TABLE threads (id TEXT, rollout_path TEXT, updated_at INTEGER, source TEXT, cwd TEXT, title TEXT, archived INTEGER, model TEXT, updated_at_ms INTEGER)",
    "CREATE TABLE threads (id TEXT, rollout_path TEXT, updated_at INTEGER, source TEXT, cwd TEXT, title TEXT, archived INTEGER, first_user_message TEXT, name TEXT)",
    "CREATE TABLE threads (id TEXT, rollout_path TEXT, updated_at INTEGER, source TEXT, cwd TEXT, archived INTEGER, first_user_message TEXT)",
    "CREATE TABLE sessions (id TEXT, rollout_path TEXT, updated_at INTEGER, source TEXT, cwd TEXT, title TEXT, archived INTEGER)",
  ];
  for (const [index, schema] of schemas.entries()) {
    const rollout = rolloutTree("codex", 3);
    const rolloutPaths = rollout.map((entry) => `<base>/store/${entry.path}`);
    cases.push(
      listAndRead(
        `schema ${index}`,
        [stateDb("codex/state_5.sqlite", threadRows(8, rolloutPaths), schema), ...rollout],
        { env: { CODEX_HOME: "<base>/store/codex" } },
      ),
    );
  }
}

// Random thread indexes, each with rollout files its rows may point at.
for (let index = 0; index < 30; index += 1) {
  const rollout = rolloutTree("codex", int(random, 0, 5));
  const rolloutPaths = rollout.map((entry) => `<base>/store/${entry.path}`);
  cases.push(
    listAndRead(
      `random index ${index}`,
      [stateDb("codex/state_5.sqlite", threadRows(int(random, 0, 12), rolloutPaths)), ...rollout],
      { env: { CODEX_HOME: "<base>/store/codex" } },
    ),
  );
}

// Random rollout trees with no usable index.
for (let index = 0; index < 45; index += 1) {
  const tree = rolloutTree("codex", int(random, 0, 9));
  if (random() < 0.6) {
    const ids = [...IDS, ...Array.from({ length: 9 }, (_, n) => `rollout-id-${n}`)];
    tree.push(sessionIndex("codex", ids.filter(() => random() < 0.5)));
  }
  if (random() < 0.2) tree.push({ path: "codex/sessions/rollout-dir.jsonl", kind: "dir" });
  if (random() < 0.2)
    tree.push({ path: "codex/sessions/rollout-link.jsonl", kind: "link", target: "<base>/store/codex/sessions/2026/09/30" });
  if (random() < 0.2) tree.push({ path: "codex/state_5.sqlite", kind: "file", parts: [{ text: "" }] });
  cases.push(listAndRead(`random rollouts ${index}`, tree, { env: { CODEX_HOME: "<base>/store/codex" } }));
}

// Huge rollouts: the first line or the prompt beyond the 512 KiB head.
{
  const huge = "h".repeat(1024);
  const filler = JSON.stringify({ type: "event_msg", payload: { type: "token_count", text: huge } });
  const big = (records: unknown[], fillerCount: number, tail: unknown[]): Part[] => [
    { text: `${records.map((record) => JSON.stringify(record)).join("\n")}\n` },
    { text: `${filler}\n`, repeat: fillerCount },
    { text: `${tail.map((record) => JSON.stringify(record)).join("\n")}\n` },
  ];
  const fill = (char: string, count: number): Part[] => [
    { text: char.repeat(1024), repeat: Math.floor(count / 1024) },
    { text: char.repeat(count % 1024) },
  ];
  const giantMeta = JSON.stringify({ ...meta("giant", WORK), payload: { id: "giant", cwd: WORK, base_instructions: { text: "@" } } }).split("@");
  cases.push(
    listAndRead(
      "huge rollouts",
      [
        { path: "codex/sessions/rollout-late-prompt.jsonl", kind: "file", parts: big([meta("late", WORK)], 520, [message("user", "too late")]), mtime: nextTime() },
        { path: "codex/sessions/rollout-early-prompt.jsonl", kind: "file", parts: big([meta("early", WORK), message("user", "early prompt")], 700, [message("assistant", "tail reply")]), mtime: nextTime() },
        { path: "codex/sessions/rollout-giant-meta.jsonl", kind: "file", parts: [{ text: giantMeta[0]! }, ...fill("i", 600 * 1024), { text: `${giantMeta[1]}\n${JSON.stringify(message("user", "after giant"))}\n` }], mtime: nextTime() },
        { path: "codex/sessions/rollout-edge.jsonl", kind: "file", parts: [{ text: `${JSON.stringify(meta("edge", WORK))}\n` }, ...fill(" ", 512 * 1024 - 200), { text: `\n${JSON.stringify(message("user", "straddles the head"))}\n` }], mtime: nextTime() },
      ],
      { env: { CODEX_HOME: "<base>/store/codex" } },
      [{ kind: "all" }],
    ),
  );
}

// Invalid UTF-8 and byte-order marks.
{
  const bad = Buffer.from([0xff, 0xe2, 0x82, 0x41, 0xc0, 0x80, 0xed, 0xa0, 0x80]).toString("base64");
  cases.push(
    listAndRead(
      "invalid bytes",
      [
        {
          path: "codex/sessions/rollout-bytes.jsonl",
          kind: "file",
          parts: [
            { text: `${JSON.stringify(meta("bytes", WORK))}\n{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"bad ` },
            { base64: bad },
            { text: ` bytes"}]}}\n` },
            { base64: bad },
            { text: `\n${JSON.stringify(message("assistant", "reply"))}\n` },
            { base64: Buffer.from([0xf0, 0x9f, 0x98]).toString("base64") },
          ],
          mtime: nextTime(),
        },
        {
          path: "codex/sessions/rollout-bom.jsonl",
          kind: "file",
          parts: jsonl([meta("bom", WORK), message("user", "after a byte-order mark")], { bom: true }),
          mtime: nextTime(),
        },
      ],
      { env: { CODEX_HOME: "<base>/store/codex" } },
      [{ kind: "all" }],
    ),
  );
}

// Transcripts of summaries the listing never produces.
cases.push({
  name: "transcripts without files",
  tree: [{ path: "codex/dir.jsonl", kind: "dir" }],
  calls: [
    { kind: "transcript", summary: { source: "codex", id: "x", title: "t", cwd: null, updatedAt: "2026-09-30T10:00:00.000Z" } },
    { kind: "transcript", summary: { source: "codex", id: "x", title: "t", cwd: null, updatedAt: "2026-09-30T10:00:00.000Z", filePath: "<base>/store/codex/none.jsonl" } },
    { kind: "transcript", summary: { source: "codex", id: "x", title: "t", cwd: null, updatedAt: "2026-09-30T10:00:00.000Z", filePath: "<base>/store/codex/dir.jsonl" } },
  ],
});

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
  const transcripts = new Map<string, Outcome>();
  for (const call of testCase.calls) {
    if (call.kind === "list") {
      const result = await outcome(() => codex.listCodexSessions(unscrub(call.scope, base), unscrub(call.options, base)));
      results.push(result);
      checks += 1;
      if ("ok" in result)
        for (const summary of result.ok as Array<Record<string, unknown>>) {
          const key = JSON.stringify(summary);
          if (!transcripts.has(key)) transcripts.set(key, await outcome(() => codex.readCodexTranscript(unscrub(summary, base))));
        }
    } else {
      results.push(await outcome(() => codex.readCodexTranscript(unscrub(call.summary, base))));
      checks += 1;
    }
  }
  const after = snapshot(base);
  out.push({
    ...testCase,
    results,
    transcripts: [...transcripts].map(([summary, result]) => ({ summary: JSON.parse(summary), result })),
    touched: after.filter((line) => !before.includes(line)),
  });
  checks += transcripts.size;
}
console.log(`${cases.length} cases, ${checks} results`);
writeGolden("core", "external_sessions_codex.json", { cases: out });

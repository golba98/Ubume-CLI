/**
 * Goldens for `core/externalSessions/vibeSessions.ts`: synthetic Mistral Vibe homes (a
 * `config.toml` that may move the session folder, one folder per session holding `meta.json`
 * and `messages.jsonl`) listed in several scopes and read back as transcripts, plus the
 * session-folder lookup on its own.
 */
import { join } from "node:path";
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";
import { build, type Entry, errorMessage, HOSTILE, type Part, scrub, snapshot, unscrub } from "./external_sessions_lib.ts";

const base = isolate();
process.env.TZ = "Asia/Kolkata";
process.chdir(join(base, "project"));
const vibe = await import(oracle("src/core/externalSessions/vibeSessions.ts"));
const random = rng(15092026);

const WORK = "<base>/store/work";
const VIBE = { env: { VIBE_HOME: "<base>/store/vibe", HOME: "<base>/store/home" } };

type Call =
  | { kind: "dir"; options: unknown }
  | { kind: "list"; scope: unknown; options: unknown }
  | { kind: "transcript"; summary: unknown };
type Case = { name: string; tree: Entry[]; calls: Call[] };
const cases: Case[] = [];

let clock = Date.parse("2026-09-30T10:00:00.000Z");
const nextTime = () => {
  clock += int(random, 1, 90) * 60_000 + int(random, 0, 999);
  return clock;
};
const jsonl = (records: unknown[], separator = "\n"): Part[] => [
  { text: records.map((record) => (typeof record === "string" ? record : JSON.stringify(record))).join(separator) },
];

function sessionEntries(dir: string, meta: unknown, messages: Part[] | null, mtime = nextTime()): Entry[] {
  const entries: Entry[] = [];
  if (meta !== undefined)
    entries.push({ path: `${dir}/meta.json`, kind: "file", parts: [{ text: typeof meta === "string" ? meta : JSON.stringify(meta) }] });
  else entries.push({ path: dir, kind: "dir" });
  if (messages) entries.push({ path: `${dir}/messages.jsonl`, kind: "file", parts: messages, mtime });
  return entries;
}

// ─── The reference test's fixture ─────────────────────────────────────────────

{
  const tree: Entry[] = [{ path: "vibe/config.toml", kind: "file", parts: [{ text: '[session_logging]\nsave_dir = "saved"\n' }] }];
  const time = nextTime();
  for (const [id, cwd] of [["a", "<base>/store/work"], ["b", "<base>/store/other"]] as const) {
    tree.push(
      ...sessionEntries(
        `vibe/saved/${id}`,
        { session_id: id, environment: { working_directory: cwd }, config: { active_model: "chosen" } },
        jsonl([
          { role: "system", content: "rules" },
          { role: "user", content: "fix it" },
          { role: "assistant", content: "checking", tool_calls: [{ function: { name: "read_file", arguments: '{"path":"a.ts"}' } }] },
          { role: "tool", name: "read_file", content: "source" },
          { role: "assistant", content: "done" },
        ]),
        time,
      ),
    );
  }
  tree.push({ path: "vibe/saved/corrupt/meta.json", kind: "file", parts: [{ text: "broken" }] });
  cases.push({
    name: "reference fixture",
    tree,
    calls: [
      { kind: "dir", options: VIBE },
      { kind: "list", scope: { kind: "all" }, options: VIBE },
      { kind: "list", scope: { kind: "workspace", root: `${WORK}/` }, options: VIBE },
    ],
  });
}

// ─── Where the sessions live ──────────────────────────────────────────────────

const CONFIGS = [
  null,
  '[session_logging]\nsave_dir = "saved"\n',
  '[session_logging]\nsave_dir = "<base>/store/absolute"\n',
  '[session_logging]\nsave_dir = "~/tilde"\n',
  '[session_logging]\nsave_dir = "~"\n',
  '[session_logging]\nsave_dir = "~\\\\back"\n',
  '[session_logging]\nsave_dir = "~user/x"\n',
  '[session_logging]\nsave_dir = "../up"\n',
  '[session_logging]\nsave_dir = "  "\n',
  '[session_logging]\nsave_dir = 5\n',
  "session_logging = 5\n",
  '[other]\nsave_dir = "saved"\n',
  "[session_logging\nbroken",
  'save_dir = "top-level"\n',
  "﻿[session_logging]\nsave_dir = \"saved\"\n",
];
const HOMES = [
  { env: { VIBE_HOME: "<base>/store/vibe", HOME: "<base>/store/home" } },
  { env: { VIBE_HOME: "  <base>/store/vibe  ", HOME: "<base>/store/home" } },
  { env: { VIBE_HOME: "   ", HOME: "<base>/store/home" } },
  { home: "<base>/store/home", env: {} },
  { home: "<base>/store/home$&", env: {} },
  { env: { HOME: "<base>/store/home", USERPROFILE: "<base>/store/profile" } },
  { env: { VIBE_HOME: "relative-vibe", HOME: "<base>/store/home" } },
];
for (const [index, config] of CONFIGS.entries()) {
  for (const options of HOMES) {
    const tree: Entry[] = [];
    if (config !== null)
      for (const home of ["vibe", "home/.vibe", "home$&/.vibe", "profile/.vibe"]) tree.push({ path: `${home}/config.toml`, kind: "file", parts: [{ text: config }] });
    cases.push({ name: `config ${index} ${JSON.stringify(options)}`, tree, calls: [{ kind: "dir", options }] });
  }
}
cases.push({ name: "config is a folder", tree: [{ path: "vibe/config.toml", kind: "dir" }], calls: [{ kind: "dir", options: VIBE }, { kind: "list", scope: { kind: "all" }, options: VIBE }] });
cases.push({ name: "VIBE_HOME is a file", tree: [{ path: "vibe", kind: "file", parts: [{ text: "x" }] }], calls: [{ kind: "dir", options: VIBE }, { kind: "list", scope: { kind: "all" }, options: VIBE }] });
cases.push({ name: "broken config stops the listing", tree: [{ path: "vibe/config.toml", kind: "file", parts: [{ text: "a = = 1" }] }], calls: [{ kind: "list", scope: { kind: "all" }, options: VIBE }] });
cases.push({ name: "session folder is a file", tree: [{ path: "vibe/logs/session", kind: "file", parts: [{ text: "x" }] }], calls: [{ kind: "list", scope: { kind: "all" }, options: VIBE }] });
cases.push({ name: "no store", tree: [], calls: [{ kind: "list", scope: { kind: "all" }, options: VIBE }] });
cases.push({
  name: "relative session folder",
  tree: [
    { path: "vibe/config.toml", kind: "file", parts: [{ text: '[session_logging]\nsave_dir = "../../project/rel"\n' }] },
    ...sessionEntries("../project/rel/s1", { session_id: "rel", environment: { working_directory: "<base>/project" } }, jsonl([{ role: "user", content: "relative" }])),
  ],
  calls: [
    { kind: "list", scope: { kind: "all" }, options: VIBE },
    { kind: "list", scope: { kind: "workspace", root: "." }, options: VIBE },
  ],
});
cases.push({
  name: "relative VIBE_HOME",
  tree: [...sessionEntries("../project/relative-vibe/logs/session/s1", { session_id: "relhome", environment: { working_directory: "." } }, jsonl([{ role: "user", content: "relative home" }]))],
  calls: [{ kind: "list", scope: { kind: "all" }, options: { env: { VIBE_HOME: "relative-vibe" } } }],
});

// ─── Random stores ────────────────────────────────────────────────────────────

const CWDS = [WORK, `${WORK}/`, "<base>/store/elsewhere", "<base>/store/wörk 日本", "<base>/project", ".", "", "  ", 5, null];

function randomContent(): unknown {
  return pick(random, [
    pick(random, HOSTILE),
    pick(random, HOSTILE),
    [{ type: "text", text: pick(random, HOSTILE) }, { text: pick(random, HOSTILE) }, { type: "image_url" }, "loose", { text: 5 }],
    [],
    null,
    5,
    { text: "object content" },
  ]);
}

function randomMessage(): unknown {
  switch (int(random, 0, 9)) {
    case 0:
      return pick(random, ["{bad", "[1]", "null", "", "  "]);
    case 1:
      return {
        role: "assistant",
        content: randomContent(),
        tool_calls: pick(random, [
          [{ function: { name: pick(random, ["read_file", "", " ", 5]), arguments: pick(random, ['{"path":"a.ts"}', "", "  ", null, pick(random, HOSTILE)]) } }, { function: "not a record" }, "loose", { id: "no function" }],
          "not an array",
          [],
        ]),
      };
    case 2:
      return { role: "tool", name: pick(random, ["bash", "", "  ", undefined, 5]), content: randomContent() };
    default:
      return { role: pick(random, ["user", "user", "assistant", "system", "tool", "developer", 5, null, undefined, ["a", "b"], { r: 1 }, true]), content: randomContent() };
  }
}

function randomMeta(id: string): unknown {
  switch (int(random, 0, 14)) {
    case 0:
      return "{broken";
    case 1:
      return "[]";
    case 2:
      return { environment: { working_directory: WORK } };
    case 3:
      return { session_id: "   " };
    default:
      return {
        session_id: id,
        ...(random() < 0.4 ? { title: pick(random, HOSTILE) } : {}),
        ...(random() < 0.8 ? { environment: pick(random, [{ working_directory: pick(random, CWDS) }, "env", null]) } : {}),
        ...(random() < 0.5 ? { model: pick(random, ["mistral-large", "", " ", 5]) } : {}),
        ...(random() < 0.6 ? { config: pick(random, [{ active_model: pick(random, ["devstral", "", 5]) }, "config"]) } : {}),
        ...(random() < 0.5 ? { total_messages: pick(random, [0, 3, 12, "5", null]) } : {}),
      };
  }
}

for (let index = 0; index < 60; index += 1) {
  const tree: Entry[] = [];
  const sharedTime = nextTime();
  const count = int(random, 0, 8);
  for (let n = 0; n < count; n += 1) {
    const id = pick(random, [`session-${n}`, `session-${n}`, `Session-${n}`, `é-${n}`, `${n}`]);
    const folder = pick(random, [`s${n}`, `s ${n} é`, `日本${n}`]);
    const messages = random() < 0.9 ? jsonl(Array.from({ length: int(random, 0, 9) }, randomMessage), pick(random, ["\n", "\n", "\r\n", "\r", " "])) : null;
    tree.push(...sessionEntries(`vibe/logs/session/${folder}`, randomMeta(id), messages, random() < 0.2 ? sharedTime : nextTime()));
  }
  if (random() < 0.3) tree.push({ path: "vibe/logs/session/stray.json", kind: "file", parts: [{ text: "{}" }] });
  if (random() < 0.2) tree.push({ path: "vibe/logs/session/messages-dir/meta.json", kind: "file", parts: [{ text: JSON.stringify({ session_id: "dir-messages" }) }] }, { path: "vibe/logs/session/messages-dir/messages.jsonl", kind: "dir" });
  cases.push({
    name: `random ${index}`,
    tree,
    calls: [
      { kind: "list", scope: { kind: "all" }, options: VIBE },
      { kind: "list", scope: { kind: "workspace", root: WORK }, options: VIBE },
      { kind: "list", scope: { kind: "workspace", root: "<base>/project" }, options: VIBE },
    ],
  });
}

{
  const big = { text: `${JSON.stringify({ role: "system", content: "s".repeat(1000) })}\n`, repeat: 80 };
  cases.push({
    name: "huge sessions",
    tree: [
      ...sessionEntries("vibe/logs/session/late", { session_id: "late" }, [big, { text: JSON.stringify({ role: "user", content: "late prompt" }) }]),
      ...sessionEntries("vibe/logs/session/early", { session_id: "early" }, [{ text: `${JSON.stringify({ role: "user", content: [{ text: "early" }, { text: "prompt" }] })}\n` }, big]),
      ...sessionEntries("vibe/logs/session/empty", { session_id: "empty" }, [{ text: "" }]),
      ...sessionEntries("vibe/logs/session/blank", { session_id: "blank" }, [{ text: "\n" }]),
      ...sessionEntries("vibe/logs/session/clamped", { session_id: "clamped" }, [{ text: JSON.stringify({ role: "user", content: "c".repeat(70 * 1024) }) }, { text: "\n" }, { text: JSON.stringify({ role: "assistant", content: "", tool_calls: [{ function: { name: "write", arguments: "a".repeat(17 * 1024) } }] }) }]),
      ...sessionEntries("vibe/logs/session/bytes", { session_id: "bytes" }, [{ text: '{"role":"user","content":"bad ' }, { base64: Buffer.from([0xff, 0xe2, 0x82, 0x41, 0xc0, 0x80]).toString("base64") }, { text: ' bytes"}\n' }, { text: "﻿" }, { text: JSON.stringify({ role: "assistant", content: "after bom" }) }]),
    ],
    calls: [{ kind: "list", scope: { kind: "all" }, options: VIBE }],
  });
}

cases.push({
  name: "transcripts without files",
  tree: [{ path: "vibe/dir.jsonl", kind: "dir" }],
  calls: [
    { kind: "transcript", summary: { source: "vibe", id: "x", title: "t", cwd: null, updatedAt: "2026-09-30T10:00:00.000Z" } },
    { kind: "transcript", summary: { source: "vibe", id: "x", title: "t", cwd: null, updatedAt: "2026-09-30T10:00:00.000Z", filePath: "<base>/store/vibe/none.jsonl" } },
    { kind: "transcript", summary: { source: "vibe", id: "x", title: "t", cwd: null, updatedAt: "2026-09-30T10:00:00.000Z", filePath: "<base>/store/vibe/dir.jsonl" } },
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
    if (call.kind === "dir") results.push(await outcome(() => vibe.vibeSessionDir(unscrub(call.options, base))));
    else if (call.kind === "list") {
      const result = await outcome(() => vibe.listVibeSessions(unscrub(call.scope, base), unscrub(call.options, base)));
      results.push(result);
      if ("ok" in result)
        for (const summary of result.ok as Array<Record<string, unknown>>) {
          const key = JSON.stringify(summary);
          if (!transcripts.has(key)) transcripts.set(key, await outcome(() => vibe.readVibeTranscript(unscrub(summary, base))));
        }
    } else results.push(await outcome(() => vibe.readVibeTranscript(unscrub(call.summary, base))));
    checks += 1;
  }
  const after = snapshot(base);
  out.push({ ...testCase, results, transcripts: [...transcripts].map(([summary, result]) => ({ summary: JSON.parse(summary), result })), touched: after.filter((line) => !before.includes(line)) });
  checks += transcripts.size;
}
console.log(`${cases.length} cases, ${checks} results`);
writeGolden("core", "external_sessions_vibe.json", { cases: out });

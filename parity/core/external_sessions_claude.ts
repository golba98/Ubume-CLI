/**
 * Goldens for `core/externalSessions/claudeSessions.ts`: synthetic Claude Code project stores
 * (`<config>/projects/<encoded cwd>/<id>.jsonl`) with injected context, titles in the head and
 * the tail, damaged and huge files, listed in several scopes and read back as transcripts.
 * Project folder names derived from the temporary folder are written with `<encbase>`.
 */
import { join } from "node:path";
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";
import { build, type Entry, errorMessage, HOSTILE, type Part, scrub, snapshot, unscrub } from "./external_sessions_lib.ts";

const base = isolate();
process.env.TZ = "Asia/Kolkata";
process.chdir(join(base, "project"));
const claude = await import(oracle("src/core/externalSessions/claudeSessions.ts"));
const random = rng(81226);

const encbase = claude.encodeClaudeProjectDir(base) as string;
const WORK = "<base>/store/work";
const SPACED = "<base>/store/my app";
const CWDS = [WORK, `${WORK}/`, SPACED, "<base>/store/my-app", "<base>/store/elsewhere", "<base>/store/wörk 日本", "<base>/project", "relative", "", 5];
const enc = (cwd: string) => `<encbase>${claude.encodeClaudeProjectDir(cwd.slice("<base>".length))}`;
let clock = Date.parse("2026-09-30T10:00:00.000Z");
const nextTime = () => {
  clock += int(random, 1, 90) * 60_000 + int(random, 0, 999);
  return clock;
};

type Call = { kind: "list"; scope: unknown; options: unknown } | { kind: "transcript"; summary: unknown };
type Case = { name: string; tree: Entry[]; calls: Call[] };
const cases: Case[] = [];

const user = (cwd: unknown, id: string, content: unknown, extra: object = {}) => ({
  type: "user",
  cwd,
  sessionId: id,
  entrypoint: "cli",
  timestamp: "2026-09-30T10:00:00.000Z",
  message: { role: "user", content },
  ...extra,
});
const assistant = (id: string, content: unknown[], extra: object = {}) => ({
  type: "assistant",
  sessionId: id,
  timestamp: "2026-09-30T10:00:05.000Z",
  message: { role: "assistant", model: "claude-opus-5-5", content },
  ...extra,
});

function jsonl(records: unknown[], separator = "\n", trailing = true): Part[] {
  return [{ text: `${records.map((record) => (typeof record === "string" ? record : JSON.stringify(record))).join(separator)}${trailing ? separator : ""}` }];
}

function session(dir: string, id: string, records: unknown[], mtime = nextTime(), separator = "\n"): Entry {
  return { path: `claude/projects/${dir}/${id}.jsonl`, kind: "file", parts: jsonl(records, separator), mtime };
}

const scopes = [
  { kind: "all" },
  { kind: "workspace", root: WORK },
  { kind: "workspace", root: `${WORK}/` },
  { kind: "workspace", root: SPACED },
  { kind: "workspace", root: "<base>/store/wörk 日本" },
  { kind: "workspace", root: "<base>/project" },
];
const OPTIONS = { home: "<base>/store/home", env: { CLAUDE_CONFIG_DIR: "<base>/store/claude" } };

// ─── The reference tests' fixtures ────────────────────────────────────────────

{
  const dir = enc(SPACED);
  const tree = [
    session(dir, "aaa", [
      user(SPACED, "aaa", "<local-command-caveat>ignored</local-command-caveat>", { isMeta: true }),
      user(SPACED, "aaa", "Fix the flaky resume test please"),
      assistant("aaa", [{ type: "text", text: "Looking." }]),
      { type: "ai-title", aiTitle: "Fix flaky resume test", sessionId: "aaa" },
    ], Date.parse("2026-09-30T10:00:00.000Z")),
    session(dir, "bbb", [
      user(SPACED, "bbb", [{ type: "text", text: "Rename the package" }]),
      { type: "ai-title", aiTitle: "Rename package", sessionId: "bbb" },
      { type: "custom-title", customTitle: "My rename", sessionId: "bbb" },
    ], Date.parse("2026-09-30T12:00:00.000Z")),
    session(dir, "meta-only", [user(SPACED, "meta-only", "<command-name>/clear</command-name>")], Date.parse("2026-09-30T13:00:00.000Z")),
    session(dir, "print-run", [user(SPACED, "print-run", "Ubume headless prompt", { entrypoint: "sdk-cli" })], Date.parse("2026-09-30T14:00:00.000Z")),
    session(enc("<base>/store/elsewhere"), "ccc", [user("<base>/store/elsewhere", "ccc", "Other project")], Date.parse("2026-09-30T15:00:00.000Z")),
    session(dir, "ddd", [
      user(SPACED, "ddd", "<command-name>/model</command-name>\n<command-message>model</command-message>"),
      user(SPACED, "ddd", "<local-command-stdout>Set model</local-command-stdout>"),
      user(SPACED, "ddd", [{ type: "text", text: "<system-reminder>injected</system-reminder>" }, { type: "text", text: "List the files" }]),
      assistant("ddd", [{ type: "thinking", thinking: "hidden" }, { type: "text", text: "Sure." }]),
      assistant("ddd", [{ type: "tool_use", id: "tool-1", name: "Bash", input: { command: "ls -la", description: "List files" } }]),
      user(SPACED, "ddd", [{ type: "tool_result", tool_use_id: "tool-1", content: [{ type: "text", text: "a.txt\nb.txt" }] }]),
      { ...assistant("ddd", [{ type: "text", text: "side work" }]), isSidechain: true },
      assistant("ddd", [{ type: "text", text: "Two files." }]),
      assistant("ddd", [{ type: "text", text: "Done." }]),
      assistant("ddd", [{ type: "tool_use", id: "tool-2", name: "Skill", input: { skill: "superpowers:brainstorming", args: 3 } }]),
    ], Date.parse("2026-09-30T09:00:00.000Z")),
  ];
  cases.push({ name: "reference fixtures", tree: tree.map((entry) => ({ ...entry, path: entry.path.replace("claude/", "home/.claude/") })), calls: scopes.map((scope) => ({ kind: "list", scope, options: { home: "<base>/store/home", env: {} } })) });
  cases.push({
    name: "CLAUDE_CONFIG_DIR wins over the home folder",
    tree: [
      ...tree.slice(0, 2).map((entry) => ({ ...entry, path: entry.path.replace("claude/", "home/.claude/") })),
      session("-elsewhere", "ccc", [user("/elsewhere", "ccc", "Other project")]),
      { path: "claude/projects/-elsewhere/memory", kind: "dir" },
      { path: "claude/projects/stray.jsonl", kind: "file", parts: jsonl([user("/x", "stray", "Not in a project folder")]) },
    ],
    calls: [{ kind: "list", scope: { kind: "all" }, options: { home: "<base>/store/home", env: { CLAUDE_CONFIG_DIR: " <base>/store/claude " } } }],
  });
  cases.push({ name: "no store", tree: [], calls: [{ kind: "list", scope: { kind: "all" }, options: { home: "<base>/store/home", env: {} } }, { kind: "list", scope: { kind: "workspace", root: WORK }, options: { home: "<base>/store/home", env: {} } }] });
  cases.push({
    name: "HOME and USERPROFILE",
    tree: [
      { ...session(enc(WORK), "h", [user(WORK, "h", "from HOME")]), path: `h/.claude/projects/${enc(WORK)}/h.jsonl` },
      { ...session(enc(WORK), "u", [user(WORK, "u", "from USERPROFILE")]), path: `u/.claude/projects/${enc(WORK)}/u.jsonl` },
    ],
    calls: [
      { kind: "list", scope: { kind: "all" }, options: { env: { HOME: "<base>/store/h" } } },
      { kind: "list", scope: { kind: "all" }, options: { env: { HOME: "<base>/store/h", USERPROFILE: "<base>/store/u" } } },
      { kind: "list", scope: { kind: "all" }, options: { env: { HOME: "<base>/store/h", CLAUDE_CONFIG_DIR: "   " } } },
    ],
  });
}

// ─── Random stores ────────────────────────────────────────────────────────────

function randomBlock(): unknown {
  switch (int(random, 0, 7)) {
    case 0:
    case 1:
      return { type: "text", text: pick(random, HOSTILE) };
    case 2:
      return { type: "thinking", thinking: "hidden" };
    case 3:
      return {
        type: "tool_use",
        id: pick(random, ["t1", "t2", "t3", 7, undefined]),
        name: pick(random, ["Bash", "Read", "Grep", "WebFetch", "Skill", 5, undefined, "日本"]),
        input: pick(random, [
          { command: pick(random, HOSTILE), description: pick(random, [undefined, "Describe", "  ", "multi\nline"]) },
          { file_path: "/work/a b.ts" },
          { path: "  ", pattern: "fo+o" },
          { url: "https://example.test", prompt: "summarise" },
          { query: "what", "2": "numeric key", "1": "first numeric" },
          { prompt: pick(random, HOSTILE) },
          { skill: "superpowers:brainstorming", args: 3 },
          { nested: { deep: [1, "two"] }, flag: true, note: pick(random, HOSTILE) },
          { command: "{\"looks\": \"json\"}", other: "first value" },
          { n: 1, m: null },
          {},
          "not an object",
          null,
        ]),
      };
    case 4:
      return {
        type: "tool_result",
        tool_use_id: pick(random, ["t1", "t2", "t3", "missing", 7]),
        content: pick(random, [
          "string result",
          [{ type: "text", text: pick(random, HOSTILE) }, { type: "image" }],
          [],
          "   ",
          pick(random, HOSTILE),
          null,
        ]),
        ...(random() < 0.4 ? { is_error: pick(random, [true, false, "true"]) } : {}),
      };
    case 5:
      return "loose string block";
    case 6:
      return { type: "text", text: 5 };
    default:
      return { type: "text", text: `  ${pick(random, HOSTILE)}  ` };
  }
}

function randomRecord(id: string, cwd: unknown): unknown {
  const extra = () => ({
    ...(random() < 0.08 ? { isMeta: pick(random, [true, false, "true"]) } : {}),
    ...(random() < 0.08 ? { isSidechain: pick(random, [true, 1]) } : {}),
    ...(random() < 0.2 ? { timestamp: pick(random, ["", "  ", 5, null, "2026-10-01T00:00:00Z", "😀"]) } : {}),
  });
  switch (int(random, 0, 15)) {
    case 0:
    case 1:
      return user(cwd, id, pick(random, HOSTILE), extra());
    case 2:
      return user(cwd, id, [randomBlock(), randomBlock(), randomBlock()], extra());
    case 3:
      return user(cwd, id, pick(random, [
        "<command-name>/model</command-name>\n<command-args> opus </command-args>",
        "<command-name> /clear </command-name><command-args></command-args>",
        "<command-name>/x</command-name><command-args>a<b</command-args>",
        "<command-name>/compact</command-name>",
        "prefix <command-name>/review</command-name> suffix <command-args>\nmulti\nline\n</command-args>",
        "<command-name>broken",
      ]), extra());
    case 4:
      return user(cwd, id, pick(random, HOSTILE), { isCompactSummary: true, ...extra() });
    case 5:
      return user(cwd, id, [{ type: "text", text: "summary text" }, "x", { type: "text", text: "more" }], { isCompactSummary: true });
    case 6:
    case 7:
      return assistant(id, [randomBlock(), randomBlock()], extra());
    case 8:
      return { ...assistant(id, [randomBlock()]), message: { role: "assistant", model: pick(random, ["claude-sonnet-9", "<synthetic>", "  ", 5]), content: [randomBlock()] } };
    case 9:
      return { type: "custom-title", customTitle: pick(random, [...HOSTILE, 5]) };
    case 10:
      return { type: "ai-title", aiTitle: pick(random, [...HOSTILE, null]) };
    case 11:
      return { type: "summary", summary: pick(random, HOSTILE) };
    case 12:
      return pick(random, ["{not json", "[1]", "null", "", "  ", '{"type":"user"']);
    case 13:
      return { type: "user", cwd, message: pick(random, ["string", null, [1]]) };
    case 14:
      return { type: "assistant", message: { role: "assistant", content: "string content" } };
    default:
      return { type: "system", cwd, content: "system note" };
  }
}

function randomTree(count: number): Entry[] {
  const entries: Entry[] = [];
  for (let index = 0; index < count; index += 1) {
    const cwd = pick(random, CWDS);
    const dir = pick(random, [enc(WORK), enc(SPACED), enc("<base>/store/elsewhere"), enc("<base>/store/wörk 日本"), "-other-project"]);
    const id = pick(random, [`session-${index}`, `session-${index}`, `s ${index} é`, `${index}.v2`]);
    const records: unknown[] = [];
    if (random() < 0.2) records.push({ type: "summary", summary: pick(random, HOSTILE) });
    const length = int(random, 0, 12);
    for (let n = 0; n < length; n += 1) records.push(randomRecord(id, random() < 0.85 ? cwd : pick(random, CWDS)));
    entries.push(session(dir, id, records, nextTime(), pick(random, ["\n", "\n", "\r\n", "\r", "\u2028"])));
  }
  if (random() < 0.3) entries.push({ path: `claude/projects/${enc(WORK)}/notes.txt`, kind: "file", parts: [{ text: "not a session" }] });
  if (random() < 0.2) entries.push({ path: `claude/projects/${enc(WORK)}/sub.jsonl`, kind: "dir" });
  if (random() < 0.2) entries.push({ path: `claude/projects/${enc(WORK)}/link.jsonl`, kind: "link", target: "<base>/store/claude/projects" });
  if (random() < 0.2) entries.push({ path: "claude/projects/file-not-dir", kind: "file", parts: [{ text: "x" }] });
  return entries;
}

for (let index = 0; index < 70; index += 1) {
  cases.push({ name: `random ${index}`, tree: randomTree(int(random, 0, 9)), calls: scopes.map((scope) => ({ kind: "list", scope, options: OPTIONS })) });
}

// ─── Huge sessions: the 64 KiB head and tail ──────────────────────────────────

{
  const filler = JSON.stringify(user(WORK, "big", "<system-reminder>" + "f".repeat(1000) + "</system-reminder>"));
  const lines = (records: unknown[]) => ({ text: `${records.map((record) => JSON.stringify(record)).join("\n")}\n` });
  const dir = enc(WORK);
  cases.push({
    name: "huge sessions",
    tree: [
      { path: `claude/projects/${dir}/late-prompt.jsonl`, kind: "file", parts: [lines([user(WORK, "late", "<system-reminder>x</system-reminder>")]), { text: `${filler}\n`, repeat: 80 }, lines([user(WORK, "late", "late prompt"), { type: "ai-title", aiTitle: "Tail title" }])], mtime: nextTime() },
      { path: `claude/projects/${dir}/late-untitled.jsonl`, kind: "file", parts: [{ text: `${filler}\n`, repeat: 70 }, lines([user(WORK, "late", "late prompt"), assistant("late", [{ type: "text", text: "x" }])])], mtime: nextTime() },
      { path: `claude/projects/${dir}/overlap.jsonl`, kind: "file", parts: [lines([user(WORK, "o", "first prompt"), { type: "custom-title", customTitle: "Head custom" }, assistant("o", [{ type: "text", text: "a" }])]), { text: `${filler}\n`, repeat: 90 }, lines([{ type: "ai-title", aiTitle: "Tail ai" }, { ...assistant("o", [{ type: "text", text: "b" }]), message: { role: "assistant", model: "claude-late", content: [] } }])], mtime: nextTime() },
      { path: `claude/projects/${dir}/far.jsonl`, kind: "file", parts: [lines([user(WORK, "far", "first"), { type: "summary", summary: "Head summary" }]), { text: `${filler}\n`, repeat: 300 }, lines([assistant("far", [{ type: "text", text: "end" }])])], mtime: nextTime() },
      { path: `claude/projects/${dir}/one-line.jsonl`, kind: "file", parts: [{ text: JSON.stringify(user(WORK, "one", "x".repeat(70 * 1024))) }], mtime: nextTime() },
    ],
    calls: [{ kind: "list", scope: { kind: "workspace", root: WORK }, options: OPTIONS }],
  });
}

// ─── Bytes ────────────────────────────────────────────────────────────────────

{
  const bad = Buffer.from([0xff, 0xe2, 0x82, 0x41, 0xc0, 0x80, 0xed, 0xa0, 0x80]).toString("base64");
  const dir = enc(WORK);
  cases.push({
    name: "invalid bytes and byte-order marks",
    tree: [
      { path: `claude/projects/${dir}/bytes.jsonl`, kind: "file", parts: [{ text: '{"type":"user","cwd":"<base>/store/work","message":{"content":"bad ' }, { base64: bad }, { text: ' bytes"}}\n' }, { base64: bad }, { text: `\n${JSON.stringify(assistant("b", [{ type: "text", text: "reply" }]))}\n` }], mtime: nextTime() },
      { path: `claude/projects/${dir}/bom.jsonl`, kind: "file", parts: [{ text: `\uFEFF${JSON.stringify(user(WORK, "bom", "after a byte-order mark"))}\n${JSON.stringify(user(WORK, "bom", "second prompt"))}\n` }], mtime: nextTime() },
      { path: `claude/projects/${dir}/.jsonl`, kind: "file", parts: jsonl([user(WORK, "", "nameless file")]), mtime: nextTime() },
      { path: `claude/projects/${dir}/empty.jsonl`, kind: "file", parts: [{ text: "" }], mtime: nextTime() },
    ],
    calls: [{ kind: "list", scope: { kind: "all" }, options: OPTIONS }],
  });
}

cases.push({
  name: "transcripts without files",
  tree: [{ path: "claude/dir.jsonl", kind: "dir" }],
  calls: [
    { kind: "transcript", summary: { source: "claude", id: "x", title: "t", cwd: null, updatedAt: "2026-09-30T10:00:00.000Z" } },
    { kind: "transcript", summary: { source: "claude", id: "x", title: "t", cwd: null, updatedAt: "2026-09-30T10:00:00.000Z", filePath: "<base>/store/claude/none.jsonl" } },
    { kind: "transcript", summary: { source: "claude", id: "x", title: "t", cwd: null, updatedAt: "2026-09-30T10:00:00.000Z", filePath: "<base>/store/claude/dir.jsonl" } },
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

const materialize = <T>(value: T): T => JSON.parse(JSON.stringify(unscrub(value, base)).split("<encbase>").join(encbase));
let checks = 0;
const out = [];
for (const testCase of cases) {
  build(base, materialize(testCase.tree));
  const before = snapshot(base);
  const results: unknown[] = [];
  const transcripts = new Map<string, Outcome>();
  for (const call of testCase.calls) {
    if (call.kind === "list") {
      const result = await outcome(() => claude.listClaudeSessions(materialize(call.scope), materialize(call.options)));
      results.push(result);
      checks += 1;
      if ("ok" in result)
        for (const summary of result.ok as Array<Record<string, unknown>>) {
          const key = JSON.stringify(summary);
          if (!transcripts.has(key)) transcripts.set(key, await outcome(() => claude.readClaudeTranscript(materialize(summary))));
        }
    } else {
      results.push(await outcome(() => claude.readClaudeTranscript(materialize(call.summary))));
      checks += 1;
    }
  }
  const after = snapshot(base);
  out.push({ ...testCase, results, transcripts: [...transcripts].map(([summary, result]) => ({ summary: JSON.parse(summary), result })), touched: after.filter((line) => !before.includes(line)) });
  checks += transcripts.size;
}
const encodings = [...HOSTILE, "/home/k9-vortex/Development/2-TypeScript/8-Ubume CLI", "C:\\Users\\me\\x", "😀/a", ""].map((cwd) => ({ cwd, encoded: claude.encodeClaudeProjectDir(cwd) }));
console.log(`${cases.length} cases, ${checks} results`);
const portable = (value: unknown) => scrub(JSON.parse(JSON.stringify(value).split(encbase).join("<encbase>")), base);
writeGolden("core", "external_sessions_claude.json", { cases: portable(out), encodings: portable(encodings) });

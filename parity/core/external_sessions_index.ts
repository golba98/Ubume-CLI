/**
 * Goldens for `core/externalSessions/index.ts`: listing and reading every source over mixed
 * stores, converting transcripts into conversation messages (folding tools, size limits, tool
 * details), building native resume launches with injected executable resolution, and the
 * provider each source maps to.
 */
import { join } from "node:path";
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";
import { build, type Entry, errorMessage, HOSTILE, scrub, snapshot, type Statement, unscrub } from "./external_sessions_lib.ts";

const base = isolate();
process.env.TZ = "Asia/Kolkata";
process.chdir(join(base, "project"));
const index = await import(oracle("src/core/externalSessions/index.ts"));
const claude = await import(oracle("src/core/externalSessions/claudeSessions.ts"));
const random = rng(4122026);

const SOURCES = ["claude", "codex", "google", "vibe", "antigravity"] as const;
const WORK = "<base>/store/work";
let clock = Date.parse("2026-09-30T10:00:00.000Z");
const nextTime = () => {
  clock += int(random, 1, 90) * 60_000 + int(random, 0, 999);
  return clock;
};
const encbase = claude.encodeClaudeProjectDir(base) as string;
const lines = (records: unknown[]) => [{ text: `${records.map((record) => JSON.stringify(record)).join("\n")}\n` }];

// ─── Mixed stores ─────────────────────────────────────────────────────────────

const PROMPTS = HOSTILE.filter((text) => text.trim() && !text.trimStart().startsWith("<") && !text.startsWith("#"));
const CWDS = [WORK, `${WORK}/`, "<base>/store/elsewhere", "<base>/project"];

function codexRollout(n: number): Entry {
  const records: unknown[] = [
    { timestamp: "2026-09-30T10:00:00.000Z", type: "session_meta", payload: { id: `codex-${n}`, cwd: pick(random, CWDS) } },
  ];
  for (let turn = 0; turn < int(random, 1, 4); turn += 1) {
    records.push({ timestamp: "2026-09-30T10:00:01.000Z", type: "response_item", payload: { type: "message", role: "user", content: [{ type: "input_text", text: pick(random, PROMPTS) }] } });
    if (random() < 0.6) records.push({ type: "response_item", payload: { type: "function_call", name: pick(random, ["exec_command", "shell"]), call_id: `c${turn}`, arguments: JSON.stringify({ cmd: pick(random, ["ls", "git status", "cat ```x```"]) }) } });
    if (random() < 0.5) records.push({ type: "response_item", payload: { type: "function_call_output", call_id: `c${turn}`, output: pick(random, ["ok", "fail ```` fence"]), exit_code: pick(random, [0, 1]) } });
    if (random() < 0.8) records.push({ type: "response_item", payload: { type: "message", role: "assistant", content: [{ type: "output_text", text: pick(random, PROMPTS) }] } });
  }
  return { path: `codex/sessions/2026/rollout-${n}.jsonl`, kind: "file", parts: lines(records), mtime: nextTime() };
}

function claudeSession(n: number): Entry {
  const cwd = pick(random, CWDS);
  const records: unknown[] = [];
  for (let turn = 0; turn < int(random, 1, 4); turn += 1) {
    records.push({ type: "user", cwd, message: { role: "user", content: pick(random, PROMPTS) }, timestamp: "2026-09-30T10:00:00.000Z" });
    const tool = random() < 0.6;
    records.push({ type: "assistant", message: { role: "assistant", model: "claude-x", content: [{ type: "text", text: pick(random, PROMPTS) }, ...(tool ? [{ type: "tool_use", id: `t${turn}`, name: pick(random, ["Bash", "Read"]), input: { command: "ls" } }] : [])] } });
    if (tool && random() < 0.7) records.push({ type: "user", cwd, message: { role: "user", content: [{ type: "tool_result", tool_use_id: `t${turn}`, content: "out", is_error: random() < 0.3 }] } });
  }
  return { path: `claude/projects/<encbase>${claude.encodeClaudeProjectDir(cwd.slice("<base>".length))}/claude-${n}.jsonl`, kind: "file", parts: lines(records), mtime: nextTime() };
}

function vibeSession(n: number): Entry[] {
  const messages = [{ role: "user", content: pick(random, PROMPTS) }, { role: "assistant", content: pick(random, PROMPTS), tool_calls: [{ function: { name: "bash", arguments: "ls" } }] }, { role: "tool", name: "bash", content: "out" }];
  return [
    { path: `vibe/logs/session/v${n}/meta.json`, kind: "file", parts: [{ text: JSON.stringify({ session_id: `vibe-${n}`, environment: { working_directory: pick(random, CWDS) } }) }] },
    { path: `vibe/logs/session/v${n}/messages.jsonl`, kind: "file", parts: lines(messages), mtime: nextTime() },
  ];
}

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
const message = (...strings: string[]) =>
  Buffer.from(strings.flatMap((text, n) => {
    const bytes = [...Buffer.from(text, "utf8")];
    return [...varint(((n + 1) << 3) | 2), ...varint(bytes.length), ...bytes];
  })).toString("base64");

function agyStore(count: number): Entry[] {
  const statements: Statement[] = [["CREATE TABLE conversation_summaries (conversation_id, title, preview, step_count, last_modified_time, workspace_uris, nesting_depth, killed)"]];
  const entries: Entry[] = [];
  for (let n = 0; n < count; n += 1) {
    const cwd = pick(random, CWDS);
    statements.push([
      "INSERT INTO conversation_summaries VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
      `agy-${n}`,
      pick(random, PROMPTS),
      "",
      3,
      new Date(nextTime()).toISOString().replace("T", " ").replace("Z", "+00:00"),
      JSON.stringify([`file://${cwd}`]),
      0,
      0,
    ]);
    const prompt = pick(random, PROMPTS);
    const reply = pick(random, PROMPTS);
    entries.push({
      path: `home/.gemini/antigravity-cli/conversations/agy-${n}.db`,
      kind: "sqlite",
      statements: [
        ["CREATE TABLE steps (idx integer PRIMARY KEY, step_type, status, step_payload)"],
        ["INSERT INTO steps (idx, step_type, step_payload) VALUES (0, 14, ?)", { base64: message("3bbf88f9-ca08-4a09-ae3f-178193e8c5e3", prompt) }],
        ["INSERT INTO steps (idx, step_type, step_payload) VALUES (1, 132, ?)", { base64: message("call_1", "run_command", '{"CommandLine":"ls"}', "toolSummary", "List", "a.txt") }],
        ["INSERT INTO steps (idx, step_type, step_payload) VALUES (2, 15, ?)", { base64: message("bot-1", reply, "thinking", reply) }],
      ],
    });
  }
  entries.push({ path: "home/.gemini/antigravity-cli/conversation_summaries.db", kind: "sqlite", statements });
  return entries;
}

const OPTIONS = { home: "<base>/store/home", env: { CODEX_HOME: "<base>/store/codex", CLAUDE_CONFIG_DIR: "<base>/store/claude", VIBE_HOME: "<base>/store/vibe", HOME: "<base>/store/home" } };
const SCOPES = [{ kind: "all" }, { kind: "workspace", root: WORK }, { kind: "workspace", root: "<base>/project" }];
const CONVERT_OPTIONS = [{}, { maxChars: 40 }, { maxChars: 0 }, { maxChars: 300, includeToolDetails: true }, { includeToolDetails: true }];

type Outcome = { ok: unknown } | { error: string };
async function outcome(run: () => Promise<unknown>): Promise<Outcome> {
  try {
    return { ok: scrub(await run(), base) };
  } catch (error) {
    return { error: errorMessage(error, base) };
  }
}
const materialize = <T>(value: T): T => JSON.parse(JSON.stringify(unscrub(value, base)).split("<encbase>").join(encbase));
const portable = (value: unknown) => scrub(JSON.parse(JSON.stringify(value).split(encbase).join("<encbase>")), base);

const stores = [];
for (let n = 0; n < 12; n += 1) {
  const tree: Entry[] = [
    ...Array.from({ length: int(random, 0, 4) }, (_, k) => codexRollout(k)),
    ...Array.from({ length: int(random, 0, 4) }, (_, k) => claudeSession(k)),
    ...Array.from({ length: int(random, 0, 3) }, (_, k) => vibeSession(k)).flat(),
    ...agyStore(int(random, 0, 3)),
    { path: "work", kind: "dir" },
  ];
  build(base, materialize(tree));
  const before = snapshot(base);
  const lists = [];
  const transcripts = new Map<string, unknown>();
  for (const source of SOURCES)
    for (const scope of SCOPES) {
      const result = await outcome(() => index.listExternalSessions(source, unscrub(scope, base), materialize(OPTIONS)));
      lists.push({ source, scope, result: portable(result) });
      if ("ok" in result)
        for (const summary of result.ok as unknown[]) {
          const key = JSON.stringify(portable(summary));
          if (transcripts.has(key)) continue;
          const transcript = await outcome(() => index.readExternalTranscript(materialize(summary), materialize(OPTIONS)));
          const conversions = "ok" in transcript ? CONVERT_OPTIONS.map((options) => ({ options, messages: portable(scrub(index.externalTranscriptToConversationMessages(materialize(transcript.ok), options), base)) })) : [];
          transcripts.set(key, { transcript: portable(transcript), conversions });
        }
    }
  const after = snapshot(base);
  stores.push({ tree, lists, transcripts: [...transcripts].map(([summary, value]) => ({ summary: JSON.parse(summary), ...(value as object) })), touched: after.filter((line) => !before.includes(line)) });
}

// ─── Conversion of synthetic transcripts ──────────────────────────────────────

const TITLES = ["Bash · List files", "Bash · ls", "Read · a.txt", " · nothing", "", "   · x", "Edit", "Tool", "日本 · x", "Bash ·no space", "Grep · a · b"];
const conversions = [];
for (let n = 0; n < 300; n += 1) {
  const entries = Array.from({ length: int(random, 0, 12) }, (_, k) => {
    const kind = pick(random, ["user", "assistant", "tool", "tool", "note"]);
    return {
      id: `e${k}`,
      kind,
      title: kind === "tool" ? pick(random, TITLES) : kind,
      text: pick(random, [...HOSTILE, "````five````` and `one`"]),
      ...(kind === "tool" && random() < 0.6 ? { status: pick(random, ["completed", "failed", "interrupted", "unknown"]) } : {}),
    };
  });
  const transcript = { summary: { source: pick(random, SOURCES), id: pick(random, ["abc", "id é"]), title: "t", cwd: "/w", updatedAt: "2026-09-30T10:00:00.000Z" }, entries };
  const options = pick(random, [{}, { maxChars: int(random, 0, 400) }, { maxChars: int(random, 0, 400), includeToolDetails: true }, { includeToolDetails: true }, { includeToolDetails: false }]);
  conversions.push({ transcript, options, messages: scrub(index.externalTranscriptToConversationMessages(transcript, options), base) });
}

// ─── Resume launches ──────────────────────────────────────────────────────────

const launches = [];
build(base, [{ path: "work", kind: "dir" }, { path: "file", kind: "file", parts: [{ text: "x" }] }, { path: "wörk 日本", kind: "dir" }]);
const LAUNCH_CWDS = [WORK, `${WORK}/`, "<base>/store/gone", "<base>/store/file", "<base>/store/wörk 日本", "relative/project", "", null, "/gone"];
const IDS = ["abc-123", "--dangerously-skip-permissions", "-x", "bad\nidentity", "bad identity", "", "ok\u007f", "é😀", "a b"];
for (const source of SOURCES)
  for (const cwd of LAUNCH_CWDS)
    for (const id of IDS.slice(0, cwd === WORK ? IDS.length : 2)) {
      const summary = { source, id, title: "Title", cwd, updatedAt: "2026-09-30T10:00:00.000Z" };
      for (const mode of ["stub", "default-folder", "failing"] as const) {
        const options = {
          fallbackCwd: "/current",
          resolveExecutable: async (name: string) => {
            if (mode === "failing") throw new Error(`no ${name} here`);
            return `/bin/${name}-cli`;
          },
          ...(mode === "stub" ? { folderExists: (path: string) => path !== unscrub("<base>/store/gone", base) && path !== "/gone" } : {}),
        };
        launches.push({ summary, mode, result: await outcome(() => index.buildExternalResumeLaunch(unscrub(summary, base), options)) });
      }
    }

const providers = SOURCES.map((source) => ({ source, provider: index.externalProviderId(source), label: index.externalSourceLabel(source) }));
const safeIds = [...IDS, ...HOSTILE, " ", "\u0000", "\u001f", "\u0080", "x y"].map((id) => ({ id, safe: index.isSafeNativeSessionId(id) }));

console.log(`${stores.length} stores, ${conversions.length} conversions, ${launches.length} launches`);
writeGolden("core", "external_sessions_index.json", { stores, conversions, launches, providers, safeIds, sources: index.EXTERNAL_SESSION_SOURCES });

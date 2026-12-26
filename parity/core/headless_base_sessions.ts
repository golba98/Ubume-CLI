/**
 * Goldens for `ubume sessions` (`src/headless/sessionCommands.ts`) and the shared workspace
 * resolution (`commandWorkspace` in `src/headless/commandResult.ts`).
 *
 * Each scenario writes a workspace's saved data (snapshots, legacy message files, summary
 * caches, ownership locks, restore journals, checkpoint blobs) into an isolated folder, then
 * runs `sessions` commands against it through the real reference store, recording what each
 * returned (the data as `JSON.stringify` writes it, the human form, the exit code) or threw,
 * and the store's diagnostics.
 *
 * Files are written relative to the data folder (`UBUME_DATA_DIR`) with the workspace's
 * storage key as `<key>` and the workspace folder as `<workspace>`. A summary cache whose
 * revision must name its snapshot is recorded as `summaryOf`, so the replay can compute the
 * revision of the snapshot it wrote. Results name the scenario folder `<scenario>` and the key
 * `<key>`. Transcript times are shown in UTC.
 */
import { createHash } from "node:crypto";
import { mkdirSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { int, isolate, load, pick, rng, writeGolden } from "../lib.ts";

const base = isolate();
process.env.TZ = "UTC";
const { runSessionsCommand } = await load("src/headless/sessionCommands.ts");
const { commandWorkspace, CommandError } = await load("src/headless/commandResult.ts");
const { ConversationStore } = await load("src/core/workspace/conversationStore.ts");
const { resolveUbumeWorkspaceDataDir, workspaceStorageKey } = await load(
  "src/core/workspace/appData.ts",
);

const random = rng(0x5e55_2026);
const sha = (text: string) => createHash("sha256").update(text).digest("hex");

// ─── Building blocks ──────────────────────────────────────────────────────────

type FileSpec = { path: string; text?: string; summaryOf?: string; metadata?: unknown };
type Command = { positional: string[]; values: [string, string][] };
interface Scenario {
  name: string;
  files: FileSpec[];
  commands: Command[];
}

const T0 = 1_700_000_000_000;
const policy = {
  approvalPolicy: "on-request",
  sandboxMode: "workspace-write",
  networkAccess: false,
  writableRoots: [],
  serviceTier: "flex",
  personality: "pragmatic",
  allowExternalFileImport: false,
  attachmentDir: ".ubume/attachments",
};
const runtime = (model: string) => ({
  provider: "openai",
  model,
  mode: "auto-edit",
  planMode: false,
  reasoningLevel: "high",
  policy,
});

function runEvent(id: number, turnId: number, extra: Record<string, unknown> = {}) {
  return {
    id,
    type: "run",
    createdAt: T0 + id * 61_000,
    startedAt: T0 + id * 61_000,
    durationMs: 1200,
    backendId: "codex-subprocess",
    backendLabel: "Codex",
    runtime: runtime("gpt-5.4"),
    prompt: "Fix it",
    progressEntries: [
      {
        id: `p${id}`,
        source: "reasoning",
        text: "Thinking\u001b[31m red",
        sequence: 1,
        createdAt: T0,
        updatedAt: T0,
        blocks: [],
        pendingNewlineCount: 0,
      },
    ],
    status: "completed",
    summary: "Done\ttabbed",
    truncatedOutput: false,
    toolActivities: [
      {
        id: "t1",
        command: "ls\u001b]0;x\u0007",
        status: "completed",
        startedAt: T0,
        completedAt: T0 + 1,
        summary: "listed",
        output: "a.ts\r\nb.ts",
        outputTruncated: true,
      },
      { id: "t2", command: "cat", status: "failed", startedAt: T0, summary: "" },
    ],
    activity: [
      {
        path: "src/a.ts",
        operation: "modified",
        detectedAt: T0,
        addedLines: 1,
        removedLines: 1,
        diffLines: [],
      },
    ],
    touchedFileCount: 1,
    activitySummary: { created: 0, modified: 1, deleted: 0, totalActivityCount: 1, recent: [] },
    errorMessage: null,
    turnId,
    ...extra,
  };
}

function events(count: number) {
  const out: unknown[] = [];
  for (let turn = 1; turn <= count; turn += 1) {
    const id = turn * 10;
    out.push({ id, type: "user", createdAt: T0 + id * 61_000 + 37_000_000 * turn, prompt: `Prompt ${turn} é😀\u0007`, turnId: turn });
    out.push(runEvent(id + 1, turn));
    out.push({ id: id + 2, type: "assistant", createdAt: T0 + 86_400_000 * turn, content: `Answer ${turn}`, contentChunks: [], turnId: turn });
  }
  out.push({ id: 900, createdAt: T0 + 5, type: "shell", command: "ls -la", lines: ["a.ts", "b\u001b[1mold"], stderrLines: ["warn"], summary: "ok", status: "completed", exitCode: 0, durationMs: 12 });
  out.push({ id: 901, type: "system", createdAt: T0 + 6, title: "Note\u009b", content: "Saved" });
  out.push({ id: 902, type: "error", createdAt: T0 + 7, title: "Oops", content: "Failed\r\nbadly" });
  return out;
}

type Boundary = { files: Record<string, { hash: string; mode: number }>; complete: boolean; skipped: string[] };
function boundary(files: Record<string, string | [string, number] | null>, complete = true, skipped: string[] = []): Boundary {
  const out: Boundary = { files: {}, complete, skipped };
  for (const [path, entry] of Object.entries(files)) {
    if (entry === null) continue;
    const [text, mode] = Array.isArray(entry) ? entry : [entry, 0o644];
    out.files[path] = { hash: sha(text), mode };
  }
  return out;
}

function blobs(id: string, ...texts: string[]): FileSpec[] {
  return texts.map((text) => ({ path: `workspaces/<key>/checkpoints/${id}/blobs/${sha(text)}`, text }));
}

function session(overrides: Record<string, unknown> = {}) {
  return {
    version: 1,
    events: events(2),
    uiState: { kind: "IDLE" },
    plan: { kind: "idle" },
    draft: "unsent draft",
    cursor: 3,
    history: [],
    pastes: [],
    images: [],
    files: [],
    queue: [
      { id: "q1", display: "Next", submitted: "Next please", images: [], createdAt: T0 },
      { id: "q2", display: "Then", submitted: "Then", images: [], createdAt: T0 },
    ],
    checkpoints: [],
    ...overrides,
  };
}

const metadata = (id: string, extra: Record<string, unknown> = {}) => ({
  version: 1,
  id,
  title: `Title of ${id}`,
  createdAt: "2026-01-01T00:00:00.000Z",
  updatedAt: "2026-01-02T00:00:00.000Z",
  providerId: "openai",
  modelId: "gpt-5.4",
  backendKind: "codex-cli-auth",
  messageCount: 2,
  workspaceRoot: "<workspace>",
  ...extra,
});
const messages = [
  { role: "user", content: "Fix it" },
  { role: "assistant", content: "Done.", activitySummary: "Modified src/a.ts" },
];

function snapshot(id: string, meta: unknown, sessionValue?: unknown, version = 2): FileSpec {
  return {
    path: `chats/<key>/conversations/${id}/snapshot.json`,
    text: JSON.stringify({ version, metadata: meta, messages, ...(sessionValue ? { session: sessionValue } : {}) }, null, 2),
  };
}

const command = (positional: string[], values: Record<string, string> = {}): Command => ({
  positional,
  values: Object.entries(values),
});

// ─── Hand-written scenarios ───────────────────────────────────────────────────

const before = { "src/a.ts": "one\ntwo\nthree\n", "src/gone.ts": "bye\n", "keep.sh": ["#!/bin/sh\n", 0o644] as [string, number], "é 😀.md": "x\n" };
const middle = { "src/a.ts": "one\nTWO\nthree\n", "src/gone.ts": null, "keep.sh": ["#!/bin/sh\n", 0o755] as [string, number], "é 😀.md": "x\n", "new.txt": "new\r\nfile" };
const after = { "src/a.ts": "one\nTWO\nthree\nfour\n", "keep.sh": ["#!/bin/sh\n", 0o755] as [string, number], "é 😀.md": "y\n", "new.txt": "new\r\nfile" };
const restored = { "src/a.ts": "one\ntwo\nthree\n", "src/gone.ts": "bye\n", "keep.sh": ["#!/bin/sh\n", 0o644] as [string, number], "é 😀.md": "x\n" };
const allTexts = ["one\ntwo\nthree\n", "bye\n", "#!/bin/sh\n", "x\n", "one\nTWO\nthree\n", "new\r\nfile", "one\nTWO\nthree\nfour\n", "y\n"];

const checkpointsA = [
  { id: "c1", turnId: 1, messageCount: 0, prompt: "Fix it", before: boundary(before, true, ["big.bin"]), after: boundary(middle, false, ["big.bin", "huge.iso"]) },
  { id: "c2", turnId: 2, messageCount: 2, prompt: "More", before: boundary(middle), after: boundary(after, true, ["huge.iso"]) },
  { id: "c3", turnId: 4, messageCount: 4, prompt: "Running", before: boundary(after) },
];

const usage = [
  command([]),
  command(["bogus"]),
  command(["list", "chat_a"]),
  command(["list", ""]),
  command(["list", "", "x"]),
  command(["show"]),
  command(["show", ""]),
  command(["show", "chat_a", "extra"]),
  command(["transcript", "../escape"]),
  command(["diff", "chat_"]),
  command(["show", "chat_a/../b"]),
  command(["show", "CHAT_a"]),
  command(["list"], { "--turn": "1" }),
  command(["show", "chat_a"], { "--file": "x" }),
  command(["transcript", "chat_a"], { "--turn": "1", "--file": "x" }),
  command(["show", "chat_missing"]),
  command(["diff", "chat_missing"], { "--turn": "0" }),
  command(["diff", "chat_a"], { "--turn": "0" }),
  command(["diff", "chat_a"], { "--turn": "01" }),
  command(["diff", "chat_a"], { "--turn": "" }),
  command(["diff", "chat_a"], { "--turn": "1.5" }),
  command(["diff", "chat_a"], { "--turn": "-1" }),
  command(["diff", "chat_a"], { "--turn": "١" }),
  command(["diff", "chat_a"], { "--turn": "1e3" }),
];

const scenarios: Scenario[] = [
  { name: "an empty workspace", files: [], commands: [command(["list"]), ...usage] },
  {
    name: "saved sessions of every kind",
    files: [
      snapshot("chat_a", metadata("chat_a", { localBackend: "lm-studio", providerId: "local", lastActivityAt: "2026-02-01T00:00:00.000Z", reasoning: "high" }), session({ checkpoints: checkpointsA, restoredFileBoundary: boundary(restored) })),
      ...blobs("chat_a", ...allTexts),
      snapshot("chat_b", (() => { const meta: Record<string, unknown> = metadata("chat_b", { providerId: null, title: "No root", originalWorkspaceRoot: "/orig", lastActivityAt: "2025-06-01T00:00:00.000Z" }); delete meta.workspaceRoot; return meta; })()),
      { path: "chats/<key>/conversations/chat_c/messages.json", text: JSON.stringify(messages) },
      { path: "chats/<key>/conversations/chat_c/metadata.json", text: JSON.stringify({ id: "chat_c", title: "Legacy", createdAt: "2025-01-01T00:00:00.000Z", modelId: "gpt-4", messageCount: 9 }) },
      snapshot("chat_e", metadata("chat_e", { messageCount: 0 }), session({ events: [], queue: [], draft: "", cursor: 0 })),
      snapshot("chat_f", metadata("chat_f"), undefined, 3),
      snapshot("chat_g", metadata("chat_g", { title: "Snapshot title" })),
      { path: "chats/<key>/conversations/chat_g/summary.json", summaryOf: "chat_g", metadata: (() => { const meta: Record<string, unknown> = metadata("chat_g", { title: "Cached title", lastActivityAt: "2027-01-01T00:00:00.000Z" }); delete meta.workspaceRoot; return meta; })() },
      snapshot("chat_h", metadata("chat_h", { title: "Stale cache" })),
      { path: "chats/<key>/conversations/chat_h/summary.json", text: JSON.stringify({ version: 1, revision: "0:0:0:0", metadata: metadata("chat_h", { title: "Never shown" }) }) },
      snapshot("chat_i", metadata("chat_i", { workspaceRoot: "/elsewhere", originalWorkspaceRoot: "/orig" }), session({ events: "bad" })),
      { path: "chats/<key>/conversations/not_a_chat/snapshot.json", text: "{}" },
      { path: "chats/<key>/conversations/chat_j/snapshot.json", text: "{not json" },
      { path: "workspaces/<key>/locks/chat_a.lock/owner.json", text: '{"token":"t","extra":[1,{"b":2}],"pid":12345,"host":"elsewhere.example","createdAt":"2026-01-01T00:00:00.000Z","startTime":"77"}' },
      { path: "workspaces/<key>/locks/chat_b.lock/.keep", text: "" },
      { path: "workspaces/<key>/locks/chat_c.lock/owner.json", text: '{"pid":-1,"host":"h","token":"t","createdAt":"x"}' },
      { path: "workspaces/<key>/locks/chat_g.lock/owner.json", text: '{"pid":1.0,"host":"h","token":"t","createdAt":"x","startTime":null}' },
      { path: "workspaces/<key>/locks/chat_e.lock/owner.json", text: '{"pid":7,"host":"h","token":"t","createdAt":"x"}' },
      { path: "workspaces/<key>/checkpoints/chat_a/restore.json", text: "{}" },
    ],
    commands: [
      command(["list"]),
      ...["chat_a", "chat_b", "chat_c", "chat_e", "chat_f", "chat_g", "chat_h", "chat_i", "chat_j"].flatMap((id) => [
        command(["show", id]),
        command(["transcript", id]),
        command(["diff", id]),
      ]),
      command(["diff", "chat_a"], { "--turn": "1" }),
      command(["diff", "chat_a"], { "--turn": "2" }),
      command(["diff", "chat_a"], { "--turn": "3" }),
      command(["diff", "chat_a"], { "--turn": "4" }),
      command(["diff", "chat_a"], { "--turn": "99999999999999999999" }),
      command(["diff", "chat_a"], { "--file": "src/a.ts" }),
      command(["diff", "chat_a"], { "--file": "é 😀.md" }),
      command(["diff", "chat_a"], { "--file": "keep.sh" }),
      command(["diff", "chat_a"], { "--file": "missing.ts" }),
      command(["diff", "chat_a"], { "--file": "" }),
      command(["diff", "chat_a"], { "--turn": "1", "--file": "src/gone.ts" }),
      command(["diff", "chat_a"], { "--turn": "1", "--file": "new.txt" }),
      command(["diff", "chat_a"], { "--turn": "2", "--file": "src/gone.ts" }),
      ...usage,
    ],
  },
  // The reference reads the blobs of every path at once and reports whichever read fails
  // first in time, so each scenario breaks a single blob to keep the failure deterministic.
  {
    name: "a missing checkpoint blob",
    files: [
      snapshot("chat_k", metadata("chat_k"), session({ checkpoints: [{ id: "c1", turnId: 1, messageCount: 0, prompt: "p", before: boundary({ "a.txt": "old\n", "c.txt": "c\n" }), after: boundary({ "a.txt": "new\n", "c.txt": null }) }] })),
      ...blobs("chat_k", "old\n", "c\n"),
    ],
    commands: [
      command(["diff", "chat_k"]),
      command(["diff", "chat_k"], { "--file": "a.txt" }),
      command(["diff", "chat_k"], { "--file": "c.txt" }),
      command(["show", "chat_k"]),
    ],
  },
  {
    name: "a corrupt checkpoint blob",
    files: [
      snapshot("chat_o", metadata("chat_o"), session({ checkpoints: [{ id: "c1", turnId: 1, messageCount: 0, prompt: "p", before: boundary({ "b.txt": "same\n", "c.txt": "c\n" }), after: boundary({ "b.txt": "changed\n", "c.txt": null }) }] })),
      ...blobs("chat_o", "same\n", "c\n"),
      { path: `workspaces/<key>/checkpoints/chat_o/blobs/${sha("changed\n")}`, text: "tampered\n" },
    ],
    commands: [
      command(["diff", "chat_o"]),
      command(["diff", "chat_o"], { "--file": "b.txt" }),
      command(["diff", "chat_o"], { "--file": "c.txt" }),
    ],
  },
  {
    name: "sessions without checkpoints or with an unfinished turn",
    files: [
      snapshot("chat_l", metadata("chat_l"), session({ checkpoints: [{ id: "c1", turnId: 1, messageCount: 0, prompt: "p", before: boundary({ a: "1" }) }] })),
      snapshot("chat_m", metadata("chat_m"), session({ checkpoints: [], restoredFileBoundary: boundary({ a: "1" }) })),
      snapshot("chat_n", metadata("chat_n"), session({ checkpoints: [{ id: "c1", turnId: 1, messageCount: 0, prompt: "p", before: boundary({ a: "1" }) }], restoredFileBoundary: boundary({ a: "1" }) })),
      ...blobs("chat_n", "1"),
    ],
    commands: [
      command(["diff", "chat_l"]),
      command(["diff", "chat_l"], { "--turn": "1" }),
      command(["diff", "chat_m"]),
      command(["diff", "chat_n"]),
      command(["diff", "chat_n"], { "--turn": "1" }),
      command(["list"]),
    ],
  },
];

// ─── Generated diff scenarios ─────────────────────────────────────────────────

const fileNames = ["a.ts", "src/b.ts", "src/deep/c.md", "é.txt", "😀/x", "Z", "a b"];
const contents = ["", "x", "x\n", "one\ntwo\n", "one\nTWO\n", "line\r\nend\r\n", "é😀\n", "\u0000bin", "a\nb\nc\nd\ne\nf\ng\nh\n", "a\nb\nc\nD\ne\nf\ng\nH\n"];
for (let index = 0; index < 40; index += 1) {
  const id = `chat_r${index}`;
  const states = Array.from({ length: int(random, 1, 4) }, () => {
    const files: Record<string, [string, number] | null> = {};
    for (const name of fileNames) if (random() < 0.6) files[name] = [pick(random, contents), pick(random, [0o644, 0o755, 0o600])];
    return files;
  });
  const points = states.slice(0, -1).map((state, turn) => ({
    id: `c${turn + 1}`,
    turnId: turn + 1,
    messageCount: turn * 2,
    prompt: `turn ${turn + 1}`,
    before: boundary(state, random() < 0.9, random() < 0.3 ? ["skip.bin"] : []),
    after: boundary(states[turn + 1] ?? {}, random() < 0.9, random() < 0.3 ? ["skip.bin", "other.bin"] : []),
  }));
  scenarios.push({
    name: `generated diff ${index}`,
    files: [snapshot(id, metadata(id), session({ checkpoints: points })), ...blobs(id, ...contents)],
    commands: [
      command(["diff", id]),
      ...points.map((point) => command(["diff", id], { "--turn": String(point.turnId) })),
      command(["diff", id], { "--file": pick(random, fileNames) }),
      command(["diff", id], { "--turn": "1", "--file": pick(random, fileNames) }),
    ],
  });
}

// ─── Running them ─────────────────────────────────────────────────────────────

/** The revision the store gives a snapshot file, which a fresh summary cache names. */
function revisionOf(path: string): string {
  const stat = statSync(path, { bigint: true });
  return `${stat.ino}:${stat.size}:${stat.mtimeNs}:${stat.ctimeNs}`;
}

let scenarioIndex = 0;
const results: unknown[] = [];
for (const scenario of scenarios) {
  scenarioIndex += 1;
  const dir = join(base, `s${scenarioIndex}`);
  const workspace = join(dir, "project");
  mkdirSync(workspace, { recursive: true });
  process.env.UBUME_DATA_DIR = join(dir, "data");
  process.env.CODEXA_DATA_DIR = join(dir, "legacy");
  const key = workspaceStorageKey(workspace);
  const at = (path: string) => join(dir, "data", path.split("<key>").join(key));
  const fill = (text: string) => text.split("<workspace>").join(workspace);
  for (const file of scenario.files) {
    const target = at(file.path);
    mkdirSync(dirname(target), { recursive: true });
    if (file.summaryOf) {
      const snapshotPath = at(`chats/<key>/conversations/${file.summaryOf}/snapshot.json`);
      writeFileSync(target, JSON.stringify({ version: 1, revision: revisionOf(snapshotPath), metadata: JSON.parse(fill(JSON.stringify(file.metadata))) }));
    } else {
      writeFileSync(target, fill(file.text ?? ""));
    }
  }
  const norm = (text: string) => text.split(dir).join("<scenario>").split(key).join("<key>");
  const dataRoot = resolveUbumeWorkspaceDataDir(workspace, { readOnly: true });
  const outcomes = [];
  for (const cmd of scenario.commands) {
    const diagnostics: string[] = [];
    const store = new ConversationStore(workspace, { onDiagnostic: (message: string) => diagnostics.push(message) });
    let result: unknown;
    try {
      const outcome = await runSessionsCommand({
        workspace,
        dataRoot,
        store,
        args: { positional: cmd.positional, values: new Map(cmd.values) },
      });
      result = {
        data: norm(JSON.stringify(outcome.data)),
        human: outcome.human === undefined ? null : norm(outcome.human),
        exitCode: outcome.exitCode ?? null,
      };
    } catch (error) {
      result = {
        thrown: {
          command: error instanceof CommandError,
          message: norm((error as Error).message),
          exitCode: (error as { exitCode?: number }).exitCode ?? null,
          code: (error as { code?: string }).code ?? null,
        },
      };
    }
    outcomes.push({ command: cmd, result, diagnostics: diagnostics.map(norm) });
  }
  results.push({ name: scenario.name, files: scenario.files, outcomes });
}

// ─── Workspace resolution ─────────────────────────────────────────────────────

const wsDir = join(base, "resolution");
const project = join(wsDir, "project");
mkdirSync(join(project, "sub"), { recursive: true });
writeFileSync(join(wsDir, "file.txt"), "x");
symlinkSync(project, join(wsDir, "link"));
symlinkSync(join(wsDir, "loop-a"), join(wsDir, "loop-b"));
symlinkSync(join(wsDir, "loop-b"), join(wsDir, "loop-a"));
symlinkSync(join(wsDir, "file.txt"), join(wsDir, "file-link"));
/** Cases name the folder `<base>`: the `--cwd` value, the working directory and `CODEX_WORKSPACE_ROOT`. */
const resolutionCases: [string | null, string, string | null][] = [
  ["<base>/project", "<base>", null],
  ["project", "<base>", null],
  ["project/", "<base>", null],
  ["project/sub/..", "<base>", null],
  ["./project/./sub", "<base>", null],
  ["link", "<base>", null],
  ["link/sub", "<base>", null],
  ["<base>/link/", "<base>/project/sub", null],
  ["missing", "<base>", null],
  ["file.txt", "<base>", null],
  ["file-link", "<base>", null],
  ["loop-a", "<base>", null],
  ["", "<base>/project", null],
  [null, "<base>/project", null],
  [null, "<base>", "<base>/project"],
  [null, "<base>", "  <base>/project/sub  "],
  [null, "<base>", "<base>/missing"],
  [null, "<base>", "<base>/file.txt"],
  [null, "<base>/project", "   "],
  ["sub", "<base>/project", null],
  ["..", "<base>/project/sub", null],
  ["/", "<base>", null],
];
const realCwd = process.cwd();
const fillBase = (text: string) => text.split("<base>").join(wsDir);
const resolution = resolutionCases.map(([cwd, processCwd, root]) => {
  process.chdir(fillBase(processCwd));
  if (root === null) delete process.env.CODEX_WORKSPACE_ROOT;
  else process.env.CODEX_WORKSPACE_ROOT = fillBase(root);
  let result: unknown;
  try {
    result = { workspace: commandWorkspace(cwd === null ? undefined : fillBase(cwd)).split(wsDir).join("<base>") };
  } catch (error) {
    result = {
      thrown: {
        command: error instanceof CommandError,
        message: (error as Error).message.split(wsDir).join("<base>"),
        exitCode: (error as { exitCode?: number }).exitCode ?? null,
        code: (error as { code?: string }).code ?? null,
      },
    };
  }
  return { cwd, processCwd, root, result };
});
process.chdir(realCwd);
delete process.env.CODEX_WORKSPACE_ROOT;

writeGolden("core", "headless_base_sessions.json", { scenarios: results, resolution });

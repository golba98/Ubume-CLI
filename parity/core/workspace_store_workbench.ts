/**
 * Goldens for the workbench half of saved conversations, as the reference's store reads and
 * writes it: which keys its validator (`parseWorkbench`) never checks, and what happens to a
 * snapshot written before such a key existed.
 *
 * A snapshot holding every key of every kind of object the workbench saves is the base. Each
 * case deletes one key at one place (every place in turn) and records whether `parseWorkbench`
 * still accepts the snapshot, the value it returns, and, through the real store, the
 * diagnostics and the bytes a load followed by a save writes. A case that is accepted names a
 * key the validator never checks: a snapshot from an older version without it must load.
 */
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { isolate, load, writeGolden } from "../lib.ts";

const base = isolate();
const { ConversationStore } = await load("src/core/workspace/conversationStore.ts");
const { parseWorkbench } = await load("src/session/workbenchSnapshot.ts");

const clone = <T>(value: T): T => JSON.parse(JSON.stringify(value));
const HASH_A = "a".repeat(64);
const HASH_B = "b".repeat(64);
const image = { path: "/tmp/shot.png", mediaType: "image/png", name: "shot.png", bytes: 2048 };
const activity = (path: string) => ({
  path,
  operation: "modified",
  detectedAt: 1_700_000_000_500,
  addedLines: 2,
  removedLines: 1,
  diffLines: [
    { kind: "removed", text: "old" },
    { kind: "added", text: "new" },
  ],
});
const boundary = (hash: string) => ({
  files: { "src/a.ts": { hash, mode: 420 } },
  complete: true,
  skipped: ["big.bin"],
});

/** Every key of every object kind the workbench saves, each with a valid value. */
const FULL = {
  version: 1,
  events: [
    { id: 1, type: "user", createdAt: 1_700_000_000_000, prompt: "Fix it", turnId: 1 },
    {
      id: 2,
      type: "run",
      createdAt: 1_700_000_000_001,
      startedAt: 1_700_000_000_001,
      durationMs: 1200,
      backendId: "codex-subprocess",
      backendLabel: "Codex",
      runtime: {
        provider: "openai",
        model: "gpt-5.4",
        mode: "auto-edit",
        planMode: false,
        antigravityCommandPath: "/bin/agy",
        codexCommandPath: "/bin/codex",
        reasoningLevel: "high",
        policy: {
          approvalPolicy: "on-request",
          sandboxMode: "workspace-write",
          networkAccess: false,
          writableRoots: ["/work"],
          serviceTier: "flex",
          personality: "pragmatic",
          allowExternalFileImport: false,
          attachmentDir: ".ubume/attachments",
        },
      },
      prompt: "Fix it",
      progressEntries: [
        {
          id: "p1",
          source: "reasoning",
          text: "Thinking",
          sequence: 1,
          createdAt: 1_700_000_000_002,
          updatedAt: 1_700_000_000_003,
          blocks: [
            {
              id: "b1",
              text: "Thinking",
              sequence: 1,
              createdAt: 1_700_000_000_002,
              updatedAt: 1_700_000_000_003,
              status: "completed",
              streamSeq: 1,
            },
          ],
          pendingNewlineCount: 0,
        },
      ],
      status: "completed",
      summary: "Done",
      truncatedOutput: false,
      toolActivities: [
        {
          authorization: "approved",
          id: "t1",
          command: "ls",
          status: "completed",
          startedAt: 1_700_000_000_004,
          completedAt: 1_700_000_000_005,
          summary: "listed",
          output: "a.ts",
          outputTruncated: false,
          streamSeq: 2,
        },
      ],
      activity: [activity("src/a.ts")],
      touchedFileCount: 1,
      activitySummary: {
        created: 0,
        modified: 1,
        deleted: 0,
        totalActivityCount: 1,
        recent: [activity("src/a.ts")],
      },
      errorMessage: null,
      turnId: 1,
      streamItems: [
        { streamSeq: 1, kind: "thinking", refId: "b1" },
        { streamSeq: 2, kind: "action", refId: "t1" },
        { streamSeq: 3, kind: "response", refId: "r1" },
        { streamSeq: 4, kind: "plan", refId: "plan-2" },
      ],
      responseSegments: [
        { id: "r1", streamSeq: 3, chunks: ["Done."], status: "completed", startedAt: 1_700_000_000_006 },
      ],
      lastStreamSeq: 4,
      activeResponseSegmentId: null,
      plan: { id: "plan-2", streamSeq: 4, chunks: ["Plan"], status: "completed", startedAt: 1_700_000_000_007 },
      approvedPlan: "Plan",
      responsePresentation: "assistant",
    },
    {
      id: 3,
      type: "assistant",
      createdAt: 1_700_000_000_008,
      content: "Done.",
      contentChunks: [],
      turnId: 1,
    },
    { id: 4, createdAt: 1_700_000_000_009, type: "shell", command: "ls", lines: ["a.ts"], stderrLines: [], summary: "ok", status: "completed", exitCode: 0, durationMs: 12 },
    { id: 5, type: "system", createdAt: 1_700_000_000_010, title: "Note", content: "Saved" },
    { id: 6, type: "error", createdAt: 1_700_000_000_011, title: "Oops", content: "Failed" },
  ],
  uiState: { kind: "AWAITING_USER_ACTION", turnId: 1, question: "Continue?" },
  plan: {
    kind: "collecting_feedback",
    originalPrompt: "Plan it",
    executionMode: "auto-edit",
    constraints: ["small"],
    planFilePath: "/plans/p.md",
    currentPlan: "Plan",
    mode: "revise",
  },
  draft: "unsent",
  cursor: 3,
  history: ["Fix it"],
  pastes: [["[Pasted Content 12 chars]", ["pasted text!"]]],
  images: [["[Image 1]", image]],
  files: [["[File src/a.ts]", { path: "src/a.ts", content: "export {}", hash: HASH_A }]],
  queue: [
    { id: "q1", display: "Next", submitted: "Next please", images: [image], createdAt: 1_700_000_000_012 },
  ],
  checkpoints: [
    {
      id: "c1",
      turnId: 1,
      messageCount: 0,
      prompt: "Fix it",
      before: boundary(HASH_A),
      after: boundary(HASH_B),
      recoveryInvalidated: false,
    },
  ],
  restoredFileBoundary: boundary(HASH_A),
};

if (!parseWorkbench(FULL)) throw new Error("the full snapshot must be valid");

type Path = (string | number)[];

/** Every place a key can be deleted: the path of its object and the key. */
function keyPaths(value: unknown, path: Path = []): Path[] {
  const out: Path[] = [];
  if (Array.isArray(value)) {
    value.forEach((item, index) => out.push(...keyPaths(item, [...path, index])));
  } else if (value && typeof value === "object") {
    for (const [key, child] of Object.entries(value)) {
      out.push([...path, key]);
      out.push(...keyPaths(child, [...path, key]));
    }
  }
  return out;
}

function without(value: unknown, path: Path): unknown {
  const copy = clone(value) as Record<string | number, unknown>;
  let parent: Record<string | number, unknown> = copy;
  for (const step of path.slice(0, -1)) parent = parent[step] as Record<string | number, unknown>;
  delete parent[path[path.length - 1] as string];
  return copy;
}

const workspace = join(base, "project");
const root = join(base, "conversations");
mkdirSync(workspace, { recursive: true });
/** Machine paths and random recovery-file names, which differ between runs. */
const norm = (text: string) =>
  text
    .split(base)
    .join("<base>")
    .replace(/snapshot\.recovery-[0-9a-f-]{36}\.json/g, "snapshot.recovery-<uuid>.json");

const metadata = {
  version: 1,
  id: "chat_w",
  title: "Workbench",
  createdAt: "2026-01-01T00:00:00.000Z",
  updatedAt: "2026-01-01T00:00:00.000Z",
  providerId: "openai",
  modelId: "gpt-5.4",
  backendKind: "codex-cli-auth",
  messageCount: 1,
  workspaceRoot: workspace,
  originalWorkspaceRoot: workspace,
  lastActivityAt: "2026-01-01T00:00:00.000Z",
};

/** Writes `session` as conversation `id`, then loads and saves it through the real store. */
function roundTrip(id: string, session: unknown) {
  const input = `${JSON.stringify(
    {
      version: 2,
      metadata: { ...metadata, id },
      messages: [{ role: "user", content: "Fix it" }],
      session,
    },
    null,
    2,
  )}\n`;
  const dir = join(root, id);
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, "snapshot.json"), input);
  const diagnostics: string[] = [];
  const store = new ConversationStore(workspace, {
    rootDir: root,
    now: () => new Date("2026-02-01T00:00:00.000Z"),
    idFactory: () => "unused",
    onDiagnostic: (message: string) => diagnostics.push(message),
  });
  const record = store.load(id);
  // A snapshot the store cannot load at all is left as it is.
  if (record) store.save(record);
  return {
    accepted: parseWorkbench(clone(session)) !== undefined,
    input: norm(input),
    loadedSession: record?.session ?? null,
    saved: norm(readFileSync(join(dir, "snapshot.json"), "utf8")),
    diagnostics: diagnostics.map(norm),
    loadedRecord: record !== null,
  };
}

const cases: unknown[] = [];
const paths: (Path | null)[] = [null, ...keyPaths(FULL)];
paths.forEach((path, index) => {
  const session = path ? without(FULL, path) : clone(FULL);
  const { loadedRecord: _, ...result } = roundTrip(`chat_w${index}`, session);
  cases.push({ path, ...result });
});

writeGolden("core", "workspace_store_workbench.json", { base: "<base>", cases });

/**
 * Values of another type in each place. A place the validator does not check, or checks
 * loosely, takes any of them; the typed model may not, and the store must still load what
 * the reference loads. Only a digest of the saved bytes is kept so the golden stays small;
 * the snapshot's input is the full one with `path` set to `values[value]`.
 */
const values: unknown[] = ["odd", -1, 0.5, 1e21, true, null, {}, []];
const replaced = (path: Path, value: unknown) => {
  const copy = clone(FULL) as Record<string | number, unknown>;
  let parent: Record<string | number, unknown> = copy;
  for (const step of path.slice(0, -1)) parent = parent[step] as Record<string | number, unknown>;
  parent[path[path.length - 1] as string] = clone(value);
  return copy;
};
const digest = (text: string) => new Bun.CryptoHasher("sha256").update(text).digest("hex");
const valueCases: unknown[] = [];
keyPaths(FULL).forEach((path, pathIndex) => {
  values.forEach((value, valueIndex) => {
    const result = roundTrip(`chat_v${pathIndex}-${valueIndex}`, replaced(path, value));
    valueCases.push({
      path,
      value: valueIndex,
      accepted: result.accepted,
      loaded: result.loadedSession !== null,
      loadedRecord: result.loadedRecord,
      savedSha256: digest(result.saved),
      diagnostics: result.diagnostics,
    });
  });
});

writeGolden("core", "workspace_store_workbench_values.json", {
  base: "<base>",
  values,
  cases: valueCases,
});

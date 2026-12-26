/**
 * Goldens for exact-byte checkpoints (`src/core/workspace/checkpoints.ts`).
 *
 * - `patches`: the unified diffs a restore preview shows, from jsdiff's `createTwoFilesPatch`
 *   with the store's options, over a corpus of text pairs.
 * - `scenarios`: programs of file edits and store calls run against the real store, with every
 *   result and, where asked, every file of the workspace and of the store (bytes, mode and,
 *   for the journal, its text).
 * - `crashes`: for a restore stopped at each of its steps, the files the stop leaves (built
 *   here by doing what the restore had done up to that step) and what startup recovery then
 *   makes of them.
 *
 * Git is run with empty global and system configuration. Paths are written relative to the
 * scenario folder; random temporary names are written as `<uuid>`.
 */
import { execFileSync } from "node:child_process";
import {
  chmodSync,
  existsSync,
  lstatSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  readlinkSync,
  renameSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { join } from "node:path";
import { int, isolate, load, pick, rng, writeGolden } from "../lib.ts";

const base = isolate();
const emptyConfig = join(base, "empty-gitconfig");
writeFileSync(emptyConfig, "");
Object.assign(process.env, {
  GIT_CONFIG_GLOBAL: emptyConfig,
  GIT_CONFIG_SYSTEM: emptyConfig,
  GIT_CONFIG_NOSYSTEM: "1",
  GIT_AUTHOR_NAME: "parity",
  GIT_AUTHOR_EMAIL: "parity@example.invalid",
  GIT_COMMITTER_NAME: "parity",
  GIT_COMMITTER_EMAIL: "parity@example.invalid",
});
process.umask(0o022);

const { CheckpointStore, pendingFileRecoveries, assertFileRecoveryReady } = await load(
  "src/core/workspace/checkpoints.ts",
);
const { createTwoFilesPatch } = await load("node_modules/diff/libesm/index.js");

// ─── Patches ──────────────────────────────────────────────────────────────────

const random = rng(0xc4ec);
const words = ["a", "b", "c", "same", "", " ", "é", "😀", "\t", "x y", "line\r", "\\ No"];
const text = (lines: number) => {
  const out: string[] = [];
  for (let index = 0; index < lines; index += 1) out.push(pick(random, words));
  return out.join(pick(random, ["\n", "\n", "\r\n"])) + (random() < 0.5 ? "\n" : "");
};
const pairs: [string, string, string][] = [
  ["dirty.ts", "dirty\r\nline\r\n", "new\n"],
  ["a", "", ""],
  ["a", "", "x"],
  ["a", "x", ""],
  ["a", "x", "x\n"],
  ["a", "x\n", "x"],
  ["a b/c d.ts", "one\ntwo\nthree\n", "one\nTWO\nthree\n"],
  ["src/é😀.md", "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n14\n", "1\n2\n3\nfour\n5\n6\n7\n8\n9\n10\n11\nTWELVE\n13\n14\n"],
  ["long", Array.from({ length: 50 }, (_, i) => `l${i}`).join("\n"), Array.from({ length: 50 }, (_, i) => (i % 7 ? `l${i}` : `m${i}`)).join("\n")],
];
for (let index = 0; index < 400; index += 1) {
  const before = text(int(random, 0, 20));
  const after =
    random() < 0.5
      ? before
          .split("\n")
          .map((line) => (random() < 0.15 ? pick(random, words) : line))
          .filter(() => random() < 0.95)
          .join("\n")
      : text(int(random, 0, 20));
  pairs.push([pick(random, ["a", "src/x.ts", "üñí.txt"]), before, after]);
}
const patches: unknown[] = [];
for (const [path, before, after] of pairs) {
  const patch = await new Promise<string>((resolve) =>
    createTwoFilesPatch(path, path, before, after, "before", "after", {
      context: 3,
      timeout: 1000,
      callback: (value: string | undefined) => resolve(value ?? "<timeout>"),
    }),
  );
  if (patch === "<timeout>") throw new Error("a corpus diff timed out");
  patches.push({ path, before, after, patch });
}

// ─── Scenarios ────────────────────────────────────────────────────────────────

type Step = Record<string, unknown> & { op: string };
/** A managed scenario keeps its stores in the workspace's data folder, as the app does. */
type Scenario = { name: string; managed?: boolean; steps: Step[] };

const HELLO = "hello\n";

const scenarios: Scenario[] = [
  {
    name: "exact byte recovery of a dirty baseline, CRLF, modes, additions and deletions",
    steps: [
      { op: "write", path: "dirty.ts", text: "dirty\r\nline\r\n", mode: 0o755 },
      { op: "write", path: "deleted.ts", text: "restore me" },
      { op: "write", path: "keep.ts", text: "keep" },
      { op: "capture", name: "before" },
      { op: "write", path: "dirty.ts", text: "new\n" },
      { op: "write", path: "created.ts", text: "new" },
      { op: "rm", path: "deleted.ts" },
      { op: "chmod", path: "keep.ts", mode: 0o600 },
      { op: "capture", name: "after" },
      { op: "changed", before: "before", after: "after" },
      { op: "patch", before: "before", after: "after", path: "dirty.ts" },
      { op: "patch", before: "before", after: "after", path: "created.ts" },
      { op: "patch", before: "before", after: "after", path: "deleted.ts" },
      { op: "patch", before: "before", after: "after", path: "nowhere" },
      { op: "preview", name: "ops", points: [{ before: "before", after: "after" }] },
      { op: "restore", ops: "ops" },
      { op: "files" },
      { op: "recover" },
    ],
  },
  {
    name: "created then modified files rewind to absence",
    steps: [
      { op: "capture", name: "before" },
      { op: "write", path: "a", text: "first" },
      { op: "capture", name: "after" },
      { op: "write", path: "a", text: "second" },
      { op: "capture", name: "last" },
      {
        op: "preview",
        name: "ops",
        points: [
          { before: "before", after: "after" },
          { before: "after", after: "last" },
        ],
      },
      { op: "restore", ops: "ops" },
      { op: "files" },
    ],
  },
  {
    name: "later manual edits block restoration",
    steps: [
      { op: "write", path: "a", text: "old" },
      { op: "capture", name: "before" },
      { op: "write", path: "a", text: "agent" },
      { op: "capture", name: "after" },
      { op: "preview", name: "ops", points: [{ before: "before", after: "after" }] },
      { op: "write", path: "a", text: "manual" },
      { op: "restore", ops: "ops" },
      { op: "files" },
      { op: "chmod", path: "a", mode: 0o700 },
      { op: "write", path: "a", text: "agent" },
      { op: "restore", ops: "ops" },
      { op: "files" },
    ],
  },
  {
    name: "manual changes between turns block rewind",
    steps: [
      { op: "write", path: "a", text: "old" },
      { op: "capture", name: "before" },
      { op: "write", path: "a", text: "agent" },
      { op: "capture", name: "after" },
      { op: "write", path: "a", text: "manual" },
      { op: "capture", name: "nextBefore" },
      { op: "write", path: "a", text: "agent again" },
      { op: "capture", name: "nextAfter" },
      {
        op: "preview",
        name: "ops",
        points: [
          { before: "before", after: "after" },
          { before: "nextBefore", after: "nextAfter" },
        ],
      },
      { op: "write", path: "b", text: "b0" },
      { op: "capture", name: "b-before" },
      { op: "write", path: "b", text: "b1" },
      { op: "capture", name: "b-after" },
      { op: "write", path: "a", text: "unrecorded" },
      { op: "capture", name: "b-later-before" },
      { op: "write", path: "c", text: "c" },
      { op: "capture", name: "b-later-after" },
      {
        op: "preview",
        name: "unrecorded",
        points: [
          { before: "b-before", after: "b-after" },
          { before: "b-later-before", after: "b-later-after" },
        ],
      },
    ],
  },
  {
    name: "previews refuse missing, superseded and incomplete history",
    steps: [
      { op: "write", path: "a", text: "old" },
      { op: "capture", name: "before" },
      { op: "write", path: "a", text: "new" },
      { op: "capture", name: "after" },
      { op: "preview", name: "none", points: [] },
      { op: "preview", name: "running", points: [{ before: "before" }] },
      {
        op: "preview",
        name: "superseded",
        points: [{ before: "before", after: "after", recoveryInvalidated: true }],
      },
      {
        op: "preview",
        name: "not superseded",
        points: [{ before: "before", after: "after", recoveryInvalidated: false }],
      },
      { op: "preview", name: "incomplete", points: [{ before: "before", after: "after", beforeIncomplete: true }] },
      { op: "preview", name: "incomplete after", points: [{ before: "before", after: "after", afterIncomplete: true }] },
      {
        op: "preview",
        name: "skipped",
        points: [{ before: "before", after: "after", skip: ["a"] }],
      },
      { op: "preview", name: "same", points: [{ before: "before", after: "before" }] },
      { op: "rm", path: "a" },
      { op: "symlink", path: "a", target: ".." },
      { op: "preview", name: "symlink", points: [{ before: "before", after: "after" }] },
      { op: "rm", path: "a" },
      { op: "mkdir", path: "a" },
      { op: "preview", name: "folder", points: [{ before: "before", after: "after" }] },
    ],
  },
  {
    name: "a missing or corrupt blob stops previews and patches",
    steps: [
      { op: "write", path: "a", text: "old" },
      { op: "capture", name: "before" },
      { op: "write", path: "a", text: "new" },
      { op: "capture", name: "after" },
      { op: "corrupt", boundary: "before", path: "a", text: "corrupt" },
      { op: "patch", before: "before", after: "after", path: "a" },
      { op: "preview", name: "ops", points: [{ before: "before", after: "after" }] },
      { op: "removeBlob", boundary: "before", path: "a" },
      { op: "patch", before: "before", after: "after", path: "a" },
      { op: "preview", name: "ops", points: [{ before: "before", after: "after" }] },
    ],
  },
  {
    name: "startup recovery rolls a journal back",
    managed: true,
    steps: [
      { op: "write", path: "a", text: "old" },
      { op: "write", path: "sub/b", text: "old b", mode: 0o640 },
      { op: "capture", name: "before" },
      { op: "write", path: "a", text: "new" },
      { op: "rm", path: "sub/b" },
      { op: "rm", path: "sub" },
      { op: "write", path: "c", text: "created" },
      { op: "capture", name: "after" },
      { op: "preview", name: "ops", points: [{ before: "before", after: "after" }] },
      { op: "journalFor", ops: "ops" },
      { op: "write", path: "a", text: "old" },
      { op: "write", path: "sub/b", text: "old b", mode: 0o640 },
      { op: "rm", path: "c" },
      { op: "pending" },
      { op: "recover" },
      { op: "files" },
      { op: "pending" },
      { op: "recover" },
    ],
  },
  {
    name: "recovery stops at later edits without changing files",
    steps: [
      { op: "write", path: "a", text: "old" },
      { op: "write", path: "b", text: "old" },
      { op: "capture", name: "before" },
      { op: "write", path: "a", text: "new" },
      { op: "write", path: "b", text: "new" },
      { op: "capture", name: "after" },
      { op: "preview", name: "ops", points: [{ before: "before", after: "after" }] },
      { op: "journalFor", ops: "ops" },
      { op: "write", path: "a", text: "old" },
      { op: "write", path: "b", text: "manual" },
      { op: "recover" },
      { op: "files" },
    ],
  },
  {
    name: "odd journals",
    steps: [
      { op: "write", path: "a", text: "old" },
      { op: "capture", name: "before" },
      { op: "write", path: "a", text: "new" },
      { op: "capture", name: "after" },
      { op: "write", path: "a", text: "old" },
      ...[
        "",
        "invalid",
        "{",
        "null",
        "5",
        '"text"',
        "[]",
        "{}",
        '{"version":2,"operations":[]}',
        '{"version":"1","operations":[]}',
        '{"version":1,"operations":{}}',
        '{"version":1,"operations":[]}',
        '{"version":1.0,"operations":[null]}',
        '{"version":1,"operations":[0]}',
        '{"version":1,"operations":["a"]}',
        '{"version":1,"operations":[{"path":5}]}',
        '{"version":1,"operations":[{"path":"../escape"}]}',
        '{"version":1,"operations":[{"path":"/abs"}]}',
        '{"version":1,"operations":[{"path":"missing"}]}',
        '{"version":1,"operations":[{"path":"a"}]}',
        '{"version":1,"operations":[{"path":"a","current":"x"}]}',
        '{"version":1,"operations":[{"path":"a","current":{"hash":"zz","mode":420}}]}',
      ].map((text) => ({ op: "journal", text })),
      { op: "journalRecover", current: { boundary: "before", path: "a" }, target: { boundary: "after", path: "a" } },
      ...[undefined, null, "644", "abc", "", -1, 1.5, 4294967296, true, {}, [], 0o600, 0o4755, "0x1ff", [5], "0o777", 1e3, 4294967296 + 0o640, " 12 ", "1e2"].map(
        (mode) => ({
          op: "journalRecover",
          current: { boundary: "before", path: "a", mode: mode === undefined ? "<undefined>" : mode },
          target: { boundary: "after", path: "a" },
          currentIsNow: false,
        }),
      ),
    ],
  },
  {
    name: "git lists tracked deletions and the boundary stays complete",
    steps: [
      { op: "git", args: ["init", "--quiet"] },
      { op: "write", path: "tracked.ts", text: "original\n" },
      { op: "write", path: ".gitignore", text: "*.log\n" },
      { op: "write", path: "out.log", text: "ignored" },
      { op: "write", path: ".env", text: "secret" },
      { op: "write", path: "untracked.ts", text: "untracked\n" },
      { op: "git", args: ["add", "tracked.ts"] },
      { op: "capture", name: "before" },
      { op: "rm", path: "tracked.ts" },
      { op: "capture", name: "after" },
      { op: "preview", name: "ops", points: [{ before: "before", after: "after" }] },
      { op: "restore", ops: "ops" },
      { op: "files" },
    ],
  },
  {
    name: "nested ignore rules, binary and oversized files",
    steps: [
      { op: "write", path: ".gitignore", text: "*.log\n" },
      { op: "write", path: "src/.gitignore", text: "secret.ts\n" },
      { op: "write", path: "src/visible.ts", text: "old context" },
      { op: "write", path: "src/secret.ts", text: "secret" },
      { op: "write", path: "out.log", text: "ignored" },
      { op: "write", path: ".env", text: "secret" },
      { op: "write", path: "image.bin", bytes: [0, 1] },
      { op: "write", path: "latin1.txt", bytes: [0x63, 0x61, 0x66, 0xe9] },
      { op: "write", path: "bom.txt", bytes: [0xef, 0xbb, 0xbf, 0x68] },
      { op: "fill", path: "large", byte: 0x78, count: 1024 * 1024 + 1 },
      { op: "fill", path: "limit", byte: 0x79, count: 1024 * 1024 },
      { op: "capture", name: "boundary" },
    ],
  },
  {
    name: "prototype names, index-like names and unicode keep their order",
    steps: [
      { op: "capture", name: "before" },
      { op: "write", path: "__proto__", text: "first" },
      { op: "write", path: "constructor", text: "second" },
      { op: "write", path: "10", text: "ten" },
      { op: "write", path: "2", text: "two" },
      { op: "write", path: "01", text: "zero one" },
      { op: "write", path: "é.md", text: "accent" },
      { op: "write", path: "Z", text: "upper" },
      { op: "write", path: "dir/hasOwnProperty", text: "own" },
      { op: "capture", name: "after" },
      { op: "changed", before: "before", after: "after" },
      { op: "preview", name: "ops", points: [{ before: "before", after: "after" }] },
      { op: "restore", ops: "ops" },
      { op: "files" },
    ],
  },
  {
    name: "capture across batches shares blobs",
    steps: [
      ...Array.from({ length: 75 }, (_, i) => ({
        op: "write",
        path: `nested/deep/file${String(i).padStart(3, "0")}.ts`,
        text: i % 3 === 0 ? "shared content\n" : `unique ${i}\n`,
      })),
      { op: "capture", name: "boundary" },
      { op: "capture", name: "again" },
      { op: "store" },
    ],
  },
  {
    name: "paths below a symlinked folder are skipped",
    steps: [
      { op: "write", path: "real/a.ts", text: "a\n" },
      { op: "write", path: "plain.ts", text: "plain\n" },
      { op: "git", args: ["init", "-q"] },
      { op: "git", args: ["add", "real/a.ts", "plain.ts"] },
      { op: "rm", path: "real/a.ts" },
      { op: "rm", path: "real" },
      { op: "write", path: "../outside/a.ts", text: "outside\n" },
      { op: "symlink", path: "real", target: "../outside" },
      { op: "symlink", path: "link.ts", target: "plain.ts" },
      { op: "capture", name: "boundary" },
    ],
  },
  {
    name: "pending recoveries block other conversations",
    managed: true,
    steps: [
      { op: "pending" },
      { op: "journal", text: "{}", conversation: "chat_b" },
      { op: "journal", text: "{}", conversation: "chat_a-1" },
      { op: "mkdirData", path: "checkpoints/chat_c" },
      { op: "mkdirData", path: "checkpoints/not-a-chat/restore.json" },
      { op: "writeData", path: "checkpoints/chat_file", text: "x" },
      { op: "pending" },
      { op: "pending", recovering: "chat_b" },
      { op: "pending", recovering: "chat_a-1" },
    ],
  },
  {
    name: "conversation names are checked",
    steps: [
      { op: "open", conversation: "chat_ok-1" },
      { op: "open", conversation: "chat_" },
      { op: "open", conversation: "chat_a/b" },
      { op: "open", conversation: "other" },
      { op: "open", conversation: "chat_é" },
    ],
  },
  {
    name: "restoring the same file history twice",
    steps: [
      { op: "write", path: "a", text: HELLO },
      { op: "capture", name: "before" },
      { op: "write", path: "a", text: "bye\n" },
      { op: "capture", name: "after" },
      { op: "preview", name: "ops", points: [{ before: "before", after: "after" }] },
      { op: "restore", ops: "ops" },
      { op: "restore", ops: "ops" },
      { op: "preview", name: "again", points: [{ before: "before", after: "after" }] },
      { op: "files" },
    ],
  },
];

const scenarioRoot = (index: number) => join(base, "scenarios", String(index));
const results: unknown[] = [];
const norm = (root: string, value: string) =>
  value
    .split(root)
    .join("<scenario>")
    .replace(/\.ubume-restore-[0-9a-f-]{36}/g, ".ubume-restore-<uuid>")
    .replace(/restore\.json\.[0-9a-f-]{36}\.tmp/g, "restore.json.<uuid>.tmp");

/** Every file under `folder`: bytes as text when they are UTF-8, its mode, or a link target. */
function tree(folder: string, root: string): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  const walk = (dir: string) => {
    if (!existsSync(dir)) return;
    for (const name of readdirSync(dir).sort()) {
      // Git's own files hold times and are not the store's business.
      if (name === ".git") continue;
      const full = join(dir, name);
      const stat = lstatSync(full);
      const key = norm(root, full.slice(folder.length + 1));
      if (stat.isSymbolicLink()) out[key] = { link: readlinkSync(full) };
      else if (stat.isDirectory()) {
        out[`${key}/`] = { mode: stat.mode & 0o777 };
        walk(full);
      } else {
        let bytes: Buffer;
        try {
          bytes = readFileSync(full);
        } catch {
          // A file restored with no permission bits cannot be read back.
          out[key] = { unreadable: true, mode: stat.mode & 0o777 };
          continue;
        }
        out[key] = { bytes: [...bytes].length > 512 ? `${bytes.length} bytes` : [...bytes], mode: stat.mode & 0o777 };
      }
    }
  };
  walk(folder);
  return out;
}

for (const [index, scenario] of scenarios.entries()) {
  const root = scenarioRoot(index);
  const workspace = join(root, "project");
  mkdirSync(workspace, { recursive: true });
  // Managed stores find their folder through the data folder variable.
  process.env.UBUME_DATA_DIR = join(root, "managed-data");
  const dataRoot = scenario.managed ? undefined : join(root, "data");
  const stores = new Map<string, InstanceType<typeof CheckpointStore>>();
  const storeFor = (conversation = "chat_test") => {
    if (!stores.has(conversation)) stores.set(conversation, new CheckpointStore(workspace, conversation, dataRoot));
    return stores.get(conversation)!;
  };
  const boundaries = new Map<string, any>();
  const operations = new Map<string, any>();
  const out: unknown[] = [];
  const attempt = async (work: () => unknown) => {
    try {
      const value = await work();
      return { ok: value === undefined ? null : JSON.parse(JSON.stringify(value)) };
    } catch (error) {
      return { error: norm(root, (error as Error).message) };
    }
  };
  const point = (spec: Record<string, unknown>, id: number) => {
    const before = structuredClone(boundaries.get(spec.before as string));
    const after = spec.after ? structuredClone(boundaries.get(spec.after as string)) : undefined;
    if (spec.beforeIncomplete) before.complete = false;
    if (spec.afterIncomplete) after.complete = false;
    if (spec.skip) after.skipped.push(...(spec.skip as string[]));
    return {
      id: String(id),
      turnId: id,
      messageCount: 0,
      prompt: "edit",
      before,
      ...(after ? { after } : {}),
      ...(spec.recoveryInvalidated !== undefined ? { recoveryInvalidated: spec.recoveryInvalidated } : {}),
    };
  };
  const blobOf = (spec: { boundary: string; path: string }) =>
    join(storeFor().directory, "blobs", boundaries.get(spec.boundary).files[spec.path].hash);
  for (const step of scenario.steps) {
    const path = typeof step.path === "string" ? join(workspace, step.path) : "";
    let result: unknown = null;
    switch (step.op) {
      case "write":
        mkdirSync(join(path, ".."), { recursive: true });
        writeFileSync(path, step.bytes ? Buffer.from(step.bytes as number[]) : (step.text as string));
        if (step.mode !== undefined) chmodSync(path, step.mode as number);
        break;
      case "fill":
        writeFileSync(path, Buffer.alloc(step.count as number, step.byte as number));
        break;
      case "chmod":
        chmodSync(path, step.mode as number);
        break;
      case "rm":
        rmSync(path, { recursive: true });
        break;
      case "mkdir":
        mkdirSync(path, { recursive: true });
        break;
      case "symlink":
        symlinkSync(step.target as string, path);
        break;
      case "git":
        execFileSync("git", step.args as string[], { cwd: workspace, stdio: "ignore" });
        break;
      case "open":
        result = await attempt(() => {
          const store = new CheckpointStore(workspace, step.conversation, dataRoot);
          return norm(root, store.directory);
        });
        break;
      case "capture":
        result = await attempt(async () => {
          const boundary = await storeFor().capture();
          boundaries.set(step.name as string, boundary);
          return boundary;
        });
        break;
      case "changed":
        result = storeFor().changed(boundaries.get(step.before as string), boundaries.get(step.after as string));
        break;
      case "patch":
        result = await attempt(() =>
          storeFor().patch(boundaries.get(step.before as string), boundaries.get(step.after as string), step.path),
        );
        break;
      case "preview":
        result = await attempt(async () => {
          const points = (step.points as Record<string, unknown>[]).map(point);
          const ops = await storeFor().preview(points);
          operations.set(step.name as string, ops);
          return { points, operations: ops };
        });
        break;
      case "restore":
        result = await attempt(() => storeFor().restore(operations.get(step.ops as string)));
        break;
      case "recover":
        result = await attempt(() => storeFor().recover());
        break;
      case "journal": {
        const store = storeFor((step.conversation as string) ?? "chat_test");
        mkdirSync(store.directory, { recursive: true });
        writeFileSync(join(store.directory, "restore.json"), step.text as string);
        if (!step.conversation) {
          result = await attempt(() => store.recover());
          result = { ...(result as object), files: tree(workspace, root) };
          rmSync(join(store.directory, "restore.json"), { force: true });
        }
        break;
      }
      case "journalFor": {
        const store = storeFor();
        mkdirSync(store.directory, { recursive: true });
        const text = JSON.stringify({ version: 1, operations: operations.get(step.ops as string) });
        writeFileSync(join(store.directory, "restore.json"), text);
        result = text;
        break;
      }
      case "journalRecover": {
        // A journal whose files are given as raw JSON, the current file being on disk now.
        const store = storeFor();
        const file = (spec: Record<string, unknown>) => {
          const hash = boundaries.get(spec.boundary as string).files[spec.path as string].hash;
          if (!("mode" in spec)) return boundaries.get(spec.boundary as string).files[spec.path as string];
          return spec.mode === "<undefined>" ? { hash } : { hash, mode: spec.mode };
        };
        const current = file(step.current as Record<string, unknown>);
        const target = file(step.target as Record<string, unknown>);
        // The workspace holds the target, so recovery puts the current file back.
        writeFileSync(join(workspace, "a"), "new");
        chmodSync(join(workspace, "a"), target.mode);
        mkdirSync(store.directory, { recursive: true });
        const text = JSON.stringify({ version: 1, operations: [{ path: "a", target, current }] });
        writeFileSync(join(store.directory, "restore.json"), text);
        result = await attempt(() => store.recover());
        result = { ...(result as object), journal: text, files: tree(workspace, root) };
        rmSync(join(store.directory, "restore.json"), { force: true });
        for (const name of readdirSync(workspace)) if (name.includes(".ubume-restore-")) rmSync(join(workspace, name));
        chmodSync(join(workspace, "a"), 0o644);
        writeFileSync(join(workspace, "a"), "old");
        break;
      }
      case "corrupt":
        writeFileSync(blobOf(step as never), step.text as string);
        break;
      case "removeBlob":
        rmSync(blobOf(step as never));
        break;
      case "pending":
        result = {
          pending: await attempt(() => pendingFileRecoveries(workspace)),
          ready: await attempt(() => assertFileRecoveryReady(workspace, step.recovering)),
        };
        break;
      case "mkdirData":
        mkdirSync(join(resolveData(workspace), step.path as string), { recursive: true });
        break;
      case "writeData":
        mkdirSync(join(resolveData(workspace), step.path as string, ".."), { recursive: true });
        writeFileSync(join(resolveData(workspace), step.path as string), step.text as string);
        break;
      case "files":
        result = tree(workspace, root);
        break;
      case "store":
        result = tree(storeFor().directory, root);
        break;
      default:
        throw new Error(`unknown op ${step.op}`);
    }
    out.push(result);
  }
  results.push({ name: scenario.name, managed: scenario.managed ?? false, steps: scenario.steps, results: out });
}

/** The data folder the store uses for a workspace when given no root of its own. */
function resolveData(workspace: string) {
  return join(new CheckpointStore(workspace, "chat_x").directory, "..", "..");
}

// ─── Crashes ──────────────────────────────────────────────────────────────────

// A restore of four kinds of change, with modes the file creation mask can and cannot keep.
const crashSetup: Step[] = [
  { op: "write", path: "a", text: "a old\n" },
  { op: "write", path: "b", text: "b old\n", mode: 0o666 },
  { op: "write", path: "d", text: "d old\n", mode: 0o750 },
  { op: "capture", name: "before" },
  { op: "write", path: "a", text: "a new\n" },
  { op: "write", path: "b", text: "b new\n" },
  { op: "write", path: "c", text: "c created\n" },
  { op: "rm", path: "d" },
  { op: "capture", name: "after" },
];
const UUID = "00000000-0000-4000-8000-000000000000";
const crashes: unknown[] = [];
async function crashCase(step: string, index: number | null) {
  const root = join(base, "crashes", `${step}-${index ?? "x"}`);
  const workspace = join(root, "project");
  mkdirSync(workspace, { recursive: true });
  const store = new CheckpointStore(workspace, "chat_test", join(root, "data"));
  const boundaries = new Map<string, any>();
  for (const setup of crashSetup) {
    const path = typeof setup.path === "string" ? join(workspace, setup.path) : "";
    if (setup.op === "write") {
      writeFileSync(path, setup.text as string);
      if (setup.mode !== undefined) chmodSync(path, setup.mode as number);
    } else if (setup.op === "rm") rmSync(path);
    else if (setup.op === "capture") boundaries.set(setup.name as string, await store.capture());
  }
  const point = { id: "1", turnId: 1, messageCount: 0, prompt: "edit", before: boundaries.get("before"), after: boundaries.get("after") };
  const ops = await store.preview([point]);
  const journal = join(store.directory, "restore.json");
  const internal = store as unknown as { apply: (path: string, target: unknown) => Promise<void> };
  const writeJournal = (name: string) => {
    mkdirSync(store.directory, { recursive: true, mode: 0o700 });
    writeFileSync(name, JSON.stringify({ version: 1, operations: ops }), { mode: 0o600 });
  };
  // What the restore did before stopping.
  const appliedUpTo = async (count: number) => {
    for (const op of ops.slice(0, count)) await internal.apply(op.path, op.target);
  };
  const temporary = (op: any) => {
    const absolute = join(workspace, op.path);
    const temp = `${absolute}.ubume-restore-${UUID}`;
    const bytes = readFileSync(join(store.directory, "blobs", op.target.hash));
    // The reference keeps only the permission bits and sets them on the temporary file.
    writeFileSync(temp, bytes, { flag: "wx", mode: op.target.mode & 0o777 });
    chmodSync(temp, op.target.mode & 0o777);
    return { absolute, temp };
  };
  switch (step) {
    case "Verified":
      break;
    case "JournalWritten":
      writeJournal(`${journal}.${UUID}.tmp`);
      break;
    case "JournalCommitted":
      writeJournal(journal);
      break;
    case "BeforeOperation":
      writeJournal(journal);
      await appliedUpTo(index!);
      break;
    case "TemporaryWritten":
      writeJournal(journal);
      await appliedUpTo(index!);
      temporary(ops[index!]);
      break;
    case "Renamed": {
      writeJournal(journal);
      await appliedUpTo(index!);
      const { absolute, temp } = temporary(ops[index!]);
      renameSync(temp, absolute);
      break;
    }
    case "Applied":
      writeJournal(journal);
      await appliedUpTo(index! + 1);
      break;
    case "Finished":
      writeJournal(journal);
      await appliedUpTo(ops.length);
      break;
  }
  const stopped = { workspace: tree(workspace, root), store: tree(store.directory, root) };
  let recovered: unknown;
  try {
    recovered = { ok: await store.recover() };
  } catch (error) {
    recovered = { error: norm(root, (error as Error).message) };
  }
  crashes.push({
    step,
    index,
    operations: JSON.parse(JSON.stringify(ops)),
    stopped,
    recovered,
    after: { workspace: tree(workspace, root), store: tree(store.directory, root) },
  });
}
// Operations are sorted by path: a, b, c (removed by the restore), d (written back).
for (const step of ["Verified", "JournalWritten", "JournalCommitted", "Finished"]) await crashCase(step, null);
for (const index of [0, 1, 2, 3]) {
  await crashCase("BeforeOperation", index);
  await crashCase("Applied", index);
  // Removing a file has no temporary file and no rename.
  if (index !== 2) {
    await crashCase("TemporaryWritten", index);
    await crashCase("Renamed", index);
  }
}

writeGolden("core", "workspace_store_checkpoints.json", {
  umask: 0o022,
  patches,
  scenarios: results,
  crashes,
});

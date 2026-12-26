/**
 * Goldens for display activity (`src/core/workspace/workspaceActivity.ts`): line excerpts of
 * two texts, the changes between two snapshots and their run summary, and what a capture of
 * fixture trees on disk holds.
 *
 * Captured files are listed by path (the reference's walk follows the directory listing, whose
 * order depends on the file system); modification times are left out because the replay makes
 * its own copy of each tree.
 */
import { chmodSync, mkdirSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { int, isolate, load, pick, rng, writeGolden } from "../lib.ts";

const base = isolate();
const {
  captureWorkspaceSnapshot,
  captureWorkspaceSnapshotAsync,
  createTextDiffExcerpt,
  createWorkspaceContentCache,
  diffWorkspaceSnapshots,
  summarizeRunActivity,
} = await load("src/core/workspace/workspaceActivity.ts");

const plain = (value: unknown) => (value === undefined ? null : JSON.parse(JSON.stringify(value)));
const random = rng(0xac71);

// ─── Excerpts ─────────────────────────────────────────────────────────────────

const lineWords = ["a", "b", "c", "d", "", " ", "x y", "é", "😀", "\t", "a\r", "same"];
const text = (lines: number, trailing: boolean) => {
  const out: string[] = [];
  for (let index = 0; index < lines; index += 1) out.push(pick(random, lineWords));
  return out.join("\n") + (trailing && lines > 0 ? "\n" : "");
};
const pairs: [string, string][] = [
  ["", ""],
  ["", "a"],
  ["a", ""],
  ["a\n", "a"],
  ["a", "a\n"],
  ["\n", ""],
  ["\n\n", "\n"],
  ["a\nb\nc\n", "a\nB\nc\n"],
  ["one\ntwo\nthree\n", "zero\none\nthree\nfour\n"],
  ["same\n", "same\n"],
  ["x\n".repeat(120), `${"x\n".repeat(120)}y\n`],
  ["x\n".repeat(119), `${"x\n".repeat(120)}`],
  ["x\n".repeat(121), ""],
  ["", "y\n".repeat(241)],
  ["a\nb\nc\nd\ne\nf\ng\nh\n", "1\n2\n3\n4\n5\n6\n7\n8\n"],
];
for (let index = 0; index < 400; index += 1) {
  const big = random() < 0.1;
  const before = text(int(random, 0, big ? 200 : 12), random() < 0.5);
  const after =
    random() < 0.3
      ? before
          .split("\n")
          .map((line) => (random() < 0.2 ? pick(random, lineWords) : line))
          .join("\n")
      : text(int(random, 0, big ? 200 : 12), random() < 0.5);
  pairs.push([before, after]);
}
const excerpts = pairs.map(([before, after]) => ({
  before,
  after,
  out: plain(createTextDiffExcerpt(before, after)),
}));

// ─── Snapshot diffs ───────────────────────────────────────────────────────────

const paths = ["a.ts", "B.ts", "b.ts", "src/a.ts", "src/é.ts", "src/😀.ts", "src/ｚ.ts", "z", "_", "-"];
type File = { path: string; mtimeMs: number; size: number; content?: string };
const snapshot = (): File[] => {
  const files: File[] = [];
  for (const path of paths) {
    if (random() < 0.35) continue;
    const content = random() < 0.2 ? undefined : text(int(random, 0, 6), random() < 0.5);
    files.push({
      path,
      mtimeMs: pick(random, [1000, 1000.5, 2000]),
      size: content === undefined ? pick(random, [0, 10, 200_000]) : Buffer.byteLength(content),
      ...(content === undefined ? {} : { content }),
    });
  }
  return files;
};
const toMap = (files: File[]) => new Map(files.map((file) => [file.path, file]));
const diffs: unknown[] = [];
for (let index = 0; index < 300; index += 1) {
  const previous = snapshot();
  // Often keep most of the previous snapshot so modifications and no-ops are common.
  const next =
    random() < 0.6
      ? previous
          .filter(() => random() < 0.85)
          .map((file) =>
            random() < 0.3
              ? { ...file, mtimeMs: file.mtimeMs + pick(random, [0, 1, 0.25]) }
              : random() < 0.2
                ? { ...file, content: file.content === undefined ? "new\n" : `${file.content}x` }
                : file,
          )
      : snapshot();
  const detectedAt = 1_700_000_000_000 + index;
  const activity = diffWorkspaceSnapshots(toMap(previous), toMap(next), detectedAt);
  diffs.push({
    previous,
    next,
    detectedAt,
    activity: plain(activity),
    summary: plain(summarizeRunActivity(activity)),
  });
}
// A summary keeps only the six most recent changes.
const many = Array.from({ length: 9 }, (_, index) => ({
  path: `f${index}`,
  operation: ["created", "modified", "deleted"][index % 3],
  detectedAt: index,
}));
const summaries = [[], many.slice(0, 1), many.slice(0, 6), many].map((activity) => ({
  activity,
  summary: plain(summarizeRunActivity(activity)),
}));

// ─── Captures of trees on disk ────────────────────────────────────────────────

type Entry =
  | { kind: "file"; path: string; bytes: number[] }
  | { kind: "filled"; path: string; byte: number; count: number }
  | { kind: "dir"; path: string }
  | { kind: "link"; path: string; target: string }
  | { kind: "locked"; path: string };
const bytes = (text: string) => [...Buffer.from(text, "utf8")];
const trees: { name: string; entries: Entry[] }[] = [
  { name: "empty", entries: [] },
  {
    name: "mixed",
    entries: [
      { kind: "file", path: "README.md", bytes: bytes("# Title\r\nline\rold mac\n") },
      { kind: "file", path: "src/index.ts", bytes: bytes("export const a = 1;\n") },
      { kind: "file", path: "src/deep/nested/file.txt", bytes: bytes("deep") },
      { kind: "file", path: "src/Image.PNG", bytes: bytes("not really a png") },
      { kind: "file", path: "lib.so", bytes: bytes("shared") },
      { kind: "file", path: "archive.tar.zip", bytes: bytes("zip") },
      { kind: "file", path: "noext", bytes: bytes("plain") },
      { kind: "file", path: "dot.dir/noext", bytes: bytes("dot dir") },
      { kind: "file", path: ".hidden", bytes: bytes("hidden") },
      { kind: "file", path: "binary.dat", bytes: [0x61, 0x00, 0x62] },
      { kind: "file", path: "invalid.txt", bytes: [0x61, 0xff, 0x62, 0xc3, 0x28] },
      { kind: "file", path: "bom.txt", bytes: [0xef, 0xbb, 0xbf, 0x68, 0x69] },
      { kind: "file", path: "empty.txt", bytes: [] },
      { kind: "file", path: "unicode/é😀.md", bytes: bytes("ünïcödé\n") },
    ],
  },
  {
    name: "ignored",
    entries: [
      ...[
        ".cache",
        ".git",
        ".next",
        ".parcel-cache",
        ".turbo",
        ".vercel",
        ".yarn",
        "build",
        "coverage",
        "dist",
        "node_modules",
        "out",
        "temp",
        "tmp",
      ].map((dir) => ({ kind: "file" as const, path: `${dir}/x.js`, bytes: bytes("ignored") })),
      { kind: "file", path: "src/node_modules/x.js", bytes: bytes("nested ignored") },
      { kind: "file", path: ".ubume/scratch/notes.md", bytes: bytes("scratch") },
      { kind: "file", path: ".ubume/other.md", bytes: bytes("not scratch") },
      { kind: "file", path: "src/.ubume/scratch/kept.md", bytes: bytes("nested scratch is kept") },
      { kind: "file", path: "dist.txt", bytes: bytes("a file named like a folder") },
    ],
  },
  {
    name: "sizes",
    entries: [
      { kind: "filled", path: "limit.txt", byte: 0x61, count: 128 * 1024 },
      { kind: "filled", path: "over.txt", byte: 0x62, count: 128 * 1024 + 1 },
      { kind: "file", path: "over.png", bytes: Array(10).fill(0x63) },
    ],
  },
  {
    name: "links",
    entries: [
      { kind: "file", path: "real.txt", bytes: bytes("real") },
      { kind: "dir", path: "realdir" },
      { kind: "file", path: "realdir/inside.txt", bytes: bytes("inside") },
      { kind: "link", path: "file-link.txt", target: "real.txt" },
      { kind: "link", path: "dir-link", target: "realdir" },
      { kind: "link", path: "dangling", target: "missing" },
    ],
  },
  {
    name: "locked",
    entries: [
      { kind: "file", path: "open.txt", bytes: bytes("open") },
      { kind: "file", path: "locked/secret.txt", bytes: bytes("secret") },
      { kind: "locked", path: "locked" },
    ],
  },
];

const make = (root: string, entries: Entry[]) => {
  mkdirSync(root, { recursive: true });
  for (const entry of entries) {
    const path = join(root, entry.path);
    if (entry.kind === "dir") mkdirSync(path, { recursive: true });
    if (entry.kind === "file" || entry.kind === "filled") {
      mkdirSync(join(path, ".."), { recursive: true });
      const data =
        entry.kind === "file" ? Buffer.from(entry.bytes) : Buffer.alloc(entry.count, entry.byte);
      writeFileSync(path, data);
    }
    if (entry.kind === "link") symlinkSync(entry.target, path);
    if (entry.kind === "locked") chmodSync(path, 0o000);
  }
};
const listed = (snapshot: Map<string, File>) =>
  [...snapshot.values()]
    .map((file) => ({ path: file.path, size: file.size, content: file.content ?? null }))
    .sort((left, right) => (left.path < right.path ? -1 : left.path > right.path ? 1 : 0));

const captures: unknown[] = [];
for (const tree of trees) {
  const root = join(base, "trees", tree.name);
  make(root, tree.entries);
  const sync = listed(captureWorkspaceSnapshot(root));
  const cache = createWorkspaceContentCache();
  const cached = listed(captureWorkspaceSnapshot(root, cache));
  const async = listed(await captureWorkspaceSnapshotAsync(root, cache));
  if (JSON.stringify(sync) !== JSON.stringify(cached) || JSON.stringify(sync) !== JSON.stringify(async))
    throw new Error(`captures of ${tree.name} differ`);
  captures.push({ name: tree.name, entries: tree.entries, files: sync, cached: cache.size });
  for (const entry of tree.entries) if (entry.kind === "locked") chmodSync(join(root, entry.path), 0o755);
}

writeGolden("core", "workspace_store_activity.json", { excerpts, diffs, summaries, captures });

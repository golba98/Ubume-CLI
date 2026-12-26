/**
 * Goldens for `core/workspace/workspaceFiles.ts`: the folder walk with nested `.gitignore`
 * files (seeded trees built on disk outside any Git repository, with Git kept off `PATH`),
 * fuzzy completion, reading attachments and expanding attachment tokens. Absolute paths in
 * messages are written with the tree root as `<root>`.
 */
import { createHash } from "node:crypto";
import { mkdirSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";

const base = isolate();
process.env.PATH = join(base, "no-tools");
const files = await import(oracle("src/core/workspace/workspaceFiles.ts"));
const random = rng(81226);

type Entry =
  | { path: string; kind: "dir" }
  | { path: string; kind: "file"; base64: string }
  | { path: string; kind: "big"; byte: number; size: number }
  | { path: string; kind: "link"; target: string };

function build(root: string, entries: Entry[]): void {
  rmSync(root, { recursive: true, force: true });
  mkdirSync(root, { recursive: true });
  for (const entry of entries) {
    const at = join(root, entry.path);
    if (entry.kind === "dir") mkdirSync(at, { recursive: true });
    else if (entry.kind === "file") writeFileSync(at, Buffer.from(entry.base64, "base64"));
    else if (entry.kind === "big") writeFileSync(at, Buffer.alloc(entry.size, entry.byte));
    else symlinkSync(entry.target, at);
  }
}

function message(error: unknown, root: string): string {
  return String((error as Error).message).split(root).join("<root>");
}

const text = (value: string) => Buffer.from(value).toString("base64");

// ─── Walking trees ────────────────────────────────────────────────────────────

const names = [
  "a", "b", "src", "lib", "build", "dist", "node_modules", ".git", ".ubume", ".cache", "docs",
  "keep.log", "omit.log", "x.log", "X.TMP", "notes.md", "README.md", "main.ts", "index.js",
  "app.min.js", ".env", ".env.local", "a.env", ".hidden", "日本", "é.txt", "😀", "a b", "#x",
  "!x", "[a]", "deep", "top", "secret.key", "data.json",
];
const rules = [
  "*.log", "!keep.log", "build/", "/top", "**/deep", "a/**/b", "*.tmp", "[ab]*", "\\#x",
  "!*.md", "secret*", "src/", "!src/", "*", "!*/", "!README.md", "docs/**", "*.js",
  "!*.min.js", "/a", "日本", "\\!x", "é*", "# comment", "", "deep/", "lib/*", "!lib/main.ts",
];

function randomTree(): Entry[] {
  const entries: Entry[] = [];
  const seen = new Set<string>();
  const add = (entry: Entry) => {
    const key = entry.path.toLowerCase().normalize("NFC");
    if (seen.has(key)) return false;
    seen.add(key);
    entries.push(entry);
    return true;
  };
  const dirs = [""];
  const count = int(random, 4, 18);
  for (let index = 0; index < count; index += 1) {
    const parent = pick(random, dirs);
    const path = parent ? `${parent}/${pick(random, names)}` : pick(random, names);
    if (seen.has(path.toLowerCase().normalize("NFC"))) continue;
    if (random() < 0.3 && path.split("/").length < 4) {
      if (add({ path, kind: "dir" })) dirs.push(path);
    } else {
      add({ path, kind: "file", base64: text(path) });
    }
  }
  for (const dir of dirs) {
    if (random() < 0.6) {
      const lines = Array.from({ length: int(random, 1, 4) }, () => pick(random, rules));
      const path = dir ? `${dir}/.gitignore` : ".gitignore";
      add({ path, kind: "file", base64: text(lines.join(pick(random, ["\n", "\r\n"]))) });
    }
  }
  if (random() < 0.2) add({ path: "link", kind: "link", target: entries[0]?.path ?? "a" });
  return entries;
}

const trees: unknown[] = [];
const treeRoot = join(base, "project", "tree");
for (let index = 0; index < 160; index += 1) {
  const entries = randomTree();
  build(treeRoot, entries);
  try {
    trees.push({ entries, files: await files.listWorkspaceFiles(treeRoot) });
  } catch (error) {
    trees.push({ entries, error: message(error, treeRoot) });
  }
}
const nested: Entry[] = [
  { path: "src", kind: "dir" },
  { path: "hidden", kind: "dir" },
  { path: ".gitignore", kind: "file", base64: text("*.log\nhidden/\n") },
  { path: "src/.gitignore", kind: "file", base64: text("!keep.log\n") },
  { path: "src/keep.log", kind: "file", base64: text("keep") },
  { path: "src/omit.log", kind: "file", base64: text("omit") },
  { path: "hidden/.gitignore", kind: "file", base64: text("!inside.log\n") },
  { path: "hidden/inside.log", kind: "file", base64: text("hidden") },
];
build(treeRoot, nested);
trees.push({ entries: nested, files: await files.listWorkspaceFiles(treeRoot) });
// A rule that is not a valid expression fails the walk once a path reaches it.
const invalid: Entry[] = [
  { path: "a", kind: "dir" },
  { path: "a/b.txt", kind: "file", base64: text("b") },
  { path: ".gitignore", kind: "file", base64: text("*.log\n\\\\(x\n") },
];
build(treeRoot, invalid);
try {
  trees.push({ entries: invalid, files: await files.listWorkspaceFiles(treeRoot) });
} catch (error) {
  trees.push({ entries: invalid, error: message(error, treeRoot) });
}

// ─── Fuzzy completion ─────────────────────────────────────────────────────────

const pathAtoms = [
  "src", "Src", "lib", "app", "App", "main", "index", "ts", "js", "md", "README", "readme", "test",
  "utils", "é", "É", "日本", "😀", "İ", "ı", "ẞ", "ß", "Σ", "σ", "ς", "K", "k", "a", "b", "z", "_",
  "-", ".", "x y",
];
const fuzzy: unknown[] = [];
for (let index = 0; index < 400; index += 1) {
  const paths = Array.from({ length: int(random, 0, 45) }, () =>
    Array.from({ length: int(random, 1, 4) }, () =>
      Array.from({ length: int(random, 1, 3) }, () => pick(random, pathAtoms)).join(""),
    ).join(pick(random, ["/", ".", "/"])),
  );
  const query = Array.from({ length: int(random, 0, 4) }, () =>
    Array.from(pick(random, [...pathAtoms, "s", "m", "/", "t", "i", "😀", "x"]))
      .slice(0, int(random, 1, 3))
      .join(""),
  ).join("");
  fuzzy.push({ paths, query, result: files.fuzzyFiles(paths, query) });
}

// ─── Reading and expanding attachments ────────────────────────────────────────

const limit = files.FILE_TEXT_LIMIT as number;
const project: Entry[] = [
  { path: "text.txt", kind: "file", base64: text("hello\n") },
  { path: "bom.txt", kind: "file", base64: text("﻿bom") },
  { path: "double-bom.txt", kind: "file", base64: text("﻿﻿two") },
  { path: "bad.txt", kind: "file", base64: Buffer.from([0xff, 0x61]).toString("base64") },
  { path: "cesu.txt", kind: "file", base64: Buffer.from([0xed, 0xa0, 0x80]).toString("base64") },
  { path: "nul.bin", kind: "file", base64: text("a\0b") },
  { path: "empty.txt", kind: "file", base64: "" },
  { path: "日本.txt", kind: "file", base64: text("日本\r\n😀") },
  { path: "exact.txt", kind: "big", byte: 0x78, size: limit },
  { path: "big.txt", kind: "big", byte: 0x78, size: limit + 1 },
  { path: "dir", kind: "dir" },
  { path: "dir/inner.md", kind: "file", base64: text("# inner") },
  { path: "node_modules", kind: "dir" },
  { path: "node_modules/x.js", kind: "file", base64: text("x") },
  { path: ".env", kind: "file", base64: text("SECRET=1") },
  { path: "a.env", kind: "file", base64: text("A=1") },
  { path: "link.txt", kind: "link", target: "text.txt" },
  { path: "linkdir", kind: "link", target: "dir" },
];
const projectRoot = join(base, "project", "files");
build(projectRoot, project);

const readPaths = [
  "text.txt", "bom.txt", "double-bom.txt", "bad.txt", "cesu.txt", "nul.bin", "empty.txt",
  "日本.txt", "exact.txt", "big.txt", "dir", "dir/", "dir/inner.md", "node_modules/x.js", ".env",
  ".env.local", "a.env", "link.txt", "linkdir/inner.md", "linkdir", "missing.txt",
  "dir/missing.md", "text.txt/x", "../outside", "/abs", "a\\b", "./text.txt", "dir/../text.txt",
  "", "x\0y", "dir//inner.md",
];

function describe(attachment: { path: string; content?: string; hash?: string }) {
  const content = attachment.content ?? "";
  return {
    path: attachment.path,
    content: content.length > 4096 ? undefined : content,
    contentHash: createHash("sha256").update(content).digest("hex"),
    hash: attachment.hash,
  };
}

const reads: unknown[] = [];
for (const path of readPaths) {
  try {
    reads.push({ path, attachment: describe(await files.readFileAttachment(projectRoot, path)) });
  } catch (error) {
    reads.push({ path, error: message(error, projectRoot) });
  }
}

const contained: unknown[] = [];
const resolver = files.createContainedFileResolver(projectRoot);
for (const path of readPaths) {
  const entry: Record<string, unknown> = { path };
  try {
    entry.file = message({ message: await files.containedFile(projectRoot, path) }, projectRoot);
  } catch (error) {
    entry.fileError = message(error, projectRoot);
  }
  try {
    entry.resolved = message({ message: await resolver(path) }, projectRoot);
  } catch (error) {
    entry.resolvedError = message(error, projectRoot);
  }
  contained.push(entry);
}
try {
  await files.containedFile(join(base, "project", "missing-root"), "text.txt");
} catch (error) {
  contained.push({ missingRoot: message(error, base) });
}

// Hardening: drive-relative, absolute, empty and case-folded excluded or secret paths. Appended
// after the corpus above, and kept out of `readPaths`, so the seeded cases do not shift.
const hardenPaths = [
  "C:foo.txt", "c:foo.txt", "C:", "z:\\x", "C:/x", ".ENV.local", ".Env", "a/.ENV", "A.ENV", ".GIT/config",
  "Node_Modules/x.js", "dir/NODE_MODULES/x", "TARGET/x", ".Ubume/x", "", "/", "//x", "\\x", "~", "a:b", "dir/.env.", "dir/.ENV.",
];
for (const path of hardenPaths) {
  try {
    reads.push({ path, attachment: describe(await files.readFileAttachment(projectRoot, path)) });
  } catch (error) {
    reads.push({ path, error: message(error, projectRoot) });
  }
  const entry: Record<string, unknown> = { path };
  const hardenResolver = files.createContainedFileResolver(projectRoot);
  try {
    entry.file = message({ message: await files.containedFile(projectRoot, path) }, projectRoot);
  } catch (error) {
    entry.fileError = message(error, projectRoot);
  }
  try {
    entry.resolved = message({ message: await hardenResolver(path) }, projectRoot);
  } catch (error) {
    entry.resolvedError = message(error, projectRoot);
  }
  contained.push(entry);
}

type Spec = { token: string; path: string; content?: { text: string; repeat: number } };
const tokens = ["@a", "@a.txt", "@ab", "[file]", "", "x", "日本", "😀", "@b", "first", "second"];
const contents = ["", "hello", "second", "@a", "日本😀", " ", "x".repeat(10)];
const values = [
  "", "@a", "@a.txt @a", "x@abx", "first second", "[file][file]", "日本😀日本", "no tokens",
  "@b @text", "😀x😀", "@@a.txt.txt",
];

function makeRegistry(specs: Spec[]): Map<string, { path: string; content?: string }> {
  return new Map(
    specs.map((spec) => [
      spec.token,
      spec.content === undefined
        ? { path: spec.path }
        : { path: spec.path, content: spec.content.text.repeat(spec.content.repeat) },
    ]),
  );
}

const expand: unknown[] = [];
async function expandCase(value: { text: string; repeat: number }, specs: Spec[]) {
  const input = value.text.repeat(value.repeat);
  try {
    const result: string = await files.expandFileAttachments(input, makeRegistry(specs), projectRoot);
    expand.push({
      value,
      registry: specs,
      result: result.length > 4096 ? undefined : result,
      resultHash: createHash("sha256").update(result).digest("hex"),
    });
  } catch (error) {
    expand.push({ value, registry: specs, error: message(error, projectRoot) });
  }
}

for (let index = 0; index < 500; index += 1) {
  const specs: Spec[] = Array.from({ length: int(random, 0, 4) }, () => {
    const roll = random();
    if (roll < 0.15) return { token: pick(random, tokens), path: pick(random, readPaths) };
    return {
      token: pick(random, tokens),
      path: pick(random, ["one", "two \"quoted\"", "日本.txt", "a\\b"]),
      content: { text: pick(random, contents), repeat: 1 },
    };
  });
  const value = Array.from({ length: int(random, 1, 4) }, () => pick(random, values)).join(
    pick(random, ["", " ", "\n"]),
  );
  await expandCase({ text: value, repeat: 1 }, specs);
}
const mib = { text: "x", repeat: limit };
await expandCase({ text: "[file]", repeat: 8 }, [
  { token: "[file]", path: "sample.txt", content: mib },
]);
await expandCase({ text: "[file]", repeat: 7 }, [
  { token: "[file]", path: "sample.txt", content: mib },
]);
await expandCase({ text: "字", repeat: 3 * limit }, []);
await expandCase({ text: "x", repeat: 8 * limit }, []);
await expandCase({ text: "x", repeat: 8 * limit + 1 }, []);
await expandCase({ text: "first", repeat: 1 }, [
  { token: "first", path: "one", content: { text: "second", repeat: 1 } },
  { token: "second", path: "two", content: { text: "unexpected", repeat: 1 } },
]);
await expandCase({ text: "@a @exact", repeat: 1 }, [
  { token: "@exact", path: "exact.txt" },
  { token: "@a", path: "text.txt" },
]);
await expandCase({ text: "@x", repeat: 1 }, [{ token: "@x", path: "big.txt" }]);

writeGolden("core", "workspace_base_files.json", {
  trees,
  fuzzy,
  project,
  reads,
  contained,
  expand,
});
rmSync(base, { recursive: true, force: true });

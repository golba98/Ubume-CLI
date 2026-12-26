/**
 * Goldens for `core/workspace/legacyDataMigration.ts`: scripted scenarios of source and
 * destination trees, each import's result, and what the destination then holds: every path,
 * file contents, whether imported files are private, and the receipt (its `completed` list
 * sorted, since it follows the folder listing order of the machine). The receipt and lock are
 * named by a hash of the source path, written as `<key>`.
 */
import {
  existsSync,
  lstatSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { dirname, join } from "node:path";
import { isolate, oracle, writeGolden } from "../lib.ts";

const base = isolate();
const { importLegacyData } = await import(oracle("src/core/workspace/legacyDataMigration.ts"));

type Op =
  | { op: "put"; path: string; content: string }
  | { op: "mkdir"; path: string }
  | { op: "rm"; path: string }
  | { op: "symlink"; target: string; path: string }
  | { op: "lock"; content: string }
  | { op: "receipt"; content: string }
  | { op: "import"; source: string; destination: string }
  | { op: "snapshot" };

const KEY = /[0-9a-f]{64}/g;

function snapshot(root: string) {
  const entries: unknown[] = [];
  const visit = (dir: string, prefix: string) => {
    for (const name of readdirSync(dir).sort()) {
      const path = join(dir, name);
      const rel = prefix ? `${prefix}/${name}` : name;
      const stat = lstatSync(path);
      const shown = rel.replace(KEY, "<key>");
      if (stat.isSymbolicLink()) entries.push({ path: shown, kind: "link" });
      else if (stat.isDirectory()) {
        entries.push({ path: shown, kind: "dir" });
        visit(path, rel);
      } else {
        const content = readFileSync(path, "utf8");
        const entry: Record<string, unknown> = {
          path: shown,
          kind: "file",
          private: (stat.mode & 0o077) === 0,
        };
        let receipt: { completed?: unknown; done?: unknown } | null = null;
        if (name.endsWith(".json") && prefix.endsWith(".identity-migration")) {
          try {
            receipt = JSON.parse(content);
          } catch {
            receipt = null;
          }
        }
        if (receipt && Array.isArray(receipt.completed)) {
          entry.receipt = { completed: [...receipt.completed].sort(), done: receipt.done };
        } else {
          entry.content = content;
        }
        entries.push(entry);
      }
    }
  };
  if (existsSync(root)) visit(root, "");
  return entries;
}

function run(name: string, ops: Op[]) {
  const root = join(base, "scenarios", name);
  mkdirSync(root, { recursive: true });
  const source = join(root, "legacy");
  const target = join(root, "ubume");
  const key = () =>
    new Bun.CryptoHasher("sha256").update(source).digest("hex") as string;
  const at = (path: string) => join(root, path);
  const steps: unknown[] = [];
  for (const op of ops) {
    switch (op.op) {
      case "put":
        mkdirSync(dirname(at(op.path)), { recursive: true });
        writeFileSync(at(op.path), op.content);
        steps.push(op);
        break;
      case "mkdir":
        mkdirSync(at(op.path), { recursive: true });
        steps.push(op);
        break;
      case "rm":
        rmSync(at(op.path), { recursive: true, force: true });
        steps.push(op);
        break;
      case "symlink":
        symlinkSync(at(op.target), at(op.path));
        steps.push(op);
        break;
      case "lock":
      case "receipt": {
        const path = join(target, ".identity-migration", `${key()}.${op.op === "lock" ? "lock" : "json"}`);
        mkdirSync(dirname(path), { recursive: true });
        writeFileSync(path, op.content);
        steps.push(op);
        break;
      }
      case "import":
        steps.push({ ...op, result: importLegacyData(at(op.source), at(op.destination)) });
        break;
      case "snapshot":
        steps.push({ op: "snapshot", source: snapshot(source), target: snapshot(target) });
        break;
    }
  }
  return { name, steps };
}

const put = (path: string, content: string): Op => ({ op: "put", path, content });
const importAll: Op = { op: "import", source: "legacy", destination: "ubume" };
const snap: Op = { op: "snapshot" };
const record = "legacy/workspaces/w/conversations/chat_one";

const scenarios = [
  run("current files win and deletions stay deleted", [
    put("legacy/providers.json", '{"apiKey":"synthetic-secret","model":"m"}'),
    put("legacy/settings.json", '{"theme":"old"}'),
    put("ubume/settings.json", '{"theme":"current"}'),
    importAll,
    snap,
    { op: "rm", path: "ubume/providers.json" },
    importAll,
    snap,
  ]),
  run("broken files are retried without recopying", [
    put("legacy/first.json", '{"value":1}'),
    put("legacy/broken.json", "{broken"),
    importAll,
    snap,
    { op: "rm", path: "ubume/first.json" },
    put("legacy/broken.json", '{"fixed":true}'),
    importAll,
    snap,
  ]),
  run("conversations are whole records", [
    put(`${record}/messages.json`, '[{"role":"user","content":"original"}]'),
    put(`${record}/metadata.json`, '{"title":"legacy"}'),
    put("ubume/workspaces/w/conversations/chat_one/snapshot.json", '{"title":"current"}'),
    put("legacy/chats/w/conversations/chat_two/snapshot.json", '{"modelId":"m"}'),
    put("legacy/chats/w/conversations/chat_two/nested/deep.jsonl", '{"a":1}\n\n{"b":2}\r\n'),
    put("legacy/chats/w/conversations/chat_two/run.lock", "transient"),
    importAll,
    snap,
  ]),
  run("malformed records are not published", [
    put("legacy/conversations/chat_one/messages.json", "[]"),
    put("legacy/conversations/chat_one/metadata.json", "broken"),
    importAll,
    snap,
    put("legacy/conversations/chat_one/metadata.json", "{}"),
    importAll,
    snap,
  ]),
  run("links are refused", [
    put("legacy/outside.json", "{}"),
    { op: "symlink", target: "legacy/outside.json", path: "legacy/linked.json" },
    importAll,
    snap,
    { op: "import", source: "legacy", destination: "legacy/nested" },
    { op: "symlink", target: "legacy", path: "linked" },
    { op: "import", source: "linked", destination: "ubume" },
    { op: "import", source: "legacy", destination: "linked" },
    { op: "import", source: "ubume", destination: "legacy" },
  ]),
  run("blocked destinations stay intact", [
    put("legacy/nested/data.json", "{}"),
    put("ubume/nested", "current file"),
    importAll,
    snap,
    { op: "rm", path: "ubume/nested" },
    importAll,
    snap,
  ]),
  run("importer locks", [
    put("legacy/data.json", "{}"),
    put("legacy/runtime.lock", "old process"),
    put("legacy/socket.sock", "x"),
    put("legacy/notes.tmp", "x"),
    put("legacy/app.pid", "x"),
    { op: "lock", content: "1" },
    importAll,
    snap,
    { op: "lock", content: "2147483648" },
    importAll,
    { op: "lock", content: "not a number" },
    importAll,
    { op: "lock", content: "-4" },
    importAll,
    { op: "lock", content: " 0x7FFFFFFE\n" },
    importAll,
    snap,
  ]),
  run("lock folders and receipts", [
    put("legacy/data.json", "{}"),
    { op: "mkdir", path: "ubume" },
    { op: "receipt", content: "null" },
    importAll,
    { op: "receipt", content: "{not json" },
    importAll,
    { op: "receipt", content: '{"completed":["data.json",5,"data.json"],"done":false}' },
    importAll,
    snap,
    { op: "receipt", content: '"text"' },
    importAll,
    snap,
    { op: "receipt", content: '{"done":true}' },
    put("legacy/later.json", "{}"),
    importAll,
    snap,
  ]),
  run("files are validated by kind", [
    put("legacy/bom.json", '﻿{"a":1}'),
    put("legacy/deep.json", `${"[".repeat(3000)}${"]".repeat(3000)}`),
    put("legacy/big-number.json", "1e400"),
    put("legacy/lines.jsonl", '{"a":1}\n{bad}\n'),
    put("legacy/good.jsonl", '{"a":1}\n  \n[2]'),
    put("legacy/plain.txt", "anything"),
    put("legacy/control.json", '"a\tb"'),
    put("legacy/dir.json/inner.json", "{}"),
    importAll,
    snap,
  ]),
  run("missing and identical sources", [
    { op: "import", source: "missing", destination: "ubume" },
    { op: "mkdir", path: "legacy" },
    { op: "import", source: "legacy", destination: "legacy" },
    put("legacy/file-source", "x"),
    { op: "import", source: "legacy/file-source", destination: "ubume" },
    snap,
  ]),
];

writeGolden("core", "workspace_base_migration.json", { scenarios });
rmSync(base, { recursive: true, force: true });

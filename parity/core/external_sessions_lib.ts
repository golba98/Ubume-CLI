/**
 * Shared helpers for the `external_sessions_*` parity scripts: synthetic native-session stores
 * described as plain data, built on disk under `<base>/store`, read by the reference, and
 * replayed by the Rust tests from the same description. Nothing here imports reference code.
 *
 * A tree entry is a folder, a link, or a file whose bytes are a list of parts (text or base64,
 * each optionally repeated) with an optional modification time in milliseconds. Absolute
 * paths in goldens are written with the temporary folder as `<base>`.
 */
import {
  lstatSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  rmSync,
  symlinkSync,
  utimesSync,
  writeFileSync,
} from "node:fs";
import { dirname, join } from "node:path";
import { createHash } from "node:crypto";

export type Part = { text: string; repeat?: number } | { base64: string; repeat?: number };

export type Entry =
  | { path: string; kind: "dir" }
  | { path: string; kind: "file"; parts: Part[]; mtime?: number }
  | { path: string; kind: "link"; target: string }
  | { path: string; kind: "sqlite"; statements: Statement[]; wal?: boolean };

/** One SQL statement and its parameters; a blob parameter is written `{ base64 }`. */
export type Statement = [string, ...Array<string | number | null | { base64: string }>];

export function partBytes(parts: Part[]): Buffer {
  return Buffer.concat(
    parts.map((part) => {
      const one = "text" in part ? Buffer.from(part.text, "utf8") : Buffer.from(part.base64, "base64");
      return Buffer.concat(Array.from({ length: part.repeat ?? 1 }, () => one));
    }),
  );
}

/**
 * Rebuilds `<base>/store` from `entries` (paths are relative to it) and empties
 * `<base>/project`, the working folder, keeping the folder itself.
 */
export function build(base: string, entries: Entry[]): void {
  const store = join(base, "store");
  rmSync(store, { recursive: true, force: true });
  mkdirSync(store, { recursive: true });
  const project = join(base, "project");
  mkdirSync(project, { recursive: true });
  for (const name of readdirSync(project)) rmSync(join(project, name), { recursive: true, force: true });
  for (const entry of entries) {
    const at = join(store, entry.path);
    mkdirSync(dirname(at), { recursive: true });
    if (entry.kind === "dir") mkdirSync(at, { recursive: true });
    else if (entry.kind === "link") symlinkSync(entry.target.split("<base>").join(base), at);
    else if (entry.kind === "sqlite") writeSqlite(at, entry.statements, entry.wal ?? false);
    else {
      writeFileSync(at, partBytes(entry.parts));
    }
  }
  // Times last, so writing a file never disturbs another's.
  for (const entry of entries) {
    if (entry.kind === "file" && entry.mtime !== undefined) {
      const time = new Date(entry.mtime);
      utimesSync(join(store, entry.path), time, time);
    }
  }
}

/** Every path under the store with a digest of its bytes, to show the readers changed nothing. */
export function snapshot(base: string): string[] {
  const out: string[] = [];
  const walk = (dir: string, rel: string) => {
    for (const name of readdirSync(dir).sort()) {
      const path = join(dir, name);
      const relPath = rel ? `${rel}/${name}` : name;
      const info = lstatSync(path);
      if (info.isDirectory()) {
        out.push(`${relPath}/`);
        walk(path, relPath);
      } else if (info.isSymbolicLink()) out.push(`${relPath} -> link`);
      else
        out.push(
          `${relPath} ${createHash("sha256").update(readFileSync(path)).digest("hex").slice(0, 16)} ${info.mtimeMs}`,
        );
    }
  };
  walk(join(base, "store"), "");
  return out;
}

/** Drops unpaired surrogates, which a Rust string cannot hold (DIVERGENCES.md, entry 4). */
export function dropLoneSurrogates(text: string): string {
  let out = "";
  for (let index = 0; index < text.length; index += 1) {
    const code = text.charCodeAt(index);
    if (code >= 0xd800 && code <= 0xdbff) {
      const next = text.charCodeAt(index + 1);
      if (next >= 0xdc00 && next <= 0xdfff) {
        out += text[index]! + text[index + 1]!;
        index += 1;
      }
      continue;
    }
    if (code >= 0xdc00 && code <= 0xdfff) continue;
    out += text[index]!;
  }
  return out;
}

/** Replaces the temporary folder with `<base>` and drops unpaired surrogates, deeply. */
export function scrub(value: unknown, base: string): unknown {
  if (typeof value === "string") return dropLoneSurrogates(value.split(base).join("<base>"));
  if (Array.isArray(value)) return value.map((item) => scrub(item, base));
  if (value && typeof value === "object") {
    const out: Record<string, unknown> = {};
    for (const [key, item] of Object.entries(value)) if (item !== undefined) out[key] = scrub(item, base);
    return out;
  }
  return value;
}

/** Replaces `<base>` with the temporary folder, deeply. */
export function unscrub<T>(value: T, base: string): T {
  if (typeof value === "string") return value.split("<base>").join(base) as T;
  if (Array.isArray(value)) return value.map((item) => unscrub(item, base)) as T;
  if (value && typeof value === "object") {
    const out: Record<string, unknown> = {};
    for (const [key, item] of Object.entries(value)) out[key] = unscrub(item, base);
    return out as T;
  }
  return value;
}

export function errorMessage(error: unknown, base: string): string {
  return dropLoneSurrogates(String((error as Error)?.message ?? error).split(base).join("<base>"));
}

const { Database } = require("bun:sqlite") as {
  Database: new (
    path: string,
  ) => { run: (sql: string, ...params: unknown[]) => unknown; close: () => void };
};

/**
 * Writes an SQLite file from statements. A write-ahead-log database is checkpointed and its
 * side files removed, so the main file alone holds every row.
 */
function writeSqlite(path: string, statements: Statement[], wal: boolean): void {
  const database = new Database(path);
  if (wal) database.run("PRAGMA journal_mode=WAL");
  for (const [sql, ...params] of statements)
    database.run(
      sql,
      ...params.map((param) =>
        param !== null && typeof param === "object" ? Buffer.from(param.base64, "base64") : param,
      ),
    );
  if (wal) database.run("PRAGMA wal_checkpoint(TRUNCATE)");
  database.close();
  rmSync(`${path}-wal`, { force: true });
  rmSync(`${path}-shm`, { force: true });
}

/** Text worth throwing at every field: blank, long, wide, emoji, combining, CRLF, controls. */
export const HOSTILE = [
  "",
  " ",
  "\t\n ",
  "plain prompt",
  "Fix   the\nbuild\tplease",
  "  leading and trailing  ",
  "日本語のプロンプトです。テストを修正してください。",
  "emoji 😀👍🏽 family 👨‍👩‍👧 flag 🇯🇵",
  "combining é ä and Z̵̡",
  "crlf line\r\nsecond line\r\n",
  "control \u0001\u0007\u001b[31mred\u001b[0m",
  "<system-reminder>injected</system-reminder>",
  "   <environment_context>x</environment_context>",
  "# AGENTS.md instructions for /work\n\nrules",
  "مرحبا بالعالم",
  "zero​width‍joiner",
  "chip⁣︀⁣ marker",
  "line separator para",
  " nbsp ",
  "```fenced``` and ````four````",
  "-starts-with-dash",
  'quote " and backslash \\ and \\n',
  "x".repeat(71),
  "y".repeat(72),
  "z".repeat(73),
  `${"w ".repeat(40)}end`,
  `${"a".repeat(68)}😀😀😀`,
  "long ".repeat(400),
  "{\"json\": \"looking\"}",
  "call_123",
  "bot-abc",
  "3bbf88f9-ca08-4a09-ae3f-178193e8c5e3",
  "-42",
  "sessionID",
];

/**
 * Goldens for `core/workspace/ownership.ts`: the exact `owner.json` text the reference writes,
 * where the lock lives, how hand-written and hostile `owner.json` files are read, which owners
 * are reclaimed, and the busy messages.
 *
 * The reference reads its host name and token from `node:os` and `node:crypto`, which a script
 * cannot replace, so it runs from a copy whose two imports point at fixed values instead; the
 * process id and clock are pinned too. Owners that must be alive use process 1 and owners that
 * must be dead use process 2147483646, which no system hands out. Paths are written with the
 * temporary root as `<root>` and the workspace's data-folder key as `<key>`.
 */
import { setSystemTime } from "bun:test";
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { basename, join } from "node:path";
import { isolate, oracle, writeGolden } from "../lib.ts";

const base = isolate();
const parity = globalThis as unknown as { __parityHost: string; __parityToken: string };
parity.__parityHost = "parity-host";
parity.__parityToken = "00000000-0000-4000-8000-000000000000";

const stub = join(base, "parity-stubs.ts");
writeFileSync(
  stub,
  "export const hostname = () => (globalThis as any).__parityHost;\n" +
    "export const randomUUID = () => (globalThis as any).__parityToken;\n",
);
let source = readFileSync(oracle("src/core/workspace/ownership.ts"), "utf8");
for (const [from, to] of [
  ['from "node:crypto"', `from ${JSON.stringify(stub)}`],
  ['from "node:os"', `from ${JSON.stringify(stub)}`],
  ['from "./appData.js"', `from ${JSON.stringify(oracle("src/core/workspace/appData.ts"))}`],
]) {
  if (!source.includes(from as string)) throw new Error(`ownership.ts no longer has ${from}`);
  source = source.replace(from as string, to as string);
}
const patched = join(base, "ownership.patched.ts");
writeFileSync(patched, source);
const ownership = await import(patched);
const { resolveUbumeWorkspaceDataDir } = await import(oracle("src/core/workspace/appData.ts"));

Object.defineProperty(process, "pid", { value: 4242 });
const workspace = join(base, "project");
const hide = (text: string) => text.split(base).join("<root>");
const lockDir = (resource: string) =>
  join(resolveUbumeWorkspaceDataDir(workspace, { readOnly: true }), "locks", `${resource}.lock`);

function picked(owner: Record<string, unknown> | null) {
  if (!owner) return null;
  const { pid, host, token, createdAt, startTime } = owner;
  return { pid, host, token, createdAt, startTime };
}

function errorOf(error: unknown) {
  const value = error as Error & { exitCode?: number; owner?: Record<string, unknown> | null };
  return {
    message: hide(String(value.message)),
    exitCode: value.exitCode ?? null,
    owner: picked(value.owner ?? null),
  };
}

// ─── What the reference writes ────────────────────────────────────────────────

const writes: unknown[] = [];
for (const [host, token, nowMs] of [
  ["parity-host", "00000000-0000-4000-8000-000000000000", 1_772_000_000_123],
  ['quote " and \\ backslash', "token-é-😀", 0],
  ["", "", -62_198_755_200_000],
  ["Host.Local", "x", 253_402_300_799_999],
  [" \u0000", "t", 1],
] as const) {
  parity.__parityHost = host;
  parity.__parityToken = token;
  setSystemTime(new Date(nowMs));
  const lease = ownership.acquireOwnership(workspace, "execution");
  const text = readFileSync(join(lockDir("execution"), "owner.json"), "utf8");
  lease.release();
  writes.push({ host, token, nowMs, text, lockedAfterRelease: existsSync(lockDir("execution")) });
}
parity.__parityHost = "parity-host";
parity.__parityToken = "00000000-0000-4000-8000-000000000000";
setSystemTime(new Date(1_772_000_000_123));

// The data folder is named by a key of the workspace path, which differs on every run.
const dataDir = resolveUbumeWorkspaceDataDir(workspace, { readOnly: true });
const hideKey = (text: string) => hide(text).split(basename(dataDir)).join("<key>");
const locks = {
  dataDir: hideKey(dataDir),
  execution: hideKey(lockDir("execution")),
};

// ─── What the reference reads ─────────────────────────────────────────────────

const alive = 1;
const gone = 2147483646;
const owner = (fields: Record<string, unknown>) =>
  JSON.stringify({
    pid: gone,
    host: "parity-host",
    token: "old",
    createdAt: "2020-01-01T00:00:00.000Z",
    ...fields,
  });
const contents: (string | { kind: "dir" | "absent" })[] = [
  owner({}),
  owner({ pid: alive }),
  owner({ pid: alive, host: "other-host" }),
  owner({ host: "other-host" }),
  owner({ host: "PARITY-HOST" }),
  owner({ pid: 2147483647 }),
  owner({ pid: 2147483648 }),
  owner({ pid: 4294967297 }),
  owner({ pid: 1e21 }),
  owner({ pid: 0 }),
  owner({ pid: -5 }),
  owner({ pid: 1.5 }),
  owner({ pid: "12" }),
  owner({ pid: null }),
  owner({ host: 5 }),
  owner({ token: null }),
  owner({ createdAt: 0 }),
  owner({ startTime: null }),
  owner({ startTime: 7 }),
  owner({ startTime: "" }),
  owner({ startTime: "1" }),
  owner({ pid: alive, startTime: "" }),
  owner({ pid: alive, host: "other-host", startTime: "1" }),
  owner({ extra: { nested: [1, 2, 3] }, pid: alive }),
  `{"pid":${alive},"pid":${gone},"host":"parity-host","token":"t","createdAt":"c"}`,
  `{"pid":1e400,"host":"parity-host","token":"t","createdAt":"c"}`,
  `{"pid":${alive}.0,"host":"parity-host","token":"t","createdAt":"c"}`,
  `﻿${owner({ pid: alive })}`,
  ` \n${owner({ pid: alive })}\r\n`,
  `${owner({ pid: alive })}x`,
  "",
  "null",
  "[]",
  `"${alive}"`,
  "{",
  { kind: "dir" },
  { kind: "absent" },
];

const reads: unknown[] = [];
for (const content of contents) {
  const lock = lockDir("execution");
  rmSync(lock, { recursive: true, force: true });
  mkdirSync(lock, { recursive: true });
  if (typeof content === "string") writeFileSync(join(lock, "owner.json"), content);
  else if (content.kind === "dir") mkdirSync(join(lock, "owner.json"));
  const inspected = ownership.inspectOwnership(workspace, "execution");
  const entry: Record<string, unknown> = {
    content,
    inspected: { locked: inspected.locked, owner: picked(inspected.owner) },
  };
  try {
    const lease = ownership.acquireOwnership(workspace, "execution");
    entry.acquired = readFileSync(join(lock, "owner.json"), "utf8");
    lease.release();
    entry.lockedAfterRelease = existsSync(lock);
  } catch (error) {
    entry.error = errorOf(error);
    entry.lockedAfterError = existsSync(lock);
  }
  reads.push(entry);
}
rmSync(lockDir("execution"), { recursive: true, force: true });

// A file where the lock folder belongs.
mkdirSync(join(lockDir("execution"), ".."), { recursive: true });
writeFileSync(lockDir("execution"), "not a folder");
let fileLock: unknown;
try {
  ownership.acquireOwnership(workspace, "execution");
  fileLock = { acquired: true };
} catch (error) {
  fileLock = errorOf(error);
}
rmSync(lockDir("execution"), { force: true });

// ─── Resources, busy conversations and releasing ──────────────────────────────

const resources: unknown[] = [];
for (const resource of [
  "execution", "chat_abc-1", "chat_", "chat_a b", "Execution", "../x", "chat_é", "chat_A9",
  "execution\n", "chat_x/y", "",
]) {
  const entry: Record<string, unknown> = { resource };
  try {
    entry.inspected = ownership.inspectOwnership(workspace, resource).locked;
  } catch (error) {
    entry.inspectError = errorOf(error).message;
  }
  try {
    ownership.acquireOwnership(workspace, resource).release();
    entry.acquired = true;
  } catch (error) {
    entry.acquireError = errorOf(error);
  }
  resources.push(entry);
}

const chatLock = lockDir("chat_busy");
mkdirSync(chatLock, { recursive: true });
writeFileSync(join(chatLock, "owner.json"), owner({ pid: alive }));
let chatBusy: unknown;
try {
  ownership.acquireOwnership(workspace, "chat_busy");
} catch (error) {
  chatBusy = errorOf(error);
}
rmSync(chatLock, { recursive: true, force: true });

const replaced = ownership.acquireOwnership(workspace, "execution");
writeFileSync(join(lockDir("execution"), "owner.json"), owner({ pid: alive, token: "newer" }));
replaced.release();
const keptForNewerOwner = existsSync(lockDir("execution"));
rmSync(lockDir("execution"), { recursive: true, force: true });

writeGolden("core", "workspace_base_ownership.json", {
  writes,
  locks,
  reads,
  fileLock,
  resources,
  chatBusy,
  keptForNewerOwner,
});
rmSync(base, { recursive: true, force: true });

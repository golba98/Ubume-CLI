/**
 * Goldens for the listing half of `session/sessionCatalog.ts`.
 *
 * - `scenarios`: data folders built by the real `ConversationStore` in an isolated home (several
 *   workspaces, legacy folders, broken manifests, unreadable files, the same chat in two places),
 *   then listed with `listSessionCatalog` for the workspace and all scopes, with the external
 *   sources faked through `loadExternal`. Each scenario records the files of the data folder, so
 *   the Rust test rebuilds the same folder and lists it. Workspace roots are fixed names that
 *   need not exist (storage keys depend on them), except in the scenarios that need real
 *   folders; `<scenario>` stands for the scenario folder and `<key:NAME>` for the storage key of
 *   workspace NAME.
 * - `merges`: `conversationSummary` and `mergeSessionSummaries` over generated entries and native
 *   sessions, with hostile times, titles, folders and links; `filters`: `filterSessionCatalog`
 *   over the merged lists (the indexes that pass).
 * - `routes`: `assessSavedRoute`; `relaunches`: `createSessionWorkspaceRelaunch`.
 */
import {
  chmodSync,
  lstatSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  readlinkSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { join, relative } from "node:path";
import { int, isolate, load, pick, rng, writeGolden } from "../lib.ts";
import { text } from "./session_model_corpus.ts";

const base = isolate();
const random = rng(2026_12_17_03);

const { ConversationStore } = await load("src/core/workspace/conversationStore.ts");
const { workspaceStorageKey } = await load("src/core/workspace/appData.ts");
const catalog = await load("src/session/sessionCatalog.ts");

const WORK = "/ubume-parity-work";
const jsonClone = <T>(value: T): T => JSON.parse(JSON.stringify(value));

// ─── Scenario harness ─────────────────────────────────────────────────────────

type Rec = Record<string, unknown>;
interface Scenario {
  index: number;
  dir: string;
  workspaces: Map<string, string>;
  chmods: { path: string; mode: number }[];
  symlinks: { path: string; target: string }[];
  clock: { now: string };
}

let scenarioIndex = 0;
function newScenario(workspaces: Record<string, string>): Scenario {
  scenarioIndex += 1;
  const dir = join(base, `s${scenarioIndex}`);
  mkdirSync(dir, { recursive: true });
  const resolved = new Map<string, string>();
  for (const [name, path] of Object.entries(workspaces)) resolved.set(name, path.split("<scenario>").join(dir));
  return { index: scenarioIndex, dir, workspaces: resolved, chmods: [], symlinks: [], clock: { now: "2026-10-01T10:00:00.000Z" } };
}

const key = (scenario: Scenario, name: string) => workspaceStorageKey(scenario.workspaces.get(name)!);

function norm(scenario: Scenario, textValue: string): string {
  let out = textValue.split(scenario.dir).join("<scenario>");
  for (const name of scenario.workspaces.keys()) out = out.split(key(scenario, name)).join(`<key:${name}>`);
  return out;
}
const normValue = (scenario: Scenario, value: unknown) => JSON.parse(norm(scenario, JSON.stringify(value ?? null)));

type Where = "chats" | "data" | "legacy";
interface ChatSpec {
  where?: Where;
  ws: string;
  id: string;
  now: string;
  messages?: Rec[];
  route?: Rec;
  mutate?: (record: Rec) => void;
  /** Store workspace argument override ("" for chats that never recorded a folder). */
  storeWorkspace?: string;
}

function addChat(scenario: Scenario, spec: ChatSpec): void {
  const keyOf = key(scenario, spec.ws);
  const where = spec.where ?? "chats";
  const root =
    where === "chats"
      ? join(scenario.dir, "data", "chats", keyOf, "conversations")
      : join(scenario.dir, where === "data" ? "data" : "legacy", "workspaces", keyOf, "conversations");
  const store = new ConversationStore(spec.storeWorkspace ?? scenario.workspaces.get(spec.ws)!, {
    rootDir: root,
    idFactory: () => spec.id,
    now: () => new Date(spec.now),
  });
  const record = store.createConversation(spec.route ?? { providerId: "openai", modelId: "gpt-5.4", backendKind: "codex-cli-auth" });
  record.messages = spec.messages ?? [{ role: "user", content: `chat ${spec.id}` }];
  spec.mutate?.(record);
  store.save(record);
}

function manifest(scenario: Scenario, name: string, content: string | Rec): void {
  const path = join(scenario.dir, "data", "chats", key(scenario, name), "workspace.json");
  mkdirSync(join(path, ".."), { recursive: true });
  writeFileSync(path, typeof content === "string" ? content : JSON.stringify(content, null, 2));
}
const validManifest = (scenario: Scenario, name: string) =>
  manifest(scenario, name, { version: 1, workspaceRoot: scenario.workspaces.get(name)! });

function put(scenario: Scenario, path: string, content: string): void {
  mkdirSync(join(scenario.dir, path, ".."), { recursive: true });
  writeFileSync(join(scenario.dir, path), content);
}

function snapshotFiles(scenario: Scenario): Record<string, string> {
  const files: Record<string, string> = {};
  const walk = (folder: string) => {
    for (const entry of readdirSync(folder, { withFileTypes: true }).sort((a, b) => (a.name < b.name ? -1 : 1))) {
      const full = join(folder, entry.name);
      if (entry.isSymbolicLink()) continue;
      if (entry.isDirectory()) {
        walk(full);
        files[`${norm(scenario, relative(scenario.dir, full))}/`] = "";
        continue;
      }
      if (entry.name === "summary.json") continue;
      files[norm(scenario, relative(scenario.dir, full))] = norm(scenario, readFileSync(full, "utf8"));
    }
  };
  walk(scenario.dir);
  // Storage keys are hashes of the scenario folder, so the walk order differs per run.
  return Object.fromEntries(Object.entries(files).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)));
}

function removeSummaries(folder: string): void {
  for (const entry of readdirSync(folder, { withFileTypes: true })) {
    const full = join(folder, entry.name);
    if (entry.isSymbolicLink()) continue;
    if (entry.isDirectory()) removeSummaries(full);
    else if (entry.name === "summary.json") rmSync(full);
  }
}

type Loader = Record<string, { error?: string; throwText?: string; sessions?: Rec[] }>;

async function listScenario(
  name: string,
  scenario: Scenario,
  run: { workspace: string; scope: string; sources?: string[]; loader?: Loader },
  runs: unknown[] = [],
) {
  removeSummaries(scenario.dir);
  const files = snapshotFiles(scenario);
  for (const link of scenario.symlinks) {
    // already created by the caller; recorded below
    void link;
  }
  for (const chmod of scenario.chmods) chmodSync(join(scenario.dir, chmod.path), chmod.mode);
  const calls: unknown[] = [];
  const loader = run.loader ?? {};
  const result = await catalog.listSessionCatalog(run.workspace.split("<scenario>").join(scenario.dir), run.scope, {
    dataDir: join(scenario.dir, "data"),
    legacyDataDir: join(scenario.dir, "legacy"),
    ...(run.sources ? { sources: run.sources } : {}),
    loadExternal: async (source: string, scope: unknown) => {
      calls.push({ source, scope: normValue(scenario, scope) });
      const entry = loader[source];
      if (!entry) return [];
      if (entry.throwText !== undefined) throw entry.throwText;
      if (entry.error !== undefined) throw new Error(entry.error);
      return (entry.sessions ?? []).map((session) => ({ ...jsonClone(session), cwd: typeof session.cwd === "string" ? (session.cwd as string).split("<scenario>").join(scenario.dir) : session.cwd }));
    },
  });
  for (const chmod of scenario.chmods) chmodSync(join(scenario.dir, chmod.path), 0o700);
  const workspaces: Record<string, string> = {};
  for (const [workspaceName, path] of scenario.workspaces) workspaces[workspaceName] = norm(scenario, path);
  return {
    name,
    workspaces,
    files,
    symlinks: scenario.symlinks.map((link) => ({ path: link.path, target: norm(scenario, link.target) })),
    chmods: scenario.chmods,
    run: { ...run, runs },
    calls,
    result: normValue(scenario, result),
  };
}

const T = (day: number, hour = 12) => `2026-10-${String(day).padStart(2, "0")}T${String(hour).padStart(2, "0")}:00:00.000Z`;
const native = (source: string, id: string, cwd: string | null, updatedAt: string, extra: Rec = {}): Rec => ({
  source,
  id,
  title: `${source} ${id}`,
  cwd,
  updatedAt,
  ...extra,
});

const scenarios: unknown[] = [];

// 1. One workspace, workspace scope, no native sources.
{
  const s = newScenario({ one: `${WORK}/one`, two: `${WORK}/two` });
  addChat(s, { ws: "one", id: "a1", now: T(1), messages: [{ role: "user", content: "first chat" }, { role: "assistant", content: "reply" }] });
  addChat(s, { ws: "one", id: "a2", now: T(3), route: { providerId: "local", modelId: "fixture", backendKind: "local-openai-compatible", localBackend: "unsloth" } });
  addChat(s, { ws: "two", id: "b1", now: T(2) });
  validManifest(s, "two");
  scenarios.push(await listScenario("workspace scope lists the active workspace only", s, { workspace: `${WORK}/one`, scope: "workspace", sources: [] }));
  scenarios.push(await listScenario("all scope lists every workspace", s, { workspace: `${WORK}/one`, scope: "all", sources: [] }));
  scenarios.push(await listScenario("the other workspace sees its own chats", s, { workspace: `${WORK}/two`, scope: "workspace", sources: [] }));
}

// 2. Legacy folders and unrecorded workspaces.
{
  const s = newScenario({ one: `${WORK}/one`, old: `${WORK}/old`, unrecorded: `${WORK}/unrecorded`, three: `${WORK}/three` });
  addChat(s, { ws: "one", id: "cur", now: T(5) });
  addChat(s, { ws: "one", id: "legacy-data", where: "data", now: T(4) });
  addChat(s, { ws: "one", id: "legacy-codexa", where: "legacy", now: T(3) });
  addChat(s, { ws: "old", id: "old-data", where: "data", now: T(2) });
  addChat(s, { ws: "old", id: "old-codexa", where: "legacy", now: T(1) });
  addChat(s, {
    ws: "unrecorded",
    id: "unknown",
    where: "legacy",
    now: T(6),
    storeWorkspace: "",
    messages: [{ role: "user", content: "old chat" }],
    mutate: (record) => {
      // biome-ignore lint/suspicious/noExplicitAny: reference record
      delete (record.metadata as any).workspaceRoot;
    },
  });
  addChat(s, { ws: "three", id: "three-1", now: T(7), mutate: (record) => { (record.metadata as Rec).lastActivityAt = T(9); } });
  validManifest(s, "three");
  scenarios.push(await listScenario("legacy workspaces are found by key and the unrecorded folder stays unknown", s, { workspace: `${WORK}/one`, scope: "all", sources: [] }));
  scenarios.push(await listScenario("legacy chats of the active workspace show in workspace scope", s, { workspace: `${WORK}/one`, scope: "workspace", sources: [] }));
}

// 3. Manifests of every quality.
{
  const names: Record<string, string> = { target: `${WORK}/target` };
  const kinds = ["valid", "broken", "version2", "relative", "otherkey", "bom", "null", "array", "empty", "number", "windows", "string-root", "missing"];
  for (const kind of kinds) names[kind] = `${WORK}/m-${kind}`;
  const s = newScenario(names);
  addChat(s, { ws: "target", id: "t1", now: T(20) });
  for (const [offset, kind] of kinds.entries()) {
    addChat(s, { ws: kind, id: `m-${kind}`, now: T(1 + offset) });
  }
  validManifest(s, "valid");
  manifest(s, "broken", "{ not json");
  manifest(s, "version2", { version: 2, workspaceRoot: `${WORK}/m-version2` });
  manifest(s, "relative", { version: 1, workspaceRoot: "relative/m-relative" });
  manifest(s, "otherkey", { version: 1, workspaceRoot: `${WORK}/somewhere-else` });
  manifest(s, "bom", `\ufeff${JSON.stringify({ version: 1, workspaceRoot: `${WORK}/m-bom` })}`);
  manifest(s, "null", "null");
  manifest(s, "array", "[1]");
  manifest(s, "empty", "");
  manifest(s, "number", { version: 1.0, workspaceRoot: 12 });
  manifest(s, "windows", { version: 1, workspaceRoot: "C:\\work\\m-windows" });
  manifest(s, "string-root", { version: "1", workspaceRoot: `${WORK}/m-string-root` });
  scenarios.push(await listScenario("manifests decide which folder a key belongs to (all)", s, { workspace: `${WORK}/target`, scope: "all", sources: [] }));
  scenarios.push(await listScenario("manifests decide which folder a key belongs to (workspace)", s, { workspace: `${WORK}/m-valid`, scope: "workspace", sources: [] }));
}

// 4. The same chat in two places, and broken chats.
{
  const s = newScenario({ one: `${WORK}/one`, two: `${WORK}/two` });
  addChat(s, { ws: "one", id: "same", now: T(5), messages: [{ role: "user", content: "current copy" }] });
  addChat(s, { ws: "one", id: "same", where: "data", now: T(9), messages: [{ role: "user", content: "legacy copy" }] });
  addChat(s, { ws: "one", id: "same", where: "legacy", now: T(10), messages: [{ role: "user", content: "older legacy copy" }] });
  addChat(s, { ws: "two", id: "same", now: T(7) });
  addChat(s, { ws: "one", id: "empty", now: T(2), messages: [] });
  addChat(s, { ws: "one", id: "bad-json", now: T(3) });
  put(s, `data/chats/${key(s, "one")}/conversations/chat_bad-json/snapshot.json`, "corrupt");
  put(s, `data/chats/${key(s, "one")}/conversations/chat_bad-messages/messages.json`, "invalid");
  put(s, `data/chats/${key(s, "one")}/conversations/not-a-chat/messages.json`, "[]");
  put(s, `data/chats/${key(s, "one")}/conversations/chat_file`, "a file, not a folder");
  put(s, `data/chats/${key(s, "one")}/conversations/chat_nomessages/metadata.json`, "{}");
  validManifest(s, "two");
  scenarios.push(await listScenario("duplicates and broken chats", s, { workspace: `${WORK}/one`, scope: "all", sources: [] }));
}

// 5. Unreadable folders and files, and entries that are not folders.
{
  const s = newScenario({ one: `${WORK}/one`, two: `${WORK}/two` });
  addChat(s, { ws: "one", id: "ok", now: T(2) });
  addChat(s, { ws: "one", id: "locked", now: T(3) });
  addChat(s, { ws: "two", id: "hidden", now: T(4) });
  validManifest(s, "two");
  s.chmods.push({ path: `data/chats/${key(s, "one")}/conversations/chat_locked/snapshot.json`, mode: 0o000 });
  s.chmods.push({ path: `data/chats/${key(s, "two")}/conversations`, mode: 0o000 });
  scenarios.push(await listScenario("unreadable files and folders become errors, not missing chats", s, { workspace: `${WORK}/one`, scope: "all", sources: [] }));
}
{
  const s = newScenario({ one: `${WORK}/one` });
  addChat(s, { ws: "one", id: "ok", now: T(2) });
  s.chmods.push({ path: "data/chats", mode: 0o000 });
  scenarios.push(await listScenario("an unreadable chats folder is reported", s, { workspace: `${WORK}/one`, scope: "all", sources: [] }));
}
{
  const s = newScenario({ one: `${WORK}/one` });
  put(s, "data/chats", "not a folder");
  put(s, "data/workspaces", "not a folder either");
  scenarios.push(await listScenario("chats and workspaces that are files", s, { workspace: `${WORK}/one`, scope: "all", sources: [] }));
}
{
  const s = newScenario({ one: `${WORK}/one` });
  scenarios.push(await listScenario("an empty data folder", s, { workspace: `${WORK}/one`, scope: "all", sources: [] }));
  scenarios.push(await listScenario("no data folder at all", newScenario({ one: `${WORK}/one` }), { workspace: `${WORK}/one/`, scope: "workspace", sources: [] }));
}

// 6. Native sessions: links, failures, order.
{
  const s = newScenario({ one: `${WORK}/one`, two: `${WORK}/two` });
  addChat(s, {
    ws: "one",
    id: "imported",
    now: T(4),
    mutate: (record) => {
      (record.metadata as Rec).importedFrom = { source: "codex", sessionId: "native-1" };
    },
  });
  addChat(s, {
    ws: "one",
    id: "continued",
    now: T(5),
    mutate: (record) => {
      (record.metadata as Rec).nativeSessions = [{ source: "vibe", sessionId: "native-2" }, { source: "claude", sessionId: "native-3" }];
    },
  });
  addChat(s, {
    ws: "one",
    id: "agy",
    now: T(6),
    mutate: (record) => {
      (record.metadata as Rec).importedFrom = { source: "antigravity", sessionId: "native-4" };
    },
  });
  addChat(s, { ws: "two", id: "other", now: T(7) });
  validManifest(s, "two");
  const loader: Loader = {
    claude: { sessions: [native("claude", "native-3", `${WORK}/one`, T(8)), native("claude", "native-9", `${WORK}/one`, T(1))] },
    codex: { sessions: [native("codex", "native-1", `${WORK}/one/`, T(9)), native("codex", "native-1", `${WORK}/two`, T(3), { model: "gpt", messageCount: 4 }), native("codex", "native-5", null, T(2))] },
    google: { sessions: [native("google", "native-4", `${WORK}/one`, T(10)), native("antigravity", "native-4", `${WORK}/one`, T(10)), native("google", "native-6", "relative/dir", T(10))] },
    vibe: { sessions: [native("vibe", "native-2", `${WORK}/one`, T(11)), native("vibe", "native-2", `${WORK}/one`, T(11)), native("vibe", "same-time", `${WORK}/one`, T(10)), native("vibe", "same-time-b", `${WORK}/one`, T(10))] },
  };
  scenarios.push(await listScenario("native sessions linked to owned chats are hidden", s, { workspace: `${WORK}/one`, scope: "all", loader }));
  scenarios.push(await listScenario("native sessions in workspace scope", s, { workspace: `${WORK}/one`, scope: "workspace", loader }));
  const failing: Loader = {
    claude: { error: "unreadable store" },
    codex: { sessions: [native("codex", "n1", `${WORK}/one`, T(9))] },
    google: { throwText: "plain text thrown" },
    vibe: { error: "" },
  };
  scenarios.push(await listScenario("each failing source is reported and the others still load", s, { workspace: `${WORK}/one`, scope: "all", loader: failing }));
  scenarios.push(await listScenario("a subset of sources in the given order", s, { workspace: `${WORK}/one`, scope: "all", sources: ["vibe", "claude"], loader: failing }));
  scenarios.push(await listScenario("a duplicated source is asked twice", s, { workspace: `${WORK}/one`, scope: "all", sources: ["codex", "codex"], loader: failing }));
}

// 7. Real folders and an alias.
{
  const s = newScenario({ project: "<scenario>/project", alias: "<scenario>/alias" });
  mkdirSync(join(s.dir, "project"), { recursive: true });
  symlinkSync(join(s.dir, "project"), join(s.dir, "alias"));
  s.symlinks.push({ path: "alias", target: join(s.dir, "project") });
  addChat(s, { ws: "project", id: "p", now: T(3) });
  addChat(s, { ws: "alias", id: "a", now: T(4) });
  manifest(s, "alias", { version: 1, workspaceRoot: s.workspaces.get("alias")! });
  manifest(s, "project", { version: 1, workspaceRoot: s.workspaces.get("project")! });
  const loader: Loader = {
    codex: { sessions: [native("codex", "n1", "<scenario>/alias", T(9)), native("codex", "n1", "<scenario>/project", T(9)), native("codex", "n2", "<scenario>/project/", T(8))] },
  };
  scenarios.push(await listScenario("an alias of the workspace counts as the workspace", s, { workspace: "<scenario>/project", scope: "workspace", sources: ["codex"], loader }));
  scenarios.push(await listScenario("an alias of the workspace counts as the workspace (all)", s, { workspace: "<scenario>/alias", scope: "all", sources: ["codex"], loader }));
}

// 8. A symbolic link where a key folder should be, and a workspace root with odd spelling.
{
  const s = newScenario({ one: `${WORK}/one`, two: `${WORK}/two`, odd: `${WORK}/one/./` });
  addChat(s, { ws: "two", id: "two", now: T(3) });
  validManifest(s, "two");
  addChat(s, { ws: "one", id: "one", now: T(4) });
  const twoKey = key(s, "two");
  symlinkSync(join(s.dir, "data", "chats", twoKey), join(s.dir, "data", "chats", "0123456789abcdef"));
  s.symlinks.push({ path: "data/chats/0123456789abcdef", target: join(s.dir, "data", "chats", twoKey) });
  scenarios.push(await listScenario("symbolic links are not key folders", s, { workspace: `${WORK}/one`, scope: "all", sources: [] }));
  scenarios.push(await listScenario("a workspace root spelled oddly has its own key", s, { workspace: `${WORK}/one/./`, scope: "all", sources: [] }));
}

// ─── Pure corpora: summaries, merging, filtering ─────────────────────────────

const FOLDERS = [
  null,
  "",
  "relative/dir",
  `${WORK}/a`,
  `${WORK}/a/`,
  `${WORK}/a/../a`,
  `${WORK}//a`,
  `${WORK}/b`,
  `${WORK}/c d`,
  "/",
  "C:\\work\\a",
  "C:\\work\\a\\",
  "\\\\server\\share\\a",
  "<real>",
  "<real>/",
  "<alias>",
  "<alias>/sub/..",
  `${WORK}/\u6f22\u5b57`,
];
const TIMES = [
  "2026-10-01T12:00:00.000Z",
  "2026-10-01T12:00:00.000Z",
  "2026-10-02T09:30:00.000Z",
  "2026-09-30T23:59:59.999Z",
  "2026-10-01T12:00:00.000z",
  "2026-10-01",
  "",
  " ",
  "A",
  "a",
  "B",
  "\u00e9",
  "e",
  "e\u0301",
  "z",
  "10",
  "9",
  "a-b",
  "a b",
  "ab",
  "\u6f22",
  "\ud83d\ude00",
  "2026-10-01T12:00:00.000Z ",
];
const SOURCES = ["claude", "codex", "google", "antigravity", "vibe"];
const PROVIDERS = [null, "antigravity", "google", "openai", "anthropic", "local", "mistral", "", "Weird\u0130"];

let folderPool: (string | null)[] = FOLDERS;

function entry(index: number): Rec {
  const result: Rec = {
    version: 1,
    id: `chat_${pick(random, ["a", "b", "c", "d", "e", "f", "same"])}${random() < 0.5 ? "" : index}`,
    title: text(random),
    createdAt: "2026-01-01T00:00:00.000Z",
    updatedAt: pick(random, TIMES),
    providerId: pick(random, PROVIDERS),
    modelId: pick(random, ["", "gpt-5.4", "sonnet", "Fixture", "m\u0130"]),
    backendKind: pick(random, [null, "codex-cli-auth", "local-openai-compatible"]),
    messageCount: int(random, 0, 50),
  };
  if (random() < 0.3) result.lastActivityAt = pick(random, TIMES);
  if (random() < 0.3) result.localBackend = pick(random, ["lm-studio", "unsloth"]);
  if (random() < 0.3) result.importedFrom = { source: pick(random, SOURCES), sessionId: pick(random, ["n1", "n2", "n3"]) };
  if (random() < 0.3) {
    result.nativeSessions = Array.from({ length: int(random, 0, 3) }, () => ({ source: pick(random, SOURCES), sessionId: pick(random, ["n1", "n2", "n3"]) }));
  }
  if (random() < 0.5) result.workspaceRoot = pick(random, folderPool.filter((folder): folder is string => Boolean(folder)));
  return result;
}

function nativeEntry(): Rec {
  const result: Rec = {
    source: pick(random, SOURCES),
    id: pick(random, ["n1", "n2", "n3", "n4"]),
    title: text(random),
    cwd: pick(random, folderPool),
    updatedAt: pick(random, TIMES),
  };
  if (random() < 0.4) result.model = pick(random, ["", "gpt", "opus"]);
  if (random() < 0.4) result.messageCount = int(random, 0, 9);
  return result;
}

function realize(value: unknown, dir: string): unknown {
  return JSON.parse(JSON.stringify(value ?? null).split("<real>").join(`${dir}/real`).split("<alias>").join(`${dir}/alias`));
}

const mergeScenario = newScenario({});
mkdirSync(join(mergeScenario.dir, "real", "sub"), { recursive: true });
symlinkSync(join(mergeScenario.dir, "real"), join(mergeScenario.dir, "alias"));
const shorten = (value: unknown) => JSON.parse(JSON.stringify(value ?? null).split(mergeScenario.dir).join("<scenario>"));

const merges: unknown[] = [];
const filters: unknown[] = [];
for (let index = 0; index < 200; index += 1) {
  folderPool = index % 2 ? FOLDERS.filter((folder) => !folder?.startsWith("<")) : FOLDERS;
  const entries = Array.from({ length: int(random, 0, 8) }, (_, position) => {
    const listed = entry(index * 10 + position);
    const workspace = random() < 0.85 ? pick(random, folderPool) : (listed.workspaceRoot ?? null);
    return { entry: listed, workspace, key: pick(random, ["0123456789abcdef", "fedcba9876543210", "aaaaaaaaaaaaaaaa"]) };
  });
  const natives = Array.from({ length: int(random, 0, 8) }, nativeEntry);
  const summaries = entries.map((input) =>
    catalog.conversationSummary(realize(input.entry, mergeScenario.dir), realize(input.workspace, mergeScenario.dir), input.key),
  );
  const merged = catalog.mergeSessionSummaries(summaries, realize(natives, mergeScenario.dir));
  merges.push({ entries, natives, summaries: shorten(summaries), merged: shorten(merged) });
  // Filters over the merged list, by index.
  // Folders that stand for a real folder make the listed text machine-specific; filter text
  // only over the fixed names.
  const machineSpecific = JSON.stringify([entries, natives]).includes("<real>") || JSON.stringify([entries, natives]).includes("<alias>");
  for (let round = 0; round < 4 && merged.length && !machineSpecific; round += 1) {
    const sample = merged[int(random, 0, merged.length - 1)];
    const options: Rec = {};
    if (random() < 0.4) options.provider = pick(random, ["all", "", "openai", "google", "local", "mistral", "anthropic", sample.providerId ?? "none"]);
    if (random() < 0.3) options.backend = pick(random, ["all", "", "lm-studio", "unsloth"]);
    if (random() < 0.3) options.model = pick(random, ["", sample.modelId ?? "none", "gpt-5.4"]);
    if (random() < 0.7) {
      const source = pick(random, [sample.title, sample.key, sample.workspaceRoot ?? "", sample.modelId ?? "", sample.providerId ?? ""]) as string;
      const points = Array.from(source);
      const start = int(random, 0, Math.max(0, points.length - 1));
      const piece = points.slice(start, start + int(random, 0, 6)).join("");
      options.query = pick(random, [piece, piece.toUpperCase(), piece.toLowerCase(), "", "\u0130", "\u03a3", "ss", "\u00df", "I\u0307", "local", "NATIVE"]);
    }
    filters.push({ merge: merges.length - 1, options, pass: catalog.filterSessionCatalog(merged, options).map((session: unknown) => merged.indexOf(session)) });
  }
}

// ─── Saved routes ────────────────────────────────────────────────────────────

const ROUTE_PROVIDERS = [null, "antigravity", "google", "gemini", "openai", "openai", "openai", "anthropic", "local", "local", "local", "local", "mistral", "codexa-native", "codexa-cupy", "", "unknown", "OpenAI"];
const BACKENDS = [null, null, null, null, "agy", "antigravity-cli-auth", "gemini-cli-auth", "codex-cli-auth", "claude-code-auth", "local-openai-compatible", "mistral-vibe-cli-auth", "unavailable", "", "nonsense"];
const routes: unknown[] = [];
for (let index = 0; index < 700; index += 1) {
  const metadata: Rec = {
    version: 1,
    id: `chat_route${index}`,
    title: "t",
    createdAt: "",
    updatedAt: "",
    messageCount: 2,
    providerId: pick(random, ROUTE_PROVIDERS),
    modelId: pick(random, ["fixture", "removed", "gpt-5.4", "", "alias-1", "canon"]),
    backendKind: pick(random, BACKENDS),
  };
  if (random() < 0.5) metadata.reasoning = pick(random, ["", "high", "low", "xhigh"]);
  if (random() < 0.5) metadata.localBackend = pick(random, ["lm-studio", "unsloth"]);
  let discovery: Rec | null = null;
  if (random() < 0.8) {
    const models = Array.from({ length: int(random, 0, 3) }, (_, position) => {
      const model: Rec = {
        id: pick(random, ["fixture", "gpt-5.4", "other", "alias-1"]),
        modelId: pick(random, ["fixture", "gpt-5.4", "other", "alias-1"]),
        label: `m${position}`,
        description: "",
        defaultReasoningLevel: null,
        supportedReasoningLevels: null,
      };
      if (random() < 0.3) model.available = pick(random, [true, false, null]);
      if (random() < 0.2) model.canonicalId = pick(random, ["canon", "removed"]);
      if (random() < 0.15) model.raw = { aliases: ["removed", "alias-1"] };
      return model;
    });
    discovery = {
      providerId: pick(random, ["local", "openai", "google"]),
      backendKind: pick(random, ["local-openai-compatible", "codex-cli-auth"]),
      status: pick(random, ["ready", "ready", "not-configured"]),
      models,
    };
    if (random() < 0.7) discovery.freshness = pick(random, ["verified", "unverified"]);
    if (random() < 0.6) discovery.complete = random() < 0.7;
    if (random() < 0.3) discovery.message = pick(random, ["", "Not configured here.", "Sign in\u0007"]);
  }
  const channel = pick(random, [null, "local-dev", "published", " local-dev "]);
  if (channel === null) delete process.env.UBUME_CHANNEL;
  else process.env.UBUME_CHANNEL = channel;
  const enabled = pick(random, [true, true, false, null]);
  const assessment =
    enabled === null ? catalog.assessSavedRoute(jsonClone(metadata), jsonClone(discovery)) : catalog.assessSavedRoute(jsonClone(metadata), jsonClone(discovery), enabled);
  routes.push({ metadata, discovery, channel, enabled, assessment });
}
delete process.env.UBUME_CHANNEL;

// ─── Relaunch plans ──────────────────────────────────────────────────────────

const relaunchScenario = newScenario({});
for (const folder of ["ws/a", "ws/b/c", "ws/with space"]) mkdirSync(join(relaunchScenario.dir, folder), { recursive: true });
writeFileSync(join(relaunchScenario.dir, "ws", "file"), "x");
const wsRoot = join(relaunchScenario.dir, "ws");
for (const name of Object.keys(process.env)) delete process.env[name];
Object.assign(process.env, { PATH: "/usr/bin", HOME: "/home/x", TERM: "xterm", UBUME_CHANNEL: "local-dev" });
const baseEnvCases = [
  { PATH: "/usr/bin", HOME: "/home/x", TERM: "xterm" },
  { PATH: "/usr/bin", HOME: "/home/x", UBUME_CHANNEL: "local-dev", CODEX_WORKSPACE_ROOT: "/elsewhere" },
];

const ARG_POOL: string[][] = [
  ["--profile", "work"],
  ["--profile=work"],
  ["--profile", ""],
  ["-c", "model=gpt-5"],
  ["-c", "model = gpt-5"],
  ["-c", "sandbox_mode=read-only"],
  ["--config", "tools.writable_roots = [\"/x\"]"],
  ["--config=writable_roots=[]"],
  ["-c", "x_writable_roots=1"],
  ["-c", "xmodel=1"],
  ["-c", "model\u00a0=x"],
  ["-c", "model\u0085=x"],
  ["-c", "a.b=c"],
  ["--model", "gpt-5"],
  ["-m", "o3"],
  ["--no-clear"],
  ["--resume", "chat_x"],
  ["--import-session", "codex:abc"],
  ["hello", "world"],
  ["fix", "the", "bug"],
  ["--bogus"],
  ["--help"],
  ["--version"],
  ["-c"],
  ["--profile"],
];
const relaunches: unknown[] = [];
const TARGETS = ["a", "b/c", "with space", "file", "missing", "", "  a  ", "..", ".", `${wsRoot}/a`, "<ws>/b", "a/../b/c", "~", "\u6f22\u5b57"];
for (let index = 0; index < 260; index += 1) {
  const launchKind = pick(random, ["installed-bin", "dev-run"]);
  const prefix = launchKind === "installed-bin" ? ["/package/bin/ubume.js"] : ["/package/src/index.tsx", "run", "--silent"].slice(0, random() < 0.85 ? 3 : int(random, 0, 3));
  const flags = Array.from({ length: int(random, 0, 4) }, () => pick(random, ARG_POOL)).flat();
  const relaunchArgs = [...prefix, ...(random() < 0.3 ? ["--"] : []), ...flags];
  const context: Rec = {
    workspaceRoot: wsRoot,
    packageRoot: "/package",
    launchKind,
    relaunchExecutable: "/bin/bun",
    relaunchArgs,
  };
  if (random() < 0.5) context.launcherScriptPath = "/package/bin/ubume.js";
  const target = pick(random, TARGETS).split("<ws>").join(wsRoot);
  const resume = pick(random, [undefined, { conversationId: `chat_${index}` }, { source: pick(random, SOURCES), sessionId: `s${index}` }]);
  const baseEnv = pick(random, baseEnvCases);
  for (const name of Object.keys(process.env)) delete process.env[name];
  Object.assign(process.env, baseEnv);
  const plan = resume === undefined ? catalog.createSessionWorkspaceRelaunch(target, context) : catalog.createSessionWorkspaceRelaunch(target, context, resume);
  relaunches.push({ target: norm(relaunchScenario, target), context: normValue(relaunchScenario, context), resume: resume ?? null, baseEnv, plan: normValue(relaunchScenario, plan) });
}

writeGolden("core", "session_catalog_listing.json", { scenarios });
writeGolden("core", "session_catalog_merge.json", { merges, filters });
writeGolden("core", "session_catalog_routes.json", { routes });
writeGolden("core", "session_catalog_relaunch.json", { relaunches });

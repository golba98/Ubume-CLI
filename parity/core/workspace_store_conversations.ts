/**
 * Goldens for `core/workspace/conversationStore.ts`: scenarios of store operations run against
 * the real reference store in an isolated folder, recording every result, every diagnostic
 * and, after each save, every file the store wrote, byte for byte.
 *
 * - Hand-written scenarios follow the reference tests and the app's flows: create and save,
 *   reload, list order, legacy folders, summary caches, a failed write, ownership leases,
 *   an unreadable workbench that must be preserved before it is overwritten.
 * - Generated scenarios write a hostile `snapshot.json` (metadata, messages and workbench
 *   drawn from valid, odd and wrong values) and then load, list, save and load again.
 *
 * Paths are written relative to the scenario folder as `<scenario>`, the workspace's storage
 * key as `<key>`, UUIDs in file names as `<uuid>`, and summary revisions as `<revision>` with a
 * flag saying whether the revision named the snapshot it was written for.
 */
import { createHash } from "node:crypto";
import {
  chmodSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { join, relative } from "node:path";
import { int, isolate, load, pick, REPO, rng, writeGolden } from "../lib.ts";

const base = isolate();
const { ConversationStore } = await load("src/core/workspace/conversationStore.ts");

const random = rng(2026_12_08_01);
const clone = <T>(value: T): T => JSON.parse(JSON.stringify(value));

// ─── Harness ──────────────────────────────────────────────────────────────────

type Step = Record<string, unknown>;
interface Scenario {
  name: string;
  steps: Step[];
}

let scenarioIndex = 0;

function storageKey(workspace: string): string {
  return createHash("sha256").update(workspace).digest("hex").slice(0, 16);
}

function runScenario(name: string, steps: Step[]): Scenario {
  scenarioIndex += 1;
  const dir = join(base, `s${scenarioIndex}`);
  mkdirSync(join(dir, "project"), { recursive: true });
  const workspace = join(dir, "project");
  process.env.UBUME_DATA_DIR = join(dir, "data");
  process.env.CODEXA_DATA_DIR = join(dir, "legacy");
  const key = storageKey(workspace);
  const norm = (text: string) =>
    text
      .split(dir)
      .join("<scenario>")
      .split(key)
      .join("<key>")
      .replace(/snapshot\.recovery-[0-9a-f-]{36}\.json/g, "snapshot.recovery-<uuid>.json")
      .replace(/\.[0-9a-f-]{36}\.tmp/g, ".<uuid>.tmp")
      .replace(/"revision": "\d+:\d+:\d+:\d+"/g, '"revision": "<revision>"');
  const normValue = (value: unknown) => JSON.parse(norm(JSON.stringify(value ?? null)));

  const stores = new Map<string, { store: any; diagnostics: string[]; clock: { now: string; id: string } }>();
  const slots = new Map<string, any>();

  const files = () => {
    const out: Record<string, unknown> = {};
    const walk = (folder: string) => {
      for (const entry of readdirSync(folder, { withFileTypes: true }).sort((a, b) =>
        a.name < b.name ? -1 : a.name > b.name ? 1 : 0,
      )) {
        const full = join(folder, entry.name);
        if (entry.isDirectory()) {
          walk(full);
          continue;
        }
        const path = norm(relative(dir, full));
        if (path.includes("/locks/")) {
          out[path] = { lock: true };
          continue;
        }
        const text = readFileSync(full, "utf8");
        const record: Record<string, unknown> = {
          text: norm(text),
          mode: statSync(full).mode & 0o777,
        };
        if (entry.name === "summary.json") {
          try {
            const revision = JSON.parse(text).revision;
            const snapshot = statSync(join(folder, "snapshot.json"), { bigint: true });
            record.revisionMatches =
              revision === `${snapshot.ino}:${snapshot.size}:${snapshot.mtimeNs}:${snapshot.ctimeNs}`;
          } catch {
            record.revisionMatches = false;
          }
        }
        out[path] = record;
      }
    };
    walk(dir);
    return out;
  };

  const at = (path: unknown) => join(dir, String(path).split("<key>").join(key));
  const recorded: Step[] = [];
  for (const step of steps) {
    const out: Step = { ...step };
    const entry = step.store ? stores.get(step.store as string) : undefined;
    const before = entry?.diagnostics.length ?? 0;
    try {
      switch (step.op) {
        case "store": {
          const clock = { now: step.now as string, id: step.id as string };
          const diagnostics: string[] = [];
          const options: Record<string, unknown> = {
            ownership: step.ownership ?? false,
            now: () => new Date(clock.now),
            idFactory: () => clock.id,
            onDiagnostic: (message: string) => diagnostics.push(message),
          };
          if (!step.managed) options.rootDir = join(dir, "conversations");
          if (step.legacyRootDirs)
            options.legacyRootDirs = (step.legacyRootDirs as string[]).map((path) => join(dir, path));
          stores.set(step.name as string, {
            store: new ConversationStore(workspace, options),
            diagnostics,
            clock,
          });
          break;
        }
        case "now":
          entry!.clock.now = step.now as string;
          break;
        case "id":
          entry!.clock.id = step.id as string;
          break;
        case "create":
          slots.set(step.slot as string, entry!.store.createConversation(clone(step.route)));
          out.out = normValue(slots.get(step.slot as string));
          break;
        case "push":
          slots.get(step.slot as string).messages.push(clone(step.message));
          break;
        case "assign": {
          const metadata = slots.get(step.slot as string).metadata;
          out.added = !(step.field as string in metadata);
          metadata[step.field as string] = clone(step.value);
          break;
        }
        case "session":
          slots.get(step.slot as string).session = clone(step.session);
          break;
        case "save":
          entry!.store.save(slots.get(step.slot as string));
          out.out = { ok: true };
          out.files = files();
          break;
        case "load": {
          const loaded = entry!.store.load(step.id as string);
          if (step.slot) slots.set(step.slot as string, loaded);
          out.out = normValue(loaded);
          break;
        }
        case "list":
          out.out = normValue(entry!.store.list());
          break;
        case "location":
          out.out = norm(entry!.store.location(step.id as string));
          break;
        case "acquire":
          entry!.store.acquire(step.id as string);
          out.out = { ok: true };
          out.files = files();
          break;
        case "release":
          entry!.store.release();
          out.out = { ok: true };
          out.files = files();
          break;
        case "write":
          mkdirSync(join(at(step.path), ".."), { recursive: true });
          writeFileSync(at(step.path), step.text as string);
          break;
        case "mkdir":
          mkdirSync(at(step.path), { recursive: true });
          break;
        case "rm":
          rmSync(at(step.path), { recursive: true, force: true });
          break;
        case "chmod":
          chmodSync(at(step.path), step.mode as number);
          break;
        case "files":
          out.out = files();
          break;
        default:
          throw new Error(`unknown op ${String(step.op)}`);
      }
    } catch (error) {
      out.out = { error: norm(String((error as Error).message)) };
      if (step.op === "save") out.files = files();
    }
    if (entry) out.diagnostics = entry.diagnostics.slice(before).map(norm);
    recorded.push(out);
  }
  return { name, steps: recorded };
}

// ─── Hand-written scenarios ───────────────────────────────────────────────────

const T0 = "2026-08-16T10:00:00.000Z";
const route = (providerId: string | null, modelId: string, backendKind: string | null, extra = {}) => ({
  providerId,
  modelId,
  backendKind,
  ...extra,
});
const session = (draft = "unsent") => ({
  version: 1,
  events: [],
  uiState: { kind: "IDLE" },
  plan: { kind: "idle" },
  draft,
  cursor: draft.length,
  history: [],
  pastes: [],
  images: [],
  files: [],
  queue: [],
  checkpoints: [],
});
const shell = (id: number, command: string) => ({
  id,
  createdAt: 1_700_000_000_000 + id,
  type: "shell",
  command,
  lines: ["out"],
  stderrLines: [],
  status: "completed",
  exitCode: 0,
  durationMs: 12,
});

const scenarios: Scenario[] = [];
const add = (name: string, steps: Step[]) => scenarios.push(runScenario(name, steps));

add("creates and reloads a stable conversation", [
  { op: "store", name: "a", managed: false, now: T0, id: "abc" },
  { op: "create", store: "a", slot: "r", route: route("local", "qwen", "local-openai-compatible") },
  { op: "push", slot: "r", message: { role: "user", content: "Help me debug this." } },
  { op: "save", store: "a", slot: "r" },
  { op: "load", store: "a", id: "chat_abc" },
  { op: "list", store: "a" },
  { op: "location", store: "a", id: "chat_abc" },
]);

add("managed root records the workspace and reads legacy folders", [
  { op: "store", name: "a", managed: true, now: T0, id: "managed" },
  { op: "create", store: "a", slot: "r", route: route("openai", "gpt-5.4", "codex-cli-auth", { reasoning: "high" }) },
  { op: "push", slot: "r", message: { role: "user", content: "  Managed   root\nconversation  " } },
  { op: "push", slot: "r", message: { role: "assistant", content: "Done.", activitySummary: "Files changed: a.ts (created)", turnId: 3, createdAt: 1_700_000_000_000.5 } },
  { op: "save", store: "a", slot: "r" },
  { op: "write", path: "data/workspaces/<key>/conversations/chat_old/messages.json", text: JSON.stringify([{ role: "user", content: "From the legacy folder" }]) },
  { op: "write", path: "legacy/workspaces/<key>/conversations/chat_older/metadata.json", text: JSON.stringify({ id: "chat_older", title: "Older legacy", createdAt: "2025-01-01T00:00:00.000Z", updatedAt: "2025-01-02T00:00:00.000Z", providerId: "anthropic", modelId: "sonnet", backendKind: "anthropic-cli-auth", messageCount: 99 }) },
  { op: "write", path: "legacy/workspaces/<key>/conversations/chat_older/messages.json", text: JSON.stringify([{ role: "user", content: "Oldest" }, { role: "assistant", content: "Reply" }]) },
  { op: "list", store: "a" },
  { op: "load", store: "a", id: "chat_old", slot: "old" },
  { op: "location", store: "a", id: "chat_older" },
  { op: "load", store: "a", id: "chat_older", slot: "older" },
  { op: "now", store: "a", now: "2026-08-17T00:00:00.000Z" },
  { op: "save", store: "a", slot: "older" },
  { op: "save", store: "a", slot: "old" },
  { op: "list", store: "a" },
]);

add("preserves the selected local backend and route details", [
  { op: "store", name: "a", managed: false, now: T0, id: "unsloth-route" },
  { op: "create", store: "a", slot: "r", route: route("local", "qwen", "local-openai-compatible", { localBackend: "unsloth" }) },
  { op: "save", store: "a", slot: "r" },
  { op: "load", store: "a", id: "chat_unsloth-route" },
  { op: "id", store: "a", id: "lm" },
  { op: "create", store: "a", slot: "s", route: route("local", "qwen", "local-openai-compatible", { reasoning: "" }) },
  { op: "save", store: "a", slot: "s" },
  { op: "id", store: "a", id: "nulls" },
  { op: "create", store: "a", slot: "t", route: route(null, "m", null) },
  { op: "save", store: "a", slot: "t" },
]);

add("persists the local harness session and context checkpoint", [
  { op: "store", name: "a", managed: false, now: T0, id: "local-harness" },
  { op: "create", store: "a", slot: "r", route: route("local", "qwen", "local-openai-compatible") },
  { op: "push", slot: "r", message: { role: "user", content: "Continue this task." } },
  { op: "assign", slot: "r", field: "localHarnessSession", value: { version: 1, sessionId: "session-123", harnessVersion: "0.1.2-rc.1", routeFingerprint: "route-hash", throughMessageCount: 2, transcriptHash: "transcript-hash", updatedAt: T0 } },
  { op: "assign", slot: "r", field: "localContextCheckpoint", value: { version: 1, modelId: "ornith", contextLength: 2024, throughMessageCount: 1, transcriptHash: "abc123", summary: "Objective: continue the task.", updatedAt: T0 } },
  { op: "save", store: "a", slot: "r" },
  { op: "load", store: "a", id: "chat_local-harness", slot: "r2" },
  { op: "save", store: "a", slot: "r2" },
]);

add("lists newest activity first and ignores malformed conversations", [
  { op: "store", name: "a", managed: false, now: "2026-08-16T12:00:00.000Z", id: "first" },
  { op: "create", store: "a", slot: "first", route: route("local", "one", "local-openai-compatible") },
  { op: "push", slot: "first", message: { role: "user", content: "Older" } },
  { op: "save", store: "a", slot: "first" },
  { op: "store", name: "b", managed: false, now: "2026-08-16T13:00:00.000Z", id: "second" },
  { op: "create", store: "b", slot: "second", route: route("anthropic", "sonnet", "anthropic-api-key") },
  { op: "push", slot: "second", message: { role: "user", content: "Newer" } },
  { op: "save", store: "b", slot: "second" },
  { op: "mkdir", path: "conversations/chat_bad" },
  { op: "write", path: "conversations/chat_bad/messages.json", text: "invalid" },
  { op: "mkdir", path: "conversations/not-a-chat" },
  { op: "write", path: "conversations/chat_file", text: "a file, not a folder" },
  { op: "list", store: "b" },
  { op: "now", store: "a", now: "2026-08-16T14:00:00.000Z" },
  { op: "push", slot: "first", message: { role: "assistant", content: "Now newest" } },
  { op: "save", store: "a", slot: "first" },
  { op: "list", store: "b" },
]);

add("background saves keep the activity time; new messages and shells move it", [
  { op: "store", name: "a", managed: false, now: "2026-09-01T10:00:00.000Z", id: "activity" },
  { op: "create", store: "a", slot: "r", route: route("openai", "gpt", "codex-cli-auth") },
  { op: "push", slot: "r", message: { role: "user", content: "Hello" } },
  { op: "session", slot: "r", session: session("") },
  { op: "save", store: "a", slot: "r" },
  { op: "now", store: "a", now: "2026-09-01T11:00:00.000Z" },
  { op: "session", slot: "r", session: session("typing") },
  { op: "save", store: "a", slot: "r" },
  { op: "now", store: "a", now: "2026-09-01T12:00:00.000Z" },
  { op: "session", slot: "r", session: { ...session("typing"), events: [shell(1, "ls")] } },
  { op: "save", store: "a", slot: "r" },
  { op: "store", name: "b", managed: false, now: "2026-09-01T13:00:00.000Z", id: "unused" },
  { op: "load", store: "b", id: "chat_activity", slot: "again" },
  { op: "save", store: "b", slot: "again" },
  { op: "now", store: "b", now: "2026-09-01T14:00:00.000Z" },
  { op: "push", slot: "again", message: { role: "assistant", content: "Hi" } },
  { op: "save", store: "b", slot: "again" },
  { op: "list", store: "b" },
]);

add("atomic snapshots keep submitted context and ignore stale legacy dialogue", [
  { op: "store", name: "a", managed: false, now: "2026-09-30T12:00:00Z", id: "snapshot" },
  { op: "create", store: "a", slot: "r", route: route("openai", "gpt-5.4", "cli-delegated") },
  { op: "push", slot: "r", message: { role: "user", content: "[Pasted Content 2000 chars]", submittedContent: "exact immutable source", turnId: 12 } },
  { op: "session", slot: "r", session: session() },
  { op: "save", store: "a", slot: "r" },
  { op: "write", path: "conversations/chat_snapshot/messages.json", text: JSON.stringify([{ role: "user", content: "stale" }]) },
  { op: "load", store: "a", id: "chat_snapshot" },
]);

add("an unreadable workbench is preserved before the snapshot is replaced", [
  { op: "store", name: "a", managed: false, now: "2026-10-01T09:00:00.000Z", id: "aux" },
  { op: "create", store: "a", slot: "r", route: route("openai", "gpt", "codex-cli-auth") },
  { op: "push", slot: "r", message: { role: "user", content: "Keep my data" } },
  { op: "session", slot: "r", session: session() },
  { op: "save", store: "a", slot: "r" },
  {
    op: "write",
    path: "conversations/chat_aux/snapshot.json",
    text: `${JSON.stringify({ version: 2, metadata: { version: 1, id: "chat_aux", title: "Keep my data", createdAt: "2026-10-01T09:00:00.000Z", updatedAt: "2026-10-01T09:00:00.000Z", providerId: "openai", modelId: "gpt", backendKind: "codex-cli-auth", messageCount: 1 }, messages: [{ role: "user", content: "Keep my data" }], session: { ...session(), queue: [null], future: { kept: true } } }, null, 2)}\n`,
  },
  { op: "store", name: "b", managed: false, now: "2026-10-02T09:00:00.000Z", id: "unused" },
  { op: "load", store: "b", id: "chat_aux", slot: "loaded" },
  { op: "push", slot: "loaded", message: { role: "assistant", content: "Recovered" } },
  { op: "save", store: "b", slot: "loaded" },
  { op: "save", store: "b", slot: "loaded" },
  { op: "load", store: "b", id: "chat_aux" },
]);

add("list hides empty conversations, load still finds them", [
  { op: "store", name: "a", managed: false, now: "2026-09-30T10:00:00.000Z", id: "empty" },
  { op: "create", store: "a", slot: "e", route: route("openai", "gpt", "codex-cli-auth") },
  { op: "save", store: "a", slot: "e" },
  { op: "store", name: "b", managed: false, now: "2026-09-30T11:00:00.000Z", id: "real" },
  { op: "create", store: "b", slot: "r", route: route("openai", "gpt", "codex-cli-auth") },
  { op: "push", slot: "r", message: { role: "user", content: "Hello" } },
  { op: "save", store: "b", slot: "r" },
  { op: "list", store: "b" },
  { op: "load", store: "b", id: "chat_empty" },
]);

add("imported, branched and relocated conversations round-trip", [
  { op: "store", name: "a", managed: false, now: "2026-09-30T10:00:00.000Z", id: "imported" },
  { op: "create", store: "a", slot: "r", route: route("anthropic", "sonnet", "anthropic-cli-auth") },
  { op: "assign", slot: "r", field: "importedFrom", value: { source: "claude", sessionId: "8b442d14-cec1-417d-b1de-917c24801914" } },
  { op: "push", slot: "r", message: { role: "user", content: "Imported" } },
  { op: "save", store: "a", slot: "r" },
  { op: "load", store: "a", id: "chat_imported", slot: "r2" },
  { op: "list", store: "a" },
  {
    op: "write",
    path: "conversations/chat_branch/snapshot.json",
    text: JSON.stringify({ version: 2, metadata: { id: "chat_branch", title: "Branch", createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-02T00:00:00.000Z", providerId: "openai", modelId: "gpt", backendKind: "codex-cli-auth", messageCount: 1, parentConversationId: "chat_imported", parentCheckpointId: "cp-1", relocatedFrom: { workspaceKey: "0123456789abcdef", conversationId: "chat_moved" }, nativeSessions: [{ source: "codex", sessionId: "s1", modelId: "gpt", throughMessageCount: 2, transcriptHash: "h" }, { source: "bogus", sessionId: "s2" }, { source: "vibe", sessionId: " " }] }, messages: [{ role: "user", content: "Branch" }] }),
  },
  { op: "load", store: "a", id: "chat_branch", slot: "b" },
  { op: "save", store: "a", slot: "b" },
]);

add("a failed canonical write leaves the previous snapshot and no temporary files", [
  { op: "store", name: "a", managed: false, now: "2026-10-18T10:00:00.000Z", id: "interrupted" },
  { op: "create", store: "a", slot: "r", route: route("openai", "gpt-test", "codex-cli-auth") },
  { op: "push", slot: "r", message: { role: "user", content: "First message" } },
  { op: "save", store: "a", slot: "r" },
  { op: "push", slot: "r", message: { role: "assistant", content: "Never persisted" } },
  { op: "chmod", path: "conversations/chat_interrupted", mode: 0o500 },
  { op: "save", store: "a", slot: "r" },
  { op: "chmod", path: "conversations/chat_interrupted", mode: 0o700 },
  { op: "files" },
  { op: "load", store: "a", id: "chat_interrupted" },
]);

add("summary cache failures are isolated and stale caches are never trusted", [
  { op: "store", name: "a", managed: false, now: "2026-10-18T10:00:00.000Z", id: "cache" },
  { op: "create", store: "a", slot: "r", route: route("openai", "gpt-test", "codex-cli-auth") },
  { op: "push", slot: "r", message: { role: "user", content: "First message" } },
  { op: "save", store: "a", slot: "r" },
  { op: "rm", path: "conversations/chat_cache/summary.json" },
  { op: "mkdir", path: "conversations/chat_cache/summary.json" },
  { op: "push", slot: "r", message: { role: "assistant", content: "Saved despite cache" } },
  { op: "save", store: "a", slot: "r" },
  { op: "load", store: "a", id: "chat_cache" },
  { op: "list", store: "a" },
  { op: "rm", path: "conversations/chat_cache/summary.json" },
  {
    op: "write",
    path: "conversations/chat_cache/summary.json",
    text: JSON.stringify({ version: 1, revision: "1:2:3:4", metadata: { id: "chat_cache", title: "Stale", messageCount: 7 } }),
  },
  { op: "list", store: "a" },
  { op: "write", path: "conversations/chat_cache/summary.json", text: '{"version":1,"rev' },
  { op: "list", store: "a" },
]);

add("ownership leases are taken on save and given up on release", [
  { op: "store", name: "a", managed: true, ownership: true, now: T0, id: "leased" },
  { op: "create", store: "a", slot: "r", route: route("openai", "gpt", "codex-cli-auth") },
  { op: "push", slot: "r", message: { role: "user", content: "Lease me" } },
  { op: "save", store: "a", slot: "r" },
  { op: "acquire", store: "a", id: "chat_leased" },
  { op: "release", store: "a" },
  { op: "acquire", store: "a", id: "bad id" },
  { op: "release", store: "a" },
]);

add("invalid ids and versions are refused", [
  { op: "store", name: "a", managed: false, now: T0, id: "x" },
  { op: "load", store: "a", id: "../escape" },
  { op: "load", store: "a", id: "chat_missing" },
  { op: "location", store: "a", id: "chat_ok" },
  { op: "location", store: "a", id: "chat_bad id" },
  { op: "write", path: "conversations/chat_v3/snapshot.json", text: JSON.stringify({ version: 3, messages: [] }) },
  { op: "load", store: "a", id: "chat_v3" },
  { op: "write", path: "conversations/chat_null/snapshot.json", text: "null" },
  { op: "write", path: "conversations/chat_null/messages.json", text: JSON.stringify([{ role: "user", content: "after a null snapshot" }]) },
  { op: "load", store: "a", id: "chat_null" },
  { op: "write", path: "conversations/chat_wrongid/snapshot.json", text: JSON.stringify({ version: 2, metadata: { id: "chat_other" }, messages: [] }) },
  { op: "load", store: "a", id: "chat_wrongid" },
  { op: "write", path: "conversations/chat_nometa/snapshot.json", text: JSON.stringify({ version: 2, metadata: "x", messages: [] }) },
  { op: "load", store: "a", id: "chat_nometa" },
  { op: "write", path: "conversations/chat_badmsg/snapshot.json", text: JSON.stringify({ version: 2, metadata: {}, messages: [{ role: "system", content: "x" }] }) },
  { op: "load", store: "a", id: "chat_badmsg" },
  { op: "mkdir", path: "conversations/chat_dir/snapshot.json" },
  { op: "load", store: "a", id: "chat_dir" },
  { op: "list", store: "a" },
]);

// ─── Generated hostile snapshots ──────────────────────────────────────────────

const workbenchGolden = JSON.parse(
  readFileSync(join(REPO, "golden/core/session_model_workbench_snapshots.json"), "utf8"),
);
const mutationGolden = JSON.parse(
  readFileSync(join(REPO, "golden/core/session_model_workbench_mutations.json"), "utf8"),
);
const sessions: unknown[] = [
  ...workbenchGolden.snapshots.slice(0, 40).map((entry: { input: unknown }) => entry.input),
];
for (const mutation of mutationGolden.mutations.slice(0, 400)) {
  // Rebuild the mutated snapshot the golden describes.
  const value = clone(mutationGolden.bases[mutation.base]);
  const path = mutation.change.path as (string | number)[];
  let parent: any = value;
  for (const key of path.slice(0, -1)) parent = parent[key as string];
  const key = path[path.length - 1] as string | number;
  if (mutation.change.op === "delete") {
    if (Array.isArray(parent)) parent.splice(key as number, 1);
    else delete parent[key as string];
  } else if (mutation.change.op === "duplicate") {
    parent.push(clone(parent[key as number]));
  } else {
    parent[key as string] = clone(mutation.change.value);
  }
  if (random() < 0.12) sessions.push(value);
}

const ODD = [null, true, false, 0, -1, 1.5, 2 ** 53, 1e21, "", " ", "x", [], {}, ["claude"], { nested: 1 }];
const TEXTS = ["Plain", "  padded  ", "multi\nline\ttext", "emoji 😀", "漢字", "x".repeat(90), "\u0000nul", "chat_ok", ""];
const DATES = ["2026-01-02T03:04:05.000Z", "2026-01-02", "not a date", "2026-13-40T00:00:00Z", " ", "2026-01-02T03:04:05+02:00"];

function maybe<T>(value: () => T, probability = 0.6): T | undefined {
  return random() < probability ? value() : undefined;
}

function hostileMetadata(id: string): Record<string, unknown> {
  const metadata: Record<string, unknown> = {};
  const set = (key: string, value: unknown) => {
    if (value !== undefined) metadata[key] = value;
  };
  set("version", maybe(() => pick(random, [1, 1, 1, 2, "1", null]), 0.7));
  set("id", maybe(() => pick(random, [id, id, id, "chat_other", " ", 5])));
  set("title", maybe(() => pick(random, [...TEXTS, "Untitled conversation", 7])));
  set("createdAt", maybe(() => pick(random, [...DATES, 0])));
  set("updatedAt", maybe(() => pick(random, [...DATES, null])));
  set("providerId", maybe(() => pick(random, ["openai", "local", "anthropic", "gone-provider", null, 3])));
  set("modelId", maybe(() => pick(random, ["gpt", " ", "", "qwen", 4])));
  set("backendKind", maybe(() => pick(random, ["codex-cli-auth", "unknown-kind", null, false])));
  set("reasoning", maybe(() => pick(random, ["high", " ", "", 1]), 0.3));
  set("localBackend", maybe(() => pick(random, ["lm-studio", "unsloth", "ollama", null]), 0.3));
  set(
    "localContextCheckpoint",
    maybe(
      () => ({
        version: pick(random, [1, 1, 2]),
        modelId: pick(random, ["m", " "]),
        contextLength: pick(random, [2048, null, 0, -1, 1.5, undefined]),
        throughMessageCount: pick(random, [1, 0, -1, "2"]),
        transcriptHash: pick(random, ["h", ""]),
        summary: pick(random, ["s", " "]),
        ...(random() < 0.4 ? { activeWindowChars: pick(random, [10, -1, null, 0]) } : {}),
        ...(random() < 0.4 ? { responseCharsCovered: pick(random, [5, 1.5]) } : {}),
        updatedAt: pick(random, ["2026-01-01T00:00:00.000Z", ""]),
      }),
      0.25,
    ),
  );
  set(
    "localHarnessSession",
    maybe(
      () => ({
        version: pick(random, [1, 1, 0]),
        sessionId: pick(random, ["s", ""]),
        harnessVersion: "1.0",
        routeFingerprint: pick(random, ["r", " "]),
        throughMessageCount: pick(random, [3, -2, 0]),
        transcriptHash: "t",
        updatedAt: "2026-01-01T00:00:00.000Z",
      }),
      0.25,
    ),
  );
  set("messageCount", maybe(() => pick(random, [1, 0, -3, 2.5, "4", 1e21])));
  set("parentConversationId", maybe(() => pick(random, ["chat_parent", "bad parent", 1]), 0.2));
  set("parentCheckpointId", maybe(() => pick(random, ["cp", "", 2]), 0.2));
  set("importedFrom", maybe(() => pick(random, [{ source: "claude", sessionId: "x" }, { source: " ", sessionId: "x" }, "claude"]), 0.2));
  set("workspaceRoot", maybe(() => pick(random, ["/elsewhere", " ", 3]), 0.4));
  set("originalWorkspaceRoot", maybe(() => pick(random, ["/original", ""]), 0.3));
  set("lastActivityAt", maybe(() => pick(random, DATES), 0.5));
  set(
    "relocatedFrom",
    maybe(
      () =>
        pick(random, [
          { workspaceKey: "0123456789abcdef", conversationId: "chat_from" },
          { workspaceKey: "0123456789ABCDEF", conversationId: "chat_from" },
          { workspaceKey: "0123456789abcdef", conversationId: "nope" },
        ]),
      0.2,
    ),
  );
  set(
    "nativeSessions",
    maybe(
      () =>
        Array.from({ length: int(random, 0, 3) }, () => ({
          source: pick(random, ["claude", "codex", "vibe", "google", "antigravity", "other"]),
          sessionId: pick(random, ["sid", " ", 1]),
          ...(random() < 0.5 ? { modelId: pick(random, ["m", "n"]) } : {}),
          ...(random() < 0.5 ? { throughMessageCount: pick(random, [2, -1, 0]) } : {}),
          ...(random() < 0.5 ? { transcriptHash: pick(random, ["h", ""]) } : {}),
        })),
      0.25,
    ),
  );
  set("futureKey", maybe(() => pick(random, ODD), 0.2));
  return metadata;
}

function hostileMessages(): unknown {
  if (random() < 0.06) return pick(random, [null, "x", {}, 3]);
  return Array.from({ length: int(random, 0, 4) }, () => {
    if (random() < 0.04) return pick(random, [null, "text", [], { role: "user" }, { role: "tool", content: "x" }]);
    const message: Record<string, unknown> = {
      role: pick(random, ["user", "assistant"]),
      content: pick(random, TEXTS),
    };
    if (random() < 0.3) message.activitySummary = pick(random, ["Files changed: a", " ", "", 4]);
    if (random() < 0.2)
      message.generationMetadata = pick(random, [
        {
          providerId: "codexa-native",
          modelId: "m",
          checkpointSha256: "abc",
          preset: "p",
          finishReason: "stop",
          terminationCause: "eos",
          generatedTokens: 12,
          elapsedSeconds: 1.5,
          firstTokenSeconds: null,
          tokensPerSecond: 8,
          rawOutput: "raw",
          generation: { temperature: 0.7 },
        },
        { modelId: "m", rawOutput: 5 },
        "meta",
      ]);
    if (random() < 0.3) message.submittedContent = pick(random, ["submitted", "", 3]);
    if (random() < 0.3) message.turnId = pick(random, [1, 0, -2, 1.5, "3"]);
    if (random() < 0.3) message.createdAt = pick(random, [1_700_000_000_000, 1.25, "x"]);
    if (random() < 0.1) message.extra = pick(random, ODD);
    return message;
  });
}

for (let index = 0; index < 220; index += 1) {
  const id = `chat_g${index}`;
  const snapshot: Record<string, unknown> = { version: random() < 0.95 ? 2 : pick(random, [1, "2", null]) };
  if (random() < 0.95) snapshot.metadata = random() < 0.04 ? pick(random, ODD) : hostileMetadata(id);
  snapshot.messages = hostileMessages();
  if (random() < 0.65) snapshot.session = random() < 0.08 ? pick(random, ODD) : clone(pick(random, sessions));
  const managed = random() < 0.3;
  const folder = managed ? "data/chats/<key>/conversations" : "conversations";
  const text = random() < 0.5 ? JSON.stringify(snapshot) : `${JSON.stringify(snapshot, null, 2)}\n`;
  const steps: Step[] = [
    { op: "store", name: "a", managed, now: "2026-11-01T00:00:00.000Z", id: "unused" },
    { op: "write", path: `${folder}/${id}/snapshot.json`, text },
    { op: "load", store: "a", id, slot: "r" },
    { op: "list", store: "a" },
    { op: "now", store: "a", now: "2026-11-02T00:00:00.000Z" },
    { op: "save", store: "a", slot: "r" },
    { op: "load", store: "a", id },
  ];
  scenarios.push(runScenario(`hostile snapshot ${index}`, steps));
}

writeGolden("core", "workspace_store_conversations.json", { scenarios });

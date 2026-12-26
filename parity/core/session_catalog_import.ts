/**
 * Goldens for `importNativeConversation` (sessionCatalog.ts) and `relocateConversation.ts`:
 * scenarios of operations run against the real reference in an isolated folder, recording every
 * result and, after each import and relocation, the whole data folder byte for byte (files,
 * permission bits, whether each summary cache names its snapshot).
 *
 * Both operations write files the TypeScript and Rust apps share, so the folder is the
 * contract. The scenarios cover a repeated import, the old Antigravity source name, a linked
 * session, a destination that is a symbolic link, a file or missing, and relocations of every
 * damaged snapshot shape.
 *
 * `<scenario>` stands for the scenario folder, `<key:NAME>` for the storage key of workspace
 * NAME and `chat_<newN>` for the id of the Nth conversation a relocation created (those ids are
 * random UUIDs). The reference's process-wide id counters are recorded as the ids each step
 * started from; `Date` is fixed to the scenario clock.
 */
import { createHash } from "node:crypto";
import {
  chmodSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { join, relative } from "node:path";
import { int, isolate, load, pick, rng, writeGolden } from "../lib.ts";
import { text } from "./session_model_corpus.ts";

const base = isolate();
const random = rng(2026_12_17_04);

const RealDate = Date;
let CLOCK = "2026-10-01T10:00:00.000Z";
class FixedDate extends RealDate {
  // biome-ignore lint/suspicious/noExplicitAny: Date constructor passthrough
  constructor(...args: any[]) {
    // @ts-expect-error spread into the Date constructor
    if (args.length === 0) super(CLOCK);
    // @ts-expect-error spread into the Date constructor
    else super(...args);
  }
  static now(): number {
    return new RealDate(CLOCK).getTime();
  }
}
globalThis.Date = FixedDate as unknown as DateConstructor;

const { ConversationStore } = await load("src/core/workspace/conversationStore.ts");
const catalog = await load("src/session/sessionCatalog.ts");
const relocate = await load("src/session/relocateConversation.ts");
const ids = await load("src/session/eventIds.ts");
const lifecycle = await load("src/session/chatLifecycle.ts");
const runtimeConfig = await load("src/config/runtimeConfig.ts");

const runtime = runtimeConfig.resolveRuntimeConfig(runtimeConfig.DEFAULT_RUNTIME_CONFIG);
const clone = <T>(value: T): T => JSON.parse(JSON.stringify(value));

type Step = Record<string, unknown>;
type Rec = Record<string, unknown>;
interface Recorded {
  name: string;
  workspaces: Record<string, string>;
  steps: Step[];
}

let scenarioIndex = 0;

function runScenario(name: string, workspaces: Record<string, string>, steps: Step[]): Recorded {
  scenarioIndex += 1;
  const dir = join(base, `s${scenarioIndex}`);
  mkdirSync(dir, { recursive: true });
  process.env.UBUME_DATA_DIR = join(dir, "data");
  process.env.CODEXA_DATA_DIR = join(dir, "legacy");
  CLOCK = "2026-10-01T10:00:00.000Z";
  const paths: Record<string, string> = {};
  for (const [workspace, path] of Object.entries(workspaces)) paths[workspace] = path.split("<scenario>").join(dir);
  const keys = Object.entries(paths).map(([workspace, path]) => [workspace, createHash("sha256").update(path).digest("hex").slice(0, 16)] as const);
  const created: string[] = [];

  const norm = (value: string) => {
    let out = value.split(dir).join("<scenario>");
    for (const [workspace, key] of keys) out = out.split(key).join(`<key:${workspace}>`);
    created.forEach((id, index) => {
      out = out.split(id).join(`chat_<new${index + 1}>`);
    });
    return out
      .replace(/\.[0-9a-f-]{36}\.tmp/g, ".<uuid>.tmp")
      .replace(/"revision": "\d+:\d+:\d+:\d+"/g, '"revision": "<revision>"');
  };
  const normValue = (value: unknown) => JSON.parse(norm(JSON.stringify(value ?? null)));
  const real = (value: unknown) => {
    let out = JSON.stringify(value ?? null).split("<scenario>").join(dir);
    for (const [workspace, key] of keys) out = out.split(`<key:${workspace}>`).join(key);
    created.forEach((id, index) => {
      out = out.split(`chat_<new${index + 1}>`).join(id);
    });
    return JSON.parse(out);
  };

  const files = () => {
    const out: Rec = {};
    const walk = (folder: string) => {
      for (const entry of readdirSync(folder, { withFileTypes: true }).sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0))) {
        const full = join(folder, entry.name);
        if (entry.isSymbolicLink()) {
          out[`${norm(relative(dir, full))}`] = { link: norm(readFileSyncLink(full)) };
          continue;
        }
        if (entry.isDirectory()) {
          walk(full);
          continue;
        }
        const path = norm(relative(dir, full));
        if (path.includes("/locks/")) {
          out[path] = { lock: true };
          continue;
        }
        const body = readFileSync(full, "utf8");
        const record: Rec = { text: norm(body), mode: statSync(full).mode & 0o777 };
        if (entry.name === "summary.json") {
          try {
            const revision = JSON.parse(body).revision;
            const snapshot = statSync(join(folder, "snapshot.json"), { bigint: true });
            record.revisionMatches = revision === `${snapshot.ino}:${snapshot.size}:${snapshot.mtimeNs}:${snapshot.ctimeNs}`;
          } catch {
            record.revisionMatches = false;
          }
        }
        out[path] = record;
      }
    };
    walk(dir);
    // Storage keys are hashes of the scenario folder, so the walk order differs per run.
    return Object.fromEntries(Object.entries(out).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)));
  };
  const readFileSyncLink = (path: string) => require("node:fs").readlinkSync(path) as string;

  const stores = new Map<string, { store: any; id: { value: string } }>();
  const slots = new Map<string, any>();
  const at = (path: unknown) => join(dir, real(String(path)).split(`${dir}/`).join("").split(dir).join(""));
  const recorded: Step[] = [];
  for (const step of steps) {
    const out: Step = { ...step };
    const entry = step.store ? stores.get(step.store as string) : undefined;
    try {
      switch (step.op) {
        case "store": {
          const id = { value: step.id as string };
          const options: Rec = { now: () => new Date(CLOCK), idFactory: () => id.value };
          if (!step.managed) options.rootDir = join(dir, "chats");
          stores.set(step.name as string, { store: new ConversationStore(paths[step.workspace as string] ?? "", options), id });
          break;
        }
        case "now":
          CLOCK = step.now as string;
          break;
        case "id":
          entry!.id.value = step.id as string;
          break;
        case "create":
          slots.set(step.slot as string, entry!.store.createConversation(clone(step.route)));
          break;
        case "push":
          slots.get(step.slot as string).messages.push(real(step.message));
          break;
        case "assign": {
          const metadata = slots.get(step.slot as string).metadata;
          if (step.delete) delete metadata[step.field as string];
          else metadata[step.field as string] = real(step.value);
          break;
        }
        case "session":
          slots.get(step.slot as string).session = real(step.session);
          break;
        case "save":
          entry!.store.save(slots.get(step.slot as string));
          out.files = normValue(files());
          break;
        case "import": {
          out.base = { event: ids.createEventId() + 1, turn: ids.createTurnId() + 1 };
          const record = catalog.importNativeConversation(entry!.store, real(step.transcript), step.modelId as string);
          if (step.slot) slots.set(step.slot as string, record);
          out.out = normValue(record);
          out.files = normValue(files());
          break;
        }
        case "relocate": {
          out.base = { event: ids.createEventId() + 1, turn: ids.createTurnId() + 1 };
          const result = relocate.relocateConversation(real(step.ref), real(step.destination));
          created.push(result.id);
          out.out = normValue(result);
          out.files = normValue(files());
          break;
        }
        case "load": {
          const loaded = entry!.store.load(norm(real(step.id)) === step.id ? real(step.id) : real(step.id));
          out.out = normValue(loaded);
          break;
        }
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
        case "symlink":
          mkdirSync(join(at(step.path), ".."), { recursive: true });
          symlinkSync(real(step.target), at(step.path));
          break;
        case "files":
          out.out = files();
          break;
        default:
          throw new Error(`unknown op ${String(step.op)}`);
      }
    } catch (error) {
      out.out = { error: norm(String((error as Error).message)) };
      if (step.op === "import" || step.op === "relocate" || step.op === "save") out.files = normValue(files());
    }
    recorded.push(out);
  }
  // Leave nothing unreadable behind.
  for (const step of steps) if (step.op === "chmod") try { chmodSync(at(step.path), 0o700); } catch {}
  return { name, workspaces: Object.fromEntries(Object.entries(workspaces)), steps: recorded };
}

// ─── Corpora ──────────────────────────────────────────────────────────────────

const SOURCES = ["claude", "codex", "google", "antigravity", "vibe"];
const T0 = "2026-10-01T10:00:00.000Z";

function transcript(source: string, id: string, entries: Rec[], summary: Rec = {}): Rec {
  return { summary: { source, id, title: `${source} chat`, cwd: "<scenario>/src", updatedAt: "", ...summary }, entries };
}
const entry = (kind: string, textValue: string, extra: Rec = {}): Rec => ({ id: `e${Math.floor(random() * 1e9)}`, kind, title: kind === "user" ? "You" : kind === "assistant" ? "Assistant" : kind === "tool" ? "Bash · ls" : "Note", text: textValue, ...extra });

function randomTranscript(): Rec {
  const entries: Rec[] = [];
  for (let index = 0, count = int(random, 0, 9); index < count; index += 1) {
    const kind = pick(random, ["user", "assistant", "tool", "note", "user", "assistant"]);
    const extra: Rec = {};
    if (random() < 0.3) extra.status = pick(random, ["completed", "failed", "interrupted", "unknown"]);
    if (random() < 0.2) extra.timestamp = "2026-09-30T10:00:00.000Z";
    const title = kind === "tool" ? pick(random, ["Bash · ls", "Read", " ", "", "Edit · a.ts · more"]) : kind === "user" ? "You" : "Assistant";
    entries.push({ id: `r${index}`, kind, title, text: text(random), ...extra });
  }
  const summary: Rec = { title: text(random) };
  if (random() < 0.5) summary.model = pick(random, ["chosen", "", "gpt-5.4"]);
  if (random() < 0.3) summary.messageCount = int(random, 0, 9);
  return transcript(pick(random, SOURCES), pick(random, ["native", "id é", "x y"]), entries, summary);
}

const baseSession = (events: Rec[], extra: Rec = {}): Rec => ({
  version: 1,
  events,
  uiState: { kind: "IDLE" },
  plan: { kind: "idle" },
  draft: "unsent draft",
  cursor: 12,
  history: ["first prompt", "second prompt"],
  pastes: [],
  images: [],
  files: [],
  queue: [],
  checkpoints: [],
  ...extra,
});
const userEvent = (id: number, turnId: number, prompt: string): Rec => ({ id, type: "user", createdAt: 1_700_000_000_000 + id, prompt, turnId });
const assistantEvent = (id: number, turnId: number, content: string, chunks: string[] = []): Rec => ({ id, type: "assistant", createdAt: 1_700_000_000_000 + id, content, contentChunks: chunks, turnId });
const systemEvent = (id: number, title: string): Rec => ({ id, type: "system", createdAt: 1_700_000_000_000 + id, title, content: "notice" });
const runEvent = (id: number, turnId: number): Rec =>
  lifecycle.createRunEvent({ id, turnId, backendId: "codex-subprocess", backendLabel: "Codex", runtime, prompt: "run prompt", startedAtMs: 1_700_000_000_000 + id });

const WORKSPACES = { src: "<scenario>/src", dest: "<scenario>/dest", other: "<scenario>/other" };
const ref = (id: string, workspace: string | null, key = `<key:${workspace ?? "src"}>`): Rec => ({
  conversationId: id,
  workspaceRoot: workspace ? `<scenario>/${workspace}` : null,
  workspaceKey: key,
});
const seed = (extraSteps: Step[] = [], id = "src1", route: Rec = { providerId: "openai", modelId: "gpt-5.4", backendKind: "codex-cli-auth", reasoning: "high" }): Step[] => [
  { op: "mkdir", path: "src" },
  { op: "mkdir", path: "dest" },
  { op: "mkdir", path: "other" },
  { op: "store", name: "seed", workspace: "src", managed: true, id },
  { op: "create", store: "seed", slot: "source", route },
  ...extraSteps,
  { op: "save", store: "seed", slot: "source" },
];
const dialogue: Step[] = [
  { op: "push", slot: "source", message: { role: "user", content: "Build the thing" } },
  { op: "push", slot: "source", message: { role: "assistant", content: "Built it.", activitySummary: "Files changed: a.ts (created)", createdAt: 1_700_000_000_500 } },
  { op: "push", slot: "source", message: { role: "user", content: "Now test it" } },
  { op: "push", slot: "source", message: { role: "assistant", content: "Tested.", createdAt: 1_700_000_001_500.5 } },
];
const fullSession = baseSession([
  userEvent(1, 1, "Build the thing"),
  systemEvent(2, "Conversation resumed"),
  assistantEvent(3, 1, "Built it.\n\n---\nFiles changed: a.ts (created)"),
  userEvent(4, 2, "Now test it"),
  assistantEvent(5, 2, "", ["Tes", "ted."]),
  systemEvent(6, "Opening saved workspace"),
  systemEvent(7, "Kept notice"),
]);

const scenarios: Recorded[] = [];
const add = (name: string, steps: Step[], workspaces: Record<string, string> = WORKSPACES) => scenarios.push(runScenario(name, workspaces, steps));

// ─── Imports ──────────────────────────────────────────────────────────────────

const vibe = transcript("vibe", "native", [entry("user", "first"), entry("assistant", "reply")], { title: "Mistral chat", model: "chosen" });
add("import creates an owned conversation, a repeat reuses it and keeps owned turns", [
  { op: "store", name: "a", workspace: "src", managed: false, id: "imp1" },
  { op: "import", store: "a", transcript: vibe, modelId: "fallback", slot: "rec" },
  { op: "push", slot: "rec", message: { role: "user", content: "owned continuation" } },
  { op: "save", store: "a", slot: "rec" },
  { op: "now", now: "2026-10-02T10:00:00.000Z" },
  { op: "import", store: "a", transcript: vibe, modelId: "fallback" },
  { op: "id", store: "a", id: "imp2" },
  { op: "import", store: "a", transcript: { ...vibe, summary: { ...(vibe.summary as Rec), id: "other-native" } }, modelId: "fallback" },
]);
add("antigravity and google imports share one provenance", [
  { op: "store", name: "a", workspace: "src", managed: false, id: "agy" },
  { op: "import", store: "a", transcript: transcript("antigravity", "native-agy", [entry("user", "original")], { title: "old", model: undefined }), modelId: "native-model", slot: "rec" },
  { op: "push", slot: "rec", message: { role: "assistant", content: "continued" } },
  { op: "save", store: "a", slot: "rec" },
  { op: "import", store: "a", transcript: transcript("google", "native-agy", [entry("user", "original")], { title: "old" }), modelId: "native-model" },
  { op: "id", store: "a", id: "agy2" },
  { op: "import", store: "a", transcript: transcript("google", "native-other", [entry("user", "different")]), modelId: "native-model" },
]);
add("imports keep tool activity and never replay it as dialogue", [
  { op: "store", name: "a", workspace: "src", managed: false, id: "tools" },
  {
    op: "import",
    store: "a",
    transcript: transcript("claude", "tooly", [
      entry("user", "list files"),
      entry("tool", "a.ts\nb.ts", { title: "Bash · ls", status: "completed" }),
      entry("tool", "x", { title: "Bash · ls" }),
      entry("tool", "y", { title: "Read" }),
      entry("assistant", "Two files."),
      entry("note", "a note"),
      entry("user", "again"),
      entry("tool", "z", { title: " " }),
    ]),
    modelId: "m",
  },
]);
add("an empty or note-only transcript has nothing to import", [
  { op: "store", name: "a", workspace: "src", managed: false, id: "none" },
  { op: "import", store: "a", transcript: transcript("codex", "empty", []), modelId: "m" },
  { op: "import", store: "a", transcript: transcript("codex", "notes", [entry("note", "only a note")]), modelId: "m" },
  { op: "import", store: "a", transcript: transcript("codex", "blank", [entry("user", "   "), entry("assistant", "")]), modelId: "m" },
]);
for (const [index, source] of SOURCES.entries()) {
  add(`import from ${source} names its provider, backend and model`, [
    { op: "store", name: "a", workspace: "src", managed: false, id: `src-${index}` },
    { op: "import", store: "a", transcript: transcript(source, "n1", [entry("user", "q"), entry("assistant", "a")]), modelId: "fallback-model" },
    { op: "id", store: "a", id: `src-${index}-b` },
    { op: "import", store: "a", transcript: transcript(source, "n2", [entry("user", "q")], { model: "own-model" }), modelId: "fallback-model" },
  ]);
}
add("the same session id from two tools is two conversations", [
  { op: "store", name: "a", workspace: "src", managed: false, id: "one" },
  { op: "import", store: "a", transcript: transcript("claude", "x", [entry("user", "q")]), modelId: "m" },
  { op: "id", store: "a", id: "two" },
  { op: "import", store: "a", transcript: transcript("codex", "x", [entry("user", "q")]), modelId: "m" },
  { op: "import", store: "a", transcript: transcript("claude", "x", [entry("user", "q")]), modelId: "m" },
]);
add("a previously imported chat that cannot be loaded is an error", [
  { op: "store", name: "a", workspace: "src", managed: false, id: "locked" },
  { op: "import", store: "a", transcript: vibe, modelId: "m" },
  { op: "chmod", path: "chats/chat_locked/snapshot.json", mode: 0 },
  { op: "import", store: "a", transcript: vibe, modelId: "m" },
]);
add("importing beside unrelated conversations and files", [
  { op: "store", name: "a", workspace: "src", managed: false, id: "beside" },
  { op: "create", store: "a", slot: "x", route: { providerId: "openai", modelId: "gpt", backendKind: "codex-cli-auth" } },
  { op: "push", slot: "x", message: { role: "user", content: "unrelated" } },
  { op: "save", store: "a", slot: "x" },
  { op: "write", path: "chats/notes.txt", text: "stray file" },
  { op: "id", store: "a", id: "imported" },
  { op: "import", store: "a", transcript: vibe, modelId: "m" },
]);
for (let index = 0; index < 40; index += 1) {
  const generated = randomTranscript();
  add(`generated import ${index}`, [
    { op: "store", name: "a", workspace: "src", managed: false, id: `gen${index}` },
    { op: "import", store: "a", transcript: generated, modelId: pick(random, ["fallback", "", "mé"]), slot: "rec" },
    { op: "now", now: "2026-10-03T10:00:00.000Z" },
    { op: "import", store: "a", transcript: generated, modelId: "ignored" },
  ]);
}

// ─── Relocations ──────────────────────────────────────────────────────────────

add("relocation copies the conversation, repairs the snapshot and drops the draft", [
  ...seed([...dialogue, { op: "session", slot: "source", session: fullSession }]),
  { op: "now", now: "2026-10-05T10:00:00.000Z" },
  { op: "relocate", ref: ref("chat_src1", "src"), destination: "<scenario>/dest" },
  { op: "now", now: "2026-10-06T10:00:00.000Z" },
  { op: "relocate", ref: ref("chat_src1", "src"), destination: "<scenario>/dest" },
  { op: "relocate", ref: ref("chat_src1", "src"), destination: "<scenario>/src" },
  { op: "relocate", ref: ref("chat_src1", "src"), destination: "<scenario>/dest/" },
]);
add("a destination can be a link to a folder, a file, a missing folder or a file's child", [
  ...seed(dialogue),
  { op: "symlink", path: "alias", target: "<scenario>/dest" },
  { op: "write", path: "afile", text: "x" },
  { op: "relocate", ref: ref("chat_src1", "src"), destination: "<scenario>/alias" },
  { op: "relocate", ref: ref("chat_src1", "src"), destination: "<scenario>/afile" },
  { op: "relocate", ref: ref("chat_src1", "src"), destination: "<scenario>/missing" },
  { op: "relocate", ref: ref("chat_src1", "src"), destination: "<scenario>/afile/child" },
  { op: "relocate", ref: ref("chat_src1", "src"), destination: "<scenario>/missing/deeper/still" },
  { op: "symlink", path: "dangling", target: "<scenario>/nowhere" },
  { op: "relocate", ref: ref("chat_src1", "src"), destination: "<scenario>/dangling" },
  { op: "symlink", path: "loop-a", target: "<scenario>/loop-b" },
  { op: "symlink", path: "loop-b", target: "<scenario>/loop-a" },
  { op: "relocate", ref: ref("chat_src1", "src"), destination: "<scenario>/loop-a" },
]);
add("a source that cannot be found or named is an error", [
  ...seed(dialogue),
  { op: "relocate", ref: ref("chat_missing", "src"), destination: "<scenario>/dest" },
  { op: "relocate", ref: ref("chat_src1", "src", "not-a-key"), destination: "<scenario>/dest" },
  { op: "relocate", ref: ref("chat_src1", "src", "0123456789ABCDEF"), destination: "<scenario>/dest" },
  { op: "relocate", ref: ref("chat_src1", "src", "0123456789abcdef"), destination: "<scenario>/dest" },
  { op: "relocate", ref: ref("../escape", "src"), destination: "<scenario>/dest" },
  { op: "relocate", ref: ref("", "src"), destination: "<scenario>/dest" },
]);
add("sources in the legacy folders relocate too", [
  { op: "mkdir", path: "dest" },
  { op: "write", path: "data/workspaces/<key:src>/conversations/chat_old/messages.json", text: JSON.stringify([{ role: "user", content: "From the data folder" }, { role: "assistant", content: "Reply" }]) },
  { op: "write", path: "data/workspaces/<key:src>/conversations/chat_old/metadata.json", text: JSON.stringify({ id: "chat_old", title: "Old", createdAt: "2025-01-01T00:00:00.000Z", updatedAt: "2025-01-02T00:00:00.000Z", providerId: "anthropic", modelId: "sonnet", backendKind: "claude-code-auth", messageCount: 2 }) },
  { op: "write", path: "legacy/workspaces/<key:src>/conversations/chat_older/messages.json", text: JSON.stringify([{ role: "user", content: "From the legacy folder" }]) },
  { op: "relocate", ref: ref("chat_old", "src"), destination: "<scenario>/dest" },
  { op: "relocate", ref: ref("chat_older", null), destination: "<scenario>/dest" },
]);
add("message-only and prompt-only snapshots are rebuilt or repaired", [
  ...seed(dialogue),
  { op: "relocate", ref: ref("chat_src1", "src"), destination: "<scenario>/dest" },
  { op: "id", store: "seed", id: "src2" },
  { op: "create", store: "seed", slot: "s2", route: { providerId: "anthropic", modelId: "sonnet", backendKind: "claude-code-auth" } },
  ...dialogue.map((step) => ({ ...step, slot: "s2" })),
  { op: "session", slot: "s2", session: baseSession([userEvent(1, 1, "Build the thing"), userEvent(2, 2, "Now test it")]) },
  { op: "save", store: "seed", slot: "s2" },
  { op: "relocate", ref: ref("chat_src2", "src"), destination: "<scenario>/dest" },
  { op: "id", store: "seed", id: "src3" },
  { op: "create", store: "seed", slot: "s3", route: { providerId: "mistral", modelId: "vibe", backendKind: "mistral-vibe-cli-auth" } },
  ...dialogue.map((step) => ({ ...step, slot: "s3" })),
  { op: "session", slot: "s3", session: baseSession([systemEvent(1, "Conversation resumed"), assistantEvent(2, 1, "orphan reply")]) },
  { op: "save", store: "seed", slot: "s3" },
  { op: "relocate", ref: ref("chat_src3", "src"), destination: "<scenario>/dest" },
  { op: "id", store: "seed", id: "src4" },
  { op: "create", store: "seed", slot: "s4", route: { providerId: "openai", modelId: "gpt", backendKind: "codex-cli-auth" } },
  ...dialogue.map((step) => ({ ...step, slot: "s4" })),
  { op: "session", slot: "s4", session: baseSession([userEvent(1, 3, "Build the thing"), runEvent(2, 3), userEvent(3, 4, "Now test it"), { id: 4, createdAt: 1, type: "shell", command: "ls", lines: [], stderrLines: [], status: "running", exitCode: null, durationMs: null }]) },
  { op: "save", store: "seed", slot: "s4" },
  { op: "relocate", ref: ref("chat_src4", "src"), destination: "<scenario>/dest" },
]);
add("what is not copied: links, imports, checkpoints and parents", [
  ...seed([
    ...dialogue,
    { op: "assign", slot: "source", field: "importedFrom", value: { source: "codex", sessionId: "n1" } },
    { op: "assign", slot: "source", field: "nativeSessions", value: [{ source: "vibe", sessionId: "n2", throughMessageCount: 2 }] },
    { op: "assign", slot: "source", field: "localContextCheckpoint", value: { version: 1, modelId: "m", contextLength: 100, throughMessageCount: 1, transcriptHash: "h", summary: "s", updatedAt: T0 } },
    { op: "assign", slot: "source", field: "parentConversationId", value: "chat_parent" },
    { op: "assign", slot: "source", field: "originalWorkspaceRoot", value: "<scenario>/original" },
  ], "linked", { providerId: "local", modelId: "fixture", backendKind: "local-openai-compatible", localBackend: "unsloth", reasoning: "low" }),
  { op: "relocate", ref: ref("chat_linked", "src"), destination: "<scenario>/dest" },
  { op: "relocate", ref: { ...ref("chat_linked", "src"), workspaceRoot: null }, destination: "<scenario>/other" },
]);
add("the original folder falls back through the saved fields and the reference", [
  ...seed(
    [
      ...dialogue,
      { op: "assign", slot: "source", field: "originalWorkspaceRoot", delete: true },
    ],
    "orig",
  ),
  { op: "relocate", ref: ref("chat_orig", "src"), destination: "<scenario>/dest" },
  { op: "id", store: "seed", id: "orig2" },
  { op: "create", store: "seed", slot: "s2", route: { providerId: "openai", modelId: "gpt", backendKind: "codex-cli-auth" } },
  ...dialogue.map((step) => ({ ...step, slot: "s2" })),
  { op: "assign", slot: "s2", field: "originalWorkspaceRoot", delete: true },
  { op: "assign", slot: "s2", field: "workspaceRoot", delete: true },
  { op: "save", store: "seed", slot: "s2" },
  { op: "relocate", ref: ref("chat_orig2", "src"), destination: "<scenario>/dest" },
  { op: "relocate", ref: { ...ref("chat_orig2", "src"), workspaceRoot: null }, destination: "<scenario>/dest" },
]);
add("a destination that cannot be written reports the failure", [
  ...seed(dialogue),
  { op: "mkdir", path: "data/chats" },
  { op: "relocate", ref: ref("chat_src1", "src"), destination: "<scenario>/dest" },
  { op: "chmod", path: "data/chats", mode: 0o555 },
  { op: "relocate", ref: ref("chat_src1", "src"), destination: "<scenario>/other" },
]);

// Generated damaged snapshots.
for (let index = 0; index < 24; index += 1) {
  const turns = int(random, 0, 4);
  const messages: Rec[] = [];
  const events: Rec[] = [];
  let id = int(random, 0, 50);
  let turn = int(random, 0, 9);
  for (let position = 0; position < turns; position += 1) {
    turn += 1;
    const prompt = text(random);
    messages.push({ role: "user", content: prompt });
    events.push(userEvent((id += 1), turn, prompt));
    for (let reply = 0, count = int(random, 0, 2); reply < count; reply += 1) {
      const content = text(random);
      messages.push(random() < 0.3 ? { role: "assistant", content, createdAt: 1_700_000_000_000 + position * 1000 } : { role: "assistant", content });
      if (random() < 0.4) events.push(assistantEvent((id += 1), turn, content));
    }
    if (random() < 0.2) events.push(systemEvent((id += 1), pick(random, ["Conversation resumed", "Opening saved workspace", "Continuing in Ubume", "Other"])));
  }
  const withSession = random() < 0.8;
  add(`generated relocation ${index}`, [
    { op: "mkdir", path: "src" },
    { op: "mkdir", path: "dest" },
    { op: "store", name: "seed", workspace: "src", managed: true, id: `g${index}` },
    { op: "create", store: "seed", slot: "source", route: pick(random, [{ providerId: "openai", modelId: "gpt-5.4", backendKind: "codex-cli-auth", reasoning: "high" }, { providerId: "local", modelId: "fixture", backendKind: "local-openai-compatible", localBackend: "lm-studio" }, { providerId: null, modelId: "m", backendKind: null }]) },
    ...messages.map((message) => ({ op: "push", slot: "source", message })),
    ...(withSession ? [{ op: "session", slot: "source", session: baseSession(events) }] : []),
    { op: "save", store: "seed", slot: "source" },
    { op: "relocate", ref: ref(`chat_g${index}`, "src"), destination: "<scenario>/dest" },
  ]);
}

writeGolden("core", "session_catalog_import.json", { scenarios });

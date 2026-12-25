/**
 * Goldens for `WorkbenchPanel.tsx`: the real component rendered by the reference's Ink inside
 * the layout contexts AppShell gives a panel, for all four views with and without content,
 * the checkpoint store present and absent, restore previews of every mode, patches, search,
 * folded and open entries, every theme, the terminal sizes on both sides of each layout
 * boundary, explicit and missing layouts, and random key sequences, recording the frame and
 * the callbacks (including what the store and the rewind were asked) after every step.
 *
 * Output: `panels_sessions_workbench_panel_{frames,keys}.json`.
 */
import { h, hostile, panelContexts, SIZES, THEMES, themeFor, withContexts } from "./panel_lib.ts";
import {
  at, BACKSPACE, DELETE, DOWN, driveSessions, END, ESC, HOME, HOUR, LEFT, MINUTE, NOW_MS, PGDN, PGUP, RIGHT,
  type SessionStep, setZone, TAB, UP, ZONES,
} from "./panels_sessions_lib.ts";
import { oracle, rng, runtimeInfo, writeGolden } from "../lib.ts";

const { WorkbenchPanel } = await import(oracle("src/ui/panels/WorkbenchPanel.tsx"));

const random = rng(0x0b3c47);
// biome-ignore lint/suspicious/noExplicitAny: reference modules are untyped here.
type Any = any;

const runtime = {
  provider: "openai", model: "gpt-5.5", mode: "auto-edit", planMode: false, reasoningLevel: "medium",
  policy: { approvalPolicy: "on-request", sandboxMode: "workspace-write", networkAccess: false, writableRoots: [], serviceTier: "flex", personality: "pragmatic", allowExternalFileImport: false, attachmentDir: "attachments" },
};
function runEvent(id: number, over: Record<string, unknown> = {}): Any {
  return {
    id, type: "run", createdAt: NOW_MS - id * MINUTE, startedAt: NOW_MS - id * MINUTE, durationMs: 1500,
    backendId: "codex-subprocess", backendLabel: "Codex CLI", runtime, prompt: "Build something",
    progressEntries: [], status: "completed", summary: "Edited two files", truncatedOutput: false,
    toolActivities: [
      { id: "call_1", command: "ls -la", status: "completed", startedAt: 0, summary: "listed", output: "total 0\n\x1b[32mgreen\x1b[0m\nfile.txt" },
      { id: "call_2", command: "cat big", status: "failed", startedAt: 0, output: "x".repeat(200), outputTruncated: true },
      { id: "call_3", command: "pending tool", status: "running", startedAt: 0 },
    ],
    activity: [{ path: "src/a.ts", operation: "modified", detectedAt: 1 }, { path: "b.md", operation: "created", detectedAt: 2 }],
    touchedFileCount: 2, errorMessage: null, turnId: 1, ...over,
  };
}
const EVENTS: Any[] = [
  { id: 1, type: "user", createdAt: NOW_MS - 50 * MINUTE, prompt: "Fix the failing test\nand explain", turnId: 1 },
  runEvent(2),
  { id: 3, type: "assistant", createdAt: NOW_MS - 40 * MINUTE, content: "Done. The test passes now.\n\nSecond paragraph.", contentChunks: [], turnId: 1 },
  { id: 4, type: "system", createdAt: NOW_MS - 30 * MINUTE, title: "needle", content: "detail retained" },
  { id: 5, type: "error", createdAt: NOW_MS - 20 * MINUTE, title: "Provider error", content: "ECONNRESET\n  at somewhere" },
  { id: 6, type: "shell", createdAt: NOW_MS - 10 * MINUTE, command: "git status", lines: ["On branch main", "nothing to commit"], stderrLines: ["warning: x"], status: "completed", exitCode: 0, durationMs: 20 },
  { id: 7, type: "user", createdAt: NOW_MS - 5 * MINUTE, prompt: hostile(random, 4), turnId: 2 },
  { id: 8, type: "system", createdAt: NOW_MS - 4 * MINUTE, title: "雪 wide 😀 title " + "t".repeat(120), content: "日本語のテキスト\n" + "word ".repeat(60) },
  runEvent(9, { status: "failed", errorMessage: "it broke", toolActivities: [], activity: [] }),
];
const MANY_EVENTS: Any[] = Array.from({ length: 60 }, (_, i) => ({ id: 100 + i, type: i % 2 ? "system" : "shell", createdAt: NOW_MS - i * MINUTE, title: `Item ${i}`, content: `body ${i}\n`.repeat(3 + (i % 4)), command: `cmd ${i}`, lines: [`out ${i}`], stderrLines: [], status: "completed", exitCode: 0, durationMs: 1 }));

const file = (hash: string, mode = 0o644) => ({ hash, mode });
const boundary = (files: Record<string, unknown>, extra: Record<string, unknown> = {}) => ({ files, complete: true, skipped: [], ...extra });
const CHECKPOINTS: Any[] = [
  { id: "c1", turnId: 1, messageCount: 0, prompt: "original instruction", before: boundary({ "a.txt": file("a0"), "b.txt": file("b0") }), after: boundary({ "a.txt": file("a1"), "b.txt": file("b0"), "new.txt": file("n1") }) },
  { id: "c2", turnId: 2, messageCount: 2, prompt: "second instruction with 日本語 and a very long tail ".repeat(3), before: boundary({ "a.txt": file("a1"), "b.txt": file("b0"), "new.txt": file("n1") }), after: boundary({ "a.txt": file("a1"), "b.txt": file("b2"), "new.txt": file("n1", 0o755) }) },
  { id: "c3", turnId: 3, messageCount: 4, prompt: "still running", before: boundary({ "a.txt": file("a1"), "b.txt": file("b2") }) },
  { id: "c4", turnId: 4, messageCount: 6, prompt: "invalidated", before: boundary({ "z.txt": file("z0") }, { skipped: ["big.bin", "image.png"] }), after: boundary({ "z.txt": file("z1"), "é.txt": file("e1") }), recoveryInvalidated: true },
];
const RESTORED = boundary({ "a.txt": file("a9"), "b.txt": file("b0") });
const QUEUE = [
  { id: "q1", display: "first queued instruction", submitted: "first", images: [], createdAt: 1 },
  { id: "q2", display: "second 日本語 😀 " + "long ".repeat(30), submitted: "second", images: [], createdAt: 2 },
  { id: "q3", display: hostile(random, 3), submitted: "third", images: [], createdAt: 3 },
  ...Array.from({ length: 12 }, (_, i) => ({ id: `qx${i}`, display: `queued ${i}`, submitted: "x", images: [], createdAt: 10 + i })),
];

const PATCHES: Record<string, string> = {
  "a.txt": "--- a.txt\n+++ a.txt\n@@ -1 +1 @@\n-old line\n+new line\n context\n" + "+added\n".repeat(30),
  "b.txt": "--- b.txt\n+++ b.txt\n@@ -1 +1 @@\n-x\n+日本語 😀 " + "w".repeat(150),
  "new.txt": "",
};
const OPERATIONS = [
  { path: "a.txt", target: file("a0"), current: file("a1") },
  { path: "new.txt", current: file("n1") },
  { path: "removed.txt", target: file("r0") },
  { path: "日本語/長いパス.txt", target: file("j0"), current: file("j1") },
];

interface Behavior { previewError?: string; patchError?: string; rewindError?: string; operations?: Any[] }
interface Props {
  view: string;
  events?: string;
  queue?: number;
  paused?: boolean;
  checkpoints?: number;
  restored?: boolean;
  store?: boolean;
  behavior?: Behavior;
}
const EVENT_SETS: Record<string, Any[]> = { none: [], some: EVENTS, many: MANY_EVENTS };

const changed = (before: Any, after: Any) => {
  const keys = new Set([...Object.keys(before.files), ...Object.keys(after.files)]);
  return [...keys].filter((key) => JSON.stringify(before.files[key]) !== JSON.stringify(after.files[key])).sort();
};

function element(theme: string, contexts: unknown, props: Props, log: unknown[]) {
  const behavior = props.behavior ?? {};
  const store = props.store ? {
    changed,
    preview: async (checkpoints: Any[]) => {
      log.push(`preview:${checkpoints.map((c) => c.id).join(",")}`);
      if (behavior.previewError) throw new Error(behavior.previewError);
      return behavior.operations ?? OPERATIONS;
    },
    patch: async (_before: Any, _after: Any, path: string) => {
      log.push(`patch:${path}`);
      if (behavior.patchError) throw new Error(behavior.patchError);
      return PATCHES[path] ?? `no patch for ${path}`;
    },
  } : null;
  return withContexts(theme, contexts as never, h(WorkbenchPanel, {
    view: props.view,
    events: EVENT_SETS[props.events ?? "none"],
    queue: QUEUE.slice(0, props.queue ?? 0),
    paused: props.paused ?? false,
    checkpoints: CHECKPOINTS.slice(0, props.checkpoints ?? 0),
    ...(props.restored ? { restoredFileBoundary: RESTORED } : {}),
    store,
    onQueueAction: (action: string, id?: string) => log.push(`queue:${action}:${id ?? "-"}`),
    onRewind: async (checkpoint: Any, mode: string, operations: Any[]) => {
      log.push(`rewind:${checkpoint.id}:${mode}:${operations.length}`);
      if (behavior.rewindError) throw new Error(behavior.rewindError);
    },
    onClose: () => log.push("close"),
  }));
}

type Layout = { mode: string; availableRows: number; availableCols: number } | null;
let index = 0;
async function record(cases: unknown[], name: string, props: Props, theme: string, cols: number, rows: number, layout: "shell" | Layout, steps: SessionStep[]) {
  const contexts = layout === "shell"
    ? panelContexts(cols, rows, "workbench-panel", false)
    : layout
      ? { panelAvailableRows: layout.availableRows, activePanelLayout: null, panelLayout: layout, contentWidth: cols }
      : null;
  const columns = contexts?.contentWidth ?? cols;
  // Bun formats a bare toLocaleTimeString() in the zone the process started in whatever TZ is
  // set to later, so the inspection titles are always UTC here.
  const [zone, offset] = ZONES[0]!;
  setZone(zone);
  const log: unknown[] = [];
  const result = await driveSessions(element(theme, contexts, props, log), columns, rows, steps, log);
  cases.push({ name, theme, cols, rows, columns, panelLayout: contexts?.panelLayout ?? null, zone, offset, props, ...result });
  index++;
}

const ENTER = "\r";
const QUEUE_KEYS: SessionStep[] = [{ write: DOWN }, { write: "e" }, { write: "[" }, { write: "]" }, { write: "d" }, { write: DELETE }, { write: " " }, { write: PGDN }, { write: PGUP }, { write: "j" }, { write: "k" }, { write: "x" }, { write: "s" }];
const TRANSCRIPT_KEYS: SessionStep[] = [{ write: DOWN }, { write: ENTER }, { write: "j" }, { write: ENTER }, { write: PGDN }, { write: PGUP }, { write: "/" }, { write: "need" }, { write: BACKSPACE }, { write: "e" }, { write: ENTER }, { write: ENTER }, { write: "k" }, { write: "/" }, { write: "zz" }, { write: ESC, wait: 60 }, { write: TAB }, { write: DOWN }];
const DIFF_KEYS: SessionStep[] = [{ write: RIGHT }, { write: DOWN }, { write: ENTER }, { write: DOWN }, { write: PGDN }, { write: UP }, { write: ESC, wait: 60 }, { write: TAB }, { write: LEFT }, { write: ENTER }, { write: ESC, wait: 60 }, { write: TAB }, { write: RIGHT }, { write: RIGHT }, { write: RIGHT }, { write: RIGHT }, { write: LEFT }, { write: ENTER }];
const REWIND_KEYS: SessionStep[] = [{ write: DOWN }, { write: "c" }, { write: DOWN }, { write: PGDN }, { write: ESC, wait: 60 }, { write: TAB }, { write: "f" }, { write: ESC, wait: 60 }, { write: TAB }, { write: "b" }, { write: ENTER }, { write: UP }, { write: "k" }, { write: ENTER }, { write: ESC, wait: 60 }, { write: TAB }, { write: "x" }];

const SHAPES: [string, Props, SessionStep[]][] = [
  ["queue-active", { view: "queue", queue: 3, paused: false }, QUEUE_KEYS],
  ["queue-paused-long", { view: "queue", queue: 15, paused: true }, QUEUE_KEYS],
  ["queue-empty", { view: "queue", paused: true }, QUEUE_KEYS.slice(0, 4)],
  ["transcript", { view: "transcript", events: "some" }, TRANSCRIPT_KEYS],
  ["transcript-many", { view: "transcript", events: "many" }, TRANSCRIPT_KEYS],
  ["transcript-empty", { view: "transcript" }, TRANSCRIPT_KEYS.slice(0, 8)],
  ["diff-session", { view: "diff", checkpoints: 2, store: true }, DIFF_KEYS],
  ["diff-restored", { view: "diff", checkpoints: 2, store: true, restored: true }, DIFF_KEYS],
  ["diff-skipped", { view: "diff", checkpoints: 4, store: true }, DIFF_KEYS],
  ["diff-unfinished", { view: "diff", checkpoints: 3, store: true }, DIFF_KEYS],
  ["diff-no-store", { view: "diff", checkpoints: 2 }, DIFF_KEYS.slice(0, 6)],
  ["diff-empty", { view: "diff", store: true }, DIFF_KEYS.slice(0, 6)],
  ["diff-patch-error", { view: "diff", checkpoints: 2, store: true, behavior: { patchError: "patch blob missing" } }, DIFF_KEYS.slice(0, 5)],
  ["rewind", { view: "rewind", checkpoints: 4, store: true }, REWIND_KEYS],
  ["rewind-no-store", { view: "rewind", checkpoints: 3 }, REWIND_KEYS],
  ["rewind-empty", { view: "rewind", store: true }, REWIND_KEYS.slice(0, 4)],
  ["rewind-preview-error", { view: "rewind", checkpoints: 3, store: true, behavior: { previewError: "File recovery is unavailable: a later restoration superseded this file history." } }, REWIND_KEYS],
  ["rewind-fails", { view: "rewind", checkpoints: 3, store: true, behavior: { rewindError: "Restore failed: a.txt changed on disk." } }, REWIND_KEYS],
  ["rewind-no-ops", { view: "rewind", checkpoints: 3, store: true, behavior: { operations: [] } }, REWIND_KEYS],
];

const frames: unknown[] = [];
const framesB: unknown[] = [];
for (const [shapeIndex, [name, props, steps]] of SHAPES.entries()) {
  const target = shapeIndex < 9 ? frames : framesB;
  for (const [cols, rows] of SIZES) {
    const interactive = (cols === 100 && rows === 22) || (cols === 40 && rows === 12) || (cols === 20 && rows === 8);
    await record(target, name, props, themeFor(index), cols, rows, "shell", interactive ? steps : []);
  }
  await record(target, name, props, themeFor(index), 80, 24, null, steps.slice(0, 10));
}
for (const theme of THEMES) await record(framesB, "transcript", SHAPES[3]![1], theme, 100, 22, "shell", TRANSCRIPT_KEYS.slice(0, 3));
for (const theme of THEMES.slice(0, 4)) await record(framesB, "rewind-preview", SHAPES[13]![1], theme, 100, 22, "shell", [{ write: "f" }]);
for (const availableRows of [1, 2, 3, 5, 6, 7, 8, 12]) {
  for (const availableCols of [1, 4, 5, 6, 12, 20, 69, 96]) {
    const layout = { mode: "compact", availableRows, availableCols };
    const shape = SHAPES[(availableRows * 3 + availableCols) % SHAPES.length]!;
    await record(framesB, `layout-${availableRows}x${availableCols}-${shape[0]}`, shape[1], themeFor(index), Math.max(availableCols + 4, 10), 24, layout, shape[2].slice(0, 5));
  }
}

// Random key sequences.
const TEXT = ["a", "e", "need", "tool", "日本", "x", " ", "é", "user", "\u0001"];
function token(random: () => number): SessionStep {
  const keys = [DOWN, UP, DOWN, UP, PGDN, PGUP, HOME, END, LEFT, RIGHT, ENTER, ENTER, "j", "k", "e", "d", "[", "]", " ", "s", "c", "f", "b", "/", BACKSPACE, DELETE, TAB, "q", "\x1b[Z"];
  const roll = random();
  if (roll < 0.1) return { write: "/" + TEXT[Math.floor(random() * TEXT.length)] };
  if (roll < 0.18) return { write: TEXT[Math.floor(random() * TEXT.length)]! };
  if (roll < 0.22) return { write: ESC, wait: 60 };
  if (roll < 0.3) return { write: keys[Math.floor(random() * keys.length)]! + keys[Math.floor(random() * keys.length)]! + keys[Math.floor(random() * keys.length)]! };
  return { write: keys[Math.floor(random() * keys.length)]! };
}
const keys: unknown[] = [];
const keysB: unknown[] = [];
for (const [name, props] of SHAPES.filter((_, i) => [0, 1, 3, 4, 6, 8, 13, 16, 17].includes(i))) {
  const target = props.view === "rewind" || props.view === "diff" ? keysB : keys;
  for (const [cols, rows] of [[100, 22], [40, 12], [20, 8], [120, 40], [60, 20]] as [number, number][]) {
    for (let sequence = 0; sequence < 3; sequence++) {
      const steps: SessionStep[] = [];
      for (let i = 0; i < 18; i++) steps.push(token(random));
      await record(target, `keys-${name}-${sequence}`, props, themeFor(index), cols, rows, "shell", steps);
    }
  }
}

for (const [file, cases] of [["frames_a", frames], ["frames_b", framesB], ["keys_a", keys], ["keys_b", keysB]] as [string, unknown[]][]) {
  writeGolden("ui", `panels_sessions_workbench_panel_${file}.json`, {
    runtime: runtimeInfo(), now: NOW_MS, events: EVENT_SETS, queue: QUEUE, checkpoints: CHECKPOINTS, restored: RESTORED,
    patches: PATCHES, operations: OPERATIONS, cases,
  });
}
process.exit(0);

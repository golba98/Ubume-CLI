/**
 * Goldens for `ExternalSessionViewer.tsx` (`SessionTranscriptViewer` and the two wrappers'
 * props): the real component rendered by the reference's Ink inside the layout contexts
 * AppShell gives a panel, for every load state (loading, ready, empty, filtered to nothing,
 * failed, with and without a notice), folded and open entries of every kind, every theme, the
 * terminal sizes on both sides of each layout boundary, explicit and missing layouts, reloads
 * and re-layouts, and random key sequences, recording the frame and the callbacks after every
 * step.
 *
 * Output: `panels_sessions_external_session_viewer_{frames,keys}.json`.
 */
import { h, hostile, panelContexts, SIZES, THEMES, themeFor, withContexts } from "./panel_lib.ts";
import {
  at, BACKSPACE, DAY, DELETE, deferred, DOWN, driveSessions, END, ESC, HOME, HOUR, LEFT, MINUTE, NOW_MS, PGDN, PGUP,
  RIGHT, type SessionStep, setZone, TAB, UP, ZONES,
} from "./panels_sessions_lib.ts";
import { oracle, rng, runtimeInfo, writeGolden } from "../lib.ts";

const { SessionTranscriptViewer } = await import(oracle("src/ui/panels/ExternalSessionViewer.tsx"));

const random = rng(0x7e55e0);
// biome-ignore lint/suspicious/noExplicitAny: reference modules are untyped here.
type Any = any;

const BASIC = {
  entries: [
    { id: "e0", kind: "user", title: "You", text: "List the files please" },
    { id: "e1", kind: "tool", title: "Bash · List files", text: "ls -la\n\nsecret-output.txt" },
    { id: "e2", kind: "assistant", title: "Claude", text: "There is one file." },
  ],
};
const STATUSES = ["completed", "failed", "interrupted", "unknown", undefined];
const TIMES = [at(-2 * HOUR), at(-26 * HOUR), "not a date", undefined, "", "2026-09-30T00:00:00+05:30", at(-1 * MINUTE)];
function longEntries(count: number): Any[] {
  const kinds = ["user", "assistant", "tool", "assistant", "note", "tool"];
  return Array.from({ length: count }, (_, i) => {
    const kind = kinds[i % kinds.length];
    const text =
      i % 7 === 0 ? "" : i % 7 === 1 ? "\n\n\n" : i % 7 === 2 ? "word ".repeat(40 + i) : i % 7 === 3 ? `line one\r\nline two\tTabbed\nline ${"x".repeat(150)}` :
      i % 7 === 4 ? "\x1b[31mred\x1b[0m and \x1b]0;title\x07 plain\nnext" : i % 7 === 5 ? "日本語のテキスト 😀 émoji ".repeat(10) : `Entry ${i}\n  indented\n- list item`;
    return {
      id: `entry-${i}`, kind, title: i % 11 === 0 ? hostile(random, 3) : `${kind} ${i}`, text,
      ...(kind === "tool" ? { status: STATUSES[i % STATUSES.length] } : {}),
      ...(TIMES[i % TIMES.length] !== undefined ? { timestamp: TIMES[i % TIMES.length] } : {}),
    };
  });
}
const CONTENTS: Record<string, Any> = {
  basic: BASIC,
  notice: { ...BASIC, notice: "Best-effort extraction." },
  long: { entries: longEntries(60) },
  "long-notice": { entries: longEntries(25), notice: "Original workspace: /work/app. Locate the original folder or explicitly relocate a copy to continue." },
  empty: { entries: [] },
  "tools-only": { entries: longEntries(12).map((entry: Any) => ({ ...entry, kind: "tool" })) },
  "no-tools": { entries: longEntries(12).map((entry: Any) => ({ ...entry, kind: entry.kind === "tool" ? "note" : entry.kind })) },
  "duplicate-ids": { entries: [
    { id: "same", kind: "user", title: "First", text: "alpha text" },
    { id: "same", kind: "assistant", title: "Second", text: "a different body that is not shown from the cache" },
    { id: "other", kind: "tool", title: "Third", text: "tool body", status: "failed" },
  ] },
  "wide-notice": { entries: BASIC.entries, notice: "注意 😀 " + "n".repeat(200) },
};

interface Props {
  title: string;
  cwd: string | null;
  id?: string;
  label: string;
  openNative: boolean;
  doContinue: boolean;
  continueLabel?: string;
}
const EXTERNAL: Props = { title: "Fix flaky test", cwd: "/work/app", id: "abc-123", label: "Claude Code", openNative: true, doContinue: true };
const SAVED: Props = { title: "Saved chat", cwd: "/work/other", label: "Ubume", openNative: false, doContinue: true, continueLabel: "locate or relocate" };
const WIDE: Props = { title: "雪の日本語タイトル 😀 " + "t".repeat(120), cwd: null, id: "id-" + "9".repeat(100), label: "Mistral Vibe", openNative: true, doContinue: false };
const HOSTILE: Props = { title: hostile(random, 4), cwd: hostile(random, 2), id: hostile(random, 1), label: "Codex", openNative: false, doContinue: false };

let pending: Record<number, ReturnType<typeof deferred<Any>>> = {};
const resolve = (key: number, content: string): SessionStep => ({ act: { kind: "resolve", key, content }, run: () => { const d = pending[key]; delete pending[key]; d?.resolve(CONTENTS[content]); } });
const reject = (key: number, message: string): SessionStep => ({ act: { kind: "reject", key, message }, run: () => { const d = pending[key]; delete pending[key]; d?.reject(new Error(message)); } });

const loaders = new Map<number, () => Promise<Any>>();
function loaderFor(key: number, log: unknown[]) {
  const existing = loaders.get(key);
  if (existing) return existing;
  const loader = () => {
    log.push(`load:${key}`);
    const d = deferred<Any>();
    pending[key] = d;
    return d.promise;
  };
  loaders.set(key, loader);
  return loader;
}

function element(theme: string, contexts: unknown, props: Props, loadKey: number, log: unknown[]) {
  return withContexts(theme, contexts as never, h(SessionTranscriptViewer, {
    summary: { title: props.title, cwd: props.cwd, ...(props.id !== undefined ? { id: props.id } : {}) },
    label: props.label,
    loadTranscript: loaderFor(loadKey, log),
    onBack: () => log.push("back"),
    ...(props.openNative ? { onOpenNative: () => log.push("native") } : {}),
    ...(props.doContinue ? { onContinue: () => log.push("continue") } : {}),
    ...(props.continueLabel ? { continueLabel: props.continueLabel } : {}),
  }));
}

type Layout = { mode: string; availableRows: number; availableCols: number } | null;
let index = 0;
async function record(cases: unknown[], name: string, props: Props, theme: string, cols: number, rows: number, layout: "shell" | Layout, steps: SessionStep[], reloads: { cols: number; rows: number; key: number }[] = []) {
  const contexts = layout === "shell"
    ? panelContexts(cols, rows, "external-session-viewer", false)
    : layout
      ? { panelAvailableRows: layout.availableRows, activePanelLayout: null, panelLayout: layout, contentWidth: cols }
      : null;
  const columns = contexts?.contentWidth ?? cols;
  const [zone, offset] = ZONES[index % ZONES.length]!;
  setZone(zone);
  pending = {};
  loaders.clear();
  const log: unknown[] = [];
  const stepList = steps.map((step) => {
    const reload = (step as Any).reload as { cols: number; rows: number; key: number } | undefined;
    if (!reload) return step;
    const next = panelContexts(reload.cols, reload.rows, "external-session-viewer", false);
    return {
      ...step,
      rerender: {
        element: element(theme, next, props, reload.key, log), columns: next.contentWidth, rows: reload.rows,
        props: { loadKey: reload.key, cols: reload.cols, rows: reload.rows, panelLayout: next.panelLayout },
      },
    };
  });
  const result = await driveSessions(element(theme, contexts, props, 0, log), columns, rows, stepList, log);
  cases.push({ name, theme, cols, rows, columns, panelLayout: contexts?.panelLayout ?? null, zone, offset, props, ...result });
  index++;
  void reloads;
}

const DRIVE: SessionStep[] = [
  { write: "j" }, { write: DOWN }, { write: "\r" }, { write: "j" }, { write: "\r" }, { write: "e" }, { write: "e" }, { write: PGDN }, { write: PGDN },
  { write: PGUP }, { write: END }, { write: HOME }, { write: UP }, { write: "/" }, { write: "ent" }, { write: BACKSPACE }, { write: "\r" }, { write: "o" },
  { write: "c" }, { write: ESC, wait: 60 },
];
const SHAPES: [string, Props, string, SessionStep[]][] = [
  ["loading", EXTERNAL, "basic", []],
  ["basic", EXTERNAL, "basic", [resolve(0, "basic")]],
  ["notice", EXTERNAL, "notice", [resolve(0, "notice")]],
  ["long", EXTERNAL, "long", [resolve(0, "long")]],
  ["long-notice-saved", SAVED, "long-notice", [resolve(0, "long-notice")]],
  ["empty", EXTERNAL, "empty", [resolve(0, "empty")]],
  ["error", EXTERNAL, "basic", [reject(0, "file vanished")]],
  ["wide", WIDE, "long", [resolve(0, "long")]],
  ["hostile", HOSTILE, "wide-notice", [resolve(0, "wide-notice")]],
  ["tools-only", EXTERNAL, "tools-only", [resolve(0, "tools-only")]],
  ["no-tools", SAVED, "no-tools", [resolve(0, "no-tools")]],
  ["duplicate-ids", EXTERNAL, "duplicate-ids", [resolve(0, "duplicate-ids")]],
];

const frames: unknown[] = [];
const framesB: unknown[] = [];
for (const [shapeIndex, [name, props, , steps]] of SHAPES.entries()) {
  const target = shapeIndex < 6 ? frames : framesB;
  for (const [cols, rows] of SIZES) {
    const interactive = (cols === 100 && rows === 22) || (cols === 40 && rows === 12) || (cols === 60 && rows === 20);
    await record(target, name, props, themeFor(index), cols, rows, "shell", [...steps, ...(interactive ? DRIVE : [])]);
  }
  await record(target, name, props, themeFor(index), 80, 24, null, [...steps, ...DRIVE.slice(0, 10)]);
}
for (const theme of THEMES) await record(framesB, "long", EXTERNAL, theme, 100, 22, "shell", [resolve(0, "long"), { write: "j" }, { write: "j" }, { write: "\r" }]);
for (const availableRows of [1, 2, 3, 5, 6, 8, 12]) {
  for (const availableCols of [1, 4, 8, 9, 12, 20, 69, 96]) {
    const layout = { mode: "compact", availableRows, availableCols };
    const shape = SHAPES[(availableRows + availableCols) % SHAPES.length]!;
    await record(framesB, `layout-${availableRows}x${availableCols}-${shape[0]}`, shape[1], themeFor(index), Math.max(availableCols + 4, 10), 24, layout, [...shape[3], ...DRIVE.slice(0, 8)]);
  }
}
// A new load function reloads; a re-layout re-wraps.
for (const theme of THEMES.slice(0, 3)) {
  await record(framesB, "reload", EXTERNAL, theme, 100, 22, "shell", [
    resolve(0, "long"), { write: "j" }, { write: "\r" }, { write: PGDN },
    { reload: { cols: 100, rows: 22, key: 1 } } as Any, resolve(1, "basic"), { write: "j" },
    { reload: { cols: 60, rows: 20, key: 1 } } as Any, { write: PGDN },
    { reload: { cols: 40, rows: 12, key: 2 } } as Any, resolve(2, "long"), { write: "j" }, { write: "\r" },
    { reload: { cols: 200, rows: 60, key: 2 } } as Any, { write: END },
  ]);
}

// Random key sequences.
const TEXT = ["a", "e", "ent", "tool", "日本", "x", " ", "é", "user", "line", "\u0001"];
function token(random: () => number): SessionStep {
  const keys = [DOWN, UP, DOWN, UP, PGDN, PGUP, HOME, END, LEFT, RIGHT, "\r", "\r", "j", "k", "e", "e", "/", BACKSPACE, DELETE, TAB, "o", "c", "q", "\x1b[Z"];
  const roll = random();
  if (roll < 0.12) return { write: "/" + TEXT[Math.floor(random() * TEXT.length)] };
  if (roll < 0.2) return { write: TEXT[Math.floor(random() * TEXT.length)]! };
  if (roll < 0.23) return { write: ESC, wait: 60 };
  if (roll < 0.33) return { write: keys[Math.floor(random() * keys.length)]! + keys[Math.floor(random() * keys.length)]! + keys[Math.floor(random() * keys.length)]! };
  return { write: keys[Math.floor(random() * keys.length)]! };
}
const keys: unknown[] = [];
for (const [content, props] of [["long", EXTERNAL], ["long-notice", SAVED], ["tools-only", WIDE], ["duplicate-ids", HOSTILE]] as [string, Props][]) {
  for (const [cols, rows] of [[100, 22], [40, 12], [20, 8], [120, 40], [60, 20], [80, 24]] as [number, number][]) {
    for (let sequence = 0; sequence < 3; sequence++) {
      const steps: SessionStep[] = [resolve(0, content)];
      for (let i = 0; i < 18; i++) steps.push(token(random));
      await record(keys, `keys-${content}-${sequence}`, props, themeFor(index), cols, rows, "shell", steps);
    }
  }
}

for (const [file, cases] of [["frames_a", frames], ["frames_b", framesB], ["keys", keys]] as [string, unknown[]][]) {
  writeGolden("ui", `panels_sessions_external_session_viewer_${file}.json`, { runtime: runtimeInfo(), now: NOW_MS, contents: CONTENTS, cases });
}
process.exit(0);

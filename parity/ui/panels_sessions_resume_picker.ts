/**
 * Goldens for `ResumePicker.tsx`: the real component rendered by the reference's Ink inside
 * the layout contexts AppShell gives a picker, for every data state (conversations only,
 * loading, loaded, failed, with warnings, empty, filtered to nothing), every tab and scope,
 * the Local tab's filters, the development channel, every theme and the terminal sizes on
 * both sides of each layout boundary; explicit and missing layouts; and random key
 * sequences with the catalog answers interleaved, recording the frame and the callbacks
 * after every step.
 *
 * Output: `panels_sessions_resume_picker_{frames_a,frames_b,keys_a,keys_b}.json`.
 */
import { h, hostile, panelContexts, SIZES, THEMES, themeFor, withContexts } from "./panel_lib.ts";
import {
  BACKSPACE, DELETE, deferred, DOWN, driveSessions, END, ESC, HOME, LEFT, PGDN, PGUP, RIGHT, type SessionStep,
  setZone, TAB, UP, ZONES, NOW_MS,
} from "./panels_sessions_lib.ts";
import { corpus } from "./panels_sessions_corpus.ts";
import { oracle, rng, runtimeInfo, writeGolden } from "../lib.ts";

const { ResumePicker } = await import(oracle("src/ui/panels/ResumePicker.tsx"));

const random = rng(0x5e5510);
const { convs: CONVS, catalogs: CATALOGS } = corpus(random);
// biome-ignore lint/suspicious/noExplicitAny: reference modules are untyped here.
type Any = any;

interface Props {
  loading?: boolean;
  canLoad?: boolean;
  convs?: number;
  selectSession?: boolean;
  openExternal?: boolean;
  resumeNative?: boolean;
  continueExt?: boolean;
  positionChange?: boolean;
  dev?: boolean;
  position?: Any;
}
const DEFAULTS: Required<Omit<Props, "position">> = {
  loading: false, canLoad: true, convs: 0, selectSession: false, openExternal: true, resumeNative: true,
  continueExt: true, positionChange: true, dev: false,
};

const keyOf = (catalog: string, index: number) => CATALOGS[catalog]!.sessions[index].key;

const resolve = (scope: string, catalog: string): SessionStep => ({ act: { kind: "resolve", scope, catalog }, run: () => pendingResolve(scope, catalog) });
const reject = (scope: string, message: string): SessionStep => ({ act: { kind: "reject", scope, message }, run: () => pendingReject(scope, message) });
let pending: Record<string, ReturnType<typeof deferred<Any>>> = {};
function pendingResolve(scope: string, catalog: string) {
  const d = pending[scope];
  delete pending[scope];
  d?.resolve(CATALOGS[catalog]);
}
function pendingReject(scope: string, message: string) {
  const d = pending[scope];
  delete pending[scope];
  d?.reject(new Error(message));
}

type Layout = { mode: string; availableRows: number; availableCols: number } | null;

function element(theme: string, contexts: unknown, props: Required<Omit<Props, "position">> & { position?: Any }, log: unknown[]) {
  const loadSessions = (scope: string) => {
    log.push(`load:${scope}`);
    const d = deferred<Any>();
    pending[scope] = d;
    return d.promise;
  };
  return withContexts(theme, contexts as never, h(ResumePicker, {
    loading: props.loading,
    conversations: CONVS.slice(0, props.convs),
    onSelect: (id: string) => log.push(`select:${id}`),
    onCancel: () => log.push("cancel"),
    ...(props.canLoad ? { loadSessions } : {}),
    ...(props.selectSession ? { onSelectSession: (s: Any) => log.push(`selectSession:${s.key}`) } : {}),
    ...(props.openExternal ? { onOpenExternal: (s: Any) => log.push(`open:${s.id}`) } : {}),
    ...(props.resumeNative ? { onResumeExternalNative: (s: Any) => log.push(`native:${s.id}`) } : {}),
    ...(props.continueExt ? { onContinueExternal: (s: Any) => log.push(`continue:${s.id}`) } : {}),
    ...(props.position ? { position: props.position } : {}),
    ...(props.positionChange ? { onPositionChange: (p: Any) => log.push({ position: p }) } : {}),
  }));
}

let index = 0;
async function record(cases: unknown[], name: string, given: Props, theme: string, cols: number, rows: number, layout: "shell" | Layout, steps: SessionStep[]) {
  const props = { ...DEFAULTS, ...given };
  const contexts = layout === "shell"
    ? panelContexts(cols, rows, "resume-picker", false)
    : layout
      ? { panelAvailableRows: layout.availableRows, activePanelLayout: null, panelLayout: layout, contentWidth: cols }
      : null;
  const columns = contexts?.contentWidth ?? cols;
  const [zone, offset] = ZONES[index % ZONES.length]!;
  setZone(zone);
  if (props.dev) process.env.UBUME_CHANNEL = "local-dev";
  else delete process.env.UBUME_CHANNEL;
  pending = {};
  const log: unknown[] = [];
  const result = await driveSessions(element(theme, contexts, props, log), columns, rows, steps, log);
  delete process.env.UBUME_CHANNEL;
  cases.push({ name, theme, cols, rows, columns, panelLayout: contexts?.panelLayout ?? null, zone, offset, props, ...result });
  index++;
}

const SHAPES: [string, Props, () => SessionStep[]][] = [
  ["conversations-only", { canLoad: false, convs: 17 }, () => []],
  ["loading-with-conversations", { convs: 17 }, () => []],
  ["loading-empty", {}, () => []],
  ["mixed", { convs: 4 }, () => [resolve("workspace", "mixed")]],
  ["mixed-all", { position: { tab: "all", scope: "all", selectedId: null } }, () => [resolve("all", "mixed-all")]],
  ["warn", {}, () => [resolve("workspace", "warn")]],
  ["warn-empty", {}, () => [resolve("workspace", "warn-empty-text")]],
  ["empty", {}, () => [resolve("workspace", "empty")]],
  ["error", {}, () => [reject("workspace", "EACCES: permission denied, scandir '/home/me/.claude/projects'")]],
  ["long", { position: { tab: "all", scope: "all", selectedId: null } }, () => [resolve("all", "long")]],
  ["local", { position: { tab: "local", scope: "workspace", selectedId: null } }, () => [resolve("workspace", "local")]],
  ["local-lm-model", { position: { tab: "local", scope: "workspace", selectedId: null, backend: "lm-studio", model: "shared-model" } }, () => [resolve("workspace", "local")]],
  ["local-unsloth-query", { position: { tab: "local", scope: "workspace", selectedId: null, backend: "unsloth", query: "chat" } }, () => [resolve("workspace", "local")]],
  ["codexa-sessions", {}, () => [resolve("workspace", "codexa")]],
  ["codexa-dev", { dev: true, position: { tab: "codexa-native", scope: "workspace", selectedId: null } }, () => [resolve("workspace", "mixed")]],
  ["query-nothing", { position: { tab: "all", scope: "workspace", selectedId: null, query: "zzzz no match" } }, () => [resolve("workspace", "mixed")]],
  ["restoring", { loading: true, convs: 4 }, () => []],
  ["restore-selection", { position: { tab: "all", scope: "all", selectedId: keyOf("mixed-all", 5) } }, () => [resolve("all", "mixed-all")]],
  ["anthropic-natives", { position: { tab: "anthropic", scope: "workspace", selectedId: null } }, () => [resolve("workspace", "natives-only")]],
  ["no-callbacks", { openExternal: false, resumeNative: false, continueExt: false, positionChange: false, position: { tab: "all", scope: "all", selectedId: null } }, () => [resolve("all", "natives-only")]],
  ["select-session", { selectSession: true, position: { tab: "all", scope: "all", selectedId: null } }, () => [resolve("all", "mixed-all")]],
];

const DRIVE: SessionStep[] = [
  { write: DOWN }, { write: "j" }, { write: "\r" }, { write: "o" }, { write: "c" }, { write: UP }, { write: PGDN }, { write: END }, { write: HOME },
  { write: RIGHT }, { write: LEFT }, { write: "3" }, { write: "a" }, { write: "/" }, { write: "ab" }, { write: BACKSPACE }, { write: "\r" },
];

const frames: [string, unknown[]][] = [["frames_a", []], ["frames_b", []]];
for (const [shapeIndex, [name, props, steps]] of SHAPES.entries()) {
  const target = frames[shapeIndex < 10 ? 0 : 1]![1];
  for (const [cols, rows] of SIZES) {
    const interactive = (cols === 100 && rows === 22) || (cols === 40 && rows === 12);
    await record(target, name, props, themeFor(index), cols, rows, "shell", [...steps(), ...(interactive ? DRIVE : [])]);
  }
  await record(target, name, props, themeFor(index), 80, 24, null, [...steps(), ...DRIVE.slice(0, 8)]);
}
const bTarget = frames[1]![1];
for (const theme of THEMES) await record(bTarget, "mixed", { position: { tab: "all", scope: "all", selectedId: null } }, theme, 100, 22, "shell", [resolve("all", "mixed-all"), { write: "j" }]);
// Every tab in both scopes, with the development tabs on.
for (const tab of ["all", "openai", "anthropic", "google", "mistral", "local", "codexa-native", "codexa-cupy"]) {
  for (const scope of ["workspace", "all"]) {
    await record(bTarget, `tab-${tab}-${scope}`, { dev: true, position: { tab, scope, selectedId: null } }, themeFor(index), 100, 22, "shell", [resolve(scope, "mixed-all")]);
  }
}
// Explicit layouts: the chrome disappears below four and six rows; very narrow columns.
for (const availableRows of [1, 2, 3, 4, 5, 6, 7, 12]) {
  for (const availableCols of [1, 2, 5, 12, 13, 20, 69, 96]) {
    const layout = { mode: "compact", availableRows, availableCols };
    const shape = SHAPES[(availableRows + availableCols) % SHAPES.length]!;
    await record(bTarget, `layout-${availableRows}x${availableCols}-${shape[0]}`, shape[1], themeFor(index), Math.max(availableCols + 4, 10), 24, layout,
      [...shape[2](), ...(availableRows <= 7 && availableCols >= 12 ? DRIVE.slice(0, 6) : [])]);
  }
}

// Random key sequences, with the catalog answers interleaved.
const TEXT = ["a", "b", "c", "fix", "日本", "x", " ", "é", "😀", "Movie", "\u0001"];
function token(random: () => number, catalog: string): SessionStep {
  const roll = random();
  const keys = [DOWN, UP, DOWN, UP, PGDN, PGUP, HOME, END, LEFT, RIGHT, "\r", "\r", "j", "k", "a", "a", "b", "m", "o", "c", "/", BACKSPACE, DELETE, TAB, "q", "\x1b[Z"];
  if (roll < 0.1) return resolve(random() < 0.5 ? "workspace" : "all", catalog);
  if (roll < 0.15) return { write: String(1 + Math.floor(random() * 9)) };
  if (roll < 0.2) return { write: "/" + TEXT[Math.floor(random() * TEXT.length)] + TEXT[Math.floor(random() * TEXT.length)] };
  if (roll < 0.25) return { write: TEXT[Math.floor(random() * TEXT.length)]! };
  if (roll < 0.28) return { write: ESC, wait: 60 };
  if (roll < 0.36) return { write: keys[Math.floor(random() * keys.length)]! + keys[Math.floor(random() * keys.length)]! + keys[Math.floor(random() * keys.length)]! };
  return { write: keys[Math.floor(random() * keys.length)]! };
}
const keyCases: [string, Props, string][] = [
  ["mixed-all", { position: { tab: "all", scope: "all", selectedId: null } }, "mixed-all"],
  ["long", { position: { tab: "all", scope: "workspace", selectedId: null } }, "long"],
  ["local", { position: { tab: "local", scope: "workspace", selectedId: null }, dev: true }, "local"],
  ["natives", { position: { tab: "anthropic", scope: "workspace", selectedId: null }, selectSession: true }, "natives-only"],
  ["conversations", { canLoad: false, convs: 17 }, "mixed"],
];
const keyFiles: [string, unknown[]][] = [["keys_a", []], ["keys_b", []]];
for (const [caseIndex, [name, props, catalog]] of keyCases.entries()) {
  for (const [cols, rows] of [[100, 22], [40, 12], [20, 8], [120, 40], [60, 20]] as [number, number][]) {
    for (let sequence = 0; sequence < 3; sequence++) {
      const steps: SessionStep[] = [resolve("workspace", catalog)];
      for (let i = 0; i < 16; i++) steps.push(token(random, catalog));
      await record(keyFiles[caseIndex < 3 ? 0 : 1]![1], `keys-${name}-${sequence}`, props, themeFor(index), cols, rows, "shell", steps);
    }
  }
}

for (const [file, cases] of [...frames, ...keyFiles]) {
  writeGolden("ui", `panels_sessions_resume_picker_${file}.json`, { runtime: runtimeInfo(), now: NOW_MS, catalogs: CATALOGS, convs: CONVS, cases });
}
process.exit(0);

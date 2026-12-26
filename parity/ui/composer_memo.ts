/**
 * Goldens for the composer's memo comparator (`areBottomComposerPropsEqual`): for each prop
 * change, the real memoized composer is mounted with one set of props and re-rendered with
 * another, and a fresh mount with the second set is drawn for comparison. A prop the
 * comparator ignores leaves the old value on screen (`stale`); the Rust composer redraws
 * whenever anything changed, so the golden's fresh frame is what it must draw.
 */
import { oracle, runtimeInfo, writeGolden } from "../lib.ts";
import { h, THEMES } from "./panel_lib.ts";

process.env.UBUME_DEBUG_STATIC_STATUS = "1";
const composerModule = await import(oracle("src/ui/chrome/BottomComposer.tsx"));
const terminalModule = await import(oracle("src/test/terminal.tsx"));
const layoutModule = await import(oracle("src/ui/layout.ts"));
const themeModule = await import(oracle("src/ui/theme.tsx"));

// biome-ignore lint/suspicious/noExplicitAny: reference modules are untyped here.
type Any = any;
const immediate = () => new Promise<void>((resolve) => setImmediate(resolve));
async function flush(terminal: Any) {
  for (let i = 0; i < 4; i++) await immediate();
  await terminal.instance.waitUntilRenderFlush();
  for (let i = 0; i < 2; i++) await immediate();
}

const noop = () => undefined;
const CALLBACKS = {
  onChangeInput: noop, onRegisterPaste: noop, onPasteImage: noop, onSubmit: noop, onInterrupt: noop, onRedraw: noop,
  onTranscript: noop, onExternalEditor: noop, onSendNow: noop, onRegisterFile: noop, onCancel: noop, onHistoryUp: noop,
  onHistoryDown: noop, onOpenProviderPicker: noop, onOpenModelPicker: noop, onCycleMode: noop, onQuit: noop,
};

function spec(window: number | null, extra: Record<string, unknown> = {}) {
  if (window === null) return { status: "unknown", contextWindow: null, maxOutputTokens: null, sourceUrl: "", verifiedAt: null, error: null };
  return { status: "verified", contextWindow: window, maxOutputTokens: 1000, sourceUrl: "known-registry", verifiedAt: 0, ...extra };
}

const BASE = {
  cols: 100, rows: 30,
  props: {
    uiState: { kind: "IDLE" }, value: "hello world", cursor: 5, themeName: "purple", mode: "auto-edit", model: "gpt-5.4",
    reasoningLevel: "high", showContext: true, tokensUsed: 1200, modelSpec: spec(128000), activeProviderId: "openai",
    history: ["git status"], queueCount: 0,
  } as Record<string, unknown>,
};

interface Case {
  name: string;
  cols?: number;
  rows?: number;
  base?: Record<string, unknown>;
  patch: Record<string, unknown>;
}
const ERROR = { uiState: { kind: "ERROR", turnId: 3, message: "Boom" } };
const AWAIT = { uiState: { kind: "AWAITING_USER_ACTION", turnId: 2, question: "Need Redis?" } };
const CASES: Case[] = [
  { name: "value", patch: { value: "hello there", cursor: 11 } },
  { name: "cursor", patch: { cursor: 2 } },
  { name: "uiState kind", patch: { uiState: { kind: "ERROR", turnId: 3, message: "Boom" } } },
  { name: "uiState turnId (error)", base: ERROR, patch: { uiState: { kind: "ERROR", turnId: 9, message: "Boom" } } },
  { name: "uiState message (error)", base: ERROR, patch: { uiState: { kind: "ERROR", turnId: 3, message: "A different failure" } } },
  { name: "uiState question (awaiting)", base: AWAIT, patch: { uiState: { kind: "AWAITING_USER_ACTION", turnId: 2, question: "Other?" } } },
  { name: "uiState shell id", base: { uiState: { kind: "SHELL_RUNNING", shellId: 1 } }, patch: { uiState: { kind: "SHELL_RUNNING", shellId: 2 } } },
  { name: "uiState responding to thinking", base: { uiState: { kind: "RESPONDING", turnId: 1 } }, patch: { uiState: { kind: "THINKING", turnId: 1 } } },
  { name: "mode", patch: { mode: "suggest" } },
  { name: "model", patch: { model: "gpt-5.5" } },
  { name: "footerModelDisplay", patch: { footerModelDisplay: "OpenAI Codex CLI / gpt-5.4 (High)" } },
  { name: "reasoningLevel", patch: { reasoningLevel: "low" } },
  { name: "showContext", patch: { showContext: false } },
  { name: "contextDisplay", patch: { contextDisplay: "12K / 128K" } },
  { name: "planMode", patch: { planMode: true } },
  { name: "showBusyLoader", base: { uiState: { kind: "RESPONDING", turnId: 1 } }, patch: { showBusyLoader: false } },
  { name: "interruptHint", patch: { interruptHint: "confirm-exit" } },
  { name: "tokensUsed", patch: { tokensUsed: 64000 } },
  { name: "modelSpec status", patch: { modelSpec: spec(null) } },
  { name: "modelSpec contextWindow", patch: { modelSpec: spec(200000) } },
  { name: "modelSpec isEstimated", base: { modelSpec: spec(128000, { isEstimated: false }), tokensUsed: 64000 }, patch: { modelSpec: spec(128000, { isEstimated: true }) } },
  { name: "modelSpec maxOutputTokens", patch: { modelSpec: { ...spec(128000), maxOutputTokens: 5 } } },
  { name: "themeName", patch: { themeName: "ocean" } },
  { name: "width", patch: { width: 60 } },
  { name: "queueCount", patch: { queueCount: 3 } },
  { name: "queuePaused", base: { queueCount: 3 }, patch: { queuePaused: true } },
  { name: "history", patch: { history: ["other"] } },
  { name: "activeProviderId", base: { uiState: { kind: "THINKING", turnId: 1 } }, patch: { activeProviderId: "google" } },
  { name: "externalCliStatus", base: { uiState: { kind: "THINKING", turnId: 1 }, activeProviderId: "google" }, patch: { externalCliStatus: "ready" } },
  { name: "permissionPending", patch: { permissionPending: true } },
  { name: "inputEnabled", patch: { inputEnabled: false } },
  { name: "workspaceRoot", base: { value: "@s", cursor: 2 }, patch: { workspaceRoot: "/nonexistent-root-for-composer-memo" } },
];

function snapshot(cols: number, rows: number) {
  return layoutModule.createLayoutSnapshot(cols, rows);
}

function element(cols: number, rows: number, props: Record<string, unknown>) {
  const { uiState, ...rest } = props;
  void uiState;
  return h(themeModule.ThemeProvider, { theme: "dark" },
    h(composerModule.MemoizedBottomComposer, {
      layout: snapshot(cols, rows), width: layoutModule.getContentWidth(cols), ...props, ...CALLBACKS, ...(rest ? {} : {}),
    }));
}

async function frameOf(cols: number, rows: number, first: Record<string, unknown>, second: Record<string, unknown> | null) {
  const terminal = terminalModule.createTestTerminal(element(cols, rows, first), { columns: cols, rows });
  await flush(terminal);
  if (second) {
    terminal.instance.rerender(element(cols, rows, second));
    await flush(terminal);
  }
  const frame = terminal.lastFrame();
  await terminal.dispose();
  return frame;
}

const cases: unknown[] = [];
const stale: string[] = [];
for (const item of CASES) {
  const cols = item.cols ?? BASE.cols;
  const rows = item.rows ?? BASE.rows;
  const before = { ...BASE.props, ...(item.base ?? {}) };
  const after = { ...before, ...item.patch };
  const memo = await frameOf(cols, rows, before, after);
  const fresh = await frameOf(cols, rows, after, null);
  if (memo !== fresh) stale.push(item.name);
  cases.push({ name: item.name, cols, rows, before, after, memo, fresh });
}
console.log("composer_memo: stale when re-rendered through the memo:", stale);
void THEMES;
writeGolden("ui", "composer_memo.json", { runtime: runtimeInfo(), stale, cases });
process.exit(0);

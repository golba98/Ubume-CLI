/**
 * Shared helpers for every panel's parity scripts: the reference's React and Ink, the
 * layout context values AppShell hands a panel at a given terminal size, and a live Ink
 * terminal (the reference's own test terminal) for components that need input and focus.
 */
import { isolate, oracle } from "../lib.ts";

isolate();
process.env.FORCE_COLOR = "3";
delete process.env.DEV;
delete process.env.UBUME_DEBUG_LAYOUT;

// biome-ignore lint/suspicious/noExplicitAny: reference modules are untyped here.
type Any = any;

export const React: Any = (await import(oracle("node_modules/react/index.js"))).default;
const chalk: Any = (await import(oracle("node_modules/chalk/source/index.js"))).default;
chalk.level = 3;
export const ink: Any = await import(oracle("node_modules/ink/build/index.js"));
const terminalModule: Any = await import(oracle("src/test/terminal.tsx"));
export const layoutModule: Any = await import(oracle("src/ui/layout.ts"));
const themeModule: Any = await import(oracle("src/ui/theme.tsx"));
const appShellModule: Any = await import(oracle("src/ui/chrome/AppShell.tsx"));
const composerModel: Any = await import(oracle("src/ui/chrome/composer/composerModel.ts"));

export const h = React.createElement;
export const THEMES: string[] = Object.keys(themeModule.THEMES);

/** The terminal sizes every component is drawn at, with both sides of each layout boundary. */
export const SIZES: [number, number][] = [
  [100, 22], [80, 24], [120, 40], [60, 20], [40, 12], [200, 60], [20, 8],
  [100, 30], [101, 30], [139, 30], [140, 30], [140, 24], [140, 25], [140, 29], [120, 24], [120, 25],
  [120, 29], [120, 30],
];

export interface PanelContexts {
  cols: number;
  rows: number;
  contentWidth: number;
  panelAvailableRows: number;
  activePanelLayout: { width: number; height: number; availableRows: number; availableCols: number };
  panelLayout: { mode: string; availableRows: number; availableCols: number };
}

/**
 * The three layout context values AppShell gives the panel on `screen` for a terminal of
 * `cols` x `rows`, read by rendering the real AppShell around a probe panel.
 */
export function panelContexts(cols: number, rows: number, screen: string, permissionPending: boolean): PanelContexts {
  const viewport = layoutModule.createTerminalViewport(cols, rows);
  const composerRows = composerModel.measureBottomComposerRows({
    permissionPending,
    layout: viewport,
    width: layoutModule.getContentWidth(cols),
    uiState: { kind: "IDLE" },
    value: "",
    cursor: 0,
  });
  let seen: Any = null;
  const Probe = () => {
    seen = {
      panelAvailableRows: React.useContext(layoutModule.PanelAvailableRowsContext),
      activePanelLayout: React.useContext(layoutModule.ActivePanelLayoutContext),
      panelLayout: React.useContext(layoutModule.PanelLayoutContext),
    };
    return null;
  };
  ink.renderToString(
    h(themeModule.ThemeProvider, { theme: "dark" },
      h(appShellModule.AppShell, {
        layout: viewport,
        screen,
        authState: "authenticated",
        workspaceLabel: "fixture",
        staticEvents: [],
        activeEvents: [],
        uiState: permissionPending ? { kind: "THINKING", turnId: 1 } : { kind: "IDLE" },
        panel: h(Probe),
        composer: h(ink.Text, null, "composer"),
        composerRows,
      })),
    { columns: cols },
  );
  if (!seen) throw new Error(`AppShell rendered no panel at ${cols}x${rows}`);
  return { cols, rows, contentWidth: viewport.contentWidth, ...seen };
}

/** Wraps `element` in the theme and the three layout providers. */
export function withContexts(theme: string, contexts: PanelContexts | null, element: Any): Any {
  let wrapped = element;
  if (contexts) {
    wrapped = h(layoutModule.PanelAvailableRowsContext.Provider, { value: contexts.panelAvailableRows },
      h(layoutModule.ActivePanelLayoutContext.Provider, { value: contexts.activePanelLayout },
        h(layoutModule.PanelLayoutContext.Provider, { value: contexts.panelLayout }, wrapped)));
  }
  return h(themeModule.ThemeProvider, { theme }, wrapped);
}

const tick = () => new Promise((resolve) => setTimeout(resolve, 0));
export const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

/** A live Ink instance in the reference's test terminal. */
export async function mount(element: Any, columns: number, rows: number) {
  const terminal = terminalModule.createTestTerminal(element, { columns, rows });
  await settle(terminal);
  return terminal;
}

/** Lets effects, focus and timers of zero length run, then waits for Ink's frame. */
export async function settle(terminal: Any, ms = 0) {
  if (ms > 0) await sleep(ms);
  for (let i = 0; i < 3; i++) await tick();
  await terminal.instance.waitUntilRenderFlush();
}

/** Hostile text fragments: wide, combining, emoji, controls, CRLF, long runs. */
export const FRAGMENTS: string[] = [
  "hello", "", " ", "a", "Allow once", "rm -rf /tmp/x", "path with spaces/file name.txt",
  "雪", "日本語のテキスト", "한국어", "ｆｕｌｌｗｉｄｔｈ", "😀", "👩🏽‍💻", "🇯🇵", "é", "é", "ǟ",
  "zero​width", "\t", "\r\n", "\n", "\r", "\x1b[31mred\x1b[0m", "\x00", "\x07", "\x7f", "\u0085", "\u009b",
  "x".repeat(200), "word ".repeat(40), "–—…", "a,b;c:d", "(14:15)", "·", "█░",
];

/** A random string from `FRAGMENTS`, joined from one to `max` pieces. */
export function hostile(random: () => number, max = 4): string {
  const count = 1 + Math.floor(random() * max);
  let text = "";
  for (let i = 0; i < count; i++) text += FRAGMENTS[Math.floor(random() * FRAGMENTS.length)];
  return text;
}

/** One input step: a raw chunk written to stdin (or nothing), then a wait in milliseconds. */
export interface Step {
  write?: string;
  wait?: number;
  /** Re-renders with new props (and terminal size) before the write; `props` is recorded. */
  rerender?: { element: Any; columns: number; rows: number; props: unknown };
}

export interface StepFrame {
  rerender?: unknown;
  write: string | null;
  wait: number;
  frame: string;
  calls: unknown[];
}

/**
 * Mounts `element` in the reference's test terminal, records the settled frame, then plays
 * `steps`, recording the frame and the callbacks `log` received after each one.
 */
export async function drive(element: Any, columns: number, rows: number, steps: Step[], log: unknown[]) {
  const terminal = await mount(element, columns, rows);
  await settle(terminal, 5);
  const initial = { frame: terminal.lastFrame(), calls: log.splice(0) };
  const frames: StepFrame[] = [];
  for (const step of steps) {
    if (step.rerender) {
      terminal.stdout.columns = step.rerender.columns;
      terminal.stdout.rows = step.rerender.rows;
      terminal.instance.rerender(step.rerender.element);
      await settle(terminal, 5);
    }
    if (step.write !== undefined) terminal.stdin.write(step.write);
    await settle(terminal, step.wait ?? 0);
    frames.push({
      ...(step.rerender ? { rerender: step.rerender.props } : {}),
      write: step.write ?? null, wait: step.wait ?? 0, frame: terminal.lastFrame(), calls: log.splice(0),
    });
  }
  await terminal.dispose();
  return { initial, frames };
}

/** Theme for case `index`, cycling through all eight. */
export const themeFor = (index: number) => THEMES[index % THEMES.length];

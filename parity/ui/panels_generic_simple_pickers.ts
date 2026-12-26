/**
 * Goldens for the mode and theme pickers of `SimplePickers.tsx`: rendered by the reference's Ink
 * inside the layout contexts AppShell gives their screens, for every current mode and theme (and
 * unknown ones), plan mode on and off; every theme and the terminal sizes on both sides of each
 * layout boundary; and key sequences, several keys in one chunk among them, with the frame and
 * the callbacks after each step.
 *
 * The reasoning picker and the budget editor are Ubume's own since the redesign: they offer
 * Default. What their keys do is in `snapshots/ui/reasoning_picker`.
 */
import { drive, h, panelContexts, SIZES, type Step, THEMES, themeFor, withContexts } from "./panel_lib.ts";
import { oracle, runtimeInfo, writeGolden } from "../lib.ts";

const { ModePicker, ThemePicker } = await import(oracle("src/ui/panels/SimplePickers.tsx"));
const settings = await import(oracle("src/config/settings.ts"));

type Props = Record<string, unknown>;
interface Shape { picker: "mode" | "theme"; name: string; props: Props }

const SHAPES: Shape[] = [
  ...settings.AVAILABLE_MODES.map((mode: { key: string }) => ({ picker: "mode" as const, name: `mode-${mode.key}`, props: { currentMode: mode.key } })),
  { picker: "mode", name: "mode-plan", props: { currentMode: "full-auto", planMode: true } },
  { picker: "mode", name: "mode-unknown", props: { currentMode: "weird", planMode: false } },
  ...settings.AVAILABLE_THEMES.map((theme: { id: string }) => ({ picker: "theme" as const, name: `theme-${theme.id}`, props: { currentTheme: theme.id } })),
  { picker: "theme", name: "theme-unknown", props: { currentTheme: "solarized" } },
];

const DOWN = "\x1b[B", UP = "\x1b[A", END = "\x1b[F", ESC = "\x1b";
const LIST: Step[] = [
  { write: DOWN }, { write: DOWN }, { write: "j" }, { write: UP }, { write: END }, { write: DOWN + DOWN }, { write: "k\r" },
  { write: "\r" }, { write: ESC, wait: 60 }, { write: DOWN }, { write: "\t" }, { write: UP }, { write: "r" }, { write: "\r" },
];

function element(shape: Shape, theme: string, contexts: unknown, log: unknown[]) {
  const callbacks = {
    onSelect: (value: string) => log.push(`select:${value}`),
    onCancel: () => log.push("cancel"),
  };
  const component = shape.picker === "mode" ? ModePicker : ThemePicker;
  const extra = shape.picker === "theme" ? { onHighlight: (value: string) => log.push(`highlight:${value}`) } : {};
  return withContexts(theme, contexts as never, h(component, { ...shape.props, ...callbacks, ...extra }));
}

const SCREENS = { mode: "mode-picker", theme: "theme-picker" };
const cases: unknown[] = [];
let index = 0;
async function record(shape: Shape, theme: string, cols: number, rows: number, steps: Step[]) {
  const contexts = panelContexts(cols, rows, SCREENS[shape.picker], false);
  const log: unknown[] = [];
  const result = await drive(element(shape, theme, contexts, log), contexts.contentWidth, rows, steps, log);
  cases.push({ picker: shape.picker, name: shape.name, theme, cols, rows, columns: contexts.contentWidth, panelLayout: contexts.panelLayout, props: shape.props, ...result });
  index++;
}

const everySize = new Set(["mode-auto-edit", "theme-ocean"]);
for (const shape of SHAPES) {
  if (everySize.has(shape.name)) {
    for (const [cols, rows] of SIZES) {
      const interactive = (cols === 40 && rows === 12) || (cols === 20 && rows === 8);
      await record(shape, themeFor(index), cols, rows, interactive ? LIST : []);
    }
  }
  await record(shape, themeFor(index), 100, 22, LIST);
}
for (const theme of THEMES) {
  await record(SHAPES.find((shape) => shape.name === "theme-dark")!, theme, 100, 22, LIST.slice(0, 3));
}

writeGolden("ui", "panels_generic_simple_pickers.json", { runtime: runtimeInfo(), cases });
process.exit(0);

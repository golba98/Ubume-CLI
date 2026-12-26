/**
 * Goldens for `SimplePickers.tsx` and `ReasoningBudgetPicker.tsx`: the real mode, theme and
 * reasoning pickers rendered by the reference's Ink inside the layout contexts AppShell gives
 * their screens, for every current mode and theme (and unknown ones), plan mode on and off,
 * reasoning level lists with and without the current or suggested level, source labels, and
 * budget controls with and without auto and off; every theme and the terminal sizes on both
 * sides of each layout boundary; and key sequences, several keys in one chunk among them,
 * with the frame and the callbacks after each step.
 */
import { drive, h, panelContexts, SIZES, type Step, THEMES, themeFor, withContexts } from "./panel_lib.ts";
import { oracle, runtimeInfo, writeGolden } from "../lib.ts";

const { ModePicker, ThemePicker, ReasoningPicker } = await import(oracle("src/ui/panels/SimplePickers.tsx"));
const { ReasoningBudgetPicker } = await import(oracle("src/ui/panels/ReasoningBudgetPicker.tsx"));
const settings = await import(oracle("src/config/settings.ts"));

type Props = Record<string, unknown>;
interface Shape { picker: "mode" | "theme" | "reasoning" | "budget"; name: string; props: Props }

const levels = (...ids: string[]) => ids.map((id) => ({ id, label: settings.formatReasoningLabel(id), description: `About ${id}` }));
const codexLevels = levels("minimal", "low", "medium", "high");
const budget = (min: number, max: number, def: number, auto: boolean, canDisable: boolean) =>
  ({ kind: "budget", min, max, default: def, auto, canDisable });

const SHAPES: Shape[] = [
  ...settings.AVAILABLE_MODES.map((mode: { key: string }) => ({ picker: "mode" as const, name: `mode-${mode.key}`, props: { currentMode: mode.key } })),
  { picker: "mode", name: "mode-plan", props: { currentMode: "full-auto", planMode: true } },
  { picker: "mode", name: "mode-unknown", props: { currentMode: "weird", planMode: false } },
  ...settings.AVAILABLE_THEMES.map((theme: { id: string }) => ({ picker: "theme" as const, name: `theme-${theme.id}`, props: { currentTheme: theme.id } })),
  { picker: "theme", name: "theme-unknown", props: { currentTheme: "solarized" } },
  { picker: "reasoning", name: "levels-current", props: { currentReasoning: "high", currentModel: "gpt-5.1-codex", reasoningLevels: codexLevels, defaultReasoning: "medium", sourceLabel: "live catalog" } },
  { picker: "reasoning", name: "levels-suggested", props: { currentReasoning: "xhigh", currentModel: "gpt-5", reasoningLevels: codexLevels, defaultReasoning: "low", sourceLabel: null } },
  { picker: "reasoning", name: "levels-detected", props: { currentReasoning: "none", currentModel: "o3", reasoningLevels: levels("low", "high"), defaultReasoning: null, sourceLabel: "" } },
  { picker: "reasoning", name: "levels-empty-default", props: { currentReasoning: "none", currentModel: "o3", reasoningLevels: levels("low", "high"), defaultReasoning: "", sourceLabel: "cached" } },
  { picker: "reasoning", name: "levels-unlisted-default", props: { currentReasoning: "none", currentModel: "model with a long name ".repeat(3), reasoningLevels: levels("low", "high", "x_high-plus"), defaultReasoning: "ultra-think", sourceLabel: "source ".repeat(12) } },
  { picker: "reasoning", name: "levels-control", props: { control: { kind: "levels", levels: codexLevels, default: "medium", transport: "parameter" }, currentReasoning: "low", currentModel: "gpt-5", reasoningLevels: codexLevels, defaultReasoning: "medium" } },
  { picker: "reasoning", name: "levels-none", props: { currentReasoning: "", currentModel: "", reasoningLevels: [], defaultReasoning: null } },
  { picker: "budget", name: "budget-full", props: { control: budget(1024, 32768, -1, true, true), currentReasoning: "budget:4096", currentModel: "claude", reasoningLevels: [], defaultReasoning: null } },
  { picker: "budget", name: "budget-auto-default", props: { control: budget(1024, 32768, -1, true, false), currentReasoning: "high", currentModel: "claude", reasoningLevels: [], defaultReasoning: null } },
  { picker: "budget", name: "budget-plain", props: { control: budget(128, 24576, 8192, false, false), currentReasoning: "budget:99999", currentModel: "gemini", reasoningLevels: [], defaultReasoning: null } },
  { picker: "budget", name: "budget-off", props: { control: budget(512, 2048, 1024, false, true), currentReasoning: "budget:0", currentModel: "gemini", reasoningLevels: [], defaultReasoning: null } },
  { picker: "budget", name: "budget-auto-value", props: { control: budget(1, 100000000, 5, true, true), currentReasoning: "auto", currentModel: "x", reasoningLevels: [], defaultReasoning: null } },
];

const DOWN = "\x1b[B", UP = "\x1b[A", LEFT = "\x1b[D", RIGHT = "\x1b[C", END = "\x1b[F", ESC = "\x1b", BS = "\x7f", DEL = "\x1b[3~";
const LIST: Step[] = [
  { write: DOWN }, { write: DOWN }, { write: "j" }, { write: UP }, { write: END }, { write: DOWN + DOWN }, { write: "k\r" },
  { write: "\r" }, { write: ESC, wait: 60 }, { write: DOWN }, { write: "\t" }, { write: UP }, { write: "r" }, { write: "\r" },
];
const BUDGET: Step[] = [
  { write: "2" }, { write: "0" }, { write: "48" }, { write: "\r" }, { write: BS }, { write: BS + BS }, { write: DEL }, { write: "\r" },
  { write: "123456789" }, { write: "\r" }, { write: LEFT }, { write: LEFT + LEFT }, { write: RIGHT }, { write: UP + "5" }, { write: DOWN },
  { write: "a" }, { write: "\r" }, { write: "D" }, { write: "\r" }, { write: "A" }, { write: "d" + "\r" }, { write: "\x01" }, { write: "\x1bd" },
  { write: "x" }, { write: "1a" }, { write: "\x1b[200~4096\x1b[201~" }, { write: "\r" }, { write: "7" + ESC, wait: 60 }, { write: "8" },
  { write: "\r" }, { write: "\x1b[Z" }, { write: "9" }, { write: "\r" },
];

function element(shape: Shape, theme: string, contexts: unknown, log: unknown[]) {
  const callbacks = {
    onSelect: (value: string) => log.push(`select:${value}`),
    onCancel: () => log.push("cancel"),
  };
  const component = shape.picker === "mode" ? ModePicker : shape.picker === "theme" ? ThemePicker : ReasoningPicker;
  const extra = shape.picker === "theme" ? { onHighlight: (value: string) => log.push(`highlight:${value}`) } : {};
  return withContexts(theme, contexts as never, h(component, { ...shape.props, ...callbacks, ...extra }));
}

const SCREENS = { mode: "mode-picker", theme: "theme-picker", reasoning: "reasoning-picker", budget: "reasoning-picker" };
const cases: unknown[] = [];
let index = 0;
async function record(shape: Shape, theme: string, cols: number, rows: number, steps: Step[]) {
  const contexts = panelContexts(cols, rows, SCREENS[shape.picker], false);
  const log: unknown[] = [];
  const result = await drive(element(shape, theme, contexts, log), contexts.contentWidth, rows, steps, log);
  cases.push({ picker: shape.picker, name: shape.name, theme, cols, rows, columns: contexts.contentWidth, panelLayout: contexts.panelLayout, props: shape.props, ...result });
  index++;
}

const everySize = new Set(["mode-auto-edit", "theme-ocean", "levels-unlisted-default", "budget-full"]);
for (const shape of SHAPES) {
  const steps = shape.picker === "budget" ? BUDGET : LIST;
  if (everySize.has(shape.name)) {
    for (const [cols, rows] of SIZES) {
      const interactive = (cols === 40 && rows === 12) || (cols === 20 && rows === 8);
      await record(shape, themeFor(index), cols, rows, interactive ? steps : []);
    }
  }
  await record(shape, themeFor(index), 100, 22, steps);
}
for (const theme of THEMES) {
  await record(SHAPES.find((shape) => shape.name === "theme-dark")!, theme, 100, 22, LIST.slice(0, 3));
  await record(SHAPES.find((shape) => shape.name === "budget-full")!, theme, 100, 22, BUDGET.slice(0, 4));
}

// The budget editor on its own, with values the reasoning picker never passes it.
const direct: unknown[] = [];
for (const [value, control] of [
  ["budget:00000000", budget(1024, 4096, 2048, false, true)],
  ["budget:", budget(1024, 4096, 2048, true, false)],
  ["auto", budget(1024, 4096, -1, false, false)],
  ["budget:1500", budget(1000, 2000, 1500, false, false)],
] as [string, Props][]) {
  const contexts = panelContexts(100, 22, "reasoning-picker", false);
  const log: unknown[] = [];
  const el = withContexts(themeFor(index++), contexts, h(ReasoningBudgetPicker, {
    control, value, onSelect: (selected: string) => log.push(`select:${selected}`), onCancel: () => log.push("cancel"),
  }));
  const result = await drive(el, contexts.contentWidth, 22, BUDGET, log);
  direct.push({ value, control, columns: contexts.contentWidth, ...result });
}

writeGolden("ui", "panels_generic_simple_pickers.json", { runtime: runtimeInfo(), cases, direct });
process.exit(0);

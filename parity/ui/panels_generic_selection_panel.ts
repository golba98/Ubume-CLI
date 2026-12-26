/**
 * Goldens for `SelectionPanel.tsx`: the real component rendered by the reference's Ink inside
 * the layout contexts AppShell gives a picker, for list shapes (themes, modes, long lists,
 * wide and hostile labels, one item, none), every theme and the terminal sizes on both sides
 * of each layout boundary; tiny explicit layouts (1 to 4 rows, narrow columns) and no layout
 * at all; and key sequences, several keys in one chunk among them, with the frame and the
 * callbacks after each step, plus re-renders with fewer or more items and other layouts.
 */
import {
  drive, FRAGMENTS, h, hostile, panelContexts, SIZES, type Step, THEMES, themeFor, withContexts,
} from "./panel_lib.ts";
import { oracle, rng, runtimeInfo, writeGolden } from "../lib.ts";

const { SelectionPanel } = await import(oracle("src/ui/panels/SelectionPanel.tsx"));
const settings = await import(oracle("src/config/settings.ts"));

const random = rng(0x5e1ec7);

interface Item { label: string; value: string }
interface Props {
  title: string;
  subtitle: string;
  items: Item[];
  initialValue?: string;
  replay: boolean;
}

const themeItems: Item[] = settings.AVAILABLE_THEMES.map((theme: { id: string; label: string }) => ({ label: theme.label, value: theme.id }));
const modeItems: Item[] = [
  { label: "Plan", value: "plan" },
  ...settings.AVAILABLE_MODES.map((mode: { key: string; label: string }) => ({ label: mode.key === "auto-edit" ? `${mode.label}  ✓` : mode.label, value: mode.key })),
];
const longItems: Item[] = Array.from({ length: 40 }, (_, i) => ({ label: `Option ${i + 1}: ${"detail ".repeat(i % 7)}`, value: `opt-${i}` }));
const wideItems: Item[] = [
  { label: "日本語のテキスト 選択肢", value: "ja" },
  { label: "한국어 옵션 😀 with emoji", value: "ko" },
  { label: "👩🏽‍💻 developer 🇯🇵 flags", value: "dev" },
  { label: "ｆｕｌｌｗｉｄｔｈ ｌａｂｅｌ ".repeat(4), value: "full" },
  { label: "x".repeat(260), value: "long" },
  { label: "", value: "empty" },
  { label: "é combining ǟ", value: "comb" },
];
const hostileItems: Item[] = Array.from({ length: 14 }, (_, i) => ({ label: hostile(random, 4), value: `h${i}` }));
const fragmentItems: Item[] = FRAGMENTS.map((label, i) => ({ label, value: `f${i}` }));

const SHAPES: [string, Props][] = [
  ["themes", { title: "Select visual theme", subtitle: "Use arrow keys and Enter to switch. Esc closes the panel.", items: themeItems, initialValue: "ocean", replay: false }],
  ["modes", { title: "Select mode", subtitle: "Plan inspects without changing files; execution modes control implementation access.", items: modeItems, replay: false }],
  ["long", { title: "Pick an option", subtitle: "A long list", items: longItems, initialValue: "opt-33", replay: true }],
  ["wide", { title: "幅の広いタイトル 😀 wide title", subtitle: "サブタイトル " + "s".repeat(80), items: wideItems, initialValue: "full", replay: false }],
  ["hostile", { title: hostile(random, 3), subtitle: hostile(random, 3), items: hostileItems, initialValue: "h5", replay: true }],
  ["fragments", { title: "Fragments", subtitle: "every hostile fragment", items: fragmentItems, initialValue: "f20", replay: false }],
  ["one", { title: "Only one", subtitle: "single", items: [{ label: "The only item", value: "only" }], replay: false }],
  ["empty", { title: "Nothing here", subtitle: "no items at all", items: [], initialValue: "missing", replay: true }],
  ["unknown-initial", { title: "Unknown initial", subtitle: "falls back to the first", items: themeItems, initialValue: "nope", replay: false }],
];

const DOWN = "\x1b[B", UP = "\x1b[A", PGDN = "\x1b[6~", PGUP = "\x1b[5~", HOME = "\x1b[H", END = "\x1b[F", ESC = "\x1b";
const NAVIGATE: Step[] = [
  { write: DOWN }, { write: DOWN }, { write: "j" }, { write: UP }, { write: "k" }, { write: PGDN }, { write: PGDN },
  { write: PGUP }, { write: END }, { write: DOWN }, { write: HOME }, { write: UP }, { write: "\x1bOB" }, { write: "\x1b[1~" },
  { write: "\x1b[4~" }, { write: "\x1bOH" }, { write: "x" }, { write: "J" }, { write: "r" }, { write: "\r" },
];
const BURSTS: Step[] = [
  { write: DOWN + DOWN }, { write: "jjj" }, { write: DOWN + "\r" }, { write: END + "\r" }, { write: PGDN + PGDN + UP },
  { write: "k\r" }, { write: "r\r" }, { write: HOME + DOWN + "\r" }, { write: "\x1b[B\x1b[B\x1b[B\x1b[B" },
];
const ESCAPES: Step[] = [
  { write: DOWN }, { write: ESC, wait: 60 }, { write: DOWN }, { write: "\r" }, { write: "\t" }, { write: DOWN },
  { write: "\x1b[27u" }, { write: DOWN }, { write: DOWN + ESC, wait: 60 }, { write: "\x1b[Z" }, { write: "\r" },
];

function element(theme: string, contexts: unknown, props: Props, log: unknown[]) {
  return withContexts(theme, contexts as never, h(SelectionPanel, {
    focusId: "selection-panel-test",
    title: props.title,
    subtitle: props.subtitle,
    items: props.items,
    initialValue: props.initialValue,
    onSelect: (value: string) => log.push(`select:${value}`),
    onHighlight: (value: string) => log.push(`highlight:${value}`),
    onCancel: () => log.push("cancel"),
    ...(props.replay ? { onReplay: () => log.push("replay") } : {}),
  }));
}

type Layout = { mode: string; availableRows: number; availableCols: number } | null;
const cases: unknown[] = [];
let index = 0;
/**
 * Records one case. `layout` "shell" uses the contexts AppShell gives at `cols` x `rows`; an
 * object is an explicit panel layout; null renders outside any layout.
 */
async function record(name: string, props: Props, theme: string, cols: number, rows: number, layout: "shell" | Layout, steps: Step[]) {
  const contexts = layout === "shell"
    ? panelContexts(cols, rows, "theme-picker", false)
    : layout
      ? { panelAvailableRows: layout.availableRows, activePanelLayout: null, panelLayout: layout, contentWidth: cols }
      : null;
  const columns = contexts?.contentWidth ?? cols;
  const log: unknown[] = [];
  const result = await drive(element(theme, contexts, props, log), columns, rows, steps, log);
  cases.push({ name, theme, cols, rows, columns, panelLayout: contexts?.panelLayout ?? null, props, ...result });
  index++;
}

for (const [name, props] of SHAPES) {
  for (const [cols, rows] of SIZES) {
    const interactive = (cols === 100 && rows === 22) || (cols === 40 && rows === 12) || (cols === 20 && rows === 8);
    await record(name, props, themeFor(index), cols, rows, "shell", interactive ? NAVIGATE : []);
  }
  await record(name, props, themeFor(index), 80, 24, null, NAVIGATE);
  await record(name, props, themeFor(index), 100, 22, "shell", BURSTS);
  await record(name, props, themeFor(index), 100, 22, "shell", ESCAPES);
}
for (const theme of THEMES) {
  await record("themes", SHAPES[0]![1], theme, 100, 22, "shell", NAVIGATE.slice(0, 4));
  await record("long", SHAPES[2]![1], theme, 60, 20, "shell", NAVIGATE.slice(0, 4));
}
// Explicit layouts: the chrome disappears below three rows; very narrow columns.
for (const availableRows of [1, 2, 3, 4, 5, 7]) {
  for (const availableCols of [1, 2, 3, 5, 12, 69, 71, 72]) {
    const layout = { mode: "compact", availableRows, availableCols };
    const props = SHAPES[(availableRows + availableCols) % SHAPES.length]![1];
    await record(`layout-${availableRows}x${availableCols}`, props, themeFor(index), Math.max(availableCols + 4, 10), 24, layout,
      availableRows <= 3 && availableCols >= 12 ? NAVIGATE.slice(0, 10) : []);
  }
}

// Re-renders: the list shrinks (the selection is kept inside it), grows, empties, and the
// layout changes under a scrolled list.
const shrink = (items: Item[]): Props => ({ ...SHAPES[2]![1], items });
const resizeSteps = (theme: string, log: unknown[]): Step[] => {
  const contextsAt = (cols: number, rows: number) => panelContexts(cols, rows, "theme-picker", false);
  const at = (props: Props, cols: number, rows: number) => {
    const contexts = contextsAt(cols, rows);
    return { element: element(theme, contexts, props, log), columns: contexts.contentWidth, rows, props: { props, cols, rows, panelLayout: contexts.panelLayout } };
  };
  return [
    { write: END }, { write: UP },
    { rerender: at(shrink(longItems.slice(0, 12)), 100, 22) }, { write: PGUP },
    { rerender: at(shrink(longItems.slice(0, 3)), 100, 22) }, { write: DOWN },
    { rerender: at(shrink(longItems), 100, 22) }, { write: PGDN },
    { rerender: at(shrink(longItems), 40, 12) }, { write: UP },
    { rerender: at(shrink(longItems), 20, 8) }, { write: DOWN + DOWN },
    { rerender: at(shrink(longItems), 200, 60) }, { write: END },
    { rerender: at(shrink([]), 100, 22) }, { write: DOWN }, { write: "\r" },
    { rerender: at(shrink(longItems.slice(5, 9)), 100, 22) }, { write: "\r" },
  ];
};
const reruns: unknown[] = [];
for (const theme of THEMES.slice(0, 3)) {
  const contexts = panelContexts(100, 22, "theme-picker", false);
  const log: unknown[] = [];
  const steps = resizeSteps(theme, log);
  const result = await drive(element(theme, contexts, SHAPES[2]![1], log), contexts.contentWidth, 22, steps, log);
  reruns.push({ theme, cols: 100, rows: 22, columns: contexts.contentWidth, panelLayout: contexts.panelLayout, props: SHAPES[2]![1], ...result });
}

writeGolden("ui", "panels_generic_selection_panel.json", { runtime: runtimeInfo(), cases, reruns });
process.exit(0);

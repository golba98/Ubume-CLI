/**
 * Goldens for `PreferencesPanel.tsx`: the real component rendered by the reference's Ink
 * inside the layout contexts AppShell gives the preferences screen, for entry lists (the
 * app's, the reference tests', explicit and implicit sections, many entries over several
 * sections, long, wide and hostile labels, values and sections, one entry, none), every theme
 * and the terminal sizes on both sides of each layout boundary; tiny explicit layouts and no
 * layout at all; and key sequences, several keys in one chunk among them, with the frame and
 * the callbacks after each step, plus re-renders with changed values, fewer entries and
 * other layouts.
 */
import { drive, h, hostile, panelContexts, SIZES, type Step, THEMES, themeFor, withContexts } from "./panel_lib.ts";
import { oracle, rng, runtimeInfo, writeGolden } from "../lib.ts";

const { PreferencesPanel } = await import(oracle("src/ui/panels/PreferencesPanel.tsx"));

const random = rng(0x9e4f);

interface Entry { id: string; label: string; value: string; section?: string; target: string }
const TARGETS = ["startup-logo-picker", "startup-animation-picker", "theme-picker", "startup-header-picker", "startup-rendering-picker"];

const testEntries: Entry[] = [
  { id: "startup-logo", label: "Startup Logo", value: "Normal", target: "startup-logo-picker" },
  { id: "startup-animation", label: "Startup Animation", value: "On", target: "startup-animation-picker" },
  { id: "color-theme", label: "Color Theme", value: "Ubume Dark", target: "theme-picker" },
];
const appEntries: Entry[] = [
  { id: "startup-logo", label: "Startup Logo", value: "Minimal", target: "startup-logo-picker" },
  { id: "startup-animation", label: "Startup Animation", value: "Enabled", target: "startup-animation-picker" },
  { id: "color-theme", label: "Color Theme", value: "Ubume Dark", target: "theme-picker" },
  { id: "startup-rendering", label: "Logo Rendering", value: "Auto · Solid blocks (no graphics protocol detected)", target: "startup-rendering-picker" },
  { id: "startup-header", label: "Middle Line", section: "Startup Header", value: "Provider", target: "startup-header-picker" },
];
const explicitSections: Entry[] = [
  { id: "a", label: "Implicit", value: "first", target: "theme-picker" },
  { id: "b", label: "Explicit", value: "second", section: "Appearance", target: "theme-picker" },
  { id: "c", label: "Header", value: "third", section: "Startup Header", target: "startup-header-picker" },
  { id: "d", label: "Back again", value: "fourth", section: "Appearance", target: "startup-logo-picker" },
];
const many: Entry[] = Array.from({ length: 26 }, (_, i) => ({
  id: `entry-${i}`,
  label: `Entry ${i}`,
  value: `value ${i}`,
  section: i < 9 ? undefined : i < 18 ? "Startup Header" : "Behavior",
  target: TARGETS[i % TARGETS.length]!,
}));
const long: Entry[] = [
  { id: "l1", label: "A considerably longer preference label", value: "v".repeat(150), target: "theme-picker" },
  { id: "l2", label: "Short", value: "word ".repeat(30), section: "A section title that is long enough to wrap in narrow panels ".repeat(2), target: "startup-logo-picker" },
  { id: "l3", label: "x".repeat(90), value: "tail", target: "startup-animation-picker" },
];
const wide: Entry[] = [
  { id: "w1", label: "日本語のラベル", value: "値 😀", target: "theme-picker" },
  { id: "w2", label: "👩🏽‍💻 emoji", value: "🇯🇵 flag", section: "한국어 섹션", target: "startup-logo-picker" },
  { id: "w3", label: "ｆｕｌｌｗｉｄｔｈ", value: "é ǟ", section: "한국어 섹션", target: "startup-header-picker" },
];
const hostileEntries: Entry[] = Array.from({ length: 8 }, (_, i) => ({
  id: `h${i}`,
  label: hostile(random, 2),
  value: hostile(random, 3),
  section: i % 3 === 0 ? undefined : hostile(random, 1),
  target: TARGETS[i % TARGETS.length]!,
}));

const SHAPES: [string, Entry[]][] = [
  ["app", appEntries], ["test", testEntries], ["sections", explicitSections], ["many", many], ["long", long],
  ["wide", wide], ["hostile", hostileEntries], ["one", [testEntries[2]!]], ["empty", []],
];

const DOWN = "\x1b[B", UP = "\x1b[A", PGDN = "\x1b[6~", PGUP = "\x1b[5~", HOME = "\x1b[H", END = "\x1b[F", ESC = "\x1b";
const NAVIGATE: Step[] = [
  { write: DOWN }, { write: DOWN }, { write: "j" }, { write: UP }, { write: "k" }, { write: PGDN }, { write: PGDN },
  { write: PGUP }, { write: END }, { write: DOWN }, { write: "\r" }, { write: HOME }, { write: UP }, { write: "\x1bOB" },
  { write: "\x1b[1~" }, { write: "\x1b[4~" }, { write: "\x1bOH" }, { write: "x" }, { write: "J" }, { write: "\r" },
];
const BURSTS: Step[] = [
  { write: DOWN + DOWN }, { write: "jjj" }, { write: DOWN + "\r" }, { write: END + "\r" }, { write: PGUP + PGUP + DOWN },
  { write: "k\r" }, { write: HOME + DOWN + "\r" }, { write: "\x1b[B\x1b[B\x1b[B\x1b[B" }, { write: PGDN + "\r" },
];
const ESCAPES: Step[] = [
  { write: DOWN }, { write: ESC, wait: 60 }, { write: DOWN }, { write: "\r" }, { write: "\t" }, { write: DOWN },
  { write: "\x1b[27u" }, { write: DOWN }, { write: DOWN + ESC, wait: 60 }, { write: "\x1b[Z" }, { write: "\r" },
];

function element(theme: string, contexts: unknown, entries: Entry[], log: unknown[]) {
  return withContexts(theme, contexts as never, h(PreferencesPanel, {
    focusId: "preferences-panel",
    entries,
    onSelect: (entry: Entry) => log.push({ select: entry }),
    onCancel: () => log.push("cancel"),
  }));
}

type Layout = { mode: string; availableRows: number; availableCols: number } | null;
const cases: unknown[] = [];
let index = 0;
/**
 * Records one case. `layout` "shell" uses the contexts AppShell gives at `cols` x `rows`; an
 * object is an explicit panel layout; null renders outside any layout.
 */
async function record(name: string, entries: Entry[], theme: string, cols: number, rows: number, layout: "shell" | Layout, steps: Step[]) {
  const contexts = layout === "shell"
    ? panelContexts(cols, rows, "preferences", false)
    : layout
      ? { panelAvailableRows: layout.availableRows, activePanelLayout: null, panelLayout: layout, contentWidth: cols }
      : null;
  const columns = contexts?.contentWidth ?? cols;
  const log: unknown[] = [];
  const result = await drive(element(theme, contexts, entries, log), columns, rows, steps, log);
  cases.push({ name, theme, cols, rows, columns, panelLayout: contexts?.panelLayout ?? null, entries, ...result });
  index++;
}

for (const [name, entries] of SHAPES) {
  for (const [cols, rows] of SIZES) {
    const interactive = (cols === 100 && rows === 22) || (cols === 40 && rows === 12) || (cols === 20 && rows === 8);
    await record(name, entries, themeFor(index), cols, rows, "shell", interactive ? NAVIGATE : []);
  }
  await record(name, entries, themeFor(index), 80, 24, null, NAVIGATE);
  await record(name, entries, themeFor(index), 100, 22, "shell", BURSTS);
  await record(name, entries, themeFor(index), 100, 22, "shell", ESCAPES);
}
for (const theme of THEMES) await record("app", appEntries, theme, 120, 40, "shell", NAVIGATE.slice(0, 4));
// Explicit layouts: the chrome needs five rows and the sections every entry beside them;
// very narrow columns. The reference test's 5 x 55 layout is among them.
for (const availableRows of [1, 2, 4, 5, 6, 8, 9, 10]) {
  for (const availableCols of [1, 2, 3, 5, 13, 30, 55]) {
    const layout = { mode: "compact", availableRows, availableCols };
    const [name, entries] = availableCols === 55 ? SHAPES[0]! : SHAPES[(availableRows + availableCols) % SHAPES.length]!;
    await record(`layout-${availableRows}x${availableCols}-${name}`, entries, themeFor(index), Math.max(availableCols + 4, 10), 24, layout,
      availableCols >= 13 ? NAVIGATE.slice(0, 11) : []);
  }
}

// Re-renders: values change under the panel (as after a theme change), the list shrinks below
// the selection and grows again, and the layout changes under a scrolled list.
const rerunSteps = (theme: string, log: unknown[]): Step[] => {
  const at = (entries: Entry[], cols: number, rows: number) => {
    const contexts = panelContexts(cols, rows, "preferences", false);
    return { element: element(theme, contexts, entries, log), columns: contexts.contentWidth, rows, props: { entries, cols, rows, panelLayout: contexts.panelLayout } };
  };
  const recolored = many.map((entry, i) => (i === 20 ? { ...entry, value: "changed value" } : entry));
  return [
    { write: END }, { write: UP },
    { rerender: at(recolored, 100, 22) }, { write: PGUP },
    { rerender: at(many.slice(0, 4), 100, 22) }, { write: "\r" }, { write: DOWN },
    { rerender: at(many, 40, 12) }, { write: PGDN },
    { rerender: at(many, 20, 8) }, { write: DOWN + DOWN },
    { rerender: at(many, 200, 60) }, { write: END },
    { rerender: at([], 100, 22) }, { write: DOWN }, { write: "\r" }, { write: END },
    { rerender: at(many.slice(3, 9), 100, 22) }, { write: "\r" }, { write: DOWN }, { write: "\r" },
  ];
};
const reruns: unknown[] = [];
for (const theme of THEMES.slice(0, 3)) {
  const contexts = panelContexts(100, 22, "preferences", false);
  const log: unknown[] = [];
  const steps = rerunSteps(theme, log);
  const result = await drive(element(theme, contexts, many, log), contexts.contentWidth, 22, steps, log);
  reruns.push({ theme, cols: 100, rows: 22, columns: contexts.contentWidth, panelLayout: contexts.panelLayout, entries: many, ...result });
}

writeGolden("ui", "panels_generic_preferences_panel.json", { runtime: runtimeInfo(), cases, reruns });
process.exit(0);

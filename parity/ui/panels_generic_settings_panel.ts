/**
 * Goldens for `SettingsPanel.tsx`: the real component rendered by the reference's Ink at the
 * overlay's width, for the app's user settings and for test forms (custom titles, rows without
 * descriptions, values outside the options or missing, rows without options, an empty form,
 * many and long rows, wide and hostile labels, keys JavaScript reorders), every theme and the
 * terminal sizes on both sides of each layout boundary; and key sequences (row moves past both
 * ends, option cycling with wrap-around, several keys in one chunk, printable input, Enter,
 * Esc and refocusing with Tab) with the frame and the callbacks after each step. A save is
 * recorded as the JSON the reference's `JSON.stringify` writes for the draft.
 */
import { h, hostile, panelContexts, SIZES, type Step, THEMES, themeFor, withContexts } from "./panel_lib.ts";
import { driveFresh } from "./panels_generic_lib.ts";
import { oracle, rng, runtimeInfo, writeGolden } from "../lib.ts";

const { SettingsPanel } = await import(oracle("src/ui/panels/SettingsPanel.tsx"));
const { USER_SETTING_DEFINITIONS } = await import(oracle("src/config/settings.ts"));

const random = rng(0x5e77);

interface Option { value: string; label: string }
interface Definition { key: string; label: string; description?: string; options: Option[] }
interface Props { title?: string; settings: Definition[]; values: Record<string, string> }

const options = (...labels: string[]): Option[] =>
  labels.map((label) => ({ value: label.toLowerCase(), label }));

const TEST_SETTINGS: Definition[] = [
  { key: "directory", label: "Directory", description: "Controls the displayed workspace label.", options: options("Normal", "Simple") },
  { key: "density", label: "Density", description: "Controls how dense the rows feel.", options: options("Cozy", "Compact", "Dense") },
];

const many: Definition[] = Array.from({ length: 30 }, (_, index) => ({
  key: `setting${index}`,
  label: index % 3 === 0 ? `A long setting label number ${index}` : `Setting ${index}`,
  description: index % 2 === 0 ? `Description of setting ${index}. `.repeat(1 + (index % 4)) : undefined,
  options: Array.from({ length: 1 + (index % 7) }, (_, option) => ({ value: `v${option}`, label: `Option ${option}`.repeat(1 + (option % 3)) })),
}));

const hostileSettings: Definition[] = Array.from({ length: 6 }, (_, index) => ({
  key: `h${index}`,
  label: hostile(random, 2),
  description: index === 2 ? "" : hostile(random, 3),
  options: Array.from({ length: 1 + (index % 4) }, (_, option) => ({ value: `o${option}`, label: hostile(random, 2) })),
}));

const SHAPES: [string, Props][] = [
  ["user-settings", { settings: [...USER_SETTING_DEFINITIONS], values: { workspaceDisplayMode: "dir", terminalTitleMode: "name", showBusyLoader: "true" } }],
  ["test-settings", { settings: TEST_SETTINGS, values: { directory: "normal", density: "cozy" } }],
  ["titled", { title: "Codexa Native generation", settings: TEST_SETTINGS, values: { directory: "simple", density: "dense" } }],
  ["no-descriptions", {
    title: "",
    settings: [
      { key: "a", label: "Alpha", options: options("One", "Two") },
      { key: "b", label: "Beta", description: "", options: options("Three", "Four", "Five") },
      { key: "c", label: "Gamma", description: "Only this row has a description.", options: options("Six") },
    ],
    values: { a: "two", b: "three", c: "six" },
  }],
  ["unknown-and-missing", {
    settings: [
      { key: "unknown", label: "Unknown value", description: "The value is not one of the options.", options: options("Red", "Green", "Blue") },
      { key: "missing", label: "Missing value", description: "The value is absent.", options: options("Left", "Right") },
      { key: "bare", label: "No options", description: "Nothing to cycle.", options: [] },
      { key: "absent", label: "Absent, no options", options: [] },
    ],
    values: { unknown: "purple", bare: "kept" },
  }],
  ["empty", { title: "Nothing", settings: [], values: {} }],
  ["many", { settings: many, values: Object.fromEntries(many.map((setting, index) => [setting.key, `v${index % 5}`])) }],
  ["wide", {
    title: "設定 😀",
    settings: [
      { key: "lang", label: "日本語のラベルが長い設定", description: "한국어 설명 ｆｕｌｌｗｉｄｔｈ", options: [{ value: "ja", label: "日本語" }, { value: "ko", label: "한국어" }, { value: "emoji", label: "👩🏽‍💻🇯🇵" }] },
      { key: "mix", label: "é ǟ – — …", description: "zero​width", options: [{ value: "a", label: "雪" }, { value: "b", label: "ｆｕｌｌｗｉｄｔｈ" }] },
    ],
    values: { lang: "emoji", mix: "a" },
  }],
  ["array-keys", {
    settings: [
      { key: "zeta", label: "Zeta", options: options("Z1", "Z2") },
      { key: "2", label: "Two", options: options("A", "B") },
      { key: "1", label: "One", options: options("C", "D") },
      { key: "01", label: "Zero one", options: options("E", "F") },
    ],
    values: { zeta: "z1", "01": "e" },
  }],
  ["hostile", { title: hostile(random, 3), settings: hostileSettings, values: Object.fromEntries(hostileSettings.map((setting) => [setting.key, "o1"])) }],
];

const UP = "\x1b[A", DOWN = "\x1b[B", RIGHT = "\x1b[C", LEFT = "\x1b[D", ESC = "\x1b";
const NAVIGATE: Step[] = [
  { write: DOWN }, { write: RIGHT }, { write: RIGHT }, { write: LEFT }, { write: DOWN }, { write: DOWN }, { write: DOWN },
  { write: DOWN }, { write: RIGHT }, { write: UP }, { write: UP }, { write: UP }, { write: UP }, { write: UP }, { write: LEFT },
  { write: "abc" }, { write: "\r" }, { write: RIGHT }, { write: "\r" }, { write: ESC, wait: 60 }, { write: RIGHT }, { write: "\t" },
  { write: RIGHT }, { write: "\x1b[1;5C" }, { write: "\r" },
];
const BURSTS: Step[] = [
  { write: DOWN + RIGHT }, { write: RIGHT + RIGHT }, { write: RIGHT + "\r" }, { write: DOWN + DOWN + DOWN }, { write: UP + LEFT },
  { write: "\x1b[Z" }, { write: LEFT + LEFT + LEFT + "\r" }, { write: DOWN + RIGHT + DOWN + LEFT }, { write: "\r\r" },
  { write: UP + UP + UP + UP + RIGHT }, { write: "q" + RIGHT }, { write: RIGHT + ESC }, { write: "\r" },
];
const ESCAPES: Step[] = [
  { write: RIGHT }, { write: ESC, wait: 60 }, { write: RIGHT }, { write: "\r" }, { write: "\t" }, { write: DOWN },
  { write: "\x1b[27u" }, { write: RIGHT }, { write: "\r" }, { write: "x" + ESC, wait: 60 }, { write: "\x1b[Z" }, { write: "\r" },
];

const cases: unknown[] = [];
let index = 0;
async function record(name: string, props: Props, theme: string, cols: number, rows: number, steps: Step[]) {
  const contexts = panelContexts(cols, rows, "settings", false);
  const log: unknown[] = [];
  const element = withContexts(theme, contexts, h(SettingsPanel, {
    focusId: "settings-panel",
    ...props,
    onSave: (values: Record<string, string>) => log.push({ save: JSON.stringify(values) }),
    onCancel: () => log.push("cancel"),
  }));
  const result = await driveFresh(element, contexts.contentWidth, rows, steps, log);
  cases.push({ name, theme, cols, rows, columns: contexts.contentWidth, props, ...result });
  index++;
}

for (const [name, props] of SHAPES) {
  // The form is laid out at the overlay's width and never reads the terminal's height, so a
  // size whose width was already recorded draws the same frame and is skipped.
  const widths = new Set<number>();
  for (const [cols, rows] of SIZES) {
    // Keys are driven at 100 x 22 for every shape; at 20 x 8 (the first sixteen keys) for the
    // short forms; at 40 x 12 for the app's form and the wide one. Tall forms (`many`,
    // `hostile`) stay at one width so the golden stays small.
    const narrow = name !== "many" && name !== "hostile";
    const interactive = (cols === 100 && rows === 22)
      || (narrow && cols === 20 && rows === 8)
      || ((name === "user-settings" || name === "wide") && cols === 40 && rows === 12);
    const width = panelContexts(cols, rows, "settings", false).contentWidth;
    if (!interactive && widths.has(width)) continue;
    widths.add(width);
    const steps = name === "many"
      ? [...NAVIGATE.slice(0, 9), ...NAVIGATE.slice(16, 19)]
      : cols === 20 ? NAVIGATE.slice(0, 16) : NAVIGATE;
    await record(name, props, themeFor(index), cols, rows, interactive ? steps : []);
  }
  if (name === "many") continue;
  await record(name, props, themeFor(index), 100, 22, BURSTS);
  await record(name, props, themeFor(index), 100, 22, ESCAPES);
}
for (const theme of THEMES) await record("user-settings", SHAPES[0]![1], theme, 120, 40, NAVIGATE.slice(0, 5));

writeGolden("ui", "panels_generic_settings_panel.json", { runtime: runtimeInfo(), cases });
process.exit(0);

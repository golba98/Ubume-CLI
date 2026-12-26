/**
 * Goldens for `PlanActionPicker.tsx`: the real component rendered by the reference's Ink at
 * the composer's width for every terminal size (both sides of the stacking breakpoint) and
 * theme, and key sequences (arrows, Tab, hotkeys, Esc with its settle delay, an arrow split
 * across two reads, mouse reports, bursts) with the frame and the callbacks after each.
 */
import { drive, h, ink, layoutModule, SIZES, type Step, THEMES, themeFor, withContexts } from "./panel_lib.ts";
import { oracle, runtimeInfo, writeGolden } from "../lib.ts";

const { PlanActionPicker } = await import(oracle("src/ui/panels/PlanActionPicker.tsx"));

const ESC = "\x1b";
const SCENARIOS: [string, Step[]][] = [
  ["static", []],
  ["navigate", [
    { write: "\x1b[C" }, { write: "\x1b[C" }, { write: "\x1b[D" }, { write: "\t" }, { write: "\x1b[Z" }, { write: "\x1b[A" },
    { write: "\x1b[B" }, { write: "\x1bOD" }, { write: "\r" }, { write: "\x1b[B\x1b[B\x1b[B" }, { write: "\r" },
  ]],
  ["hotkeys", [{ write: "x" }, { write: "i" }, { write: "I" }, { write: "r" }, { write: "R" }, { write: "u" }, { write: "U" }, { write: "ii" }, { write: "\x1bi" }, { write: "\x09" }, { write: "\x15" }]],
  ["escape", [{ write: ESC, wait: 150 }, { write: "\x1b[C" }, { write: ESC, wait: 30 }, { write: "x", wait: 150 }, { write: "r" }]],
  ["split-arrow", [{ write: ESC, wait: 30 }, { write: "[B", wait: 150 }, { write: ESC, wait: 30 }, { write: "OA", wait: 150 }, { write: "\r" }]],
  ["stray-tail", [{ write: "[A" }, { write: "O" }, { write: "[B" }, { write: "\r" }]],
  ["burst", [{ write: "\x1b[C\r" }, { write: "\x1b[C" }, { write: "\x1b[D\r" }]],
  ["mouse", [{ write: "\x1b[<0;26;24M" }, { write: "r" }, { write: "x", wait: 80 }, { write: "\x1b[<64;3;4m\x1b[<0;3;4M" }, { write: "[<0;3;4M" }, { write: "i", wait: 80 }, { write: "r" }]],
];

const cases: unknown[] = [];
let index = 0;
async function record(name: string, steps: Step[], theme: string, cols: number, rows: number) {
  const log: unknown[] = [];
  const columns = layoutModule.getContentWidth(cols);
  const element = withContexts(theme, null, h(PlanActionPicker, {
    cols, onSelect: (value: string) => log.push(`select:${value}`), onCancel: () => log.push("cancel"),
  }));
  const result = await drive(element, columns, rows, steps, log);
  cases.push({ name, theme, cols, rows, columns, ...result });
  index++;
}

const sizes = [...SIZES, [55, 20], [56, 20]] as [number, number][];
for (const [name, steps] of SCENARIOS) {
  for (const [cols, rows] of name === "static" || name === "navigate" ? sizes : [[100, 22], [40, 12]] as [number, number][]) {
    await record(name, steps, themeFor(index), cols, rows);
  }
}
for (const theme of THEMES) {
  await record("navigate", SCENARIOS[1]![1], theme, 100, 22);
  await record("navigate", SCENARIOS[1]![1], theme, 40, 12);
}

// The first draw, before autoFocus has run: the prompt is not focused yet.
const unfocused = THEMES.flatMap((theme) => [[100, 22], [55, 20]].map(([cols, rows]) => {
  const columns = layoutModule.getContentWidth(cols);
  const element = withContexts(theme, null, h(PlanActionPicker, { cols, onSelect: () => {}, onCancel: () => {} }));
  return { theme, cols, rows, columns, frame: ink.renderToString(element, { columns }) };
}));

writeGolden("ui", "panels_work_plan_action_picker.json", { runtime: runtimeInfo(), cases, unfocused });
process.exit(0);

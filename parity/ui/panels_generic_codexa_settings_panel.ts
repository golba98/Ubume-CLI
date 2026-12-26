/**
 * Goldens for `CodexaSettingsPanel.tsx`: the real component rendered by the reference's Ink at
 * the overlay's width, for absent, preset, custom and unusual saved generation settings (values
 * outside the fixed choices, extra keys, other saved options around them) and invalid ones
 * (drawn as the error line), every theme and the terminal widths on both sides of each layout
 * boundary; and key sequences that save each preset and custom values, with the frame and the
 * callbacks after each step. A save is recorded as the JSON the reference's `JSON.stringify`
 * writes for the saved options.
 */
import { h, panelContexts, SIZES, type Step, THEMES, themeFor, withContexts } from "./panel_lib.ts";
import { driveFresh } from "./panels_generic_lib.ts";
import { oracle, runtimeInfo, writeGolden } from "../lib.ts";

const { CodexaSettingsPanel } = await import(oracle("src/ui/panels/CodexaSettingsPanel.tsx"));

const SHAPES: [string, Record<string, unknown> | undefined][] = [
  ["absent", undefined],
  ["no-generation", { python: "/usr/bin/python3", device: "cpu" }],
  ["conversation", { generation: { preset: "conversation" } }],
  ["custom", { modelRoot: "/models", generation: { preset: "custom", max_new_tokens: 512, do_sample: true, temperature: 0.2, top_p: 0.95, top_k: 40, repetition_penalty: 1.1, seed: 1234 }, device: "cuda" }],
  ["unlisted", { generation: { preset: "custom", max_new_tokens: 300, temperature: 0.33, top_p: 0.5, top_k: 7, repetition_penalty: 1.5, seed: 99 } }],
  ["extra-keys", { generation: { "2": "two", note: "kept", "1": 1, preset: "evaluation" }, python: "py" }],
  ["invalid", { generation: { temperature: -1 } }],
  ["null", { generation: null }],
  ["not-object", { generation: "fast" }],
];

const UP = "\x1b[A", DOWN = "\x1b[B", RIGHT = "\x1b[C", LEFT = "\x1b[D", ESC = "\x1b";
const SAVES: Step[] = [
  { write: RIGHT }, { write: "\r" }, { write: RIGHT }, { write: "\r" }, { write: RIGHT }, { write: DOWN }, { write: RIGHT },
  { write: DOWN }, { write: RIGHT }, { write: DOWN }, { write: LEFT }, { write: DOWN }, { write: RIGHT }, { write: DOWN },
  { write: RIGHT + RIGHT }, { write: DOWN }, { write: LEFT }, { write: DOWN }, { write: RIGHT }, { write: DOWN }, { write: DOWN },
  { write: "\r" }, { write: UP + UP + UP + UP + UP + UP + UP + UP + LEFT }, { write: "\r" }, { write: ESC, wait: 60 },
];

const cases: unknown[] = [];
let index = 0;
async function record(name: string, options: unknown, theme: string, cols: number, rows: number, steps: Step[]) {
  const contexts = panelContexts(cols, rows, "settings", false);
  const log: unknown[] = [];
  const element = withContexts(theme, contexts, h(CodexaSettingsPanel, {
    options,
    onSave: (saved: unknown) => log.push({ save: JSON.stringify(saved) }),
    onCancel: () => log.push("cancel"),
  }));
  const result = await driveFresh(element, contexts.contentWidth, rows, steps, log);
  cases.push({ name, theme, cols, rows, columns: contexts.contentWidth, options: options === undefined ? null : options, absent: options === undefined, ...result });
  index++;
}

for (const [name, options] of SHAPES) {
  // The form is laid out at the overlay's width and never reads the terminal's height, so a
  // size whose width was already recorded draws the same frame and is skipped.
  const widths = new Set<number>();
  for (const [cols, rows] of SIZES) {
    const interactive = (cols === 100 && rows === 22) || (cols === 40 && rows === 12);
    const width = panelContexts(cols, rows, "settings", false).contentWidth;
    if (!interactive && widths.has(width)) continue;
    widths.add(width);
    await record(name, options, themeFor(index), cols, rows, interactive ? SAVES : []);
  }
}
for (const theme of THEMES) await record("custom", SHAPES[3]![1], theme, 120, 40, SAVES.slice(0, 4));

writeGolden("ui", "panels_generic_codexa_settings_panel.json", { runtime: runtimeInfo(), cases });
process.exit(0);

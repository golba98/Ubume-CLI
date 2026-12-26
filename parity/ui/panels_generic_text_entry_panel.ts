/**
 * Goldens for `TextEntryPanel.tsx`: the real component rendered by the reference's Ink at the
 * panel stage's width, for prop combinations (defaults, placeholders, initial values, long,
 * wide and hostile titles and labels), every theme and the terminal sizes on both sides of
 * each layout boundary; and key sequences (typing, pastes, several keys in one chunk, cursor
 * moves, deletion, chords, mouse reports, Enter and Esc) with the frame and the callbacks
 * after each step. A submitted value is recorded as UTF-16 code units, since editing can
 * leave half of a surrogate pair in it. Frames are Ink's after a fresh layout of the live tree,
 * with the live frame kept beside any that differ (see `panels_generic_lib.ts`).
 */
import { h, hostile, panelContexts, SIZES, type Step, THEMES, themeFor, withContexts } from "./panel_lib.ts";
import { driveFresh } from "./panels_generic_lib.ts";
import { oracle, rng, runtimeInfo, writeGolden } from "../lib.ts";

const { TextEntryPanel, measureTextEntryPanelRows } = await import(oracle("src/ui/panels/TextEntryPanel.tsx"));

const random = rng(0x7e47);

interface Props {
  title: string;
  subtitle: string;
  placeholder?: string;
  initialValue?: string;
  inputLabel?: string;
  footerHint?: string;
}

const SHAPES: [string, Props][] = [
  ["defaults", { title: "Add Writable Root", subtitle: "Enter an absolute path or a path relative to the locked workspace." }],
  ["writable-root", { title: "Add Writable Root", subtitle: "Enter an absolute path or a path relative to the locked workspace.", placeholder: "relative\\or\\absolute\\path", inputLabel: "Path", footerHint: "Esc to close · Enter to confirm" }],
  ["relocate", { title: "Confirm Workspace Relocation", subtitle: "Create a separate conversation in /tmp/project. The original is retained. Type RELOCATE to confirm.", placeholder: "RELOCATE", inputLabel: "Confirm", initialValue: "RELO" }],
  ["initial", { title: "Locate Workspace", subtitle: "Enter the original project folder for this saved chat.", placeholder: "/path/to/project", inputLabel: "Folder", initialValue: "/home/me/projects/雪 project/src" }],
  ["wide", { title: "日本語のタイトル 😀", subtitle: "한국어 부제목 " + "ｆｕｌｌｗｉｄｔｈ ".repeat(6), placeholder: "プレースホルダー", inputLabel: "入力", footerHint: "Esc で閉じる · Enter で確定", initialValue: "" }],
  ["long", { title: "T".repeat(150), subtitle: "word ".repeat(60), placeholder: "p".repeat(120), inputLabel: "L".repeat(30), footerHint: "hint ".repeat(40), initialValue: "v".repeat(180) }],
  ["empty-strings", { title: "", subtitle: "", placeholder: "", inputLabel: "", footerHint: "", initialValue: "" }],
  ["hostile", { title: hostile(random, 3), subtitle: hostile(random, 4), placeholder: hostile(random, 2), inputLabel: hostile(random, 2), footerHint: hostile(random, 2), initialValue: hostile(random, 3) }],
];

const LEFT = "\x1b[D", RIGHT = "\x1b[C", BS = "\x7f", DEL = "\x1b[3~", ESC = "\x1b";
const TYPING: Step[] = [
  { write: "a" }, { write: "b" }, { write: "cd" }, { write: LEFT }, { write: LEFT }, { write: "X" }, { write: RIGHT },
  { write: RIGHT }, { write: RIGHT }, { write: RIGHT }, { write: BS }, { write: LEFT + LEFT + LEFT + LEFT + LEFT }, { write: LEFT },
  { write: BS }, { write: DEL }, { write: "雪" }, { write: " spaced  " }, { write: "\x01" }, { write: "\x1ba" }, { write: "\x1b[<0;3;4M" },
  { write: "q\x1b[<0;5;6Mz" }, { write: "\t" }, { write: "\x1b[200~pasted text\x1b[201~" }, { write: "\r" },
];
const BURSTS: Step[] = [
  { write: "abc" }, { write: BS + BS }, { write: LEFT + "x" }, { write: "y" + LEFT + LEFT + "z" }, { write: "\x1b[D\x1b[D\x1b[D\x1b[D" },
  { write: BS + "q" }, { write: "k\r" }, { write: RIGHT + RIGHT + RIGHT + RIGHT + RIGHT + RIGHT }, { write: "  \r" },
];
const ESCAPES: Step[] = [
  { write: "abc" }, { write: ESC, wait: 60 }, { write: "d" }, { write: "\r" }, { write: "\t" }, { write: "e" },
  { write: "\x1b[27u" }, { write: "f\r" }, { write: "g" + ESC, wait: 60 }, { write: "\x1b[Z" }, { write: "\r" },
];
const SURROGATES: Step[] = [
  { write: "😀" }, { write: LEFT }, { write: "\r" }, { write: LEFT }, { write: RIGHT }, { write: BS }, { write: "\r" },
  { write: "👩🏽‍💻x" }, { write: LEFT + LEFT }, { write: BS }, { write: LEFT }, { write: "\r" },
];

const cases: unknown[] = [];
let index = 0;
async function record(name: string, props: Props, theme: string, cols: number, rows: number, steps: Step[]) {
  const contexts = panelContexts(cols, rows, "permissions-add-writable-root", false);
  const log: unknown[] = [];
  const element = withContexts(theme, contexts, h(TextEntryPanel, {
    focusId: "permissions-add-writable-root",
    ...props,
    onSubmit: (value: string) => log.push({ submit: Array.from({ length: value.length }, (_, i) => value.charCodeAt(i)) }),
    onCancel: () => log.push("cancel"),
  }));
  const result = await driveFresh(element, contexts.contentWidth, rows, steps, log);
  cases.push({ name, theme, cols, rows, columns: contexts.contentWidth, props, ...result });
  index++;
}

for (const [name, props] of SHAPES) {
  for (const [cols, rows] of SIZES) {
    const interactive = (cols === 100 && rows === 22) || (cols === 40 && rows === 12) || (cols === 20 && rows === 8);
    await record(name, props, themeFor(index), cols, rows, interactive ? TYPING : []);
  }
  await record(name, props, themeFor(index), 100, 22, BURSTS);
  await record(name, props, themeFor(index), 100, 22, ESCAPES);
}
for (const theme of THEMES) await record("writable-root", SHAPES[1]![1], theme, 100, 22, TYPING.slice(0, 6));
const surrogates: unknown[] = [];
{
  const before = cases.length;
  for (const [cols, rows] of [[100, 22], [40, 12]] as [number, number][]) {
    await record("surrogates", SHAPES[0]![1], themeFor(index), cols, rows, SURROGATES);
  }
  surrogates.push(...cases.splice(before));
}

writeGolden("ui", "panels_generic_text_entry_panel.json", {
  runtime: runtimeInfo(), measuredRows: measureTextEntryPanelRows(), cases, surrogates,
});
process.exit(0);

/**
 * Goldens for `AttachmentImportPanel.tsx`: the real component rendered by the reference's Ink
 * inside the layout contexts AppShell gives a panel, with one and several files, images with
 * and without a vision-capable model, destinations inside and outside the workspace and the
 * home folder, hostile and wide file names, every theme, the terminal sizes on both sides of
 * the layout boundaries, and random key sequences, recording the frame and the callbacks
 * after every step.
 *
 * Output: `panels_sessions_attachment_import_panel_{frames,keys}.json`.
 */
import { h, hostile, panelContexts, SIZES, THEMES, themeFor, withContexts } from "./panel_lib.ts";
import { DOWN, driveSessions, ESC, LEFT, RIGHT, TAB, UP, type SessionStep } from "./panels_sessions_lib.ts";
import { oracle, rng, runtimeInfo, writeGolden } from "../lib.ts";

// The default home folder is read from the environment; pin it so the golden does not depend
// on the machine.
delete process.env.USERPROFILE;
process.env.HOME = "/home/parity";
const { AttachmentImportPanel, compactHomePath } = await import(oracle("src/ui/panels/AttachmentImportPanel.tsx"));

const random = rng(0x1a7c4d);
// biome-ignore lint/suspicious/noExplicitAny: reference modules are untyped here.
type Any = any;

const WORKSPACE = "/work/app";
const DIRS = [
  "/work/app/.ubume/attachments",
  "/work/app/att",
  "/work/app",
  "/home/parity/.ubume/attachments",
  "/home/parity",
  "/home/parity2/attachments",
  "/var/data/attachments",
  "/work/app/../other/att",
  "/",
  "/home/parity/日本語/添付 😀",
];
const NAMES = ["photo.png", "notes.txt", "日本語のファイル.pdf", "👩🏽‍💻.png", "a b c.md", "x".repeat(90) + ".bin", "report (final).docx"];
const file = (i: number, image: boolean, name: string) => ({
  srcPath: `/Users/me/Desktop/${name}`,
  rawPath: `~/Desktop/${name}`,
  destFilename: `${1000 + i}-${name}`,
  isImage: image,
});

interface Props { files: number; images: boolean; dir: number; vision: boolean | null; hostileName?: boolean }
function filesFor(props: Props) {
  const files = Array.from({ length: props.files }, (_, i) => file(i, props.images && i % 2 === 0, NAMES[i % NAMES.length]!));
  if (props.hostileName && files.length) files[files.length - 1]!.destFilename = hostile(random, 2).replaceAll("\n", " ");
  return files;
}

function element(theme: string, contexts: unknown, props: Props, log: unknown[], files: Any[]) {
  return withContexts(theme, contexts as never, h(AttachmentImportPanel, {
    focusId: "import",
    files,
    attachmentsDir: DIRS[props.dir]!,
    workspaceRoot: WORKSPACE,
    modelSupportsVision: props.vision,
    onConfirm: () => log.push("confirm"),
    onCancel: () => log.push("cancel"),
  }));
}

let index = 0;
async function record(cases: unknown[], name: string, props: Props, theme: string, cols: number, rows: number, steps: SessionStep[]) {
  const contexts = panelContexts(cols, rows, "import-confirmation", false);
  const log: unknown[] = [];
  const files = filesFor(props);
  const result = await driveSessions(element(theme, contexts, props, log, files), contexts.contentWidth, rows, steps, log);
  cases.push({ name, theme, cols, rows, columns: contexts.contentWidth, props: { ...props, filesList: files }, ...result });
  index++;
}

const ENTER = "\r";
const KEYS: SessionStep[] = [{ write: RIGHT }, { write: LEFT }, { write: TAB }, { write: DOWN }, { write: UP }, { write: ENTER }, { write: "x" }, { write: ESC, wait: 60 }];
const SHAPES: [string, Props][] = [
  ["one-file", { files: 1, images: false, dir: 0, vision: null }],
  ["one-image-no-vision", { files: 1, images: true, dir: 1, vision: false }],
  ["image-vision-unknown", { files: 2, images: true, dir: 3, vision: null }],
  ["image-vision-ok", { files: 2, images: true, dir: 3, vision: true }],
  ["files-no-images-vision-false", { files: 3, images: false, dir: 6, vision: false }],
  ["many", { files: 7, images: true, dir: 4, vision: false }],
  ["workspace-itself", { files: 2, images: false, dir: 2, vision: null }],
  ["home-lookalike", { files: 1, images: true, dir: 5, vision: false }],
  ["dotdot", { files: 2, images: false, dir: 7, vision: null }],
  ["root", { files: 1, images: false, dir: 8, vision: null }],
  ["wide-dir", { files: 2, images: true, dir: 9, vision: false, hostileName: true }],
  ["hostile", { files: 3, images: false, dir: 0, vision: null, hostileName: true }],
];

const frames: unknown[] = [];
for (const [name, props] of SHAPES) {
  for (const [cols, rows] of SIZES) {
    const interactive = (cols === 100 && rows === 22) || (cols === 40 && rows === 12) || (cols === 20 && rows === 8);
    await record(frames, name, props, themeFor(index), cols, rows, interactive ? KEYS : []);
  }
}
for (const theme of THEMES) await record(frames, "one-image-no-vision", SHAPES[1]![1], theme, 100, 30, [{ write: RIGHT }]);

function token(): SessionStep {
  const keys = [LEFT, RIGHT, TAB, ENTER, DOWN, UP, "x", " "];
  const roll = random();
  if (roll < 0.1) return { write: ESC, wait: 60 };
  if (roll < 0.3) return { write: keys[Math.floor(random() * keys.length)]! + keys[Math.floor(random() * keys.length)]! + keys[Math.floor(random() * keys.length)]! };
  return { write: keys[Math.floor(random() * keys.length)]! };
}
const keys: unknown[] = [];
const keysB: unknown[] = [];
for (const [shape, [name, props]] of SHAPES.entries()) {
  for (const [cols, rows] of [[100, 22], [40, 12], [20, 8]] as [number, number][]) {
    for (let sequence = 0; sequence < 2; sequence++) {
      const steps: SessionStep[] = [];
      for (let i = 0; i < 12; i++) steps.push(token());
      await record(shape < 6 ? keys : keysB, `keys-${name}-${sequence}`, props, themeFor(index), cols, rows, steps);
    }
  }
}

// compactHomePath on its own.
const compact = [
  ["/home/parity/a/b", "/home/parity"], ["/home/parity/a/b", "/home/parity/"], ["/home/parity", "/home/parity"],
  ["/home/parity2/a", "/home/parity"], ["C:\\Users\\Me\\att", "C:\\Users\\Me"], ["C:\\Users\\Me\\att", "c:\\users\\me"],
  ["/x/y", ""], ["/x/y", "/"], ["/home/parity/", "/home/parity"], ["", "/home/parity"],
].map(([value, home]) => ({ value, home, got: compactHomePath(value, home) }));

for (const [file, cases] of [["frames", frames], ["keys_a", keys], ["keys_b", keysB]] as [string, unknown[]][]) {
  writeGolden("ui", `panels_sessions_attachment_import_panel_${file}.json`, { runtime: runtimeInfo(), compact, cases });
}
process.exit(0);

/**
 * Goldens for `LogoRenderingPanel.tsx`: the real panel rendered by the reference's Ink inside
 * the layout contexts AppShell gives the logo rendering screen, inside explicit layouts on
 * both sides of its row thresholds (4, 5 and 13 rows) and the image width (40 columns), and
 * outside any layout; for every saved renderer, header contents (each middle line, both
 * compact styles, long and hostile labels), every theme and the terminal sizes on both sides
 * of each layout boundary; and key sequences (highlighting, replays from the list and the
 * preview-only screen, leaving it, choosing, cancelling, several keys in one chunk) with the
 * frame and the callbacks after each step.
 *
 * The status line is recorded for terminals that confirmed graphics: a startup graphics
 * channel is registered for the test output after answering its probe, and the output's
 * color depth is set. Those cases never mount a preview that may draw an image (it is either
 * not shown or narrower than 40 columns), so no image is prepared. The logo animation runs
 * on the wall clock, so it is played in one case only, whose next key stops it at once.
 */
import { PassThrough } from "node:stream";
import { drive, h, hostile, ink, panelContexts, SIZES, type Step, THEMES, themeFor, withContexts } from "./panel_lib.ts";
import { oracle, rng, runtimeInfo, writeGolden } from "../lib.ts";

const { LogoRenderingPanel } = await import(oracle("src/ui/panels/LogoRenderingPanel.tsx"));
const graphics = await import(oracle("src/core/terminal/startupGraphics.ts"));

const random = rng(0x1060);

interface Intro { [key: string]: unknown }
const intro = (overrides: Intro = {}): Intro => ({
  version: "1.4.0",
  layoutMode: "regular",
  authLabel: "",
  workspaceLabel: "",
  logoStyle: "minimal",
  providerLabel: "Claude Code",
  startupModelLabel: "Opus 4.1 · high",
  usageLabel: "5h 12% · week 40%",
  workspacePath: "~/projects/ubume",
  middleLine: "provider",
  ...overrides,
});
const item = (details: Intro) => ({ key: "startup-preview", type: "intro", padded: false, intro: details });

const ITEMS: [string, Intro][] = [
  ["provider", intro()],
  ["model", intro({ middleLine: "model" })],
  ["provider-model", intro({ middleLine: "provider-model" })],
  ["usage", intro({ middleLine: "usage" })],
  ["hidden", intro({ middleLine: "hidden", logoStyle: "simple" })],
  ["sparse", { version: "runtime", layoutMode: "regular", authLabel: "", workspaceLabel: "", providerLabel: "Current Provider", workspacePath: "~/actual-workspace", logoStyle: "minimal" }],
  ["long", intro({ providerLabel: "A provider with a long display name ".repeat(3), workspacePath: "~/" + "deeply/nested/".repeat(12), startupModelLabel: null, middleLine: "provider-model" })],
  ["hostile", intro({ providerLabel: hostile(random, 3), startupModelLabel: hostile(random, 2), usageLabel: hostile(random, 2), workspacePath: hostile(random, 3), middleLine: "provider-model" })],
];
const RENDERERS = ["auto", "kitty", "iterm2", "sixel", "solid"];

const DOWN = "\x1b[B", UP = "\x1b[A", END = "\x1b[F", HOME = "\x1b[H", ESC = "\x1b";
const KEYS: Step[] = [
  { write: DOWN }, { write: DOWN }, { write: "r" }, { write: "r" }, { write: "\r" }, { write: UP }, { write: END },
  { write: "\r" }, { write: ESC, wait: 60 }, { write: "\t" }, { write: DOWN + DOWN }, { write: "x" }, { write: "r" + "r" },
  { write: "\x1b[27u" }, { write: HOME + "\r" }, { write: DOWN + "r" }, { write: "\r" + DOWN }, { write: "\x12" },
  { write: "\x1b[27u" }, { write: UP + UP + "\r" },
];
// Highlighting only: no replay, so no preview mounts where it could draw an image.
const HIGHLIGHT: Step[] = [
  { write: DOWN }, { write: DOWN }, { write: DOWN }, { write: DOWN }, { write: DOWN }, { write: UP }, { write: HOME },
  { write: DOWN + DOWN }, { write: ESC, wait: 60 },
];

type Layout = { mode: string; availableRows: number; availableCols: number } | null;
interface Options {
  value: string;
  intro: Intro;
  animation: boolean;
  noAnimationEnv: boolean;
  colorDepth?: number;
  reply?: string;
  tmux?: boolean;
  rasterFailed?: boolean;
}

/** Registers `channel` for the output before the panel renders. */
function WithChannel({ channel, children }: { channel: unknown; children: unknown }) {
  const { stdout } = ink.useStdout();
  if (channel && !graphics.getStartupGraphicsChannel(stdout)) graphics.registerStartupGraphicsChannel(stdout, channel);
  return children;
}

const cases: unknown[] = [];
let index = 0;
/**
 * Records one case. `layout` "shell" uses the contexts AppShell gives at `cols` x `rows`; an
 * object is an explicit panel layout; null renders outside any layout.
 */
async function record(name: string, options: Options, theme: string, cols: number, rows: number, layout: "shell" | Layout, steps: Step[]) {
  const contexts = layout === "shell"
    ? panelContexts(cols, rows, "startup-rendering-picker", false)
    : layout
      ? { panelAvailableRows: layout.availableRows, activePanelLayout: null, panelLayout: layout, contentWidth: cols }
      : null;
  const columns = contexts?.contentWidth ?? cols;
  let channel: { capabilities: unknown; probe(): void; reportRasterFailure(): void } | null = null;
  if (options.reply !== undefined) {
    const reply = options.reply;
    channel = graphics.createStartupGraphicsChannel({ query: (_query: string, onReply: (text: string) => void) => onReply(reply), tmux: options.tmux });
    channel!.probe();
    if (options.rasterFailed) channel!.reportRasterFailure();
  }
  const proto = PassThrough.prototype as unknown as { getColorDepth?: () => number };
  if (options.colorDepth !== undefined) proto.getColorDepth = () => options.colorDepth!;
  if (options.noAnimationEnv) process.env.UBUME_NO_STARTUP_ANIMATION = "1";
  else delete process.env.UBUME_NO_STARTUP_ANIMATION;
  const log: unknown[] = [];
  const element = withContexts(theme, contexts as never, h(WithChannel, { channel },
    h(LogoRenderingPanel, {
      focusId: "startup-rendering-picker",
      value: options.value,
      item: item(options.intro),
      animation: options.animation,
      onSelect: (value: string) => log.push(`select:${value}`),
      onCancel: () => log.push("cancel"),
    })));
  try {
    const result = await drive(element, columns, rows, steps, log);
    cases.push({
      name, theme, cols, rows, columns, panelLayout: contexts?.panelLayout ?? null,
      value: options.value, intro: options.intro, animation: options.animation, noAnimationEnv: options.noAnimationEnv,
      colorDepth: options.colorDepth ?? null, capabilities: channel ? channel.capabilities : null, ...result,
    });
  } finally {
    delete proto.getColorDepth;
    delete process.env.UBUME_NO_STARTUP_ANIMATION;
  }
  index++;
}

const base = (overrides: Partial<Options> = {}): Options => ({ value: "auto", intro: ITEMS[0]![1], animation: false, noAnimationEnv: false, ...overrides });

// Every terminal size, with keys at a few.
for (const [cols, rows] of SIZES) {
  const interactive = (cols === 100 && rows === 22) || (cols === 40 && rows === 12) || (cols === 20 && rows === 8) || (cols === 120 && rows === 40);
  await record("sizes", base({ value: RENDERERS[index % RENDERERS.length]! }), themeFor(index), cols, rows, "shell", interactive ? KEYS : []);
}
// Every header content and saved renderer.
for (const [name, details] of ITEMS) {
  for (const value of RENDERERS) {
    await record(`item-${name}-${value}`, base({ value, intro: details }), themeFor(index), 100, 22, "shell", value === "kitty" ? KEYS.slice(0, 6) : []);
  }
}
// Every theme.
for (const theme of THEMES) await record("themes", base({ value: "sixel" }), theme, 120, 40, "shell", KEYS.slice(0, 5));
// Explicit layouts across the thresholds, and none.
for (const availableRows of [1, 2, 3, 4, 5, 6, 12, 13, 16, 20]) {
  for (const availableCols of [12, 39, 40, 80]) {
    const layout = { mode: "regular", availableRows, availableCols };
    const [name, details] = ITEMS[(availableRows + availableCols) % ITEMS.length]!;
    await record(`layout-${availableRows}x${availableCols}-${name}`, base({ intro: details }), themeFor(index), availableCols + 4, 30, layout,
      availableCols === 80 || availableRows === 4 ? KEYS : KEYS.slice(0, 5));
  }
}
await record("no-layout", base(), themeFor(index), 100, 30, null, KEYS);
// Animation off by the environment, and the one animated replay (stopped by the next key).
await record("env-off", base({ animation: true, noAnimationEnv: true }), themeFor(index), 100, 30, { mode: "regular", availableRows: 16, availableCols: 80 }, KEYS);
await record("env-off-compact", base({ animation: true, noAnimationEnv: true }), themeFor(index), 100, 30, { mode: "regular", availableRows: 8, availableCols: 80 }, KEYS);
await record("animated", base({ animation: true }), themeFor(index), 100, 30, { mode: "regular", availableRows: 8, availableCols: 80 }, [{ write: "r" }, { write: ESC + "[27u" }, { write: "\r" }]);

// Status lines for confirmed graphics.
const KITTY = "\x1b_Gi=314159;OK\x1b\\\x1bP>|kitty(0.35.2)\x1b\\\x1b[6;20;10t";
const OLD_KITTY = "\x1b_Gi=314159;OK\x1b\\\x1bP>|kitty(0.27.1)\x1b\\";
const ITERM = "\x1bP>|iTerm2 3.5.0\x1b\\\x1b]1337;ReportCellSize=17.0;8.0;2.0\x07\x1b]1337;Capabilities=FgMsc\x07";
const SIXEL = "\x1b[?62;4;22c\x1bP>|WezTerm 20240203\x1b\\\x1b[6;20;10t\x1b]11;rgb:1e1e/2020/3030\x07";
const CHANNELS: [string, Partial<Options>][] = [
  ["true-color", { colorDepth: 24 }],
  ["reduced", { colorDepth: 8 }],
  ["kitty", { colorDepth: 24, reply: KITTY }],
  ["old-kitty", { colorDepth: 24, reply: OLD_KITTY }],
  ["iterm2", { colorDepth: 24, reply: ITERM }],
  ["iterm2-tmux", { colorDepth: 24, reply: ITERM, tmux: true }],
  ["sixel", { colorDepth: 24, reply: SIXEL }],
  ["kitty-reduced", { colorDepth: 8, reply: KITTY }],
  ["raster-failed", { colorDepth: 24, reply: KITTY, rasterFailed: true }],
  ["silent", { colorDepth: 24, reply: "" }],
];
for (const [name, overrides] of CHANNELS) {
  for (const value of RENDERERS) {
    await record(`status-${name}-${value}`, base({ value, ...overrides }), themeFor(index), 90, 30, { mode: "regular", availableRows: 12, availableCols: 80 }, HIGHLIGHT);
  }
  await record(`status-${name}-narrow`, base(overrides), themeFor(index), 60, 30, { mode: "regular", availableRows: 16, availableCols: 39 }, KEYS);
}

writeGolden("ui", "panels_generic_logo_rendering_panel.json", { runtime: runtimeInfo(), cases });
process.exit(0);

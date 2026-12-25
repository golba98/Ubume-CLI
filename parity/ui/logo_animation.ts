/**
 * Goldens for the developer mark and its entrance: `startupLogoAsset.ts` (half-cell sampling
 * and the SVG document), `startupAnimation.ts` (frames, poses, grids at many sizes, the
 * animation gate) and `useStartupLogoAnimation.ts` (the real hook rendered with Ink and driven
 * by the reference's fake clock through random scenarios).
 *
 * Grids are written one row per string pair: the glyphs, and the tones as `p` (logoPrimary),
 * `s` (logoSecondary), `t` (text) or `.` (blank). The reference's 14-frame baseline fixture is
 * copied in so the Rust test can compare against it without the reference tree.
 */
import { readFileSync } from "node:fs";
import { int, load, oracle, pick, rng, writeGolden } from "../lib.ts";

process.env.FORCE_COLOR = "0";
const React = (await import(oracle("node_modules/react/index.js"))).default;
const { Text } = await import(oracle("node_modules/ink/build/index.js"));
const asset = await load("src/ui/render/startupLogoAsset.ts");
const animation = await load("src/ui/render/startupAnimation.ts");
const { useStartupLogoAnimation } = await load("src/ui/render/useStartupLogoAnimation.ts");
const { createTestTerminal } = await load("src/test/terminal.tsx");
const { createFakeClock } = await load("src/test/fakeClock.ts");
const { settle } = await load("src/test/async.ts");
const { THEMES } = await load("src/ui/theme.tsx");

const random = rng(52026);
const chance = (p: number) => random() < p;
const num = (value: number) => (Number.isFinite(value) ? value : String(value));

const baseline = JSON.parse(readFileSync(oracle("src/test/fixtures/startup-animation-baseline.json"), "utf8"));

const toneCode: Record<string, string> = { logoPrimary: "p", logoSecondary: "s", text: "t" };
type Grid = { width: number; height: number; rows: ({ char: string; tone: string } | null)[][] };
const encodeGrid = (grid: Grid) => ({
  width: grid.width,
  height: grid.height,
  rows: grid.rows.map((row) => [row.map((cell) => cell?.char ?? " ").join(""), row.map((cell) => (cell ? toneCode[cell.tone] : ".")).join("")]),
});

// ── Frames and poses ───────────────────────────────────────────────────────────────────────
const frames = animation.STARTUP_LOGO_FRAMES.map((frame: { index: number; atMs: number; pose: unknown; impact: boolean }) => frame);
const poses: unknown[] = [];
for (const atMs of [
  ...Array.from({ length: 700 }, (_, i) => i),
  -1, -0.5, 79.999, 80.0001, 159.5, 319.99, 320, 399.999, 400.5, 1e6, 0.1, 0.2, 0.3, 123.456789,
]) {
  const pose = animation.startupLogoPose(atMs);
  poses.push([atMs, pose.left, pose.right]);
}

// ── Grids ──────────────────────────────────────────────────────────────────────────────────
const SIZES: { columns: number; rows: number }[] = [
  { columns: 12, rows: 3 },
  { columns: 16, rows: 4 },
  { columns: 20, rows: 5 },
  { columns: 24, rows: 6 },
  { columns: 28, rows: 7 },
  { columns: 32, rows: 8 },
  { columns: 36, rows: 9 },
  { columns: 40, rows: 10 },
  { columns: 44, rows: 11 },
  { columns: 48, rows: 12 },
  { columns: 1, rows: 1 },
  { columns: 0, rows: 3 },
  { columns: 12, rows: 0 },
  { columns: 48, rows: 48 },
];
for (let i = 0; i < 40; i++) SIZES.push({ columns: int(random, 1, 48), rows: int(random, 1, 20) });
const grids: unknown[] = [];
for (const size of SIZES)
  for (const frame of animation.STARTUP_LOGO_FRAMES)
    grids.push({ size, frame: frame.index, grid: encodeGrid(animation.startupLogoGrid(frame, size)) });
// Arbitrary offsets, including ones no frame uses.
const offsetGrids: unknown[] = [];
const OFFSETS = [null, 0, 0.5, 1, 2.75, 5, 10, 19.999, 20, 25, 60, -3, 120];
for (let i = 0; i < 300; i++) {
  const left = pick(random, OFFSETS);
  const right = pick(random, OFFSETS);
  const size = pick(random, SIZES);
  offsetGrids.push({ left, right, size, grid: encodeGrid(animation.buildStartupLogoGrid(left, right, size)) });
}
const rowTexts: unknown[] = [];
const sample = animation.startupLogoGrid(animation.FINAL_STARTUP_LOGO_FRAME, { columns: 24, rows: 6 });
for (const row of [-1, 0, 3, 5, 6, 100]) rowTexts.push([row, animation.startupLogoRowText(sample, row)]);

// ── Half cells ─────────────────────────────────────────────────────────────────────────────
const PARTS = ["left", "slash", "right"] as const;
const halfCells: unknown[] = [];
for (let i = 0; i < 6000; i++) {
  const part = pick(random, PARTS);
  const size = pick(random, SIZES.filter((s) => s.columns > 0 && s.rows > 0));
  const column = chance(0.8) ? int(random, -2, size.columns + 1) : Math.round(random() * 5000) / 100 - 2;
  const halfRow = chance(0.8) ? int(random, -2, size.rows * 2 + 1) : Math.round(random() * 3000) / 100 - 2;
  const offset = chance(0.5) ? pick(random, [0, 20, 10, 5]) : Math.round(random() * 4000) / 100 - 10;
  halfCells.push([part, column, halfRow, offset, size.columns, size.rows, asset.logoHalfCell(part, column, halfRow, offset, size)]);
}

// ── SVG ────────────────────────────────────────────────────────────────────────────────────
const COLORS = [
  ...Object.values(THEMES).map((theme: Record<string, string>) => ({ primary: theme.logoPrimary, secondary: theme.logoSecondary, highlight: theme.text })),
  { primary: "#aaaaaa", secondary: "#bbbbbb", highlight: "#cccccc" },
  { primary: "red", secondary: "#abcd", highlight: "" },
  { primary: "#ABC", secondary: '#fff" onload="x', highlight: "#fff\n" },
  { primary: "ansi256(5)", secondary: "rgb(1,2,3)", highlight: "#1234567" },
];
const svgs: unknown[] = [];
for (const colors of COLORS)
  for (const frame of animation.STARTUP_LOGO_FRAMES)
    for (const impact of [frame.impact, !frame.impact]) svgs.push({ colors, frame: frame.index, impact, svg: asset.startupLogoSvg(frame.pose, colors, impact) });
for (let i = 0; i < 200; i++) {
  const pose = { left: pick(random, OFFSETS), right: pick(random, OFFSETS) };
  const colors = pick(random, COLORS);
  const impact = chance(0.5);
  svgs.push({ colors, pose, impact, svg: asset.startupLogoSvg(pose, colors, impact) });
}
const colorChecks = ["#abc", "#ABCDEF", "#10b981", "abc", "#abcd", "#ggg", "#abc\n", "red", "", "#", "#１２３", "#a1B2c3", " #abc", "#abc "].map((color) => [color, asset.isSvgLogoColor(color)]);

// ── The animation gate ─────────────────────────────────────────────────────────────────────
const gates: unknown[] = [];
for (const isTTY of [true, false, undefined])
  for (const env of [{}, { UBUME_NO_STARTUP_ANIMATION: "1" }, { UBUME_NO_STARTUP_ANIMATION: "0" }, { UBUME_NO_STARTUP_ANIMATION: "true" }])
    for (const logoStyle of ["normal", "minimal", "simple"])
      for (const animationEnabled of [true, false])
        for (const logoSize of [null, { columns: 12, rows: 3 }, { columns: 0, rows: 0 }])
          gates.push({
            isTTY: isTTY ?? null,
            env,
            logoStyle,
            animationEnabled,
            logoSize,
            play: animation.shouldPlayStartupAnimation({ stdout: isTTY === undefined ? {} : { isTTY }, env, logoStyle, animationEnabled, logoSize }),
          });

// ── The hook, rendered ─────────────────────────────────────────────────────────────────────
async function scenario(initial: boolean) {
  const clock = createFakeClock();
  const realNow = clock.now;
  let skew = 0;
  clock.now = () => realNow() + skew;
  let frame: { index: number } | null = null;
  function Probe({ enabled }: { enabled: boolean }) {
    const current = useStartupLogoAnimation(enabled, clock);
    frame = current;
    return React.createElement(Text, null, String(current.atMs));
  }
  const node = (enabled: boolean) => React.createElement(Probe, { enabled });
  const terminal = createTestTerminal(node(initial));
  const steps: unknown[] = [];
  const observe = () => ({ frame: frame!.index, final: frame === animation.FINAL_STARTUP_LOGO_FRAME, pending: clock.pending().map((t: { at: number; ms: number }) => [t.at, t.ms]) });
  await settle();
  steps.push({ op: "mount", ...observe() });
  let mounted = true;
  for (let n = int(random, 1, 14); n > 0; n--) {
    const k = random();
    if (k < 0.5) {
      const ms = pick(random, [0, 1, 20, 39, 40, 41, 80, 100, 160, 240, 520, 1000]);
      await clock.advance(ms);
      steps.push({ op: "advance", ms, ...observe() });
    } else if (k < 0.75 && mounted) {
      const enabled = chance(0.6);
      terminal.instance.rerender(node(enabled));
      await settle();
      steps.push({ op: "rerender", enabled, ...observe() });
    } else if (k < 0.92) {
      const by = pick(random, [5, 40, 100, 400, 1000]);
      skew += by;
      steps.push({ op: "skew", by, ...observe() });
    } else if (mounted) {
      await terminal.dispose();
      mounted = false;
      steps.push({ op: "unmount", ...observe() });
    }
  }
  if (mounted) await terminal.dispose();
  return { initial, steps };
}
const hook: unknown[] = [];
for (let i = 0; i < 160; i++) hook.push(await scenario(chance(0.8)));

writeGolden("ui", "logo_animation.json", {
  baseline,
  frames,
  poses,
  grids,
  offsetGrids,
  rowTexts,
  halfCells,
  svgs,
  colorChecks,
  gates,
  hook,
  constants: { duration: animation.STARTUP_ANIMATION_DURATION, noAnimationEnv: animation.NO_STARTUP_ANIMATION_ENV },
});
void num;

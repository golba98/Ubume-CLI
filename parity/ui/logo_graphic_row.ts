/**
 * Goldens for `StartupGraphicRow.tsx`: compact startup header rows (built by the reference's
 * `buildCompactStartupRows` for random intro items) drawn as graphical logo rows inside a
 * `ThemeProvider` and rendered by Ink's `renderToString` with full color at many widths. The
 * output carries the kitty placeholders, the image-id foreground and the metadata spans.
 */
import { int, load, oracle, pick, rng, writeGolden } from "../lib.ts";

process.env.FORCE_COLOR = "3";
const chalk = (await import(oracle("node_modules/chalk/source/index.js"))).default;
chalk.level = 3;
const React = (await import(oracle("node_modules/react/index.js"))).default;
const renderToString = (await import(oracle("node_modules/ink/build/render-to-string.js"))).default;
const { StartupGraphicRow } = await load("src/ui/render/StartupGraphicRow.tsx");
const branding = await load("src/ui/timeline/measure/startupBrandingRows.ts");
const animation = await load("src/ui/render/startupAnimation.ts");
const { THEMES, ThemeProvider } = await load("src/ui/theme.tsx");

const random = rng(80117);
const chance = (p: number) => random() < p;

const LABELS = [
  "Example Provider",
  "Local",
  "Long provider ".repeat(12),
  "漢字/👩🏽‍💻/é́",
  "模型 ".repeat(30),
  "\t tabbed\tlabel",
  "Context: ~24% used (estimate)",
  "",
  "/開発/👩🏽‍💻/".repeat(20),
];
const MIDDLE = [undefined, "provider", "model", "provider-model", "usage", "hidden"];
const SIZES = [
  { columns: 12, rows: 3, gap: 2 },
  { columns: 16, rows: 4, gap: 2 },
  { columns: 20, rows: 5, gap: 3 },
  { columns: 24, rows: 6, gap: 3 },
  { columns: 32, rows: 8, gap: 4 },
  { columns: 40, rows: 10, gap: 5 },
  { columns: 12, rows: 3, gap: 0 },
];
const IDS = [1, 255, 256, 0x123456, 0xffffff, 0xabcdef, 42];
const THEME_NAMES = Object.keys(THEMES);

const cases: unknown[] = [];
for (let i = 0; cases.length < 900 && i < 5000; i++) {
  const size = pick(random, SIZES);
  const intro: Record<string, unknown> = {
    version: pick(random, ["0.1.18", "9.8.7-dev local", "漢字"]),
    layoutMode: "compact",
    authLabel: "Authenticated",
    workspaceLabel: "project",
    logoStyle: pick(random, ["minimal", "simple"]),
    logoSize: size,
  };
  for (const key of ["providerLabel", "modelLabel", "startupModelLabel", "usageLabel"]) {
    if (chance(0.8)) intro[key] = pick(random, LABELS);
  }
  const middle = pick(random, MIDDLE);
  if (middle !== undefined) intro.middleLine = middle;
  intro.workspacePath = pick(random, ["~/project", ...LABELS]);
  const item = { key: `intro-${i}`, type: "intro", padded: chance(0.5), intro };
  const width = int(random, 40, 200);
  const frame = animation.STARTUP_LOGO_FRAMES[int(random, 0, 13)];
  const rows = branding.buildCompactStartupRows(item, width, frame) as { key: string }[];
  for (const row of rows) {
    const match = /-compact-(\d+)$/.exec(row.key);
    const index = match ? Number(match[1]) : -1;
    if (index < 0 || index >= size.rows || !chance(0.5)) continue;
    const imageId = pick(random, IDS);
    const padding = chance(0.8) ? 1 : int(random, 0, 3);
    const theme = pick(random, THEME_NAMES);
    const columns = chance(0.7) ? width : int(random, 1, 220);
    const output = renderToString(
      React.createElement(
        ThemeProvider,
        { theme },
        React.createElement(StartupGraphicRow, { row, imageId, index, padding, size }),
      ),
      { columns },
    );
    cases.push({ row, imageId, index, padding, size, theme, columns, output });
  }
}

writeGolden("ui", "logo_graphic_row.json", { cases });

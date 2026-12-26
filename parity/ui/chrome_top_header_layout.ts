/**
 * Goldens for the pure functions of `TopHeader.tsx`: `getHeaderHeroLayout`,
 * `selectHeaderLogo` and `measureTopHeaderRows` over every layout mode at widths and heights
 * on both sides of each threshold, header settings, update notices, row and column budgets
 * (fractional, negative, NaN and infinite included) and the logo environment switches; and
 * `shortenHeaderWorkspaceLabel` over hostile paths and widths.
 *
 * Numbers JSON cannot hold are written as the strings "NaN", "Infinity" and "-Infinity";
 * `null` stands for an argument left out.
 */
import { pick, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { layoutModule } from "./panel_lib.ts";
import { oracle } from "../lib.ts";

const header = await import(oracle("src/ui/chrome/TopHeader.tsx"));
const logos = await import(oracle("src/ui/render/logoVariants.ts"));
const settings = await import(oracle("src/config/settings.ts"));

const random = rng(0x4ead);

/** A number for JSON: non-finite values as strings, `undefined` as null. */
function num(value: number | undefined): number | string | null {
  if (value === undefined) return null;
  if (Number.isNaN(value)) return "NaN";
  if (value === Infinity) return "Infinity";
  if (value === -Infinity) return "-Infinity";
  return value;
}

function logoName(logo: readonly string[]): string {
  if (logo.length === 0) return "none";
  if (logo === logos.LOGO_LARGE || JSON.stringify(logo) === JSON.stringify(logos.LOGO_LARGE)) return "large";
  if (JSON.stringify(logo) === JSON.stringify(logos.LOGO_COMPACT)) return "compact";
  throw new Error(`unexpected logo ${JSON.stringify(logo)}`);
}

const ENVS: Record<string, string>[] = [{}, {}, {}, { UBUME_NO_ASCII_LOGO: "1" }, { UBUME_COMPACT_LOGO: "1" }, { UBUME_NO_ASCII_LOGO: "0" }];
function withEnv<T>(env: Record<string, string>, run: () => T): T {
  for (const key of ["UBUME_NO_ASCII_LOGO", "UBUME_COMPACT_LOGO", "UBUME_CHANNEL"]) delete process.env[key];
  Object.assign(process.env, env);
  try {
    return run();
  } finally {
    for (const key of Object.keys(env)) delete process.env[key];
  }
}

const COLS = [1, 8, 20, 33, 36, 40, 47, 48, 49, 60, 65, 70, 71, 72, 73, 74, 75, 76, 80, 94, 95, 96, 99, 100, 101, 105, 120, 129, 130, 131, 139, 140, 141, 180, 200, 300];
const ROWS = [1, 3, 8, 12, 13, 14, 16, 17, 18, 20, 21, 22, 23, 24, 25, 26, 29, 30, 35, 40, 60, 80];
const AVAILABLE_ROWS = [undefined, undefined, undefined, 0, 1, 2, 5, 6, 7, 8, 9, 10, 12, 13, 20, 7.5, -3, Number.NaN, Infinity];
const AVAILABLE_COLUMNS = [undefined, undefined, undefined, 30, 33, 34, 48, 60, 72, 73, 74, 100, 160, 0, -5, 50.5, 75.5, Number.NaN, Infinity];

function config() {
  const flags = Math.floor(random() * 16);
  return {
    ...settings.HEADER_CONFIG_DEFAULTS,
    showBrand: (flags & 1) !== 0,
    showAuthStatus: (flags & 2) !== 0,
    showWorkspace: (flags & 4) !== 0,
    showProvider: (flags & 8) !== 0,
    showModel: random() < 0.5,
    showContext: random() < 0.5,
  };
}

const heroCases: unknown[] = [];
for (const cols of COLS) {
  for (const rows of ROWS) {
    const snapshot = layoutModule.createLayoutSnapshot(cols, rows);
    const layouts = [{ cols: snapshot.cols, rows: snapshot.rows, mode: snapshot.mode }];
    // The shell forces the compact header on short terminals while an overlay is open.
    if (rows <= 24) layouts.push({ cols: Math.min(cols, 71), rows, mode: "compact" });
    if (random() < 0.3) layouts.push({ cols, rows, mode: pick(random, ["compact", "regular", "expanded"]) });
    for (const layout of layouts) {
      const count = 4;
      for (let i = 0; i < count; i++) {
        const headerConfig = i === 0 ? undefined : config();
        const hasUpdate = i === 0 ? undefined : random() < 0.5;
        const availableRows = i === 0 ? undefined : pick(random, AVAILABLE_ROWS);
        const availableColumns = i === 0 ? undefined : pick(random, AVAILABLE_COLUMNS);
        const metadataRows = pick(random, [undefined, 0, 1, 2, 3, 4, 5, 6]);
        const env = i === 0 ? {} : pick(random, ENVS);
        const result = withEnv(env, () => ({
          hero: header.getHeaderHeroLayout(layout, headerConfig, hasUpdate, availableRows, availableColumns),
          measured: header.measureTopHeaderRows(layout, headerConfig, hasUpdate, availableRows, availableColumns),
          logo: logoName(header.selectHeaderLogo(layout, availableRows, metadataRows, availableColumns)),
        }));
        heroCases.push({
          layout, headerConfig: headerConfig ?? null, hasUpdate: hasUpdate ?? null, availableRows: num(availableRows),
          availableColumns: num(availableColumns), metadataRows: metadataRows ?? null, env, ...result,
        });
      }
    }
  }
}

const LABELS = [
  "C:\\Development\\1-JavaScript\\13-Custom-CLI-Normal",
  "C:\\Development\\1-JavaScript\\13-Custom CLI\\packages\\really-long-subfolder\\nested\\workspace",
  "/home/me/projects/ubume", "/開発/👩🏽‍💻/long-workspace", "ubume", "雪の日本語プロジェクト/とても長いフォルダ名",
  "", "   ", "  /tmp/trailing///  ", "x".repeat(150), "/", "\\\\", "C:\\", "mixed/back\\slash/leaf", "mixed\\back/slash\\leaf",
  "/a/b/", "👩🏽‍💻👩🏽‍💻👩🏽‍💻", "/path/with/e\u0301\u0301combining", "\tTabbed/Path\t", "/x/" + "雪".repeat(30),
  "Ubume", "relative/path/to/a-very-long-folder-name-indeed",
];
const WIDTHS = [0, -1, 0.5, 1, 1.5, 2, 3, 4, 5, 8, 10, 11.5, 20, 24, 40, 100, Number.NaN, Infinity, -Infinity];
const shortenCases: unknown[] = [];
for (const label of LABELS) {
  for (const width of WIDTHS) {
    shortenCases.push({ label, width: num(width), output: header.shortenHeaderWorkspaceLabel(label, width) });
  }
}

writeGolden("ui", "chrome_top_header_layout.json", {
  runtime: runtimeInfo(),
  wordmarkLines: header.HEADER_WORDMARK_LINES,
  defaults: settings.HEADER_CONFIG_DEFAULTS,
  heroCases,
  shortenCases,
});

/**
 * Goldens for the startup logo layout: `logoVariants.ts` (every size and environment
 * override), `wordmarkArt.ts`, `startupLogoLayout.ts` and `responsiveHeader.ts`.
 *
 * `logo_layout.json` holds the variant choice for every terminal size from 0x0 to 250x90
 * under each environment, the wordmark helpers, the compact mark's size selection over a
 * dense sweep plus a hostile corpus, and a hostile header corpus. `logo_header_<style>.json` hold the
 * header allocation for every terminal size from 8x3 to 200x80 in each style, with the input
 * computed exactly as the reference's own header test computes it.
 *
 * Numbers that JSON cannot hold are written as the strings "NaN", "Infinity", "-Infinity".
 */
import { int, load, pick, rng, writeGolden } from "../lib.ts";

const variants = await load("src/ui/render/logoVariants.ts");
const wordmark = await load("src/ui/render/wordmarkArt.ts");
const layout = await load("src/ui/render/startupLogoLayout.ts");
const header = await load("src/ui/render/responsiveHeader.ts");
const { createLayoutSnapshot, getShellHeight, getShellWidth } = await load("src/ui/layout.ts");
const { measureBottomComposerRows } = await load("src/ui/chrome/composer/composerModel.ts");

const random = rng(1208);
const chance = (p: number) => random() < p;
const num = (value: number) => (Number.isFinite(value) ? value : String(value));

// ── Logo variants ──────────────────────────────────────────────────────────────────────────
const name = (logo: readonly string[]) =>
  logo === variants.LOGO_LARGE ? "L" : logo === variants.LOGO_MEDIUM ? "M" : logo === variants.LOGO_COMPACT ? "C" : logo.length === 0 ? "N" : "?";
const ENVS: Record<string, string>[] = [
  {},
  { UBUME_NO_ASCII_LOGO: "1" },
  { UBUME_COMPACT_LOGO: "1" },
  { UBUME_NO_ASCII_LOGO: "1", UBUME_COMPACT_LOGO: "1" },
  { UBUME_NO_ASCII_LOGO: "true", UBUME_COMPACT_LOGO: "0" },
  { UBUME_COMPACT_LOGO: " 1" },
  { CODEXA_NO_ASCII_LOGO: "1", CODEXA_COMPACT_LOGO: "1" },
];
const KEYS = ["UBUME_NO_ASCII_LOGO", "UBUME_COMPACT_LOGO", "CODEXA_NO_ASCII_LOGO", "CODEXA_COMPACT_LOGO"];
const COLS = [...Array.from({ length: 251 }, (_, i) => i), -1, 47.5, 71.99, 72.01, Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY];
const ROWS = [...Array.from({ length: 91 }, (_, i) => i), -1, 11.5, 34.9, Number.NaN, Number.POSITIVE_INFINITY];
const variantCases = ENVS.map((env) => {
  for (const key of KEYS) delete process.env[key];
  Object.assign(process.env, env);
  const result = {
    env,
    cols: COLS.map(num),
    rows: ROWS.map(num),
    byCols: COLS.map((cols) => name(variants.selectLogoVariant(cols))).join(""),
    // One string per column value: the viewport choice for each row value.
    byViewport: COLS.map((cols) => ROWS.map((rows) => name(variants.selectLogoVariantForViewport(cols, rows))).join("")),
  };
  for (const key of KEYS) delete process.env[key];
  return result;
});
const logos = {
  large: variants.LOGO_LARGE,
  medium: variants.LOGO_MEDIUM,
  compact: variants.LOGO_COMPACT,
  widths: [variants.LOGO_LARGE, variants.LOGO_MEDIUM, variants.LOGO_COMPACT, []].map(variants.getLogoWidth),
  breakpoints: [
    variants.LOGO_LARGE_MIN_COLS,
    variants.LOGO_MEDIUM_MIN_COLS,
    variants.LOGO_COMPACT_MIN_COLS,
    variants.LOGO_LARGE_MIN_ROWS,
    variants.LOGO_MEDIUM_MIN_ROWS,
    variants.LOGO_COMPACT_MIN_ROWS,
  ],
};

// ── Wordmark ───────────────────────────────────────────────────────────────────────────────
const wordmarkCases = {
  columns: wordmark.WORDMARK_COLUMNS,
  rows: wordmark.WORDMARK_ROWS,
  maxRows: wordmark.MAX_WORDMARK_ROWS,
  art: [...Array.from({ length: 12 }, (_, i) => i), 5.5, 6.0000001, -1, -6, Number.NaN, Number.POSITIVE_INFINITY].map((rows) => {
    try {
      return { rows: num(rows), ok: wordmark.wordmarkArt(rows) === variants.LOGO_LARGE };
    } catch (error) {
      return { rows: num(rows), err: `${(error as Error).name}: ${(error as Error).message}` };
    }
  }),
  bands: [] as unknown[],
};
for (const rows of [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 12, 4.5, 1.5, 7.5])
  for (let row = -1; row <= 13; row++) wordmarkCases.bands.push([row, rows, wordmark.wordmarkBand(row, rows)]);

// ── Compact mark size ──────────────────────────────────────────────────────────────────────
const sizeCode = (size: { columns: number; rows: number; gap: number } | null) => (size ? [size.columns, size.rows, size.gap] : null);
const terminal = (cols: number, rows: number, metadataRows = 3) => ({
  innerWidth: cols - 3,
  terminalRows: rows,
  availableRows: Math.max(10, rows - 1) - 5 - 2,
  metadataRows,
});
const sweep: unknown[] = [];
for (let cols = 1; cols <= 320; cols++) {
  const row: string[] = [];
  for (let rows = 1; rows <= 100; rows++) {
    const size = layout.selectStartupLogoSize(terminal(cols, rows));
    row.push(size ? `${size.columns}.${size.rows}.${size.gap}` : "-");
  }
  sweep.push(row.join(","));
}
const HOSTILE = [Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY, -1, 0, 0.5, 1, 2, 2.5, 3, 3.5, 39.9, 40, 40.1, 41, 100];
const anyNumber = () =>
  chance(0.25) ? pick(random, HOSTILE) : chance(0.5) ? int(random, -5, 400) : Math.round(random() * 40000) / 100 - 20;
const PREVIOUS = [null, { columns: 12, rows: 3, gap: 2 }, { columns: 32, rows: 8, gap: 4 }, { columns: 13, rows: 3, gap: 2 }, { columns: 12, rows: 4, gap: 2 }, { columns: 45, rows: 6, gap: 2 }, { columns: 44, rows: 6, gap: 2 }, { columns: 7, rows: 1, gap: 2 }];
const sizeCases: unknown[] = [];
for (let i = 0; i < 4000; i++) {
  const input = {
    innerWidth: anyNumber(),
    terminalRows: anyNumber(),
    availableRows: anyNumber(),
    metadataRows: chance(0.6) ? pick(random, [2, 3]) : anyNumber(),
    previous: pick(random, PREVIOUS),
  };
  sizeCases.push({
    input: [num(input.innerWidth), num(input.terminalRows), num(input.availableRows), num(input.metadataRows), input.previous],
    size: sizeCode(layout.selectStartupLogoSize(input)),
    budget: num(layout.startupLogoBudget(input.innerWidth, input.terminalRows)),
  });
}
const helpers: unknown[] = [];
for (const size of [null, { columns: 12, rows: 3, gap: 2 }, { columns: 16, rows: 4, gap: 2 }, { columns: 20, rows: 5, gap: 3 }, { columns: 40, rows: 10, gap: 5 }, { columns: 4, rows: 1, gap: 2 }])
  for (let metadataRows = 0; metadataRows <= 12; metadataRows++)
    helpers.push([
      size,
      metadataRows,
      layout.startupHeaderRows(size, metadataRows),
      layout.startupMetadataTop(size, metadataRows),
      layout.startupMetadataOffset(size),
    ]);
const layoutConstants = {
  base: layout.BASE_STARTUP_LOGO_SIZE,
  minWidth: layout.COMPACT_STARTUP_MIN_WIDTH,
  minMetadata: layout.MIN_METADATA_COLUMNS,
  minRows: layout.MIN_LOGO_ROWS,
  maxRows: layout.MAX_LOGO_ROWS,
};

// ── Header: hostile corpus ─────────────────────────────────────────────────────────────────
const plan = (result: {
  logo: string;
  size: { columns: number; rows: number; gap: number } | null;
  arrangement: string;
  metadataRows: number;
  metadataWidth: number;
  topRows: number;
  bottomRows: number;
  totalRows: number;
}) => [result.logo, sizeCode(result.size), result.arrangement, result.metadataRows, result.metadataWidth, result.topRows, result.bottomRows, result.totalRows];
const STYLES = ["normal", "minimal", "simple"] as const;
const headerCases: unknown[] = [];
for (let i = 0; i < 6000; i++) {
  const input = {
    innerWidth: anyNumber(),
    terminalRows: anyNumber(),
    availableRows: anyNumber(),
    metadataRows: chance(0.6) ? pick(random, [2, 3]) : anyNumber(),
    style: pick(random, STYLES),
    previous: pick(random, PREVIOUS),
    hideLogo: chance(0.1),
  };
  headerCases.push({
    input: [num(input.innerWidth), num(input.terminalRows), num(input.availableRows), num(input.metadataRows), input.style, input.previous, input.hideLogo],
    plan: plan(header.computeResponsiveHeader(input)),
  });
}

// ── Header inputs for the sizes the reference's header tests name ─────────────────────────
const NAMED_SIZES = [
  [100, 22], [100, 30], [140, 22], [80, 22], [100, 15], [60, 15], [40, 10], [160, 40], [200, 22], [80, 60], [240, 60],
  [300, 80], [120, 30], [140, 35], [200, 50], [90, 20], [80, 24], [80, 18], [70, 16], [50, 12], [30, 8],
];
const allocations = NAMED_SIZES.map(([cols, rows]) => {
  const snapshot = createLayoutSnapshot(cols, rows);
  const composer = measureBottomComposerRows({ layout: snapshot, uiState: { kind: "IDLE" }, value: "", cursor: 0 });
  return [cols, rows, Math.max(0, getShellWidth(cols) - 2), Math.max(0, getShellHeight(rows) - composer - 1 - header.HEADER_CONSTRAINTS.contentReserveRows)];
});

writeGolden("ui", "logo_layout.json", {
  allocations,
  variants: variantCases,
  logos,
  wordmark: wordmarkCases,
  sizeSweep: sweep,
  sizeCases,
  helpers,
  layoutConstants,
  headerConstraints: header.HEADER_CONSTRAINTS,
  headerCases,
});

// ── Header: every terminal size, as the reference's header test allocates it ──────────────
for (const style of STYLES) {
  const sizes: unknown[] = [];
  for (let cols = 8; cols <= 200; cols++)
    for (let rows = 3; rows <= 80; rows++) {
      const snapshot = createLayoutSnapshot(cols, rows);
      const composer = measureBottomComposerRows({ layout: snapshot, uiState: { kind: "IDLE" }, value: "", cursor: 0 });
      const metadataRows = cols % 7 === 0 ? 2 : 3;
      const input = {
        innerWidth: Math.max(0, getShellWidth(cols) - 2),
        terminalRows: rows,
        availableRows: Math.max(0, getShellHeight(rows) - composer - 1 - header.HEADER_CONSTRAINTS.contentReserveRows),
        metadataRows,
        style,
      };
      const first = header.computeResponsiveHeader(input);
      // A second allocation from the first one's size exercises the hysteresis path.
      const again = header.computeResponsiveHeader({ ...input, previous: first.size });
      sizes.push([cols, rows, input.innerWidth, input.availableRows, metadataRows, plan(first), plan(again)]);
    }
  writeGolden("ui", `logo_header_${style}.json`, { style, sizes });
}

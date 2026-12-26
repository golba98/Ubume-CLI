/**
 * Goldens for `TopHeader.tsx` as drawn: the real component rendered by the reference's Ink
 * with `renderToString`, in the three ways it is drawn.
 * - `bare`: alone at the terminal width, as the reference's own tests draw it;
 * - `main` and `overlay`: as AppShell draws it, in the content column with the row budget
 *   and width AppShell passes (an overlay on a short terminal forces the compact header);
 * - `region`: inside a parent box narrower than a 300 by 80 terminal, as the reference's
 *   "parent region" test draws it.
 * Every case sweeps each sign-in state, update notice, workspace label (long and short, CJK
 * and emoji), provider label, header setting, logo switch and theme across all terminal
 * sizes, including both sides of each layout boundary. Each case records the reference's
 * own measurement next to the frame.
 */
import { h, ink, layoutModule, SIZES, THEMES } from "./panel_lib.ts";
import { oracle, runtimeInfo, writeGolden } from "../lib.ts";

const header = await import(oracle("src/ui/chrome/TopHeader.tsx"));
const settings = await import(oracle("src/config/settings.ts"));
const themeModule = await import(oracle("src/ui/theme.tsx"));
const { HEADER_CONSTRAINTS } = await import(oracle("src/ui/render/responsiveHeader.ts"));

/** A number for JSON: non-finite values as strings, `undefined` as null. */
function num(value: number | undefined): number | string | null {
  if (value === undefined) return null;
  if (Number.isNaN(value)) return "NaN";
  if (value === Infinity) return "Infinity";
  if (value === -Infinity) return "-Infinity";
  return value;
}

const AUTH = ["authenticated", "checking", "unauthenticated", "unknown"];
const D = settings.HEADER_CONFIG_DEFAULTS;
const CONFIGS = [
  D,
  { ...D, showAuthStatus: true, showContext: true },
  { ...D, showBrand: true, showAuthStatus: true, showWorkspace: true, showProvider: true },
  { ...D, showBrand: false, showAuthStatus: false, showWorkspace: false, showProvider: false },
  { ...D, showWorkspace: false, showProvider: false },
  { ...D, showBrand: false, showProvider: false },
  { ...D, showBrand: false, showWorkspace: false },
  { ...D, showBrand: false, showAuthStatus: true },
  { ...D, showWorkspace: false },
  { ...D, showProvider: false, showModel: false },
];
const UPDATES = [
  null,
  { latestVersion: "1.0.3", currentVersion: "1.0.2" },
  null,
  { latestVersion: "0.2.0", currentVersion: "0.1.18", updateCommand: "bun add -g @golba98/ubume@latest" },
  { latestVersion: "2.0.0-beta.1+雪", currentVersion: "👩🏽‍💻", updateCommand: "" },
];
const WORKSPACES = [
  "C:\\Development\\1-JavaScript\\13-Custom CLI",
  "C:\\Development\\1-JavaScript\\13-Custom CLI\\packages\\really-long-subfolder\\nested\\workspace",
  "/home/me/projects/ubume",
  "/開発/👩🏽‍💻/long-workspace",
  "ubume",
  "雪の日本語プロジェクト/とても長いフォルダ名がここに続きます",
  "",
  "  /tmp/trailing///  ",
  "x".repeat(150),
];
const PROVIDERS = [
  "Ubume Core", null, "OpenAI Codex CLI", "Claude Code CLI", "Google", "Mistral Vibe CLI", "Local · LM Studio",
  "Local · Unsloth", "Codexa Native", "", "雪 Provider 👩🏽‍💻 with a very long name that keeps going and going",
];
const ENVS: Record<string, string>[] = [{}, {}, {}, {}, { UBUME_CHANNEL: "local-dev" }, {}, { UBUME_NO_ASCII_LOGO: "1" }, {}, { UBUME_COMPACT_LOGO: "1" }, {}, {}];
const EXTRA_SIZES: [number, number][] = [
  [72, 40], [73, 40], [74, 40], [71, 40], [95, 40], [94, 40], [65, 40], [50, 40], [48, 40], [130, 40], [129, 40],
  [180, 45], [300, 80], [100, 21], [140, 40], [105, 40], [76, 30], [85, 26], [100, 24], [100, 25], [100, 29],
];
const ALL_SIZES = [...SIZES, ...EXTRA_SIZES];

function withEnv<T>(env: Record<string, string>, run: () => T): T {
  for (const key of ["UBUME_NO_ASCII_LOGO", "UBUME_COMPACT_LOGO", "UBUME_CHANNEL"]) delete process.env[key];
  Object.assign(process.env, env);
  try {
    return run();
  } finally {
    for (const key of Object.keys(env)) delete process.env[key];
  }
}

interface Props {
  authState: string;
  workspaceLabel: string;
  layout: { cols: number; rows: number; mode: string };
  providerLabel: string | null;
  headerConfig: Record<string, boolean>;
  updateAvailable: Record<string, string> | null;
  availableRows?: number;
  availableColumns?: number;
}

function draw(theme: string, props: Props, env: Record<string, string>, wrapWidth: number | null, wrapRow: boolean, columns: number) {
  return withEnv(env, () => {
    const element = h(header.TopHeader, {
      authState: props.authState,
      workspaceLabel: props.workspaceLabel,
      layout: props.layout,
      runtimeSummary: props.providerLabel === null ? null : { providerLabel: props.providerLabel },
      headerConfig: props.headerConfig,
      updateAvailable: props.updateAvailable,
      availableRows: props.availableRows,
      availableColumns: props.availableColumns,
    });
    const wrapped = wrapWidth === null
      ? element
      : h(ink.Box, wrapRow ? { width: wrapWidth } : { flexDirection: "column", width: wrapWidth }, element);
    const frame = ink.renderToString(h(themeModule.ThemeProvider, { theme }, wrapped), { columns });
    const measured = header.measureTopHeaderRows(
      props.layout, props.headerConfig, !!props.updateAvailable, props.availableRows, props.availableColumns,
    );
    const mode = header.getHeaderHeroLayout(
      props.layout, props.headerConfig, !!props.updateAvailable, props.availableRows, props.availableColumns,
    ).mode;
    return { frame, measured, mode, drawn: frame === "" ? 0 : frame.split("\n").length };
  });
}

function record(cases: unknown[], variant: string, theme: string, props: Props, env: Record<string, string>, wrapWidth: number | null, wrapRow: boolean, columns: number) {
  const result = draw(theme, props, env, wrapWidth, wrapRow, columns);
  cases.push({
    variant, theme, env, wrapWidth, wrapRow, columns,
    props: { ...props, availableRows: num(props.availableRows), availableColumns: num(props.availableColumns) },
    ...result,
  });
}

const SWEEP = 11;
const files: Record<string, unknown[]> = { bare: [], main: [], overlay: [] };
ALL_SIZES.forEach(([cols, rows], sizeIndex) => {
  const snapshot = layoutModule.createLayoutSnapshot(cols, rows);
  const layout = { cols: snapshot.cols, rows: snapshot.rows, mode: snapshot.mode };
  const contentWidth = layoutModule.getContentWidth(cols);
  const shellHeight = layoutModule.getShellHeight(rows);
  const availableRows = Math.max(
    0,
    shellHeight - HEADER_CONSTRAINTS.defaultComposerRows - HEADER_CONSTRAINTS.overlayContentReserveRows - HEADER_CONSTRAINTS.liveSafetyRows,
  );
  for (let i = 0; i < SWEEP; i++) {
    const pickAt = <T,>(items: readonly T[], offset: number) => items[(i + offset * sizeIndex) % items.length]!;
    const base = {
      authState: pickAt(AUTH, 1),
      workspaceLabel: pickAt(WORKSPACES, 2),
      providerLabel: pickAt(PROVIDERS, 3),
      headerConfig: pickAt(CONFIGS, 1),
      updateAvailable: pickAt(UPDATES, 2),
    };
    const theme = THEMES[(i + sizeIndex) % THEMES.length]!;
    const env = pickAt(ENVS, 5);
    record(files.bare!, "bare", theme, { ...base, layout }, env, null, false, cols);
    record(files.main!, "main", theme, { ...base, layout, availableRows, availableColumns: contentWidth }, env, contentWidth, false, cols);
    const headerLayout = rows <= 24 ? { ...layout, cols: Math.min(cols, 71), mode: "compact" } : layout;
    record(files.overlay!, "overlay", theme, { ...base, layout: headerLayout, availableRows, availableColumns: contentWidth }, env, contentWidth, false, cols);
  }
});

// The reference's parent-region test: a 300 by 80 terminal, the header in a narrower box.
const region: unknown[] = [];
const big = layoutModule.createLayoutSnapshot(300, 80);
let regionIndex = 0;
for (const availableColumns of [30, 60, 100, 160, 72, 73, 75]) {
  for (const availableRows of [0, 1, 5, 8, 12, 20, 6, 7]) {
    const props: Props = {
      authState: AUTH[regionIndex % AUTH.length]!,
      workspaceLabel: "/開発/👩🏽‍💻/long-workspace",
      layout: { cols: big.cols, rows: big.rows, mode: big.mode },
      providerLabel: "Ubume Core",
      headerConfig: CONFIGS[1]!,
      updateAvailable: regionIndex % 3 === 2 ? null : UPDATES[1]!,
      availableRows,
      availableColumns,
    };
    record(region, "region", THEMES[regionIndex++ % THEMES.length]!, props, {}, availableColumns, true, 300);
  }
}
// Every theme at the three arrangements with an update notice.
for (const theme of THEMES) {
  for (const [cols, rows] of [[140, 40], [100, 40], [73, 40], [60, 20]] as const) {
    const snapshot = layoutModule.createLayoutSnapshot(cols, rows);
    record(region, "themes", theme, {
      authState: "authenticated", workspaceLabel: "C:\\Development\\1-JavaScript\\13-Custom CLI",
      layout: { cols: snapshot.cols, rows: snapshot.rows, mode: snapshot.mode }, providerLabel: "Claude Code CLI",
      headerConfig: CONFIGS[1]!, updateAvailable: UPDATES[1]!,
    }, {}, null, false, cols);
  }
}

for (const [name, cases] of Object.entries({ ...files, region })) {
  writeGolden("ui", `chrome_top_header_frames_${name}.json`, { runtime: runtimeInfo(), cases });
}
const all = [...Object.values(files).flat(), ...region] as { measured: number; drawn: number; mode: string }[];
const modes: Record<string, number> = {};
for (const entry of all) modes[entry.mode] = (modes[entry.mode] ?? 0) + 1;
const differ = all.filter((entry) => entry.measured !== entry.drawn).length;
console.log(`${all.length} frames; modes ${JSON.stringify(modes)}; measured differs from drawn in ${differ}`);

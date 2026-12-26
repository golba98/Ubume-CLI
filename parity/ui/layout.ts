/**
 * Goldens for `ubume_ui::layout`: shell and content sizes and the row budget for every
 * terminal size from 0x0 to 200x80 (and an unreported size), plus seeded parameter corpora.
 */
import { int, load, rng, writeGolden } from "../lib.ts";

const layout = await load("src/ui/layout.ts");

type Dim = number | null;
const dim = (value: Dim): number | undefined => (value === null ? undefined : value);
const modes = ["compact", "regular", "expanded"];
const headerModes = ["large", "compact", "tiny"];

// biome-ignore lint/suspicious/noExplicitAny: reference objects are untyped here.
function budgetRow(budget: any): number[] {
  const chrome = budget.bottomChromeBudget;
  return [
    modes.indexOf(budget.mode), budget.rows, budget.cols, budget.headerRows, budget.headerGapRows,
    budget.panelStagePaddingY, budget.activePanelRows, budget.activePanelCols, chrome.runtimeMetadataRows,
    chrome.composerRows, chrome.transientStatusRows, chrome.bottomPaddingRows, chrome.totalRows, budget.composerRows,
    Number(budget.showNormalLogo), Number(budget.showCompactHeader), Number(budget.placeMetadataBesideLogo),
    Number(budget.placeMetadataBelowLogo), budget.transcriptRows, budget.panelRows, Number(budget.showPanelColumnHeaders),
  ];
}

// biome-ignore lint/suspicious/noExplicitAny: reference objects are untyped here.
function viewportRow(viewport: any): (number | null)[] {
  return [
    viewport.cols, viewport.rows, modes.indexOf(viewport.mode), viewport.rawCols ?? null, viewport.rawRows ?? null,
    viewport.contentWidth, Number(viewport.isCramped), Number(viewport.unstable), viewport.layoutEpoch,
    Number(viewport.isResizing),
  ];
}

function withLogoEnv<T>(noLogo: boolean, run: () => T): T {
  if (noLogo) process.env.UBUME_NO_ASCII_LOGO = "1";
  else delete process.env.UBUME_NO_ASCII_LOGO;
  try {
    return run();
  } finally {
    delete process.env.UBUME_NO_ASCII_LOGO;
  }
}

const random = rng(20261208);
const maybe = <T>(value: () => T, chance = 0.3): T | null => (random() < chance ? null : value());
const randomDim = (max: number): Dim => {
  const roll = random();
  if (roll < 0.06) return null;
  if (roll < 0.12) return 0;
  return int(random, 1, max);
};

// Every size, default parameters. Row and column lists start with the unreported size.
const colsAxis: Dim[] = [null, ...Array.from({ length: 201 }, (_, index) => index)];
const rowsAxis: Dim[] = [null, ...Array.from({ length: 81 }, (_, index) => index)];
const widths = colsAxis.map((cols) => [layout.getShellWidth(dim(cols)), layout.getContentWidth(dim(cols))]);
const heights = rowsAxis.map((rows) => layout.getShellHeight(dim(rows)));
const grid = colsAxis.map((cols) =>
  rowsAxis.map((rows) => budgetRow(layout.computeAppLayoutBudget({ cols: dim(cols), rows: dim(rows) }))),
);

const budgets = Array.from({ length: 8000 }, () => {
  const params = {
    cols: randomDim(260),
    rows: randomDim(100),
    composerRows: maybe(() => int(random, 0, 14)),
    panelHintRows: random() < 0.5 ? 0 : int(random, 0, 6),
    headerRows: maybe(() => int(random, 0, 14)),
    headerGapRows: maybe(() => int(random, 0, 4)),
    noLogo: random() < 0.2,
  };
  const budget = withLogoEnv(params.noLogo, () =>
    layout.computeAppLayoutBudget({
      cols: dim(params.cols),
      rows: dim(params.rows),
      composerRows: params.composerRows ?? undefined,
      panelHintRows: params.panelHintRows,
      headerRows: params.headerRows ?? undefined,
      headerGapRows: params.headerGapRows ?? undefined,
    }),
  );
  return { ...params, budget: budgetRow(budget) };
});

const startup = Array.from({ length: 5000 }, () => {
  const params = { cols: randomDim(200), rows: randomDim(80), introRows: int(random, 0, 16), composerRows: int(random, 0, 9) };
  const mode = layout.resolveStartupHeaderMode({ ...params, cols: dim(params.cols), rows: dim(params.rows) });
  return [params.cols, params.rows, params.introRows, params.composerRows, headerModes.indexOf(mode)];
});

const usable = Array.from({ length: 1500 }, () => {
  const cols = randomDim(260);
  const reserved = int(random, 0, 300);
  return [cols, reserved, layout.getUsableShellWidth(dim(cols), reserved)];
});

// Sequences of resize notifications, some of them unusable sizes.
const sequences = Array.from({ length: 400 }, () => {
  const first = [randomDim(220), randomDim(90)] as const;
  let viewport = layout.createTerminalViewport(dim(first[0]), dim(first[1]));
  const steps = Array.from({ length: 14 }, () => {
    const cols = randomDim(220);
    const rows = randomDim(90);
    const resizing = random() < 0.3;
    viewport = layout.advanceTerminalViewport(viewport, dim(cols), dim(rows), resizing);
    return { cols, rows, resizing, viewport: viewportRow(viewport) };
  });
  return {
    cols: first[0],
    rows: first[1],
    snapshot: viewportRow(layout.createLayoutSnapshot(dim(first[0]), dim(first[1]))),
    viewport: viewportRow(layout.createTerminalViewport(dim(first[0]), dim(first[1]))),
    steps,
  };
});

const panelLayout = () => ({ mode: modes[int(random, 0, 2)], availableRows: int(random, 0, 60), availableCols: int(random, 0, 220) });
const pickers = Array.from({ length: 5000 }, () => {
  const cols = int(random, 1, 240);
  const rows = int(random, 1, 90);
  const snapshot = layout.createLayoutSnapshot(cols, rows);
  const input = {
    layout: maybe(() => ({ cols, rows, mode: snapshot.mode }), 0.15),
    contentWidth: maybe(() => snapshot.contentWidth, 0.4),
    panelLayout: maybe(panelLayout, 0.75),
    contextPanelLayout: maybe(panelLayout, 0.6),
    activePanelLayout: maybe(
      () => ({ width: int(random, 0, 240), height: int(random, 0, 60), availableRows: int(random, 0, 60), availableCols: int(random, 0, 240) }),
      0.6,
    ),
    availableRows: maybe(() => int(random, 0, 60), 0.6),
    minPanelWidth: int(random, 0, 60),
    minAvailableCols: int(random, 0, 60),
    noLogo: random() < 0.15,
  };
  const geometry = withLogoEnv(input.noLogo, () =>
    layout.resolvePickerPanelGeometry({
      layout: input.layout ? { ...input.layout, contentWidth: input.contentWidth ?? undefined } : undefined,
      panelLayout: input.panelLayout ?? undefined,
      contextPanelLayout: input.contextPanelLayout ?? undefined,
      activePanelLayout: input.activePanelLayout ?? undefined,
      availableRows: input.availableRows ?? undefined,
      minPanelWidth: input.minPanelWidth,
      minAvailableCols: input.minAvailableCols,
    }),
  );
  return {
    ...input,
    geometry: [
      geometry.shellWidth, modes.indexOf(geometry.panelLayout.mode), geometry.panelLayout.availableRows,
      geometry.panelLayout.availableCols, geometry.panelWidth, geometry.innerWidth,
    ],
  };
});

writeGolden("ui", "layout.json", {
  constants: {
    minTerminalCols: layout.MIN_TERMINAL_COLS,
    minTerminalRows: layout.MIN_TERMINAL_ROWS,
    minViewportCols: layout.MIN_VIEWPORT_COLS,
    minViewportRows: layout.MIN_VIEWPORT_ROWS,
    resizeIntervalMs: layout.RESIZE_INTERVAL_MS,
    transcriptContentIndent: layout.transcriptContentIndent,
  },
  widths,
  heights,
  grid,
  budgets,
  startup,
  usable,
  sequences,
  pickers,
});

/**
 * Goldens for `timeline/measure/startupBrandingRows.ts`: the compact (Minimal / Simple)
 * startup header rows for random intro items (hostile labels, every middle-line mode, absent,
 * null and responsive mark sizes, header allocations) at random widths and animation frames.
 *
 * Items are built directly in the shape of `IntroRenderTimelineItem`; `undefined` fields are
 * left out and `null` fields are written as null.
 */
import { int, load, pick, rng, writeGolden } from "../lib.ts";

const branding = await load("src/ui/timeline/measure/startupBrandingRows.ts");
const animation = await load("src/ui/render/startupAnimation.ts");
const header = await load("src/ui/render/responsiveHeader.ts");

const random = rng(77003);
const chance = (p: number) => random() < p;

const LABELS = [
  "Example Provider",
  "Local",
  "Long provider ".repeat(12),
  "Prov\x1b[31mider\nwith newline",
  "bad\x07provider\x1b[31m\nnext",
  "~/multi\nline/ path end\r",
  "漢字/👩🏽‍💻/é́",
  "模型 ".repeat(30),
  "é́",
  "\t tabbed\tlabel",
  "Context: ~24% used (estimate)",
  "",
  " ",
  "\x1b]0;title\x07after",
  "a​b c",
  "/開発/👩🏽‍💻/".repeat(20),
];
const VERSIONS = ["0.1.18", "9.8.7-dev local", "", "1.0\n2", "x".repeat(80), "漢字"];
const MIDDLE = [undefined, "provider", "model", "provider-model", "usage", "hidden"];
const STYLES = [undefined, "minimal", "simple", "minimal", "simple", "normal"];
const SIZES = [
  undefined,
  null,
  { columns: 12, rows: 3, gap: 2 },
  { columns: 16, rows: 4, gap: 2 },
  { columns: 20, rows: 5, gap: 3 },
  { columns: 24, rows: 6, gap: 3 },
  { columns: 32, rows: 8, gap: 4 },
  { columns: 40, rows: 10, gap: 5 },
  { columns: 12, rows: 3, gap: 0 },
];
const label = () => {
  const k = random();
  return k < 0.15 ? undefined : k < 0.25 ? null : pick(random, LABELS);
};
const set = (target: Record<string, unknown>, key: string, value: unknown) => {
  if (value !== undefined) target[key] = value;
};

const cases: unknown[] = [];
for (let i = 0; i < 2200; i++) {
  const intro: Record<string, unknown> = {
    version: pick(random, VERSIONS),
    layoutMode: pick(random, ["compact", "regular", "expanded"]),
    authLabel: "Authenticated",
    workspaceLabel: "project",
  };
  set(intro, "providerLabel", label());
  set(intro, "modelLabel", label());
  set(intro, "middleLine", pick(random, MIDDLE));
  set(intro, "startupModelLabel", label());
  set(intro, "usageLabel", label());
  set(intro, "workspacePath", chance(0.8) ? pick(random, ["~/project", ...LABELS]) : chance(0.5) ? null : undefined);
  set(intro, "logoStyle", pick(random, STYLES));
  set(intro, "logoSize", pick(random, SIZES));
  if (chance(0.4)) {
    const plan = header.computeResponsiveHeader({
      innerWidth: int(random, 0, 200),
      terminalRows: int(random, 1, 80),
      availableRows: int(random, 0, 40),
      metadataRows: pick(random, [2, 3]),
      style: pick(random, ["normal", "minimal", "simple"]),
    });
    if (chance(0.3)) plan.metadataRows = int(random, 0, 4);
    if (chance(0.3)) plan.totalRows = int(random, 0, 12);
    intro.headerLayout = plan;
  }
  const item = { key: `intro-${i}`, type: "intro", padded: chance(0.5), intro };
  const width = chance(0.15) ? int(random, 0, 45) : int(random, 1, 180);
  const frame = chance(0.4) ? undefined : int(random, 0, 13);
  const rows = branding.buildCompactStartupRows(item, width, frame === undefined ? undefined : animation.STARTUP_LOGO_FRAMES[frame]);
  cases.push({ item, width, frame: frame ?? null, rows });
}

// The Minimal and Simple wrappers.
const wrappers: unknown[] = [];
for (let i = 0; i < 100; i++) {
  const intro: Record<string, unknown> = { version: "0.1.18", layoutMode: "expanded", authLabel: "", workspaceLabel: "" };
  set(intro, "providerLabel", label());
  set(intro, "middleLine", pick(random, MIDDLE));
  set(intro, "workspacePath", pick(random, LABELS));
  set(intro, "logoStyle", pick(random, STYLES));
  set(intro, "logoSize", pick(random, SIZES));
  const item = { key: `wrap-${i}`, type: "intro", padded: false, intro };
  const width = int(random, 1, 160);
  wrappers.push({
    item,
    width,
    minimal: branding.buildMinimalStartupRows(item, width),
    simple: branding.buildSimpleStartupRows(item, width),
  });
}

writeGolden("ui", "logo_branding_rows.json", { offset: branding.STARTUP_METADATA_OFFSET, cases, wrappers });

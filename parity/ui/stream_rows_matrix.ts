/**
 * Goldens for `buildNativeTranscriptParts` over hand-assembled render items: runs put together
 * from the lifecycle functions in every combination (reasoning, tools in every status including
 * declined, response segments, plans, failures, cancellations, legacy runs without stream items,
 * runs with no events at all), turns that are padded or not, every opacity and run phase, a
 * pending question, standalone events and the startup intro, at the widths where the code
 * changes behaviour, in verbose and compact mode, with and without a workspace root. Each case
 * is built several times on one warm set of caches and the sequence of builds is the check.
 *
 *   bun parity/ui/stream_rows_matrix.ts
 */
import { isolate, load, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { clock, hostile, int, type Json, makeGenerators, Pool, pick, WIDTHS } from "./stream_rows_corpus.ts";

isolate();
for (const key of Object.keys(process.env)) if (key.startsWith("UBUME_") && key.includes("LOGO")) delete process.env[key];
const lifecycle = await load("src/session/chatLifecycle.ts");
const measure = await load("src/ui/timeline/timelineMeasure.ts");
const { createTestRuntime } = await load("src/test/runtimeTestUtils.ts");
const header = await load("src/ui/render/responsiveHeader.ts");
const runtime = createTestRuntime();

const FILES = 4;
const CASES_PER_FILE = 36;
const random = rng(20262202);
const chance = (probability: number) => random() < probability;

const { randomRun, turnItem, eventItem } = makeGenerators(random, lifecycle, runtime);

function introItem(): Json {
  const intro: Json = {
    version: pick(random, ["0.1.18", "0.1.18-dev local", "9.9.9"]),
    layoutMode: pick(random, ["compact", "regular", "expanded"]),
    authLabel: pick(random, ["Authenticated", "Signed out", "Checking"]),
    workspaceLabel: pick(random, ["project", "/home/u/project", "漢字/日本語", "x".repeat(100)]),
    providerLabel: pick(random, [null, "Codex CLI", "Claude Code"]),
    logoStyle: pick(random, ["normal", "normal", "minimal", "simple"]),
    startupHeaderMode: pick(random, ["large", "compact", "tiny"]),
  };
  if (intro.logoStyle !== "normal") {
    intro.logoSize = pick(random, [undefined, null, { columns: 12, rows: 3, gap: 2 }]);
    intro.middleLine = pick(random, ["provider", "model", "usage"]);
    intro.modelLabel = pick(random, [null, "gpt-5"]);
    intro.workspacePath = pick(random, [null, "~/project"]);
  }
  if (chance(0.5)) {
    intro.headerLayout = header.computeResponsiveHeader({
      innerWidth: int(random, 20, 160), terminalRows: int(random, 10, 60), availableRows: int(random, 4, 30),
      metadataRows: pick(random, [1, 2, 3]), style: intro.logoStyle,
    });
  }
  return { key: "ubume-intro", type: "intro", padded: true, intro };
}

function stripRuntime(item: Json): Json {
  if (item.type === "turn" && item.item.run) return { ...item, item: { ...item.item, run: { ...item.item.run, runtime: undefined } } };
  return item;
}

for (let file = 0; file < FILES; file += 1) {
  const pool = new Pool();
  const cases: Json[] = [];
  for (let c = 0; c < CASES_PER_FILE; c += 1) {
    measure.__clearTimelineMeasureCachesForTests();
    const items: Json[] = [];
    if (chance(0.15)) items.push(introItem());
    const turns = int(random, 1, 3);
    for (let t = 1; t <= turns; t += 1) {
      items.push(turnItem(t, t === turns && chance(0.6) ? "running" : "done"));
      if (chance(0.15)) items.push(eventItem(900 + t));
    }
    if (chance(0.1)) items.push(eventItem(990));
    const builds: Json[] = [];
    let lastParts: Json = {};
    const baseWidth = pick(random, [...WIDTHS, int(random, 10, 200)]);
    let width = baseWidth;
    let verbose = chance(0.5);
    let root: string | null = chance(0.5) ? "/work/space" : null;
    for (let b = 0; b < int(random, 3, 6); b += 1) {
      // Each build changes one option, or none (a rebuild on the warm caches).
      const change = pick(random, ["width", "verbose", "root", "none", "none"]);
      if (change === "width") width = pick(random, [...WIDTHS, int(random, 1, 220)]);
      else if (change === "verbose") verbose = !verbose;
      else if (change === "root") root = root ? null : "/work/space";
      const parts = measure.buildNativeTranscriptParts(items, { totalWidth: width, verboseMode: verbose, workspaceRoot: root, debugLabel: "parity" });
      lastParts = parts;
      builds.push({ width, verbose, root, out: pool.parts(parts) });
    }
    // A cold build of the last configuration must equal the warm one.
    measure.__clearTimelineMeasureCachesForTests();
    const last = builds[builds.length - 1]!;
    const cold = measure.buildNativeTranscriptParts(items, { totalWidth: last.width, verboseMode: last.verbose, workspaceRoot: last.root, debugLabel: "parity" });
    if (JSON.stringify(cold) !== JSON.stringify(lastParts)) console.error(`warm/cold differ: file ${file} case ${c}`);
    cases.push({ items: items.map(stripRuntime).map((item) => JSON.parse(JSON.stringify(item))), builds });
  }
  writeGolden("ui", `stream_rows_matrix_${file}.json`, {
    runtime: runtimeInfo(),
    runRuntime: runtime,
    rows: pool.rows,
    cases,
  });
}

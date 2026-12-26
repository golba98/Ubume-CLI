/**
 * Goldens for the plain-actions render diagnostic (`UBUME_DEBUG_PLAIN_ACTIONS=1`), which makes
 * `buildActionEventRows` draw one uncached row per action. The flag is read once per process by
 * the reference, so these cases come from a process that has it on.
 *
 *   bun parity/ui/stream_rows_plain.ts
 */
process.env.UBUME_DEBUG_PLAIN_ACTIONS = "1";
import { isolate, load, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { COMMANDS, encodeRows, int, type Json, pick, SUMMARIES, WIDTHS } from "./stream_rows_corpus.ts";

isolate();
process.env.UBUME_DEBUG_PLAIN_ACTIONS = "1";
const streamRows = await load("src/ui/timeline/measure/streamRows.ts");
const renderDebug = await load("src/core/perf/renderDebug.ts");
if (!renderDebug.isPlainActionsDebugEnabled()) throw new Error("the plain actions flag is off");
const random = rng(20262204);
const chance = (probability: number) => random() < probability;

const cases: Json[] = [];
for (let i = 0; i < 400; i += 1) {
  const status = pick(random, ["running", "completed", "failed", "declined"]);
  const tool: Json = { id: `tool-${i}`, command: pick(random, COMMANDS), status, startedAt: 10 };
  if (status !== "running") tool.completedAt = 10 + pick(random, [0, 999, 1500, 61000]);
  if (chance(0.4)) tool.summary = pick(random, SUMMARIES);
  const params = { keyPrefix: `turn-1-action-${i}`, width: pick(random, [...WIDTHS, int(random, 1, 220)]), borderTone: "borderActive", verbose: chance(0.5), isLive: chance(0.5), streamSeq: i };
  const rows = streamRows.buildActionEventRows({ ...params, event: { kind: "action", streamSeq: i, tool } });
  cases.push({ tool, params, rows: encodeRows(rows) });
}
writeGolden("ui", "stream_rows_plain.json", { runtime: runtimeInfo(), cases });

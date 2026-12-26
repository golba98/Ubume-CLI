/**
 * Goldens for `ubume_core::perf::profiler::build_summary`: the session performance report for
 * random sessions, with marks that land on rounding ties, missing marks, fractional counters
 * and metadata of every JSON type.
 */
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";

isolate();
const { buildSummary } = await import(oracle("src/core/perf/profiler.ts"));

const random = rng(8122026);
const LABELS = [
  "submit", "dispatch_start", "provider_run_start", "exec_resolve_start", "exec_resolve_end", "caps_probe_start",
  "caps_probe_end", "spawn_done", "first_chunk", "first_render", "last_chunk", "response_cb_start", "snapshot_start",
  "snapshot_end", "finalize_start", "finalize_done", "custom", "7",
];

function mark(): number {
  return pick(random, [
    0, 0.5, 1.5, 2.5, -0.5, -1.5, 1e-9, 12.499999, 12.5, 100.25, 99999.5, 1e7 + 0.5, 1e21, 2 ** 53 + 2,
    int(random, 0, 100000) / pick(random, [1, 2, 4, 8, 10, 1000]),
  ]);
}

function number(): number {
  return pick(random, [0, 1, 7, 2.5, -3, 1e21, 1e-7, 0.1 + 0.2, int(random, 0, 1000)]);
}

function metaValue(depth: number): unknown {
  const roll = random();
  if (roll < 0.3) return pick(random, ["", "done", "é 😀", "a,b", "line\nbreak"]);
  if (roll < 0.5) return number();
  if (roll < 0.6) return random() < 0.5;
  if (roll < 0.7) return null;
  if (depth > 2) return "deep";
  if (roll < 0.85) return Array.from({ length: int(random, 0, 3) }, () => metaValue(depth + 1));
  return Object.fromEntries(Array.from({ length: int(random, 0, 2) }, (_, i) => [`k${i}`, metaValue(depth + 1)]));
}

const cases = Array.from({ length: 600 }, () => {
  const marks: Record<string, number> = {};
  for (const label of LABELS) if (random() < 0.6) marks[label] = mark();
  const counters: Record<string, number> = {};
  for (const name of ["chunks", "flushes", "progress_updates", "other"]) if (random() < 0.6) counters[name] = number();
  const accumulations: Record<string, number> = {};
  if (random() < 0.6) accumulations.sanitize_ms = mark();
  const metadata: Record<string, unknown> = {};
  for (let i = int(random, 0, 4); i > 0; i -= 1) {
    metadata[pick(random, ["status", "reasoning", "content_length", "fast_cleanup", "elapsed_wall_ms", "3", "é"])] = metaValue(0);
  }
  const session = JSON.parse(
    JSON.stringify({ runId: pick(random, ["1", "run"]), marks, counters, accumulations, metadata }),
  );
  return { session, summary: buildSummary(session) };
});

writeGolden("core", "perf_summary.json", { cases });

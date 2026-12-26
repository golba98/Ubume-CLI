/**
 * Goldens for `ubume_core::session::live_render_scheduler`: generated update streams with
 * generated arrival times through the reference's `createLiveRenderScheduler`, driven by the
 * reference's fake clock (`src/test/fakeClock.ts`) with `performance.now` reading the same
 * clock.
 *
 * Each trace lists operations at times in milliseconds (enqueue an update, flush now,
 * cancel) and records, after each, whether updates are pending, when the pending timer is
 * due, and what `flushNow` returned. Every flush is recorded with its time and batch, and
 * the statistics at the end. Before each operation the clock advances to its time, firing
 * every timer due by then, as the Rust replay's polling does.
 */
import { int, load, pick, rng, writeGolden } from "../lib.ts";
import { fileActivity, thinkingText, toolActivity } from "./session_reducers_corpus.ts";
import { text } from "./session_model_corpus.ts";

const scheduler = await load("src/session/liveRenderScheduler.ts");
const fakeClock = await load("src/test/fakeClock.ts");

const random = rng(2026_12_11);

function update(): Record<string, unknown> {
  const roll = random();
  if (roll < 0.35) return { type: "assistant", chunk: pick(random, ["Hello", " world", "", "\n", text(random)]) };
  if (roll < 0.45) return { type: "plan", chunk: pick(random, ["1. Inspect\n", "", text(random)]) };
  if (roll < 0.7) {
    return {
      type: "progress",
      update: { id: pick(random, ["p1", "p2", "p3"]), source: pick(random, ["reasoning", "todo", "stdout"]), text: thinkingText(random, int(random, 1, 3)) },
    };
  }
  if (roll < 0.9) return { type: "tool", activity: toolActivity(random, `tool-${int(random, 1, 4)}`) };
  return { type: "activity", activity: fileActivity(random) };
}

const clone = <T>(value: T): T => JSON.parse(JSON.stringify(value));

const traces = [];
for (let index = 0; index < 200; index += 1) {
  const clock = fakeClock.createFakeClock();
  performance.now = () => clock.now();
  const assistantFlushMs = index % 5 === 0 ? int(random, 0, 120) : 50;
  const progressOnlyFlushMs = index % 5 === 0 ? int(random, 0, 300) : 175;
  const flushes: { at: number; updates: unknown }[] = [];
  const live = scheduler.createLiveRenderScheduler({
    assistantFlushMs,
    progressOnlyFlushMs,
    flush: (updates: unknown[]) => flushes.push({ at: clock.now(), updates: clone(updates) }),
    setTimer: clock.setTimer,
    clearTimer: clock.clearTimer,
  });

  const ops: Record<string, unknown>[] = [];
  let at = 0;
  const length = int(random, 1, 120);
  for (let step = 0; step < length; step += 1) {
    // Bursts of updates in the same millisecond, pauses, and long gaps.
    const gap = random();
    at += gap < 0.3 ? 0 : gap < 0.85 ? int(random, 1, 60) : int(random, 60, 600);
    await clock.advance(at - clock.now());
    const roll = random();
    const op: Record<string, unknown> = { at };
    if (roll < 0.9) {
      op.op = "enqueue";
      op.update = update();
      live.enqueue(clone(op.update));
    } else if (roll < 0.96) {
      op.op = "flushNow";
      op.flushed = live.flushNow();
    } else {
      op.op = "cancel";
      live.cancel();
    }
    op.pending = live.hasPendingUpdates();
    const timers = clock.pending();
    op.deadline = timers.length > 0 ? timers[0].at : null;
    op.timers = timers.length;
    ops.push(op);
  }
  const end = at + 1_000;
  await clock.advance(end - clock.now());
  traces.push({ assistantFlushMs, progressOnlyFlushMs, ops, end, flushes, stats: live.getStats() });
}

writeGolden("core", "session_reducers_scheduler.json", { traces });

/**
 * Goldens for `core/version/updateScheduler.ts`: `computeNextCheckDelay` over policies,
 * failure counts and jitter values (hostile ones included); the verified and equivalent
 * result predicates; and seeded scripts of start, manual checks, clock advances and disposal
 * against queued registry outcomes. After every step a script records the snapshot, the armed
 * timer, the published results and the trace events, so the Rust scheduler must take the same
 * decisions in the same order.
 *
 * Numbers that can be `NaN` or infinite are recorded with `String(n)`.
 */
import { int, oracle, pick, rng, writeGolden } from "../lib.ts";

const scheduler = await import(oracle("src/core/version/updateScheduler.ts"));
const { createFakeClock, settle } = await import(oracle("src/test/fakeClock.ts"));
const settings = await import(oracle("src/config/settings.ts"));

const random = rng(8_122_026);
const MINUTE = 60_000;

const POLICIES = [
  scheduler.DEFAULT_UPDATE_CHECK_POLICY,
  { successIntervalMs: 1000, initialRetryDelayMs: 10, maxRetryDelayMs: 100_000, jitterRatio: 0.5 },
  { successIntervalMs: 0, initialRetryDelayMs: 0, maxRetryDelayMs: 0, jitterRatio: 0 },
  { successIntervalMs: 1.5, initialRetryDelayMs: 0.4, maxRetryDelayMs: 7.7, jitterRatio: 1 },
  { successIntervalMs: 1e300, initialRetryDelayMs: 1e300, maxRetryDelayMs: 1e308, jitterRatio: 0.1 },
  { successIntervalMs: 60_000, initialRetryDelayMs: 1, maxRetryDelayMs: 1e12, jitterRatio: 2 },
  { successIntervalMs: 60_000, initialRetryDelayMs: 1000, maxRetryDelayMs: 1e15, jitterRatio: -0.5 },
];
const FAILURES = [0, 1, 2, 3, 5, 6, 7, 10, 20, 30, 31, 32, 40, 1000, -1, -100, 1.5, 0.5];
const RANDOMS = [0, 0.5, 0.999999, 1, -1, 2, 0.123456789, 0.05, 0.95, 1e-12];

const delays: unknown[] = [];
for (const policy of POLICIES) {
  for (const failures of FAILURES) {
    for (const value of RANDOMS) {
      delays.push({ policy, failures, random: value, delay: String(scheduler.computeNextCheckDelay(policy, failures, () => value)) });
    }
  }
}
for (const failures of [1, 2, 3]) {
  delays.push({ policy: POLICIES[0], failures, random: "NaN", delay: String(scheduler.computeNextCheckDelay(POLICIES[0], failures, () => Number.NaN)) });
}

const SAMPLE_RESULTS = [
  null,
  { status: "up-to-date", currentVersion: "0.1.9", latestVersion: "0.1.9", checkedAt: 1, source: "npm" },
  { status: "update-available", currentVersion: "0.1.9", latestVersion: "0.1.11", checkedAt: 1, source: "npm" },
  { status: "update-available", currentVersion: "0.1.9", latestVersion: "0.1.11", checkedAt: 99, source: "cache" },
  { status: "update-available", currentVersion: "0.1.9", latestVersion: "0.1.12", checkedAt: 1, source: "npm" },
  { status: "update-available", currentVersion: "0.1.8", latestVersion: "0.1.11", checkedAt: 1 },
  { status: "unknown", currentVersion: "0.1.9", latestVersion: "banana", checkedAt: 1, source: "npm" },
  { status: "error", currentVersion: "0.1.9", latestVersion: null, errorMessage: "fetch failed", checkedAt: 1, source: "npm" },
  { status: "error", currentVersion: "0.1.9", latestVersion: null, checkedAt: 1, source: "npm" },
];
const predicates = SAMPLE_RESULTS.flatMap((a) =>
  SAMPLE_RESULTS.map((b) => ({
    a,
    b,
    verified: scheduler.isVerifiedUpdateResult(a),
    equivalent: scheduler.isEquivalentUpdateResult(a, b),
  })),
);

// Script policies keep delays long enough that an hour's advance fires a bounded number of checks.
const SCRIPT_POLICIES = [
  { successIntervalMs: 90_000, initialRetryDelayMs: 20_000, maxRetryDelayMs: 200_000, jitterRatio: 0.5 },
  { successIntervalMs: 600_000, initialRetryDelayMs: 45_000, maxRetryDelayMs: 600_000, jitterRatio: 0 },
];

type Outcome = { result: unknown } | { throw: string };

function randomOutcome(): Outcome {
  const kind = int(random, 0, 9);
  const latest = pick(random, ["0.1.9", "0.1.10", "0.1.11"]);
  if (kind <= 2) return { result: { status: "up-to-date", currentVersion: "0.1.9", latestVersion: "0.1.9", checkedAt: 1, source: "npm" } };
  if (kind <= 4) return { result: { status: "update-available", currentVersion: "0.1.9", latestVersion: latest, checkedAt: 1, source: "npm" } };
  if (kind === 5) return { result: { status: "unknown", currentVersion: "0.1.9", latestVersion: "banana", checkedAt: 1, source: "npm" } };
  if (kind <= 7) return { result: { status: "error", currentVersion: "0.1.9", latestVersion: null, errorMessage: pick(random, ["timeout", "ENOTFOUND", "", "socket hang up"]), checkedAt: 1, source: "npm" } };
  return { throw: pick(random, ["socket hang up", "ECONNRESET", ""]) };
}

type Op = { op: "start" } | { op: "checkNow" } | { op: "advance"; ms: number } | { op: "dispose" } | { op: "advanceToTimer" };

function randomOp(): Op {
  const kind = int(random, 0, 19);
  if (kind <= 1) return { op: "start" };
  if (kind <= 4) return { op: "checkNow" };
  if (kind === 5) return { op: "dispose" };
  if (kind <= 11) return { op: "advanceToTimer" };
  return { op: "advance", ms: pick(random, [1, 1000, 29_999, 30_000, 5 * MINUTE, 15 * MINUTE, 60 * MINUTE, int(random, 0, 20 * MINUTE)]) };
}

const scripts: unknown[] = [];
for (let s = 0; s < 120; s++) {
  const clock = createFakeClock();
  const outcomes: Outcome[] = Array.from({ length: 40 }, randomOutcome);
  const queue = [...outcomes];
  const randoms = Array.from({ length: 60 }, () => (random() < 0.3 ? 0 : random()));
  let randomIndex = 0;
  const results: unknown[] = [];
  const trace: unknown[] = [];
  let calls = 0;
  const policy = s % 3 === 0 ? scheduler.DEFAULT_UPDATE_CHECK_POLICY : pick(random, SCRIPT_POLICIES);
  const instance = scheduler.createUpdateCheckScheduler({
    check: async () => {
      calls += 1;
      const next = queue.shift();
      if (!next) throw new Error("no more outcomes");
      if ("throw" in next) throw new Error(next.throw);
      return next.result;
    },
    onResult: (result: unknown) => {
      results.push(result);
      if (s % 7 === 3) throw new Error("listener blew up");
    },
    policy,
    setTimer: clock.setTimer,
    clearTimer: clock.clearTimer,
    now: clock.now,
    random: () => randoms[randomIndex++] ?? 0,
    trace: (event: string, details?: Record<string, unknown>) => trace.push({ event, details: details ?? {} }),
  });
  const ops: Op[] = Array.from({ length: int(random, 3, 18) }, randomOp);
  ops.unshift(s % 4 === 0 ? { op: "checkNow" } : { op: "start" });
  const steps: unknown[] = [];
  for (const op of ops) {
    let returned: unknown = null;
    if (op.op === "start") {
      instance.start();
      await settle();
    } else if (op.op === "checkNow") {
      returned = await instance.checkNow();
    } else if (op.op === "dispose") {
      instance.dispose();
      await settle();
    } else if (op.op === "advanceToTimer") {
      const [timer] = clock.pending();
      await clock.advance(timer ? timer.ms : 1000);
    } else {
      await clock.advance(op.ms);
    }
    steps.push({
      op,
      returned,
      now: clock.now(),
      snapshot: instance.getSnapshot(),
      timers: clock.pending().map((timer: { ms: number; at: number }) => ({ ms: timer.ms, at: timer.at })),
      calls,
      results: results.length,
      trace: trace.length,
    });
  }
  scripts.push({ policy, outcomes, randoms, steps, results, trace, randomsUsed: randomIndex });
}

writeGolden("core", "version_update_scheduler.json", {
  appVersion: settings.APP_VERSION,
  defaultPolicy: scheduler.DEFAULT_UPDATE_CHECK_POLICY,
  delays,
  predicates,
  scripts,
});

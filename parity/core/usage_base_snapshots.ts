/**
 * Goldens for the passive usage readers: Anthropic rate-limit headers and the API-key snapshot
 * built from them, Local token tracking and its snapshot, and the Mistral Vibe snapshot. Each
 * case resets the reference's module stores first.
 *
 * Local times are read in Asia/Kolkata (+05:30, no daylight saving).
 */
process.env.TZ = "Asia/Kolkata";

import { int, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const observedMod = await load("src/core/usage/observedRateLimits.ts");
const tracker = await load("src/core/usage/localUsageTracker.ts");
const { buildAnthropicApiUsageSnapshot } = await load("src/core/usage/anthropicApiUsage.ts");
const { buildLocalUsageSnapshot } = await load("src/core/usage/localUsage.ts");
const { mistralVibeUsageAdapter } = await load("src/core/usage/mistralVibeUsage.ts");

if (new Date(0).getTimezoneOffset() !== -330) throw new Error("the time zone did not apply");

const random = rng(81220261);
const chance = (probability: number) => random() < probability;
const BASE_NOW = Date.parse("2026-10-09T12:00:00Z");
const DAY = 86_400_000;
const KINDS = ["requests", "tokens", "input-tokens", "output-tokens"];
// The grammar `ubume_core::time::parse_iso` reads; any other text the engine accepts is free-form.
const ISO = /^([+-]\d{6}|\d{4})(-\d{2}(-\d{2})?)?([Tt]\d{2}:\d{2}(:\d{2}(\.\d+)?)?([Zz]|[+-]\d{2}:?\d{2})?)?$/;

// ── Anthropic headers ────────────────────────────────────────────────────────────────────────
const countTexts = [
  "0", "1", "49", "50", "50 ", " 50", " 50 ", "\t7\n", "", " ", "abc", "-1", "+5", "1.5", "1e3", "0x10",
  "007", "٥٠", "５０", "9007199254740991", "9007199254740992", "9007199254740993", "99999999999999999999",
  "1".repeat(400), "4000000", "400000", "80000", "1,000", "50abc", "\u000050",
];
function randomCount(): string {
  if (chance(0.4)) return pick(random, countTexts);
  return String(int(random, 0, chance(0.5) ? 100 : 5_000_000));
}
function randomReset(observedAt: number): string {
  if (chance(0.15)) {
    const free = new Date(observedAt + int(random, 1, 120) * 1000).toUTCString();
    return pick(random, ["", " ", "soon", "0", "60", "1791565200", " 2026-10-09T12:01:00Z ", free, free, "Oct 9 2026"]);
  }
  const instant = observedAt + int(random, -2, 120) * 1000 + (chance(0.1) ? int(random, -500, 500) * DAY : 0);
  if (!Number.isFinite(instant) || Math.abs(instant) > 8.64e15) return "2026-10-09T12:01:00Z";
  const iso = new Date(instant).toISOString();
  return pick(random, [iso, iso.replace(/\.\d{3}Z$/, "Z"), iso.replace("Z", "+00:00"), iso.slice(0, 19), String(Math.floor(instant / 1000))]);
}

const headerCases = Array.from({ length: 1000 }, () => {
  const observedAt = chance(0.8) ? BASE_NOW + int(random, -30, 30) * DAY + int(random, 0, DAY) : pick(random, [0, 1, 1e11]);
  const headers: Record<string, string> = {};
  for (const kind of KINDS) {
    if (chance(0.6)) headers[`anthropic-ratelimit-${kind}-limit`] = randomCount();
    if (chance(0.6)) headers[`anthropic-ratelimit-${kind}-remaining`] = randomCount();
    if (chance(0.6)) headers[`anthropic-ratelimit-${kind}-reset`] = randomReset(observedAt);
  }
  if (chance(0.3)) headers["x-api-key"] = "sk-ant-never-read";
  if (chance(0.2)) headers["Anthropic-Ratelimit-Requests-Limit"] = "77";
  const reader = { get: (name: string) => (name in headers ? headers[name] : null) };
  const parsed = observedMod.parseAnthropicRateLimitHeaders(reader, observedAt);
  observedMod.resetObservedRateLimitsForTests();
  const scopeKey = chance(0.8) ? "anthropic|anthropic-api-key||" : pick(random, ["scope", "other"]);
  const recorded = chance(0.85);
  if (recorded) observedMod.recordObservedRateLimits("anthropic|anthropic-api-key||", parsed);
  const context = {
    route: { providerId: "anthropic", modelId: "m", backendKind: "anthropic-api-key" },
    workspaceRoot: "/tmp",
    scopeKey,
    signal: new AbortController().signal,
    now: () => BASE_NOW,
  };
  // Reset text the engine reads with its free-form date parser (DIVERGENCES.md #9).
  const freeFormResets = KINDS.filter((kind) => {
    const text = headers[`anthropic-ratelimit-${kind}-reset`]?.trim();
    return !!text && !/^\d+(\.\d+)?$/.test(text) && !ISO.test(text) && Number.isFinite(Date.parse(text));
  });
  return { headers, observedAt, parsed, recorded, scopeKey, freeFormResets, snapshot: buildAnthropicApiUsageSnapshot(context) };
});
observedMod.resetObservedRateLimitsForTests();

// ── Local ────────────────────────────────────────────────────────────────────────────────────
const providerIds = ["local", "local", "local", "codexa-native", "codexa-cupy", "openai", "mistral"];
const backendKinds = ["local-openai-compatible", "codexa-native-pytorch", "codexa-cupy"];
const localBackends = [undefined, "lm-studio", "unsloth"];
const confidences = [null, "verified", "configured", "known", "estimated", "unknown"];
const tokenPool = [0, 1, 999, 1000, 1234567, 2 ** 53, 2 ** 53 + 2, 2 ** 60, 9_000_000_000_000_000_000];
const randomTokens = () => (chance(0.1) ? pick(random, tokenPool) : int(random, 0, chance(0.5) ? 5000 : 300000));
const windowPool = [0, 1, 4096, 8192, 32768, 131072, 1_000_000, 2 ** 53 + 2, 10 ** 15];

const localCases = Array.from({ length: 1000 }, () => {
  tracker.resetLocalUsageRecords();
  const providerId = pick(random, providerIds);
  const route: Record<string, unknown> = { providerId, modelId: pick(random, ["qwen", "llama-3.1-8b", "", "模型", "m"]), backendKind: pick(random, backendKinds) };
  const routeBackend = pick(random, localBackends);
  if (routeBackend) route.localBackend = routeBackend;
  let localFacts: Record<string, unknown> | undefined;
  if (chance(0.85)) {
    localFacts = {
      modelId: pick(random, ["qwen", "facts-model", "", "👍 model"]),
      isLocalInference: chance(0.7),
      contextWindow: chance(0.2) ? null : chance(0.5) ? pick(random, windowPool) : int(random, 1, 300000),
      contextConfidence: pick(random, confidences),
    };
    const factsBackend = pick(random, localBackends);
    if (factsBackend) localFacts.localBackend = factsBackend;
  }
  const scopeKey = "local|lm";
  const usages = Array.from({ length: chance(0.3) ? 0 : int(random, 1, 5) }, (_, index) => {
    const usage: Record<string, unknown> = {
      inputTokens: randomTokens(),
      outputTokens: randomTokens(),
      contextTokens: chance(0.2) ? pick(random, tokenPool) : int(random, 0, 400000),
      contextWindow: chance(0.5) ? null : int(random, 1, 300000),
      exact: chance(0.85),
    };
    if (chance(0.2)) usage.compacted = chance(0.6);
    return { scope: chance(0.85) ? scopeKey : "local|unsloth", usage, at: BASE_NOW + index * 1000 + int(random, 0, 999) };
  });
  for (const { scope, usage, at } of usages) tracker.recordLocalContextUsage(scope, usage, at);
  const record = tracker.getLocalUsageRecord(scopeKey) ?? null;
  const context = { route, workspaceRoot: "/tmp", scopeKey, signal: new AbortController().signal, now: () => BASE_NOW, localFacts };
  return { route, localFacts: localFacts ?? null, usages, record, snapshot: buildLocalUsageSnapshot(context) };
});
tracker.resetLocalUsageRecords();

// ── Mistral Vibe ─────────────────────────────────────────────────────────────────────────────
const mistralCases = [];
for (const now of [BASE_NOW, 0, 1, 1_700_000_000_123]) {
  for (const scopeKey of ["mistral|mistral-vibe-cli-auth", "", "x|y"]) {
    const context = {
      route: { providerId: "mistral", modelId: "devstral", backendKind: "mistral-vibe-cli-auth" },
      workspaceRoot: "/tmp",
      scopeKey,
      signal: new AbortController().signal,
      now: () => now,
    };
    mistralCases.push({ now, scopeKey, snapshot: await mistralVibeUsageAdapter.fetch(context) });
  }
}

writeGolden("core", "usage_base_snapshots.json", {
  runtime: runtimeInfo(),
  offsetMinutes: 330,
  headerCases,
  localCases,
  mistralCases,
});

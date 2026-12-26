/**
 * Goldens for `startupHeaderUsage.ts`: the start-up header's usage label over generated
 * token counts, model specs and usage views (matching and foreign scopes and providers, every
 * origin and status, limits with and without percentages, out-of-range and non-finite
 * values). Numbers JSON cannot carry are written as strings ("NaN", "Infinity", "-Infinity").
 */
import { isolate, oracle, pick, int, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { assertWellFormed } from "./input_model_corpus.ts";

isolate();
const { startupHeaderUsage } = await import(oracle("src/ui/render/startupHeaderUsage.ts"));

const random = rng(0x57a7_0e);
const chance = (p: number) => random() < p;

function num(value: number): number | string {
  if (Number.isNaN(value)) return "NaN";
  if (value === Infinity) return "Infinity";
  if (value === -Infinity) return "-Infinity";
  if (Object.is(value, -0)) return "-0";
  return value;
}

/** A deep copy with every non-finite number (and -0) spelled as a string. */
function encode(value: unknown): unknown {
  if (typeof value === "number") return num(value);
  if (Array.isArray(value)) return value.map(encode);
  if (value && typeof value === "object") {
    return Object.fromEntries(Object.entries(value).map(([key, inner]) => [key, encode(inner)]));
  }
  return value;
}

const PERCENTS = [0, -0, 0.4, 0.5, 1.5, 2.5, 12.345, 49.5, 50, 99.4, 99.5, 100, 100.0001, -0.4, -0.5, -1, 150, 1e-7, NaN, Infinity, -Infinity];
const TOKENS = [0, -0, 1, 999, 1000, 1999, 2000, 10000, 64000, 128000, 199999, 200000, 250000, -1, NaN, Infinity, -Infinity, 0.5];
const WINDOWS = [0, 1, 1000, 32000, 64000, 128000, 200000, 400000, 1000000];
const SCOPES = ["openai:default", "anthropic:work", "google:x"];
const PROVIDERS = ["openai", "anthropic", "google"];
const LABELS = ["5h limit", "Weekly", "", "雪👩🏽‍💻 window", "Requests / day"];

function spec(): Record<string, unknown> {
  if (chance(0.6)) {
    return { status: pick(random, ["unknown", "loading"]), contextWindow: null, maxOutputTokens: null, sourceUrl: "", verifiedAt: null, error: null };
  }
  const value: Record<string, unknown> = {
    status: "verified", contextWindow: pick(random, WINDOWS), maxOutputTokens: 1000, sourceUrl: "known-registry", verifiedAt: 0,
  };
  if (chance(0.4)) value.isEstimated = chance(0.5);
  return value;
}

function limit(index: number): Record<string, unknown> {
  const value: Record<string, unknown> = { id: `limit-${index}`, label: pick(random, LABELS), unit: pick(random, ["percent", "tokens", "requests"]) };
  if (chance(0.5)) value.usedPercent = pick(random, PERCENTS);
  if (chance(0.5)) value.remainingPercent = pick(random, PERCENTS);
  if (chance(0.3)) value.used = int(random, 0, 500);
  return value;
}

function snapshot(scopeKey: string, providerId: string): Record<string, unknown> {
  return {
    providerId,
    providerLabel: providerId.toUpperCase(),
    scopeKey,
    billingMode: pick(random, ["subscription", "api", "local", "unknown"]),
    status: chance(0.75) ? pick(random, ["available", "partial"]) : pick(random, ["unsupported", "authentication_required", "temporarily_unavailable"]),
    freshness: pick(random, ["live", "observed"]),
    source: "fixture",
    limits: Array.from({ length: int(random, 0, 4) }, (_, index) => limit(index)),
    facts: [],
  };
}

const cases: unknown[] = [];
for (let i = 0; i < 2000; i++) {
  const scopeKey = pick(random, SCOPES);
  const providerId = pick(random, PROVIDERS);
  const usageScope = chance(0.8) ? scopeKey : pick(random, SCOPES);
  const snapshotScope = chance(0.85) ? usageScope : pick(random, SCOPES);
  const snapshotProvider = chance(0.85) ? providerId : pick(random, PROVIDERS);
  const usage = {
    scopeKey: usageScope,
    snapshot: chance(0.85) ? snapshot(snapshotScope, snapshotProvider) : null,
    origin: chance(0.1) ? null : pick(random, ["live", "live", "cached", "cached", "stale"]),
    inFlight: chance(0.2),
    nextRefreshAt: 0,
  };
  const tokens = pick(random, TOKENS);
  const modelSpec = spec();
  cases.push(encode({
    tokens, spec: modelSpec, usage, scopeKey, providerId,
    out: startupHeaderUsage(tokens, modelSpec, usage, scopeKey, providerId),
  }));
}

const golden = { runtime: runtimeInfo(), cases };
assertWellFormed(golden);
writeGolden("ui", "composer_startup_header_usage.json", golden);

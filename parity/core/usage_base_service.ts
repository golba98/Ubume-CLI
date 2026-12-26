/**
 * Goldens for `ubume_core::usage::usage_service`: seeded scripts of requests, peeks, clock
 * moves and resets against one reference usage service, with scripted adapter answers, and
 * every view the service returns. Requests run one after another; sharing one in-flight
 * request between concurrent callers is covered by the Rust tests.
 */
import { int, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const { createUsageService } = await load("src/core/usage/usageService.ts");

const random = rng(8122027);
const chance = (probability: number) => random() < probability;

const encodeView = (view: Record<string, unknown>) => ({
  ...view,
  nextRefreshAt: Number.isFinite(view.nextRefreshAt as number) ? view.nextRefreshAt : String(view.nextRefreshAt),
  lastError: view.lastError ?? null,
});

const scopes = ["codex", "claude", "local", "anthropic|anthropic-api-key||", ""];
const providerIds = ["openai", "anthropic", "google", "mistral", "local", "codexa-native"];
const backendKinds = ["codex-cli-auth", "claude-code-auth", "local-openai-compatible", "anthropic-api-key"];
const statuses = ["available", "partial", "unsupported", "authentication_required", "temporarily_unavailable"];
const errorMessages = ["spawn ENOENT", "HTTP 429 rate limited", "", "Usage check failed.", "timeout after 10s ⏱", "a\nb"];

function answer(scopeKey: string, serial: number) {
  if (chance(0.2)) return { error: pick(random, errorMessages) };
  const status = pick(random, statuses);
  const snapshot: Record<string, unknown> = {
    providerId: pick(random, providerIds),
    providerLabel: `Provider ${serial}`,
    scopeKey,
    billingMode: pick(random, ["subscription", "api", "local", "unknown"]),
    status,
    freshness: pick(random, ["live", "observed"]),
    source: "test",
    limits: chance(0.6)
      ? [{ id: `l${serial}`, label: "5-hour limit", unit: "percent", usedPercent: int(random, 0, 100), remainingPercent: 50 }]
      : [],
    facts: chance(0.3) ? [{ id: "f", label: "Plan", value: "Pro", tone: "muted" }] : [],
  };
  if (chance(0.5)) snapshot.retrievedAt = int(random, 0, 1e6);
  if (chance(0.6)) snapshot.message = pick(random, ["HTTP 429 rate limited", "Signed out", "", "ok"]);
  return { snapshot };
}

const scenarios = [];
for (let index = 0; index < 150; index += 1) {
  const cooldownMs = pick(random, [0, 1000, 30_000, 60_000, 600_000, 2500]);
  const startNow = pick(random, [0, 1000, 1_791_547_200_000]);
  let now = startNow;
  const service = createUsageService({ now: () => now, cooldownMs });
  const ops: unknown[] = [];
  let serial = 0;
  for (let step = 0; step < 40; step += 1) {
    const roll = random();
    if (roll < 0.2) {
      const by = pick(random, [0, 1, 999, 1000, 1500, 10_000, 29_999, 30_000, 30_001, 61_000, 700_000]);
      now += by;
      ops.push({ op: "advance", by });
    } else if (roll < 0.35) {
      const scopeKey = pick(random, scopes);
      ops.push({ op: "peek", scopeKey, view: encodeView(service.peek(scopeKey)) });
    } else if (roll < 0.38) {
      service.reset();
      ops.push({ op: "reset" });
    } else {
      const scopeKey = pick(random, scopes);
      const passive = chance(0.25);
      const adapterId = passive ? "passive-test" : "scripted";
      const providerId = pick(random, providerIds);
      serial += 1;
      const result = answer(scopeKey, serial);
      let calls = 0;
      const adapter = {
        id: adapterId,
        passive: passive ? true : chance(0.5) ? false : undefined,
        fetch: async () => {
          calls += 1;
          if ("error" in result) throw new Error(result.error);
          return result.snapshot;
        },
      };
      const view = await service.request(adapter, {
        route: { providerId, modelId: "m", backendKind: pick(random, backendKinds) },
        workspaceRoot: "/tmp",
        scopeKey,
      });
      ops.push({ op: "request", scopeKey, providerId, adapterId, passive, result, calls, view: encodeView(view) });
    }
  }
  scenarios.push({ cooldownMs, startNow, ops });
}

writeGolden("core", "usage_base_service.json", { runtime: runtimeInfo(), scenarios });

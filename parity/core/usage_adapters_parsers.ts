/**
 * Goldens for the pure parts of the provider usage readers:
 * - `antigravityUsage.ts`: print-mode replies, quota groups, credits and whole snapshots;
 * - `claudeCodeUsage.ts`: `claude auth status` output, `get_usage` replies and whole snapshots;
 * - `codexUsage.ts`: `account/read` and `account/rateLimits/read` results and whole snapshots;
 * - `registry.ts`: the snapshot of the reader for providers without a usage interface;
 * and the constants the readers share with the real tools.
 *
 * Each corpus is seeded and mixes realistic replies with partial, malformed, empty and
 * unexpected ones. Inputs pass through JSON before they reach the reference, so it sees exactly
 * what the Rust side reads from the golden. Reset texts are ISO 8601, epoch values or text no
 * date parser accepts (free-form dates are DIVERGENCES.md #9). Values named after members of
 * `Object.prototype` are left out: the reference looks them up in its plain objects.
 *
 * Local times are read in Asia/Kolkata (+05:30, no daylight saving). Unpaired surrogates, which
 * a cut through an emoji leaves and a Rust string cannot hold, are removed from the outputs
 * (DIVERGENCES.md #4).
 */
process.env.TZ = "Asia/Kolkata";

import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

isolate();
const agy = await load("src/core/usage/antigravityUsage.ts");
const claude = await load("src/core/usage/claudeCodeUsage.ts");
const codex = await load("src/core/usage/codexUsage.ts");
const { unsupportedUsageAdapter } = await load("src/core/usage/registry.ts");

if (new Date(0).getTimezoneOffset() !== -330) throw new Error("the time zone did not apply");

const random = rng(16122026);
const chance = (probability: number) => random() < probability;
const BASE_NOW = Date.parse("2026-10-09T12:00:00Z");
const DAY = 86_400_000;
const nows = [BASE_NOW, 0, 1_700_000_000_000, 1_796_734_509_123, 1e11];
const randomNow = () => (chance(0.85) ? BASE_NOW + int(random, -40, 40) * DAY + int(random, 0, DAY) : pick(random, nows));

/** Through JSON and back, as the Rust side reads it. `undefined` stays `undefined`. */
const viaJson = <T>(value: T): T => (value === undefined ? value : JSON.parse(JSON.stringify(value)));

/** Removes unpaired surrogates from every string in a JSON value. */
function wellFormed(value: unknown): unknown {
  if (typeof value === "string") {
    return value.replace(/[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/g, "");
  }
  if (Array.isArray(value)) return value.map(wellFormed);
  if (value && typeof value === "object") {
    return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, wellFormed(item)]));
  }
  return value;
}

/** An output as the golden keeps it: JSON, with unpaired surrogates removed. */
const out = (value: unknown) => (value === undefined ? null : wellFormed(viaJson(value)));

/** Sets `key` unless `value` is undefined, so absent keys stay absent. */
function put(target: Record<string, unknown>, key: string, value: unknown) {
  if (value !== undefined) target[key] = value;
}

// ── Text ─────────────────────────────────────────────────────────────────────────────────────
const fragments = [
  "Gemini", "Models", "Claude", "GPT", "plus", "pro", "max_20x", "team-plan", "  ", "\t", "\n", "\r\n", " ",
  " ", "　", " ", "﻿", "​", "\u001b[31m", "\u001b[0m", "\u001b]0;title\u0007", "\u0007",
  "\u007f", "\u0000", "\u0085", "漢字", "日本語", "é", "é", "👍", "👨‍👩‍👧", "🇯🇵", "ß", "ı", "ſ", "K", "𐐨",
  "_", "-", " - ", "a", "Z", "1", "20x", "…", "‮", "remaining", "Remaining", " remaining", "limit", "Limit",
];
function text(maxParts = 6): string {
  let result = "";
  const parts = int(random, 0, maxParts);
  for (let index = 0; index < parts; index += 1) result += pick(random, fragments);
  return result;
}
const longText = (length: number) => pick(random, ["a", "é", "漢", "👍", "ab "]).repeat(length);
/** A string or, sometimes, a value of another kind or nothing at all. */
function maybeText(realistic: readonly string[], absent = 0.1): unknown {
  const roll = random();
  if (roll < absent) return undefined;
  if (roll < absent + 0.05) return pick(random, [null, 0, 42, true, false, [], ["a"], {}, { a: 1 }]);
  if (roll < absent + 0.2) return text();
  if (roll < absent + 0.24) return longText(int(random, 30, 140));
  return pick(random, realistic);
}
const strangeValues: unknown[] = [null, true, false, 0, 1, -1, 2.5, "", " ", "x", [], [1], {}, { a: 1 }];

// ── Reset times ──────────────────────────────────────────────────────────────────────────────
// The grammar `ubume_core::time::parse_iso` reads; any other text the engine accepts is free-form.
const ISO = /^([+-]\d{6}|\d{4})(-\d{2}(-\d{2})?)?([Tt]\d{2}:\d{2}(:\d{2}(\.\d+)?)?([Zz]|[+-]\d{2}:?\d{2})?)?$/;
const freeForm = (value: unknown) => {
  if (typeof value !== "string") return false;
  const trimmed = value.trim();
  return trimmed !== "" && !/^\d+(\.\d+)?$/.test(trimmed) && !ISO.test(trimmed) && Number.isFinite(Date.parse(trimmed));
};
const garbageResets = ["", " ", "soon", "bad", "garbage", "NaN", "-1", "1e9", "0x10", "1,000", "never", "\u001b[31m", "∞"];
function isoAround(now: number): string {
  const offsetDays = pick(random, [0, 0, 0, 0, 1, 2, 5, 7, -1, 30, 399, 401, -401, 1000]);
  const instant = now + offsetDays * DAY + int(random, -DAY, DAY);
  if (!Number.isFinite(instant) || Math.abs(instant) > 8.64e15) return "2026-10-09T17:00:00Z";
  const iso = new Date(instant).toISOString();
  switch (int(random, 0, 7)) {
    case 0:
      return iso;
    case 1:
      return iso.replace(/\.\d{3}Z$/, "Z");
    case 2:
      return iso.replace("Z", "+00:00");
    case 3:
      return iso.replace(/\.\d{3}Z$/, `.${String(int(random, 0, 999999)).padStart(6, "0")}+00:00`);
    case 4:
      return iso.replace("Z", pick(random, ["+05:30", "-08:00", "+0200", "+14:00"]));
    case 5:
      return iso.slice(0, 19);
    case 6:
      return iso.slice(0, 10);
    default:
      return ` ${iso} `;
  }
}
function resetValue(now: number): unknown {
  let value: unknown;
  do {
    switch (int(random, 0, 9)) {
      case 0:
      case 1:
      case 2:
        value = isoAround(now);
        break;
      case 3:
        value = Math.floor((now + int(random, -3, 10) * DAY + int(random, 0, DAY)) / 1000);
        break;
      case 4:
        value = now + int(random, -3, 10) * DAY + int(random, 0, DAY);
        break;
      case 5:
        value = String(Math.floor((now + int(random, 0, 10) * DAY) / 1000));
        break;
      case 6:
        value = pick(random, garbageResets);
        break;
      case 7:
        value = pick(random, strangeValues);
        break;
      case 8:
        value = (now + int(random, 0, 5) * DAY) / 1000 + random();
        break;
      default:
        value = undefined;
    }
  } while (freeForm(value));
  return value;
}

// ── Numbers ──────────────────────────────────────────────────────────────────────────────────
const percentPool = [0, 1, 2.4, 12, 35, 48, 50, 62, 99.5, 99.999, 100, 100.0001, 101, -1, -0.5, 1e-9, 33.333333333333336];
const randomPercent = (): unknown => {
  const roll = random();
  if (roll < 0.1) return undefined;
  if (roll < 0.18) return pick(random, [null, "50", "", true, [], {}]);
  if (roll < 0.4) return pick(random, percentPool);
  if (roll < 0.7) return int(random, 0, 100);
  return Math.round(random() * 10000) / 100;
};
const fractionPool = [0, 1, 0.5, 0.75, 0.891562, 0.1, 0.3, 0.9999999, 1e-7, 1.0000001, -0.1, 2, 100];
const randomFraction = (): unknown => {
  const roll = random();
  if (roll < 0.15) return undefined;
  if (roll < 0.22) return pick(random, [null, "0.5", "", true, [], {}]);
  if (roll < 0.5) return pick(random, fractionPool);
  return random();
};

// ── Antigravity ──────────────────────────────────────────────────────────────────────────────
const agyBucketNames = [
  "Weekly Limit Remaining", "Five Hour Limit Remaining", "Daily Limit remaining", "Remaining", "REMAINING",
  "Quota  remaining  ", "Weekly Limit Remaining Remaining", "limit remaining", "limit\tREMAINING", "Limit remainingx",
  "remaining limit", " remaining", "Weekly Limit", `${"x".repeat(55)} remaining`, `${"x".repeat(50)} remaining`,
  "Weekly 👍 remaining", "Weekly Limit Remainıng",
];
function agyBucket(now: number): unknown {
  if (chance(0.05)) return pick(random, [null, 1, "bucket", [], true]);
  const bucket: Record<string, unknown> = {};
  put(bucket, "id", maybeText(["gemini-weekly", "gemini-5h", "3p-weekly", "g-w", "a.b", "", " "], 0.15));
  put(bucket, "name", maybeText(agyBucketNames, 0.1));
  put(bucket, "window", chance(0.85) ? pick(random, ["5h", "weekly", "daily", "5h", "weekly", "monthly", "", "5H", "Weekly", " weekly", "1h"]) : pick(random, [undefined, null, 5, true, []]));
  put(bucket, "remaining_fraction", randomFraction());
  put(bucket, "reset_time", resetValue(now));
  if (chance(0.4)) put(bucket, "description", maybeText(["Resets weekly.", "Quota temporarily unavailable.", ""], 0));
  if (chance(0.1)) bucket.extra = { nested: [1, 2] };
  return bucket;
}
function agyGroup(now: number): unknown {
  if (chance(0.05)) return pick(random, [null, 7, "group", [], true]);
  const group: Record<string, unknown> = {};
  put(group, "name", maybeText(["Gemini Models", "Claude and GPT models", "Other", "", "  "], 0.1));
  if (chance(0.92)) {
    group.buckets = chance(0.95) ? Array.from({ length: int(random, 0, 4) }, () => agyBucket(now)) : pick(random, [null, {}, "x", 3]);
  }
  return group;
}
function agyUsageData(now: number): Record<string, unknown> {
  const data: Record<string, unknown> = {};
  if (chance(0.93)) {
    data.groups = chance(0.95) ? Array.from({ length: int(random, 0, 4) }, () => agyGroup(now)) : pick(random, [null, {}, "groups", 1]);
  }
  if (chance(0.6)) {
    put(data, "description", maybeText(["Within each group, models share a weekly limit and a 5-hour limit.", "", "Limits reset weekly."], 0));
    if (chance(0.05)) data.description = longText(int(random, 380, 420));
  }
  return viaJson(data);
}
const creditPool = [0, 1, 250, 999, 1000, 1234567, 1234567.891, 0.0005, 0.12345, 2 ** 53, 1e21, 1.5e300, -1, -0.5, 12.5];
function agyCreditsData(): Record<string, unknown> {
  const data: Record<string, unknown> = {};
  const roll = random();
  if (roll < 0.6) data.remaining_credits = pick(random, creditPool);
  else if (roll < 0.8) data.remaining_credits = Math.round(random() * 1e6) / pick(random, [1, 10, 100, 1000, 10000]);
  else if (roll < 0.95) data.remaining_credits = pick(random, ["lots", "250", null, true, [], {}]);
  const uris = [
    "https://antigravity.google/g1-upgrade", "https://x", "https://", "http://antigravity.google/g1", "HTTPS://x.y",
    "javascript:alert(1)", "https://a b", "https://a\nb", "https://a b", "https://a b", " https://x",
    "https://x ", "https://例え.jp/路", "https://x/👍", "ftp://x", "", "https://x​",
  ];
  if (chance(0.85)) data.upgrade_uri = chance(0.9) ? pick(random, uris) : pick(random, [null, 5, {}, ["https://x"]]);
  if (chance(0.1)) data.other = "ignored";
  return viaJson(data);
}

function agyReplyText(): string {
  const roll = random();
  if (roll < 0.08) {
    return pick(random, [
      "", " ", "nope", "Gemini Models\tWeekly Limit Remaining\t89%", "{", "{}{}", "{\"status\":\"SUCCESS\"}\n{}",
      "null", "[]", "42", "\"SUCCESS\"", "true", "[{\"status\":\"SUCCESS\"}]", "\u001b[31m{}", "{\"a\":1,}",
    ]);
  }
  const reply: Record<string, unknown> = { conversation_id: "" };
  put(reply, "status", chance(0.8) ? "SUCCESS" : pick(random, ["ERROR", "success", "", null, 1, undefined, { code: 1 }, ["SUCCESS"], true]));
  put(reply, "num_turns", chance(0.8) ? 0 : pick(random, [1, 2, -1, 0.5, "1", null, undefined, true, 1e-9]));
  if (chance(0.3)) put(reply, "response", maybeText(["Sure!", "I can't check usage.", "\u001b[31mfailed\u001b[0m", longText(300)], 0.2));
  if (chance(0.3)) put(reply, "error", maybeText(["quota service unavailable", "authentication failed", "", "  "], 0.2));
  if (chance(0.88)) {
    if (chance(0.92)) {
      const command: Record<string, unknown> = {};
      put(command, "name", chance(0.85) ? pick(random, ["usage", "credits"]) : pick(random, ["help", "USAGE", "/usage", "", null, 1, undefined]));
      if (chance(0.92)) {
        command.data = chance(0.9) ? (command.name === "credits" ? agyCreditsData() : agyUsageData(BASE_NOW)) : pick(random, [null, [], "data", 1]);
      }
      reply.command = command;
    } else {
      reply.command = pick(random, [null, "usage", [], 3]);
    }
  }
  if (chance(0.2)) reply.usage = { input_tokens: 0, output_tokens: 0, total_tokens: 0 };
  let textReply = JSON.stringify(reply);
  if (chance(0.15)) textReply = pick(random, [`  ${textReply}\n`, `\n${textReply}\r\n`, `﻿${textReply}`, `\t${textReply} `]);
  if (chance(0.03)) textReply = textReply.replace('"status"', '"status":"ERROR","status"');
  return textReply;
}

const agyCommandCases = Array.from({ length: 1500 }, () => {
  const stdout = agyReplyText();
  const expectedName = chance(0.6) ? "usage" : "credits";
  return { stdout, expectedName, result: out(agy.parseAgyCommandOutput(stdout, expectedName)) };
});

const agyUsageCases = Array.from({ length: 1000 }, () => {
  const now = randomNow();
  const data = agyUsageData(now);
  return { data, now, limits: out(agy.parseAgyUsageData(data, now)) };
});
// The reference's own example.
{
  const now = Date.parse("2026-10-09T12:00:00Z");
  const data = viaJson({
    groups: [
      {
        name: "Gemini Models",
        buckets: [
          { id: "g-w", name: "Weekly Limit Remaining", window: "weekly", remaining_fraction: 0.891562, reset_time: "2026-10-16T08:03:19Z" },
          { id: "g-5h", name: "Five Hour Limit Remaining", window: "5h", remaining_fraction: 0, reset_time: "2026-10-09T13:00:00Z" },
        ],
      },
      { name: "Claude and GPT models", buckets: [{ id: "p-w", name: "Weekly Limit Remaining", window: "weekly", reset_time: "bad" }] },
    ],
  });
  agyUsageCases.push({ data, now, limits: out(agy.parseAgyUsageData(data, now)) });
}

const agyCreditCases = Array.from({ length: 800 }, () => {
  const data = agyCreditsData();
  return { data, result: out(agy.parseAgyCreditsData(data)) };
});

// Hardening cases, appended after the seeded cases so those do not shift.
for (const [status, extra] of [["FAIL\u001b[31m_BAD", {}], [7, {}], [null, {}], ["", {}], ["x".repeat(200), {}], ["E\u202eRR", { error: "bad\u001b[2Jtext" }], [{ a: 1 }, {}]] as const) {
  const stdout = JSON.stringify({ status, ...extra });
  agyCommandCases.push({ stdout, expectedName: "usage", result: out(agy.parseAgyCommandOutput(stdout, "usage")) });
}
for (const uri of [
  `https://antigravity.google/${"a".repeat(2100)}`, `https://antigravity.google/${"a".repeat(2000)}`, "https://user:pass@antigravity.google/upgrade",
  "https://user@antigravity.google/upgrade", "https://antigravity.google/upgrade", "https://Antigravity.Google:443/a b", "https://antigravity.google/ü", "https://antigravity.google/a\u202eb",
  "https://antigravity.google", "https://", "http://antigravity.google/x", "https://a.example/\u001b[31m", "https://[::1]/x", "https://exa mple.com/", "https://example.com:99999/", " https://example.com/", "https://example.com/%zz?x=1#y", "HTTPS://EXAMPLE.COM/A/../B",
]) {
  const data = viaJson({ remaining_credits: 10, upgrade_uri: uri });
  agyCreditCases.push({ data, result: out(agy.parseAgyCreditsData(data)) });
}

const usageStatuses = ["available", "partial", "unsupported", "authentication_required", "temporarily_unavailable"];
const scopeKeys = ["google|antigravity-cli-auth|", "google|antigravity-cli-auth|/opt/agy", "", "x|y|z"];
const errorTexts = [
  "Antigravity CLI returned non-JSON output.", "authentication failed: please sign in", "`agy` is not installed or not available on PATH.",
  "", "Command was canceled.", "Antigravity CLI treated the usage command as a prompt.", "a\nb", "漢字 👍",
];
const agySnapshotCases = Array.from({ length: 900 }, () => {
  const now = randomNow();
  const scopeKey = pick(random, scopeKeys);
  const usage = chance(0.75)
    ? { ok: true, data: agyUsageData(now) }
    : { ok: false, error: pick(random, errorTexts), status: pick(random, usageStatuses) };
  const creditsRoll = random();
  const credits =
    creditsRoll < 0.25 ? null : creditsRoll < 0.8 ? { ok: true, data: agyCreditsData() } : { ok: false, error: pick(random, errorTexts) };
  const context = { route: { providerId: "google", modelId: "gemini-3.1-pro", backendKind: "antigravity-cli-auth" }, workspaceRoot: "/tmp", scopeKey, signal: new AbortController().signal, now: () => now };
  return { scopeKey, now, usage, credits, snapshot: out(agy.buildAntigravityUsageSnapshot(context, usage, credits)) };
});

// ── Claude Code ──────────────────────────────────────────────────────────────────────────────
function identityText(): string {
  const roll = random();
  if (roll < 0.1) return pick(random, ["Not logged in", "", "  ", "null", "[]", "1", "\"loggedIn\"", "{", "{\"loggedIn\":true}\n{}"]);
  const identity: Record<string, unknown> = {};
  put(identity, "loggedIn", chance(0.85) ? chance(0.7) : pick(random, ["true", 1, null, undefined, {}]));
  put(identity, "authMethod", maybeText(["claude.ai", "apiKey", "oauth_token", "console"], 0.2));
  put(identity, "apiProvider", maybeText(["firstParty", "bedrock", "vertex"], 0.5));
  put(identity, "email", maybeText(["dev@example.com", "a@b.c", `${"x".repeat(130)}@example.com`], 0.3));
  put(identity, "subscriptionType", maybeText(["max", "pro", "team", "enterprise", "max_20x", ""], 0.3));
  put(identity, "orgId", maybeText(["org-should-not-surface"], 0.5));
  let textValue = JSON.stringify(identity);
  if (chance(0.1)) textValue = `\n  ${textValue}  \n`;
  return textValue;
}
const claudeIdentityCases = Array.from({ length: 600 }, () => {
  const stdout = identityText();
  return { stdout, identity: out(claude.parseClaudeAuthIdentity(stdout)) };
});

function claudeWindow(now: number): unknown {
  if (chance(0.08)) return pick(random, [null, 5, "x", [], true]);
  const window: Record<string, unknown> = {};
  put(window, "utilization", randomPercent());
  put(window, "resets_at", chance(0.1) ? pick(random, ["", 0, null, false, true, {}, [], "soon", "0", 1]) : resetValue(now));
  if (chance(0.1)) window.limit_dollars = 100;
  return window;
}
const claudeWindowKeys = ["five_hour", "seven_day", "seven_day_opus", "seven_day_sonnet", "seven_day_oauth_apps"];
function claudeResponse(now: number): unknown {
  if (chance(0.05)) return pick(random, [null, undefined, 1, "usage", [], { something: "else" }, true]);
  const response: Record<string, unknown> = {
    session: { total_cost_usd: 0, total_api_duration_ms: 0, model_usage: {} },
  };
  put(response, "subscription_type", maybeText(["max", "pro", "team", "enterprise", "max_20x", "free", ""], 0.2));
  put(response, "rate_limits_available", chance(0.9) ? chance(0.8) : pick(random, ["true", 1, null, undefined]));
  if (chance(0.92)) {
    if (chance(0.9)) {
      const limits: Record<string, unknown> = {};
      for (const key of claudeWindowKeys) {
        if (chance(0.6)) limits[key] = claudeWindow(now);
      }
      if (chance(0.4)) {
        limits.model_scoped = chance(0.9)
          ? Array.from({ length: int(random, 0, 3) }, () => {
              if (chance(0.1)) return pick(random, [null, 3, "x"]);
              const entry = claudeWindow(now);
              if (entry && typeof entry === "object" && !Array.isArray(entry)) {
                put(entry as Record<string, unknown>, "display_name", maybeText(["Fable", "Opus", "Sonnet 4.5", "", longText(60)], 0.2));
              }
              return entry;
            })
          : pick(random, [null, {}, "x"]);
      }
      if (chance(0.5)) {
        if (chance(0.9)) {
          const extra: Record<string, unknown> = {};
          put(extra, "is_enabled", chance(0.9) ? chance(0.6) : pick(random, ["true", 1, null, undefined]));
          put(extra, "utilization", chance(0.2) ? pick(random, [0.4, 0.5, 1.5, 2.5, 99.5, 0.49999999999999994]) : randomPercent());
          put(extra, "monthly_limit", chance(0.5) ? 5000 : undefined);
          put(extra, "used_credits", chance(0.5) ? 120 : undefined);
          limits.extra_usage = extra;
        } else {
          limits.extra_usage = pick(random, [null, true, [], "on"]);
        }
      }
      if (chance(0.2)) limits.iguana_necktie = { utilization: 0, limit_dollars: 100 };
      if (chance(0.1)) limits.renamed_window = { pct: 40 };
      response.rate_limits = limits;
    } else {
      response.rate_limits = pick(random, [null, [], "x", 5]);
    }
  }
  response.behaviors = null;
  return viaJson(response);
}
const claudeUsageCases = Array.from({ length: 1500 }, () => {
  const now = randomNow();
  const response = claudeResponse(now);
  return { response: response === undefined ? {} : { v: response }, now, parsed: out(claude.parseClaudeGetUsage(response, now)) };
});

function claudeIdentity(): Record<string, unknown> | null {
  if (chance(0.2)) return null;
  const identity: Record<string, unknown> = { loggedIn: chance(0.85) };
  put(identity, "authMethod", chance(0.7) ? pick(random, ["claude.ai", "apiKey", "oauth_token", "", text()]) : undefined);
  put(identity, "email", chance(0.6) ? pick(random, ["dev@example.com", "a@b.c", "", text()]) : undefined);
  put(identity, "subscriptionType", chance(0.6) ? pick(random, ["max", "pro", "team", "max_20x", "", "  ", text()]) : undefined);
  return identity;
}
const claudeErrors = [
  "Not signed in.", "Claude Code usage request failed: usage endpoint returned 429",
  "This Claude Code version does not support usage requests (get_usage is not supported in this context).",
  "Usage check canceled.", "Claude Code did not answer the usage request in time.", "", "Claude Code CLI not found: x",
];
const claudeSnapshotCases = Array.from({ length: 1500 }, () => {
  const now = randomNow();
  const scopeKey = pick(random, ["anthropic|claude-code-auth||", "anthropic|claude-code-auth|/opt/claude|", ""]);
  const identity = claudeIdentity();
  let usage: Record<string, unknown>;
  if (chance(0.75)) {
    const response = claudeResponse(now);
    usage = { ok: true };
    put(usage, "response", response);
  } else {
    usage = { ok: false, error: pick(random, claudeErrors) };
    put(usage, "unsupported", chance(0.5) ? chance(0.5) : undefined);
  }
  const context = { route: { providerId: "anthropic", modelId: "sonnet", backendKind: "claude-code-auth" }, workspaceRoot: "/tmp", scopeKey, signal: new AbortController().signal, now: () => now };
  return { scopeKey, now, identity, usage, snapshot: out(claude.buildClaudeUsageSnapshot(context, identity, usage)) };
});
// The reference's own examples: a live reply shape from Claude Code 2.1.295 with synthetic values.
{
  const WINDOWS = {
    five_hour: { utilization: 62, resets_at: "2026-10-09T14:15:00+00:00" },
    seven_day: { utilization: 35, resets_at: "2026-10-11T14:00:00+00:00" },
    seven_day_opus: null,
    seven_day_sonnet: { utilization: 100, resets_at: "2026-10-11T14:00:00+00:00" },
    model_scoped: [{ display_name: "Fable", utilization: 18, resets_at: "2026-10-12T09:00:00Z" }],
    extra_usage: { is_enabled: true, monthly_limit: 5000, used_credits: 120, utilization: 2.4 },
    iguana_necktie: { utilization: 0, limit_dollars: 100 },
  };
  const reply = (rateLimits: unknown, extra: Record<string, unknown> = {}) => ({
    session: { total_cost_usd: 0, total_api_duration_ms: 0, model_usage: {} },
    subscription_type: "max",
    rate_limits_available: rateLimits !== null,
    rate_limits: rateLimits,
    behaviors: null,
    ...extra,
  });
  const now = BASE_NOW;
  for (const response of [reply(WINDOWS), reply({ five_hour: { utilization: null, resets_at: "soon" } }), reply(null, { subscription_type: null }), reply({ renamed_window: { pct: 40 } })]) {
    claudeUsageCases.push({ response: { v: response }, now, parsed: out(claude.parseClaudeGetUsage(response, now)) });
    for (const identity of [null, { loggedIn: true, authMethod: "claude.ai", email: "dev@example.com", subscriptionType: "max" }, { loggedIn: true, authMethod: "apiKey" }, { loggedIn: false }]) {
      const usage = { ok: true, response };
      const context = { route: { providerId: "anthropic", modelId: "sonnet", backendKind: "claude-code-auth" }, workspaceRoot: "/tmp", scopeKey: "anthropic|claude-code-auth||", signal: new AbortController().signal, now: () => now };
      claudeSnapshotCases.push({ scopeKey: context.scopeKey, now, identity, usage, snapshot: out(claude.buildClaudeUsageSnapshot(context, identity, usage)) });
    }
  }
}

// ── Codex ────────────────────────────────────────────────────────────────────────────────────
function codexWindow(now: number): unknown {
  if (chance(0.12)) return pick(random, [null, undefined, 5, "x", [], true]);
  const window: Record<string, unknown> = {};
  put(window, "usedPercent", randomPercent());
  put(
    window,
    "windowDurationMins",
    chance(0.85)
      ? pick(random, [300, 10080, 300, 10080, 1440, 60, 45, 90.5, 0, -5, 525600, 2880, 20160, 43200, 1, 120, 1e21])
      : pick(random, [null, undefined, "300", true]),
  );
  const resetRoll = random();
  if (resetRoll < 0.5) window.resetsAt = Math.floor(now / 1000) + int(random, 60, 10 * 86400);
  else if (resetRoll < 0.6) window.resetsAt = now + int(random, 60_000, 10 * DAY);
  else put(window, "resetsAt", resetValue(now));
  return window;
}
const reachedTypes = [
  "rate_limit_reached", "workspace_owner_credits_depleted", "workspace_member_credits_depleted",
  "workspace_owner_usage_limit_reached", "workspace_member_usage_limit_reached", "unknown_type", "",
];
function codexSnapshot(now: number): Record<string, unknown> {
  const snapshot: Record<string, unknown> = {};
  put(snapshot, "limitId", chance(0.8) ? pick(random, ["codex", "codex_other", "codex", "gpt-5-pro", "", "  "]) : pick(random, [null, undefined, 5, text()]));
  put(snapshot, "limitName", chance(0.6) ? pick(random, [null, "GPT-5 Pro", "", text(), longText(80)]) : undefined);
  put(snapshot, "primary", codexWindow(now));
  put(snapshot, "secondary", codexWindow(now));
  if (chance(0.8)) {
    if (chance(0.85)) {
      const credits: Record<string, unknown> = {};
      put(credits, "hasCredits", pick(random, [true, false, undefined, null, "false"]));
      put(credits, "unlimited", pick(random, [true, false, false, undefined, "true"]));
      put(credits, "balance", chance(0.7) ? pick(random, ["0", "12.50", "1,000", "", "  ", longText(40), text()]) : pick(random, [undefined, null, 5, {}]));
      snapshot.credits = credits;
    } else {
      snapshot.credits = pick(random, [null, [], "x", 0]);
    }
  }
  put(snapshot, "planType", chance(0.8) ? pick(random, ["plus", "pro", "free", "team", "business", "enterprise", "edu", "prolite", "", "max_20x", text()]) : pick(random, [undefined, null, 5]));
  put(snapshot, "rateLimitReachedType", chance(0.7) ? null : chance(0.85) ? pick(random, reachedTypes) : pick(random, [undefined, 5, true]));
  put(snapshot, "spendControlReached", chance(0.8) ? chance(0.2) : pick(random, [undefined, null, "true", 1]));
  return snapshot;
}
const limitIdKeys = ["codex", "codex_other", "gpt-5-pro", "1", "0", "10", "a b", "", "漢字", "👍"];
function codexRateLimits(now: number): unknown {
  if (chance(0.04)) return pick(random, [null, undefined, 5, "x", [], { unexpected: true }]);
  const result: Record<string, unknown> = {};
  put(result, "ordinaryUsageAllowed", pick(random, [true, true, false, undefined, null, "false"]));
  if (chance(0.85)) result.rateLimits = chance(0.92) ? codexSnapshot(now) : pick(random, [null, 5, "x", []]);
  if (chance(0.45)) {
    if (chance(0.85)) {
      const byId: Record<string, unknown> = {};
      for (let index = int(random, 0, 4); index > 0; index -= 1) {
        const key = pick(random, limitIdKeys);
        byId[key] = chance(0.88) ? codexSnapshot(now) : pick(random, [null, 5, "x", []]);
      }
      result.rateLimitsByLimitId = byId;
    } else {
      result.rateLimitsByLimitId = pick(random, [null, [], "x", 1]);
    }
  }
  return viaJson(result);
}
const codexRateLimitCases = Array.from({ length: 1500 }, () => {
  const now = randomNow();
  const result = codexRateLimits(now);
  return { result: result === undefined ? {} : { v: result }, now, parsed: out(codex.parseCodexRateLimits(result, now)) };
});

function codexAccount(): unknown {
  if (chance(0.05)) return pick(random, [null, undefined, 5, "x", [], {}]);
  const result: Record<string, unknown> = {};
  const roll = random();
  if (roll < 0.55) {
    const account: Record<string, unknown> = { type: "chatgpt" };
    put(account, "email", maybeText(["dev@example.com", "", `${"x".repeat(130)}@example.com`], 0.2));
    put(account, "planType", maybeText(["plus", "pro", "free", "team", "max_20x", ""], 0.2));
    result.account = account;
  } else if (roll < 0.7) {
    result.account = { type: "apiKey" };
  } else if (roll < 0.8) {
    const account: Record<string, unknown> = {};
    put(account, "type", maybeText(["amazonBedrock", "chatgptAuthTokens", "", "ChatGPT", "APIKEY"], 0.2));
    result.account = account;
  } else {
    put(result, "account", pick(random, [null, undefined, "chatgpt", [], 5]));
  }
  put(result, "requiresOpenaiAuth", pick(random, [true, false, undefined, "true"]));
  if (chance(0.3)) result.workspaceRouting = { chatgptAccountId: "acct-should-not-surface" };
  return viaJson(result);
}
const codexAccountCases = Array.from({ length: 500 }, () => {
  const result = codexAccount();
  return { result: result === undefined ? {} : { v: result }, account: out(codex.parseCodexAccount(result)) };
});

const codexErrors = [
  "Codex app-server request failed: 429 Too Many Requests", "Codex app-server request failed: usage endpoint returned 429",
  "not available", "", "Timed out waiting for Codex usage check after 15000ms.",
];
const codexSnapshotCases = Array.from({ length: 1500 }, () => {
  const now = randomNow();
  const scopeKey = pick(random, ["openai|codex-cli-auth|", "openai|codex-cli-auth|/a/codex", ""]);
  const account = codexAccount();
  let rateLimits: Record<string, unknown>;
  if (chance(0.8)) {
    rateLimits = { ok: true };
    put(rateLimits, "result", codexRateLimits(now));
  } else {
    rateLimits = { ok: false, error: pick(random, codexErrors) };
  }
  const context = { route: { providerId: "openai", modelId: "gpt", backendKind: "codex-cli-auth" }, workspaceRoot: "/tmp", scopeKey, signal: new AbortController().signal, now: () => now };
  return {
    scopeKey,
    now,
    account: account === undefined ? {} : { v: account },
    rateLimits,
    snapshot: out(codex.buildCodexUsageSnapshot(context, account, rateLimits)),
  };
});

// ── Unsupported providers ────────────────────────────────────────────────────────────────────
const unsupportedCases = [];
for (const providerId of ["openai", "anthropic", "google", "mistral", "local", "codexa-native", "codexa-cupy"]) {
  for (const now of [BASE_NOW, 0, 1_700_000_000_123]) {
    const scopeKey = pick(random, ["x|y", "", "openai|codex-cli-auth|"]);
    const context = { route: { providerId, modelId: "m", backendKind: "codex-cli-auth" }, workspaceRoot: "/tmp", scopeKey, signal: new AbortController().signal, now: () => now };
    unsupportedCases.push({ providerId, scopeKey, now, snapshot: out(await unsupportedUsageAdapter.fetch(context)) });
  }
}

const constants = {
  claudeUsageArgs: [...claude.CLAUDE_USAGE_ARGS],
  claudeUsageLink: claude.CLAUDE_USAGE_LINK,
  codexUsageLink: codex.CODEX_USAGE_LINK,
  unsupportedAdapter: { id: unsupportedUsageAdapter.id, passive: unsupportedUsageAdapter.passive },
};

const runtime = runtimeInfo();
writeGolden("core", "usage_adapters_antigravity.json", {
  runtime,
  offsetMinutes: 330,
  commandCases: agyCommandCases,
  usageCases: agyUsageCases,
  creditCases: agyCreditCases,
  snapshotCases: agySnapshotCases,
});
writeGolden("core", "usage_adapters_claude.json", {
  runtime,
  offsetMinutes: 330,
  constants,
  identityCases: claudeIdentityCases,
  usageCases: claudeUsageCases,
  snapshotCases: claudeSnapshotCases,
});
writeGolden("core", "usage_adapters_codex.json", {
  runtime,
  offsetMinutes: 330,
  constants,
  accountCases: codexAccountCases,
  rateLimitCases: codexRateLimitCases,
  snapshotCases: codexSnapshotCases,
  unsupportedCases,
});

/**
 * Goldens for `usagePanelRows.ts`: the formatters and the body and footer rows of generated
 * usage views, at widths from 1 to 160, in fixed-offset time zones.
 */
import { hostile } from "./panel_lib.ts";
import { int, oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const rows = await import(oracle("src/ui/panels/usagePanelRows.ts"));

/** IANA zones without daylight saving, with their offsets in minutes east of UTC. */
export const ZONES: [string, number][] = [
  ["UTC", 0], ["Asia/Kolkata", 330], ["Asia/Kathmandu", 345], ["America/Phoenix", -420],
  ["Pacific/Kiritimati", 840], ["Pacific/Pago_Pago", -660], ["Asia/Tokyo", 540], ["Etc/GMT+5", -300],
];

const random = rng(0x05a6e);
const chance = (p: number) => random() < p;
const NOW = Date.parse("2026-10-09T12:00:00Z");
const MIN = 60_000;
const HOUR = 3_600_000;
const DAY = 86_400_000;

const durations = [
  0, 1, 499, 500, 29_999, 30_000, 59_999, 60_000, 89_999, 90_000, 59 * MIN, 59.5 * MIN, 60 * MIN,
  HOUR + 30_000, 23 * HOUR + 59 * MIN + 29_999, 23 * HOUR + 59.5 * MIN, DAY, 6 * DAY - 1, 6 * DAY,
  6 * DAY + 1, 10 * DAY, 400 * DAY, 4_000 * DAY, -1, -MIN, -DAY,
];
const randomDuration = () => (chance(0.5) ? pick(random, durations) : Math.floor(random() * 12 * DAY) - DAY);

const percents = [undefined, -5, 0, 0.04, 0.5, 0.999, 1, 1.5, 2.5, 10.8, 49.5, 50, 89.156, 89.5, 90, 98.9, 99, 99.01, 99.5, 99.96, 100, 100.5, 250];
const randomPercent = () => (chance(0.6) ? pick(random, percents) : random() * 110 - 5);
const counts = [0, 1, 999, 1000, 8192, 32768, 1234.5678, 0.0005, 1e6, 12345678.9, -42, 1e21];

const LABELS = ["Session limit (5-hour)", "Weekly limit (all models)", "Weekly Limit", "Five Hour Limit",
  "Context window (last request)", "Requests per minute", "雪の上限", "😀 emoji limit", "", "x".repeat(40)];
const GROUPS = [undefined, undefined, "Gemini Models", "Claude and GPT models", "", "Model-specific limits", "日本語グループ"];

function limit(index: number): Record<string, unknown> {
  const unit = pick(random, ["percent", "percent", "tokens", "requests"]);
  const l: Record<string, unknown> = { id: `l${index}`, label: chance(0.85) ? pick(random, LABELS) : hostile(random, 3), unit };
  const set = (key: string, value: unknown) => { if (value !== undefined) l[key] = value; };
  set("group", pick(random, GROUPS));
  set("usedPercent", randomPercent());
  if (unit !== "percent") {
    set("used", chance(0.6) ? pick(random, counts) : undefined);
    set("total", chance(0.6) ? pick(random, counts) : undefined);
    set("remaining", chance(0.4) ? pick(random, counts) : undefined);
  }
  set("resetsAt", chance(0.7) ? NOW + randomDuration() : undefined);
  set("state", chance(0.6) ? pick(random, ["ok", "exhausted", "disabled"]) : undefined);
  set("note", chance(0.2) ? pick(random, ["Quota unavailable.", "", hostile(random, 3)]) : undefined);
  return l;
}

function snapshot(): Record<string, unknown> {
  const s: Record<string, unknown> = {
    providerId: pick(random, ["anthropic", "openai", "google", "local"]),
    providerLabel: pick(random, ["Claude Code", "Codex", "Google (Antigravity)", "Local · LM Studio", hostile(random, 2)]),
    scopeKey: "scope",
    billingMode: pick(random, ["subscription", "api", "local", "unknown"]),
    status: pick(random, ["available", "available", "partial", "unsupported", "authentication_required", "temporarily_unavailable"]),
    freshness: pick(random, ["live", "observed"]),
    source: pick(random, ["Claude Code SDK control request get_usage (experimental)", "codex app-server", hostile(random, 3)]),
    limits: Array.from({ length: pick(random, [0, 1, 2, 3, 5, 8]) }, (_, i) => limit(i)),
    facts: Array.from({ length: pick(random, [0, 0, 1, 2]) }, (_, i) => {
      const f: Record<string, unknown> = { id: `f${i}`, label: pick(random, ["Extra usage", "G1 credits remaining", hostile(random, 2)]), value: pick(random, ["Off", "0", "N/A — local inference", hostile(random, 3)]) };
      const tone = pick(random, [undefined, "muted", "warning", "error", "success"]);
      if (tone) f.tone = tone;
      return f;
    }),
  };
  if (chance(0.7)) {
    const account: Record<string, string> = {};
    for (const key of ["label", "plan", "authMethod"]) if (chance(0.6)) account[key] = pick(random, ["dev@example.com", "Pro", "claude.ai", "", hostile(random, 2)]);
    s.account = account;
  }
  if (chance(0.8)) s.retrievedAt = NOW - pick(random, [0, 1000, 4_999, 5_000, 42_000, 59_499, 59_500, 5 * MIN, 3 * HOUR, 2 * DAY, 8 * DAY, -10_000]);
  if (chance(0.35)) s.message = pick(random, ["Codex reports included usage is currently blocked for this account.", "", hostile(random, 8), "word ".repeat(60)]);
  if (chance(0.35)) s.description = pick(random, ["Within each group, models share a weekly limit and a 5-hour limit. Quota is consumed proportionally to the cost of the tokens.", "", hostile(random, 8)]);
  if (chance(0.5)) s.links = Array.from({ length: pick(random, [0, 1, 2]) }, () => ({ label: pick(random, ["Usage", "G1 credits", hostile(random, 1)]), url: pick(random, ["https://claude.ai/settings/usage", "https://antigravity.google/g1-upgrade"]) }));
  return s;
}

function view(): Record<string, unknown> {
  const hasSnapshot = chance(0.88);
  const v: Record<string, unknown> = {
    scopeKey: "scope",
    snapshot: hasSnapshot ? snapshot() : null,
    origin: hasSnapshot ? pick(random, ["live", "cached", "stale"]) : pick(random, [null, "stale"]),
    inFlight: chance(0.25),
    nextRefreshAt: 0,
  };
  if (chance(0.4)) v.lastError = pick(random, ["HTTP 429", "HTTP 429 Too Many Requests from the usage endpoint", "", hostile(random, 6)]);
  return v;
}

const formatters = {
  percent: percents.concat(Array.from({ length: 60 }, randomPercent)).map((value) => ({ value: value ?? null, text: rows.formatPercent(value) })),
  bar: Array.from({ length: 200 }, () => {
    const used = randomPercent() ?? 0;
    const width = int(random, -2, 40);
    return { used, width, text: rows.renderUsageBar(used, width) };
  }),
  duration: durations.concat(Array.from({ length: 100 }, randomDuration)).map((ms) => ({ ms, text: rows.formatDurationShort(ms) })),
  reset: Array.from({ length: 300 }, () => {
    const [zone, offset] = pick(random, ZONES);
    const now = NOW + Math.floor(random() * 2 * DAY) - DAY;
    const resetsAt = chance(0.1) ? null : now + randomDuration();
    return { resetsAt, now, zone, offset, text: rows.formatResetTime(resetsAt ?? undefined, now, zone) ?? null };
  }),
  checked: Array.from({ length: 200 }, () => {
    const at = NOW - randomDuration();
    return { at, now: NOW, text: rows.formatCheckedAgo(at, NOW) };
  }),
};

const views = Array.from({ length: 150 }, (_, index) => {
  const v = view();
  const [zone, offset] = pick(random, ZONES);
  const now = NOW + (chance(0.5) ? 0 : Math.floor(random() * DAY));
  const widths = index < 3
    ? Array.from({ length: 160 }, (_, w) => w + 1)
    : [1, 12, 20, 34, 40, 59, 60, 61, 76, 95, 160, ...Array.from({ length: 3 }, () => int(random, 1, 160))];
  const cases = widths.map((width) => {
    const compact = chance(0.4);
    const refreshAvailableAt = pick(random, [0, now, now + 1, now + 999, now + 12_000, now + 59_999, now + 60_000, now + 5 * MIN, now - 1000]);
    const scrollable = chance(0.5);
    return {
      width, compact, refreshAvailableAt, scrollable,
      body: rows.buildUsagePanelRows(v, { width, now, compact, timeZone: zone }),
      footer: rows.buildUsageFooterRows(v, { width, now, timeZone: zone, refreshAvailableAt, scrollable }),
    };
  });
  return { view: v, now, zone, offset, cases };
});

writeGolden("ui", "panels_work_usage_rows.json", { runtime: runtimeInfo(), formatters, views });

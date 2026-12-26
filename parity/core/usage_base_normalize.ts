/**
 * Goldens for `ubume_core::usage::normalize` and the usage cooldown setting: percentages,
 * reset times, window labels, limit states, provider text, plan names and scope keys, over a
 * seeded corpus with missing, null, negative, fractional, absurd and hostile values.
 *
 * Local times are read in Asia/Kolkata (+05:30, no daylight saving), so the Rust side replays
 * them with a fixed offset.
 */
process.env.TZ = "Asia/Kolkata";

import { int, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const normalize = await load("src/core/usage/normalize.ts");
const { resolveUsageCooldownMs, DEFAULT_USAGE_COOLDOWN_MS } = await load("src/core/usage/usageService.ts");

if (new Date(0).getTimezoneOffset() !== -330) throw new Error("the time zone did not apply");

const random = rng(20261208);
const chance = (probability: number) => random() < probability;

/** A number as JSON: non-finite values become their names. */
const num = (value: number | undefined) =>
  value === undefined ? null : Number.isFinite(value) ? value : String(value);

/** An `unknown` input: `{}` for undefined, `{ v }` otherwise. */
const unknownInput = (value: unknown) => (value === undefined ? {} : { v: value });

/** Removes unpaired surrogates, which a Rust string cannot hold (DIVERGENCES.md #4). */
const wellFormed = (text: string | undefined) =>
  text === undefined ? null : text.replace(/[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/g, "");

// ── Numbers ──────────────────────────────────────────────────────────────────────────────────
const specialNumbers = [
  0, -0, 1, -1, 0.5, 0.25, 0.1, 0.3, 0.7, 0.9999999999999999, 1.0000000000000002, 99.99, 100, 100.00000000000001, 101,
  42.5, 33.333333333333336, 66.66666666666667, 1e-7, 5e-324, -5e-324, 1e21, 1e300, -1e300, 2 ** 53, 2 ** 53 + 2,
  Number.MAX_SAFE_INTEGER, Number.MAX_VALUE, 1440, 10080, 60, 45, 300, 1439, 2880, 90.5, 0.001, 1e-300,
];
const jsonOnlyValues: unknown[] = [
  "50", "0.5", "", " ", "abc", null, true, false, [], [50], {}, { value: 50 }, "100%", "1e2",
];
function randomNumber(): number {
  switch (int(random, 0, 6)) {
    case 0:
      return random() * 2 - 0.5;
    case 1:
      return random() * 140 - 20;
    case 2:
      return int(random, -5, 105);
    case 3:
      return Math.round(random() * 1000) / 10;
    case 4:
      return (random() - 0.5) * 10 ** int(random, -10, 25);
    case 5:
      return pick(random, specialNumbers);
    default:
      return int(random, 0, 100) / int(random, 1, 300);
  }
}

const percentValues: unknown[] = [
  ...specialNumbers,
  ...jsonOnlyValues,
  undefined,
  ...Array.from({ length: 1500 }, randomNumber),
];
const percents = percentValues.map((value) => ({
  ...unknownInput(value),
  percent: num(normalize.normalizePercent(value)),
  fraction: num(normalize.percentFromFraction(value)),
}));

const nonFinite = [Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY];
const totalPool = [...specialNumbers, ...nonFinite, undefined, 0, 50, 100, 32768, 1000000];
const ofTotal = Array.from({ length: 2500 }, () => {
  const total = chance(0.3) ? pick(random, totalPool) : chance(0.5) ? int(random, -10, 200000) : randomNumber() * 1000;
  let part: number | undefined;
  if (chance(0.2)) part = pick(random, totalPool);
  else if (typeof total === "number" && Number.isFinite(total) && chance(0.6)) part = Math.floor(random() * (total + 2));
  else part = randomNumber() * 100;
  return { part: num(part), total: num(total), result: num(normalize.percentOfTotal(part, total)) };
});

// ── Reset times ──────────────────────────────────────────────────────────────────────────────
const BASE_NOW = Date.parse("2026-10-09T12:00:00Z");
const DAY = 86_400_000;
const nows = [BASE_NOW, 0, 1_700_000_000_000, 1_796_734_509_123, -86_400_000, 1e11, 99_999_999_999 * 1000];
const randomNow = () => (chance(0.7) ? BASE_NOW + int(random, -500, 500) * DAY + int(random, 0, DAY) : pick(random, nows));

function isoAround(now: number): string {
  const offsetDays = pick(random, [0, 0, 0, 1, -1, 7, 30, 399, 400, 401, -399, -401, 1000]);
  const instant = now + offsetDays * DAY + int(random, -DAY, DAY);
  if (!Number.isFinite(instant) || Math.abs(instant) > 8.64e15) return "2026-10-09T17:00:00Z";
  const iso = new Date(instant).toISOString();
  switch (int(random, 0, 9)) {
    case 0:
      return iso;
    case 1:
      return iso.replace(".000Z", "Z").replace(/\.\d{3}Z$/, "Z");
    case 2:
      return iso.replace("Z", "+00:00");
    case 3:
      return iso.replace(/\.\d{3}Z$/, `.${String(int(random, 0, 999999)).padStart(6, "0")}+00:00`);
    case 4:
      return iso.replace("Z", pick(random, ["+05:30", "-08:00", "+0200", "-1130", "+14:00", "+24:00", "-00:00"]));
    case 5:
      return iso.slice(0, 19);
    case 6:
      return iso.slice(0, 16);
    case 7:
      return iso.slice(0, 10);
    case 8:
      return ` ${iso}\n`;
    default:
      return iso.toLowerCase();
  }
}

const freeFormTexts = [
  "Thu, 09 Oct 2026 17:00:00 GMT", "Oct 9 2026", "October 9, 2026 17:00", "2026/10/09", "10/09/2026", "abc 2026",
  "2026-10-9", "9 Oct 2026 17:00 UTC", "Fri Oct 09 2026 17:00:00 GMT+0000", "2026-10-09 17:00:00", "2026-10-09T17:00:00 Z",
  "1 2 3", "tomorrow", "now", "Invalid Date", "2026-10-09T17:00:00.Z", "2026-10-09T17", "２０２６-10-09",
];
const garbageTexts = [
  "", " ", "\t\n", "\u00a0", "\u2028", "not a date", "NaN", "Infinity", "-1", "+5", "1e9", "0x10", "1_000", "1,000",
  "0", "00", "0.0", "1", "1.", ".5", "1.5", "١٧٩١٥٦٥٢٠٠", "1791565200", "1791565200000", "1791565200.5",
  " 1791565200 ", "1791565200000.25", "99999999999", "100000000000", "100000000001", "9".repeat(400),
  `${"9".repeat(30)}.${"9".repeat(30)}`, "17915652000000000000", "\u001b[31m2026-10-09T17:00:00Z", "2026-10-09T17:00:00Z\u0000",
];
const resetValues: Array<{ value: unknown; now: number }> = [];
for (const text of [...freeFormTexts, ...garbageTexts]) resetValues.push({ value: text, now: BASE_NOW });
for (const value of [...specialNumbers, ...jsonOnlyValues.filter((v) => typeof v !== "string"), undefined]) {
  resetValues.push({ value, now: BASE_NOW });
}
const target = Date.parse("2026-10-09T17:00:00Z");
for (const value of [target, target / 1000, String(target / 1000), String(target), 99_999_999_999, 100_000_000_000]) {
  resetValues.push({ value, now: BASE_NOW });
}
for (let index = 0; index < 2500; index += 1) {
  const now = randomNow();
  let value: unknown;
  switch (int(random, 0, 7)) {
    case 0:
    case 1:
    case 2:
      value = isoAround(now);
      break;
    case 3: {
      const instant = now + int(random, -450, 450) * DAY;
      value = chance(0.5) ? instant / 1000 : instant;
      if (chance(0.3)) value = Math.floor(value as number);
      break;
    }
    case 4: {
      const instant = now + int(random, -450, 450) * DAY;
      const seconds = chance(0.5) ? Math.floor(instant / 1000) : instant / 1000;
      value = chance(0.5) ? String(seconds) : ` ${Math.floor(instant)} `;
      break;
    }
    case 5:
      value = pick(random, [...garbageTexts, ...freeFormTexts]);
      break;
    case 6:
      value = randomNumber() * 10 ** int(random, 0, 12);
      break;
    default:
      value = pick(random, [null, true, {}, [], undefined, -5, 0, 1]);
  }
  resetValues.push({ value, now });
}
// The grammar `ubume_core::time::parse_iso` reads; any other text the engine accepts is free-form.
const ISO = /^([+-]\d{6}|\d{4})(-\d{2}(-\d{2})?)?([Tt]\d{2}:\d{2}(:\d{2}(\.\d+)?)?([Zz]|[+-]\d{2}:?\d{2})?)?$/;
const resets = resetValues.map(({ value, now }) => {
  const trimmed = typeof value === "string" ? value.trim() : "";
  const freeForm =
    typeof value === "string" && trimmed !== "" && !/^\d+(\.\d+)?$/.test(trimmed) && !ISO.test(trimmed) &&
    Number.isFinite(Date.parse(trimmed));
  return { ...unknownInput(value), now, result: num(normalize.parseResetTime(value, now)), freeForm };
});
const resetEpochs = [...nonFinite, ...specialNumbers, ...Array.from({ length: 300 }, () => randomNumber() * 1e12)].map(
  (value) => {
    const now = randomNow();
    return { value: num(value), now, result: num(normalize.parseResetTime(value, now)) };
  },
);

// ── Window labels, percent pairs and limit states ────────────────────────────────────────────
const windowValues = [
  undefined, ...nonFinite, ...specialNumbers, 5, 15, 30, 120, 180, 240, 300, 360, 720, 1440, 2880, 4320, 10080, 20160,
  43200, 44640, 525600, 10080.5, 1440.25, -10080, -60,
  ...Array.from({ length: 600 }, () =>
    chance(0.5) ? int(random, -10, 20) * pick(random, [1, 15, 60, 1440, 10080]) : randomNumber() * 1000,
  ),
];
const windows = windowValues.map((minutes) => ({
  minutes: num(minutes),
  label: normalize.windowLabel(minutes) ?? null,
}));

const maybe = (probability: number) => (chance(probability) ? randomNumber() * (chance(0.5) ? 1 : 100) : undefined);
const pairs = Array.from({ length: 800 }, () => {
  const input: Record<string, number> = {};
  const used = maybe(0.5);
  const remaining = maybe(0.5);
  if (used !== undefined) input.usedPercent = used;
  if (remaining !== undefined) input.remainingPercent = remaining;
  const result = normalize.completePercentPair(input);
  return {
    usedPercent: num(used),
    remainingPercent: num(remaining),
    result: { usedPercent: num(result.usedPercent), remainingPercent: num(result.remainingPercent) },
  };
});

const states = Array.from({ length: 1500 }, () => {
  const limit: Record<string, unknown> = {
    id: "a",
    label: "a",
    unit: pick(random, ["percent", "tokens", "requests"]),
  };
  for (const key of ["used", "remaining", "total", "usedPercent", "remainingPercent"]) {
    if (chance(0.45)) {
      limit[key] = chance(0.3) ? pick(random, [0, -0, -1, 0.5, -0.0001, 100, 1e-9, -1e9]) : randomNumber() * 100;
    }
  }
  if (chance(0.15)) limit.state = pick(random, ["ok", "exhausted", "disabled"]);
  return { limit, state: normalize.deriveLimitState(limit) ?? null };
});

// ── Provider text and plan names ─────────────────────────────────────────────────────────────
const fragments = [
  "Gemini", "Models", "plus", "pro", "max_20x", "team-plan", "enterprise", "free", "  ", "\t", "\n", "\r\n", "\r",
  "\u00a0", "\u2003", "\u3000", "\u2028", "\ufeff", "\u200b", "\u001b[31m", "\u001b[0m", "\u001b]0;title\u0007",
  "\u001b]8;;http://x\u001b\\", "\u001bP1;2|x\u001b\\", "\u001bM", "\u0085", "\u009b", "\u0000", "\u0007", "\u007f",
  "漢字", "日本語", "한국어", "é", "e\u0301", "👍", "👨‍👩‍👧", "🇯🇵", "ß", "ŉ", "ǆ", "ﬀ", "ı", "i", "ǰ", "ΐ", "𐐨",
  "_", "-", "__", "--", "_-_", " - ", "a", "b", "x", "Z", "1", "20x", "…", "\u0600", "\u202e", "ἀ", "ᾳ",
];
function randomText(maxParts: number): string {
  let text = "";
  const parts = int(random, 0, maxParts);
  for (let index = 0; index < parts; index += 1) text += pick(random, fragments);
  return text;
}
const lengths = [undefined, 1, 2, 3, 4, 5, 10, 30, 40, 60, 120, 160, 200, 240, 400];
const textValues: Array<{ value: unknown; maxLength: number | undefined }> = [
  { value: "  Gemini\n\u001b[31mModels\u001b[0m  ", maxLength: undefined },
  { value: 42, maxLength: undefined },
  { value: "   ", maxLength: undefined },
  { value: "abcdef", maxLength: 4 },
  { value: "a".repeat(239), maxLength: undefined },
  { value: "a".repeat(240), maxLength: undefined },
  { value: "a".repeat(241), maxLength: undefined },
  { value: `${"a".repeat(238)}👍`, maxLength: undefined },
  { value: `${"a".repeat(239)}👍`, maxLength: undefined },
  { value: `${"a".repeat(237)}👍b`, maxLength: undefined },
  { value: "x".repeat(5000), maxLength: undefined },
  { value: null, maxLength: undefined },
  { value: undefined, maxLength: undefined },
  { value: ["a"], maxLength: undefined },
  { value: { a: 1 }, maxLength: undefined },
  { value: true, maxLength: undefined },
  ...Array.from({ length: 2500 }, () => ({
    value: chance(0.1) ? randomText(80) : randomText(12),
    maxLength: pick(random, lengths),
  })),
];
const texts = textValues.map(({ value, maxLength }) => ({
  ...unknownInput(value),
  maxLength: maxLength ?? null,
  result: wellFormed(normalize.cleanProviderText(value, maxLength)),
}));

const planValues: unknown[] = [
  "plus", "max_20x", "pro", "", "   ", "_plus", "plus_", "_", "-", "a-b_c d", "team--plan", "ENTERPRISE", "𐐨abc",
  "𐐨", "ßtudio", "ŉx", "ǆungla", "ﬀ", "ı", "ǰ", "ΐ", "x".repeat(60), `${"a".repeat(38)}👍`, `${"a".repeat(39)}👍`,
  42, null, undefined, {}, [],
  ...Array.from({ length: 2000 }, () => randomText(6)),
];
// Every BMP character whose upper case differs from itself, as the first letter of a word.
for (let cp = 0; cp <= 0xffff; cp += 1) {
  if (cp >= 0xd800 && cp <= 0xdfff) continue;
  const ch = String.fromCharCode(cp);
  if (ch.toUpperCase() !== ch) planValues.push(`${ch}z`, `a ${ch}`);
}
const plans = planValues.map((value) => ({
  ...unknownInput(value),
  result: wellFormed(normalize.formatPlanName(value)),
}));

// ── Scope keys ───────────────────────────────────────────────────────────────────────────────
const providerIds = ["openai", "anthropic", "google", "mistral", "local", "codexa-native", "codexa-cupy"];
const backendKinds = [
  "codex-cli-auth", "claude-code-auth", "mistral-vibe-cli-auth", "antigravity-cli-auth", "openai-api-key",
  "anthropic-api-key", "local-openai-compatible", "codexa-native-pytorch", "codexa-cupy", "unavailable",
];
const localBackends = ["lm-studio", "unsloth"];
const pathTexts = [
  "", "/usr/local/bin/codex", "C:\\Program Files\\claude.exe", "claude", "a|b", "http://127.0.0.1:1234/v1",
  "https://api.anthropic.com", " spaced path ", "漢字/bin", "👍", "\u0000",
];
const scopes = Array.from({ length: 1200 }, () => {
  const route: Record<string, unknown> = {
    providerId: pick(random, providerIds),
    modelId: "m",
    backendKind: pick(random, backendKinds),
  };
  if (chance(0.4)) route.localBackend = pick(random, localBackends);
  let config: Record<string, unknown> | undefined;
  if (chance(0.7)) {
    config = {};
    for (const key of ["codexCommandPath", "claudeCommandPath", "antigravityCommandPath", "baseUrl", "apiKey"]) {
      if (chance(0.5)) config[key] = pick(random, pathTexts);
    }
    if (chance(0.4)) config.localBackend = pick(random, localBackends);
  }
  return { route, config: config ?? null, key: normalize.buildUsageScopeKey(route, config) };
});

// ── Cooldown ─────────────────────────────────────────────────────────────────────────────────
const cooldownTexts = [
  undefined, "", " ", "5", "0", "9999", "-3", "abc", "600", "600.0004", "599.9995", "0.0005", "0.0004", "1.5", " 7 ",
  "\u00a07\u00a0", "1e3", "+5", "5.", ".5", "0x10", "١٢", "30", "00030", "0.4995", "2.5", "1".repeat(400),
  ...Array.from({ length: 300 }, () =>
    chance(0.5) ? String(int(random, 0, 1000)) : (random() * pick(random, [1, 10, 1000])).toFixed(int(random, 0, 6)),
  ),
];
const cooldowns = cooldownTexts.map((text) => ({
  text: text ?? null,
  result: resolveUsageCooldownMs(text === undefined ? {} : { UBUME_USAGE_COOLDOWN_SECONDS: text }),
}));

writeGolden("core", "usage_base_normalize.json", {
  runtime: runtimeInfo(),
  offsetMinutes: 330,
  defaultCooldownMs: DEFAULT_USAGE_COOLDOWN_MS,
  percents,
  ofTotal,
  resets,
  resetEpochs,
  windows,
  pairs,
  states,
  texts,
  plans,
  scopes,
  cooldowns,
});

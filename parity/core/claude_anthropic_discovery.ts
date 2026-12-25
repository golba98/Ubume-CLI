/**
 * Goldens for the direct Anthropic API model inventory: the inventory parser over random
 * entries, the API base and models URL, and whole paginated fetches against scripted pages.
 *
 * A fetch scenario lists the pages to answer with, in order (status and body text); requests
 * past the list get HTTP 500. Recorded URLs have the scripted origin replaced by `<origin>`.
 */
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

isolate();
const discovery = await load("src/core/providerRuntime/anthropicDiscovery.ts");

const random = rng(20261213);
const chance = (probability: number) => random() < probability;
const ORIGIN = "http://127.0.0.1:41999";

// ── Inventory entries ────────────────────────────────────────────────────────────────────
const IDS = ["claude-future-99-8", "claude-opus-4-8", "claude-sonnet-5", "new", " ", "", "é-model", "claude-haiku-4-5"];
const ODD = [null, 0, -3, 2.5, true, false, "", "x", [], {}, { supported: "yes" }];
const odd = () => pick(random, ODD);
const LEVEL_KEYS = ["low", "medium", "high", "xhigh", "max", "x", "ultra_high", "Low"];

function capability(): unknown {
  const roll = random();
  if (roll < 0.4) return { supported: chance(0.6) };
  if (roll < 0.6) return odd();
  return { supported: chance(0.5), detail: odd() };
}

function effort(): unknown {
  if (chance(0.2)) return odd();
  const record: Record<string, unknown> = {};
  const keys = [...LEVEL_KEYS].sort(() => random() - 0.5).slice(0, int(random, 0, 6));
  if (chance(0.3)) keys.splice(int(random, 0, keys.length), 0, "supported");
  else record.supported = chance(0.7) ? true : pick(random, [false, "true", null]);
  for (const key of keys) record[key] = key === "supported" ? chance(0.8) : chance(0.75) ? { supported: chance(0.7) } : odd();
  return record;
}

function entry(): unknown {
  if (chance(0.06)) return odd();
  const item: Record<string, unknown> = {};
  if (chance(0.93)) item.id = chance(0.9) ? pick(random, IDS) : odd();
  if (chance(0.6)) item.display_name = chance(0.8) ? pick(random, ["Claude Future 99.8", "  Padded  ", "", " ", "Opus"]) : odd();
  if (chance(0.4)) item.line = chance(0.8) ? pick(random, ["future", "opus", ""]) : odd();
  if (chance(0.5)) item.max_input_tokens = chance(0.8) ? pick(random, [131072, 200000, 1_000_000, 0, -1]) : odd();
  if (chance(0.15)) item.lifecycle = pick(random, ["retired", "active", "deprecated", null]);
  if (chance(0.7)) {
    if (chance(0.1)) item.capabilities = odd();
    else {
      const caps: Record<string, unknown> = {};
      if (chance(0.6)) caps.image_input = capability();
      if (chance(0.6)) caps.thinking = capability();
      if (chance(0.7)) caps.effort = effort();
      item.capabilities = caps;
    }
  }
  if (chance(0.1)) item.extra = { nested: [1, "two"] };
  return item;
}

const parses: unknown[] = [];
for (const body of [{}, { data: [{}, null] }, { data: [] }, null, [], { data: {} }, "text", { data: "x" }])
  parses.push(parse(body));
for (let index = 0; index < 700; index++) {
  const data = Array.from({ length: int(random, 0, 5) }, entry);
  parses.push(parse(chance(0.05) ? { data, has_more: odd() } : { data }));
}
function parse(body: unknown) {
  try {
    return { body, models: discovery.parseAnthropicModels(body) };
  } catch (error) {
    return { body, error: (error as Error).message };
  }
}

// ── API base and URLs ────────────────────────────────────────────────────────────────────
const BASES = ["", "https://api.example.com", "https://api.example.com/", "https://api.example.com/v1", "https://api.example.com/v1///", "http://h:8080/proxy/", "https://h/v1/", "https://h/x?q=1"];
const bases: unknown[] = [];
for (const configured of [undefined, ...BASES])
  for (const environment of [undefined, "", "https://env.example.com", "https://env.example.com/v1/"]) {
    if (environment === undefined) delete process.env.ANTHROPIC_BASE_URL;
    else process.env.ANTHROPIC_BASE_URL = environment;
    const config = configured === undefined ? undefined : { baseUrl: configured };
    bases.push({ configured: configured ?? null, environment: environment ?? null, base: discovery.anthropicApiBase(config) });
  }
// Hardened rule (appended so the cases above keep their places): https anywhere, plain http only on
// loopback, no embedded credentials; anything else is Anthropic's own endpoint.
const HOSTILE_BASES = ["http://remote.example/v1", "https://user:pass@h/v1", "https://user@h", "http://:pw@localhost:1", "http://localhost:1/v1/",
  "http://LOCALHOST/proxy", "http://LOCALHOST./v1", "http://127.1/v1", "http://127.0.0.1:9", "http://[::1]:9/v1/", "http://[::2]/v1", "http://128.0.0.1",
  "http://localhost@evil.example", "http://%6cocalhost/v1", "ftp://localhost/v1", "nope", "https://", "http://loc\talhost/v1", " https://padded.example/v1 ",
  "HTTPS://Upper.Example/V1", "http://0x7f.1/v1", "http://localhost.evil.example"];
for (const configured of HOSTILE_BASES)
  for (const environment of [undefined, "https://env.example.com"]) {
    if (environment === undefined) delete process.env.ANTHROPIC_BASE_URL;
    else process.env.ANTHROPIC_BASE_URL = environment;
    bases.push({ configured, environment: environment ?? null, base: discovery.anthropicApiBase({ baseUrl: configured }) });
  }
for (const environment of HOSTILE_BASES) {
  process.env.ANTHROPIC_BASE_URL = environment;
  bases.push({ configured: null, environment, base: discovery.anthropicApiBase(undefined) });
}
delete process.env.ANTHROPIC_BASE_URL;

// ── Fetches ──────────────────────────────────────────────────────────────────────────────
interface Page {
  status: number;
  body: string;
}
const json = (value: unknown, status = 200): Page => ({ status, body: JSON.stringify(value) });
const sample = { id: "claude-future-99-8", display_name: "Claude Future 99.8", line: "future", max_input_tokens: 131072, capabilities: { image_input: { supported: true }, thinking: { supported: true }, effort: { supported: true, low: { supported: true }, medium: { supported: false }, max: { supported: true } } } };

interface Fetch {
  name: string;
  config?: { apiKey?: string; baseUrl?: string };
  envKey?: string;
  pages: Page[];
}
const fetches: Fetch[] = [
  { name: "pagination with the configured key and endpoint", config: { apiKey: "fixture", baseUrl: `${ORIGIN}/v1` }, pages: [json({ data: [sample], has_more: true, last_id: sample.id }), json({ data: [sample, { id: "new" }], has_more: false })] },
  ...[401, 403, 429, 500].map((status) => ({ name: `HTTP ${status}`, config: { apiKey: "secret-fixture" }, pages: [{ status, body: "secret-fixture" }] })),
  { name: "invalid pagination repeats a cursor", config: { apiKey: "fixture" }, pages: Array.from({ length: 3 }, () => json({ data: [sample], has_more: true, last_id: sample.id })) },
  { name: "no credentials", pages: [json({ data: [] })] },
  { name: "empty configured key falls back to the environment", config: { apiKey: "" }, envKey: "env-key", pages: [json({ data: [] })] },
  { name: "environment key", envKey: "env-key", pages: [json({ data: [{ id: "a" }], has_more: false })] },
  { name: "malformed JSON", config: { apiKey: "k" }, pages: [{ status: 200, body: "{nope" }] },
  { name: "empty body", config: { apiKey: "k" }, pages: [{ status: 200, body: "" }] },
  { name: "missing last id", config: { apiKey: "k" }, pages: [json({ data: [{ id: "a" }], has_more: true })] },
  { name: "empty last id", config: { apiKey: "k" }, pages: [json({ data: [{ id: "a" }], has_more: true, last_id: "" })] },
  { name: "has_more not true ends", config: { apiKey: "k" }, pages: [json({ data: [{ id: "a" }], has_more: "true", last_id: "a" })] },
  { name: "a body that is not an object", config: { apiKey: "k" }, pages: [json([])] },
  { name: "a cursor needing escapes", config: { apiKey: "k" }, pages: [json({ data: [{ id: "a b&c" }], has_more: true, last_id: "a b&c/é?" }), json({ data: [{ id: "z" }] })] },
  { name: "a later page fails", config: { apiKey: "k" }, pages: [json({ data: [{ id: "a" }], has_more: true, last_id: "a" }), { status: 503, body: "busy" }] },
  { name: "a 3xx status", config: { apiKey: "k" }, pages: [{ status: 304, body: "" }] },
  { name: "later duplicates replace earlier entries in place", config: { apiKey: "k" }, pages: [json({ data: [{ id: "a", display_name: "A1" }, { id: "b" }], has_more: true, last_id: "b" }), json({ data: [{ id: "a", display_name: "A2" }, { id: "c" }] })] },
  { name: "base url with a path and query", config: { apiKey: "k", baseUrl: `${ORIGIN}/proxy?tenant=1&limit=5` }, pages: [json({ data: [{ id: "a" }] })] },
];
for (let index = 0; index < 120; index++) {
  const pages: Page[] = [];
  const count = int(random, 1, 5);
  const used: string[] = [];
  for (let page = 0; page < count; page++) {
    const roll = random();
    if (roll < 0.08) pages.push({ status: pick(random, [400, 401, 403, 404, 429, 500, 502]), body: pick(random, ["", "nope", '{"error":{}}']) });
    else if (roll < 0.12) pages.push({ status: 200, body: pick(random, ["", "{", "null", "[]", '"x"', "1"]) });
    else {
      const more = page < count - 1 ? chance(0.9) : chance(0.2);
      const last = chance(0.9) ? `cursor-${chance(0.15) && used.length ? pick(random, used) : int(random, 0, 9)}` : pick(random, ["", null, 3]);
      if (typeof last === "string") used.push(last);
      const data = Array.from({ length: int(random, 0, 3) }, entry);
      pages.push(json(chance(0.05) ? { data: odd() } : { data, has_more: more, ...(more || chance(0.3) ? { last_id: last } : {}) }));
    }
  }
  const scenario: Fetch = { name: `random ${index}`, pages };
  if (chance(0.85)) scenario.config = { apiKey: pick(random, ["k", "key-2"]), ...(chance(0.3) ? { baseUrl: pick(random, [`${ORIGIN}/v1`, `${ORIGIN}/`, `${ORIGIN}/base/v1/`]) } : {}) };
  else if (chance(0.7)) scenario.envKey = "env";
  fetches.push(scenario);
}

const runs: unknown[] = [];
for (const scenario of fetches) {
  if (scenario.envKey === undefined) delete process.env.ANTHROPIC_API_KEY;
  else process.env.ANTHROPIC_API_KEY = scenario.envKey;
  const providerConfig = { baseUrl: ORIGIN, ...(scenario.config ?? {}) };
  const requests: unknown[] = [];
  const fetchImpl = async (url: URL | string, init?: RequestInit) => {
    const headers = init?.headers as Record<string, string>;
    requests.push({ url: String(url).replace(ORIGIN, "<origin>"), apiKey: headers["x-api-key"] ?? null, version: headers["anthropic-version"] ?? null });
    const page = scenario.pages[requests.length - 1] ?? { status: 500, body: "" };
    return new Response(page.body, { status: page.status });
  };
  const result = await discovery.fetchAnthropicModels({ providerConfig, fetchImpl });
  runs.push({ scenario, requests, result });
}
delete process.env.ANTHROPIC_API_KEY;


// The raw JSON text of what the catalog publishes for a listing (`modelCatalog.ts`: every entry
// becomes `{ ...model, providerId, verifiedAt }`), which is what `ubume models` prints and the
// model cache keeps. Appended after the original goldens; the Rust side compares the text.
const PUBLISHED_AT = 1797768629252;
const published = (models: Record<string, unknown>[], providerId: string) =>
  JSON.stringify(models.map((model) => ({ ...model, providerId, verifiedAt: PUBLISHED_AT })));
const listings = parses
  .filter((entry) => "models" in entry)
  .map((entry) => ({
    body: entry.body,
    text: published(entry.models as Record<string, unknown>[], "anthropic"),
  }));

writeGolden("core", "claude_anthropic_discovery.json", { runtime: runtimeInfo(), parses, bases, runs, listings });

/**
 * Goldens for the disk model caches (`modelCache.ts`), run in an isolated home.
 *
 * Each case lays out Ubume's cache, the cache from before the rename, a cache in another
 * folder and Codex's `models_cache.json` (any of which may be missing, corrupt or oddly
 * shaped), then runs a seeded sequence of loads, saves and startup seed reads. After every
 * step it records what each call returned and the exact text of every cache file, so the
 * Rust side must write the same bytes and read what the reference wrote.
 *
 * Files are named by role, never by path, so the goldens hold no path of this machine.
 * Entries handed to a save list their keys in the order of the `ProviderModel` interface,
 * the order the Rust type writes them. `TZ` is UTC so local-time dates are reproducible.
 */
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

process.env.TZ = "UTC";
const root = isolate();
const cache = await load("src/core/models/modelCache.ts");

const home = process.env.HOME as string;
const codexHome = process.env.CODEX_HOME as string;
const FILES: Record<string, string> = {
  ubume: join(home, ".ubume-model-cache.json"),
  legacy: join(home, ".codexa-model-cache.json"),
  custom: join(root, "custom", "cache.json"),
  missingDir: join(root, "missing", "cache.json"),
  directory: join(root, "custom", "folder.json"),
  codex: join(codexHome, "models_cache.json"),
  codexAlt: join(root, "custom", "models_cache.json"),
};
const RECORDED = ["ubume", "legacy", "custom", "codex", "codexAlt"];

const random = rng(20261209);
const chance = (p: number) => random() < p;
const TEXT = ["gpt-5", "GPT 5", "claude-opus", "😀 model", "日本語", "a\r\nb", "tab\there", "", " padded ", " ", "x".repeat(70)];
const SECRET_KEYS = ["apiKey", "API_KEY", "api_key", "Authorization", "accessToken", "access-token", "refreshtoken", "REFRESH_TOKEN", "credentials", "credential", "cookie", "Cookies", "password", "secret", "Secret", "secrets", "ſecret", "token"];

function rawValue(depth: number): unknown {
  const roll = random();
  if (depth > 2 || roll < 0.3) return pick(random, [null, true, 0, -0, 1.5, 1e21, 123456789012345678, "v", "😀", ""]);
  if (roll < 0.45) return Array.from({ length: int(random, 0, 3) }, () => rawValue(depth + 1));
  const record: Record<string, unknown> = {};
  for (let i = int(random, 0, 4); i > 0; i--) {
    const key = chance(0.4) ? pick(random, SECRET_KEYS) : pick(random, ["provider", "name", "10", "2", "nested", "__proto__", "selectors"]);
    record[key] = rawValue(depth + 1);
  }
  return record;
}

const LEVEL_IDS = ["low", "medium", "high", "xhigh", "ultra", "max"];
function levels(): unknown {
  if (chance(0.4)) return null;
  return Array.from({ length: int(random, 0, 3) }, () => ({
    id: pick(random, LEVEL_IDS),
    label: pick(random, TEXT),
    description: chance(0.5) ? null : pick(random, TEXT),
  }));
}

/** A model whose keys follow the `ProviderModel` interface order. */
function model(options: { agy?: boolean; extra?: boolean } = {}): Record<string, unknown> {
  const m: Record<string, unknown> = {};
  if (chance(0.2)) m.mistralExecutionClass = pick(random, ["native-vibe", "custom-vibe", "local-vibe", "direct-mistral-api", "unsupported"]);
  if (chance(0.15)) m.executionVerified = chance(0.5);
  if (chance(0.2)) m.providerId = pick(random, ["openai", "anthropic", "google", "mistral"]);
  if (chance(0.1)) m.deployment = pick(random, ["local", "remote", "unknown"]);
  if (chance(0.2)) m.verifiedAt = pick(random, [0, 1_700_000_000_000, 1.5]);
  if (chance(0.2)) m.available = pick(random, [true, false, null]);
  if (chance(0.1)) m.capabilities = { chat: true, tools: null, vision: false, reasoning: true };
  if (chance(0.15)) m.contextWindow = pick(random, [null, 0, 128000, 1048576]);
  if (chance(0.15))
    m.reasoningControl = pick(random, [
      { kind: "unknown" },
      { kind: "fixed", label: "Thinking" },
      { kind: "levels", levels: [{ id: "low", label: "Low", description: null }], default: "low", transport: "parameter" },
      { kind: "budget", min: 1024, max: 32768, default: -1, auto: true, canDisable: false },
    ]);
  const id = pick(random, TEXT);
  m.id = id;
  m.modelId = chance(0.8) ? id : pick(random, TEXT);
  m.label = pick(random, TEXT);
  m.description = chance(0.5) ? null : pick(random, TEXT);
  m.defaultReasoningLevel = chance(0.5) ? null : pick(random, LEVEL_IDS);
  m.supportedReasoningLevels = levels();
  if (chance(0.7)) m.source = pick(random, ["discovered", "config", "fallback", "claude-code", "settings"]);
  if (chance(0.1)) m.canonicalId = pick(random, TEXT);
  if (chance(0.1)) m.family = "gpt";
  if (chance(0.05)) m.version = "5";
  if (chance(0.05)) m.isFallback = chance(0.5);
  if (chance(0.05)) m.discoveryKind = pick(random, ["models", "aliases"]);
  if (chance(0.05)) m.effortSource = "claude-code";
  if (chance(0.05)) m.effortVerified = true;
  if (options.agy) m.raw = { provider: pick(random, ["antigravity", "google"]), selectors: {}, apiKey: "k" };
  else if (chance(0.4)) m.raw = rawValue(0);
  if (options.extra && chance(0.3)) m.futureField = pick(random, TEXT);
  return m;
}

function entry(options: { agy?: boolean; extra?: boolean } = {}): Record<string, unknown> {
  const e: Record<string, unknown> = {
    discoveredAt: pick(random, [0, 1, 1_700_000_000_000, 1.25, -5, 1e21]),
  };
  if (chance(0.25)) e.backendKind = pick(random, ["antigravity-cli-auth", "codex-cli-auth"]);
  e.models = Array.from({ length: int(random, 0, 3) }, () => model(options));
  if (options.extra && chance(0.2)) e.note = "kept";
  return e;
}

function invalidEntry(): unknown {
  return pick(random, [
    null,
    [],
    "entry",
    { models: [] },
    { discoveredAt: "1", models: [] },
    { discoveredAt: 1, models: {} },
    { discoveredAt: 1, models: [null] },
    { discoveredAt: 1, models: [{ id: "a", modelId: "a" }] },
    { discoveredAt: 1, models: [{ id: "a", modelId: "a", label: 3 }] },
    { discoveredAt: 1, models: [[]] },
  ]);
}

const PROVIDER_KEYS = ["openai", "anthropic", "google", "mistral", "local", "codexa-native", "antigravity", "foo"];
function cacheText(): string | null {
  const roll = random();
  if (roll < 0.2) return null;
  if (roll < 0.3) return pick(random, ["", "{ not json", "null", "[]", "1", '"x"', "﻿{}", '{"version":1,"providers":{}}', '{"version":1,"providers":[]}']);
  const record: Record<string, unknown> = {};
  if (chance(0.15)) record["10"] = "ten";
  const version = random();
  if (version < 0.75) record.version = 1;
  else if (version < 0.85) record.version = pick(random, [2, "1", null]);
  const shape = random();
  if (shape < 0.85) {
    const providers: Record<string, unknown> = {};
    if (chance(0.1)) providers["2"] = entry();
    for (const key of PROVIDER_KEYS)
      if (chance(0.55)) providers[key] = chance(0.85) ? entry({ agy: key === "google" && chance(0.5), extra: true }) : invalidEntry();
    record.providers = providers;
  } else if (shape < 0.95) record.providers = pick(random, [[], null, "x"]);
  if (chance(0.15)) record.legacyGoogleCli = chance(0.5) ? null : entry();
  if (chance(0.15)) record.localConnections = { "obsolete-key": entry() };
  if (chance(0.05)) record.__proto__ = 1;
  let text = chance(0.5) ? JSON.stringify(record, null, 2) : JSON.stringify(record);
  if (chance(0.1)) text = text.replace('"version": 1', '"version": 1.0').replace('"version":1', '"version":1e0');
  if (chance(0.1)) text = `${text}\n`;
  return text;
}

const FETCHED = [
  "2026-07-12T03:23:48.012262527Z",
  "2026-07-12T03:23:48Z",
  "2026-07-12T03:23:48.5+02:00",
  "2026-07-12",
  "2026-07-12T03:23:48",
  " 2026-07-12T03:23:48Z ",
  "Sun, 12 Jul 2026 03:23:48 GMT",
  "not a date",
  "",
  "   ",
  "2026-13-40T00:00:00Z",
];
function seedText(): string | null {
  const roll = random();
  if (roll < 0.15) return null;
  if (roll < 0.22) return pick(random, ["", "not json", "[]", "null", '{"models":{}}', '{"models":null}']);
  const record: Record<string, unknown> = {};
  if (chance(0.85)) record.fetched_at = chance(0.9) ? pick(random, FETCHED) : pick(random, [12345, null, true]);
  record.client_version = "0.144.1";
  record.models = Array.from({ length: int(random, 0, 4) }, () => {
    if (chance(0.1)) return pick(random, [null, "gpt-5", 3, []]);
    const m: Record<string, unknown> = {};
    if (chance(0.9)) m.slug = chance(0.85) ? pick(random, ["gpt-5.6-sol", "gpt-5.5", " gpt-pad ", "😀"]) : pick(random, ["", "  ", 5, null]);
    if (chance(0.8)) m.display_name = chance(0.85) ? pick(random, ["GPT-5.6-Sol", "GPT 5.5", " Spaced "]) : pick(random, ["", "  ", 7]);
    if (chance(0.6)) m.description = pick(random, ["Latest model.", null, "", "  x  ", 4]);
    if (chance(0.7)) m.default_reasoning_level = pick(random, ["medium", "high", "", null, " low "]);
    if (chance(0.75))
      m.supported_reasoning_levels = chance(0.9)
        ? Array.from({ length: int(random, 0, 4) }, () =>
            chance(0.85)
              ? {
                  effort: pick(random, ["low", "medium", "high", "xhigh", "ultra", "none", "extra-high", "x_y z", "  ", "", 3]),
                  ...(chance(0.6) ? { description: pick(random, ["Fast", "", null, " Deep "]) } : {}),
                }
              : pick(random, [null, "low", []]),
          )
        : pick(random, [null, "low", {}]);
    if (chance(0.7)) m.visibility = pick(random, ["list", "hide", " hide ", "HIDE", "", null]);
    return m;
  });
  return JSON.stringify(record);
}

function read(role: string): string | null {
  try {
    return readFileSync(FILES[role] as string, "utf8");
  } catch {
    return null;
  }
}
function layout(files: Record<string, string | null>): void {
  rmSync(join(root, "custom"), { recursive: true, force: true });
  rmSync(join(root, "missing"), { recursive: true, force: true });
  for (const role of ["ubume", "legacy", "codex"]) rmSync(FILES[role] as string, { force: true });
  mkdirSync(join(root, "custom", "folder.json"), { recursive: true });
  for (const [role, text] of Object.entries(files)) if (text !== null) writeFileSync(FILES[role] as string, text);
}

/** `discoveredAt` as JSON can carry it: non-finite numbers become their names. */
function encodeEntry(value: Record<string, unknown>): Record<string, unknown> {
  const at = value.discoveredAt as number;
  return Number.isFinite(at) ? value : { ...value, discoveredAt: String(at) };
}

const LOAD_NAMES = ["openai", "anthropic", "google", "mistral", "local", "codexa-native", "antigravity", "foo"];
const FILE_CHOICES = [null, null, null, "ubume", "custom", "custom", "legacy", "missingDir", "directory"];
const cases = Array.from({ length: 260 }, () => {
  const initial: Record<string, string | null> = {
    ubume: cacheText(),
    legacy: chance(0.4) ? cacheText() : null,
    custom: chance(0.4) ? cacheText() : null,
    codex: seedText(),
    codexAlt: chance(0.3) ? seedText() : null,
  };
  layout(initial);
  const steps: unknown[] = [];
  let lastSaved = "openai";
  let lastSavedFile: string | null = null;
  let lastFiles: Record<string, string | null> = { ...initial };
  for (let step = int(random, 3, 9); step > 0; step--) {
    const roll = random();
    let op: Record<string, unknown>;
    let result: unknown;
    if (roll < 0.35) {
      const recent = chance(0.5);
      const provider = recent ? lastSaved : pick(random, LOAD_NAMES);
      const file = recent ? lastSavedFile : pick(random, FILE_CHOICES);
      op = { op: "load", provider, file };
      result = file === null ? cache.loadCachedProviderModels(provider) : cache.loadCachedProviderModels(provider, FILES[file]);
    } else if (roll < 0.7) {
      const provider = pick(random, ["openai", "anthropic", "google", "mistral", "local", "codexa-native"]);
      const file = pick(random, FILE_CHOICES);
      lastSaved = provider;
      lastSavedFile = file;
      const value = chance(0.05)
        ? { discoveredAt: pick(random, [Number.NaN, Number.POSITIVE_INFINITY]), models: [model()] }
        : entry({ agy: provider === "google" && chance(0.3) });
      op = { op: "save", provider, file, entry: encodeEntry(value) };
      result = file === null ? cache.saveCachedProviderModels(provider, value) : cache.saveCachedProviderModels(provider, value, FILES[file]);
      result = result ?? null;
    } else if (roll < 0.8) {
      const file = pick(random, [null, "codex", "codexAlt", "missingDir"]);
      op = { op: "codexSeed", file };
      result = file === null ? cache.loadCodexSeedModels() : cache.loadCodexSeedModels(FILES[file]);
    } else {
      const options: Record<string, string> = {};
      const codexFile = pick(random, [null, "codex", "codexAlt", "missingDir"]);
      const providerFile = pick(random, [null, "ubume", "custom", "legacy", "missingDir"]);
      if (codexFile) options.codexCacheFile = FILES[codexFile] as string;
      if (providerFile) options.providerCacheFile = FILES[providerFile] as string;
      const capabilities = chance(0.5);
      op = { op: capabilities ? "seededCapabilities" : "seededOpenAi", codexFile, providerFile };
      result = capabilities ? cache.loadSeededCodexCapabilities(options) : cache.loadSeededOpenAiModels(options);
    }
    // Only files whose text changed in this step, to keep the golden small.
    const files: Record<string, string | null> = {};
    for (const role of RECORDED) {
      const text = read(role);
      if (text !== lastFiles[role]) files[role] = text;
      lastFiles[role] = text;
    }
    steps.push({ op, result: result ?? null, files, missingDir: existsSync(join(root, "missing")) });
  }
  return { initial, steps };
});

writeGolden("core", "models_cache.json", { runtime: runtimeInfo(), cases });

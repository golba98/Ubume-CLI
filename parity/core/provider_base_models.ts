/**
 * Goldens for the provider model tables and resolvers: capability profiles and DeepSeek family
 * detection, context metadata and its formatters, the feature matrix, Claude Code effort
 * levels, the Codex capability conversion, the Anthropic fallback models, the local
 * interaction mode, saved provider identity and the local backend rule.
 *
 * Every lookup that can be cached runs on a fresh cache, and seeded call sequences replay
 * the caching itself. `Date.now()` is pinned so timestamps are reproducible.
 */
import { isolate, int, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

isolate();
const NOW = 1_765_195_200_000;
Date.now = () => NOW;

const capability = await load("src/core/providerRuntime/capabilityProfile.ts");
const context = await load("src/core/providerRuntime/contextMetadata.ts");
const features = await load("src/core/providerRuntime/featureCapabilities.ts");
const models = await load("src/core/providerRuntime/models.ts");
const interaction = await load("src/core/providerRuntime/localInteraction.ts");
const identity = await load("src/core/providerLauncher/providerIdentity.ts");
const localBackend = await load("src/core/providerLauncher/localBackend.ts");

const random = rng(8122026);
const chance = (probability: number) => random() < probability;

const PROVIDERS = ["openai", "anthropic", "google", "mistral", "local", "codexa-native", "codexa-cupy"];
const BACKENDS = [
  "codex-cli-auth", "claude-code-auth", "mistral-vibe-cli-auth", "antigravity-cli-auth", "openai-api-key",
  "anthropic-api-key", "local-openai-compatible", "codexa-native-pytorch", "codexa-cupy", "unavailable",
];
const MODEL_IDS = [
  "deepseek-r1", "DeepSeek-R1-Distill-Qwen-32B", "deepseek-ai/DeepSeek-R1-Distill-Qwen-14B-GGUF",
  "bartowski/deepseek-v3-q4_k_m:latest", "vendor/notdeepseekish-model", "deep seek", "deep_._seek", "deep-seek-",
  "xdeepseek", "deepseekx", "deepseek1", "ſdeepseek", "Deep Seek", "deep seek", "deep\u0085seek",
  "DEEPSEEK", "deepKseek", "deep:seek/x", "qwen/qwen3.6-27b", "google/gemma-4-26b-a4b", "gemini-2.5-pro",
  "gemini-2.5-flash", "gemini-2.5-flash-lite", "gemini-3-flash-preview", "gemini-3.1-pro-preview",
  "gemini-3.1-flash-lite-preview", "gemini-2.5-flash-custom", "claude-sonnet-4-6", "claude-haiku-4-5", "sonnet",
  "opus", "haiku", "Claude-Sonnet-4-6", "gpt-5.5", "GPT-5.5", "GPT-5 Codex", "gpt-5\tcodex", "GPT-5  Codex",
  "gpt-5.4", "gpt-5.4-mini", "GPT-5.3-Codex", "gpt-5.2", "gpt-5.1-codex", "gpt-5.1 codex mini", "gpt-5-codex-mini",
  "gpt-5-unknown", "", " ", "model-a", "日本語モデル", "😀-model", "constructor", "__proto__", "toString",
];
const RAW_FIELDS = [
  "supports_system_prompt", "supportsSystemPrompt", "system_prompt", "has_system_prompt", "supports_streaming",
  "supportsStreaming", "streaming", "stream_supported", "supports_tool_calls", "supportsToolCalls", "tool_calls",
  "supports_tools", "function_calling", "has_tools", "max_output_tokens", "maxOutputTokens", "max_new_tokens",
  "max_tokens_output", "supports_vision", "supportsVision", "loaded_context_length", "context_length", "contextLength",
  "max_context_length", "maxContextLength", "n_ctx", "ctx_len", "max_tokens", "max_input_tokens", "id", "name",
  "model", "display_name", "publisher", "repo", "path", "type", "capabilities",
];
const NESTED = ["model_info", "modelInfo", "metadata", "details", "config", "raw", "other"];
/**
 * Token counts are held as unsigned 64-bit integers in Rust, so whole numbers of 2^64 and
 * above (which JavaScript accepts) are out of the corpus; see the report of this package.
 */
const NUMBERS = [1, 2, 4096, 8192, 32768, 64000, 262144, 0, -1, -0, 1.5, 4096.0000001, 2 ** 53 + 2, 2 ** 62, 2 ** 63 + 2 ** 11];
function rawValue(field: string): unknown {
  if (field === "capabilities") return pick(random, [["tool_use"], ["vision"], [], ["tool_use", "vision"], "tool_use", [1]]);
  if (["id", "name", "model", "display_name", "publisher", "repo", "path"].includes(field))
    return pick(random, [...MODEL_IDS, 42, null]);
  switch (int(random, 0, 4)) {
    case 0:
      return chance(0.5);
    case 1:
      return pick(random, NUMBERS);
    case 2:
      return pick(random, ["true", "false", "4096", "", "yes"]);
    case 3:
      return pick(random, [null, [], {}]);
    default:
      return int(random, 1, 300000);
  }
}
function rawRecord(depth = 0): Record<string, unknown> {
  const record: Record<string, unknown> = {};
  const count = int(random, 0, 5);
  for (let index = 0; index < count; index++) {
    const field = pick(random, RAW_FIELDS);
    record[field] = rawValue(field);
  }
  if (depth === 0 && chance(0.5)) {
    const nested = pick(random, NESTED);
    record[nested] = chance(0.85) ? rawRecord(1) : pick(random, [null, "x", [1]]);
  }
  return record;
}
function rawMetadata(): unknown {
  const roll = random();
  if (roll < 0.25) return undefined;
  if (roll < 0.3) return null;
  if (roll < 0.33) return pick(random, ["string", 42, [], true]);
  return rawRecord();
}
function providerConfig(modelId: string): unknown {
  if (chance(0.45)) return undefined;
  if (chance(0.1)) return {};
  const models: Record<string, unknown> = {};
  const target = chance(0.8) ? modelId : pick(random, MODEL_IDS);
  const entry: Record<string, unknown> = {};
  for (const key of ["supportsStreaming", "supportsToolCalls", "supportsSystemPrompt", "supportsVision"])
    if (chance(0.35)) entry[key] = chance(0.5);
  if (chance(0.35)) entry.maxOutputTokens = pick(random, [0, 1, 2048, 4096, 131072]);
  if (chance(0.4)) entry.contextLength = pick(random, [0, 1, 4096, 16384, 128000, 2 ** 40]);
  if (chance(0.15)) entry.reasoningPreference = "high";
  // An own property even for names such as `__proto__`, as `JSON.parse` creates it.
  Object.defineProperty(models, target, { value: entry, enumerable: true, writable: true, configurable: true });
  return { models };
}
const CONNECTIONS = [undefined, "conn-a", "conn-b", ""];

function lookup() {
  const modelId = pick(random, MODEL_IDS);
  return {
    providerId: pick(random, PROVIDERS),
    modelId,
    providerConfig: providerConfig(modelId),
    rawMetadata: rawMetadata(),
    connectionKey: pick(random, CONNECTIONS),
  };
}

/** A lookup as JSON: undefined fields are left out. */
const asJson = (value: unknown) => JSON.parse(JSON.stringify(value ?? null));

// ── Capability profiles and families ─────────────────────────────────────────────────────
const profiles: unknown[] = [];
for (let index = 0; index < 2500; index++) {
  const options = lookup();
  capability.clearModelCapabilityProfileCache();
  profiles.push({ options: asJson(options), hasRaw: options.rawMetadata !== undefined, result: asJson(capability.resolveModelCapabilityProfileCached(options)) });
}
const profileSequences: unknown[] = [];
for (let index = 0; index < 250; index++) {
  capability.clearModelCapabilityProfileCache();
  const base = lookup();
  const calls: unknown[] = [];
  for (let step = 0; step < int(random, 2, 6); step++) {
    const options = chance(0.3) ? lookup() : { ...base, rawMetadata: chance(0.5) ? undefined : rawMetadata() };
    if (chance(0.1)) {
      capability.clearModelCapabilityProfileCache();
      calls.push({ clear: true });
      continue;
    }
    calls.push({ options: asJson(options), hasRaw: options.rawMetadata !== undefined, result: asJson(capability.resolveModelCapabilityProfileCached(options)) });
  }
  profileSequences.push(calls);
}
const families: unknown[] = [];
for (const modelId of MODEL_IDS) families.push({ modelId, hasRaw: false, raw: null, family: capability.detectLocalModelFamily(modelId) });
for (let index = 0; index < 800; index++) {
  const modelId = pick(random, MODEL_IDS);
  const raw = rawMetadata();
  families.push({ modelId, hasRaw: raw !== undefined, raw: asJson(raw), family: capability.detectLocalModelFamily(modelId, raw) });
}

// ── Context metadata ─────────────────────────────────────────────────────────────────────
const contexts: unknown[] = [];
for (let index = 0; index < 2500; index++) {
  const options = lookup();
  context.clearModelContextMetadataCache();
  const asyncResult = await context.resolveModelContextLength(options);
  context.clearModelContextMetadataCache();
  const syncResult = context.resolveModelContextLengthCached(options);
  contexts.push({
    options: asJson(options),
    hasRaw: options.rawMetadata !== undefined,
    async: asJson(asyncResult),
    sync: asJson(syncResult),
    spec: asJson(context.contextMetadataToModelSpec(asyncResult)),
  });
}
const contextSequences: unknown[] = [];
for (let index = 0; index < 250; index++) {
  context.clearModelContextMetadataCache();
  const base = lookup();
  const calls: unknown[] = [];
  for (let step = 0; step < int(random, 2, 6); step++) {
    const options = chance(0.3) ? lookup() : { ...base, rawMetadata: chance(0.5) ? undefined : rawMetadata() };
    if (chance(0.1)) {
      context.clearModelContextMetadataCache();
      calls.push({ clear: true });
      continue;
    }
    const sync = chance(0.5);
    const result = sync ? context.resolveModelContextLengthCached(options) : await context.resolveModelContextLength(options);
    calls.push({ options: asJson(options), hasRaw: options.rawMetadata !== undefined, sync, result: asJson(result) });
  }
  contextSequences.push(calls);
}
const FORMAT_NUMBERS = [
  0, -0, 1, 7, 512, 999, 1000, 1049, 1050, 1051, 1500, 9999, 99_949, 99_950, 99_999, 100_000, 100_499, 100_500, 128_000,
  200_000, 999_499, 999_500, 999_999, 1_000_000, 1_048_576, 1_049_999, 1_050_000, 2.5, 1234.5678, -5, -1500, 1e21, 1e-7,
  NaN, Infinity, -Infinity, 2 ** 53, 64_000, 262_144,
];
const formats = FORMAT_NUMBERS.map((value) => ({
  value: Object.is(value, -0) ? "-0" : Number.isFinite(value) ? value : String(value),
  length: context.formatContextLength(value),
  compact: context.formatContextCompact(value),
}));
formats.push({ value: null as never, length: context.formatContextLength(null), compact: "" });
const METER_VALUES = [undefined, null, 0, 1, 640, 32000, 64000, 64001, 1e9, -10, 0.5, 33.3, NaN, Infinity];
const LIMITS = [null, 0, 1, 64000, 200_000, 1_048_576, -1, 0.5, NaN, Infinity];
const meters: unknown[] = [];
const encode = (value: number | null | undefined) =>
  value === undefined ? "undefined" : value === null ? null : Number.isFinite(value) ? value : String(value);
for (const used of METER_VALUES)
  for (const limit of LIMITS) meters.push({ used: encode(used), limit: encode(limit), text: context.formatContextMeter(used, limit) });

// ── Feature matrix ───────────────────────────────────────────────────────────────────────
const MODEL_VARIANTS: unknown[] = [
  undefined,
  { reasoningControl: { kind: "unknown" } },
  { reasoningControl: { kind: "unsupported" } },
  { reasoningControl: { kind: "fixed", label: "Always on" } },
  { reasoningControl: { kind: "levels", levels: [], default: "high", transport: "parameter" } },
  { reasoningControl: { kind: "budget", min: 0, max: 10, default: -1, auto: true, canDisable: false } },
  { capabilities: { chat: true, tools: true, vision: null, reasoning: null } },
  { capabilities: { chat: true, tools: false, vision: null, reasoning: null } },
  { capabilities: { chat: true, tools: null, vision: null, reasoning: null }, reasoningControl: { kind: "unsupported" } },
];
const reasons: string[] = [];
const reasonIndex = (reason: string) => {
  let index = reasons.indexOf(reason);
  if (index < 0) {
    reasons.push(reason);
    index = reasons.length - 1;
  }
  return index;
};
const matrix: unknown[] = [];
for (const provider of PROVIDERS)
  for (const backend of BACKENDS)
    for (const [variant, model] of MODEL_VARIANTS.entries())
      for (const mode of [undefined, "agent", "chat"]) {
        const full = model
          ? { id: "m", modelId: "m", label: "m", description: null, defaultReasoningLevel: null, supportedReasoningLevels: null, ...(model as object) }
          : undefined;
        const row = features.providerFeatureCapabilities(provider, backend, full, mode);
        if (Object.keys(row).join() !== features.PROVIDER_FEATURES.join()) throw new Error("feature order changed");
        matrix.push({
          provider,
          backend,
          variant,
          mode: mode ?? null,
          features: Object.values(row).map((value: any) => [value.support, value.source, reasonIndex(value.reason)]),
        });
      }

// ── Claude Code effort ───────────────────────────────────────────────────────────────────
const PREFIXES = ["", "", "anthropic/", "us.anthropic.", "bedrock:", "x", "a.", "vertex/", "-", "claude-", "CLAUDE-"];
const FAMILY_WORDS = ["fable", "opus", "sonnet", "haiku", "Opus", "SONNET", "haiku2", "claude", "mythos"];
const VERSIONS = ["5", "5-1", "5-5", "4-7", "4-8", "4-6", "4-5", "4-1", "4", "3", "3-5", "3-7", "4-0", "6", "45", "5-5-20260101",
  "4-6-20250929", "4-20250514", "5-20251", "5--5", "5-", "", "4-7-1", "3-7-20250219", "10", "5-55"];
const SUFFIXES = ["", "", "[1m]", "[1M]", "-v1", "-v", "-v1:0", ":0", "@20240620", "@x", "x", "-latest", " ", "/", ".1"];
const efforts: unknown[] = [];
const effortIds = new Set<string>([
  "claude-opus-4-7", "claude-3-7-sonnet", "claude-sonnet-3-7", "bedrock:claude-opus-5-v1", "claude-opus-4-5x",
  "anthropic/claude-haiku-5-5[1m]", "claude-sonnet-4-6-20260101", "claude-opus-4-5-20251101", "claude-İ-opus-4-7",
  "claude-opus-4-7claude-opus-4-6", "x.claude-opus-4-7 claude-sonnet-4-6", "claude-opus-4-1:claude-opus-5",
]);
while (effortIds.size < 4000) {
  effortIds.add(
    pick(random, PREFIXES) + "claude-" + pick(random, FAMILY_WORDS) + "-" + pick(random, VERSIONS) + pick(random, SUFFIXES) +
      (chance(0.1) ? `.claude-${pick(random, FAMILY_WORDS)}-${pick(random, VERSIONS)}` : ""),
  );
}
for (const id of effortIds) efforts.push({ id, effort: models.getKnownClaudeCodeEffort(id) });

// ── Codex capability conversion ──────────────────────────────────────────────────────────
const SOURCES = [undefined, "discovered", "claude-code", "claude-code-command", "claude-code-package", "claude-code-cache",
  "claude-code-config", "settings", "config", "fallback"];
const LEVEL_IDS = ["low", "medium", "high", "xhigh", "max", "minimal", "ultra-think", "deep_reasoning", "", "a b"];
function providerModel(index: number): Record<string, unknown> {
  const id = `model-${index}-${int(random, 0, 3)}`;
  const model: Record<string, unknown> = {
    id,
    modelId: chance(0.8) ? id : `${id}-alt`,
    label: `Model ${index}`,
    description: chance(0.5) ? `About ${index}` : null,
    defaultReasoningLevel: chance(0.5) ? pick(random, LEVEL_IDS) : null,
    supportedReasoningLevels: chance(0.5)
      ? Array.from({ length: int(random, 0, 3) }, () => ({ id: pick(random, LEVEL_IDS), label: "L", description: chance(0.5) ? "d" : null }))
      : null,
  };
  const source = pick(random, SOURCES);
  if (source) model.source = source;
  if (chance(0.4)) model.available = pick(random, [true, false, null]);
  if (chance(0.3)) model.reasoningControl = pick(random, MODEL_VARIANTS.slice(1, 6) as { reasoningControl: unknown }[]).reasoningControl;
  if (chance(0.2)) model.raw = { id };
  if (chance(0.2)) model.contextWindow = pick(random, [8192, null]);
  return model;
}
const conversions: unknown[] = [];
for (let index = 0; index < 300; index++) {
  const list = Array.from({ length: int(random, 0, 4) }, (_, at) => providerModel(at));
  const current = pick(random, ["", "model-0-0", "model-1-1", "model-0-0-alt", "missing"]);
  conversions.push({ models: list, current, result: asJson(models.providerModelsToCodexCapabilities(list, current)) });
}
const effortLevels: unknown[] = [];
for (let index = 0; index < 200; index++) {
  const ids = Array.from({ length: int(random, 0, 5) }, () => pick(random, [...LEVEL_IDS, "  spaced  ", "x-y_z", "ÉCLAIR"]));
  effortLevels.push({ ids, levels: models.getClaudeCodeEffortLevels(ids) });
}

// ── Small rules ──────────────────────────────────────────────────────────────────────────
const interactions: unknown[] = [];
for (const configured of [undefined, "chat", "agent"])
  for (const tools of [undefined, null, true, false])
    interactions.push({ configured: configured ?? null, tools: tools === undefined ? "undefined" : tools, mode: interaction.localInteractionMode(configured, tools) });

const identities: unknown[] = [];
const PROVIDER_VALUES: unknown[] = [undefined, null, "google", "antigravity", "openai", "anthropic", "", "Google", 42, true, {}];
const BACKEND_VALUES: unknown[] = [undefined, "agy", "antigravity-cli-auth", "codex-cli-auth", "", "AGY", 7, null];
for (const providerId of PROVIDER_VALUES)
  for (const backendKind of BACKEND_VALUES)
    for (const explicit of [false, true])
      identities.push({
        providerId: typeof providerId === "string" ? providerId : null,
        backendKind: typeof backendKind === "string" ? backendKind : null,
        explicit,
        result: identity.resolveProviderIdentity(providerId, backendKind, explicit),
      });

const backends: unknown[] = [];
const CONFIGS = [{}, { providers: {} }, { providers: { local: {} } }, { providers: { local: { localBackend: "unsloth" } } },
  { providers: { local: { localBackend: "lm-studio" } } }, { providers: { openai: { localBackend: "unsloth" } } }];
for (const config of CONFIGS)
  for (const route of [undefined, "lm-studio", "unsloth"])
    backends.push({ config, route: route ?? null, result: localBackend.resolveLocalBackend(config, route) });

writeGolden("core", "provider_base_profiles.json", {
  runtime: runtimeInfo(),
  profiles,
  profileSequences,
  families,
});
writeGolden("core", "provider_base_context.json", {
  runtime: runtimeInfo(),
  now: NOW,
  contexts,
  contextSequences,
  formats,
  meters,
});
writeGolden("core", "provider_base_tables.json", {
  runtime: runtimeInfo(),
  now: NOW,
  reasons,
  variants: MODEL_VARIANTS.map((model) =>
    model
      ? { id: "m", modelId: "m", label: "m", description: null, defaultReasoningLevel: null, supportedReasoningLevels: null, ...(model as object) }
      : null,
  ),
  matrix,
  efforts,
  conversions,
  effortLevels,
  fallbackModels: models.ANTHROPIC_FALLBACK_MODELS,
  claudeEffortLevels: models.CLAUDE_CODE_EFFORT_LEVELS,
  interactions,
  identities,
  backends,
  legacyGoogleMessage: identity.LEGACY_GOOGLE_MESSAGE,
  features: features.PROVIDER_FEATURES,
});

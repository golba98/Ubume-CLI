/**
 * Goldens for `app/providers/providerActions.ts`: the pure decisions behind the provider picker.
 * Every function runs over a seeded corpus that includes hostile text: placeholders that end in
 * "default", catalogs that list aliases, odd casing, characters that fold to ASCII letters in
 * some case mappings, line separators, and diagnostics of the wrong type.
 *
 * A saved level belongs to a model since the redesign, and without one there is none. So a level
 * is only saved here together with the model that is being activated.
 *
 * Run: bun parity/cli/app_providers_actions.ts
 */
import { int, isolate, load, pick, rng, writeGolden } from "../lib.ts";

isolate();
const actions = await load("src/app/providers/providerActions.ts");
const random = rng(2026_1217_1);
const maybe = (chance: number) => random() < chance;

const PROVIDERS = ["openai", "anthropic", "google", "mistral", "local", "codexa-native", "codexa-cupy"];
const NAMES = ["OpenAI Codex CLI", "Google", "Claude Code", "Mistral Vibe CLI", "Local", "日本語 😀", "", "x".repeat(60)];
const MODEL_IDS = [
  "gpt-5", "gemini-3.8-flash", "claude-x", "Vibe default", "Google default", "Claude Code default", "default", "x default",
  "mistral-medium-3.5", "qwen", "", "Default", "model-default", "日本-default", "alias-a",
];
const REASONING = ["low", "medium", "high", "xhigh", "", "none", "日本"];

function model(modelId: string) {
  const entry: Record<string, unknown> = {
    id: maybe(0.2) ? `id-${modelId}` : modelId,
    modelId,
    label: modelId,
    description: null,
    defaultReasoningLevel: maybe(0.4) ? pick(random, REASONING) : null,
    supportedReasoningLevels: null,
  };
  if (maybe(0.3)) entry.available = pick(random, [true, false, null]);
  if (maybe(0.15)) entry.canonicalId = pick(random, MODEL_IDS);
  if (maybe(0.15)) entry.raw = { aliases: [pick(random, MODEL_IDS), pick(random, MODEL_IDS)] };
  if (maybe(0.1)) entry.raw = { vibeAliases: [pick(random, MODEL_IDS)] };
  return entry;
}

function catalog() {
  const count = int(random, 0, 5);
  return Array.from({ length: count }, () => model(pick(random, MODEL_IDS)));
}

function provider() {
  const id = pick(random, PROVIDERS);
  return {
    id,
    displayName: pick(random, NAMES),
    currentModel: pick(random, MODEL_IDS),
    backendType: "unavailable",
    routeMode: pick(random, ["in-ubume", "launch-only"]),
    enabled: true,
    statusLabel: "",
    launchCommand: null,
    isDefault: maybe(0.5),
    isActiveRoute: false,
    routeUnavailableReason: null,
  };
}

// isUsableSavedModel
const usable: unknown[] = [];
for (let index = 0; index < 700; index += 1) {
  const saved = maybe(0.1) ? null : pick(random, MODEL_IDS);
  const models = catalog();
  const verified = maybe(0.5);
  usable.push({
    model: saved,
    catalog: models,
    verified,
    output: actions.isUsableSavedModel(saved ?? undefined, models, verified),
  });
}

// resolveProviderActivation
const activation: unknown[] = [];
for (let index = 0; index < 1500; index += 1) {
  const chosen = provider();
  const config: Record<string, unknown> = {};
  if (maybe(0.7)) {
    const entry: Record<string, unknown> = {};
    if (maybe(0.7)) {
      entry.currentModel = pick(random, MODEL_IDS);
      if (maybe(0.6)) entry.currentReasoning = pick(random, REASONING);
    }
    config.providers = maybe(0.8) ? { [chosen.id]: entry } : { [pick(random, PROVIDERS)]: entry };
  }
  if (maybe(0.5)) {
    const route: Record<string, unknown> = {
      providerId: maybe(0.6) ? chosen.id : pick(random, PROVIDERS),
      modelId: pick(random, MODEL_IDS),
      backendKind: "unavailable",
    };
    const saved = (config.providers as Record<string, { currentModel?: string }> | undefined)?.[chosen.id];
    const itsModel = saved?.currentModel ?? chosen.currentModel;
    if (maybe(0.7) && (route.providerId !== chosen.id || maybe(0.8))) {
      route.reasoning = pick(random, REASONING);
      if (route.providerId === chosen.id) route.modelId = itsModel;
    }
    config.activeRoute = route;
  }
  const discovery: Record<string, unknown> = { models: catalog() };
  if (maybe(0.7)) discovery.freshness = pick(random, ["verified", "unverified"]);
  if (maybe(0.5)) discovery.complete = maybe(0.6);
  const input = {
    provider: chosen,
    config,
    discovery,
    rejected: maybe(0.15),
    catalogMarksUnavailable: maybe(0.15),
    sessionReasoningLevel: "",
  };
  activation.push({ input, output: actions.resolveProviderActivation(input) });
}

// Notices
const notices: unknown[] = [];
for (let index = 0; index < 300; index += 1) {
  const chosen = provider();
  const configured = maybe(0.5);
  const label = pick(random, ["OpenAI / gpt", "", "Local / qwen", "日本 / 😀"]);
  notices.push({
    provider: chosen,
    configured,
    label,
    unavailable: actions.routeUnavailableMessage(chosen),
    defaultNotice: actions.workspaceDefaultNotice(chosen, configured, label),
  });
}

// Local backend badges
const MESSAGES = [
  "", "Request timed out", "timed out", "TIMED OUT", "operation timeout", "Timeout", "time out", "ETIMEDOUT",
  "HTTP 401", "http 403", "HTTP 404", "HTTP 500", "HTTP 503 Service Unavailable", "http 5xx", "HTTP 5001",
  "Invalid API key", "invalid credential supplied", "the key was rejected", "credential is invalid",
  "invalid\nkey", "invalid key", "invalid credential", "key\r\ninvalid", "invalid key", "Authentication failed",
  "authentication required", "please authenticate", "identity check", "api key missing", "apikey", "api-key", "api_key", "api\nkey",
  "Unauthorized", "Forbidden", "Internal Server Error", "internal server error", "ECONNREFUSED", "fetch failed",
  "No model is loaded", "no models were returned", "NO MODEL IS LOADED", "no model  is loaded", "LM Studio is unavailable at http://127.0.0.1:1234/v1.",
  "ſecret key invalid", "invalıd key", "invalid Key", "HTTP ٣٠١", "HTTP 5٠٠", "HTTP 5١٢",
  "日本語のエラー", "x".repeat(400), "érror timed out", "😀 timeout 😀",
];
const SELECTED = [undefined, "qwen", " qwen ", "  ", "", 12, true, null, "日本 model", " nbsp ", "﻿bom"];
const ENDPOINTS = [undefined, "loading", "no-models", "ok", "no-model", null, 4];
const STATES = ["ready", "not-configured"];
const badges: unknown[] = [];
for (let index = 0; index < 1500; index += 1) {
  const validation: Record<string, unknown> = { status: pick(random, STATES) };
  if (maybe(0.8)) validation.message = pick(random, MESSAGES);
  if (maybe(0.7)) {
    const diagnostics: Record<string, unknown> = {};
    const selected = pick(random, SELECTED);
    if (selected !== undefined) diagnostics.selectedModel = selected;
    const endpoint = pick(random, ENDPOINTS);
    if (endpoint !== undefined) diagnostics.endpointCheckResult = endpoint;
    validation.diagnostics = diagnostics;
  }
  const fallback = pick(random, ["", "fallback", "Model loaded"]);
  badges.push({
    validation,
    fallback,
    badge: actions.localBackendStatusFromValidation(validation),
    selected: actions.selectedLocalModel(validation, fallback),
  });
}
const errors = MESSAGES.map((message) => ({ message, badge: actions.localBackendStatusFromError(message) }));

// Setup commands
const COMMANDS = ["npm install -g @openai/codex", "curl -fsSL https://x/install.sh | bash", "irm https://a | iex", "", "a && b", "日本"];
const setups: unknown[] = [];
for (const install of COMMANDS) {
  for (const setup of [undefined, "", "codex login", "agy", "vibe --setup"]) {
    for (const windows of [false, true]) {
      const plan: Record<string, unknown> = { installCommand: install };
      if (setup !== undefined) plan.setupCommand = setup;
      setups.push({ plan, windows, output: actions.buildSetupSpawn(plan, windows) });
    }
  }
}

writeGolden("cli", "app_providers_actions.json", { usable, activation, notices, badges, errors, setups });

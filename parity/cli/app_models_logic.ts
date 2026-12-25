/**
 * Goldens for the pure decisions of the model hooks: `selectionLogic` and `catalogLogic`.
 *
 * A corpus of capabilities (every kind of reasoning control, with and without advertised
 * levels), reasoning values and failure messages is run through the reference functions.
 */
import { isolate, int, oracle, pick, rng, writeGolden } from "../lib.ts";

isolate();

const selection = await import(oracle("src/app/models/selectionLogic.ts"));
const catalog = await import(oracle("src/app/models/catalogLogic.ts"));

const random = rng(20260201);
const level = (id: string) => ({ id, label: id, description: null });
const levelIds = ["low", "medium", "high", "xhigh", "max", "minimal"];
const reasonings = [...levelIds, "", "auto", "budget:0", "budget:512", "budget:2048", "budget:99999", "none"];

function control() {
  const kind = pick(random, ["none", "unknown", "unsupported", "fixed", "levels", "levels", "budget", "budget"]);
  if (kind === "none") return undefined;
  if (kind === "fixed") return { kind, label: "Always on" };
  if (kind === "levels") {
    const ids = levelIds.filter(() => random() < 0.6);
    return { kind, levels: ids.map(level), default: pick(random, ids.length ? ids : ["low"]), transport: "parameter" };
  }
  if (kind === "budget") {
    const min = pick(random, [0, 128, 1024]);
    return { kind, min, max: min + int(random, 1, 8) * 1024, default: pick(random, [-1, min, 1024]), auto: random() < 0.5, canDisable: random() < 0.5 };
  }
  return { kind };
}

function capability(id: string) {
  const advertised = random() < 0.5 ? levelIds.filter(() => random() < 0.5).map(level) : null;
  const reasoningControl = control();
  return {
    id,
    model: id,
    label: id,
    description: null,
    available: true,
    hidden: false,
    isDefault: false,
    defaultReasoningLevel: null,
    supportedReasoningLevels: advertised,
    reasoningLevelCount: advertised ? advertised.length : null,
    ...(reasoningControl ? { reasoningControl } : {}),
    source: "runtime",
    raw: {},
  };
}

const reasoning = [];
for (let i = 0; i < 400; i += 1) {
  const cap = random() < 0.1 ? null : capability(`model-${i}`);
  const value = pick(random, reasonings);
  reasoning.push({
    capability: cap,
    reasoning: value,
    excluded: selection.reasoningExcludedByModel(cap, value),
    notAdvertised: selection.reasoningNotAdvertised(cap, value),
  });
}

const config = (backend: string | null) => ({
  providers: backend ? { local: { localBackend: backend } } : {},
});
const routes = [];
for (const providerId of ["openai", "anthropic", "google", "local", "mistral"]) {
  for (const backend of [null, "lm-studio", "unsloth"]) {
    for (const given of [undefined, "lm-studio", "unsloth"]) {
      const input = { providerId, modelId: "m1", reasoning: pick(random, reasonings), backendKind: "local-openai-compatible", config: config(backend), ...(given ? { localBackend: given } : {}) };
      routes.push({ input: { ...input, backend, given: given ?? null }, route: selection.buildCandidateRoute(input) });
    }
  }
}

const messages = [
  "model not found: 404 model unavailable",
  "The model `gpt-9` does not exist",
  "Please log in to continue",
  "401 Unauthorized",
  "rate limit exceeded: 429",
  "ECONNREFUSED 127.0.0.1:1234",
  "Unsupported model configuration for this account",
  "something odd happened",
  "",
];
const failures = [];
for (const message of [...messages, undefined]) {
  for (const supplied of [false, true]) {
    const failure = supplied ? { kind: "model-unavailable", message: "x", retryable: false } : undefined;
    const validation = { ...(failure ? { failure } : {}), ...(message === undefined ? {} : { message }) };
    failures.push({
      failure: failure ?? null,
      message: message ?? null,
      result: selection.classifyValidationFailure(validation, "m1", "Set up the provider first."),
    });
  }
}

const models = ["gemini-3-pro", "gemini-3-pro-high", "gemini-3-pro-low", "gemini-3-flash", "claude-sonnet", "claude-sonnet-thinking"];
const providerModel = (id: string) => ({ id, modelId: id, label: id });
const google = [];
for (let i = 0; i < 200; i += 1) {
  const listed = models.filter(() => random() < 0.7).map(providerModel);
  const persisted = pick(random, models);
  const active = pick(random, models);
  const value = pick(random, reasonings);
  google.push({
    persisted,
    active,
    reasoning: value,
    catalog: listed,
    result: selection.googleReasoningModels(persisted, active, value, listed),
  });
}

const capabilities = [];
for (const freshness of ["verified", "unverified", undefined]) {
  for (const message of [undefined, "Offline"]) {
    const discovery = { freshness, ...(message ? { message } : {}), models: ["a", "b"].map(providerModel) };
    const result = catalog.openAiCapabilitiesFromDiscovery(discovery, "a");
    capabilities.push({
      discovery,
      active: "a",
      status: result.status,
      error: result.error,
      models: result.models.map((m: { id: string; available: boolean }) => ({ id: m.id, available: m.available })),
    });
  }
}

writeGolden("cli", "app_models_logic.json", { reasoning, routes, failures, google, capabilities });

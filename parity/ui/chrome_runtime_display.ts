/**
 * Goldens for `runtimeDisplay.ts`: `buildActiveRuntimeDisplay` over a seeded corpus covering
 * every provider, local and remote routes, both local backends and interaction modes, every
 * reasoning control, capability labels that already carry the reasoning, missing or stale
 * context metadata and token counts on both sides of every formatting boundary; then
 * `runtimeDisplayToSummary` and `getModeDisplaySpec` for every mode and theme.
 *
 * Which reasoning level applies is Ubume's own rule since the redesign. So the inputs name only
 * levels their model offers, and none where the two would show something else for it.
 *
 * The Antigravity label lookup reads the cached model inventory in the isolated home: some
 * cases write a cache with discovered labels first, and record the models they wrote so the
 * replay can hand the same list to the port. `Date.now` is pinned so the model spec's
 * verification time is reproducible.
 */
import { rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { int, isolate, oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

isolate();
const NOW = Date.parse("2026-10-09T12:00:00Z");
Date.now = () => NOW;

const display = await import(oracle("src/ui/render/runtimeDisplay.ts"));
const themeModule = await import(oracle("src/ui/theme.tsx"));

const random = rng(0x7d15);
const CACHE_FILE = join(process.env.HOME!, ".ubume-model-cache.json");

const BACKENDS: Record<string, string> = {
  openai: "codex-cli-auth",
  anthropic: "claude-code-auth",
  google: "antigravity-cli-auth",
  mistral: "mistral-vibe-cli-auth",
  local: "local-openai-compatible",
  "codexa-native": "codexa-native-pytorch",
  "codexa-cupy": "codexa-cupy",
};
const PROVIDERS = Object.keys(BACKENDS);

const MODELS: Record<string, string[]> = {
  openai: ["gpt-5.4-mini", "gpt-5.5", "o3"],
  anthropic: ["sonnet", "opus", "claude-sonnet-4-6"],
  google: [
    "gemini-3.5-flash", "gemini-3.1-pro", "gemini-3.5-flash-high", "gemini-3.1-pro-low",
    "claude-sonnet-4-6-think", "gpt-oss-120b", "gpt-oss-120b-medium", "agy-discovered", "gemini-x",
  ],
  mistral: ["mistral-medium-3.5", "devstral-2"],
  local: ["qwen/qwen3.8-27b", "llama-3.3-70b", "unsloth/gemma-4"],
  "codexa-native": ["codexa-934m-base", "codexa-934m-repair", "codexa-900m-sft-v2-native"],
  "codexa-cupy": ["codexa-250m-cupy"],
};
const HOSTILE_MODELS = ["", "雪-model", "👩🏽‍💻", "model (High)", "x".repeat(80), "Model (Low)"];

/** Levels of a Codex model that nothing is known about, which are shown as they are. */
const ANY_REASONING = ["low", "high", "xhigh", "none", "auto", "budget:0", "custom-level_x", "ultra think", "雪"];
const MODES = ["suggest", "auto-edit", "full-auto", "plan", "", "weird", "straße"];
const TOKENS = [
  0, 1, 512, 999, 1000, 1049, 1050, 1949, 9999, 99_949, 99_950, 99_999, 100_000, 100_499, 100_500,
  999_499, 999_500, 999_999, 1_000_000, 1_048_576, 1_049_999, 1_050_000, 12_345_678, -5, 0.5, 1234.5,
];
const LIMITS = [
  null, 999, 1000, 4096, 8192, 32_768, 99_999, 100_000, 128_000, 131_072, 200_000, 999_999,
  1_000_000, 1_048_576, 1_048_577, 1_048_000, 1_500_000, 2_000_000, 10_000_000, 1_234_567,
];
const CONFIDENCES = ["verified", "configured", "known", "estimated", "unknown"];
const SOURCES = ["api", "cli", "config", "known-registry", "lmstudio-api", "unknown"];

const level = (id: string) => ({ id, label: id, description: null });
const CONTROLS = [
  undefined,
  undefined,
  { kind: "unknown" },
  { kind: "unsupported" },
  { kind: "fixed", label: "Always high" },
  { kind: "levels", levels: ["low", "medium", "high"].map(level), default: "medium", transport: "parameter" },
  { kind: "levels", levels: ["low", "high"].map(level), default: "max", transport: "variant" },
  { kind: "levels", levels: [], default: "medium", transport: "parameter" },
  { kind: "budget", min: 1024, max: 32_000, default: -1, auto: true, canDisable: true },
  { kind: "budget", min: 1024, max: 8192, default: 4096, auto: false, canDisable: false },
];
const SUPPORTED = [
  null, [], ["low", "medium", "high"].map(level), ["xhigh"].map(level), ["none", "minimal"].map(level),
];
const RAWS = [
  null, { capabilities: { tools: false } }, { capabilities: { tools: true } }, { capabilities: {} },
  "raw text", { capabilities: { tools: 0 } }, { other: 1 },
];

const AGY_MODELS = [
  { id: "agy-discovered", modelId: "gemini-3.5-flash", label: "Gemini 3.5 Flash (Discovered)", description: null, defaultReasoningLevel: null, supportedReasoningLevels: null },
  { id: "gemini-x", modelId: "gemini-x-pro", label: "Gemini X Pro 雪", description: null, defaultReasoningLevel: "medium", supportedReasoningLevels: null },
];

function capability(model: string) {
  const labels = [model, "", "Sonnet 4.6", "Gemini 3.8 Flash (Medium)", "Model (High)", `${model} (Low)`, "雪 Model 👩🏽‍💻"];
  const control = pick(random, CONTROLS);
  const result: Record<string, unknown> = {
    id: model,
    model,
    label: pick(random, labels),
    description: null,
    available: true,
    hidden: false,
    isDefault: random() < 0.5,
    defaultReasoningLevel: pick(random, [null, "", "medium", "high", "low", "xhigh"]),
    supportedReasoningLevels: pick(random, SUPPORTED),
    reasoningLevelCount: null,
    source: pick(random, ["runtime", "fallback"]),
    raw: pick(random, RAWS),
  };
  if (control !== undefined) result.reasoningControl = control;
  return result;
}

/** The levels the app can have settled on for a model. */
function offered(providerId: string, model: Record<string, any> | null | undefined): string[] {
  if (!model) return providerId === "openai" ? ANY_REASONING : [];
  const control = model.reasoningControl;
  if (!control) return (model.supportedReasoningLevels ?? []).map((entry: { id: string }) => entry.id);
  if (control.kind === "levels") return control.levels.map((entry: { id: string }) => entry.id);
  if (control.kind !== "budget") return [];
  return ["budget:1024", "budget:4096", ...(control.auto ? ["auto"] : []), ...(control.canDisable ? ["budget:0"] : [])];
}

/** Hands the route a level its model offers, or none. */
function settle(input: Record<string, any>) {
  const { route: forRoute, modelCapability: model } = input;
  const levels = offered(forRoute.providerId, model);
  // The reference shows no default for Claude, nor for a model whose control is unknown.
  const showsDefault = forRoute.providerId !== "anthropic";
  if (levels.length > 0 && (!showsDefault || random() < 0.7)) forRoute.reasoning = pick(random, levels);
  else if (random() < 0.3) forRoute.reasoning = "";
  if (!model) return;
  if (!showsDefault && !forRoute.reasoning) delete model.reasoningControl;
  // For a default that is not among the levels the reference shows the first of them.
  const control = model.reasoningControl;
  if (control?.kind === "levels" && !levels.includes(control.default)) {
    model.reasoningControl = { ...control, default: levels[0] ?? "" };
  }
  if (model.reasoningControl?.kind === "unknown" || (!showsDefault && !forRoute.reasoning)) {
    model.defaultReasoningLevel = null;
  }
}

function route(providerId: string) {
  const models = random() < 0.85 ? MODELS[providerId]! : HOSTILE_MODELS;
  const result: Record<string, unknown> = {
    providerId,
    modelId: pick(random, models),
    backendKind: BACKENDS[providerId],
  };
  if (providerId === "local" ? random() < 0.7 : random() < 0.1) result.localBackend = pick(random, ["lm-studio", "unsloth"]);
  return result;
}

function context(forRoute: Record<string, unknown>) {
  const roll = random();
  if (roll < 0.15) return null;
  const metadata: Record<string, unknown> = {
    providerId: forRoute.providerId,
    modelId: forRoute.modelId,
    contextLength: pick(random, LIMITS),
    source: pick(random, SOURCES),
    confidence: pick(random, CONFIDENCES),
  };
  if (roll < 0.25) metadata.providerId = pick(random, PROVIDERS);
  else if (roll < 0.32) metadata.modelId = "stale-model";
  if (random() < 0.4) metadata.connectionKey = pick(random, ["a", "b"]);
  if (random() < 0.3) metadata.error = pick(random, ["Context length unavailable.", "HTTP 500"]);
  return metadata;
}

function writeAgyCache(models: unknown[] | null) {
  rmSync(CACHE_FILE, { force: true });
  if (models === null) return;
  writeFileSync(CACHE_FILE, JSON.stringify({
    version: 1,
    providers: { google: { discoveredAt: 1, backendKind: "antigravity-cli-auth", models } },
  }));
}

const cases: unknown[] = [];
let discoveredLabels = 0;
function record(input: Record<string, unknown>, agyModels: unknown[] | null) {
  writeAgyCache(agyModels);
  const result = display.buildActiveRuntimeDisplay(input);
  if (String(result.modelDisplay).includes("(Discovered)") || String(result.modelDisplay).includes("X Pro")) discoveredLabels++;
  cases.push({ input, antigravityModels: agyModels ?? [], display: result });
}

// The reference's own test inputs first, then the generated corpus.
for (let index = 0; index < 1800; index++) {
  const providerId = PROVIDERS[index % PROVIDERS.length]!;
  const forRoute = route(providerId);
  const input: Record<string, unknown> = {
    route: forRoute,
    reasoningLevel: "",
    mode: pick(random, MODES),
    tokensUsed: pick(random, TOKENS),
  };
  if (random() < 0.6) input.modelCapability = random() < 0.15 ? null : capability(String(forRoute.modelId));
  settle(input);
  if (random() < 0.8) input.contextMetadata = context(forRoute);
  if (random() < 0.7) input.isLocalRuntime = random() < 0.6;
  if (random() < 0.4) input.connectionKey = pick(random, ["", "a", "b"]);
  if (random() < 0.5) input.localInteraction = pick(random, ["chat", "agent"]);
  record(input, providerId === "google" && random() < 0.5 ? AGY_MODELS : null);
}
// Every token count against every limit, for the context label.
for (const tokensUsed of TOKENS) {
  for (const contextLength of LIMITS) {
    const forRoute = { providerId: "local", modelId: "qwen/qwen3.8-27b", backendKind: "local-openai-compatible", localBackend: "lm-studio" };
    for (const confidence of ["known", "estimated"]) {
      record({
        route: forRoute, reasoningLevel: "", mode: "full-auto", tokensUsed, isLocalRuntime: true,
        contextMetadata: { providerId: "local", modelId: forRoute.modelId, contextLength, source: "lmstudio-api", confidence },
      }, null);
    }
  }
}
if (discoveredLabels === 0) throw new Error("no case used a discovered Antigravity label");

const base = {
  providerLabel: "Base", model: "base-model", modelLabel: "Base / base-model", reasoningLabel: "Medium",
  contextLabel: "old", modeLabel: "Full Access", sandboxLabel: "workspace-write", approvalLabel: "never",
  networkLabel: "on", writableRootsLabel: "0",
};
const summaries = cases.slice(0, 200).map((entry) => display.runtimeDisplayToSummary((entry as { display: unknown }).display, base));

const modeSpecs: unknown[] = [];
for (const theme of Object.keys(themeModule.THEMES)) {
  for (const mode of MODES) modeSpecs.push({ theme, mode, spec: display.getModeDisplaySpec(mode, themeModule.THEMES[theme]) });
}

writeGolden("ui", "chrome_runtime_display.json", { runtime: runtimeInfo(), now: NOW, base, cases, summaries, modeSpecs });
console.log(`${cases.length} cases, ${discoveredLabels} with discovered Antigravity labels, random tail ${int(random, 0, 9)}`);

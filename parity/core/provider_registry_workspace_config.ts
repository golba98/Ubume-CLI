/**
 * Goldens for `core/providerLauncher/workspaceConfig.ts`: reading, moving forward, writing and
 * merging a workspace's `providers.json`.
 *
 * Documents are generated in every shape the file has had (camelCase and snake_case, the
 * Antigravity and Google records, Local servers, legacy provider data, route aliases) and with
 * wrong types at every position. For each one the script records what `parseProviderWorkspaceConfig`
 * gives, the exact text `serializeProviderWorkspaceConfig` writes, what that text reads back as,
 * and the result of a chain of the pure setters, each step serialized and read back.
 *
 * The channel decides whether the two native development routes can be routed to, so every
 * document is run on both the published and the local-dev channel.
 */
import { int, isolate, oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

isolate();
const workspaceConfig = await import(oracle("src/core/providerLauncher/workspaceConfig.ts"));

const random = rng(20_261_217);
type Json = unknown;

const PROVIDERS = ["openai", "anthropic", "google", "mistral", "local", "codexa-native", "codexa-cupy"];
const ODD_PROVIDERS = ["antigravity", "unknown", "", "OPENAI", "__proto__", "constructor"];
const MODEL_IDS = [
  "gpt-5.4", "gpt-5.5", "sonnet", "opus", "claude-sonnet-4-20250514", "gemini-3.5-flash",
  "gemini-3.1-pro-low", "google/gemma-4-26b-a4b", "qwen/qwen3.6-27b", "Qwen3.8-27B-UD-Q3_K_XL",
  "native-new", "1", "42", "007", "  padded  ", "", " ", "雪", "a\u0000b", "mistral-medium-3.5",
];
const TEXT = [
  "http://localhost:1234/v1", "  http://x/v1  ", "lm-studio", "sk-test", "", " ", "\t\n", "/usr/bin/agy",
  "C:\\Users\\Example\\.local\\bin\\claude.exe", "custom-agy", "gemini", "ollama", "雪", "x".repeat(40),
];
const NUMBERS = [45000, 1, 0, -1, 1.5, 2147483647, 2147483648, 9007199254740992, 8192, 4096, 32768, "5", null, true];
const NOISE: Json[] = [null, 0, 1, -1, 2.5, true, false, "", "x", [], {}, ["a"], { k: 1 }];

function chance(p: number): boolean {
  return random() < p;
}

function noisy(valid: () => Json, wrong = 0.2): Json {
  return chance(wrong) ? pick(random, NOISE) : valid();
}

function text(): Json {
  return pick(random, TEXT);
}

function setOwn(target: Record<string, Json>, key: string, value: Json): void {
  Object.defineProperty(target, key, { value, enumerable: true, writable: true, configurable: true });
}

/** Puts `value` under the camelCase name, the snake_case name, or both. */
function spelled(out: Record<string, Json>, camel: string, snake: string, value: Json): void {
  const roll = random();
  if (roll < 0.5) setOwn(out, camel, value);
  else if (roll < 0.85) setOwn(out, snake, value);
  else {
    setOwn(out, camel, value);
    setOwn(out, snake, noisy(() => value, 0.5));
  }
}

function modelEntry(): Json {
  if (chance(0.1)) return pick(random, NOISE);
  const out: Record<string, Json> = {};
  if (chance(0.4)) setOwn(out, "reasoningPreference", noisy(() => pick(random, ["low", "medium", "high", ""])));
  if (chance(0.5)) spelled(out, "contextLength", "context_length", noisy(() => pick(random, NUMBERS), 0.3));
  if (chance(0.4)) spelled(out, "maxOutputTokens", "max_output_tokens", noisy(() => pick(random, NUMBERS), 0.3));
  for (const [camel, snake] of [
    ["supportsReasoningEffort", "supports_reasoning_effort"],
    ["supportsStreaming", "supports_streaming"],
    ["supportsToolCalls", "supports_tool_calls"],
    ["supportsSystemPrompt", "supports_system_prompt"],
    ["supportsVision", "supports_vision"],
  ]) {
    if (chance(0.25)) spelled(out, camel, snake, noisy(() => chance(0.5), 0.3));
  }
  if (chance(0.1)) setOwn(out, "unknownField", 1);
  return out;
}

function modelTable(): Json {
  if (chance(0.1)) return pick(random, NOISE);
  const out: Record<string, Json> = {};
  for (let count = int(random, 0, 3); count > 0; count -= 1) setOwn(out, pick(random, MODEL_IDS), modelEntry());
  return out;
}

function backendEntry(): Json {
  if (chance(0.1)) return pick(random, NOISE);
  const out: Record<string, Json> = {};
  for (const [camel, snake] of [
    ["baseUrl", "base_url"],
    ["apiKey", "api_key"],
    ["currentModel", "current_model"],
    ["currentReasoning", "current_reasoning"],
    ["pinnedModel", "pinned_model"],
    ["defaultModel", "default_model"],
  ]) {
    if (chance(0.4)) {
      const value = camel === "currentReasoning" ? pick(random, ["", "low", "high", " x "]) : text();
      spelled(out, camel, snake, noisy(() => value));
    }
  }
  if (chance(0.4)) setOwn(out, "models", modelTable());
  return out;
}

function backends(): Json {
  if (chance(0.1)) return pick(random, NOISE);
  const out: Record<string, Json> = {};
  for (const id of ["unsloth", "lm-studio", "other"]) if (chance(0.5)) setOwn(out, id, backendEntry());
  return out;
}

function command(): Json {
  const roll = random();
  if (roll < 0.15) return null;
  if (roll < 0.4) return pick(random, ["codex", "  claude  ", "", "gemini", "/usr/bin/agy"]);
  if (roll < 0.8) {
    const out: Record<string, Json> = {};
    if (chance(0.9)) setOwn(out, "executable", noisy(() => pick(random, ["codex", " vibe ", "", "agy"]), 0.15));
    if (chance(0.7)) setOwn(out, "args", noisy(() => [pick(random, ["--a", "b", 3, null, ""]), "x"], 0.2));
    return out;
  }
  return pick(random, NOISE);
}

function override(id: string): Json {
  if (chance(0.06)) return pick(random, NOISE);
  const out: Record<string, Json> = {};
  if (chance(0.15)) spelled(out, "interactionMode", "interaction_mode", noisy(() => pick(random, ["agent", "chat", "x"])));
  if (chance(0.12))
    setOwn(
      out,
      "codexaNative",
      noisy(() => ({
        modelRoot: "/local/model",
        python: "/local/python",
        device: "cuda",
        generation: { preset: "evaluation", max_new_tokens: 128, seed: 42 },
      })),
    );
  if (chance(id === "google" ? 0.6 : 0.1))
    spelled(out, "backendKind", "backend_kind", noisy(() => pick(random, ["antigravity-cli-auth", "agy", "gemini-cli-auth"])));
  if (chance(0.5)) spelled(out, "currentModel", "current_model", noisy(() => pick(random, MODEL_IDS)));
  if (chance(0.4)) spelled(out, "currentReasoning", "current_reasoning", noisy(() => pick(random, ["low", "medium", "high", "", " x "])));
  if (chance(0.3)) setOwn(out, "enabled", noisy(() => chance(0.5)));
  if (chance(0.2)) setOwn(out, "type", noisy(() => pick(random, ["openai-compatible", "other"])));
  if (chance(0.3)) spelled(out, "baseUrl", "base_url", noisy(text));
  if (chance(0.2)) setOwn(out, "deployment", noisy(() => pick(random, ["local", "remote", "other"])));
  if (chance(0.25)) spelled(out, "apiKey", "api_key", noisy(text));
  if (chance(0.2)) spelled(out, "pinnedModel", "pinned_model", noisy(text));
  if (chance(0.2)) spelled(out, "defaultModel", "default_model", noisy(text));
  if (chance(id === "local" ? 0.5 : 0.1)) setOwn(out, "backends", backends());
  if (chance(id === "local" ? 0.5 : 0.1)) spelled(out, "localBackend", "local_backend", noisy(() => pick(random, ["lm-studio", "unsloth", "x"])));
  if (chance(0.35)) setOwn(out, "models", modelTable());
  if (chance(0.3)) setOwn(out, "command", command());
  if (chance(0.15)) spelled(out, "claudeCommandPath", "claude_command_path", noisy(text));
  if (chance(id === "google" ? 0.5 : 0.1)) spelled(out, "antigravityCommandPath", "antigravity_command_path", noisy(text));
  if (chance(0.15)) spelled(out, "codexCommandPath", "codex_command_path", noisy(text));
  if (chance(0.25)) spelled(out, "apiTimeoutMs", "api_timeout_ms", noisy(() => pick(random, NUMBERS), 0.3));
  if (chance(0.25)) spelled(out, "executionTimeoutMs", "execution_timeout_ms", noisy(() => pick(random, NUMBERS), 0.3));
  if (chance(0.15)) setOwn(out, "gemini_command_path", "/legacy/gemini");
  if (chance(0.1)) setOwn(out, "credential", { token: "unknown-field" });
  return out;
}

function providerId(): Json {
  const roll = random();
  if (roll < 0.8) return pick(random, PROVIDERS);
  if (roll < 0.9) return pick(random, ODD_PROVIDERS);
  return pick(random, NOISE);
}

function route(): Json {
  if (chance(0.08)) return pick(random, NOISE);
  const out: Record<string, Json> = {};
  if (chance(0.95)) spelled(out, "providerId", "provider_id", providerId());
  if (chance(0.92)) spelled(out, "modelId", "model_id", noisy(() => pick(random, MODEL_IDS), 0.12));
  if (chance(0.5)) spelled(out, "backendKind", "backend_kind", noisy(() => pick(random, ["antigravity-cli-auth", "agy", "gemini-cli-auth", "codex-cli-auth", "x"])));
  if (chance(0.4)) setOwn(out, "reasoning", noisy(() => pick(random, ["low", "high", "  medium ", "", " "]), 0.15));
  if (chance(0.4)) spelled(out, "localBackend", "local_backend", noisy(() => pick(random, ["lm-studio", "unsloth", "x"])));
  return out;
}

function providers(): Json {
  if (chance(0.06)) return pick(random, NOISE);
  const out: Record<string, Json> = {};
  for (const id of PROVIDERS) if (chance(0.35)) setOwn(out, id, override(id));
  if (chance(0.25)) setOwn(out, "antigravity", override("antigravity"));
  if (chance(0.15)) setOwn(out, pick(random, ODD_PROVIDERS), override("x"));
  return out;
}

function document(): Json {
  const roll = random();
  if (roll < 0.03) return pick(random, [null, [], "x", 5, true, {}]);
  const out: Record<string, Json> = {};
  if (chance(0.4)) {
    const key = pick(random, ["workspaceDefaultProviderId", "workspace_default_provider_id", "defaultProviderId", "default_provider_id"]);
    setOwn(out, key, providerId());
    if (chance(0.1)) setOwn(out, pick(random, ["defaultProviderId", "default_provider_id"]), providerId());
  }
  if (chance(0.5)) setOwn(out, pick(random, ["activeRoute", "active_route"]), route());
  if (chance(0.7)) setOwn(out, "providers", providers());
  if (chance(0.1)) setOwn(out, "googleMigrationRequired", pick(random, [true, false, "true", 1, null]));
  if (chance(0.15))
    setOwn(out, "legacyProviderData", pick(random, [{ google: { api_key: "keep" }, activeRoute: { providerId: "google" } }, {}, [], null, "x", { antigravity: 1 }]));
  if (chance(0.1)) setOwn(out, "unknownTopLevel", { a: 1 });
  return out;
}

// Cases that matter exactly, spelled out beside the generated ones.
const FIXED: Json[] = [
  {},
  { default_provider_id: "google", activeRoute: { providerId: "openai", modelId: "gpt-5.5", reasoning: "high" }, providers: { local: { current_model: "llama", current_reasoning: "medium", type: "openai-compatible", base_url: "http://localhost:1234/v1", api_key: "lm-studio", default_model: "llama", command: "ollama" }, unknown: { command: "ignored" } } },
  { providers: { local: { localBackend: "lm-studio", currentReasoning: "high", backends: { unsloth: { currentModel: "fixture", current_reasoning: "" } } } } },
  { workspaceDefaultProviderId: "antigravity", activeRoute: { providerId: "antigravity", modelId: "claude-sonnet-4.6-thinking", reasoning: "medium", backendKind: "antigravity-cli-auth" }, providers: { antigravity: { current_model: "claude-sonnet-4.6-thinking", antigravity_command_path: "/custom/agy" }, openai: { current_model: "gpt-5.4" } } },
  { active_route: { provider_id: "openai", model_id: "claude-sonnet-4.6-thinking", backend_kind: "agy" } },
  { workspaceDefaultProviderId: "antigravity", providers: { google: { current_model: "legacy-gemini-model", gemini_command_path: "/legacy/gemini", api_key: "legacy-gemini-key" }, antigravity: { current_model: "gemini-3.5-flash", antigravity_command_path: "/custom/agy" } } },
  { providers: { google: { backend_kind: "antigravity-cli-auth", current_model: "native-new", command: "gemini", models: { "native-new": { reasoningPreference: "low" } } }, antigravity: { current_model: "native-old", antigravity_command_path: "custom-agy", account_settings: { credential_reference: "original-reference" } } } },
  { workspaceDefaultProviderId: "google", activeRoute: { providerId: "google", modelId: "same-name-as-agy", backendKind: "gemini-cli-auth" }, providers: { google: { command: "gemini", gemini_command_path: "/old/gemini", api_key: "keep-me", credential: { token: "unknown-field" } } } },
  { activeRoute: { providerId: "antigravity", backendKind: "antigravity-cli-auth", modelId: "gemini-3.1-pro-low" } },
  { activeRoute: { providerId: "local", modelId: "Qwen3.8-27B-UD-Q3_K_XL", backendKind: "local-openai-compatible", localBackend: "unsloth" }, providers: { local: { local_backend: "lm-studio" } } },
  { providers: { anthropic: { api_timeout_ms: 45000 }, openai: { apiTimeoutMs: -1 } } },
  { providers: { local: { models: { zero: { contextLength: 0 }, negative: { contextLength: -1 }, decimal: { contextLength: 8192.5 }, text: { contextLength: "8192" }, valid: { context_length: 32768 } } } } },
  { providers: { "codexa-native": { current_model: "codexa-1b-sft-v2-native" }, openai: { current_model: "gpt-5.4" } }, activeRoute: { providerId: "codexa-native", modelId: "m" } },
  // A file can carry a model named after an object's own members (JSON.parse makes them own keys).
  JSON.parse('{"providers":{"local":{"models":{"__proto__":{"supportsToolCalls":true,"contextLength":999999},"constructor":{"supportsStreaming":true},"prototype":{"supportsStreaming":true},"real-model":{"supportsStreaming":true}}},"openai":{"models":{"__proto__":{"contextLength":5}}}}}'),
];

type Op = { op: string } & Record<string, Json>;

function randomOp(): Op {
  const roll = random();
  const id = pick(random, PROVIDERS);
  if (roll < 0.15) return { op: "default", providerId: id };
  if (roll < 0.35) return { op: "model", providerId: id, modelId: pick(random, ["sonnet", "gpt-5.5", "1", "42", "weird id", "", "native-new"]) };
  if (roll < 0.55) return { op: "reasoning", providerId: id, reasoning: pick(random, ["low", "high", "", "max"]) };
  if (roll < 0.8)
    return {
      op: "route",
      route: {
        providerId: id,
        modelId: pick(random, MODEL_IDS),
        backendKind: pick(random, ["codex-cli-auth", "claude-code-auth", "antigravity-cli-auth", "mistral-vibe-cli-auth", "local-openai-compatible", "codexa-native-pytorch", "codexa-cupy"]),
        ...(chance(0.5) ? { reasoning: pick(random, ["low", "high", ""]) } : {}),
        ...(chance(0.5) ? { localBackend: pick(random, ["lm-studio", "unsloth"]) } : {}),
      },
    };
  return { op: "backend", localBackend: pick(random, ["lm-studio", "unsloth"]) };
}

function apply(config: Json, op: Op): Json {
  switch (op.op) {
    case "default":
      return workspaceConfig.setProviderWorkspaceDefault(config, op.providerId);
    case "model":
      return workspaceConfig.setProviderDefaultModel(config, op.providerId, op.modelId);
    case "reasoning":
      return workspaceConfig.setProviderDefaultReasoning(config, op.providerId, op.reasoning);
    case "route":
      return workspaceConfig.setProviderActiveRoute(config, op.route);
    default:
      return workspaceConfig.setLocalBackendPreference(config, op.localBackend);
  }
}

const describe = (config: Json) => ({
  text: JSON.stringify(workspaceConfig.serializeProviderWorkspaceConfig(config as never), null, 2),
});

function pass(channel: string, docs: Json[]) {
  if (channel === "published") delete process.env.UBUME_CHANNEL;
  else process.env.UBUME_CHANNEL = channel;
  return docs.map((doc) => {
    const text = JSON.stringify(doc);
    const parsed = workspaceConfig.parseProviderWorkspaceConfig(JSON.parse(text ?? "null"));
    const first = describe(parsed);
    const reparsed = workspaceConfig.parseProviderWorkspaceConfig(JSON.parse(first.text));
    const steps: unknown[] = [];
    let current = parsed;
    for (let count = int(random, 1, 4); count > 0; count -= 1) {
      const op = randomOp();
      current = apply(current, op);
      const written = describe(current);
      steps.push({
        op,
        ...written,
        reparsedText: describe(workspaceConfig.parseProviderWorkspaceConfig(JSON.parse(written.text))).text,
      });
    }
    return { doc: text ?? "null", ...first, reparsedText: describe(reparsed).text, steps };
  });
}

const docs: Json[] = [...FIXED];
for (let count = 0; count < 220; count += 1) docs.push(document());

writeGolden("core", "provider_registry_workspace_config.json", {
  runtime: runtimeInfo(),
  published: pass("published", docs),
  dev: pass("local-dev", docs),
});

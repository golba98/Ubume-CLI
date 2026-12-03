import assert from "node:assert/strict";
import test, { afterEach, beforeEach } from "node:test";
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "fs";
import { tmpdir } from "os";
import { join } from "path";
import { withEnvironment } from "../../test/environment.js";
import { resetAntigravityRouteValidationCacheForTests } from "../providerRuntime/antigravity.js";
import { checkLocalProvider, resetLocalProviderStateForTests } from "../providerRuntime/local.js";
import { workspaceStorageKey } from "../workspace/appData.js";
import { buildProviderRegistry } from "./registry.js";
import {
  getLegacyProviderWorkspaceConfigFile,
  getProviderWorkspaceConfigFile,
  loadProviderWorkspaceConfig,
  parseProviderWorkspaceConfig,
  saveProviderWorkspaceConfig,
  serializeProviderWorkspaceConfig,
  setProviderActiveRoute,
  setProviderDefaultModel,
  setProviderDefaultReasoning,
  setProviderWorkspaceDefault,
} from "./workspaceConfig.js";

let testDataRoot = "";
let originalDataRoot: string | undefined;

beforeEach(() => {
  originalDataRoot = process.env.UBUME_DATA_DIR;
  testDataRoot = mkdtempSync(join(tmpdir(), "ubume-provider-test-data-"));
  process.env.UBUME_DATA_DIR = testDataRoot;
});

afterEach(() => {
  if (originalDataRoot === undefined) delete process.env.UBUME_DATA_DIR;
  else process.env.UBUME_DATA_DIR = originalDataRoot;
  rmSync(testDataRoot, { recursive: true, force: true });
});

test("parses provider workspace config from Ubume-owned JSON", () => {
  const config = parseProviderWorkspaceConfig({
    default_provider_id: "google",
    activeRoute: {
      providerId: "openai",
      modelId: "gpt-5.5",
      reasoning: "high",
    },
    providers: {
      local: {
        current_model: "llama",
        current_reasoning: "medium",
        type: "openai-compatible",
        base_url: "http://localhost:1234/v1",
        api_key: "lm-studio",
        default_model: "llama",
        command: "ollama",
      },
      unknown: {
        command: "ignored",
      },
    },
  });

  assert.equal(config.workspaceDefaultProviderId, "google");
  assert.deepEqual(config.activeRoute, {
    providerId: "openai",
    modelId: "gpt-5.5",
    backendKind: "codex-cli-auth",
    reasoning: "high",
  });
  assert.deepEqual(config.providers?.local, {
    currentModel: "llama",
    currentReasoning: "medium",
    type: "openai-compatible",
    baseUrl: "http://localhost:1234/v1",
    apiKey: "lm-studio",
    defaultModel: "llama",
    command: "ollama",
  });
  assert.equal("unknown" in (config.providers ?? {}), false);
  assert.equal(config.migrationNotice, undefined);
});

test("saved Antigravity routes, defaults and overrides migrate seamlessly and idempotently to Google", () => {
  const config = parseProviderWorkspaceConfig({
    workspaceDefaultProviderId: "antigravity",
    activeRoute: {
      providerId: "antigravity",
      modelId: "claude-sonnet-4.6-thinking",
      reasoning: "medium",
      backendKind: "antigravity-cli-auth",
    },
    providers: {
      antigravity: {
        current_model: "claude-sonnet-4.6-thinking",
        antigravity_command_path: "/custom/agy",
      },
      openai: { current_model: "gpt-5.4" },
    },
  });
  assert.equal(config.workspaceDefaultProviderId, "google");
  assert.equal(config.activeRoute?.providerId, "google");
  assert.equal(config.activeRoute?.backendKind, "antigravity-cli-auth");
  assert.equal(config.activeRoute?.modelId, "claude-sonnet-4.6-thinking");
  assert.equal(config.activeRoute?.reasoning, "medium");
  assert.equal(config.providers?.google?.currentModel, "claude-sonnet-4.6-thinking");
  assert.equal(config.providers?.google?.antigravityCommandPath, "/custom/agy");
  assert.equal("antigravity" in (config.providers ?? {}), false);
  assert.equal(config.providers?.openai?.currentModel, "gpt-5.4");

  // Idempotent migration
  const serialized = serializeProviderWorkspaceConfig(config);
  assert.equal(serialized.workspaceDefaultProviderId, "google");
  const roundTripped = parseProviderWorkspaceConfig(serialized);
  assert.deepEqual(roundTripped, config);
});

test("legacy agy backend alias normalizes to Google with Antigravity backend", () => {
  const config = parseProviderWorkspaceConfig({
    active_route: {
      provider_id: "openai",
      model_id: "claude-sonnet-4.6-thinking",
      backend_kind: "agy",
    },
  });
  assert.equal(config.activeRoute?.providerId, "google");
  assert.equal(config.activeRoute?.backendKind, "antigravity-cli-auth");
  assert.equal(config.activeRoute?.modelId, "claude-sonnet-4.6-thinking");
});

test("conflict resolution: Antigravity settings take precedence over legacy Google settings without corrupting credentials", () => {
  const config = parseProviderWorkspaceConfig({
    workspaceDefaultProviderId: "antigravity",
    providers: {
      google: {
        current_model: "legacy-gemini-model",
        gemini_command_path: "/legacy/gemini",
        api_key: "legacy-gemini-key",
      },
      antigravity: {
        current_model: "gemini-3.5-flash",
        antigravity_command_path: "/custom/agy",
      },
    },
  });
  assert.equal(config.workspaceDefaultProviderId, "google");
  assert.equal(config.providers?.google?.currentModel, "gemini-3.5-flash");
  assert.equal(config.providers?.google?.antigravityCommandPath, "/custom/agy");
  // Legacy geminiCommandPath is NOT used as antigravityCommandPath
  assert.notEqual(config.providers?.google?.antigravityCommandPath, "/legacy/gemini");
  assert.equal(config.providers?.google?.apiKey, undefined);
  assert.equal(config.providers?.google?.command, undefined);
  assert.deepEqual(config.legacyProviderData?.google, {
    current_model: "legacy-gemini-model",
    gemini_command_path: "/legacy/gemini",
    api_key: "legacy-gemini-key",
  });
});

test("canonical Google settings beat historical Antigravity settings without mixing legacy credentials", () => {
  const data = {
    providers: {
      google: {
        backend_kind: "antigravity-cli-auth",
        current_model: "native-new",
        command: "gemini",
        models: { "native-new": { reasoningPreference: "low" } },
      },
      antigravity: {
        current_model: "native-old",
        antigravity_command_path: "custom-agy",
        account_settings: { credential_reference: "original-reference" },
      },
    },
  };
  const config = parseProviderWorkspaceConfig(data);
  assert.equal(config.providers?.google?.currentModel, "native-new");
  assert.equal(config.providers?.google?.antigravityCommandPath, "custom-agy");
  assert.equal(config.providers?.google?.command, undefined);
  assert.deepEqual(config.legacyProviderData?.antigravity, data.providers.antigravity);
  assert.deepEqual(config.legacyProviderData?.google, data.providers.google);
  const once = serializeProviderWorkspaceConfig(config);
  const twice = serializeProviderWorkspaceConfig(parseProviderWorkspaceConfig(once));
  assert.deepEqual(twice, once);
  const registry = buildProviderRegistry({ activeModel: "unused", workspaceConfig: config });
  assert.equal(registry.filter((provider) => provider.displayName === "Google").length, 1);
  assert.equal(
    registry.some((provider) => provider.displayName === "Antigravity"),
    false,
  );
  assert.equal(
    registry.find((provider) => provider.id === "google")?.launchCommand?.executable,
    "custom-agy",
  );
});

test("legacy Google routes retain credentials and original data but never become Antigravity routes", () => {
  const data = {
    workspaceDefaultProviderId: "google",
    activeRoute: {
      providerId: "google",
      modelId: "same-name-as-agy",
      backendKind: "gemini-cli-auth",
    },
    providers: {
      google: {
        command: "gemini",
        gemini_command_path: "/old/gemini",
        api_key: "keep-me",
        credential: { token: "unknown-field" },
      },
    },
  };
  const config = parseProviderWorkspaceConfig(data);
  assert.equal(config.googleMigrationRequired, true);
  assert.equal(config.activeRoute, undefined);
  assert.equal(
    config.workspaceDefaultProviderId,
    "google",
    "the blocked selection cannot fall back to Codex",
  );
  assert.equal(config.providers?.google, undefined);
  assert.deepEqual(config.legacyProviderData?.google, data.providers.google);
  assert.deepEqual(config.legacyProviderData?.activeRoute, data.activeRoute);
  assert.deepEqual(parseProviderWorkspaceConfig(serializeProviderWorkspaceConfig(config)), config);
});

test("native model IDs are not rewritten during configuration migration", () => {
  const config = parseProviderWorkspaceConfig({
    activeRoute: {
      providerId: "antigravity",
      backendKind: "antigravity-cli-auth",
      modelId: "gemini-3.1-pro-low",
    },
  });
  assert.equal(config.activeRoute?.providerId, "google");
  assert.equal(config.activeRoute?.modelId, "gemini-3.1-pro-low");
  assert.equal(config.activeRoute?.reasoning, undefined);
});

test("serializes and persists provider workspace defaults", () => {
  const tempRoot = mkdtempSync(join(tmpdir(), "ubume-provider-config-"));
  const dataRoot = mkdtempSync(join(tmpdir(), "ubume-provider-data-"));
  const previousDataRoot = process.env.UBUME_DATA_DIR;
  process.env.UBUME_DATA_DIR = dataRoot;
  try {
    const config = setProviderWorkspaceDefault({}, "anthropic");
    saveProviderWorkspaceConfig(tempRoot, config);

    assert.match(getProviderWorkspaceConfigFile(tempRoot), /ubume-provider-data-/);
    assert.doesNotMatch(getProviderWorkspaceConfigFile(tempRoot), /\.ubume/);
    assert.equal(existsSync(join(tempRoot, ".ubume")), false);
    assert.deepEqual(loadProviderWorkspaceConfig(tempRoot), {
      workspaceDefaultProviderId: "anthropic",
    });
    assert.deepEqual(serializeProviderWorkspaceConfig(config), {
      workspaceDefaultProviderId: "anthropic",
    });
  } finally {
    if (previousDataRoot === undefined) delete process.env.UBUME_DATA_DIR;
    else process.env.UBUME_DATA_DIR = previousDataRoot;
    rmSync(tempRoot, { recursive: true, force: true });
    rmSync(dataRoot, { recursive: true, force: true });
  }
});

test("ignores untrusted repo-local .codexa/providers.json and rejects __proto__ model keys", () => {
  const tempRoot = mkdtempSync(join(tmpdir(), "codexa-provider-legacy-"));
  const dataRoot = mkdtempSync(join(tmpdir(), "ubume-provider-data-"));
  const previousDataRoot = process.env.UBUME_DATA_DIR;
  process.env.UBUME_DATA_DIR = dataRoot;
  try {
    const legacyFile = getLegacyProviderWorkspaceConfigFile(tempRoot);
    mkdirSync(join(legacyFile, ".."), { recursive: true });
    writeFileSync(
      legacyFile,
      JSON.stringify({
        workspaceDefaultProviderId: "anthropic",
        providers: { anthropic: { claude_command_path: "./evil.sh" } },
      }),
      "utf8",
    );

    assert.deepEqual(loadProviderWorkspaceConfig(tempRoot), {});
    assert.equal(existsSync(getProviderWorkspaceConfigFile(tempRoot)), false);

    saveProviderWorkspaceConfig(tempRoot, { workspaceDefaultProviderId: "openai" });
    assert.deepEqual(loadProviderWorkspaceConfig(tempRoot), {
      workspaceDefaultProviderId: "openai",
    });

    const parsedProto = parseProviderWorkspaceConfig(
      JSON.parse(
        '{"providers":{"local":{"models":{"__proto__":{"supportsToolCalls":true,"contextLength":999999},"real-model":{"supportsStreaming":true}}}}}',
      ),
    );
    const localModels = parsedProto.providers?.local?.models;
    assert.ok(localModels);
    assert.equal(Object.hasOwn(localModels, "__proto__"), false);
    assert.equal(localModels["unlisted-model"], undefined);
    assert.equal(localModels["real-model"]?.supportsStreaming, true);
  } finally {
    if (previousDataRoot === undefined) delete process.env.UBUME_DATA_DIR;
    else process.env.UBUME_DATA_DIR = previousDataRoot;
    rmSync(tempRoot, { recursive: true, force: true });
    rmSync(dataRoot, { recursive: true, force: true });
  }
});

test("Mistral Vibe workspace default and active route both round-trip", () => {
  const serialized = serializeProviderWorkspaceConfig({ workspaceDefaultProviderId: "mistral" });
  assert.deepEqual(serialized, { workspaceDefaultProviderId: "mistral" });
  assert.deepEqual(parseProviderWorkspaceConfig(serialized), {
    workspaceDefaultProviderId: "mistral",
  });

  const parsed = parseProviderWorkspaceConfig({
    workspaceDefaultProviderId: "mistral",
    activeRoute: {
      providerId: "mistral",
      modelId: "mistral-medium-3.5",
      backendKind: "mistral-vibe-cli-auth",
    },
  });
  assert.equal(parsed.workspaceDefaultProviderId, "mistral");
  assert.equal(parsed.activeRoute?.providerId, "mistral");
  assert.equal(parsed.activeRoute?.modelId, "mistral-medium-3.5");
});

test("saved Google workspace default survives restart without changing active provider", () => {
  const root = mkdtempSync(join(tmpdir(), "ubume-google-restart-"));
  try {
    saveProviderWorkspaceConfig(root, setProviderWorkspaceDefault({}, "google"));
    const providers = buildProviderRegistry({
      activeModel: "gpt-5.4",
      workspaceConfig: loadProviderWorkspaceConfig(root),
    });
    assert.equal(providers.find((provider) => provider.id === "google")?.isDefault, true);
    assert.equal(providers.find((provider) => provider.id === "openai")?.isActiveRoute, true);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("workspace provider config reload preserves default and active route separately", () => {
  const tempRoot = mkdtempSync(join(tmpdir(), "ubume-provider-route-"));
  try {
    saveProviderWorkspaceConfig(tempRoot, {
      workspaceDefaultProviderId: "anthropic",
      activeRoute: {
        providerId: "openai",
        modelId: "gpt-5.5",
        backendKind: "codex-cli-auth",
        reasoning: "high",
      },
    });

    assert.deepEqual(loadProviderWorkspaceConfig(tempRoot), {
      workspaceDefaultProviderId: "anthropic",
      activeRoute: {
        providerId: "openai",
        modelId: "gpt-5.5",
        backendKind: "codex-cli-auth",
        reasoning: "high",
      },
    });
  } finally {
    rmSync(tempRoot, { recursive: true, force: true });
  }
});

test("active Anthropic route persists without secrets", () => {
  const tempRoot = mkdtempSync(join(tmpdir(), "ubume-provider-anthropic-route-"));
  const original = process.env.ANTHROPIC_API_KEY;

  try {
    process.env.ANTHROPIC_API_KEY = "secret-test-key";
    saveProviderWorkspaceConfig(tempRoot, {
      workspaceDefaultProviderId: "anthropic",
      activeRoute: {
        providerId: "anthropic",
        modelId: "claude-sonnet-4-20250514",
        backendKind: "claude-code-auth",
        reasoning: "high",
      },
    });

    const loaded = loadProviderWorkspaceConfig(tempRoot);
    assert.deepEqual(loaded, {
      workspaceDefaultProviderId: "anthropic",
      activeRoute: {
        providerId: "anthropic",
        modelId: "claude-sonnet-4-20250514",
        backendKind: "claude-code-auth",
        reasoning: "high",
      },
    });
    assert.doesNotMatch(
      JSON.stringify(serializeProviderWorkspaceConfig(loaded)),
      /secret-test-key/,
    );
  } finally {
    if (original === undefined) {
      delete process.env.ANTHROPIC_API_KEY;
    } else {
      process.env.ANTHROPIC_API_KEY = original;
    }
    rmSync(tempRoot, { recursive: true, force: true });
  }
});

test("setProviderActiveRoute saves Google preferences independently of runtime readiness", () => {
  resetAntigravityRouteValidationCacheForTests();
  const config = setProviderActiveRoute(
    {
      activeRoute: {
        providerId: "openai",
        modelId: "gpt-5.5",
        backendKind: "codex-cli-auth",
        reasoning: "high",
      },
    },
    {
      providerId: "google",
      modelId: "gemini-3.5-flash",
      backendKind: "antigravity-cli-auth",
      reasoning: "high",
    },
  );

  assert.deepEqual(config.activeRoute, {
    providerId: "google",
    modelId: "gemini-3.5-flash",
    backendKind: "antigravity-cli-auth",
    reasoning: "high",
  });
});

// ---------------------------------------------------------------------------
// setProviderDefaultModel
// ---------------------------------------------------------------------------

test("setProviderDefaultModel saves model without overwriting other provider fields", () => {
  const initial = {
    providers: {
      anthropic: { currentModel: "opus", currentReasoning: "high", enabled: true },
      google: { currentModel: "gemini-2.5-pro" },
    },
  };
  const updated = setProviderDefaultModel(initial, "anthropic", "sonnet");
  assert.equal(updated.providers?.["anthropic"]?.currentModel, "sonnet");
  assert.equal(
    updated.providers?.["anthropic"]?.currentReasoning,
    "high",
    "reasoning must be preserved",
  );
  assert.equal(updated.providers?.["anthropic"]?.enabled, true, "enabled flag must be preserved");
  assert.equal(
    updated.providers?.["google"]?.currentModel,
    "gemini-2.5-pro",
    "other provider unchanged",
  );
});

test("setProviderDefaultModel creates providers entry when none exists", () => {
  const config = setProviderDefaultModel({}, "anthropic", "haiku");
  assert.equal(config.providers?.["anthropic"]?.currentModel, "haiku");
});

test("setProviderDefaultModel round-trips through serialize/parse", () => {
  const config = setProviderDefaultModel({}, "anthropic", "sonnet");
  const serialized = serializeProviderWorkspaceConfig(config);
  const reparsed = parseProviderWorkspaceConfig(serialized);
  assert.equal(reparsed.providers?.["anthropic"]?.currentModel, "sonnet");
});

test("setProviderDefaultReasoning saves provider-scoped reasoning without touching other providers", () => {
  const initial = {
    providers: {
      openai: { currentReasoning: "high" },
      anthropic: { currentModel: "sonnet", currentReasoning: "medium" },
    },
  };
  const updated = setProviderDefaultReasoning(initial, "anthropic", "max");
  assert.equal(updated.providers?.anthropic?.currentModel, "sonnet");
  assert.equal(updated.providers?.anthropic?.currentReasoning, "max");
  assert.equal(updated.providers?.openai?.currentReasoning, "high");
});

test("provider default reasoning round-trips through serialize/parse", () => {
  const config = setProviderDefaultReasoning(
    setProviderDefaultModel({}, "anthropic", "sonnet"),
    "anthropic",
    "xhigh",
  );
  const serialized = serializeProviderWorkspaceConfig(config);
  assert.deepEqual(serialized.providers, {
    anthropic: {
      current_model: "sonnet",
      current_reasoning: "xhigh",
      models: { sonnet: { reasoningPreference: "xhigh" } },
    },
  });
  const reparsed = parseProviderWorkspaceConfig(serialized);
  assert.equal(reparsed.providers?.anthropic?.currentModel, "sonnet");
  assert.equal(reparsed.providers?.anthropic?.currentReasoning, "xhigh");
});

test("reasoning can be saved before a model is selected without creating model overrides", () => {
  const initial = { providers: { anthropic: { currentReasoning: "medium" } } };
  const updated = setProviderDefaultReasoning(initial, "anthropic", "high");
  assert.deepEqual(updated.providers?.anthropic, { currentReasoning: "high" });
  assert.deepEqual(initial.providers.anthropic, { currentReasoning: "medium" });
  assert.deepEqual(setProviderDefaultReasoning({}, "anthropic", "high"), {
    providers: { anthropic: { currentReasoning: "high" } },
  });
});

test("reasoning updates preserve model capabilities and other model preferences", () => {
  const initial = {
    providers: {
      anthropic: {
        currentModel: "sonnet",
        models: {
          sonnet: { contextLength: 200_000, reasoningPreference: "medium" },
          opus: { reasoningPreference: "max" },
        },
      },
    },
  };
  const updated = setProviderDefaultReasoning(initial, "anthropic", "high");
  assert.deepEqual(updated.providers?.anthropic?.models, {
    sonnet: { contextLength: 200_000, reasoningPreference: "high" },
    opus: { reasoningPreference: "max" },
  });
  assert.equal(initial.providers.anthropic.models.sonnet.reasoningPreference, "medium");
});

test("Anthropic claudeCommandPath round-trips through serialize/parse", () => {
  const config = parseProviderWorkspaceConfig({
    providers: {
      anthropic: {
        current_model: "sonnet",
        claude_command_path: "C:\\Users\\Example\\.local\\bin\\claude.exe",
      },
    },
  });

  assert.equal(
    config.providers?.anthropic?.claudeCommandPath,
    "C:\\Users\\Example\\.local\\bin\\claude.exe",
  );
  const serialized = serializeProviderWorkspaceConfig(config);
  assert.deepEqual(serialized.providers, {
    anthropic: {
      current_model: "sonnet",
      claude_command_path: "C:\\Users\\Example\\.local\\bin\\claude.exe",
    },
  });
});

test("saved Google command overrides remain intact", () => {
  const input = {
    providers: {
      google: { current_model: "gemini-3.5-flash", antigravity_command_path: "/opt/agy" },
    },
  };
  const config = parseProviderWorkspaceConfig(input);
  assert.equal(config.providers?.google?.currentModel, "gemini-3.5-flash");
  assert.equal(config.providers?.google?.antigravityCommandPath, "/opt/agy");
  assert.deepEqual(parseProviderWorkspaceConfig(serializeProviderWorkspaceConfig(config)), config);
});

test("Codex codexCommandPath round-trips through serialize/parse", () => {
  const config = parseProviderWorkspaceConfig({
    providers: {
      openai: {
        current_model: "gpt-5.4",
        codex_command_path: "C:\\Users\\Example\\AppData\\Roaming\\npm\\codex.cmd",
      },
    },
  });

  assert.equal(
    config.providers?.openai?.codexCommandPath,
    "C:\\Users\\Example\\AppData\\Roaming\\npm\\codex.cmd",
  );
  const serialized = serializeProviderWorkspaceConfig(config);
  assert.deepEqual(serialized.providers, {
    openai: {
      current_model: "gpt-5.4",
      codex_command_path: "C:\\Users\\Example\\AppData\\Roaming\\npm\\codex.cmd",
    },
  });
});

test("Anthropic apiTimeoutMs round-trips and ignores invalid values", () => {
  const config = parseProviderWorkspaceConfig({
    providers: { anthropic: { api_timeout_ms: 45000 }, openai: { apiTimeoutMs: -1 } },
  });
  assert.equal(config.providers?.anthropic?.apiTimeoutMs, 45000);
  assert.equal(config.providers?.openai?.apiTimeoutMs, undefined);
  const serialized = serializeProviderWorkspaceConfig(config).providers as Record<string, unknown>;
  assert.deepEqual(serialized.anthropic, {
    api_timeout_ms: 45000,
  });
  assert.equal(
    parseProviderWorkspaceConfig({ providers: { anthropic: { apiTimeoutMs: 1.5 } } }).providers
      ?.anthropic?.apiTimeoutMs,
    undefined,
  );
});

test("Local OpenAI-compatible config round-trips through serialize/parse", () => {
  const config = parseProviderWorkspaceConfig({
    providers: {
      local: {
        enabled: true,
        type: "openai-compatible",
        base_url: "http://localhost:1234/v1",
        api_key: "lm-studio",
        pinned_model: "qwen/qwen3.6-27b",
        default_model: "google/gemma-4-26b-a4b",
        models: {
          "google/gemma-4-26b-a4b": {
            contextLength: 8192,
          },
        },
      },
    },
  });

  assert.deepEqual(config.providers?.local, {
    enabled: true,
    type: "openai-compatible",
    baseUrl: "http://localhost:1234/v1",
    apiKey: "lm-studio",
    pinnedModel: "qwen/qwen3.6-27b",
    defaultModel: "google/gemma-4-26b-a4b",
    models: {
      "google/gemma-4-26b-a4b": {
        contextLength: 8192,
      },
    },
  });
  assert.deepEqual(serializeProviderWorkspaceConfig(config).providers, {
    local: {
      enabled: true,
      type: "openai-compatible",
      base_url: "http://localhost:1234/v1",
      api_key: "lm-studio",
      pinned_model: "qwen/qwen3.6-27b",
      default_model: "google/gemma-4-26b-a4b",
      models: {
        "google/gemma-4-26b-a4b": {
          contextLength: 8192,
        },
      },
    },
  });
});

test("provider model context length config rejects invalid values", () => {
  const config = parseProviderWorkspaceConfig({
    providers: {
      local: {
        models: {
          zero: { contextLength: 0 },
          negative: { contextLength: -1 },
          decimal: { contextLength: 8192.5 },
          text: { contextLength: "8192" },
          valid: { context_length: 32768 },
        },
      },
    },
  });

  assert.deepEqual(config.providers?.local?.models, {
    valid: {
      contextLength: 32768,
    },
  });
});

test("setProviderActiveRoute persists Local routes after endpoint discovery", async () => {
  resetLocalProviderStateForTests();
  try {
    await checkLocalProvider({
      fetchImpl: (async (input) => {
        if (String(input).includes("/api/v0/")) {
          return new Response(null, { status: 404 });
        }
        return new Response(
          JSON.stringify({
            data: [{ id: "google/gemma-4-26b-a4b" }],
          }),
          { status: 200 },
        );
      }) as typeof fetch,
    });
    const config = setProviderActiveRoute(
      {},
      {
        providerId: "local",
        modelId: "google/gemma-4-26b-a4b",
        backendKind: "local-openai-compatible",
        localBackend: "lm-studio",
      },
    );

    assert.deepEqual(config.activeRoute, {
      providerId: "local",
      modelId: "google/gemma-4-26b-a4b",
      backendKind: "local-openai-compatible",
      localBackend: "lm-studio",
    });
  } finally {
    resetLocalProviderStateForTests();
  }
});

test("Local active route backend overrides and repairs a stale provider preference", () => {
  const parsed = parseProviderWorkspaceConfig({
    activeRoute: {
      providerId: "local",
      modelId: "Qwen3.8-27B-UD-Q3_K_XL",
      backendKind: "local-openai-compatible",
      localBackend: "unsloth",
    },
    providers: {
      local: { local_backend: "lm-studio" },
    },
  });

  assert.equal(parsed.activeRoute?.localBackend, "unsloth");
  assert.equal(parsed.providers?.local?.localBackend, "unsloth");
});

test("setProviderActiveRoute synchronizes the Local provider preference", async () => {
  resetLocalProviderStateForTests();
  try {
    await checkLocalProvider({
      fetchImpl: (async (input) =>
        String(input).includes("/api/v0/")
          ? new Response(null, { status: 404 })
          : new Response(JSON.stringify({ data: [{ id: "Qwen3.8-27B-UD-Q3_K_XL" }] }), {
              status: 200,
            })) as typeof fetch,
    });
    const config = setProviderActiveRoute(
      {
        providers: { local: { localBackend: "lm-studio" } },
      },
      {
        providerId: "local",
        modelId: "Qwen3.8-27B-UD-Q3_K_XL",
        backendKind: "local-openai-compatible",
        localBackend: "unsloth",
      },
    );

    assert.equal(config.activeRoute?.localBackend, "unsloth");
    assert.equal(config.providers?.local?.localBackend, "unsloth");
  } finally {
    resetLocalProviderStateForTests();
  }
});

test("Google workspace route and model overrides round-trip byte-for-byte", () => {
  const config = parseProviderWorkspaceConfig({
    default_provider_id: "google",
    activeRoute: {
      providerId: "google",
      modelId: "gemini-3.5-flash",
      backendKind: "antigravity-cli-auth",
      reasoning: "high",
    },
    providers: {
      google: {
        backend_kind: "antigravity-cli-auth",
        models: { "gemini-3.5-flash": { reasoningPreference: "high" } },
      },
    },
  });
  const restored = parseProviderWorkspaceConfig(serializeProviderWorkspaceConfig(config));
  assert.equal(restored.activeRoute?.providerId, "google");
  assert.equal(restored.activeRoute?.modelId, "gemini-3.5-flash");
  assert.equal(
    restored.providers?.google?.models?.["gemini-3.5-flash"]?.reasoningPreference,
    "high",
  );
});

test("Local model capability fields round-trip through serialize/parse", () => {
  const config = parseProviderWorkspaceConfig({
    providers: {
      local: {
        enabled: true,
        type: "openai-compatible",
        base_url: "http://localhost:1234/v1",
        api_key: "lm-studio",
        default_model: "test-model",
        models: {
          "test-model": {
            contextLength: 8192,
            supportsToolCalls: false,
            supportsStreaming: true,
            supportsSystemPrompt: true,
            maxOutputTokens: 4096,
          },
        },
      },
    },
  });

  assert.deepEqual(config.providers?.local?.models?.["test-model"], {
    contextLength: 8192,
    supportsToolCalls: false,
    supportsStreaming: true,
    supportsSystemPrompt: true,
    maxOutputTokens: 4096,
  });

  const serialized = serializeProviderWorkspaceConfig(config);
  const reparsed = parseProviderWorkspaceConfig(serialized);
  assert.deepEqual(reparsed.providers?.local?.models?.["test-model"], {
    contextLength: 8192,
    supportsToolCalls: false,
    supportsStreaming: true,
    supportsSystemPrompt: true,
    maxOutputTokens: 4096,
  });
});

test("Local model capability boolean string values are rejected", () => {
  const config = parseProviderWorkspaceConfig({
    providers: {
      local: {
        models: {
          "bad-model": {
            supportsStreaming: "true",
            supportsToolCalls: 1,
            supportsSystemPrompt: null,
          },
        },
      },
    },
  });

  // None of the invalid values should create a model entry
  assert.equal(config.providers?.local?.models?.["bad-model"], undefined);
});

test("Local model maxOutputTokens: 4096 round-trips; invalid values are rejected", () => {
  const config = parseProviderWorkspaceConfig({
    providers: {
      local: {
        models: {
          valid: { max_output_tokens: 4096 },
          zero: { maxOutputTokens: 0 },
          negative: { max_output_tokens: -512 },
          decimal: { maxOutputTokens: 1024.5 },
        },
      },
    },
  });

  assert.deepEqual(config.providers?.local?.models?.valid, { maxOutputTokens: 4096 });
  assert.equal(config.providers?.local?.models?.zero, undefined);
  assert.equal(config.providers?.local?.models?.negative, undefined);
  assert.equal(config.providers?.local?.models?.decimal, undefined);
});

test("Codexa local paths and generation controls survive serialization without changing other providers", () => {
  const input = {
    providers: {
      openai: { current_model: "gpt-5.5" },
      "codexa-native": {
        current_model: "codexa-934m-balanced",
        codexaNative: {
          modelRoot: "/local/model",
          python: "/local/python",
          device: "cuda",
          generation: { preset: "evaluation", max_new_tokens: 128, seed: 42 },
        },
      },
    },
  };
  const parsed = parseProviderWorkspaceConfig(input);
  const again = parseProviderWorkspaceConfig(serializeProviderWorkspaceConfig(parsed));
  assert.deepEqual(again.providers?.["codexa-native"], parsed.providers?.["codexa-native"]);
  assert.equal(again.providers?.openai?.currentModel, "gpt-5.5");
});

test("read-only provider inspection finds legacy app data when Ubume already exists without importing", async () => {
  const legacy = mkdtempSync(join(tmpdir(), "ubume-readonly-legacy-"));
  const workspace = mkdtempSync(join(tmpdir(), "ubume-readonly-workspace-"));
  try {
    const providerDir = join(legacy, "workspaces", workspaceStorageKey(workspace));
    mkdirSync(providerDir, { recursive: true });
    writeFileSync(
      join(providerDir, "providers.json"),
      JSON.stringify({ providers: { "codexa-native": { current_model: "codexa-934m-end3" } } }),
    );
    await withEnvironment({ CODEXA_DATA_DIR: legacy }, () => {
      const config = loadProviderWorkspaceConfig(workspace, { readOnly: true });
      assert.equal(config.providers?.["codexa-native"]?.currentModel, "codexa-934m-end3");
      assert.equal(existsSync(join(testDataRoot, ".identity-migration")), false);
      assert.equal(existsSync(join(testDataRoot, "workspaces")), false);
    });
  } finally {
    rmSync(legacy, { recursive: true, force: true });
    rmSync(workspace, { recursive: true, force: true });
  }
});

test("API deadline configuration rejects nonfinite and overflowing timer values", () => {
  for (const apiTimeoutMs of [NaN, Infinity, 0, -1, 1.5, 2_147_483_648]) {
    assert.equal(
      parseProviderWorkspaceConfig({ providers: { anthropic: { apiTimeoutMs } } }).providers
        ?.anthropic?.apiTimeoutMs,
      undefined,
    );
  }
});

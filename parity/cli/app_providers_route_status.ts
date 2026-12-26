/**
 * Goldens for `app/providers/routeStatus.ts`: the `/status` route report over generated
 * registries, diagnostics, routes and context metadata. The reference reads each provider's
 * runtime from its registry; the golden records what those runtimes said (route available,
 * route configured, backend kind) so the port can be given the same facts.
 *
 * Run: bun parity/cli/app_providers_route_status.ts
 */
import { int, isolate, load, pick, rng, writeGolden } from "../lib.ts";

isolate();
const status = await load("src/app/providers/routeStatus.ts");
const registry = await load("src/core/providerRuntime/registry.ts");
const random = rng(2026_1217_2);
const maybe = (chance: number) => random() < chance;

const PROVIDERS = ["openai", "anthropic", "google", "mistral", "local", "codexa-native", "codexa-cupy"];
const NAMES = ["OpenAI Codex CLI", "Claude Code", "Google", "Mistral Vibe CLI", "Local", "日本語 😀", "", "x".repeat(60)];
const KINDS = [
  "codex-cli-auth", "claude-code-auth", "mistral-vibe-cli-auth", "antigravity-cli-auth", "openai-api-key",
  "anthropic-api-key", "local-openai-compatible", "codexa-native-pytorch", "codexa-cupy", "unavailable",
];
const MODELS = ["gpt-5", "claude-x", "", "日本 model", "gemini-3.8-flash", "m".repeat(80)];

const facts: Record<string, unknown> = {};
for (const id of PROVIDERS) {
  const runtime = registry.getProviderRuntime(id);
  facts[id] = {
    routeAvailable: runtime.routeAvailable,
    routeConfigured: registry.isProviderRouteConfigured(id),
    backendKind: runtime.discoverModels().backendKind,
  };
}

function provider(id: string) {
  return {
    id,
    displayName: pick(random, NAMES),
    currentModel: "x",
    backendType: "unavailable",
    routeMode: "in-ubume",
    enabled: true,
    statusLabel: "",
    launchCommand: maybe(0.5) ? { executable: "codex", args: [] } : maybe(0.3) ? { executable: "", args: [] } : null,
    isDefault: false,
    isActiveRoute: false,
    routeUnavailableReason: null,
  };
}

const TEXTS = ["codex", "", "/usr/local/bin/gemini", "registry", "日本語", "x".repeat(200), "http://127.0.0.1:1234/v1"];
const FIELDS = [
  "resolvedCommand", "executablePath", "modelSource", "discoveredModelCount", "baseUrl", "selectedModel",
  "discoveredModels", "endpointCheckResult", "errorMessage", "contextLength", "contextSource", "contextConfidence",
  "contextRawField", "contextError", "other",
];
function value() {
  const roll = random();
  if (roll < 0.5) return pick(random, TEXTS);
  if (roll < 0.75) return pick(random, [0, 1, 12, 128000, 1.5, 1e21]);
  if (roll < 0.9) return maybe(0.5);
  return null;
}

const LENGTHS = [null, 0, 512, 999, 1000, 4096, 32768, 99999, 100000, 128000, 262144, 999999, 1_000_000, 1_048_576, 2_500_000, 12_345_678];
const SOURCES = ["api", "cli", "config", "known-registry", "lmstudio-api", "unknown"];
const CONFIDENCES = ["verified", "configured", "known", "estimated", "unknown"];

const cases: unknown[] = [];
for (let index = 0; index < 700; index += 1) {
  const count = int(random, 0, 7);
  const registryList = Array.from({ length: count }, () => provider(pick(random, PROVIDERS)));
  const diagnostics: Record<string, Record<string, unknown>> = {};
  for (const id of PROVIDERS) {
    if (!maybe(0.5)) continue;
    const record: Record<string, unknown> = {};
    for (const field of FIELDS) if (maybe(0.35)) record[field] = value();
    diagnostics[id] = record;
  }
  const route: Record<string, unknown> = {
    providerId: pick(random, PROVIDERS),
    modelId: pick(random, MODELS),
    backendKind: pick(random, KINDS),
  };
  if (maybe(0.4)) route.reasoning = "high";
  const metadata = maybe(0.2)
    ? null
    : {
        providerId: route.providerId,
        modelId: route.modelId,
        contextLength: pick(random, LENGTHS),
        source: pick(random, SOURCES),
        confidence: pick(random, CONFIDENCES),
      };
  const pickProvider = () => (maybe(0.15) ? null : (pick(random, [...registryList, provider("openai")]) as ReturnType<typeof provider>));
  const input = {
    providerRegistry: registryList,
    diagnostics,
    activeProviderRoute: route,
    activeContextMetadata: metadata,
    workspaceDefaultProvider: pickProvider(),
    activeRouteProvider: pickProvider(),
    activeRouteAvailable: maybe(0.7),
  };
  cases.push({ input, output: status.formatRouteStatus(input) });
}

writeGolden("cli", "app_providers_route_status.json", { facts, cases });

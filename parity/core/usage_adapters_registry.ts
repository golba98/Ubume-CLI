/**
 * Golden for `src/core/usage/registry.ts`: which usage reader each route resolves to, the
 * route as it will actually run and the scope its answers are kept under, for every provider
 * and backend kind, a range of saved provider settings, and `ANTHROPIC_API_KEY` set, blank or
 * absent. Claude Code is never validated in this process, as in a fresh runtime.
 */
import { isolate, load, runtimeInfo, writeGolden } from "../lib.ts";

isolate();
delete process.env.ANTHROPIC_API_KEY;
const { resolveUsageTarget } = await load("src/core/usage/registry.ts");

const providers = ["openai", "anthropic", "google", "mistral", "local", "codexa-native", "codexa-cupy"];
const backendKinds = [
  "codex-cli-auth",
  "claude-code-auth",
  "mistral-vibe-cli-auth",
  "antigravity-cli-auth",
  "openai-api-key",
  "anthropic-api-key",
  "local-openai-compatible",
  "codexa-native-pytorch",
  "codexa-cupy",
  "unavailable",
];
const configs: Array<Record<string, unknown> | undefined> = [
  undefined,
  {},
  { apiKey: "sk-ant-test" },
  { apiKey: "" },
  { apiKey: "  " },
  { codexCommandPath: "/a/codex" },
  { codexCommandPath: "" },
  { claudeCommandPath: "/opt/claude", baseUrl: "https://proxy.example/v1" },
  { claudeCommandPath: "/opt/claude", apiKey: "sk-ant-test" },
  { antigravityCommandPath: "C:\\Tools\\agy.cmd" },
  { localBackend: "lm-studio", baseUrl: "http://127.0.0.1:1234/v1" },
  { localBackend: "unsloth" },
  { baseUrl: "http://127.0.0.1:8000|x" },
];
const keys: Array<string | undefined> = [undefined, "sk-env", "  ", ""];

const cases = [];
for (const key of keys) {
  if (key === undefined) delete process.env.ANTHROPIC_API_KEY;
  else process.env.ANTHROPIC_API_KEY = key;
  for (const providerId of providers) {
    for (const backendKind of backendKinds) {
      for (const config of configs) {
        for (const localBackend of providerId === "local" ? [undefined, "unsloth"] : [undefined]) {
          const route: Record<string, unknown> = { providerId, modelId: "m", backendKind };
          if (localBackend) route.localBackend = localBackend;
          if (providerId === "anthropic") route.reasoning = "high";
          const target = resolveUsageTarget(route, config);
          cases.push({
            anthropicApiKey: key ?? null,
            route,
            config: config ?? null,
            adapter: target.adapter.id,
            passive: target.adapter.passive === true,
            effective: target.route,
            scopeKey: target.scopeKey,
          });
        }
      }
    }
  }
}
delete process.env.ANTHROPIC_API_KEY;

writeGolden("core", "usage_adapters_registry.json", { runtime: runtimeInfo(), cases });

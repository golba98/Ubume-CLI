/**
 * Goldens for `providerLauncher/registry.ts` and the pure parts of `providerRuntime/registry.ts`:
 * the picker's provider records for a set of workspace configurations on both channels, the
 * provider order and default, the manual install and setup commands, runtime labels and the
 * effective runtime of a route.
 *
 * Local is always pointed at a port nothing listens on, so a server running on the machine
 * that generates the golden cannot change it. Paths are recorded with the isolated root
 * replaced by `<ROOT>`.
 */
import { isolate, oracle, runtimeInfo, writeGolden } from "../lib.ts";

const root = isolate();
process.env.PATH = "";
for (const name of Object.keys(process.env)) {
  if (/KEY|TOKEN|SECRET|ANTHROPIC|MISTRAL|OPENAI|GOOGLE|GEMINI|CLAUDE_CODE|UBUME_|CODEXA|LMSTUDIO|PROXY/i.test(name) && !/^(UBUME_DATA_DIR|UBUME_PLAN_DIR|UBUME_UPDATE_CHECK)$/.test(name)) delete process.env[name];
}
delete process.env.AGY_EXECUTABLE;
const launcher = await import(oracle("src/core/providerLauncher/registry.ts"));
const runtime = await import(oracle("src/core/providerRuntime/registry.ts"));
const workspaceConfig = await import(oracle("src/core/providerLauncher/workspaceConfig.ts"));

const DEAD = "http://127.0.0.1:1/v1";
const local = (extra: Record<string, unknown> = {}) => ({ baseUrl: DEAD, ...extra });

const CONFIGS: unknown[] = [
  null,
  {},
  { workspaceDefaultProviderId: "anthropic", activeRoute: { providerId: "anthropic", modelId: "sonnet", backendKind: "claude-code-auth", reasoning: "high" }, providers: { local: local() } },
  { workspaceDefaultProviderId: "codexa-native", providers: { local: local() } },
  { workspaceDefaultProviderId: "local", activeRoute: { providerId: "codexa-native", modelId: "m", backendKind: "codexa-native-pytorch" }, providers: { local: local() } },
  { activeRoute: { providerId: "google", modelId: "gemini-3.5-flash", backendKind: "antigravity-cli-auth" }, providers: { google: { antigravityCommandPath: "/custom/agy" }, local: local() } },
  { providers: { openai: { currentModel: "  gpt-5.5  ", enabled: false, command: "  my-codex  " }, local: local() } },
  { providers: { anthropic: { command: { executable: " claude-x ", args: ["--a"] }, currentModel: "opus" }, mistral: { enabled: false, command: null }, local: local() } },
  { providers: { local: local({ enabled: false, currentModel: "ignored", localBackend: "unsloth" }) } },
  { activeRoute: { providerId: "local", modelId: "Qwen3.8-27B-UD-Q3_K_XL", backendKind: "local-openai-compatible", localBackend: "lm-studio" }, providers: { local: local({ models: { "Qwen3.8-27B-UD-Q3_K_XL": { contextLength: 45000 } } }) } },
  { providers: { mistral: { currentModel: "devstral-2", models: { "devstral-2": { contextLength: 256000 } } }, local: local() } },
  { providers: { "codexa-cupy": { enabled: true }, "codexa-native": { currentModel: "x" }, local: local() } },
];

const text = (value: unknown) => JSON.parse(JSON.stringify(value ?? null).split(root).join("<ROOT>"));

function build(channel: string) {
  if (channel === "published") delete process.env.UBUME_CHANNEL;
  else process.env.UBUME_CHANNEL = channel;
  return CONFIGS.map((raw, index) => {
    const config = raw === null ? null : workspaceConfig.parseProviderWorkspaceConfig(raw);
    const records = [
      { activeModel: "gpt-5.4" },
      { activeModel: "gpt-5.5", diagnostics: { mistral: { availabilityStatus: "checking" } }, routeErrors: { anthropic: "setup failed" } },
      { activeModel: "gpt-5.5", diagnostics: { mistral: { availabilityStatus: "unavailable" } } },
    ].map((extra) => text(launcher.buildProviderRegistry({ ...extra, workspaceConfig: config })));
    return {
      index,
      raw: text(raw),
      order: [...launcher.getProviderOrder()],
      defaultProvider: launcher.getDefaultProviderId(config),
      records,
    };
  });
}

/** The reference lends the level of Codex's configuration to every provider. Ubume does not since
 *  the redesign, so it is recorded only where it belongs. */
function ownLevel(id: string, reasoning: string | undefined, effective: Record<string, unknown>) {
  if (id === "openai" || reasoning !== undefined) return effective;
  const { reasoningLevel: _, ...rest } = effective;
  return rest;
}

const IDS = ["openai", "anthropic", "google", "mistral", "local", "codexa-native", "codexa-cupy", "antigravity", "", "x"];
const pure = {
  known: IDS.map((id) => [id, launcher.isKnownProviderId(id)]),
  labels: IDS.slice(0, 7).map((id) => [id, runtime.formatRuntimeProviderLabel(id)]),
  plans: IDS.slice(0, 8).flatMap((id) => [false, true].map((windows) => [id, windows, runtime.getProviderSetupPlan(id, windows)])),
  routable: ["published", "local-dev"].map((channel) => {
    if (channel === "published") delete process.env.UBUME_CHANNEL;
    else process.env.UBUME_CHANNEL = channel;
    return IDS.slice(0, 7).map((id) => [channel, id, runtime.isProviderRoutableInUbume(id)]);
  }),
  effective: IDS.slice(0, 7).flatMap((id) =>
    [
      { providers: {} },
      { providers: { [id]: { antigravityCommandPath: "/a", codexCommandPath: "/c" } } },
      { providers: { [id]: { antigravityCommandPath: "", codexCommandPath: "" } } },
    ].flatMap((config) =>
      [undefined, "high"].map((reasoning) => [
        id,
        config,
        reasoning ?? null,
        ownLevel(id, reasoning, runtime.effectiveProviderRuntime(
          { provider: "openai", model: "gpt-5.4", mode: "agent", planMode: false, reasoningLevel: "medium", policy: {} },
          config,
          { providerId: id, modelId: "m", backendKind: "x", reasoning },
        )),
      ]),
    ),
  ),
};

writeGolden("core", "provider_registry_registry.json", {
  runtime: runtimeInfo(),
  published: build("published"),
  dev: build("local-dev"),
  pure,
});

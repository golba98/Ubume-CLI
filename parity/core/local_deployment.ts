/**
 * Goldens for `ubume_core::provider_runtime::deployment`: which endpoints count as this
 * machine, and whether a route runs locally given its saved settings, the environment and the
 * Local settings last handed to the runtime. Nothing here makes a request.
 */
import { isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

isolate();
const deployment = await load("src/core/providerRuntime/deployment.ts");
const local = await load("src/core/providerRuntime/local.ts");
const random = rng(4417);
const chance = (p: number) => random() < p;

const HOSTS = [
  "localhost",
  "LOCALHOST",
  "localhost.",
  "server.localhost",
  "a.b.LOCALHOST",
  "localhost.example",
  "127.0.0.1",
  "127.12.3.4",
  "127.1",
  "127.0.0.1.",
  "0x7f.0.0.1",
  "127.256.0.1",
  "128.0.0.1",
  "[::1]",
  "[0:0:0:0:0:0:0:1]",
  "[::ffff:127.0.0.1]",
  "[::2]",
  "192.168.1.2",
  "10.0.0.1",
  "cloud.example",
  "xn--bcher-kva.example",
  "bücher.localhost",
  "",
];
const SCHEMES = ["http", "https", "HTTP", "foo", "ws"];
const SUFFIXES = ["/v1", "", ":1234/v1", ":11434/v1/", ":8080/v1?x=1#h", "/", ":0/v1"];
const endpoints = [
  "http://localhost:1234/v1",
  "http://127.0.0.1:11434/v1",
  "http://127.12.3.4:8080/v1",
  "http://[::1]:8000/v1",
  "http://server.localhost/v1",
  "https://cloud.example/v1",
  "http://192.168.1.2/v1",
  "http://localhost.example/v1",
  "malformed",
  "",
  "   http://localhost/v1   ",
  "http://user:pw@localhost/v1",
  "file:///tmp/sock",
  "foo://127.0.0.1/x",
  "foo://127.0.0.01/x",
  "http://127.000.000.001/v1",
];
for (let index = 0; index < 400; index += 1)
  endpoints.push(`${pick(random, SCHEMES)}://${pick(random, HOSTS)}${pick(random, SUFFIXES)}`);
const isLocalEndpoint = endpoints.map((input) => ({ input, output: deployment.isLocalEndpoint(input) }));

const PROVIDERS = ["openai", "anthropic", "google", "mistral", "local", "local", "local", "codexa-native", "codexa-cupy"];
const URL_VALUES = [
  "http://localhost:1234/v1",
  "https://cloud.example/v1",
  "http://192.168.1.2/v1",
  "http://127.0.0.1:8888/v1",
  "  ",
  "",
  "malformed",
  "http://[::1]:9/v1/",
];
function override(): Record<string, unknown> | undefined {
  if (chance(0.2)) return undefined;
  const value: Record<string, unknown> = {};
  if (chance(0.5)) value.baseUrl = pick(random, URL_VALUES);
  if (chance(0.3)) value.deployment = pick(random, ["local", "remote"]);
  if (chance(0.4)) value.localBackend = pick(random, ["lm-studio", "unsloth"]);
  if (chance(0.3)) value.backends = { [pick(random, ["lm-studio", "unsloth"])]: { baseUrl: pick(random, URL_VALUES) } };
  if (chance(0.1)) value.enabled = false;
  return value;
}
const ENV_KEYS = ["UNSLOTH_STUDIO_URL", "UBUME_LOCAL_BASE_URL", "OPENAI_BASE_URL", "OPENAI_API_BASE"];
const isLocalRuntime = [];
for (let index = 0; index < 500; index += 1) {
  const route: Record<string, unknown> = {
    providerId: pick(random, PROVIDERS),
    modelId: "model",
    backendKind: "local-openai-compatible",
  };
  if (chance(0.5)) route.localBackend = pick(random, ["lm-studio", "unsloth"]);
  const env: Record<string, string> = {};
  for (const key of ENV_KEYS) if (chance(0.25)) env[key] = pick(random, URL_VALUES);
  const config = override();
  const configured = chance(0.5) ? override() : undefined;
  for (const key of ENV_KEYS) delete process.env[key];
  Object.assign(process.env, env);
  local.setLocalProviderConfig(configured);
  const output = deployment.isLocalRuntime(route, config);
  isLocalRuntime.push({ route, config: config ?? null, configured: configured ?? null, env, output });
}
local.setLocalProviderConfig(undefined);

writeGolden("core", "local_deployment.json", {
  runtime: runtimeInfo(),
  isLocalEndpoint,
  isLocalRuntime,
});

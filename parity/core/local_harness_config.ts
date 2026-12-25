/**
 * Goldens for the local harness configuration and messages: `resolveHarnessConfig`,
 * `routeFingerprint`, `transcriptHash`, `hashJson`, `sanitizedEndpoint`, the scrypt credential
 * fingerprint under fixed salts, `buildHarnessEnv`, `resolveDefaultMaxOutputTokens`,
 * `resolveHarnessSandboxMode`, and the message helpers (`formatTokens`, `redactStderr`,
 * `textFromContent`, `describeLocalRoute`, `formatModelRequestFailure`), over a seeded corpus.
 */
import { scryptSync } from "node:crypto";
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

isolate();

const config = await load("src/core/providerRuntime/localHarness/config.ts");
const messages = await load("src/core/providerRuntime/localHarness/messages.ts");
const runtimeConfig = await load("src/config/runtimeConfig.ts");

const random = rng(20261209);
const chance = (probability: number) => random() < probability;

/** Removes unpaired surrogates, which a Rust string cannot hold. */
const wellFormed = (text: string) =>
  text.replace(/[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/g, "");

const PIECES = [
  "", " ", "a", "Qwen3-Coder", "ornith-32b", "😀", "é", "日本語", "\n", "\t", "'", "\"", "\\", "/", ":",
  "<b>", "&", "%20", "\u0000", "\u2028", "x".repeat(40), "lm-studio", "unsloth", "model/with/slashes",
];
function text(max = 4): string {
  let out = "";
  for (let i = int(random, 0, max); i > 0; i -= 1) out += pick(random, PIECES);
  return wellFormed(out);
}

const MODELS = ["Qwen3-Coder", "Ornith-32B", "gpt-oss-20b", "plain-chat-model", "", "日本語-model", "a b"];
const URLS = [
  "http://127.0.0.1:8080/v1",
  "http://127.0.0.1:8080/v1/",
  "http://127.0.0.1:8080/v1///",
  "http://user:pass@localhost:1234/v1?token=abc#frag",
  "https://example.com",
  "https://example.com/",
  "not a url",
  "",
  "/",
  "http://[::1]:8000/v1",
  "HTTP://EXAMPLE.COM:80/Path/",
  "https://exämple.com/v1",
  "http://localhost:1234/v1?x=1",
  "ftp://files.example.com/pub/",
  "http://a b.com/",
  "https://example.com:443/v1/#",
  "http://192.168.0.1:65535",
  "http://user@host/",
  "https://:secret@host.example/path",
  "http://localhost/%7Euser/",
];

function modelSettings(): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  const maybe = (key: string, make: () => unknown) => {
    if (chance(0.5)) out[key] = make();
  };
  maybe("contextLength", () => pick(random, [0, 1, 7, 4096, 32_768, 40_000, 131_072, 1_000_000]));
  maybe("maxOutputTokens", () => pick(random, [0, 1, 4096, 8192, 65_536]));
  maybe("supportsStreaming", () => chance(0.5));
  maybe("supportsToolCalls", () => chance(0.5));
  maybe("supportsSystemPrompt", () => chance(0.8));
  maybe("supportsVision", () => chance(0.5));
  maybe("supportsReasoningEffort", () => chance(0.5));
  return out;
}

function localConfig(model: string): Record<string, unknown> | undefined {
  if (chance(0.15)) return undefined;
  const out: Record<string, unknown> = {};
  if (chance(0.6)) out.enabled = chance(0.8);
  if (chance(0.6)) out.baseUrl = pick(random, URLS);
  if (chance(0.6)) out.apiKey = pick(random, ["test-key", "", "short", "sk-1234567890", "ключ"]);
  if (chance(0.3)) out.interactionMode = pick(random, ["agent", "chat"]);
  if (chance(0.3)) out.localBackend = pick(random, ["lm-studio", "unsloth"]);
  if (chance(0.3)) out.pinnedModel = pick(random, MODELS);
  if (chance(0.3)) out.currentModel = pick(random, MODELS);
  if (chance(0.3)) out.defaultModel = pick(random, MODELS);
  if (chance(0.8)) {
    const models: Record<string, unknown> = {};
    models[model] = modelSettings();
    for (let i = int(random, 0, 2); i > 0; i -= 1) models[pick(random, MODELS)] = modelSettings();
    out.models = models;
  }
  return out;
}

function resolvedConfig(): Record<string, unknown> | undefined {
  if (chance(0.7)) return undefined;
  const out: Record<string, unknown> = {
    localBackend: pick(random, ["lm-studio", "unsloth"]),
    baseUrl: pick(random, URLS),
    apiKey: pick(random, ["ephemeral-key", "", "abc"]),
    modelId: pick(random, MODELS),
    contextWindow: pick(random, [0, 8192, 128_000]),
    maxTokens: pick(random, [0, 1, 8192]),
    supportsVision: chance(0.5),
  };
  for (const key of ["supportsStreaming", "supportsToolCalls", "supportsSystemPrompt"]) {
    if (chance(0.5)) out[key] = chance(0.7);
  }
  return out;
}

function history(): Array<Record<string, unknown>> | undefined {
  if (chance(0.3)) return undefined;
  const out: Array<Record<string, unknown>> = [];
  for (let i = int(random, 0, 4); i > 0; i -= 1) {
    const message: Record<string, unknown> = { role: pick(random, ["user", "assistant"]) };
    if (chance(0.2)) message.submittedContent = text();
    message.content = text(6);
    out.push(message);
  }
  return out;
}

const baseRuntime = runtimeConfig.resolveRuntimeConfig(runtimeConfig.DEFAULT_RUNTIME_CONFIG);

function runtimePatch(): Record<string, unknown> {
  return {
    sandboxMode: pick(random, ["read-only", "workspace-write", "danger-full-access"]),
    approvalPolicy: pick(random, ["untrusted", "on-request", "never"]),
    networkAccess: chance(0.5),
    writableRoots: chance(0.7) ? [] : [pick(random, ["/tmp/a", "/workspace/out", "C:\\x"])],
    reasoningLevel: pick(random, ["low", "medium", "high", "xhigh", "minimal", ""]),
    planMode: chance(0.15),
  };
}

function withRuntime(request: Record<string, unknown>, patch: Record<string, unknown>) {
  const { sandboxMode, approvalPolicy, networkAccess, writableRoots, reasoningLevel, planMode } =
    patch;
  return {
    ...request,
    runtime: {
      ...baseRuntime,
      planMode,
      reasoningLevel,
      policy: { ...baseRuntime.policy, sandboxMode, approvalPolicy, networkAccess, writableRoots },
    },
  };
}

function setEnv(name: string, value: string | undefined) {
  if (value === undefined) delete process.env[name];
  else process.env[name] = value;
}

const HARNESS_ENV_KEYS = [
  "NODE_OPTIONS", "UBUME_DSH_MAX_RSS_BYTES", "DSH_HOME", "DSH_TELEMETRY_DISABLED", "DSH_PERMISSION_MODE",
  "UBUME_DSH_PERMISSION_PRESET", "UBUME_DSH_APPROVAL_POLICY", "UBUME_DSH_BASE_URL", "UBUME_DSH_API_KEY",
  "UBUME_DSH_MODEL", "UBUME_DSH_CONTEXT_WINDOW", "UBUME_DSH_MAX_TOKENS", "UBUME_DSH_STREAMING", "UBUME_DSH_TOOLS",
  "UBUME_DSH_VISION", "UBUME_DSH_REASONING_EFFORT",
];

const requests = [];
for (let index = 0; index < 600; index += 1) {
  const model = pick(random, MODELS);
  const request: Record<string, unknown> = {
    prompt: text(6),
    route: {
      providerId: "local",
      modelId: chance(0.9) ? model : "",
      backendKind: pick(random, ["local-openai-compatible", "local-openai-compatible", "anthropic-api-key"]),
    },
    workspaceRoot: pick(random, ["/workspace", "/other/workspace", "/workspace/日本"]),
  };
  if (chance(0.3)) (request.route as Record<string, unknown>).localBackend = pick(random, ["lm-studio", "unsloth"]);
  const local = localConfig(model);
  if (local) request.localConfig = local;
  const resolved = resolvedConfig();
  if (resolved) request.resolvedLocalAgentConfig = resolved;
  if (chance(0.3)) request.runIntent = pick(random, ["normal", "plan", "approved-execution"]);
  const conversation = history();
  if (conversation) request.conversationHistory = conversation;
  const patch = runtimePatch();
  const env = {
    UBUME_LOCAL_BASE_URL: chance(0.3) ? pick(random, URLS) : undefined,
    UBUME_LOCAL_API_KEY: chance(0.3) ? pick(random, ["env-key", ""]) : undefined,
    NODE_OPTIONS: chance(0.4) ? pick(random, ["", "  ", "--inspect", " --trace-warnings  "]) : undefined,
  };
  for (const [name, value] of Object.entries(env)) setEnv(name, value);
  const full = withRuntime(request, patch);
  const entry: Record<string, unknown> = {
    request,
    runtime: patch,
    env,
    sandbox: config.resolveHarnessSandboxMode(full),
    transcript: config.transcriptHash(full),
    describe: messages.describeLocalRoute(full),
  };
  try {
    const resolvedHarness = config.resolveHarnessConfig(full);
    entry.config = resolvedHarness;
    entry.fingerprint = config.routeFingerprint(resolvedHarness, full);
    const harnessEnv = config.buildHarnessEnv(full, resolvedHarness, "/dsh/home");
    entry.harnessEnv = Object.fromEntries(
      HARNESS_ENV_KEYS.filter((key) => harnessEnv[key] !== undefined).map((key) => [key, harnessEnv[key]]),
    );
  } catch (error) {
    entry.error = (error as Error).message;
  }
  const failures = [];
  for (const code of ["TIMEOUT", "timeout", 5, null, undefined, { code: "TIMEOUT" }, "BAD_REQUEST"]) {
    if (!chance(0.3)) continue;
    const message = text(3);
    failures.push({
      message,
      code: code === undefined ? "<undefined>" : code,
      text: messages.formatModelRequestFailure(message, code, full),
    });
  }
  entry.failures = failures;
  requests.push(entry);
}
for (const name of ["UBUME_LOCAL_BASE_URL", "UBUME_LOCAL_API_KEY", "NODE_OPTIONS"]) setEnv(name, undefined);

function jsonValue(depth: number): unknown {
  const roll = random();
  if (depth > 3 || roll < 0.35) {
    return pick(random, [
      null, true, false, 0, -1, 1.5, 0.1 + 0.2, 1e21, 1e-7, 123456789012, -0, 2 ** 53, text(), text(2), "😀\n\"",
    ]);
  }
  if (roll < 0.65) {
    const out = [];
    for (let i = int(random, 0, 4); i > 0; i -= 1) out.push(jsonValue(depth + 1));
    return out;
  }
  const out: Record<string, unknown> = {};
  for (let i = int(random, 0, 4); i > 0; i -= 1) {
    out[pick(random, ["a", "b", "10", "2", "-1", "01", "__proto__x", "é", "role", "content", text(1)])] =
      jsonValue(depth + 1);
  }
  return out;
}

const hashes = [];
for (let i = 0; i < 300; i += 1) {
  const value = jsonValue(0);
  hashes.push({ value, hash: config.hashJson(value) });
}

const endpoints = URLS.map((url) => ({ url, sanitized: config.sanitizedEndpoint(url) }));

const SALTS = ["00000000000000000000000000000000", "0123456789abcdef0123456789abcdef", "ffffffffffffffffffffffffffffffff"];
const SECRETS = ["", "test-api-key", "different-api-key", "ключ", "😀", "x".repeat(200)];
const fingerprints = [];
for (const salt of SALTS) {
  for (const secret of SECRETS) {
    fingerprints.push({ salt, secret, hash: scryptSync(secret, Buffer.from(salt, "hex"), 32).toString("hex") });
  }
}

const windows = [];
for (const value of [undefined, 0, -5, 1, 3, 4, 7, 2.9, 40_000, 131_072, 131_075, 1e12, Number.POSITIVE_INFINITY, Number.NaN]) {
  windows.push({
    value: value === undefined ? "<undefined>" : Number.isFinite(value) ? value : String(value),
    tokens: config.resolveDefaultMaxOutputTokens(value),
  });
}

const tokens = [];
for (const value of [0, -0.4, -5, 0.5, 1.5, 2.5, 999.5, 1234567.4, 1e21, 1.5e21, 123456789012345, 0.49999999999999994]) {
  tokens.push({ value, text: messages.formatTokens(value) });
}

const redactions = [];
for (let i = 0; i < 120; i += 1) {
  const secrets = [];
  for (let j = int(random, 0, 3); j > 0; j -= 1) secrets.push(pick(random, ["", "key", "test-key", "😀", "a", "$&", "$1", ".*", text(1)]));
  let stderr = "";
  for (let j = int(random, 0, 6); j > 0; j -= 1) stderr += chance(0.4) ? pick(random, secrets.length ? secrets : ["x"]) : pick(random, [" ", "\n", "  failed ", "\t", text(1)]);
  stderr = wellFormed(stderr);
  // An empty secret puts the marker between UTF-16 units, splitting astral characters into
  // unpaired surrogates no Rust string can hold, so such text has no astral characters.
  if (secrets.includes("")) stderr = stderr.replace(/[\u{10000}-\u{10ffff}]/gu, "");
  redactions.push({ stderr, secrets, text: messages.redactStderr(stderr, secrets) });
}

function contentValue(depth: number): unknown {
  const roll = random();
  if (depth > 3 || roll < 0.2) return pick(random, [null, "text", 5, true, {}, []]);
  const out = [];
  for (let i = int(random, 0, 4); i > 0; i -= 1) {
    const block: Record<string, unknown> = {};
    if (chance(0.8)) block.type = pick(random, ["text", "output_text", "reasoning", "image", 5, null]);
    if (chance(0.7)) block.text = pick(random, [text(2), 5, null, ""]);
    if (chance(0.3)) block.content = contentValue(depth + 1);
    out.push(chance(0.1) ? pick(random, ["bare", 3, null]) : block);
  }
  return out;
}
const contents = [];
for (let i = 0; i < 200; i += 1) {
  const value = contentValue(0);
  contents.push({ value, text: messages.textFromContent(value) });
}

writeGolden("core", "local_harness_config.json", {
  runtime: runtimeInfo(),
  requests,
  hashes,
  endpoints,
  fingerprints,
  windows,
  tokens,
  redactions,
  contents,
});

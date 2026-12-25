/**
 * Goldens for the parts of the Codex run package that start nothing:
 * - `codexCapabilities.ts`: help text to accepted flags;
 * - `codexAuth.ts`: labels, guidance, status messages, the run gate, probe interpretation and
 *   auth-failure recognition;
 * - `codexModelCapabilities.ts`: reading model pages, the fallback list, lookup, preference,
 *   reasoning reconciliation, the text listing and the cache's choices with replaced
 *   discovery;
 * - `codexLaunch.ts`: module paths and kinds, and launch preparation with replaced resolution
 *   and probes, including the debug description.
 */
import { int, isolate, load, pick, rng, writeGolden } from "../lib.ts";

isolate();
// Launch arguments fall back to the app's own folder for a workspace path holding a line
// break; a fixed folder keeps the golden machine-independent.
process.chdir("/");

const capabilitiesModule = await load("src/core/codex/codexCapabilities.ts");
const auth = await load("src/core/codex/codexAuth.ts");
const models = await load("src/core/models/codexModelCapabilities.ts");
const launch = await load("src/core/codex/codexLaunch.ts");
const runtimeConfig = await load("src/config/runtimeConfig.ts");

const random = rng(20261209);

// ─── Capabilities ────────────────────────────────────────────────────────────────────────

const HELP_LINES = [
  "Usage: codex exec [OPTIONS] [PROMPT]",
  "  -c, --config <key=value>",
  "  -C, --CONFIG <key=value>",
  "  -s, --sandbox <SANDBOX_MODE>",
  "  -a, --ask-for-approval <POLICY>",
  "      --full-auto",
  "      --full-auto-mode",
  "      --no-full-auto",
  "  -i, --image <FILE>",
  "      --images",
  "      --json",
  "      --experimental-json",
  "      --json-schema <FILE>",
  "      --skip-git-repo-check",
  "  -m, --model <MODEL>",
  "Commands:\n  resume  Resume a session",
  "\u001b[1m--sandbox\u001b[0m",
  "\u001b[31m-c\u001b[39m",
  "x--config",
  "--configx",
  "--config=1",
  "(--image)",
  "-i",
  "-ic",
  "\r\n",
  "\t--sandbox\t",
  "\u0000--json\u0007",
  "--ſandbox",
  "—sandbox",
  "",
];

function helpText(): string {
  const count = int(random, 0, 7);
  const lines: string[] = [];
  for (let index = 0; index < count; index += 1) lines.push(pick(random, HELP_LINES));
  return lines.join(pick(random, ["\n", "\r\n", " ", "\r"]));
}

const capabilityCases = [];
for (let index = 0; index < 1500; index += 1) {
  const exec = helpText();
  const top = helpText();
  const resume = random() < 0.2 ? "" : helpText();
  capabilityCases.push({
    exec,
    top,
    resume,
    output: capabilitiesModule.parseCodexCliCapabilities(exec, top, resume),
  });
}
writeGolden("core", "codex_run_capabilities.json", { cases: capabilityCases });

// ─── Auth ────────────────────────────────────────────────────────────────────────────────

const STATES = ["checking", "authenticated", "unauthenticated", "unknown"];
const SUMMARIES = ["", "[login status --json] exit:0 - Logged in", "x | y", "Résumé 👩🏽‍💻"];
const ACTIONS = ["None", "Run `codex login` and retry.", ""];
const statusMessages = [];
for (const state of STATES) {
  for (const rawSummary of SUMMARIES) {
    for (const recommendedAction of ACTIONS) {
      const result = { state, checkedAt: 1, rawSummary, recommendedAction };
      statusMessages.push({ result, output: auth.getAuthStatusMessage(result) });
    }
  }
}
const gates = [];
for (const state of STATES) {
  for (const warnOnUnknown of [undefined, true, false]) {
    gates.push({
      state,
      warnOnUnknown: warnOnUnknown ?? null,
      output: auth.getRunGateDecision(state, warnOnUnknown === undefined ? {} : { warnOnUnknown }),
    });
  }
}

const STDOUTS = [
  "",
  "   ",
  "Logged in using ChatGPT",
  "Not logged in",
  "NOT LOGGED IN",
  "You are not signed in.",
  "Please log in first",
  "Session expired; run `codex login`",
  '{"authenticated":true}',
  '{"authenticated":false}',
  '{"is_authenticated":"yes","logged_in":false}',
  '{"signed_in":true,"authenticated":false}',
  '{"status":"Unauthenticated"}',
  '{"status":"SIGNED_OUT"}',
  '{"status":"authorized"}',
  '{"status":"Authenticated via API key"}',
  '{"status":"nope"}',
  '{"status":42}',
  '  {"logged_in": true}  ',
  "{not json}",
  "{}",
  "[true]",
  '{"authenticated":null,"logged_in":true}',
  "token expired at 10:00",
  "İnvalid",
  "unauthenticated",
];
const STDERRS = [
  "",
  "error: login required",
  "Authentication Required",
  "no active session found",
  "warning: something else",
  "Sign In Required",
  "PLEASE LOGIN",
];
const inferCases = [];
for (const exitCode of [null, 0, 1, 2]) {
  for (const stdout of STDOUTS) {
    for (const stderr of pick(random, [STDERRS, STDERRS.slice(0, 3)])) {
      inferCases.push({
        exitCode,
        stdout,
        stderr,
        output: auth.inferAuthStateFromProbe(exitCode, stdout, stderr),
      });
    }
  }
}

const FAILURE_FRAGMENTS = [
  "HTTP 401",
  "http/1.1 403",
  "status: 401",
  "status code 403",
  "error=401",
  "Error -- 403",
  "error----401",
  "code 4010",
  "401 Unauthorized",
  "403   forbidden",
  "403 Forbiddenness",
  "unauthorized (401)",
  "Forbidden 403",
  "forbidden(403",
  "line 401",
  "took 403ms",
  "id 401",
  "invalid token",
  "Invalid Grant",
  "not logged in",
  "LOGIN REQUIRED",
  "run codex login",
  "nothing to see",
  "",
  "ok",
  "_http 401",
  "xhttp 401",
  "statuſ 401",
  "ünauthorized 401",
];
const failureCases = [];
for (let index = 0; index < 600; index += 1) {
  const count = int(random, 1, 3);
  const parts: string[] = [];
  for (let part = 0; part < count; part += 1) parts.push(pick(random, FAILURE_FRAGMENTS));
  const message = parts.join(pick(random, [" ", "\n", ": ", ""]));
  failureCases.push({ message, output: auth.isLikelyAuthFailure(message) });
}
for (const message of FAILURE_FRAGMENTS) {
  failureCases.push({ message, output: auth.isLikelyAuthFailure(message) });
}

writeGolden("core", "codex_run_auth.json", {
  labels: STATES.map((state) => ({ state, label: auth.getAuthStateLabel(state) })),
  login: auth.getLoginGuidance(),
  logout: auth.getLogoutGuidance(),
  statusMessages,
  gates,
  infer: inferCases,
  failures: failureCases,
});

// ─── Model capabilities ──────────────────────────────────────────────────────────────────

const REASONING = [
  "low",
  " medium ",
  "",
  "   ",
  42,
  null,
  { reasoningEffort: "high", description: "Deep" },
  { reasoning_effort: "xhigh", description: "  " },
  { id: "minimal" },
  { reasoningEffort: null, id: "none" },
  { reasoningEffort: "", id: "fallback" },
  { reasoningEffort: 3, id: "x" },
  { description: "missing id" },
  [],
];
const IDS = ["gpt-5.4", "GPT-5.4", "gpt-5.1-codex-mini", " gpt-5.2 ", "", "   ", null, 7, "o3", "Ünïcode-1"];

function pickMaybe<T>(items: readonly T[]): T | undefined {
  return random() < 0.25 ? undefined : pick(random, items);
}

function rawModel(): unknown {
  if (random() < 0.05) return pick(random, [null, "gpt-5.4", 3, []]);
  const model: Record<string, unknown> = {};
  const set = (key: string, value: unknown) => {
    if (value !== undefined) model[key] = value;
  };
  set("id", pickMaybe(IDS));
  set("model", pickMaybe(IDS));
  set("displayName", pickMaybe(["GPT 5.4", "", "  Mini  ", null, 4]));
  set("display_name", pickMaybe(["snake label", null]));
  set("description", pickMaybe(["Frontier model", "  ", null, 1]));
  set("hidden", pickMaybe([true, false, "true", null]));
  set("isDefault", pickMaybe([true, false, null, 1]));
  set("is_default", pickMaybe([true, false]));
  set("defaultReasoningEffort", pickMaybe(["medium", " high ", "", null, 2]));
  set("default_reasoning_effort", pickMaybe(["low", null]));
  if (random() < 0.7) {
    const levels = [];
    for (let index = int(random, 0, 4); index > 0; index -= 1) levels.push(pick(random, REASONING));
    set(random() < 0.7 ? "supportedReasoningEfforts" : "supported_reasoning_efforts", levels);
  } else if (random() < 0.3) {
    set("supportedReasoningEfforts", pick(random, [null, "low", { low: true }]));
    set("supported_reasoning_efforts", pick(random, [["high"], null]));
  }
  return model;
}

function page(): Record<string, unknown> {
  if (random() < 0.05) return {};
  const data =
    random() < 0.1
      ? pick(random, [null, "x", { id: "a" }])
      : Array.from({ length: int(random, 0, 5) }, () => rawModel());
  return { data };
}

function errorOf(callback: () => unknown): { ok: unknown } | { error: string } {
  try {
    return { ok: callback() };
  } catch (error) {
    return { error: (error as Error).message };
  }
}

const normalizeCases = [];
for (let index = 0; index < 500; index += 1) {
  const responses = Array.from({ length: int(random, 1, 3) }, () => page());
  const executable = pick(random, [null, "codex", "C:/tools/codex.cmd"]);
  const output = errorOf(() =>
    models.normalizeCodexModelListResponses(responses, { discoveredAt: 123, executable }),
  );
  const extra: Record<string, unknown> = {};
  if ("ok" in output) {
    const capabilities = output.ok as { models: { model: string; id: string }[] };
    const names = [
      ...capabilities.models.map((model) => model.model),
      ...capabilities.models.map((model) => model.id.toUpperCase()),
      "missing-model",
      "",
    ];
    extra.lookups = names.map((name) => ({
      name,
      found: models.findModelCapability(capabilities, name)?.id ?? null,
      preferred: models.getPreferredModelFromCapabilities(capabilities, name),
      reasoning: ["low", "medium", "high", "xhigh", "", "none"].map((level) =>
        models.normalizeReasoningForModelCapabilities(name, level, capabilities),
      ),
      list: models.formatModelCapabilitiesList(capabilities, name),
    }));
  }
  normalizeCases.push({ responses, executable, output, ...extra });
}

const fallbacks = [null, "offline", ""].map((error) => ({
  error,
  output: models.createFallbackModelCapabilities(error === null ? null : new Error(error), {
    discoveredAt: 456,
    executable: error === null ? null : "codex.cmd",
  }),
}));

const fallbackCapabilities = models.createFallbackModelCapabilities(null, { discoveredAt: 1 });
const fallbackLists = ["gpt-5.4", "missing", "gpt-5.2"].map((model) => ({
  model,
  list: models.formatModelCapabilitiesList(fallbackCapabilities, model),
  preferred: models.getPreferredModelFromCapabilities(fallbackCapabilities, model),
  reasoning: models.normalizeReasoningForModelCapabilities(model, "high", fallbackCapabilities),
}));
const erroredList = models.formatModelCapabilitiesList(
  models.createFallbackModelCapabilities(new Error("app-server exited"), { discoveredAt: 1 }),
  "gpt-5.4",
);
const emptyList = models.formatModelCapabilitiesList(
  { status: "ready", source: "runtime", models: [], discoveredAt: 1, executable: null, error: null },
  "gpt-5.4",
);

const ONE_MODEL = (id: string) => ({
  data: [{ id, model: id, displayName: id.toUpperCase(), supportedReasoningEfforts: ["low"] }],
});

/** The cache's choices: which lookups discover, and what each returns. */
async function cacheSequence() {
  const steps = [];
  models.clearCodexModelCapabilityCache();
  let calls = 0;
  const live = async (options: { now?: () => number }) => {
    calls += 1;
    return models.normalizeCodexModelListResponses([ONE_MODEL(`model-${calls}`)], {
      discoveredAt: options.now?.() ?? 0,
      executable: "codex",
    });
  };
  const failing = async () => {
    calls += 1;
    throw new Error(`discovery ${calls} failed`);
  };
  const seeded = models.normalizeCodexModelListResponses([ONE_MODEL("seeded")], {
    discoveredAt: 5,
    executable: null,
  });
  const plan = [
    { now: 100, discover: "live" },
    { now: 200, discover: "live" },
    { now: 1099, discover: "live" },
    { now: 1100, discover: "live" },
    { now: 1200, discover: "live", forceRefresh: true },
    { now: 1300, discover: "failing", forceRefresh: true, seed: "none" },
    { now: 1400, discover: "live" },
    { now: 1500, discover: "failing", forceRefresh: true, seed: "seeded" },
    { now: 1600, discover: "live" },
    { now: 1700, discover: "live", includeHidden: true },
    { now: 1800, discover: "live", executable: "other-codex" },
    { now: 1900, discover: "live", cwd: "/elsewhere" },
    { now: 2000, discover: "live", resolveFails: true, seed: "none" },
    { now: 2100, discover: "live", resolveFails: true, seed: "seeded" },
  ];
  for (const step of plan) {
    const before = calls;
    const result = await models.getCodexModelCapabilities({
      executable: step.resolveFails ? undefined : (step.executable ?? "codex"),
      resolveExecutable: async () => {
        throw new Error("Codex executable not found");
      },
      cwd: step.cwd ?? "/work",
      includeHidden: step.includeHidden,
      forceRefresh: step.forceRefresh,
      ttlMs: 1000,
      now: () => step.now,
      discover: step.discover === "live" ? live : failing,
      seed: () => (step.seed === "seeded" ? seeded : null),
      persist: () => {},
    });
    steps.push({
      step: { ...step },
      discovered: calls > before,
      verified: models.isVerifiedCodexModelCapabilities(result),
      result,
    });
  }
  models.clearCodexModelCapabilityCache();
  return steps;
}

writeGolden("core", "codex_run_models.json", {
  normalize: normalizeCases,
  fallbacks,
  fallbackLists,
  erroredList,
  emptyList,
  cache: await cacheSequence(),
});

// ─── Launch ──────────────────────────────────────────────────────────────────────────────

const MODULE_URLS = [
  "file:///C:/project/src/core/providers/codexSubprocess.ts",
  "file:///c:/Users/me/AppData/npm/node_modules/ubume/dist/index.js",
  "file:///D:/a b/build/x.js",
  "file:///C:/line\nbreak/src/x.ts",
  "file:///C:/",
  "file:///C:",
  "file:///home/me/ubume/src/core/providers/codexSubprocess.ts",
  "file:///usr/lib/node_modules/ubume/dist/cli.js",
  "file:///opt/ubume/OUT/main.js",
  "file:///opt/ubume/Lib/main.js",
  "file:///opt/ubume/library/main.js",
  "file:///tmp/a%20b/c%C3%A9.ts",
  "file://localhost/home/me/src/a.ts",
  "file://LOCALHOST/home/me/a.ts",
  "file://server/share/a.ts",
  "file:///a%2Fb.ts",
  "file:///a%2fb.ts",
  "file:///a%5Cb.ts",
  "file:///bad%zzescape.ts",
  "file:///trailing%",
  "file:relative/src/a.ts",
  "file:/single/slash/src/a.ts",
  "file:///home/me/x.ts?query=1#hash",
  "FILE:///upper/src/a.ts",
  "bun:main",
  "/abs/src/a.ts",
  "C:\\project\\dist\\a.js",
  "",
  "src",
  "/src/",
  "\\SRC\\",
  "/dist",
  "/sources/",
];

const moduleCases = MODULE_URLS.map((url) =>
  // The path is only observable through a prepared launch.
  launch
    .prepareCodexExecLaunch(
      {
        runtime: runtimeConfig.resolveRuntimeConfig(runtimeConfig.normalizeRuntimeConfig({})),
        cwd: "/repo",
      },
      url,
      { resolveExecutable: async () => "codex" },
    )
    .then(
      (result: { responsibleModulePath: string; responsibleModuleKind: string }) => ({
        url,
        path: result.responsibleModulePath,
        kind: result.responsibleModuleKind,
      }),
      (error: NodeJS.ErrnoException) => ({
        url,
        error: { code: error.code ?? null, message: error.message },
      }),
    ),
);

const RUNTIMES = [
  {},
  { model: "gpt-5.4", reasoningLevel: "medium", policy: { approvalPolicy: "on-request", sandboxMode: "workspace-write" } },
  { model: "gpt-5.4-mini", reasoningLevel: "low", policy: { approvalPolicy: "never", sandboxMode: "danger-full-access" } },
  { model: "o3", mode: "read-only", policy: { approvalPolicy: "untrusted", sandboxMode: "read-only", networkAccess: true } },
  { model: "gpt-5.4", mode: "full-auto", planMode: true, policy: { approvalPolicy: "on-failure", writableRoots: ["/extra"] } },
].map((patch) => runtimeConfig.resolveRuntimeConfig(runtimeConfig.normalizeRuntimeConfig(patch)));

const CAPABILITIES = [
  { askForApproval: false, sandbox: true, config: true, fullAuto: true },
  { askForApproval: false, sandbox: false, config: true, fullAuto: false },
  { askForApproval: true, sandbox: true, config: false, fullAuto: false },
  { askForApproval: false, sandbox: false, config: false, fullAuto: false },
  {
    askForApproval: false,
    sandbox: true,
    config: true,
    fullAuto: false,
    image: true,
    resume: { jsonFlag: "--json", image: true, skipGit: true },
  },
  {
    askForApproval: true,
    sandbox: true,
    config: true,
    fullAuto: true,
    image: false,
    resume: { jsonFlag: "--experimental-json", image: false, skipGit: false },
  },
];

const ENVIRONMENTS = [
  {},
  { UBUME_DEBUG_CODEX_LAUNCH: "1" },
  {
    UBUME_DEBUG_CODEX_LAUNCH: "1",
    UBUME_LAUNCH_KIND: "global-install",
    UBUME_PACKAGE_ROOT: "/usr/lib/node_modules/ubume",
    UBUME_LAUNCHER_SCRIPT: "/usr/lib/node_modules/ubume/bin/ubume.js",
  },
  { UBUME_DEBUG_CODEX_LAUNCH: "true", UBUME_LAUNCH_KIND: "" },
];
const ENV_KEYS = ["UBUME_DEBUG_CODEX_LAUNCH", "UBUME_LAUNCH_KIND", "UBUME_PACKAGE_ROOT", "UBUME_LAUNCHER_SCRIPT"];

const launchCases = [];
for (let index = 0; index < 400; index += 1) {
  const runtime = pick(random, RUNTIMES);
  const capabilityIndex = int(random, 0, CAPABILITIES.length - 1);
  const env = pick(random, ENVIRONMENTS);
  const options = {
    cwd: pick(random, ["/repo", "C:/repo", "/a\nb"]),
    structuredOutput: pick(random, [undefined, true, false]),
    probeCapabilities: pick(random, [undefined, true, false]),
    nativeSessionId: pick(random, [undefined, "", "0199a213-81c0-7800-8aa1-bbab2a035a53"]),
    codexCommandPath: pick(random, [undefined, null, "/configured/codex"]),
    imageAttachments: pick(random, [undefined, [], [{ path: "/img/a.png", mediaType: "image/png", name: "a.png", bytes: 1024 }]]),
  };
  const probe = pick(random, ["ok", "fails"]);
  const resolve = pick(random, ["ok", "ok", "ok", "fails"]);
  const moduleUrl = pick(random, MODULE_URLS.slice(0, 12));
  for (const key of ENV_KEYS) delete process.env[key];
  Object.assign(process.env, env);
  const diagnostics: string[] = [];
  let probes = 0;
  const resolved: unknown[] = [];
  let output: unknown;
  try {
    output = await launch.prepareCodexExecLaunch({ runtime, ...options }, moduleUrl, {
      resolveExecutable: async (request: unknown) => {
        resolved.push(request);
        if (resolve === "fails") {
          throw Object.assign(new Error("spawn codex ENOENT"), { code: "ENOENT" });
        }
        return "C:/tools/codex.cmd";
      },
      getCapabilities: async () => {
        probes += 1;
        if (probe === "fails") throw new Error("help probe failed");
        return CAPABILITIES[capabilityIndex];
      },
      diagnosticsLogger: (message: string) => diagnostics.push(message),
    });
  } catch (error) {
    const errno = error as NodeJS.ErrnoException;
    output = { thrown: { code: errno.code ?? null, message: errno.message } };
  }
  launchCases.push({
    runtime,
    options: JSON.parse(JSON.stringify(options)),
    capabilityIndex,
    probe,
    resolve,
    moduleUrl,
    env,
    output,
    diagnostics,
    probes,
    resolved,
  });
}
for (const key of ENV_KEYS) delete process.env[key];

writeGolden("core", "codex_run_launch.json", {
  modules: await Promise.all(moduleCases),
  capabilities: CAPABILITIES,
  cases: launchCases,
});

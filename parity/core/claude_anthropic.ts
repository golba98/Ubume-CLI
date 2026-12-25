/**
 * Goldens for the Anthropic runtime: its pure helpers, route validation with a scripted
 * command runner (and what validation then makes of models, arguments and backends), and
 * whole Claude Code runs through a scripted runner, recording every command spec and every
 * event in order.
 *
 * Validation scenarios answer the runner's calls with rules (first match by executable and
 * leading arguments; `where.exe` only matches a rule that names it). Run scenarios answer
 * attempt `n` with the `n`th scripted result (the last one repeats). Requests are recorded
 * as overrides of one base request; `<root>` stands for the temporary folder.
 */
import { setSystemTime } from "bun:test";
import { createHash } from "node:crypto";
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const root = isolate();
// `where.exe` is asked from the temporary folder, which must not be this machine's.
process.env.TMPDIR = `${root}/tmp`;
const NOW = 1_765_543_210_000;
setSystemTime(new Date(NOW));
const anthropic = await load("src/core/providerRuntime/anthropic.ts");
const config = await load("src/config/runtimeConfig.ts");

const random = rng(20261214);
const chance = (probability: number) => random() < probability;
const mask = (data: unknown): unknown =>
  data === undefined ? null : JSON.parse(JSON.stringify(data).replaceAll(root, "<root>"));
const project = join(root, "project");
const empty = join(root, "empty-path");
mkdirSync(project, { recursive: true });
mkdirSync(empty, { recursive: true });
process.env.PATH = empty;
delete process.env.ANTHROPIC_API_KEY;
delete process.env.CLAUDE_EXECUTABLE;
delete process.env.ANTHROPIC_BASE_URL;
delete process.env.CLAUDE_CODE_EFFORT_LEVEL;

// ── Pure helpers ─────────────────────────────────────────────────────────────────────────
const efforts = [null, "", "low", "medium", "high", "xhigh", "max", "ultra", " high "].map((reasoning) => ({
  reasoning,
  effort: anthropic.mapReasoningToEffort(reasoning),
}));
const ARGS = ["-p", "--print", "--verbose", "--output-format", "stream-json", "text", "--output-format=stream-json", "--model", "haiku", "Hi", "-pv", "--input-format", ""];
const verbose: unknown[] = [];
for (let index = 0; index < 400; index++) {
  const args = Array.from({ length: int(random, 0, 7) }, () => pick(random, ARGS));
  verbose.push({ args, result: anthropic.ensureClaudeStreamJsonVerbose(args) });
}
const timeouts = [undefined, null, Number.NaN, Infinity, -Infinity, 0, -1, 1, 1.5, 150, 45000, 2_147_483_647, 2_147_483_648, "100"].map((apiTimeoutMs) => ({
  apiTimeoutMs: apiTimeoutMs === undefined ? "absent" : Number.isFinite(apiTimeoutMs as number) || typeof apiTimeoutMs !== "number" ? apiTimeoutMs : String(apiTimeoutMs),
  result: anthropic.anthropicApiTimeoutMs(apiTimeoutMs === undefined ? undefined : { apiTimeoutMs }),
}));
const noConfigTimeout = anthropic.anthropicApiTimeoutMs();

// ── Requests ─────────────────────────────────────────────────────────────────────────────
const VERIFIED = ["sonnet", "opus", "claude-sonnet-4-20250514"].map((id) => ({
  id,
  modelId: id,
  label: id,
  description: null,
  source: "discovered",
  defaultReasoningLevel: id === "opus" ? "xhigh" : "high",
  supportedReasoningLevels: ["low", "medium", "high", "xhigh", "max"].map((level) => ({ id: level, label: level, description: null })),
}));

function historyHash(history: { role: string; content: string }[]): string {
  return createHash("sha256").update(JSON.stringify(history.map(({ role, content }) => ({ role, content })))).digest("hex");
}

type Overrides = Record<string, unknown>;
function request(overrides: Overrides) {
  const { mode, ...rest } = overrides as Overrides & { mode?: string };
  return {
    prompt: "Say hi.",
    route: { providerId: "anthropic", modelId: "claude-sonnet-4-20250514", backendKind: "anthropic-api-key", reasoning: "high" },
    runtime: config.resolveRuntimeConfig(config.normalizeRuntimeConfig(mode ? { mode } : {})),
    workspaceRoot: project,
    projectInstructions: { path: "AGENTS.md", content: "Be brief." },
    ...rest,
  };
}

const MODELS = ["sonnet", "opus", "haiku", "fable", "claude-sonnet-4-20250514", "claude-opus-4-8", "claude-sonnet-4-6", "custom-model", ""];
const REASONING = [undefined, "low", "medium", "high", "xhigh", "max", "ultra"];
const HISTORY = [
  { role: "user", content: "First question" },
  { role: "assistant", content: "First answer" },
];
function randomOverrides(): Overrides {
  const modelId = pick(random, MODELS);
  const overrides: Overrides = {
    route: { providerId: "anthropic", modelId, backendKind: pick(random, ["claude-code-auth", "anthropic-api-key"]), ...(chance(0.85) ? { reasoning: pick(random, REASONING) ?? null } : {}) },
    prompt: pick(random, ["Hi", "Sensitive prompt body", "-p looks like a flag", "multi\nline", ""]),
  };
  if (chance(0.4)) overrides.mode = pick(random, ["suggest", "auto-edit", "full-auto"]);
  if (chance(0.2)) overrides.runIntent = pick(random, ["plan", "approved-execution", "normal"]);
  if (chance(0.25)) overrides.approvalSurface = pick(random, ["interactive", "none"]);
  if (chance(0.15)) overrides.modelDescriptor = { ...pick(random, VERIFIED), ...(chance(0.3) ? { supportedReasoningLevels: [], reasoningControl: { kind: "unsupported" } } : {}) };
  if (chance(0.2)) overrides.projectInstructions = null;
  if (chance(0.15)) {
    overrides.conversationHistory = HISTORY;
    if (chance(0.7))
      overrides.nativeSessions = [{ source: "claude", sessionId: pick(random, ["sess-1", "bad id"]), modelId: chance(0.8) ? modelId : "other", throughMessageCount: 2, transcriptHash: historyHash(HISTORY) }];
  }
  if (chance(0.1)) overrides.claudeCommandPath = "claude-from-request";
  if (chance(0.15)) overrides.providerConfig = pick(random, [{ apiKey: "configured" }, { apiKey: "" }, { baseUrl: "http://x" }]);
  return overrides;
}

function argsFor(build: (request: unknown) => string[], req: unknown) {
  try {
    return { args: build(req) };
  } catch (error) {
    return { error: (error as Error).message };
  }
}

function describe(overrides: Overrides) {
  const req = request(overrides);
  return {
    overrides,
    streaming: argsFor(anthropic.buildClaudeCodeArgs, req),
    plain: argsFor(anthropic.buildClaudeCodePlainTextArgs, req),
    stdinPrompt: anthropic.buildClaudeStdinPrompt(req),
    hostApprovals: anthropic.claudeUsesHostApprovals(req),
    permission: anthropic.claudePermissionModeFor(req),
    backends: ["claude-code-auth", "anthropic-api-key", "unavailable"].map((kind) =>
      anthropic.resolveAnthropicExecutionBackend({ backendKind: kind }, (overrides.providerConfig as object | undefined) ?? undefined),
    ),
  };
}

// ── Validation ───────────────────────────────────────────────────────────────────────────
type Result = Record<string, unknown>;
type Rule = { exe?: string; args?: string[]; result: Result };
const commandResult = (overrides: Result): Result => ({ status: "completed", exitCode: 0, signal: null, stdout: "", stderr: "", startedAt: 0, endedAt: 0, durationMs: 0, userMessage: "Command completed.", ...overrides });
const ok = (stdout: string) => commandResult({ stdout });
const loggedIn = (extra: Result = {}) => ok(JSON.stringify({ loggedIn: true, ...extra }));

interface Validation {
  name: string;
  rules: Rule[];
  fallback: Result;
  env?: Record<string, string>;
  timeoutMs?: number;
  configuredPath?: string;
}
const HELP_FULL = '  --effort <level>  (low, medium, high, xhigh, max)\n  --permission-mode <mode>  (choices: "acceptEdits", "auto", "default", "plan")\n  --permission-prompts <t>\n  --input-format <f>\n  --permission-prompt-tool <tool>';
const MODEL_LIST = JSON.stringify({ models: [
  { value: "claude-sonnet-4-6", label: "Sonnet 4.6", family: "sonnet", canonicalId: "claude-sonnet-4-6", effortLevels: ["low", "medium", "high", "max"], defaultEffort: "high" },
  { value: "claude-opus-4-8", label: "Opus 4.8", family: "opus", canonicalId: "claude-opus-4-8", effortLevels: ["low", "medium", "high", "xhigh", "max"], defaultEffort: "xhigh" },
  { value: "claude-haiku-4-5", label: "Haiku 4.5", family: "haiku", canonicalId: "claude-haiku-4-5", effortLevels: ["low", "medium", "high"], defaultEffort: "medium" },
] });
const validations: Validation[] = [
  { name: "where.exe exe path is used for auth", rules: [{ exe: "where.exe", result: ok("C:\\Users\\Example\\.local\\bin\\claude.exe\n") }, { args: ["auth"], result: loggedIn({ authMethod: "claude.ai" }) }], fallback: ok("") },
  { name: "where.exe cmd path", rules: [{ exe: "where.exe", result: ok("C:\\npm\\node_modules\\.bin\\claude.cmd\n") }], fallback: loggedIn() },
  { name: "CLAUDE_EXECUTABLE missing absolute path", rules: [], fallback: ok(""), env: { CLAUDE_EXECUTABLE: "/nonexistent/claude" } },
  { name: "CLAUDE_EXECUTABLE bare name", rules: [{ args: ["auth"], result: loggedIn() }], fallback: ok(""), env: { CLAUDE_EXECUTABLE: "my-claude" } },
  { name: "where.exe fails", rules: [{ exe: "where.exe", result: commandResult({ status: "failed", exitCode: 1 }) }], fallback: loggedIn() },
  { name: "signed in with every auth field", rules: [{ exe: "where.exe", result: ok("C:\\bin\\claude.exe\n") }, { args: ["auth"], result: loggedIn({ authMethod: "claude.ai", apiProvider: "firstParty", subscriptionType: "pro" }) }], fallback: ok("") },
  { name: "signed out", rules: [{ args: ["auth"], result: ok(JSON.stringify({ loggedIn: false })) }], fallback: ok("") },
  { name: "auth output is not JSON", rules: [{ args: ["auth"], result: ok("authenticated\n") }], fallback: ok("") },
  { name: "Claude Code preferred over an API key", rules: [{ args: ["auth"], result: loggedIn() }], fallback: ok(""), env: { ANTHROPIC_API_KEY: "anthropic-key" } },
  { name: "auth fails with an API key", rules: [{ args: ["auth"], result: commandResult({ status: "failed", exitCode: 1 }) }], fallback: ok(""), env: { ANTHROPIC_API_KEY: "anthropic-key" } },
  { name: "auth fails without an API key", rules: [{ args: ["auth"], result: commandResult({ status: "failed", exitCode: 1 }) }], fallback: ok("") },
  { name: "command not found", rules: [], fallback: commandResult({ status: "spawn_error", exitCode: null, errorCode: "ENOENT" }) },
  { name: "auth times out", rules: [{ args: ["auth"], result: commandResult({ status: "timeout", exitCode: null }) }], fallback: ok("") },
  { name: "auth canceled", rules: [{ args: ["auth"], result: commandResult({ status: "canceled", exitCode: null }) }], fallback: ok(""), env: { ANTHROPIC_API_KEY: "k" } },
  { name: "model list and full help", rules: [{ args: ["auth"], result: loggedIn() }, { args: ["--help"], result: ok(HELP_FULL) }, { args: ["model", "list", "--json"], result: ok(MODEL_LIST) }], fallback: commandResult({ exitCode: 1 }) },
  { name: "help without host approvals", rules: [{ args: ["auth"], result: loggedIn() }, { args: ["--help"], result: ok('  --effort <level> (low, high)\n  --permission-mode <m> (choices: "default", "plan")\n  --permission-prompts <t>') }, { args: ["model", "list", "--json"], result: ok(JSON.stringify(["opus", "claude-sonnet-4-6"])) }], fallback: commandResult({ exitCode: 1 }) },
  { name: "custom timeout and configured path", rules: [{ args: ["auth"], result: loggedIn() }], fallback: ok(""), timeoutMs: 2500, configuredPath: "custom-claude" },
  { name: "auth stderr only", rules: [{ args: ["auth"], result: commandResult({ status: "failed", exitCode: 2, stderr: "boom", userMessage: "Command failed." }) }], fallback: ok("") },
];
for (let index = 0; index < 40; index++) {
  const authRoll = random();
  const rules: Rule[] = [
    { args: ["auth"], result: authRoll < 0.5 ? loggedIn(chance(0.5) ? { authMethod: "claude.ai" } : {}) : authRoll < 0.7 ? ok(JSON.stringify({ loggedIn: false })) : authRoll < 0.85 ? commandResult({ status: "failed", exitCode: 1 }) : ok("nope") },
  ];
  if (chance(0.6)) rules.push({ args: ["--help"], result: ok(pick(random, [HELP_FULL, "Usage: claude", "  --effort <level> (low, medium, high)"])) });
  if (chance(0.6)) rules.push({ args: ["model", "list", "--json"], result: ok(pick(random, [MODEL_LIST, JSON.stringify(["sonnet", "opus"]), "{bad"])) });
  validations.push({ name: `random ${index}`, rules, fallback: commandResult({ exitCode: 1 }), ...(chance(0.3) ? { env: { ANTHROPIC_API_KEY: "k" } } : {}) });
}

const DESCRIBED = [
  { route: { providerId: "anthropic", modelId: "claude-sonnet-4-20250514", backendKind: "claude-code-auth", reasoning: "high" }, prompt: "Hello world" },
  ...["low", "medium", "high", "xhigh", "max"].map((reasoning) => ({ route: { providerId: "anthropic", modelId: reasoning === "xhigh" ? "opus" : "sonnet", backendKind: "claude-code-auth", reasoning }, prompt: `Hello ${reasoning}` })),
  { route: { providerId: "anthropic", modelId: "claude-sonnet-4-20250514", backendKind: "claude-code-auth" } },
  { route: { providerId: "anthropic", modelId: "claude-opus-4-8", backendKind: "claude-code-auth", reasoning: "xhigh" }, approvalSurface: "interactive" },
  { route: { providerId: "anthropic", modelId: "claude-haiku-4-5", backendKind: "claude-code-auth", reasoning: "max" }, approvalSurface: "none", mode: "suggest" },
  { route: { providerId: "anthropic", modelId: "opus", backendKind: "claude-code-auth" }, runIntent: "plan", approvalSurface: "interactive" },
  { route: { providerId: "anthropic", modelId: "sonnet", backendKind: "claude-code-auth" }, mode: "auto-edit" },
];

function withEnv<T>(env: Record<string, string> | undefined, callback: () => T): T {
  for (const key of ["ANTHROPIC_API_KEY", "CLAUDE_EXECUTABLE"]) delete process.env[key];
  for (const [key, value] of Object.entries(env ?? {})) process.env[key] = value;
  return callback();
}

const validationRuns: unknown[] = [];
for (const scenario of validations) {
  anthropic.resetAnthropicRouteValidationCacheForTests();
  const calls: unknown[] = [];
  const runCommandImpl = (spec: { executable: string; args: string[]; cwd: string; timeoutMs?: number }) => {
    calls.push({ executable: spec.executable, args: spec.args, cwd: spec.cwd, timeoutMs: spec.timeoutMs ?? null });
    const rule = scenario.rules.find((item) => {
      if (item.exe !== undefined && item.exe !== spec.executable) return false;
      if (item.exe === undefined && spec.executable === "where.exe") return false;
      return (item.args ?? []).every((arg, index) => spec.args[index] === arg);
    });
    return { child: null, result: Promise.resolve(rule ? rule.result : scenario.fallback), cancel: () => undefined };
  };
  const output = await withEnv(scenario.env, async () => {
    const validation = await anthropic.validateAnthropicRoute({
      cwd: project,
      runCommandImpl,
      ...(scenario.timeoutMs ? { timeoutMs: scenario.timeoutMs } : {}),
      ...(scenario.configuredPath ? { configuredPath: scenario.configuredPath } : {}),
    });
    const models = anthropic.anthropicRuntime.discoverModels();
    const configured = anthropic.anthropicRuntime.isConfigured?.() ?? null;
    const described = [...DESCRIBED, ...Array.from({ length: 6 }, randomOverrides)].map(describe);
    return { validation, models, configured, described };
  });
  validationRuns.push(mask({ scenario, calls, ...output }));
}

// ── Runs ─────────────────────────────────────────────────────────────────────────────────
interface RunScenario {
  name: string;
  overrides: Overrides;
  /** Models the runtime starts from; absent: the fallback aliases. */
  models?: unknown[];
  attempts: Result[];
  env?: Record<string, string>;
  executable?: string | null;
}
const failed = (stderr: string, exitCode = 1, userMessage = stderr) => commandResult({ status: "failed", exitCode, stderr, userMessage });
const stream = (...records: unknown[]) => records.map((record) => (typeof record === "string" ? record : JSON.stringify(record))).join("\n");
const textDelta = (text: string) => ({ type: "stream_event", event: { type: "content_block_delta", index: 0, delta: { type: "text_delta", text } } });
const resultRecord = (result: string, extra: Result = {}) => ({ type: "result", subtype: "success", is_error: false, result, session_id: "sess-new", ...extra });
const claudeRoute = (modelId: string, reasoning?: string) => ({ providerId: "anthropic", modelId, backendKind: "claude-code-auth", ...(reasoning ? { reasoning } : {}) });
const runScenarios: RunScenario[] = [
  { name: "verbose error falls back once to plain text", overrides: { route: claudeRoute("haiku"), prompt: "Hi" }, attempts: [failed("Error: When using --print, --output-format=stream-json requires --verbose"), ok("Hi from Claude.\n")] },
  { name: "rejected max effort fails once without downgrading", models: VERIFIED, overrides: { route: claudeRoute("opus", "max") }, attempts: [failed("Invalid effort max", 2)] },
  { name: "invalid medium effort", models: [{ ...VERIFIED[0], id: "haiku", modelId: "haiku" }], overrides: { route: claudeRoute("haiku", "medium") }, attempts: [failed("Invalid effort medium for selected model.", 2)] },
  { name: "non-retryable argument error redacts the prompt", models: VERIFIED, overrides: { prompt: "Sensitive prompt body" }, attempts: [failed("unknown option: --bad", 2)] },
  { name: "explicit max survives inherited effort and the retry", overrides: { modelDescriptor: VERIFIED[0], route: claudeRoute("sonnet", "max") }, env: { CLAUDE_CODE_EFFORT_LEVEL: "high" }, attempts: [failed("stream-json requires --verbose"), ok("Done")] },
  { name: "unsupported requested effort never spawns", overrides: { modelDescriptor: { ...VERIFIED[0], supportedReasoningLevels: [], reasoningControl: { kind: "unsupported" } } }, attempts: [ok("")] },
  { name: "a late rejection cannot amend a replacement list", models: [{ ...VERIFIED[0] }], overrides: { modelDescriptor: { ...VERIFIED[0], label: "different" }, route: claudeRoute("sonnet", "max") }, attempts: [commandResult({ status: "failed", exitCode: 2, userMessage: "Invalid effort max" })] },
  { name: "stream-json output from the result", overrides: { route: claudeRoute("sonnet") }, attempts: [ok(stream({ type: "system", subtype: "init", session_id: "sess-new" }, textDelta("Hel"), textDelta("lo"), resultRecord("Hello")))] },
  { name: "stream-json error result", overrides: { route: claudeRoute("sonnet") }, attempts: [ok(stream(resultRecord("", { subtype: "error_during_execution", is_error: true, result: "API Error: 529 overloaded" })))] },
  { name: "missing native session retries fresh", overrides: { route: claudeRoute("sonnet"), conversationHistory: HISTORY, nativeSessions: [{ source: "claude", sessionId: "sess-1", modelId: "sonnet", throughMessageCount: 2, transcriptHash: historyHash(HISTORY) }] }, attempts: [failed("No conversation found with session ID: sess-1"), ok(stream(textDelta("Fresh"), resultRecord("Fresh")))] },
  { name: "resume used when the session matches", overrides: { route: claudeRoute("sonnet"), conversationHistory: HISTORY, nativeSessions: [{ source: "claude", sessionId: "sess-1", modelId: "sonnet", throughMessageCount: 2, transcriptHash: historyHash(HISTORY) }] }, attempts: [ok(stream(resultRecord("Resumed")))] },
  { name: "plain text empty output", overrides: { route: claudeRoute("haiku") }, attempts: [failed("stream-json requires --verbose"), ok("   \n")] },
  { name: "spawn error", overrides: { route: claudeRoute("haiku") }, attempts: [commandResult({ status: "spawn_error", exitCode: null, errorCode: "ENOENT", userMessage: "Command not found: claude" })] },
  { name: "timeout", overrides: { route: claudeRoute("haiku") }, attempts: [commandResult({ status: "timeout", exitCode: null, userMessage: "Timed out after 600s." })] },
  { name: "rate limit message", overrides: { route: claudeRoute("haiku") }, attempts: [failed("API Error: 429 rate_limit_error: Too many requests")] },
  { name: "auth failure message", overrides: { route: claudeRoute("haiku") }, attempts: [failed("Invalid API key · Please run /login")] },
  { name: "request executable", overrides: { route: claudeRoute("haiku"), claudeCommandPath: "claude-from-request" }, attempts: [ok(stream(resultRecord("ok")))], executable: null },
  { name: "environment executable", overrides: { route: claudeRoute("haiku") }, env: { CLAUDE_EXECUTABLE: "  env-claude  " }, attempts: [ok(stream(resultRecord("ok")))], executable: null },
  { name: "read-only plan run", overrides: { route: claudeRoute("opus"), mode: "suggest", runIntent: "plan", approvalSurface: "none" }, attempts: [ok(stream(resultRecord("Plan")))] },
];
for (let index = 0; index < 60; index++) {
  const overrides = randomOverrides();
  delete overrides.approvalSurface;
  const attempts: Result[] = [];
  for (let attempt = 0; attempt < int(random, 1, 3); attempt++) {
    const roll = random();
    if (roll < 0.2) attempts.push(failed(pick(random, ["stream-json requires --verbose", "Invalid effort max", "unknown option", "No conversation found with session ID: sess-1", "", "API Error: 500"]), pick(random, [1, 2])));
    else if (roll < 0.3) attempts.push(ok(pick(random, ["plain answer", "", "{not json"])));
    else attempts.push(ok(stream(...Array.from({ length: int(random, 0, 3) }, () => textDelta(pick(random, ["a", "é", " b"]))), ...(chance(0.85) ? [resultRecord(pick(random, ["Done", "", "a é b"]))] : []))));
  }
  runScenarios.push({ name: `random ${index}`, overrides, attempts, ...(chance(0.4) ? { models: VERIFIED } : {}) });
}

const runs: unknown[] = [];
for (const scenario of runScenarios) {
  anthropic.resetAnthropicRouteValidationCacheForTests(scenario.models ? structuredClone(scenario.models) : undefined);
  const specs: unknown[] = [];
  const events: unknown[] = [];
  let attempt = 0;
  const runCommandImpl = (spec: Record<string, unknown> & { env?: Record<string, string> }) => {
    specs.push({
      executable: spec.executable,
      args: spec.args,
      cwd: spec.cwd,
      timeoutMs: spec.timeoutMs ?? null,
      stdinData: spec.stdinData ?? null,
      keepStdinOpen: spec.keepStdinOpen ?? false,
      effortEnv: spec.env?.CLAUDE_CODE_EFFORT_LEVEL ?? null,
    });
    const result = scenario.attempts[Math.min(attempt, scenario.attempts.length - 1)];
    attempt += 1;
    return { child: null, result: Promise.resolve(result), cancel: () => undefined };
  };
  const req = request(scenario.overrides);
  await withEnv(scenario.env, async () => {
    if (scenario.env?.CLAUDE_CODE_EFFORT_LEVEL) process.env.CLAUDE_CODE_EFFORT_LEVEL = scenario.env.CLAUDE_CODE_EFFORT_LEVEL;
    await new Promise<void>((resolve) => {
      const done = () => setTimeout(resolve, 20);
      const handlers = {
        onResponse: (text: string) => {
          events.push(["response", text]);
          done();
        },
        onError: (message: string, rawOutput?: string, failure?: unknown) => {
          events.push(["error", message, rawOutput ?? null, failure ?? null]);
          done();
        },
        onProgress: (update: { id: string; source?: string; text: string }) => events.push(["progress", update.id, update.source ?? null, update.text]),
        onAssistantDelta: (text: string) => events.push(["delta", text]),
        onFinalAnswerObserved: (text: string) => events.push(["final", text]),
        onToolActivity: (activity: unknown) => events.push(["tool", activity]),
        onNativeSession: (session: unknown) => events.push(["native", session]),
        onContextUsage: (usage: unknown) => events.push(["usage", usage]),
      };
      if (scenario.executable === null) anthropic.runClaudeCodeWithRunner(req, handlers, runCommandImpl);
      else anthropic.runClaudeCodeWithRunner(req, handlers, runCommandImpl, scenario.executable ?? "claude");
    });
    delete process.env.CLAUDE_CODE_EFFORT_LEVEL;
  });
  const models = anthropic.anthropicRuntime.discoverModels().models;
  runs.push(mask({ scenario, specs, events, models, routeAfter: req.route }));
}

writeGolden("core", "claude_anthropic.json", { runtime: runtimeInfo(), now: NOW, efforts, verbose, timeouts, noConfigTimeout, validationRuns, runs });

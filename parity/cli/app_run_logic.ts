/**
 * Goldens for the pure decisions of the run hooks: the gates, the run preparation, the
 * finalization rules, the failure description and the file activity merge.
 *
 * Each function is run by the reference over a corpus of inputs and the results are recorded
 * with the inputs, for Rust to replay.
 */
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";

isolate();

const gates = await import(oracle("src/app/run/promptGates.ts"));
const prep = await import(oracle("src/app/run/promptRunPrep.ts"));
const finalize = await import(oracle("src/app/run/runFinalize.ts"));
const session = await import(oracle("src/app/run/providerRunSession.ts"));
const config = await import(oracle("src/config/runtimeConfig.ts"));

const random = rng(20260703);
const providers = ["openai", "anthropic", "google", "local", "mistral", "codexa-native"];
const words = ["alpha", "Hello.", "ok", "clean", "delete the generated files", "rm -rf build", "line\u001b[31mred", "\u0007bell", "", "  ", "tab\tx", "你好", "emoji 😀", "implement the plan", "edit src/main.ts", "write ../outside.txt"];

function text(): string {
  const count = int(random, 0, 4);
  const parts: string[] = [];
  for (let i = 0; i < count; i += 1) parts.push(pick(random, words));
  return parts.join(pick(random, [" ", "\n", "  ", "\r\n"]));
}

// ── Gates ──────────────────────────────────────────────────────────────────────────────
const sanitizePrompts = [];
for (let i = 0; i < 400; i += 1) {
  const display = text();
  const provider = random() < 0.3 ? display : text();
  sanitizePrompts.push({ display, provider, result: gates.sanitizePrompts(display, provider) });
}

const routeReady = [];
for (let i = 0; i < 400; i += 1) {
  const input = {
    routeChoiceRequired: random() < 0.2 ? pick(random, ["Pick one", "Choose a saved route"]) : null,
    pendingProviderId: random() < 0.4 ? pick(random, providers) : null,
    activeProviderId: pick(random, providers),
    modelId: pick(random, ["gpt-5", "claude-x", "local-model", ""]),
    retryDelayMs: pick(random, [0, 0, 0, 1500, 30000, 90000, 3600000, 90061000]),
    modelUnavailable: random() < 0.25,
  };
  routeReady.push({ input, result: gates.checkRouteReady(input) });
}

const imageSupport = [];
for (let i = 0; i < 200; i += 1) {
  const route = { providerId: pick(random, providers), modelId: "m", backendKind: "codex-cli-auth" };
  const supportsVision = pick(random, [true, false, undefined]);
  const routeProvider = pick(random, [null, undefined, {}, { capabilityProfile: { supportsVision } }]);
  const count = pick(random, [0, 1, 3]);
  imageSupport.push({ route, supportsVision: routeProvider?.capabilityProfile ? (supportsVision ?? null) : null, hasProfile: Boolean(routeProvider?.capabilityProfile), count, result: gates.checkImageSupport(route, routeProvider, count) });
}

const codexAuth = [];
for (const hasProviderOverride of [false, true]) {
  for (const providerId of providers) {
    for (const backend of ["codex-subprocess", "other"]) {
      for (const state of ["checking", "authenticated", "unauthenticated", "unknown"]) {
        for (const checkedAt of [0, 1700000000000]) {
          const authStatus = { state, checkedAt, rawSummary: "raw", recommendedAction: "act" };
          let result: unknown;
          try {
            result = gates.checkCodexAuth({ hasProviderOverride, providerId, backend, authStatus });
          } catch (error) {
            result = { threw: String(error) };
          }
          codexAuth.push({ hasProviderOverride, providerId, backend, authStatus, result });
        }
      }
    }
  }
}

// ── Final response selection ───────────────────────────────────────────────────────────
const chooseFinalResponse = [];
for (let i = 0; i < 600; i += 1) {
  const response = text();
  const streamed = random() < 0.4 ? response : random() < 0.4 ? Array.from(response).slice(0, int(random, 0, Array.from(response).length)).join("") : text();
  const plan = random() < 0.5 ? text() : "";
  const presentation = pick(random, ["assistant", "plan", undefined]);
  chooseFinalResponse.push({ streamed, response, plan, presentation: presentation ?? null, result: prep.chooseFinalResponse(streamed, response, plan, presentation) ?? null });
}

const authFailure = [];
for (const flag of [true, false]) for (const message of ["boom", "", "a\nb"]) authFailure.push({ message, flag, result: prep.formatCodexAuthFailure(message, flag) });

// ── Finalization ───────────────────────────────────────────────────────────────────────
const questions = ["Which file?\n\nANSWER_REQUIRED", "Done.", "Shall I proceed?", "Pick:\n1. a\n2. b", "text\u001b[0m with ansi", "  ", ""];
const parse = [];
for (let i = 0; i < 400; i += 1) {
  const status = pick(random, ["completed", "failed", "canceled"]);
  const raw = pick(random, [undefined, text(), pick(random, questions)]);
  const safe = finalize.sanitizeResponseText(raw);
  const parseActionRequired = random() < 0.7;
  const parsed = finalize.parseFinalResponse(status, safe, parseActionRequired);
  const presentation = pick(random, [undefined, "plan", "assistant"]);
  const lifecycle = random() < 0.2 ? null : { responsePresentation: presentation };
  parse.push({
    status,
    raw: raw ?? null,
    safe: safe ?? null,
    parseActionRequired,
    content: parsed.content ?? null,
    question: parsed.question,
    presentation: lifecycle ? (presentation ?? null) : null,
    hasLifecycle: lifecycle !== null,
    pause: finalize.shouldPauseQueueAfterRun(status, parsed.question, lifecycle),
  });
}

// ── Failure description ────────────────────────────────────────────────────────────────
const failureMessages = ["boom", "Not logged in. Please run codex login", "401 Unauthorized", "model_not_found: the model x does not exist", "rate limit exceeded, retry in 30s", "ECONNREFUSED", "context length exceeded", "invalid api key", "session expired\u001b[31m", ""];
const failures = [];
for (let i = 0; i < 300; i += 1) {
  const message = pick(random, failureMessages);
  const rawOutput = pick(random, [undefined, "", "Please run codex login", "more detail\nlines"]);
  const route = { providerId: pick(random, providers), modelId: pick(random, ["gpt-5", "m"]), backendKind: "codex-cli-auth" };
  const evidence = pick(random, [undefined, undefined, { kind: "model-unavailable", message: "gone", retryable: false }, { kind: "rate-limit", retryAfterMs: 3000, message: "slow", retryable: true }]);
  let result: unknown;
  try {
    result = session.describeRunFailure({ message, rawOutput, evidence, route });
  } catch (error) {
    result = { threw: String(error) };
  }
  failures.push({ message, rawOutput: rawOutput ?? null, evidence: evidence ?? null, route, result });
}

// ── File activity merge ────────────────────────────────────────────────────────────────
const merges = [];
for (let i = 0; i < 300; i += 1) {
  const paths = ["a.ts", "b.ts", "src/c.ts", "d/e.rs"];
  const ops = ["created", "modified", "deleted"];
  const batches = [];
  for (let b = 0; b < int(random, 1, 4); b += 1) {
    const batch = [];
    for (let k = 0; k < int(random, 0, 4); k += 1) batch.push({ path: pick(random, paths), operation: pick(random, ops) });
    batches.push(batch);
  }
  const files = new Map();
  for (const batch of batches) session.mergeFileActivity(files, batch);
  merges.push({ batches, result: [...files.values()] });
}

// ── Run preparation ────────────────────────────────────────────────────────────────────
const modes = ["suggest", "auto-edit", "full-auto"];
const prompts = ["Hello there", "Delete generated temporary files and implement the plan", "edit src/main.ts to add a function", "rm -rf node_modules and dist", "explain this code", "clean up build artifacts", "create a new file named x.txt"];
const preparation = [];
for (let i = 0; i < 300; i += 1) {
  const runtimeConfig = { ...config.DEFAULT_RUNTIME_CONFIG, mode: pick(random, modes), reasoningLevel: pick(random, ["low", "medium", "high", "xhigh"]) };
  const lifecycle: Record<string, unknown> = {};
  if (random() < 0.3) lifecycle.runtimeOverride = { mode: pick(random, modes), planMode: false };
  if (random() < 0.3) lifecycle.disableModeAutoUpgrade = true;
  const route: Record<string, unknown> = { providerId: pick(random, providers), modelId: pick(random, ["m1", "gpt-5", "codexa-934m-balanced"]), backendKind: "codex-cli-auth" };
  if (random() < 0.5) route.reasoning = pick(random, ["low", "medium", "high"]);
  const providerConfig = random() < 0.3 ? { providers: { openai: { codexCommandPath: "/opt/codex" } } } : {};
  const prompt = pick(random, prompts);
  const result = prep.preparePromptRun(runtimeConfig, lifecycle, prompt, route, providerConfig);
  preparation.push({ runtimeConfig, lifecycle, prompt, route, providerConfig, result });
}

const history = [];
for (let i = 0; i < 120; i += 1) {
  const messages = [];
  for (let m = 0; m < int(random, 0, 8); m += 1) {
    const assistant = m % 2 === 1;
    const message: Record<string, unknown> = { role: assistant ? "assistant" : "user", content: pick(random, ["hi", "hello there", "x".repeat(int(random, 1, 400))]), createdAt: 1000 + m };
    if (assistant && random() < 0.4) message.activitySummary = "Changed a.ts";
    if (assistant && random() < 0.2) message.generationMetadata = { providerId: "codexa-native", modelId: "m", checkpointSha256: "abc", preset: "p", finishReason: "stop", terminationCause: "eos", generatedTokens: 5, elapsedSeconds: 1, firstTokenSeconds: null, tokensPerSecond: 5, rawOutput: "RAW", generation: {} };
    messages.push(message);
  }
  const route = { providerId: pick(random, providers), modelId: "m", backendKind: "codex-cli-auth" };
  const metadata = pick(random, [null, { providerId: "openai", modelId: "m", contextLength: pick(random, [100, 1000, 8000]), source: "api", confidence: "verified" }]);
  const conversation = random() < 0.1 ? null : { metadata: { version: 1, id: "chat_a", title: "t", createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z", providerId: null, modelId: "m", backendKind: null, messageCount: messages.length }, messages };
  history.push({ conversation, route, metadata, result: prep.selectProviderHistory(conversation, route, metadata) });
}

// Plan-mode preparation, appended after the other corpora so their seeded cases do not shift.
for (let i = 0; i < 120; i += 1) {
  const runtimeConfig = {
    ...config.DEFAULT_RUNTIME_CONFIG,
    mode: pick(random, modes),
    planMode: random() < 0.7,
    reasoningLevel: pick(random, ["low", "medium", "high", "xhigh"]),
    policy: { ...config.DEFAULT_RUNTIME_CONFIG.policy, sandboxMode: pick(random, ["inherit", "read-only", "workspace-write", "danger-full-access"]) },
  };
  const lifecycle: Record<string, unknown> = {};
  if (random() < 0.4) lifecycle.runIntent = pick(random, ["plan", "approved-execution", "normal"]);
  if (random() < 0.3) lifecycle.runtimeOverride = { mode: pick(random, modes), planMode: pick(random, [false, true]) };
  if (random() < 0.2) lifecycle.runtimeOverride = { mode: "suggest", planMode: false, policy: { sandboxMode: "read-only", approvalPolicy: "untrusted" } };
  if (random() < 0.3) lifecycle.disableModeAutoUpgrade = true;
  const route = { providerId: pick(random, providers), modelId: pick(random, ["m1", "gpt-5"]), backendKind: "codex-cli-auth" };
  const providerConfig = {};
  const prompt = pick(random, prompts);
  const result = prep.preparePromptRun(runtimeConfig, lifecycle, prompt, route, providerConfig);
  preparation.push({ runtimeConfig, lifecycle, prompt, route, providerConfig, result });
}

writeGolden("cli", "app_run_logic.json", { sanitizePrompts, routeReady, imageSupport, codexAuth, chooseFinalResponse, authFailure, parse, failures, merges, preparation, history });

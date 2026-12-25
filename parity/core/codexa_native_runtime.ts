/**
 * Goldens for the two Codexa worker adapters, driven end to end against fake workers: Node
 * scripts that speak each protocol, started through the interpreter path the settings name.
 * No Python, model or provider tool runs.
 *
 * Each scenario is a run of the reference runtime; every handler call it receives is recorded
 * in order, per run (bridge-level reports such as load progress and the worker's exit go to
 * the run that started the worker, wherever they arrive). The workers log their arguments,
 * working folder and every request, and the PyTorch adapter's diagnostics file is recorded
 * with its timestamps removed. Paths are written with `<ROOT>` for the fixture folder.
 *
 * The worker sources are stored in the golden, so the Rust test starts the same scripts.
 */
import { appendFileSync, chmodSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { isolate, load, runtimeInfo, writeGolden } from "../lib.ts";

const ISOLATED = isolate();
process.env.UBUME_CHANNEL = "local-dev";
for (const key of Object.keys(process.env)) if (key.startsWith("CODEXA_")) delete process.env[key];

const native = await load("src/core/providerRuntime/codexaNative.ts");
const nativeConfig = await load("src/core/providerRuntime/codexaNativeConfig.ts");
const runtimeConfig = await load("src/config/runtimeConfig.ts");

const ROOT = join(ISOLATED, "fixture");
const MODELS = nativeConfig.CODEXA_MODELS as { id: string; sha256: string }[];
const TOKENIZER_SHA = nativeConfig.CODEXA_TOKENIZER_SHA256 as string;

// ─── Fake workers ──────────────────────────────────────────────────────────────────────────

const NATIVE_WORKER = String.raw`
const fs = require("node:fs");
const readline = require("node:readline");
const argv = process.argv.slice(2);
const arg = (key) => argv[argv.indexOf(key) + 1];
const protocol = "codexa-native-jsonl-v2";
const model = arg("--model-id");
const sha = arg("--expected-checkpoint-sha256");
const tokenizerSha = arg("--expected-tokenizer-sha256");
const mode = fs.readFileSync(arg("--checkpoint"), "utf8").trim();
log({ kind: "start", argv, cwd: process.cwd(), unbuffered: process.env.PYTHONUNBUFFERED ?? null, mode });
const emit = (value) => process.stdout.write(JSON.stringify({ protocol, ...value }) + "\n");
const ready = (extra) => emit({ type: "ready", model_id: model, checkpoint_sha256: sha, tokenizer_sha256: tokenizerSha, context_length: 2048, loading_seconds: 1.25, device: "cuda", ...extra });
const later = (ms, action) => setTimeout(action, ms);
switch (mode) {
  case "status-then-ready":
    emit({ type: "status", stage: "loading weights" });
    later(30, () => ready({ device: "cpu", loading_seconds: undefined }));
    break;
  case "mismatch":
    ready({ model_id: "other" });
    break;
  case "startup-error":
    emit({ type: "error", message: "CUDA unavailable" });
    break;
  case "startup-error-blank":
    emit({ type: "error", message: "" });
    break;
  case "duplicate-ready":
    ready();
    ready();
    break;
  case "wrong-context":
    ready({ context_length: 4096 });
    break;
  case "device-null":
    ready({ device: null, loading_seconds: "slow" });
    break;
  case "device-object":
    ready({ device: { kind: "gpu" } });
    break;
  case "exit-before-ready":
    process.exit(3);
    break;
  case "never-ready":
    break;
  case "bad-protocol-ready":
    process.stdout.write(JSON.stringify({ protocol: "codexa-native-jsonl-v1", type: "ready" }) + "\n");
    break;
  default:
    ready();
}
readline.createInterface({ input: process.stdin }).on("line", (line) => {
  const request = JSON.parse(line);
  log({ kind: "request", request });
  const prompt = request.messages.at(-1).content;
  let sequence = 0;
  const event = (type, fields) => emit({ id: request.id, sequence: ++sequence, type, ...fields });
  const done = (text, extra) => event("done", { text, model_id: model, checkpoint_sha256: sha, finish_reason: "stop", termination_cause: "stop_token", generated_tokens: 3, input_tokens: 16, elapsed_seconds: 0.01, first_token_seconds: 0.001, tokens_per_second: 300, ...extra });
  switch (prompt) {
    case "hang":
      event("status", { stage: "waiting" });
      return;
    case "hang-silent":
      return;
    case "crash":
      process.exit(2);
      return;
    case "malformed":
      process.stdout.write("not json\n");
      return;
    case "order":
      event("context", { input_tokens: 16, context_length: 2048, dropped_turns: 0 });
      sequence++;
      event("delta", { text: "Hi " });
      return;
    case "bad-protocol":
      process.stdout.write(JSON.stringify({ protocol: "v1", type: "delta", id: request.id }) + "\n");
      return;
    case "not-object":
      process.stdout.write("42\n");
      return;
    case "error-event":
      event("error", { message: "boom" });
      return;
    case "error-event-blank":
      event("error", { message: "" });
      return;
    case "error-noid":
      emit({ type: "error", message: 42 });
      return;
    case "unknown-type":
      event("mystery", {});
      return;
    case "bad-delta":
      event("delta", { text: 5 });
      return;
    case "bad-context":
      event("context", { input_tokens: 0, context_length: 2048 });
      return;
    case "done-mismatch":
      event("delta", { text: "abc" });
      done("abd");
      return;
    case "unknown-id":
      emit({ id: "native-999", sequence: 1, type: "delta", text: "x" });
      return;
    case "missing-id":
      emit({ sequence: 1, type: "delta", text: "x" });
      return;
    case "oversized":
      process.stdout.write("x".repeat(2200000));
      return;
    case "empty":
      event("context", { input_tokens: 16, context_length: 2048, dropped_turns: 0 });
      done("");
      return;
    case "whitespace":
      event("delta", { text: "  \n" });
      done("  \n");
      return;
    case "compact":
      event("context", { input_tokens: 2000, context_length: 2048, dropped_turns: 2 });
      event("status", { stage: { step: 1 } });
      event("delta", { text: "Short." });
      done("Short.", { generated_tokens: 1, input_tokens: 2000 });
      return;
    case "dropped-text":
      event("context", { input_tokens: 5, context_length: 2048, dropped_turns: "3" });
      event("delta", { text: "ok" });
      done("ok");
      return;
    case "metadata":
      event("delta", { text: "Long answer" });
      done("Long answer", { finish_reason: "length", termination_cause: "max_new_tokens", generated_tokens: 128, input_tokens: 300, elapsed_seconds: 10.5, first_token_seconds: null, tokens_per_second: 12.345, gpu_peak_allocated_bytes: 1024, gpu_peak_reserved_bytes: 2048, VmHWM: 4096 });
      return;
    case "odd-metadata":
      event("delta", { text: "odd" });
      done("odd", { finish_reason: null, termination_cause: ["a", null, 1], generated_tokens: "7", input_tokens: true, elapsed_seconds: "x", first_token_seconds: undefined, tokens_per_second: 0.05, gpu_peak_allocated_bytes: "1", VmHWM: 4096 });
      return;
    case "split": {
      const text = JSON.stringify({ protocol, id: request.id, sequence: 1, type: "delta", text: "spl🌍it" }) + "\n";
      const bytes = Buffer.from(text, "utf8");
      const cut = bytes.indexOf(0xf0) + 2;
      process.stdout.write(bytes.subarray(0, cut));
      later(30, () => {
        process.stdout.write(bytes.subarray(cut));
        sequence = 1;
        done("spl🌍it");
      });
      return;
    }
    case "crlf":
      process.stdout.write(JSON.stringify({ protocol, id: request.id, sequence: 1, type: "delta", text: "crlf" }) + "\r\n");
      sequence = 1;
      done("crlf");
      return;
    case "noid-status":
      emit({ type: "status", stage: "late" });
      later(30, () => {
        event("delta", { text: "after" });
        done("after");
      });
      return;
    case "late-ready":
      ready();
      return;
    case "echo":
      event("delta", { text: String(request.messages.length) });
      done(String(request.messages.length));
      return;
    default:
      event("context", { input_tokens: 16, context_length: 2048, dropped_turns: 0 });
      event("delta", { text: "Hi " });
      later(15, () => {
        event("delta", { text: "🌍" });
        done("Hi 🌍");
      });
  }
});
`;

const CUPY_WORKER = String.raw`
const readline = require("node:readline");
const argv = process.argv.slice(2);
log({ kind: "start", argv, cwd: process.cwd(), unbuffered: process.env.PYTHONUNBUFFERED ?? null });
const send = (value) => process.stdout.write(JSON.stringify(value) + "\n");
process.stderr.write("  loading checkpoint  \n");
setTimeout(() => send({ type: "ready", device: "cuda:0", context_length: 128 }), 40);
readline.createInterface({ input: process.stdin }).on("line", (line) => {
  const request = JSON.parse(line);
  log({ kind: "request", request: { ...request, id: request.id.replace(/^cupy-\d+-/, "cupy-<NOW>-") } });
  switch (request.prompt) {
    case "error":
      send({ type: "error", id: request.id, message: "cuda oom" });
      return;
    case "error-blank":
      send({ type: "error", id: request.id, message: "" });
      return;
    case "invalid":
      send({ type: "response", id: request.id });
      return;
    case "noise":
      process.stdout.write("garbage line\n");
      send({ type: "response", id: "other", text: "x" });
      send({ type: "response", id: 7, text: "x" });
      send({ type: "response", text: "no id" });
      send({ type: "response", id: request.id, text: "after noise" });
      return;
    case "crlf":
      process.stdout.write("junk\r" + JSON.stringify({ type: "response", id: request.id, text: "crlf ok" }) + "\r\n");
      return;
    case "crash":
      process.exit(3);
      return;
    case "hang":
      process.stderr.write("generating");
      return;
    case "overflow":
      // More than eight megabytes without a newline: the bridge stops the worker.
      process.stdout.write("x".repeat(9 * 1024 * 1024));
      return;
    default:
      send({ type: "response", id: request.id, text: "Reply: " + request.prompt });
  }
});
`;

const PROLOGUE = (logPath: string) =>
  [
    "#!/usr/bin/env node",
    "const scenario = {};",
    `const logPath = ${JSON.stringify(logPath)};`,
    'const log = (entry) => require("node:fs").appendFileSync(logPath, JSON.stringify(entry) + "\\n");',
  ].join("\n");

function writeWorker(dir: string, body: string): { path: string; log: string } {
  mkdirSync(dir, { recursive: true });
  const path = join(dir, "worker");
  const log = join(dir, "log.jsonl");
  writeFileSync(log, "");
  writeFileSync(path, `${PROLOGUE(log)}\n${body}`);
  chmodSync(path, 0o700);
  return { path, log };
}

// ─── The native fixture ────────────────────────────────────────────────────────────────────

const MODES = [
  "ready", "status-then-ready", "mismatch", "startup-error", "startup-error-blank", "duplicate-ready",
  "wrong-context", "device-null", "device-object", "exit-before-ready", "never-ready", "bad-protocol-ready",
];
function buildNativeFixture(): void {
  mkdirSync(join(ROOT, "scripts"), { recursive: true });
  writeFileSync(join(ROOT, "scripts", "native_chat_bridge.py"), "# stands in for the worker\n");
  writeFileSync(join(ROOT, "tokenizer.json"), "fixture");
  writeFileSync(join(ROOT, "not-executable"), "fixture");
  for (const mode of MODES) {
    for (const model of MODELS) {
      const path = join(ROOT, "checkpoints", mode, `${model.id}.pt`);
      mkdirSync(join(path, ".."), { recursive: true });
      writeFileSync(path, mode);
      writeFileSync(`${path}.sha256`, `${model.sha256}  ${model.id}.pt\n`);
    }
    writeFileSync(
      join(ROOT, `registry-${mode}.json`),
      JSON.stringify({
        format: "codexa-native-registry-v1",
        tokenizer: "tokenizer.json",
        tokenizer_sha256: TOKENIZER_SHA,
        models: Object.fromEntries(
          MODELS.map((model) => [model.id, { path: `checkpoints/${mode}/${model.id}.pt`, sha256: model.sha256 }]),
        ),
      }),
    );
  }
  // The default registry: the ordinary worker for every checkpoint.
  writeFileSync(join(ROOT, "artifacts.codexa-native.local.json"), readFileSync(join(ROOT, "registry-ready.json")));
}

interface RunSpec {
  label: string;
  provider: "native" | "cupy";
  prompt?: string;
  promptRepeat?: { text: string; count: number };
  model?: string;
  options?: Record<string, unknown>;
  history?: { role: string; content: string }[];
  images?: boolean;
  cancelOn?: string;
  channel?: string;
  concurrentWith?: number;
  /** Milliseconds to wait after the run stopped, so a stopped worker has closed. */
  pauseAfterMs?: number;
  cupyEnv?: Record<string, string>;
}

const BALANCED = "codexa-934m-balanced";
const nativeScenarios: RunSpec[] = [];
const add = (spec: Omit<RunSpec, "provider">) => nativeScenarios.push({ provider: "native", ...spec });
// The reference test, step by step.
add({ label: "first stream", prompt: "hello" });
add({ label: "switched checkpoint", prompt: "hello", model: "codexa-934m-end3" });
for (const prompt of ["malformed", "order", "crash"]) {
  add({ label: `broken: ${prompt}`, prompt, model: "codexa-934m-end3" });
  add({ label: `retry after ${prompt}`, prompt: "hello" });
}
add({ label: "canceled hang", prompt: "hang", cancelOn: "Codexa: waiting" });
add({ label: "after cancel", prompt: "hello" });
add({ label: "unknown model", prompt: "hello", model: "codexa-unknown" });
add({ label: "generation deadline", prompt: "hang-silent", options: { generationTimeoutMs: 1000 } });
add({ label: "after deadline", prompt: "hello" });
// Every protocol failure and edge the adapter checks.
for (const prompt of [
  "bad-protocol", "not-object", "error-event", "error-event-blank", "error-noid", "unknown-type", "bad-delta",
  "bad-context", "done-mismatch", "unknown-id", "missing-id", "oversized", "empty", "whitespace", "compact",
  "dropped-text", "metadata", "odd-metadata", "split", "crlf", "late-ready",
]) {
  add({ label: `prompt ${prompt}`, prompt });
}
add({ label: "reused worker, late load status", prompt: "noid-status" });
add({
  label: "history, system prompt and conversation preset",
  prompt: "echo",
  history: [
    { role: "user", content: "unanswered" },
    { role: "user", content: "question" },
    { role: "assistant", content: "answer" },
    { role: "user", content: "failed" },
  ],
  options: {
    systemPrompt: "Be brief.",
    generation: { preset: "conversation", top_k: 40, max_new_tokens: 64, seed: 7, temperature: 0.25 },
  },
});
add({ label: "custom preset", prompt: "hello", options: { generation: { preset: "custom", do_sample: true } } });
add({ label: "image attachments", prompt: "hello", images: true });
add({ label: "invalid timeout", prompt: "hello", options: { startupTimeoutMs: 500 } });
add({ label: "invalid generation", prompt: "hello", options: { generation: { max_new_tokens: 4096 } } });
add({ label: "blank python", prompt: "hello", options: { python: "   " } });
// Saved settings are whatever the file holds: mistyped values reach the checks, and keys the
// app does not know are carried along (those inside the generation go on to the worker).
add({ label: "unknown device", prompt: "hello", options: { device: "gpu" } });
add({ label: "timeout as text", prompt: "hello", options: { startupTimeoutMs: "5000" } });
add({ label: "generation that is null", prompt: "hello", options: { generation: null } });
add({ label: "generation that is text", prompt: "hello", options: { generation: "fast" } });
add({
  label: "unknown settings",
  prompt: "hello",
  options: { note: "kept", generation: { extra: "sent", "7": 1, top_k: 12 } },
});
add({ label: "missing python", prompt: "hello", options: { python: "<ROOT>/missing-python" } });
add({ label: "missing registry", prompt: "hello", options: { registry: "<ROOT>/missing.json" } });
add({ label: "python not executable", prompt: "hello", options: { python: "<ROOT>/not-executable" } });
add({ label: "request too large", promptRepeat: { text: "x", count: 2_200_000 } });
add({ label: "after too large", prompt: "hello" });
add({ label: "concurrent first", prompt: "hello", model: "codexa-934m-base" });
add({ label: "concurrent second", prompt: "hello", model: "codexa-934m-base", concurrentWith: 1 });
add({ label: "cpu device and load status", prompt: "hello", options: { registry: "<ROOT>/registry-status-then-ready.json" } });
// A second readiness event in the same chunk as the first fails the worker while the run is
// about to send its request; the request then never settles in the reference, so that mode
// is not run here (a late second readiness is covered by the prompt "late-ready").
for (const mode of MODES.slice(2).filter((mode) => mode !== "duplicate-ready")) {
  add({
    label: `startup ${mode}`,
    prompt: "hello",
    options: { registry: `<ROOT>/registry-${mode}.json`, startupTimeoutMs: 1000 },
  });
}
add({ label: "published channel", prompt: "hello", channel: "published" });
add({ label: "last", prompt: "hello" });

const cupyScenarios: RunSpec[] = [
  { label: "cupy missing files", provider: "cupy", prompt: "hello", cupyEnv: { CODEXA_CUPY_MODEL_ROOT: "<ROOT>/missing-cupy" } },
  {
    label: "cupy python not executable",
    provider: "cupy",
    prompt: "hello",
    cupyEnv: { CODEXA_CUPY_PYTHON: "<ROOT>/not-executable" },
  },
  {
    label: "cupy python not on PATH",
    provider: "cupy",
    prompt: "hello",
    cupyEnv: { CODEXA_CUPY_PYTHON: "codexa-definitely-missing-python" },
  },
  { label: "cupy first", provider: "cupy", prompt: "hello" },
  { label: "cupy reused", provider: "cupy", prompt: "again" },
  {
    label: "cupy history",
    provider: "cupy",
    prompt: "with history",
    history: [
      { role: "user", content: "earlier" },
      { role: "assistant", content: "reply" },
    ],
  },
  { label: "cupy error", provider: "cupy", prompt: "error" },
  { label: "cupy blank error", provider: "cupy", prompt: "error-blank" },
  { label: "cupy invalid", provider: "cupy", prompt: "invalid" },
  { label: "cupy noise", provider: "cupy", prompt: "noise" },
  { label: "cupy crlf", provider: "cupy", prompt: "crlf" },
  { label: "cupy crash", provider: "cupy", prompt: "crash" },
  // The reference's close handler stops whichever CuPy worker is loaded when an old worker
  // closes, so the next run waits until the canceled worker has closed.
  { label: "cupy cancel", provider: "cupy", prompt: "hang", cancelOn: "generating", pauseAfterMs: 500 },
  { label: "cupy after cancel", provider: "cupy", prompt: "hello" },
  // Hardening: the route only runs on the development channel, and a worker's output is bounded.
  { label: "cupy published channel", provider: "cupy", prompt: "hello", cupyEnv: { UBUME_CHANNEL: "published" } },
  { label: "cupy oversized output", provider: "cupy", prompt: "overflow", pauseAfterMs: 500 },
  { label: "cupy after oversized output", provider: "cupy", prompt: "hello" },
];

// ─── Running ───────────────────────────────────────────────────────────────────────────────

const substitute = <T>(value: T): T => JSON.parse(JSON.stringify(value).replaceAll("<ROOT>", ROOT)) as T;
const normalize = (value: unknown): unknown =>
  JSON.parse(JSON.stringify(value).replaceAll(ROOT, "<ROOT>").replaceAll(ISOLATED, "<ISOLATED>"));

buildNativeFixture();
const nativeWorker = writeWorker(join(ROOT, "native-worker"), NATIVE_WORKER);
const cupyWorker = writeWorker(join(ROOT, "cupy-worker"), CUPY_WORKER);
mkdirSync(join(ROOT, "cupy", "scripts"), { recursive: true });
writeFileSync(join(ROOT, "cupy", "scripts", "codexa_cupy_bridge.py"), "# stands in for the worker\n");
writeFileSync(join(ROOT, "cupy", "model.npz"), "fixture");
writeFileSync(join(ROOT, "cupy", "tokenizer.json"), "fixture");
const CUPY_ENV = {
  CODEXA_CUPY_MODEL_ROOT: "<ROOT>/cupy",
  CODEXA_CUPY_PYTHON: "<ROOT>/cupy-worker/worker",
  CODEXA_CUPY_CHECKPOINT: "<ROOT>/cupy/model.npz",
  CODEXA_CUPY_TOKENIZER: "<ROOT>/cupy/tokenizer.json",
};

function request(spec: RunSpec): Record<string, unknown> {
  const prompt = spec.promptRepeat ? spec.promptRepeat.text.repeat(spec.promptRepeat.count) : spec.prompt;
  const provider = spec.provider === "native" ? "codexa-native" : "codexa-cupy";
  return {
    prompt,
    route: {
      providerId: provider,
      modelId: spec.model ?? (spec.provider === "native" ? BALANCED : "codexa-250m-cupy"),
      backendKind: spec.provider === "native" ? "codexa-native-pytorch" : "codexa-cupy",
    },
    runtime: runtimeConfig.resolveRuntimeConfig(runtimeConfig.DEFAULT_RUNTIME_CONFIG),
    workspaceRoot: ROOT,
    ...(spec.history ? { conversationHistory: spec.history } : {}),
    ...(spec.images
      ? { imageAttachments: [{ path: `${ROOT}/a.png`, mediaType: "image/png", name: "a.png", bytes: 3 }] }
      : {}),
    providerConfig: {
      codexaNative: substitute({ modelRoot: ROOT, python: nativeWorker.path, ...(spec.options ?? {}) }),
    },
  };
}

type Recorded = [string, unknown][];
function start(spec: RunSpec, events: Recorded): Promise<void> {
  let control: { stopped: Promise<void> } | undefined;
  let stop: () => void = () => {};
  const handlers = {
    onRunControl: (value: { stopped: Promise<void> }) => {
      control = value;
    },
    onProgress: (update: { text: string }) => {
      events.push(["progress", update]);
      if (spec.cancelOn && update.text.includes(spec.cancelOn)) stop();
    },
    onAssistantDelta: (text: string) => events.push(["delta", text]),
    onGenerationMetadata: (value: unknown) => events.push(["metadata", value]),
    onContextUsage: (value: unknown) => events.push(["context", value]),
    onProcessLifecycle: (value: string) => events.push(["lifecycle", value]),
    onFinalAnswerObserved: (text: string) => events.push(["final", text]),
    onResponse: (text: string) => events.push(["response", text]),
    onError: (message: string) => events.push(["error", message]),
  };
  const runtime = spec.provider === "native" ? native.codexaNativeRuntime : native.codexaCupyRuntime;
  stop = runtime.run(request(spec), handlers);
  return control!.stopped;
}

function readLog(path: string): unknown[] {
  return readFileSync(path, "utf8")
    .split("\n")
    .filter(Boolean)
    .map((line) => JSON.parse(line));
}

const results: { spec: RunSpec; events: Recorded }[] = [];
const allSpecs = [...nativeScenarios, ...cupyScenarios];
for (let index = 0; index < allSpecs.length; index++) {
  const spec = allSpecs[index]!;
  if (spec.concurrentWith) continue;
  const saved = { ...process.env };
  if (spec.channel) process.env.UBUME_CHANNEL = spec.channel;
  if (spec.provider === "cupy") Object.assign(process.env, substitute({ ...CUPY_ENV, ...(spec.cupyEnv ?? {}) }));
  const events: Recorded = [];
  const entry = { spec, events };
  results.push(entry);
  const waits = [start(spec, events)];
  const partner = allSpecs[index + 1];
  if (partner?.concurrentWith) {
    const partnerEvents: Recorded = [];
    results.push({ spec: partner, events: partnerEvents });
    waits.push(start(partner, partnerEvents));
  }
  await Promise.all(waits);
  if (spec.pauseAfterMs) await new Promise((resolve) => setTimeout(resolve, spec.pauseAfterMs));
  for (const key of Object.keys(process.env)) if (!(key in saved)) delete process.env[key];
  Object.assign(process.env, saved);
}
await native.unloadCodexaNative();
// The CuPy worker of the last run is still loaded; it is stopped by the test harness alone.
await new Promise((resolve) => setTimeout(resolve, 100));

/**
 * After an oversized event the reference writes this error again for every further chunk of
 * the dying worker's output, before or after the line that records the unload. How many it
 * writes therefore depends on how the runtime happened to split the pipe (usually one chunk,
 * sometimes two). Only the first is recorded, which is what the port writes; DIVERGENCES.md
 * lists the difference.
 */
// biome-ignore lint/suspicious/noExplicitAny: diagnostics lines are loosely typed.
function onceForEachOversizedEvent(lines: any[]): any[] {
  // biome-ignore lint/suspicious/noExplicitAny: diagnostics lines are loosely typed.
  const oversized = (line: any, event: string) =>
    line?.event === event && line?.message === "Oversized native protocol event.";
  return lines.filter((line, index) => {
    if (index === 0 || !oversized(line, "error")) return true;
    const before = lines[index - 1];
    return !(oversized(before, "error") || oversized(before, "unload"));
  });
}

const diagnosticsPath = join(process.env.UBUME_DATA_DIR!, "diagnostics", "codexa-native.jsonl");
const diagnostics = existsSync(diagnosticsPath)
  ? readLog(diagnosticsPath).map((line) => {
      const { time, ...rest } = line as { time: string };
      if (!/^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z$/.test(time)) throw new Error(`odd time ${time}`);
      return rest;
    })
  : [];
appendFileSync(join(ROOT, "done"), "");

writeGolden("core", "codexa_native_runtime.json", {
  runtime: runtimeInfo(),
  workers: { native: NATIVE_WORKER, cupy: CUPY_WORKER },
  modes: MODES,
  cupyEnv: CUPY_ENV,
  runs: results.map(({ spec, events }) => ({ spec, events: normalize(events) })),
  nativeLog: normalize(readLog(nativeWorker.log)),
  cupyLog: normalize(readLog(cupyWorker.log)),
  diagnostics: normalize(onceForEachOversizedEvent(diagnostics)),
});
process.exit(0);

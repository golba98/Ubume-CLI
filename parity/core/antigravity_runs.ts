/**
 * Goldens for `runAntigravityWithRunner`: whole runs against scripted runners that stand in
 * for `agy`. Each attempt of a scenario delivers its output chunks one tick apart, then its
 * result (or waits for a cancel, or fails to start, or rejects). Recorded per scenario: every
 * handler call in order (execution diagnostics left out), each command spec, how often each
 * attempt was cancelled, a synchronous throw, and whether the run control reported stopped.
 *
 * `Date.now()` advances 7 ms per reading from the same start in every scenario, and the
 * execution clock (`performance.now()`) stands still, so deadlines and tool times are exact.
 * A chunk written as `{ repeat, count }` is that text repeated, to keep huge lines out of the
 * file.
 */
import { isDeepStrictEqual } from "node:util";
import { isolate, load, runtimeInfo, writeGolden } from "../lib.ts";

isolate();
const antigravity = await load("src/core/providerRuntime/antigravity.ts");
const runtimeConfig = await load("src/config/runtimeConfig.ts");
const nativeContinuation = await load("src/core/providerRuntime/nativeContinuation.ts");

const CLOCK_START = 1_765_000_000_000;
let clock = CLOCK_START;
Date.now = () => {
  clock += 7;
  return clock;
};
performance.now = () => 5_000;

type Chunk = ["stdout" | "stderr", string | { repeat: string; count: number }];
interface Attempt {
  chunks?: Chunk[];
  result?: Record<string, unknown>;
  reject?: string;
  launchError?: string;
  stopped?: boolean;
  hang?: boolean;
}
interface Scenario {
  name: string;
  models: string;
  effort?: { index: number; output: string };
  executable?: string;
  platform?: string;
  request?: Record<string, unknown>;
  attempts: Attempt[];
  cancelAfter?: number;
  cancelAtStart?: boolean;
  cancelAtEnd?: boolean;
}

const LEGACY = [
  "Gemini 3.5 Flash (Medium)",
  "Gemini 3.5 Flash (High)",
  "Gemini 3.5 Flash (Low)",
  "Gemini 3.1 Pro (Low)",
  "Gemini 3.1 Pro (High)",
  "Claude Sonnet 4.6 (Thinking)",
  "Claude Opus 4.6 (Thinking)",
  "GPT-OSS 120B (Medium)",
].join("\n");
const CURRENT = [
  "gemini-3.7-flash-high  Gemini 3.7 Flash (High)",
  "gemini-3.7-flash-medium  Gemini 3.7 Flash (Medium)",
  "gemini-3.7-flash-low  Gemini 3.7 Flash (Low)",
  "claude-sonnet-4-6  Claude Sonnet 4.6 (Thinking)",
  "claude-opus-4-6-thinking  Claude Opus 4.6 (Thinking)",
  "gpt-oss-120b-medium  GPT-OSS 120B (Medium)",
].join("\n");
const EFFORT = JSON.stringify({
  command: { name: "effort", data: { adjustable: true, current: "medium", available: ["low", "medium", "high"] } },
});

const line = (record: unknown) => `${JSON.stringify(record)}\n`;
const delta = (index: number, text: string, conversation?: string) =>
  line({
    event: "step_update",
    step_update: { step_type: "agent_response", step_index: index, text_delta: text, ...(conversation ? { conversation_id: conversation } : {}) },
  });
const tool = (index: number, state: string, extra: Record<string, unknown> = {}) =>
  line({
    event: "step_update",
    step_update: { step_type: "tool", step_index: index, state, tool_info: { name: "run_command", parameters: { CommandLine: "npm test" }, ...extra } },
  });
const success = (response: string, conversation?: string, usage = true) =>
  line({
    event: "result",
    result: {
      status: "SUCCESS",
      response,
      ...(conversation ? { conversation_id: conversation } : {}),
      ...(usage ? { usage: { input_tokens: 1200, output_tokens: 34 } } : {}),
    },
  });
const ok = (stdout = "") => ({ status: "completed", exitCode: 0, stdout, stderr: "", userMessage: "Command completed." });
const failed = (stderr: string, stdout = "", exitCode = 1) => ({
  status: "failed",
  exitCode,
  stdout,
  stderr,
  userMessage: `agy exited with code ${exitCode}.`,
});

const HISTORY = [
  { role: "user", content: "first question" },
  { role: "assistant", content: "first answer" },
];
const runtime = (mode: string) => ({
  ...runtimeConfig.resolveRuntimeConfig(runtimeConfig.normalizeRuntimeConfig({})),
  mode,
});
const priorRequest = {
  prompt: "first question",
  route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth", reasoning: "high" },
  conversationHistory: [],
};
/** A request continuing `history`, whose last exchange `agy` saved as conversation `conv-9`. */
function resumeRequest(history: { role: string; content: string }[]) {
  const prior = { ...priorRequest, prompt: history[0]!.content };
  return {
    route: priorRequest.route,
    conversationHistory: history,
    nativeSessions: [nativeContinuation.completedNativeSession(prior, "antigravity", "conv-9", history[1]!.content)],
  };
}
const RESUME_REQUEST = resumeRequest(HISTORY);

const STREAM = [
  delta(0, "Hello ", "c-1"),
  tool(1, "RUNNING"),
  tool(1, "DONE", { output: "12 passing\nall good" }),
  line({ event: "step_update", step_update: { step_type: "tool", step_index: 2, state: "DONE", duration_seconds: 2.5, tool_info: { name: "write", parameters: { path: "a.txt" }, error: "denied", output: "" } } }),
  delta(3, "world"),
  success("Hello world", "c-1"),
].join("");

const scenarios: Scenario[] = [
  {
    name: "legacy default model streams a whole answer",
    models: LEGACY,
    request: { runtime: runtime("full-auto") },
    attempts: [{ chunks: [["stdout", STREAM.slice(0, 40)], ["stdout", STREAM.slice(40, 333)], ["stderr", "warming up\n"], ["stdout", STREAM.slice(333)]] }],
  },
  {
    name: "legacy model by a migrated id",
    models: LEGACY,
    request: { runtime: runtime("auto-edit"), route: { providerId: "google", modelId: "gemini-3.5-flash-high", backendKind: "antigravity-cli-auth" } },
    attempts: [{ chunks: [["stdout", success("ok")]] }],
  },
  {
    name: "legacy model with a reasoning level",
    models: LEGACY,
    request: { runtime: runtime("auto-edit"), route: { providerId: "google", modelId: "gemini-3.1-pro", backendKind: "antigravity-cli-auth", reasoning: "low" } },
    attempts: [{ chunks: [["stdout", success("ok")]], stopped: true }],
  },
  {
    name: "current family with a variant selector",
    models: CURRENT,
    request: { runtime: runtime("auto-edit"), route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth", reasoning: "low" } },
    attempts: [{ chunks: [["stdout", delta(0, "a")], ["stdout", delta(1, "b")], ["stdout", success("ab", "conv-2", false)]] }],
  },
  {
    name: "current singleton model",
    models: CURRENT,
    request: { runtime: runtime("suggest"), route: { providerId: "google", modelId: "claude-sonnet-4-6", backendKind: "antigravity-cli-auth" } },
    attempts: [{ chunks: [["stdout", success("fixed")]] }],
  },
  {
    name: "unknown model has no selector",
    models: CURRENT,
    request: { route: { providerId: "google", modelId: "gemini-9", backendKind: "antigravity-cli-auth" } },
    attempts: [],
  },
  {
    name: "unknown reasoning has no selector",
    models: CURRENT,
    request: { route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth", reasoning: "max" } },
    attempts: [],
  },
  {
    name: "reasoning on a fixed model has no selector",
    models: CURRENT,
    request: { route: { providerId: "google", modelId: "claude-sonnet-4-6", backendKind: "antigravity-cli-auth", reasoning: "high" } },
    attempts: [],
  },
  {
    name: "image attachments are refused",
    models: CURRENT,
    request: {
      imageAttachments: [{ path: "/tmp/a.png", mediaType: "image/png", name: "a.png", bytes: 12 }],
      route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth" },
    },
    attempts: [],
  },
  {
    name: "an empty image list is no attachment",
    models: CURRENT,
    request: { imageAttachments: [], runtime: runtime("full-auto"), route: { providerId: "google", modelId: "gpt-oss-120b-medium", backendKind: "antigravity-cli-auth" } },
    attempts: [{ chunks: [["stdout", success("fine")]] }],
  },
  {
    name: "a model descriptor replaces the list",
    models: CURRENT,
    request: {
      runtime: runtime("auto-edit"),
      modelDescriptor: antigravity.parseAgyModelsOutput("future-model-x  Future Model X")[0],
      route: { providerId: "google", modelId: "future-model-x", backendKind: "antigravity-cli-auth" },
    },
    attempts: [{ chunks: [["stdout", success("future")]] }],
  },
  {
    name: "provider-advertised effort is passed as a parameter",
    models: "claude-opus-4-6-thinking\tClaude Opus 4.6 (Thinking)",
    effort: { index: 0, output: EFFORT },
    request: { runtime: runtime("auto-edit"), route: { providerId: "google", modelId: "claude-opus-4-6-thinking", backendKind: "antigravity-cli-auth", reasoning: "low" } },
    attempts: [{ chunks: [["stdout", success("effort")]] }],
  },
  {
    name: "the default effort is not passed",
    models: "claude-opus-4-6-thinking\tClaude Opus 4.6 (Thinking)",
    effort: { index: 0, output: EFFORT },
    request: { runtime: runtime("auto-edit"), route: { providerId: "google", modelId: "claude-opus-4-6-thinking", backendKind: "antigravity-cli-auth", reasoning: "" } },
    attempts: [{ chunks: [["stdout", success("effort")]] }],
  },
  {
    name: "plan runs use plan mode",
    models: CURRENT,
    request: { runtime: runtime("full-auto"), runIntent: "plan", route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth" } },
    attempts: [{ chunks: [["stdout", success("plan")]] }],
  },
  {
    name: "history without a native session is replayed in the prompt",
    models: CURRENT,
    request: { runtime: runtime("auto-edit"), conversationHistory: HISTORY, route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth" } },
    attempts: [{ chunks: [["stdout", success("again", "conv-3")]] }],
  },
  {
    name: "a saved conversation is resumed",
    models: CURRENT,
    request: { runtime: runtime("auto-edit"), ...RESUME_REQUEST },
    attempts: [{ chunks: [["stdout", success("resumed", "conv-9")]] }],
  },
  {
    name: "a missing saved conversation is recovered fresh",
    models: CURRENT,
    request: { runtime: runtime("auto-edit"), ...RESUME_REQUEST },
    attempts: [
      { chunks: [["stderr", "Error: conversation conv-9 not found\n"]], result: failed("Error: conversation conv-9 not found\n"), stopped: true },
      { chunks: [["stdout", success("fresh", "conv-10")]] },
    ],
  },
  {
    name: "a missing conversation reported by the stream is recovered",
    models: CURRENT,
    request: { runtime: runtime("auto-edit"), ...RESUME_REQUEST },
    attempts: [
      { chunks: [["stdout", line({ event: "result", result: { status: "FAILED", error: "Session conv-9 does not exist" } })]] },
      { chunks: [["stdout", success("fresh")]] },
    ],
  },
  {
    name: "a classified failure is not taken for a missing conversation",
    models: CURRENT,
    request: { runtime: runtime("auto-edit"), ...RESUME_REQUEST },
    attempts: [{ result: failed("Error: 401 unauthorized: conversation not found\n") }],
  },
  {
    name: "an older CLI is retried without --mode",
    models: LEGACY,
    request: { runtime: runtime("auto-edit") },
    attempts: [
      { result: failed("Error: unknown flag: --mode\n") },
      { chunks: [["stderr", "tool write_file requires approval\n"], ["stdout", success("Hello back!")]] },
    ],
  },
  {
    name: "resume and mode retries combine",
    models: CURRENT,
    request: { runtime: runtime("full-auto"), ...RESUME_REQUEST },
    attempts: [
      { result: failed("no conversation found with session id conv-9"), stopped: true },
      { result: failed("flag provided but not defined: -mode"), stopped: true },
      { chunks: [["stdout", success("third")]] },
    ],
  },
  {
    name: "a productive attempt is not retried without --mode",
    models: CURRENT,
    request: { runtime: runtime("auto-edit"), route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth" } },
    attempts: [{ chunks: [["stdout", delta(0, "partial")]], result: failed("Error: unknown flag: --mode\n") }],
  },
  {
    name: "native permission refusals are reported",
    models: CURRENT,
    request: { runtime: runtime("auto-edit"), route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth" } },
    attempts: [
      {
        chunks: [
          ["stderr", "Permission denied by policy\n"],
          ["stderr", "soft-denied: write\n"],
          ["stderr", "nothing to see\n"],
          ["stdout", success("done")],
        ],
      },
    ],
  },
  {
    name: "malformed output stops the process",
    models: CURRENT,
    request: { route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth" } },
    attempts: [{ chunks: [["stdout", delta(0, "ok")], ["stdout", '{"event":\n'], ["stdout", delta(1, "late")]], hang: true, stopped: true }],
  },
  {
    name: "malformed output after a timeout reports the timeout",
    models: CURRENT,
    request: {
      providerConfig: { executionTimeoutMs: 90_000 },
      route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth" },
    },
    attempts: [{ result: { status: "timeout", exitCode: null, stdout: "{bad\n", stderr: "", durationMs: 90_004, userMessage: "agy timed out." } }],
  },
  {
    name: "an oversized record stops the process",
    models: CURRENT,
    request: { route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth" } },
    attempts: [{ chunks: [["stdout", { repeat: "x", count: 9_000_000 }]], hang: true }],
  },
  {
    name: "a cancelled result ends quietly",
    models: CURRENT,
    request: { route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth" } },
    attempts: [{ chunks: [["stdout", delta(0, "x")]], result: { status: "canceled", exitCode: null, stdout: "", stderr: "", userMessage: "Canceled." } }],
  },
  {
    name: "a failed result in the stream is reported",
    models: CURRENT,
    request: { route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth" } },
    attempts: [{ chunks: [["stdout", line({ event: "result", result: { status: "FAILED", error: "429 quota exceeded, retry later" } })]] }],
  },
  {
    name: "a failed status without an error names the status",
    models: CURRENT,
    request: { route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth" } },
    attempts: [{ chunks: [["stdout", line({ event: "result", result: { status: 3 } })]] }],
  },
  {
    name: "a non-zero exit without output uses the runner message",
    models: CURRENT,
    request: { route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth" } },
    attempts: [{ result: failed("auth error", "", 2) }],
  },
  {
    name: "plain output is the answer",
    models: CURRENT,
    request: { route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth" } },
    attempts: [{ result: ok("Hello back!\nSecond line\n") }],
  },
  {
    name: "records without a result fail",
    models: CURRENT,
    request: { route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth" } },
    attempts: [{ chunks: [["stdout", delta(0, "half")]] }],
  },
  {
    name: "a rejected attempt is reported",
    models: CURRENT,
    request: { route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth" } },
    attempts: [{ chunks: [["stdout", delta(0, "x")]], reject: "pipe broke" }],
  },
  {
    name: "a launcher that refuses to start is reported",
    models: CURRENT,
    request: { route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth" } },
    attempts: [{ launchError: "Executable must not contain shell syntax." }],
  },
  {
    name: "a retry that cannot start is reported",
    models: LEGACY,
    request: { runtime: runtime("auto-edit") },
    attempts: [{ result: failed("Error: unknown flag: --mode\n") }, { launchError: "spawn refused" }],
  },
  {
    name: "a Windows batch file runs through cmd.exe",
    models: LEGACY,
    executable: "agy.cmd",
    platform: "win32",
    request: { runtime: runtime("full-auto") },
    attempts: [{ chunks: [["stdout", success("windows")]] }],
  },
  {
    name: "a Windows batch file refuses an unsafe prompt",
    models: LEGACY,
    executable: "agy.cmd",
    platform: "win32",
    request: { prompt: "use 50% & more" },
    attempts: [],
  },
  {
    name: "a Windows batch file refuses an unsafe retry",
    models: CURRENT,
    executable: "agy.cmd",
    platform: "win32",
    request: {
      runtime: runtime("auto-edit"),
      ...resumeRequest([
        { role: "user", content: "share 50%" },
        { role: "assistant", content: "done" },
      ]),
    },
    attempts: [{ result: failed("Error: conversation conv-9 not found\n") }],
  },
  {
    name: "a cancelled run stops its process and reports nothing more",
    models: CURRENT,
    request: { route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth" } },
    attempts: [{ chunks: [["stdout", delta(0, "one ")], ["stdout", delta(1, "two ")], ["stdout", delta(2, "three")]], hang: true, stopped: true }],
    cancelAfter: 2,
  },
  {
    name: "a run cancelled at once",
    models: CURRENT,
    request: { route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth" } },
    attempts: [{ chunks: [["stdout", delta(0, "never")]], hang: true }],
    cancelAtStart: true,
  },
  {
    name: "a cancel after the last chunk wins over the result",
    models: CURRENT,
    request: { route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth" } },
    attempts: [{ chunks: [["stdout", success("first")], ["stdout", delta(5, "late")]] }],
    cancelAfter: 2,
  },
  {
    name: "a cancel after the answer changes nothing",
    models: CURRENT,
    request: { route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth" } },
    attempts: [{ chunks: [["stdout", success("first")]], stopped: true }],
    cancelAtEnd: true,
  },
  {
    name: "a task deadline bounds the attempt",
    models: CURRENT,
    request: {
      providerConfig: { executionTimeoutMs: 90_000 },
      route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth" },
    },
    attempts: [{ result: { status: "timeout", exitCode: null, stdout: "", stderr: "", durationMs: 90_012, userMessage: "agy timed out." } }],
  },
  {
    name: "an unusable task deadline is ignored",
    models: CURRENT,
    request: {
      providerConfig: { executionTimeoutMs: 1.5 },
      route: { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth" },
    },
    attempts: [{ chunks: [["stdout", success("ok")]] }],
  },
];

const tick = () => new Promise<void>((resolve) => setImmediate(resolve));
const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));
const expand = (text: Chunk[1]) => (typeof text === "string" ? text : text.repeat.repeat(text.count));

function baseRequest(overrides: Record<string, unknown> = {}) {
  return {
    prompt: "say hello back",
    route: { providerId: "google", modelId: antigravity.ANTIGRAVITY_DEFAULT_MODEL_ID, backendKind: "antigravity-cli-auth" },
    runtime: runtime("auto-edit"),
    workspaceRoot: "/tmp/agy-workspace",
    ...overrides,
  };
}

const results: unknown[] = [];
for (const scenario of scenarios) {
  clock = CLOCK_START;
  let models = antigravity.parseAgyModelsOutput(scenario.models);
  if (scenario.effort)
    models = models.map((model: unknown, index: number) =>
      index === scenario.effort!.index ? antigravity.applyAgyEffortMetadata(model, scenario.effort!.output) : model,
    );
  const request = baseRequest(scenario.request);
  const events: unknown[] = [];
  let stopped: boolean | null = null;
  const handlers = {
    onResponse: (text: string) => events.push(["response", text]),
    onError: (message: string, detail?: string, failure?: unknown) => events.push(["error", message, detail ?? null, failure ?? null]),
    onProgress: (update: { id: string; source: string; text: string }) => events.push(["progress", update.id, update.source, update.text]),
    onAssistantDelta: (text: string) => events.push(["delta", text]),
    onFinalAnswerObserved: (text: string) => events.push(["final", text]),
    onToolActivity: (activity: unknown) => events.push(["tool", activity]),
    onNativeSession: (reference: unknown) => events.push(["nativeSession", reference]),
    onContextUsage: (usage: unknown) => events.push(["usage", usage]),
    onRunControl: (control: { stopped: Promise<void> }) => {
      stopped = false;
      events.push(["runControl"]);
      void control.stopped.then(() => {
        stopped = true;
      });
    },
  };
  const specs: unknown[] = [];
  let delivered = 0;
  let cancel: (() => void) | undefined;
  let attemptIndex = 0;
  const runner = (spec: Record<string, unknown>, streams: { onStdout?: (chunk: string) => void; onStderr?: (chunk: string) => void }) => {
    const attempt = scenario.attempts[attemptIndex++];
    if (!attempt) throw new Error(`scenario ${scenario.name} has no attempt ${attemptIndex}`);
    const entry = {
      executable: spec.executable,
      args: spec.args,
      cwd: spec.cwd,
      env: isDeepStrictEqual(spec.env, process.env) ? "inherited" : (spec.env ?? null),
      timeoutMs: spec.timeoutMs ?? null,
      capture: spec.capture ?? null,
      cancels: 0,
    };
    specs.push(entry);
    if (attempt.launchError) throw new Error(attempt.launchError);
    let resolveResult!: (value: unknown) => void;
    let rejectResult!: (error: Error) => void;
    const result = new Promise((resolve, reject) => {
      resolveResult = resolve;
      rejectResult = reject;
    });
    let resolveStopped: (() => void) | undefined;
    const stoppedPromise = attempt.stopped
      ? new Promise<void>((resolve) => {
          resolveStopped = resolve;
        })
      : undefined;
    let settled = false;
    const settle = (value: Record<string, unknown>) => {
      if (settled) return;
      settled = true;
      if (attempt.reject) rejectResult(new Error(attempt.reject));
      else
        resolveResult({
          status: "completed",
          exitCode: 0,
          signal: null,
          stdout: "",
          stderr: "",
          startedAt: 0,
          endedAt: 0,
          durationMs: 0,
          userMessage: "Command completed.",
          ...value,
        });
      resolveStopped?.();
    };
    void (async () => {
      for (const [stream, text] of attempt.chunks ?? []) {
        await tick();
        if (settled) break;
        (stream === "stdout" ? streams.onStdout : streams.onStderr)?.(expand(text));
        delivered++;
        if (delivered === scenario.cancelAfter) cancel?.();
      }
      await tick();
      if (!attempt.hang) settle(attempt.result ?? ok());
    })();
    return {
      child: null,
      result,
      stopped: stoppedPromise,
      cancel: () => {
        entry.cancels++;
        if (attempt.hang) settle({ status: "canceled", exitCode: null, userMessage: "Canceled." });
      },
    };
  };
  let thrown: string | null = null;
  try {
    cancel = antigravity.runAntigravityWithRunner(
      request,
      handlers,
      runner,
      scenario.executable ?? "agy",
      scenario.platform ?? "linux",
      models,
    );
    if (scenario.cancelAtStart) cancel?.();
  } catch (error) {
    thrown = (error as Error).message;
  }
  await sleep(40);
  if (scenario.cancelAtEnd) {
    cancel?.();
    await sleep(10);
  }
  results.push({
    name: scenario.name,
    models,
    executable: scenario.executable ?? "agy",
    platform: scenario.platform ?? "linux",
    request,
    attempts: scenario.attempts,
    cancelAfter: scenario.cancelAfter ?? null,
    cancelAtStart: scenario.cancelAtStart ?? false,
    cancelAtEnd: scenario.cancelAtEnd ?? false,
    events,
    specs,
    thrown,
    stopped,
    clock,
  });
}

writeGolden("core", "antigravity_runs.json", { runtime: runtimeInfo(), clockStart: CLOCK_START, step: 7, scenarios: results });

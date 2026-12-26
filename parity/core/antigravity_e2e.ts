/**
 * Goldens for the Google runtime end to end: route validation, model discovery and refresh,
 * reasoning probes and runs, against a fake `agy` (a Node script) found through
 * `AGY_EXECUTABLE`, on a search path that holds only `node` and system folders. No real
 * provider tool runs.
 *
 * Each scenario starts from a forgotten route and an empty model catalog, and plays a list of
 * actions on the runtime; two of them refresh the shared catalog through the runtime and read
 * it back, to see when a reasoning probe may amend the catalog's copy. Recorded per action: its result (or every handler call of a run, process lifecycle events
 * kept apart, execution diagnostics left out), and every command the fake was started with:
 * arguments, working folder, standard input and whether the parent's environment reached it.
 * Paths are written as `<ROOT>`, `<FAKE>` and `<PROJECT>`; times as `<TIME>`. Two actions run
 * the checks with their 10-second limits cut to 1.5 s by a wrapper that records the limit it
 * was given.
 *
 * A freshly written executable can take most of a second to start the first time on macOS, so
 * each fake is started once with `--warm-up` (which it answers by exiting) before its actions.
 *
 * The fake's source is stored in the golden, so the Rust test starts the same script.
 *
 * Left out: the reference refused to validate a route whose reasoning level the model does not
 * take. Ubume drops the level in the run, so it accepts such a route. Of those results only the
 * provider, the backend and the diagnostics are recorded; `status`, `message` and `failure` are
 * not.
 */
import { execFileSync } from "node:child_process";
import { chmodSync, mkdirSync, readFileSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { isolate, load, runtimeInfo, writeGolden } from "../lib.ts";

const ROOT = isolate();
const BIN = join(ROOT, "bin");
mkdirSync(BIN, { recursive: true });
const node = Bun.which("node");
if (!node) throw new Error("node is needed for the fake agy");
symlinkSync(node, join(BIN, "node"));
process.env.PATH = `${BIN}:/usr/bin:/bin`;
delete process.env.AGY_EXECUTABLE;
delete process.env.AGY_MODEL;
process.env.UBUME_AGY_MARK = "inherited";
for (const name of ["agy", "gemini", "antigravity", "where.exe"])
  if (Bun.which(name, { PATH: process.env.PATH })) throw new Error(`${name} resolves on the sandbox path`);
const PROJECT = join(ROOT, "project");

const antigravity = await load("src/core/providerRuntime/antigravity.ts");
const commandRunner = await load("src/core/process/commandRunner.ts");
const modelCache = await load("src/core/models/modelCache.ts");
const modelCatalog = await load("src/core/models/modelCatalog.ts");
const runtimeConfig = await load("src/config/runtimeConfig.ts");
const nativeContinuation = await load("src/core/providerRuntime/nativeContinuation.ts");

const FAKE_AGY = String.raw`
const fs = require("node:fs");
const argv = process.argv.slice(2);
if (argv[0] === "--warm-up") process.exit(0);
let stdin;
try {
  stdin = fs.readFileSync(0, "utf8");
} catch (error) {
  stdin = "<" + error.code + ">";
}
log({ argv, cwd: process.cwd(), pid: process.pid, mark: process.env.UBUME_AGY_MARK ?? null, agyModel: process.env.AGY_MODEL ?? null, stdin });
const has = (flag) => argv.includes(flag);
const after = (flag) => argv[argv.indexOf(flag) + 1];
const play = (steps) => {
  let delay = 0;
  for (const step of steps) {
    delay += step.delay ?? 0;
    setTimeout(() => {
      if (step.out) process.stdout.write(step.out);
      if (step.err) process.stderr.write(step.err);
      if (step.exit !== undefined) process.exitCode = step.exit;
      if (step.hang) setInterval(() => {}, 1000);
    }, delay);
  }
};
const HELP = "Usage: agy [options]\n  --model <id>\n  --conversation <id>\n  -p, --print <prompt>\n";
if (has("--help")) {
  const help = scenario.help ?? "agy";
  if (help === "agy") play([{ out: HELP, exit: 0 }]);
  else if (help === "gemini") play([{ out: "Usage: gemini [options]\n  --model <id>\n  -p <prompt>\n", exit: 0 }]);
  else if (help === "hang") play([{ out: HELP, hang: true }]);
  else play([{ err: "help is broken\n", exit: 3 }]);
} else if (argv[0] === "models") {
  const countPath = logPath + ".models";
  let count = 0;
  try {
    count = Number(fs.readFileSync(countPath, "utf8")) || 0;
  } catch {}
  fs.writeFileSync(countPath, String(count + 1));
  const sequence = scenario.modelsSequence;
  play(sequence ? sequence[Math.min(count, sequence.length - 1)] : (scenario.models ?? [{ exit: 0 }]));
} else if (after("-p") === "/effort") {
  const probe = (scenario.effort ?? {})[after("--model")];
  play(probe ?? [{ err: "effort is not available\n", exit: 1 }]);
} else {
  const run = (scenario.runs ?? []).find(
    (candidate) =>
      (candidate.conversation === undefined || candidate.conversation === has("--conversation")) &&
      (candidate.mode === undefined || candidate.mode === has("--mode")),
  );
  play(run ? run.steps : [{ err: "no scripted run\n", exit: 9 }]);
}
`;

const MODELS = [
  "gemini-3.7-flash-high  Gemini 3.7 Flash (High)",
  "gemini-3.7-flash-medium  Gemini 3.7 Flash (Medium)",
  "gemini-3.7-flash-low  Gemini 3.7 Flash (Low)",
  "claude-sonnet-4-6  Claude Sonnet 4.6 (Thinking)",
  "claude-opus-4-6-thinking  Claude Opus 4.6 (Thinking)",
  "gpt-oss-120b-medium  GPT-OSS 120B (Medium)",
].join("\n");
const listed = [{ out: `${MODELS}\n`, exit: 0 }];
const effort = (available: string[], current: string) => [
  { out: `${JSON.stringify({ command: { name: "effort", data: { adjustable: true, current, available } }, num_turns: 0 })}\n`, exit: 0 },
];
const fixedEffort = [{ out: `${JSON.stringify({ command: { name: "effort", data: { adjustable: false } } })}\n`, exit: 0 }];
const line = (record: unknown) => `${JSON.stringify(record)}\n`;
const delta = (index: number, text: string) =>
  line({ event: "step_update", conversation_id: "conv-live", step_update: { step_type: "agent_response", step_index: index, text_delta: text } });
const result = (response: string) =>
  line({ event: "result", result: { status: "SUCCESS", response, conversation_id: "conv-live", usage: { input_tokens: 900, output_tokens: 12 } } });
const answer = (text: string) => [{ out: delta(0, text) }, { delay: 20, out: result(text), exit: 0 }];

const HISTORY = [
  { role: "user", content: "first question" },
  { role: "assistant", content: "first answer" },
];
const GEMINI = { providerId: "google", modelId: "gemini-3.7-flash", backendKind: "antigravity-cli-auth" };
/** A list with a model whose reasoning control is unknown and whose label does not say "Thinking". */
const FUTURE_MODELS = [
  "gemini-3.7-flash-high  Gemini 3.7 Flash (High)",
  "gemini-3.7-flash-low  Gemini 3.7 Flash (Low)",
  "claude-future-99  Claude Future 99",
].join("\n");
const FUTURE = { providerId: "google", modelId: "claude-future-99", backendKind: "antigravity-cli-auth" };

type Action =
  | { kind: "validate"; route?: Record<string, unknown>; configured?: string; forceRefresh?: boolean }
  | { kind: "validateDirect"; shortened?: boolean; forceRefresh?: boolean }
  | { kind: "discover" }
  | { kind: "refresh"; currentModel?: string }
  | { kind: "configured" }
  | { kind: "catalogRefresh" }
  | { kind: "catalog" }
  | { kind: "label"; id: string }
  | { kind: "run"; request?: Record<string, unknown>; cancelOnDelta?: boolean; resume?: boolean };

interface Scenario {
  name: string;
  /** What `AGY_EXECUTABLE` names: the fake, a missing file, a fake called `gemini`, or nothing. */
  executable: "fake" | "missing" | "gemini" | "unset";
  fake?: Record<string, unknown>;
  cache?: string;
  actions: Action[];
}

const scenarios: Scenario[] = [
  {
    name: "agy is not installed",
    executable: "unset",
    actions: [{ kind: "validate" }, { kind: "configured" }, { kind: "refresh" }, { kind: "discover" }, { kind: "run" }],
  },
  {
    name: "AGY_EXECUTABLE names a missing file",
    executable: "missing",
    actions: [{ kind: "validate" }, { kind: "validate", configured: "relative/agy" }],
  },
  {
    name: "the removed Gemini CLI is refused",
    executable: "gemini",
    fake: {},
    actions: [{ kind: "validate" }, { kind: "refresh" }],
  },
  {
    name: "a tool without the Antigravity interface is refused",
    executable: "fake",
    fake: { help: "gemini" },
    actions: [{ kind: "validate" }, { kind: "refresh" }],
  },
  {
    name: "a failing help command is refused",
    executable: "fake",
    fake: { help: "broken" },
    actions: [{ kind: "validate" }],
  },
  {
    name: "agy is not signed in",
    executable: "fake",
    fake: { models: [{ err: "Error: not logged in. Run `agy login` first.\n", exit: 1 }] },
    actions: [{ kind: "validate" }, { kind: "configured" }, { kind: "refresh" }],
  },
  {
    name: "agy lists models and runs",
    executable: "fake",
    fake: {
      models: listed,
      runs: [
        {
          steps: [
            { err: "loading\n" },
            { delay: 20, out: delta(0, "Hello ") },
            { delay: 20, out: delta(1, "world") },
            { delay: 20, out: result("Hello world"), exit: 0 },
          ],
        },
      ],
    },
    actions: [
      { kind: "validate", route: { ...GEMINI, reasoning: "low" } },
      { kind: "configured" },
      { kind: "validate", route: { ...GEMINI, reasoning: "low" } },
      { kind: "discover" },
      { kind: "label", id: "claude-sonnet-4-6" },
      { kind: "label", id: "gemini-3.5-flash-high" },
      { kind: "run", request: { route: { ...GEMINI, reasoning: "low" } } },
    ],
  },
  {
    name: "an empty model list is still a verified answer",
    executable: "fake",
    fake: { models: [{ out: "\n", exit: 0 }] },
    actions: [{ kind: "validate" }, { kind: "discover" }],
  },
  {
    name: "garbage from agy models",
    executable: "fake",
    fake: { models: [{ out: "??? nothing useful\n", exit: 0 }] },
    actions: [{ kind: "validate" }, { kind: "discover" }],
  },
  {
    name: "garbage from agy models with a saved list",
    executable: "fake",
    fake: { models: [{ out: "??? nothing useful\n", exit: 0 }], runs: [{ steps: answer("from cache") }] },
    cache: MODELS,
    actions: [
      { kind: "validate" },
      { kind: "validate", route: { providerId: "google", modelId: "gemini-9", backendKind: "antigravity-cli-auth" } },
      { kind: "discover" },
      { kind: "refresh" },
      { kind: "run" },
    ],
  },
  {
    name: "a model that is not listed",
    executable: "fake",
    fake: { models: listed },
    actions: [
      { kind: "validate", route: { providerId: "google", modelId: "gemini-9", backendKind: "antigravity-cli-auth" } },
      { kind: "validate", route: { ...GEMINI, reasoning: "max" } },
      { kind: "validate", route: { providerId: "google", modelId: "gpt-oss-120b-medium", backendKind: "antigravity-cli-auth", reasoning: "high" } },
    ],
  },
  {
    name: "a thinking model's effort is probed",
    executable: "fake",
    fake: {
      models: listed,
      effort: {
        "claude-opus-4-6-thinking": effort(["low", "medium", "high"], "medium"),
        "claude-sonnet-4-6": fixedEffort,
      },
      runs: [{ steps: answer("probed") }],
    },
    actions: [
      { kind: "validate", route: { providerId: "google", modelId: "claude-opus-4-6-thinking", backendKind: "antigravity-cli-auth", reasoning: "low" } },
      { kind: "discover" },
      { kind: "validate", route: { providerId: "google", modelId: "claude-sonnet-4-6", backendKind: "antigravity-cli-auth", reasoning: "high" } },
      { kind: "run", request: { route: { providerId: "google", modelId: "claude-opus-4-6-thinking", backendKind: "antigravity-cli-auth", reasoning: "low" } } },
    ],
  },
  {
    name: "a refresh probes thinking models and the current model",
    executable: "fake",
    fake: {
      models: listed,
      effort: {
        "claude-opus-4-6-thinking": effort(["low", "high"], "high"),
        "claude-sonnet-4-6": fixedEffort,
        "gpt-oss-120b-medium": effort(["medium"], "medium"),
      },
    },
    actions: [{ kind: "refresh", currentModel: "gpt-oss-120b-medium" }, { kind: "discover" }, { kind: "configured" }],
  },
  {
    name: "a hanging help command times out",
    executable: "fake",
    fake: { help: "hang" },
    actions: [{ kind: "validateDirect", shortened: true }],
  },
  {
    name: "a hanging model list times out",
    executable: "fake",
    fake: { models: [{ out: "gemini-3.7-flash-high  Gemini 3.7 Flash (High)\n", hang: true }] },
    actions: [{ kind: "validateDirect", shortened: true }, { kind: "configured" }],
  },
  {
    name: "a direct validation reuses the session",
    executable: "fake",
    fake: { models: listed },
    actions: [
      { kind: "validateDirect" },
      { kind: "validateDirect" },
      { kind: "validateDirect", forceRefresh: true },
    ],
  },
  {
    name: "a run is cancelled while agy works",
    executable: "fake",
    fake: { models: listed, runs: [{ steps: [{ out: delta(0, "partial ") }, { delay: 10, hang: true }] }] },
    actions: [{ kind: "run", cancelOnDelta: true }],
  },
  {
    name: "a missing saved conversation is recovered",
    executable: "fake",
    fake: {
      models: listed,
      runs: [
        { conversation: true, steps: [{ err: "Error: conversation conv-9 not found\n", exit: 1 }] },
        { conversation: false, steps: answer("recovered") },
      ],
    },
    actions: [{ kind: "run", resume: true }],
  },
  {
    name: "an older agy without --mode",
    executable: "fake",
    fake: {
      models: listed,
      runs: [
        { mode: true, steps: [{ err: "Error: unknown flag: --mode\n", exit: 2 }] },
        { mode: false, steps: [{ err: "a tool requires approval\n" }, { delay: 20, out: result("old cli"), exit: 0 }] },
      ],
    },
    actions: [{ kind: "run", request: { runtime: { mode: "suggest" } } }],
  },
  {
    name: "a failing run",
    executable: "fake",
    fake: { models: listed, runs: [{ steps: [{ out: delta(0, "x") }, { delay: 10, err: "fatal: quota exceeded (429)\n", exit: 1 }] }] },
    actions: [{ kind: "run" }],
  },
  {
    name: "a probe amends the catalog's own copy of a model",
    executable: "fake",
    fake: {
      modelsSequence: [[{ out: `${FUTURE_MODELS}\n`, exit: 0 }], [{ err: "agy: service unavailable\n", exit: 1 }]],
      effort: { "claude-future-99": effort(["low", "medium", "high"], "medium") },
    },
    actions: [
      { kind: "validate", route: FUTURE },
      { kind: "catalogRefresh" },
      { kind: "validate", route: { ...FUTURE, reasoning: "low" } },
      { kind: "catalog" },
      { kind: "discover" },
    ],
  },
  {
    name: "a probe leaves the catalog's refreshed copies alone",
    executable: "fake",
    fake: {
      models: [{ out: `${FUTURE_MODELS}\n`, exit: 0 }],
      effort: { "claude-future-99": effort(["low", "medium", "high"], "medium") },
    },
    actions: [
      { kind: "validate", route: FUTURE },
      { kind: "catalogRefresh" },
      { kind: "validate", route: { ...FUTURE, reasoning: "low" } },
      { kind: "catalog" },
      { kind: "discover" },
    ],
  },
  // The "older agy without --mode" scenario above runs in plan mode (suggest), which now fails
  // closed; these keep the retry itself and the leading-dash prompt covered.
  {
    name: "an older agy without --mode outside plan mode",
    executable: "fake",
    fake: {
      models: listed,
      runs: [
        { mode: true, steps: [{ err: "Error: unknown flag: --mode\n", exit: 2 }] },
        { mode: false, steps: [{ err: "a tool requires approval\n" }, { delay: 20, out: result("old cli"), exit: 0 }] },
      ],
    },
    actions: [{ kind: "run" }],
  },
  {
    name: "a prompt that starts with a dash",
    executable: "fake",
    fake: { models: listed, runs: [{ steps: answer("dashed") }] },
    actions: [{ kind: "run", request: { prompt: "--dangerously-do-something" } }],
  },
];

function normalize(value: unknown, fakeDir: string): unknown {
  if (typeof value === "string")
    return value.split(fakeDir).join("<FAKE>").split(PROJECT).join("<PROJECT>").split(ROOT).join("<ROOT>");
  if (Array.isArray(value)) return value.map((item) => normalize(item, fakeDir));
  if (value && typeof value === "object")
    return Object.fromEntries(
      Object.entries(value).map(([key, item]) => [
        key,
        ["verifiedAt", "startedAt", "completedAt"].includes(key) && typeof item === "number" ? "<TIME>" : normalize(item, fakeDir),
      ]),
    );
  return value;
}

/** What the catalog holds for Google: whether it is verified, and the models. */
function catalogView(snapshot: { freshness?: string; refreshState?: string; models: unknown[] } | undefined) {
  if (!snapshot) return null;
  return { freshness: snapshot.freshness ?? null, refreshState: snapshot.refreshState ?? null, models: snapshot.models };
}

function baseRequest(overrides: Record<string, unknown> = {}) {
  const { runtime: runtimeOverride, ...rest } = overrides as { runtime?: Record<string, unknown> };
  return {
    prompt: "say hello back",
    route: GEMINI,
    runtime: { ...runtimeConfig.resolveRuntimeConfig(runtimeConfig.normalizeRuntimeConfig({})), mode: "auto-edit", ...runtimeOverride },
    workspaceRoot: PROJECT,
    ...rest,
  };
}

const results: unknown[] = [];
let fakeIndex = 0;
for (const scenario of scenarios) {
  antigravity.resetAntigravityRouteValidationCacheForTests();
  modelCatalog.providerCatalog.invalidate("google");
  const fakeDir = join(ROOT, `fake-${++fakeIndex}`);
  mkdirSync(fakeDir, { recursive: true });
  const logPath = join(fakeDir, "log.jsonl");
  writeFileSync(logPath, "");
  const fakeName = scenario.executable === "gemini" ? "gemini" : "agy";
  const fakePath = join(fakeDir, fakeName);
  writeFileSync(
    fakePath,
    [
      "#!/usr/bin/env node",
      `const scenario = ${JSON.stringify(scenario.fake ?? {})};`,
      `const logPath = ${JSON.stringify(logPath)};`,
      'const log = (entry) => require("node:fs").appendFileSync(logPath, JSON.stringify(entry) + "\\n");',
      FAKE_AGY,
    ].join("\n"),
  );
  chmodSync(fakePath, 0o700);
  execFileSync(fakePath, ["--warm-up"], { stdio: "ignore" });
  if (scenario.executable === "unset") delete process.env.AGY_EXECUTABLE;
  else if (scenario.executable === "missing") process.env.AGY_EXECUTABLE = join(ROOT, "missing-agy");
  else process.env.AGY_EXECUTABLE = fakePath;
  writeFileSync(join(process.env.HOME!, ".ubume-model-cache.json"), "");
  if (scenario.cache)
    modelCache.saveCachedProviderModels("google", { discoveredAt: 1_700_000_000_000, models: antigravity.parseAgyModelsOutput(scenario.cache) });

  const outcomes: unknown[] = [];
  for (const action of scenario.actions) {
    const logBefore = readFileSync(logPath, "utf8").split("\n").filter(Boolean).length;
    let outcome: Record<string, unknown> = { kind: action.kind };
    if (action.kind === "validate") {
      outcome.result = await antigravity.antigravityRuntime.validateRoute({
        route: action.route ?? GEMINI,
        workspaceRoot: PROJECT,
        antigravityCommandPath: action.configured,
        forceRefresh: action.forceRefresh,
      });
      const result = outcome.result as Record<string, unknown>;
      if (String(result.message).startsWith("Google has no supported selector")) {
        const { status: _status, message: _message, failure: _failure, ...holds } = result;
        outcome.result = holds;
      }
    } else if (action.kind === "validateDirect") {
      const limits: unknown[] = [];
      const runCommandImpl = action.shortened
        ? (spec: Record<string, unknown>, handlers: unknown) => {
            limits.push(spec.timeoutMs ?? null);
            return commandRunner.runCommand({ ...spec, timeoutMs: 1500 }, handlers);
          }
        : undefined;
      outcome.result = await antigravity.validateAntigravityRoute({ cwd: PROJECT, runCommandImpl, forceRefresh: action.forceRefresh });
      if (action.shortened) outcome.limits = limits;
    } else if (action.kind === "discover") {
      outcome.result = antigravity.antigravityRuntime.discoverModels();
    } else if (action.kind === "refresh") {
      outcome.result = await antigravity.antigravityRuntime.refreshModels({
        cwd: PROJECT,
        providerConfig: action.currentModel ? { currentModel: action.currentModel } : undefined,
      });
    } else if (action.kind === "catalogRefresh") {
      outcome.result = catalogView(await modelCatalog.providerCatalog.refresh(antigravity.antigravityRuntime, { cwd: PROJECT }));
    } else if (action.kind === "catalog") {
      outcome.result = catalogView(modelCatalog.providerCatalog.get("google"));
    } else if (action.kind === "configured") {
      outcome.result = antigravity.antigravityRuntime.isRouteConfigured();
    } else if (action.kind === "label") {
      outcome.id = action.id;
      outcome.result = antigravity.getAntigravityModelLabel(action.id);
    } else if (action.kind === "run") {
      const request: Record<string, unknown> = baseRequest(action.request);
      if (action.resume) {
        const prior = { prompt: HISTORY[0]!.content, route: request.route, conversationHistory: [] };
        request.conversationHistory = HISTORY;
        request.nativeSessions = [nativeContinuation.completedNativeSession(prior, "antigravity", "conv-9", HISTORY[1]!.content)];
      }
      outcome.request = request;
      outcome.cancelOnDelta = action.cancelOnDelta ?? false;
      const events: unknown[] = [];
      const lifecycle: unknown[] = [];
      let cancel: (() => void) | undefined;
      let stopped: Promise<void> | undefined;
      let cancelled = false;
      await new Promise<void>((resolve) => {
        const handlers = {
          onResponse: (text: string) => {
            events.push(["response", text]);
            resolve();
          },
          onError: (message: string, detail?: string, failure?: unknown) => {
            events.push(["error", message, detail ?? null, failure ?? null]);
            resolve();
          },
          onProgress: (update: { id: string; source: string; text: string }) => events.push(["progress", update.id, update.source, update.text]),
          onAssistantDelta: (text: string) => {
            events.push(["delta", text]);
            if (action.cancelOnDelta && !cancelled) {
              cancelled = true;
              cancel?.();
              resolve();
            }
          },
          onFinalAnswerObserved: (text: string) => events.push(["final", text]),
          onToolActivity: (activity: unknown) => events.push(["tool", activity]),
          onNativeSession: (reference: unknown) => events.push(["nativeSession", reference]),
          onContextUsage: (usage: unknown) => events.push(["usage", usage]),
          onProcessLifecycle: (event: string) => lifecycle.push(event),
          onRunControl: (control: { stopped: Promise<void> }) => {
            events.push(["runControl"]);
            stopped = control.stopped;
          },
        };
        cancel = antigravity.antigravityRuntime.run(request, handlers);
      });
      await stopped;
      await new Promise((resolve) => setTimeout(resolve, 50));
      outcome.events = events;
      outcome.lifecycle = lifecycle;
    }
    const entries = readFileSync(logPath, "utf8")
      .split("\n")
      .filter(Boolean)
      .slice(logBefore)
      .map((entry) => {
        const { pid: _pid, ...rest } = JSON.parse(entry);
        return rest;
      });
    // The refresh starts its probes together, so they reach the log in any order: they go last,
    // sorted, which the replaying test does to the port's as well.
    const isProbe = (entry: { argv: string[] }) => entry.argv.includes("/effort");
    const sortKey = (entry: object) => JSON.stringify(entry);
    outcome.commands = [
      ...entries.filter((entry) => !isProbe(entry)),
      ...entries.filter(isProbe).sort((left, right) => (sortKey(left) < sortKey(right) ? -1 : 1)),
    ];
    outcomes.push(normalize(outcome, fakeDir));
  }
  results.push({ name: scenario.name, executable: scenario.executable, fake: scenario.fake ?? null, cache: scenario.cache ?? null, actions: scenario.actions, outcomes });
}

writeGolden("core", "antigravity_e2e.json", { runtime: runtimeInfo(), fakeSource: FAKE_AGY, scenarios: results });

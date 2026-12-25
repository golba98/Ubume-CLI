/**
 * Goldens for `ubume_core::session::app_session`: long random action sequences through the
 * reference's `reduceSessionState`, weighted towards realistic runs (prompts, interleaved
 * reply, plan, tool, file and thinking updates, final answers, interrupts, failures,
 * retries, resumes, clears, input history, shell commands), with plenty of actions that do
 * not apply in the current state (stale runs and turns, duplicate finalizes, wrong shells).
 *
 * Each step records the action, the clock reading before it (the clock moves on every
 * read), and a digest of the canonical JSON of the whole session state after it. The first
 * traces also carry their final state in full.
 *
 * Encodings that keep the goldens small, decoded by the Rust replay in the same order:
 * - a run event in an event list is `{"type": "run-params", ...createRunEvent params}` and
 *   is built with `createRunEvent` and the golden's runtime when the action is built;
 * - `fromStatic` / `fromActive` `[start, end]` take a slice of the current transcript;
 * - a progress update's text is `{"same": true}` or `{"append": delta}` relative to the last
 *   text sent for that id in the trace, or a plain string;
 * - a factory is `{id, ...}`: the event the reference's factory builds, with `createdAt`
 *   read from the clock when it is called.
 *
 * Traces are split over several files to keep each under 4 MB.
 */
import { int, load, pick, rng, writeGolden } from "../lib.ts";
import {
  clock,
  digest,
  fileActivity,
  installTickingClock,
  thinkingText,
  toolActivity,
} from "./session_reducers_corpus.ts";
import { text } from "./session_model_corpus.ts";

for (const key of Object.keys(process.env)) {
  if (key.startsWith("UBUME_")) delete process.env[key];
}
installTickingClock();

const session = await load("src/session/appSession.ts");
const lifecycle = await load("src/session/chatLifecycle.ts");
const runtimeConfig = await load("src/config/runtimeConfig.ts");

const random = rng(2026_12_10);
const runtimes = [
  runtimeConfig.resolveRuntimeConfig(runtimeConfig.DEFAULT_RUNTIME_CONFIG),
  runtimeConfig.resolveRuntimeConfig({
    ...runtimeConfig.DEFAULT_RUNTIME_CONFIG,
    mode: "suggest",
    planMode: true,
  }),
];

type Json = Record<string, unknown>;
type State = {
  staticEvents: Json[];
  activeEvents: Json[];
  uiState: Json;
  history: string[];
  inputValue: string;
};

/** Short texts: the goldens repeat them in every action. */
function shortText(): string {
  return codePointPrefix(text(random), 80);
}

function codePointPrefix(value: string, units: number): string {
  let out = "";
  for (const point of value) {
    if (out.length + point.length > units) break;
    out += point;
  }
  return out;
}

// ─── one trace ────────────────────────────────────────────────────────────────

function runTrace(traceIndex: number, length: number) {
  let ids = 1_000 * (traceIndex + 1);
  const nextId = () => (ids += 1);
  let turnCounter = 0;
  const runs: { runId: number; turnId: number; plan: boolean }[] = [];
  let current: { runId: number; turnId: number; plan: boolean } | null = null;
  let shell: { id: number } | null = null;
  const shells: number[] = [];
  const sentProgress = new Map<string, string>();
  const progressTexts = new Map<string, string>();

  // Encoded and real forms of the action, and the clock reading before it was built.
  let built: { encoded: Json; real: Json } = { encoded: {}, real: {} };

  const runEventSpec = (runId: number, turnId: number, plan: boolean): { encoded: Json; real: Json } => {
    const params: Json = {
      id: runId,
      backendId: pick(random, ["codex-subprocess", "claude-code", "local"]),
      backendLabel: pick(random, ["Ubume", "Claude Code", "Local"]),
      prompt: shortText(),
      turnId,
    };
    if (random() < 0.3) params.startedAtMs = clock.now - int(random, 0, 500);
    if (random() < 0.12) params.approvedPlan = pick(random, ["1. Inspect\n2. Fix", "", shortText()]);
    if (plan || random() < 0.5) params.responsePresentation = plan ? "plan" : "assistant";
    const runtime = int(random, 0, 1);
    const real = lifecycle.createRunEvent({ ...params, runtime: runtimes[runtime] });
    return { encoded: { type: "run-params", ...params, runtime }, real };
  };

  const userEvent = (turnId: number): Json => ({
    id: nextId(),
    type: "user",
    createdAt: clock.now,
    prompt: shortText(),
    turnId,
  });
  const notice = (): Json => {
    const kind = pick(random, ["system", "error"]);
    return {
      id: nextId(),
      type: kind,
      createdAt: clock.now,
      title: pick(random, ["Launch mode", "Mode", "Provider migrated", "Error"]),
      content: pick(random, ["Ready", "Updated", "Reverted to Local.", shortText()]),
    };
  };
  const shellEvent = (id: number, status: string): Json => {
    const event: Json = {
      id,
      type: "shell",
      createdAt: clock.now,
      command: pick(random, ["echo hi", "ls", shortText()]),
      lines: random() < 0.5 ? [] : [shortText()],
      stderrLines: random() < 0.8 ? [] : [shortText()],
      status,
      exitCode: status === "running" ? null : int(random, 0, 2),
      durationMs: status === "running" ? null : int(random, 0, 900),
    };
    if (random() < 0.6) event.summary = random() < 0.2 ? null : `Executing shell: ${event.command}`;
    return event;
  };
  const assistantEvent = (turnId: number): Json => ({
    id: nextId(),
    type: "assistant",
    createdAt: clock.now,
    content: pick(random, ["", shortText()]),
    contentChunks: random() < 0.5 ? [] : [shortText()],
    turnId,
  });

  const same = (action: Json) => ({ encoded: action, real: action });

  const progressUpdate = (): { encoded: Json; real: Json } => {
    const id = pick(random, ["think-1", "think-2", "todo-1", "p1"]);
    const previous = progressTexts.get(id) ?? "";
    const roll = random();
    let next =
      roll < 0.7
        ? previous + thinkingText(random, int(random, 1, 3))
        : roll < 0.8
          ? previous
          : roll < 0.95
            ? thinkingText(random, int(random, 1, 6))
            : pick(random, ["", "  ", "\n"]);
    if (next.length > 1_500) next = thinkingText(random, 2);
    progressTexts.set(id, next);
    const source = random() < 0.85 ? (id.startsWith("todo") ? "todo" : "reasoning") : pick(random, ["stdout", "tool", "stderr", "transcript", "activity"]);
    const sent = sentProgress.get(id);
    sentProgress.set(id, next);
    const encodedText =
      sent === undefined ? next : next === sent ? { same: true } : next.startsWith(sent) ? { append: next.slice(sent.length) } : next;
    return { encoded: { id, source, text: encodedText }, real: { id, source, text: next } };
  };

  const toolId = () => `tool-${int(random, 1, 5)}`;
  const liveUpdate = (plan: boolean): { encoded: Json; real: Json } => {
    const roll = random();
    if (roll < 0.35) {
      const chunk = pick(random, ["Hello", " world", "\n", "", "Done.", shortText()]);
      const type = plan && random() < 0.8 ? "plan" : "assistant";
      return same({ type, chunk });
    }
    if (roll < 0.6) {
      const update = progressUpdate();
      return { encoded: { type: "progress", update: update.encoded }, real: { type: "progress", update: update.real } };
    }
    if (roll < 0.85) {
      const activity = toolActivity(random, toolId());
      return { encoded: { type: "tool", activity }, real: { type: "tool", activity } };
    }
    const activity = fileActivity(random);
    return { encoded: { type: "activity", activity }, real: { type: "activity", activity } };
  };

  /** A run and turn: usually the current ones, sometimes stale or made up. */
  const target = (): { runId: number; turnId: number } => {
    const roll = random();
    if (current && roll < 0.85) return current;
    if (runs.length > 0 && roll < 0.95) return pick(random, runs);
    return { runId: int(random, 1, 50), turnId: int(random, 1, 50) };
  };

  const submit = (state: State): { encoded: Json; real: Json } => {
    turnCounter += 1;
    const turnId = turnCounter;
    const runId = nextId();
    const plan = random() < 0.25;
    const user = userEvent(turnId);
    const run = runEventSpec(runId, turnId, plan);
    current = { runId, turnId, plan };
    runs.push(current);
    sentProgress.clear();
    progressTexts.clear();
    const action: Json = { type: "SUBMIT_PROMPT_RUN", turnId, runId };
    if (random() < 0.8) action.historyValue = random() < 0.9 ? state.inputValue || shortText() : "";
    if (random() < 0.15) action.preserveInput = random() < 0.7;
    const extra = random() < 0.05 ? [notice()] : [];
    return {
      encoded: { ...action, events: [user, run.encoded, ...extra] },
      real: { ...action, events: [user, run.real, ...extra] },
    };
  };

  const finalize = (state: State, forced?: string): { encoded: Json; real: Json } => {
    const { runId, turnId } = target();
    const status = forced ?? pick(random, ["completed", "completed", "completed", "failed", "canceled"]);
    const action: Json = { type: "FINALIZE_RUN", runId, turnId, status };
    if (status === "failed" && random() < 0.8) action.message = pick(random, ["Provider exploded", "", shortText()]);
    if (random() < 0.75) action.response = pick(random, ["Final answer.", "", "  ", shortText(), "Hello world"]);
    if (random() < 0.8) action.durationMs = int(random, 0, 99_999);
    const plan = runs.find((run) => run.runId === runId)?.plan ?? false;
    if (plan ? random() < 0.9 : random() < 0.1) action.responsePresentation = "plan";
    else if (random() < 0.3) action.responsePresentation = "assistant";
    if (random() < 0.15) action.question = pick(random, ["Which file?", "", null]);
    else if (random() < 0.3) action.question = null;
    const factoryId = nextId();
    const content = typeof action.response === "string" && action.response.trim() ? action.response : "";
    action.factory = { id: factoryId, content, turnId };
    if (current && current.runId === runId && random() < 0.9) current = null;
    void state;
    return {
      encoded: action,
      real: {
        ...action,
        assistantFactory: () => ({ id: factoryId, type: "assistant", createdAt: Date.now(), content, contentChunks: [], turnId }),
      },
    };
  };

  const uiAction = (): Json => {
    const turnId = current && random() < 0.6 ? current.turnId : int(random, 0, turnCounter + 1);
    const shellId = shell && random() < 0.6 ? shell.id : int(random, 1, 3);
    return pick(random, [
      { type: "PROMPT_RUN_STARTED", turnId },
      { type: "FIRST_ASSISTANT_DELTA", turnId },
      { type: "FINAL_ANSWER_VISIBLE", turnId },
      { type: "RUN_COMPLETED", turnId },
      { type: "RUN_FAILED", turnId, message: pick(random, ["boom", ""]) },
      { type: "RUN_CANCELED", turnId },
      { type: "AWAITING_USER_ACTION", turnId, question: "Proceed?" },
      { type: "DISMISS_TRANSIENT" },
      { type: "DISMISS_TRANSIENT", onlyError: true },
      { type: "DISMISS_TRANSIENT", onlyError: false },
      { type: "SHELL_STARTED", shellId },
      { type: "SHELL_FINISHED", shellId },
    ]);
  };

  const slice = (events: unknown[]): [number, number] => {
    const start = int(random, 0, events.length);
    return [start, int(random, start, events.length)];
  };

  const runAction = (state: State): { encoded: Json; real: Json } => {
    const roll = random();
    const plan = current?.plan ?? false;
    if (roll < 0.38) {
      const { runId, turnId } = target();
      const updates = Array.from({ length: int(random, 1, 6) }, () => liveUpdate(plan));
      const factoryId = nextId();
      const encoded = { type: "RUN_APPLY_LIVE_UPDATES", turnId, runId, updates: updates.map((update) => update.encoded), factory: { id: factoryId, turnId } };
      return {
        encoded,
        real: {
          ...encoded,
          updates: updates.map((update) => update.real),
          assistantEventFactory: (chunk: string) => ({ id: factoryId, type: "assistant", createdAt: Date.now(), content: "", contentChunks: [chunk], turnId }),
        },
      };
    }
    if (roll < 0.46) {
      const { runId } = target();
      const updates = Array.from({ length: int(random, 0, 3) }, progressUpdate);
      return {
        encoded: { type: "RUN_APPLY_PROGRESS_UPDATES", runId, updates: updates.map((update) => update.encoded) },
        real: { type: "RUN_APPLY_PROGRESS_UPDATES", runId, updates: updates.map((update) => update.real) },
      };
    }
    if (roll < 0.52) {
      const { runId } = target();
      return same({ type: "RUN_UPSERT_TOOL_ACTIVITY", runId, activity: toolActivity(random, toolId()) });
    }
    if (roll < 0.56) {
      const { runId } = target();
      const action = { type: "RUN_APPEND_ACTIVITY", runId, activity: fileActivity(random) };
      return { encoded: action, real: action };
    }
    if (roll < 0.61) {
      const { runId, turnId } = target();
      const chunk = pick(random, ["Hello", " there", "", "\n", shortText()]);
      const factoryId = nextId();
      const factory = { id: factoryId, content: pick(random, [chunk, ""]), contentChunks: random() < 0.5 ? [] : [chunk], turnId: random() < 0.9 ? turnId : turnId + 1 };
      const encoded = { type: "RUN_APPEND_ASSISTANT_DELTA", turnId, runId, chunk, factory };
      return {
        encoded,
        real: {
          ...encoded,
          eventFactory: () => ({ id: factoryId, type: "assistant", createdAt: Date.now(), content: factory.content, contentChunks: factory.contentChunks, turnId: factory.turnId }),
        },
      };
    }
    if (roll < 0.65) {
      const { runId, turnId } = target();
      const action = { type: "RUN_APPEND_PLAN_DELTA", turnId, runId, chunk: pick(random, ["1. Inspect\n", "2. Fix", "", "  ", shortText()]) };
      return { encoded: action, real: action };
    }
    if (roll < 0.69) {
      const { runId, turnId } = target();
      const action: Json = { type: "RUN_MARK_FINAL_ANSWER_OBSERVED", runId, turnId };
      if (random() < 0.8) action.response = pick(random, ["Final answer.", "", shortText()]);
      return { encoded: action, real: action };
    }
    if (roll < 0.8) return finalize(state);
    if (roll < 0.82) {
      const { runId, turnId } = target();
      const action: Json = { type: "REMOVE_ACTIVE_RUNTIME", runId };
      if (random() < 0.7) action.turnId = random() < 0.85 ? turnId : null;
      if (current?.runId === runId) current = null;
      return { encoded: action, real: action };
    }
    if (roll < 0.86) return same({ type: "SET_INPUT", value: state.inputValue + codePointPrefix(shortText(), 2) });
    return idleAction(state);
  };

  const idleAction = (state: State): { encoded: Json; real: Json } => {
    const roll = random();
    if (roll < 0.2) return submit(state);
    if (roll < 0.34) {
      const value = shortText();
      const action: Json = { type: "SET_INPUT", value };
      if (random() < 0.6) action.cursor = pick(random, [0, int(random, 0, value.length), value.length, value.length + 5, -3]);
      return { encoded: action, real: action };
    }
    if (roll < 0.4) return same({ type: "HISTORY_UP" });
    if (roll < 0.45) return same({ type: "HISTORY_DOWN" });
    if (roll < 0.47) return same({ type: "RESET_INPUT" });
    if (roll < 0.49) {
      const action = { type: "PUSH_HISTORY", value: random() < 0.5 && state.history.length > 0 ? pick(random, state.history) : shortText() };
      return { encoded: action, real: action };
    }
    if (roll < 0.55) {
      const event = random() < 0.85 ? notice() : assistantEvent(int(random, 1, turnCounter + 1));
      return same({ type: "APPEND_STATIC_EVENT", event });
    }
    if (roll < 0.58) {
      const first = notice();
      const events = [first, { ...first, id: nextId() }, notice()].slice(0, int(random, 0, 3));
      const action = { type: "APPEND_STATIC_EVENTS", events };
      return { encoded: action, real: action };
    }
    if (roll < 0.64) {
      // A shell command: start, output, finish, or a stray action for another shell.
      const step = random();
      if (!shell || step < 0.2) {
        shell = { id: nextId() };
        shells.push(shell.id);
        return same({ type: "SET_ACTIVE_EVENTS", events: [...(random() < 0.3 ? state.activeEvents.slice(0, 1) : []), shellEvent(shell.id, "running")] });
      }
      if (step < 0.4) return same({ type: "UI_ACTION", action: { type: "SHELL_STARTED", shellId: shell.id } });
      if (step < 0.75) {
        const action = { type: "UPDATE_SHELL_LINES", shellId: random() < 0.9 ? shell.id : pick(random, shells), stream: pick(random, ["stdout", "stderr"]), lines: Array.from({ length: int(random, 0, 3) }, shortText) };
        return { encoded: action, real: action };
      }
      const id = random() < 0.9 ? shell.id : pick(random, shells);
      shell = null;
      return same({ type: "FINALIZE_SHELL", shellId: id, finalEvent: shellEvent(id, pick(random, ["completed", "failed"])) });
    }
    if (roll < 0.67) {
      const action: Json = { type: "CLEAR_TRANSCRIPT" };
      if (random() < 0.5) action.seedEvents = Array.from({ length: int(random, 0, 2) }, notice);
      current = null;
      return { encoded: action, real: action };
    }
    if (roll < 0.7) {
      const range = slice(state.staticEvents);
      const action: Json = { type: "RESTORE_SESSION", value: shortText(), history: state.history.slice(0, int(random, 0, 5)) };
      action.cursor = int(random, 0, (action.value as string).length);
      if (random() < 0.4) action.uiState = pick(random, [{ kind: "IDLE" }, { kind: "ERROR", turnId: 1, message: "Interrupted" }, { kind: "AWAITING_USER_ACTION", turnId: turnCounter, question: "Continue?" }]);
      current = null;
      return {
        encoded: { ...action, fromStatic: range },
        real: { ...action, events: state.staticEvents.slice(range[0], range[1]) },
      };
    }
    if (roll < 0.74) return same({ type: "UI_ACTION", action: uiAction() });
    if (roll < 0.77) return same({ type: "SET_EXTERNAL_CLI_STATUS", status: pick(random, ["idle", "starting", "ready", "failed"]) });
    if (roll < 0.8) {
      const range = slice(state.activeEvents);
      const action = { type: "SET_ACTIVE_EVENTS" };
      if (random() < 0.5) {
        return { encoded: { ...action, fromActive: range }, real: { ...action, events: state.activeEvents.slice(range[0], range[1]) } };
      }
      // A turn shown before its run starts, as the first-prompt path does.
      turnCounter += 1;
      const turnId = turnCounter;
      const runId = nextId();
      const run = runEventSpec(runId, turnId, random() < 0.2);
      current = { runId, turnId, plan: false };
      runs.push(current);
      sentProgress.clear();
      progressTexts.clear();
      const user = userEvent(turnId);
      return { encoded: { ...action, events: [user, run.encoded] }, real: { ...action, events: [user, run.real] } };
    }
    if (roll < 0.86 && runs.length > 0) {
      // A late or duplicate action for a run that already ended.
      const saved = current;
      current = null;
      const late = random() < 0.4 ? finalize(state, pick(random, ["completed", "canceled", "failed"])) : runAction(state);
      current = saved;
      return late;
    }
    return submit(state);
  };

  // Seeded home screen.
  clock.now = 1_700_000_000_000 + traceIndex * 10_000_000;
  const initial = Array.from({ length: int(random, 0, 2) }, notice);
  let state: State = session.createInitialSessionState(random() < 0.5 ? { staticEvents: initial } : {});
  const initialEncoded = state.staticEvents;

  const steps: Json[] = [];
  for (let step = 0; step < length; step += 1) {
    clock.now += int(random, 0, 2_000);
    const now = clock.now;
    built = current || (random() < 0.08 && runs.length > 0) ? runAction(state) : idleAction(state);
    state = session.reduceSessionState(state, built.real);
    steps.push({ a: built.encoded, n: now, h: digest(state) });
  }
  return { initial: initialEncoded, steps, final: traceIndex < 4 ? state : undefined };
}

const traces: Json[] = [];
let total = 0;
for (let index = 0; total < 26_000; index += 1) {
  const length = index < 4 ? int(random, 20, 60) : int(random, 60, 400);
  traces.push(runTrace(index, length));
  total += length;
}

// Split by size.
const files: Json[][] = [[]];
let size = 0;
for (const trace of traces) {
  const bytes = JSON.stringify(trace).length;
  if (size + bytes > 3_400_000 && files[files.length - 1]!.length > 0) {
    files.push([]);
    size = 0;
  }
  files[files.length - 1]!.push(trace);
  size += bytes;
}
files.forEach((part, index) => {
  writeGolden("core", `session_reducers_session_${index + 1}.json`, { tick: 7, runtimes, traces: part });
});
console.log(`${traces.length} traces, ${total} actions, ${files.length} files`);

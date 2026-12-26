/**
 * Sample session values as the reference builds them, to check that the Rust data model in
 * `ubume_core::session::types` names and shapes every field the same way.
 */
import { load, writeGolden } from "../lib.ts";

const lifecycle = await load("src/session/chatLifecycle.ts");
const runtimeConfig = await load("src/config/runtimeConfig.ts");

const runtime = runtimeConfig.resolveRuntimeConfig(runtimeConfig.DEFAULT_RUNTIME_CONFIG);
const readOnly = runtimeConfig.resolveRuntimeConfig({
  ...runtimeConfig.DEFAULT_RUNTIME_CONFIG,
  mode: "suggest",
  planMode: true,
  codexCommandPath: "/opt/bin/codex",
  policy: { ...runtimeConfig.DEFAULT_RUNTIME_CONFIG.policy, writableRoots: ["/tmp/a", "/tmp/b"], serviceTier: "fast" },
});

const base = { backendId: "codex-subprocess", backendLabel: "Ubume Core", prompt: "do the thing", startedAtMs: 1_700_000_000_000 };
const runs: unknown[] = [];

let run = lifecycle.createRunEvent({ ...base, id: 3, turnId: 1, runtime });
runs.push(run);
run = lifecycle.appendRunThinking(run, [
  { id: "r1", source: "reasoning", text: "First thought.\n\nSecond thought" },
  { id: "t1", source: "todo", text: "- [ ] step" },
]);
runs.push(run);
run = lifecycle.upsertRunToolActivity(run, { id: "tool-1", command: "ls -la", status: "running", startedAt: 1_700_000_000_500 });
run = lifecycle.appendRunResponseChunk(run, "Hello ");
run = lifecycle.appendRunResponseChunk(run, "world");
runs.push(run);
run = lifecycle.upsertRunToolActivity(run, {
  id: "tool-1",
  command: "ls -la",
  status: "completed",
  startedAt: 1_700_000_000_500,
  completedAt: 1_700_000_000_900,
  summary: "listed 3 files",
  output: "a\nb\nc",
  outputTruncated: false,
  authorization: "approved",
});
run = lifecycle.upsertRunToolActivity(run, { id: "tool-2", command: "rm x", status: "failed", startedAt: 1, completedAt: null, summary: null, authorization: "denied" });
run = lifecycle.appendRunActivity(run, [
  { path: "src/a.ts", operation: "modified", detectedAt: 1_700_000_001_000, addedLines: 2, removedLines: 1, diffLines: [{ kind: "added", text: "x" }, { kind: "removed", text: "y" }] },
  { path: "src/b.ts", operation: "created", detectedAt: 1_700_000_001_100 },
  { path: "src/c.ts", operation: "deleted", detectedAt: 1_700_000_001_200 },
]);
run = lifecycle.appendRunResponseChunk(run, " again");
runs.push(run);
runs.push(lifecycle.finalizeResponseSegments(run, "Hello world again"));
runs.push(lifecycle.completeRunEvent(run, 1234));
runs.push(lifecycle.failRunEvent(run, "Run failed", "boom", 55));
runs.push(lifecycle.failRunEvent(run));
runs.push(lifecycle.cancelRunEvent(run, 7));

let planned = lifecycle.createRunEvent({ ...base, id: 9, turnId: 4, runtime: readOnly, approvedPlan: "1. do it", responsePresentation: "plan" });
runs.push(planned);
planned = lifecycle.appendRunPlanChunk(planned, "## Plan\n");
planned = lifecycle.appendRunPlanChunk(planned, "- step one");
runs.push(planned);
runs.push(lifecycle.finalizePlanBlock(planned, "## Plan\n- step one\n- step two"));
runs.push({ ...lifecycle.completeRunEvent(planned, 10), activitySummary: { created: 1, modified: 2, deleted: 0, totalActivityCount: 3, recent: [] } });

const events = [
  ...runs,
  { id: 1, type: "user", createdAt: 1_700_000_000_000, prompt: "hello", turnId: 1 },
  { id: 2, type: "assistant", createdAt: 1_700_000_000_001, content: "", contentChunks: ["a", "b"], turnId: 1 },
  { id: 4, type: "assistant", turnId: 1, createdAt: 1_700_000_000_002, content: "done", contentChunks: [] },
  { id: 5, type: "system", createdAt: 1_700_000_000_003, title: "Notice", content: "text" },
  { id: 6, type: "error", createdAt: 1_700_000_000_004, title: "Failed", content: "why" },
  { id: 7, createdAt: 1_700_000_000_005, type: "shell", command: "echo hi", lines: [], stderrLines: [], summary: "Executing shell: echo hi", status: "running", exitCode: null, durationMs: null },
  { id: 8, createdAt: 1_700_000_000_006, type: "shell", command: "false", lines: ["out"], stderrLines: ["err"], status: "failed", exitCode: 1, durationMs: 12 },
  { id: 10, createdAt: 1_700_000_000_007, type: "shell", command: "true", lines: [], stderrLines: [], summary: null, status: "completed", exitCode: 0, durationMs: 3 },
];

const actions = [
  { type: "PROMPT_SUBMITTED", turnId: 1 },
  { type: "FIRST_TOKEN", turnId: 1 },
  { type: "ANSWER_VISIBLE", turnId: 1 },
  { type: "RUN_COMPLETED", turnId: 1 },
  { type: "QUESTION_DETECTED", turnId: 1, question: "Proceed?" },
  { type: "RUN_FAILED", turnId: 1, message: "boom" },
  { type: "SHELL_STARTED", shellId: 7 },
  { type: "SHELL_COMPLETED", shellId: 7 },
  { type: "DISMISSED" },
];
const uiStates: unknown[] = [{ kind: "IDLE" }];
const seen = new Set<string>([JSON.stringify(uiStates[0])]);
// Walk the machine breadth-first so every kind of state appears, whatever the action names are.
for (let index = 0; index < uiStates.length && uiStates.length < 60; index += 1) {
  for (const action of actions) {
    let next: unknown;
    try {
      next = lifecycle.reduceUIState(uiStates[index], action);
    } catch {
      continue;
    }
    const key = JSON.stringify(next);
    if (!seen.has(key)) {
      seen.add(key);
      uiStates.push(next);
    }
  }
}
for (const state of [
  { kind: "THINKING", turnId: 2 },
  { kind: "RESPONDING", turnId: 2 },
  { kind: "ANSWER_VISIBLE", turnId: 2 },
  { kind: "AWAITING_USER_ACTION", turnId: 2, question: "Continue?" },
  { kind: "ERROR", turnId: 2, message: "bad" },
  { kind: "SHELL_RUNNING", shellId: 5 },
]) {
  if (!seen.has(JSON.stringify(state))) uiStates.push(state);
}

writeGolden("core", "session_types.json", {
  events,
  uiStates: uiStates.map((state) => ({ state, busy: (lifecycle as { isBusy?: unknown }).isBusy ? undefined : undefined })),
  runtimes: [runtime, readOnly],
});

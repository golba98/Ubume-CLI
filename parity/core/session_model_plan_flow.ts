/**
 * Goldens for `ubume_core::session::plan_flow`: long random traces through the plan state
 * machine. Every step records the operation and the state the reference returns, so the Rust
 * port can replay each trace step by step, including operations applied in the wrong state.
 */
import { int, load, pick, rng, writeGolden } from "../lib.ts";
import { text } from "./session_model_corpus.ts";

const plan = await load("src/session/planFlow.ts");

const random = rng(20261208);
const MODES = ["suggest", "auto-edit", "full-auto"] as const;
const FEEDBACK = ["revise", "constraints"] as const;

type Op =
  | { op: "start"; prompt: string; mode: string }
  | { op: "finish"; plan: string; path: string | null }
  | { op: "begin"; mode: string }
  | { op: "submit"; text: string }
  | { op: "cancel" }
  | { op: "approve" }
  | { op: "reset" };

function randomOp(state: { kind: string }): Op {
  // Favour the transition the current state accepts, but keep plenty of wrong-state calls.
  const preferred: Record<string, Op["op"]> = {
    idle: "start",
    generating: "finish",
    awaiting_action: random() < 0.5 ? "begin" : "approve",
    collecting_feedback: random() < 0.7 ? "submit" : "cancel",
    executing: "reset",
  };
  const name =
    random() < 0.65
      ? (preferred[state.kind] ?? "start")
      : pick(random, ["start", "finish", "begin", "submit", "cancel", "approve", "reset"] as const);
  switch (name) {
    case "start":
      return { op: "start", prompt: text(random), mode: pick(random, MODES) };
    case "finish":
      return { op: "finish", plan: text(random), path: random() < 0.3 ? null : text(random) };
    case "begin":
      return { op: "begin", mode: pick(random, FEEDBACK) };
    case "submit":
      return { op: "submit", text: text(random) };
    default:
      return { op: name };
  }
}

function apply(state: unknown, op: Op): unknown {
  switch (op.op) {
    case "start":
      return plan.startPlanGeneration(op.prompt, op.mode);
    case "finish":
      return plan.finishPlanGeneration(state, op.plan, op.path);
    case "begin":
      return plan.beginPlanFeedback(state, op.mode);
    case "submit":
      return plan.submitPlanFeedback(state, op.text);
    case "cancel":
      return plan.cancelPlanFeedback(state);
    case "approve":
      return plan.approvePlanExecution(state);
    case "reset":
      return plan.resetPlanFlow();
  }
}

const traces: { steps: { op: Op; state: unknown }[] }[] = [];
for (let trace = 0; trace < 200; trace += 1) {
  let state: { kind: string } = plan.createInitialPlanFlowState();
  const steps: { op: Op; state: unknown }[] = [];
  const length = int(random, 1, 50);
  for (let step = 0; step < length; step += 1) {
    const op = randomOp(state);
    state = apply(state, op) as { kind: string };
    steps.push({ op, state: JSON.parse(JSON.stringify(state)) });
  }
  traces.push({ steps });
}

writeGolden("core", "session_model_plan_flow.json", {
  initial: plan.createInitialPlanFlowState(),
  modes: MODES.map((mode) => ({ mode, resolved: plan.resolvePlanExecutionMode(mode) })),
  traces,
});

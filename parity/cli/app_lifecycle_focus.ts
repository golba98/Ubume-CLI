/**
 * Goldens for the focus routing hook: which screen moves focus where, the safety recovery of a
 * stale input mode, `returnToChatMode` and `returnFromUpdateOverlay`, and the records the
 * input diagnostics channel gets for each.
 *
 * `useFocusRouting` runs in an Ink component with recording refs and a recording focus
 * manager. Each step sets the props, draws, then optionally calls one of the returned
 * functions; what the refs and the diagnostics file hold is written after each of the two.
 */
import { appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";

const root = isolate();
const log = join(root, "input-debug.log");
mkdirSync(root, { recursive: true });
writeFileSync(log, "");
process.env.UBUME_DEBUG_INPUT = "1";
process.env.UBUME_DEBUG_INPUT_LOG = log;
const { React, renderHook } = await import("./app_lifecycle_support.ts");
const { useFocusRouting } = await import(oracle("src/app/lifecycle/useFocusRouting.ts"));
void appendFileSync;

const random = rng(20261218);
const SCREENS = [
  "main", "model-picker", "theme-picker", "update-prompt", "tool-approval", "preferences",
  "provider-picker", "resume-picker", "usage-panel", "permissions-panel",
];
const PLAN_KINDS = ["idle", "generating", "awaiting_action", "collecting_feedback", "executing"];

interface Step {
  screen: string;
  planKind: string;
  mode: "chat/input" | "model-picker";
  modelPickerOpen: boolean;
  modelLoading: boolean;
  modelSelection: boolean;
  themeTimer: boolean;
  call: { fn: "returnToChatMode"; reason?: string } | { fn: "returnFromUpdateOverlay" } | null;
}

const steps: Step[] = [];
for (let index = 0; index < 120; index += 1) {
  const reasons = [undefined, "unknown", "model-validated", "run finished"];
  steps.push({
    screen: index === 0 ? "main" : pick(random, SCREENS),
    planKind: index === 0 ? "idle" : pick(random, PLAN_KINDS),
    mode: index === 0 ? "chat/input" : pick(random, ["chat/input", "model-picker"]),
    modelPickerOpen: index === 0 ? false : random() < 0.4,
    modelLoading: random() < 0.3,
    modelSelection: random() < 0.3,
    themeTimer: random() < 0.5,
    call:
      random() < 0.5
        ? null
        : random() < 0.75
          ? { fn: "returnToChatMode", ...(int(random, 0, 3) === 0 ? {} : { reason: pick(random, reasons) }) }
          : { fn: "returnFromUpdateOverlay" },
  });
}

const tick = () => new Promise<void>((resolve) => setImmediate(resolve));
const settle = async () => {
  for (let count = 0; count < 4; count += 1) await tick();
};

const refs = {
  screenRef: { current: "main" },
  previousScreenRef: { current: "main" },
  intendedInputModeRef: { current: "chat/input" },
  intendedFocusTargetRef: { current: "composer" },
  modelPickerOpenRef: { current: false },
  busyRef: { current: false },
  modelCapabilitiesBusyRef: { current: false },
  modelSelectionInFlightRef: { current: false },
  themePreviewTimerRef: { current: null as unknown },
};
const focusCalls: string[] = [];
const focus = (id: string) => focusCalls.push(id);
// Stable between draws, as it is in the application: the hook's effects depend on it.
const stdin = { isTTY: true, isRaw: true, readable: true, destroyed: false, isPaused: () => false };
let planKind = "idle";
let api: { setScreen: (screen: string) => void } | null = null;
const hook = renderHook(() => {
  const [screen, setScreen] = React.useState("main");
  const [composerInstanceKey, setComposerInstanceKey] = React.useState(0);
  api = { setScreen };
  refs.screenRef.current = screen;
  const routing = useFocusRouting({
    screen,
    setScreen,
    ...refs,
    // Ink's useFocusManager returns a new object for every draw, and the effects depend on it.
    focusManager: { focus },
    composerInstanceKey,
    setComposerInstanceKey,
    planFlow: { kind: planKind },
    stdin,
  });
  return { ...routing, screen, composerInstanceKey };
});
await settle();

let consumed = 0;
function newRecords() {
  const lines = existsSync(log) ? readFileSync(log, "utf8").split("\n").filter(Boolean) : [];
  const fresh = lines.slice(consumed);
  consumed = lines.length;
  return fresh.map((line) => {
    const { ts: _ts, seq: _seq, stdin, ...rest } = JSON.parse(line);
    return { stdin, ...rest };
  });
}

function observe() {
  const state = hook.result();
  return {
    screen: state.screen,
    composerInstanceKey: state.composerInstanceKey,
    mode: refs.intendedInputModeRef.current,
    focusTarget: refs.intendedFocusTargetRef.current,
    previousScreen: refs.previousScreenRef.current,
    themeTimerCleared: refs.themePreviewTimerRef.current === null,
    focusCalls: focusCalls.splice(0),
    records: newRecords(),
  };
}

const observed: unknown[] = [];
for (const [index, step] of steps.entries()) {
  if (index > 0) {
    refs.intendedInputModeRef.current = step.mode;
    refs.modelPickerOpenRef.current = step.modelPickerOpen;
    refs.modelCapabilitiesBusyRef.current = step.modelLoading;
    refs.modelSelectionInFlightRef.current = step.modelSelection;
    refs.themePreviewTimerRef.current = step.themeTimer ? { handle: true } : null;
    planKind = step.planKind;
    api?.setScreen(step.screen);
    hook.rerender();
    await settle();
  }
  const afterRender = observe();
  let afterCall = null;
  if (step.call) {
    const functions = hook.result();
    if (step.call.fn === "returnToChatMode") functions.returnToChatMode(step.call.reason);
    else functions.returnFromUpdateOverlay();
    hook.rerender();
    await settle();
    afterCall = observe();
  }
  observed.push({ afterRender, afterCall });
}
hook.unmount();
writeGolden("cli", "app_lifecycle_focus.json", { steps, observed });

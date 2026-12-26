/**
 * Shared pieces of the `transcript_*` parity scripts: the real `TranscriptShell` mounted in the
 * reference's Ink test terminal (debug mode, so every commit writes a whole frame), with the
 * static output Ink writes recorded as it is appended, and a driver for conversations built by
 * the reference's real session reducer.
 */
import { oracle, load } from "../lib.ts";
import { h, ink, layoutModule, React, THEMES } from "./panel_lib.ts";

// biome-ignore lint/suspicious/noExplicitAny: reference modules are untyped here.
type Any = any;

const terminalModule: Any = await import(oracle("src/test/terminal.tsx"));
const themeModule: Any = await import(oracle("src/ui/theme.tsx"));
const shellModule: Any = await import(oracle("src/ui/timeline/TranscriptShell.tsx"));
const resetModule: Any = await import(oracle("src/core/terminal/inkRenderReset.ts"));
export const sessionModule: Any = await load("src/session/appSession.ts");
export const lifecycle: Any = await load("src/session/chatLifecycle.ts");
export const measure: Any = await load("src/ui/timeline/timelineMeasure.ts");
export const { createTestRuntime } = await load("src/test/runtimeTestUtils.ts");
export { h, ink, layoutModule, React, THEMES };

export const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

/** What a case says about one frame of the shell. */
export interface ShellProps {
  cols: number;
  rows: number;
  composer: string[];
  notice: string | null;
  logoStyle: string;
  middleLine: string;
  usageLabel: string | null;
  modelLabel: string | null;
  summary: Record<string, unknown> | null;
  theme: string;
  startupAnimation: boolean;
  visible: boolean;
  clearCount: number;
  repaintGeneration: number;
  verbose: boolean;
  workspaceRoot: string | null;
  workspaceLabel: string;
  staticEvents: unknown[];
  activeEvents: unknown[];
  ui: unknown;
}

export const DEFAULT_SUMMARY = {
  providerLabel: "Local",
  model: "gpt-5.4",
  modelLabel: "qwen/qwen3.6-35b-a3b",
  reasoningLabel: "High",
  contextLabel: "115 / 262K",
  modeLabel: "Full Auto",
  sandboxLabel: "Workspace Write",
  approvalLabel: "Never",
  networkLabel: "Enabled",
  writableRootsLabel: "none",
};

export function shellElement(props: ShellProps): Any {
  const layout = layoutModule.createTerminalViewport(props.cols, props.rows);
  return h(
    themeModule.ThemeProvider,
    { theme: props.theme },
    h(shellModule.TranscriptShell, {
      layout,
      authState: "authenticated",
      workspaceLabel: props.workspaceLabel,
      workspaceRoot: props.workspaceRoot,
      runtimeSummary: props.summary,
      logoStyle: props.logoStyle,
      startupAnimation: props.startupAnimation,
      startupHeaderMiddleLine: props.middleLine,
      startupModelLabel: props.modelLabel,
      startupUsageLabel: props.usageLabel,
      staticEvents: props.staticEvents,
      activeEvents: props.activeEvents,
      uiState: props.ui,
      composer: h(ink.Text, null, props.composer.join("\n")),
      composerRows: props.composer.length,
      notice: props.notice,
      verboseMode: props.verbose,
      clearCount: props.clearCount,
      repaintGeneration: props.repaintGeneration,
      visible: props.visible,
    }),
  );
}

/** One frame Ink wrote: the static output appended just before it, and the live output. */
export interface RecordedFrame {
  /** Static output appended by this commit; `reset` when Ink's static buffer was cleared first. */
  static: string;
  reset: boolean;
  live: string;
}

/** A shell mounted in the test terminal, recording every frame Ink writes. */
export class Shell {
  terminal: Any;
  frames: RecordedFrame[] = [];
  private pending: { reset: boolean; text: string } = { reset: false, text: "" };

  constructor(props: ShellProps) {
    this.terminal = terminalModule.createTestTerminal(shellElement(props), { columns: props.cols, rows: props.rows });
    const inkInstance = resetModule.resolveInkRenderInstance(this.terminal.stdout);
    let full: string = inkInstance.fullStaticOutput ?? "";
    const mounted = full;
    // Ink appends to its static buffer with `+=` and clears it when the static list is replaced.
    Object.defineProperty(inkInstance, "fullStaticOutput", {
      get: () => full,
      set: (value: string) => {
        if (value.startsWith(full)) this.pending.text += value.slice(full.length);
        else {
          this.pending = { reset: true, text: value };
        }
        full = value;
      },
    });
    this.terminal.stdout.on("data", () => {
      this.frames.push({ static: this.pending.text, reset: this.pending.reset, live: inkInstance.lastOutput });
      this.pending = { reset: false, text: "" };
    });
    // Frames written while mounting (the constructor ran before the listener existed).
    this.frames.push({ static: mounted, reset: false, live: inkInstance.lastOutput ?? "" });
  }

  /** Waits until Ink has been quiet for `quiet` milliseconds. */
  async quiesce(quiet = 40, limit = 3000) {
    let seen = -1;
    let stable = 0;
    const started = Date.now();
    while (stable * 10 < quiet && Date.now() - started < limit) {
      await sleep(10);
      await this.terminal.instance.waitUntilRenderFlush();
      if (this.frames.length === seen) stable += 1;
      else {
        seen = this.frames.length;
        stable = 0;
      }
    }
  }

  /** Re-renders with new props (and the terminal size) and returns the frames written. */
  async update(props: ShellProps): Promise<RecordedFrame[]> {
    const before = this.frames.length;
    this.terminal.stdout.columns = props.cols;
    this.terminal.stdout.rows = props.rows;
    this.terminal.instance.rerender(shellElement(props));
    await this.quiesce();
    return collapse(this.frames.slice(before));
  }

  async dispose() {
    await this.terminal.dispose();
  }
}

/** Drops frames that repeat the previous live output and wrote nothing static. */
export function collapse(frames: RecordedFrame[]): RecordedFrame[] {
  const out: RecordedFrame[] = [];
  for (const frame of frames) {
    const last = out[out.length - 1];
    if (last && !frame.static && !frame.reset && frame.live === last.live) continue;
    out.push(frame);
  }
  return out;
}

// ── A controllable clock for the startup animation ───────────────────────────────────────────
/**
 * The animation hook reads `performance.now()` and `setTimeout`; with `active` set, its own
 * timers are held in `queue` (found by their stack) and `performance.now()` reads `now`, so a
 * script decides when each frame fires.
 */
export const animationClock = { active: false, now: 0, queue: new Map<number, () => void>(), next: 1 };
const realSetTimeout = globalThis.setTimeout;
const realClearTimeout = globalThis.clearTimeout;
const realPerformanceNow = performance.now.bind(performance);
// biome-ignore lint/suspicious/noExplicitAny: patching the runtime's timers.
(globalThis as any).setTimeout = (callback: () => void, ms?: number, ...rest: unknown[]) => {
  if (animationClock.active && new Error().stack?.includes("useStartupLogoAnimation")) {
    const id = animationClock.next++;
    animationClock.queue.set(id, callback);
    return { fake: id, unref() {}, ref() {} };
  }
  return realSetTimeout(callback, ms, ...rest);
};
// biome-ignore lint/suspicious/noExplicitAny: patching the runtime's timers.
(globalThis as any).clearTimeout = (handle: any) => {
  if (handle && typeof handle === "object" && "fake" in handle) animationClock.queue.delete(handle.fake);
  else realClearTimeout(handle);
};
performance.now = () => (animationClock.active ? animationClock.now : realPerformanceNow());

/** Runs the animation timers that are waiting. */
export function fireAnimationTimers(): number {
  const waiting = [...animationClock.queue.entries()];
  animationClock.queue.clear();
  for (const [, callback] of waiting) callback();
  return waiting.length;
}

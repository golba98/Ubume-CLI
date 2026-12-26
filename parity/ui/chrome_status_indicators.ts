/**
 * Goldens for `statusIndicators.tsx`: the real `Spinner` and `AnimatedStatusText` mounted in the
 * reference's test terminal, with the global `setInterval` replaced so each component timer is
 * fired by hand. After every tick the frame Ink drew is recorded, with the intervals the
 * components had running, for the dots and flow styles, external frames, error color,
 * `UBUME_DEBUG_STATIC_STATUS`, `NO_COLOR`, hostile labels, label changes mid-animation and all
 * eight themes; plus `getBusyStatusFrame` and `isAnimatedBusyState` over edge inputs.
 */
import { h, hostile, mount, settle, THEMES, themeFor, withContexts } from "./panel_lib.ts";
import { oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const status = await import(oracle("src/ui/chrome/statusIndicators.tsx"));

type Timer = { id: number; callback: () => void; delay: number };
const timers = new Map<number, Timer>();
let nextTimer = 1;
const realClearInterval = globalThis.clearInterval;
globalThis.setInterval = ((callback: () => void, delay: number) => {
  const id = nextTimer++;
  timers.set(id, { id, callback, delay });
  return { id, unref() { return this; }, ref() { return this; }, [Symbol.toPrimitive]: () => id };
}) as unknown as typeof setInterval;
globalThis.clearInterval = ((handle: { id?: number } | number | undefined) => {
  const id = typeof handle === "object" && handle !== null ? handle.id : handle;
  if (id !== undefined && timers.has(id as number)) timers.delete(id as number);
  else realClearInterval(handle as never);
}) as typeof clearInterval;

const running = () => [...timers.values()].map((timer) => timer.delay);

/**
 * The last frame Ink drew. The test terminal's `lastFrame` only sees chunks the stream emits,
 * and an empty frame emits none, so the frame writes of Ink's `onRender` are watched directly
 * (Ink also writes an empty chunk to flush, which is not a frame).
 */
function frames(terminal: { stdout: { write: (...args: unknown[]) => boolean }; lastFrame: () => string }) {
  let last: string | null = null;
  const write = terminal.stdout.write.bind(terminal.stdout);
  terminal.stdout.write = (chunk: unknown, ...rest: unknown[]) => {
    if (new Error().stack?.includes("onRender")) {
      last = typeof chunk === "string" ? chunk : Buffer.from(chunk as Uint8Array).toString();
    }
    return write(chunk, ...rest);
  };
  return () => last ?? terminal.lastFrame();
}
async function tick(terminal: unknown) {
  for (const timer of [...timers.values()]) timer.callback();
  await settle(terminal as never);
}

const random = rng(0x57a7);
const LABELS = [
  "Thinking", "Working on it", "", "x", "Running: npm test", "雪の日本語", "👩🏽‍💻 coding", "é combining",
  "\x1b[31mred\x1b[0m text", "tab\there", "line\nbreak", "cr\r\nlf", "a".repeat(70), "🇯🇵🇯🇵 flags",
];

function setEnv(flags: { staticStatus: boolean; noColor: string | null }) {
  if (flags.staticStatus) process.env.UBUME_DEBUG_STATIC_STATUS = "1";
  else delete process.env.UBUME_DEBUG_STATIC_STATUS;
  if (flags.noColor === null) delete process.env.NO_COLOR;
  else process.env.NO_COLOR = flags.noColor;
}

interface Props {
  baseText: string;
  isActive: boolean;
  isError?: boolean;
  animationFrame?: string;
  animationStyle?: string;
}

const textCases: unknown[] = [];
async function recordText(theme: string, columns: number, props: Props, flags: { staticStatus: boolean; noColor: string | null }, ticks: number, relabel?: string) {
  setEnv(flags);
  timers.clear();
  const build = (p: Props) => withContexts(theme, null, h(status.AnimatedStatusText, p));
  const terminal = await mount(build(props), columns, 4);
  const lastFrame = frames(terminal);
  await settle(terminal, 2);
  const recorded: unknown[] = [{ frame: lastFrame(), intervals: running() }];
  for (let i = 0; i < ticks; i++) {
    await tick(terminal);
    recorded.push({ frame: lastFrame(), intervals: running() });
  }
  let after: unknown[] | null = null;
  if (relabel !== undefined) {
    terminal.instance.rerender(build({ ...props, baseText: relabel }));
    await settle(terminal, 2);
    after = [{ frame: lastFrame(), intervals: running() }];
    for (let i = 0; i < 3; i++) {
      await tick(terminal);
      after.push({ frame: lastFrame(), intervals: running() });
    }
  }
  await terminal.dispose();
  textCases.push({ theme, columns, props, flags, frames: recorded, relabel: relabel ?? null, after });
}

const spinnerCases: unknown[] = [];
async function recordSpinner(theme: string, color: string | undefined) {
  timers.clear();
  const terminal = await mount(withContexts(theme, null, h(status.Spinner, color === undefined ? {} : { color })), 10, 3);
  const lastFrame = frames(terminal);
  await settle(terminal, 2);
  const recorded: unknown[] = [{ frame: lastFrame(), intervals: running() }];
  for (let i = 0; i < 12; i++) {
    await tick(terminal);
    recorded.push({ frame: lastFrame(), intervals: running() });
  }
  await terminal.dispose();
  spinnerCases.push({ theme, color: color ?? null, frames: recorded });
}

let index = 0;
const noFlags = { staticStatus: false, noColor: null };
for (const style of [undefined, "dots", "flow"]) {
  for (const baseText of LABELS) {
    const ticks = style === "flow" ? Math.min(Array.from(baseText).length + 4, 16) : 4;
    await recordText(themeFor(index++), 40, { baseText, isActive: true, animationStyle: style }, noFlags, ticks);
  }
}
const FLAGS = [
  noFlags, { staticStatus: true, noColor: null }, { staticStatus: false, noColor: "1" },
  { staticStatus: false, noColor: "" }, { staticStatus: true, noColor: "1" },
];
for (let i = 0; i < 140; i++) {
  const props: Props = { baseText: random() < 0.7 ? pick(random, LABELS) : hostile(random, 3), isActive: random() < 0.75 };
  if (random() < 0.4) props.isError = random() < 0.6;
  if (random() < 0.25) props.animationFrame = pick(random, [" .. ", "", "X", " ... "]);
  const style = pick(random, [undefined, "dots", "flow", "flow"]);
  if (style !== undefined) props.animationStyle = style;
  const relabel = random() < 0.2 ? pick(random, LABELS) : undefined;
  await recordText(themeFor(index++), pick(random, [40, 80, 12, 6]), props, pick(random, FLAGS), Math.floor(random() * 8), relabel);
}
for (const theme of THEMES) {
  await recordText(theme, 40, { baseText: "Thinking", isActive: true, animationStyle: "flow" }, noFlags, 5);
  await recordText(theme, 40, { baseText: "Failed to start", isActive: true, isError: true }, noFlags, 2);
}
for (const theme of THEMES) await recordSpinner(theme, undefined);
for (const color of ["#FF0000", "red", "#BB9AF7"]) await recordSpinner("dark", color);
setEnv(noFlags);

const busyIndices = [0, 1, 2, 3, 4, 5, 100, 1001, -1, -0.5, 0.5, 1.99, 2.5, 1e21, -1e21, Number.NaN];
const busyFrames = busyIndices.map((frameIndex) => ({
  frameIndex: Number.isNaN(frameIndex) ? "NaN" : frameIndex,
  frame: status.getBusyStatusFrame(frameIndex) ?? null,
}));
const kinds = ["THINKING", "RESPONDING", "SHELL_RUNNING", "IDLE", "ERROR", "AWAITING_USER_ACTION", "thinking", ""];
const busyStates = kinds.map((kind) => ({ kind, animated: status.isAnimatedBusyState(kind) }));

writeGolden("ui", "chrome_status_indicators.json", {
  runtime: runtimeInfo(),
  busyFrameMs: status.BUSY_STATUS_FRAME_MS,
  busyStatusFrames: status.BUSY_STATUS_FRAMES,
  busyFrames,
  busyStates,
  textCases,
  spinnerCases,
});

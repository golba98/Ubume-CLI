/**
 * Helpers shared by the session panels' parity scripts: a pinned clock and time zone, the
 * corpora the resume picker and the viewers are drawn from, and a driver that, besides the
 * keys of `panel_lib.drive`, plays "acts" (answering a load the component asked for) and
 * records the frame Ink draws once every text is re-measured, keeping the live frame beside
 * it when the two differ (see `panels_generic_lib.ts`).
 */
import { mount, settle, type Step } from "./panel_lib.ts";
import { freshFrame } from "./panels_generic_lib.ts";

// biome-ignore lint/suspicious/noExplicitAny: reference internals are untyped here.
type Any = any;

/** The pinned "now" of every case: 2026-09-30 15:00 UTC. */
export const NOW_MS = Date.parse("2026-09-30T15:00:00.000Z");
const RealDate = globalThis.Date;
/** `new Date()` without arguments gives the pinned time; everything else is the real Date. */
class PinnedDate extends RealDate {
  // biome-ignore lint/suspicious/noExplicitAny: forwarding constructor arguments.
  constructor(...args: any[]) {
    if (args.length === 0) super(NOW_MS);
    else super(...(args as [number]));
  }
}
globalThis.Date = PinnedDate as unknown as DateConstructor;

/** Zones the cases cycle through: name and minutes east of UTC. */
export const ZONES: [string, number][] = [["UTC", 0], ["Asia/Kolkata", 330], ["America/Phoenix", -420]];

/** Makes the process write local times in `name`. */
export function setZone(name: string) {
  process.env.TZ = name;
}

/** An ISO timestamp `ms` milliseconds from the pinned now. */
export const at = (ms: number) => new RealDate(NOW_MS + ms).toISOString();
export const MINUTE = 60_000;
export const HOUR = 3_600_000;
export const DAY = 86_400_000;

export interface Act {
  /** What the replay must do before the next key; recorded in the golden. */
  act?: unknown;
  /** The same thing, for the reference. */
  run?: () => void | Promise<void>;
}
export type SessionStep = Step & Act;

export interface SessionFrame {
  rerender?: unknown;
  act?: unknown;
  write: string | null;
  wait: number;
  frame: string;
  live?: string;
  calls: unknown[];
}

/**
 * Mounts `element`, records the settled frame, then plays `steps`: a re-render, an act, a key
 * chunk, in that order, each followed by the settled frame and the callbacks it fired.
 */
export async function driveSessions(element: Any, columns: number, rows: number, steps: SessionStep[], log: unknown[]) {
  const terminal = await mount(element, columns, rows);
  await settle(terminal, 5);
  const capture = () => {
    const live = terminal.lastFrame();
    const frame = freshFrame(terminal);
    return live === frame ? { frame } : { frame, live };
  };
  const initial = { ...capture(), calls: log.splice(0) };
  const frames: SessionFrame[] = [];
  for (const step of steps) {
    if (step.rerender) {
      terminal.stdout.columns = step.rerender.columns;
      terminal.stdout.rows = step.rerender.rows;
      terminal.instance.rerender(step.rerender.element);
      await settle(terminal, 5);
    }
    if (step.run) {
      await step.run();
      await settle(terminal, 5);
    }
    if (step.write !== undefined) terminal.stdin.write(step.write);
    await settle(terminal, step.wait ?? 0);
    frames.push({
      ...(step.rerender ? { rerender: step.rerender.props } : {}),
      ...(step.act !== undefined ? { act: step.act } : {}),
      write: step.write ?? null, wait: step.wait ?? 0, ...capture(), calls: log.splice(0),
    });
  }
  await terminal.dispose();
  return { initial, frames };
}

/** A promise settled from outside. */
export function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

export const DOWN = "\x1b[B", UP = "\x1b[A", LEFT = "\x1b[D", RIGHT = "\x1b[C", PGDN = "\x1b[6~", PGUP = "\x1b[5~";
export const HOME = "\x1b[H", END = "\x1b[F", ESC = "\x1b", DELETE = "\x1b[3~", BACKSPACE = "\x7f", TAB = "\t";

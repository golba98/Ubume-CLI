/**
 * Helpers for the app-lifecycle parity scripts: a minimal Ink host for rendering one hook with
 * recording setters, and a virtual clock for timers.
 */
import { EventEmitter } from "node:events";
import { PassThrough } from "node:stream";
import { oracle } from "../lib.ts";

export const React = (await import(oracle("node_modules/react/index.js"))).default;
export const { render, Text } = await import(oracle("node_modules/ink/build/index.js"));

export function streams() {
  const stdin = new PassThrough() as PassThrough & {
    isTTY: boolean;
    setRawMode: () => void;
    ref: () => void;
    unref: () => void;
  };
  stdin.isTTY = true;
  stdin.setRawMode = () => {};
  stdin.ref = () => {};
  stdin.unref = () => {};
  const stdout = new EventEmitter() as EventEmitter & {
    columns: number;
    rows: number;
    isTTY: boolean;
    write: (chunk: string) => boolean;
  };
  stdout.columns = 100;
  stdout.rows = 30;
  stdout.isTTY = true;
  stdout.write = () => true;
  return { stdin, stdout };
}

/** Renders `useHook` in a component and gives its latest result; `rerender` draws again. */
export function renderHook<T>(useHook: () => T) {
  let latest!: T;
  function Harness() {
    latest = useHook();
    return React.createElement(Text, null, "hook");
  }
  const { stdin, stdout } = streams();
  const instance = render(React.createElement(Harness), {
    stdin,
    stdout,
    stderr: stdout,
    debug: true,
    patchConsole: false,
    exitOnCtrlC: false,
  });
  return {
    result: () => latest,
    rerender: () => instance.rerender(React.createElement(Harness)),
    unmount: () => instance.unmount(),
  };
}

/** A clock whose timers fire only when time is advanced. Replaces the global timer functions. */
export function virtualTimers() {
  let now = 0;
  let next = 1;
  const pending = new Map<number, { at: number; fn: () => void }>();
  const realSetTimeout = globalThis.setTimeout;
  const realClearTimeout = globalThis.clearTimeout;
  const handles = new Map<number, unknown>();
  const install = () => {
    // biome-ignore lint/suspicious/noExplicitAny: replaces the timer functions for the script.
    (globalThis as any).setTimeout = (fn: () => void, ms = 0) => {
      const id = next++;
      pending.set(id, { at: now + ms, fn });
      return id as unknown as ReturnType<typeof setTimeout>;
    };
    // biome-ignore lint/suspicious/noExplicitAny: as above.
    (globalThis as any).clearTimeout = (id: unknown) => {
      pending.delete(id as number);
    };
  };
  const restore = () => {
    globalThis.setTimeout = realSetTimeout;
    globalThis.clearTimeout = realClearTimeout;
  };
  return {
    install,
    restore,
    now: () => now,
    pendingDelays: () => [...pending.values()].map((timer) => timer.at - now),
    advanceTo(time: number) {
      for (;;) {
        const due = [...pending.entries()]
          .filter(([, timer]) => timer.at <= time)
          .sort((a, b) => a[1].at - b[1].at || a[0] - b[0])[0];
        if (!due) break;
        pending.delete(due[0]);
        now = Math.max(now, due[1].at);
        due[1].fn();
      }
      now = time;
    },
    handles,
  };
}

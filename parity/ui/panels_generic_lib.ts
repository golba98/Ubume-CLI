/**
 * Helpers shared by the generic panels' parity scripts.
 *
 * A live Ink instance lays each frame out incrementally, and Yoga reuses measurements cached
 * by earlier frames, so a row of texts that has to shrink can lay out differently after a
 * few edits than when the same tree is laid out from scratch (as `renderToString` and the
 * Rust layout do). `driveFresh` records, after every step, the frame Ink draws once every
 * text is re-measured (a fresh layout of the live tree), and keeps the live frame beside it
 * when the two differ, so that divergence stays visible and countable.
 */
import { mount, settle, type Step } from "./panel_lib.ts";
import { oracle } from "../lib.ts";

// biome-ignore lint/suspicious/noExplicitAny: reference internals are untyped here.
type Any = any;

const instances: Any = (await import(oracle("node_modules/ink/build/instances.js"))).default;

function markTextsDirty(node: Any) {
  if (node.nodeName === "ink-text" && node.yogaNode) node.yogaNode.markDirty();
  for (const child of node.childNodes ?? []) markTextsDirty(child);
}

/** Re-measures every text of the live instance and draws again; returns the new frame. */
export function freshFrame(terminal: Any): string {
  const instance = instances.get(terminal.stdout);
  if (!instance) throw new Error("no Ink instance for this terminal");
  markTextsDirty(instance.rootNode);
  instance.calculateLayout();
  instance.onRender();
  return terminal.lastFrame();
}

export interface FreshFrame {
  rerender?: unknown;
  write: string | null;
  wait: number;
  frame: string;
  /** The frame the live instance drew, when its cached layout made it differ. */
  live?: string;
  calls: unknown[];
}

/** `drive` from `panel_lib.ts`, recording fresh-layout frames (see the module comment). */
export async function driveFresh(element: Any, columns: number, rows: number, steps: Step[], log: unknown[]) {
  const terminal = await mount(element, columns, rows);
  await settle(terminal, 5);
  const capture = () => {
    const live = terminal.lastFrame();
    const frame = freshFrame(terminal);
    return live === frame ? { frame } : { frame, live };
  };
  const initial = { ...capture(), calls: log.splice(0) };
  const frames: FreshFrame[] = [];
  for (const step of steps) {
    if (step.rerender) {
      terminal.stdout.columns = step.rerender.columns;
      terminal.stdout.rows = step.rerender.rows;
      terminal.instance.rerender(step.rerender.element);
      await settle(terminal, 5);
    }
    if (step.write !== undefined) terminal.stdin.write(step.write);
    await settle(terminal, step.wait ?? 0);
    frames.push({
      ...(step.rerender ? { rerender: step.rerender.props } : {}),
      write: step.write ?? null, wait: step.wait ?? 0, ...capture(), calls: log.splice(0),
    });
  }
  await terminal.dispose();
  return { initial, frames };
}

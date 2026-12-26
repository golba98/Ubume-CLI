/**
 * Goldens for the focus manager: which component has the keyboard after components appear,
 * disappear, become inactive, and after Tab, Shift+Tab, Escape and the manager's own calls.
 *
 * The rules live inside Ink's `App` component, so the real one runs here: a small tree of
 * components that each call `useFocus` is rendered with the reference's Ink onto stand-in
 * streams, keys are written to its standard input, and the focused id is read back after
 * every step.
 */
import { EventEmitter } from "node:events";
import { PassThrough } from "node:stream";
import { int, oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const React = (await import(oracle("node_modules/react/index.js"))).default;
const { render, Text, useFocus, useFocusManager, useInput } = await import(oracle("node_modules/ink/build/index.js"));

interface Item { key: string; id: string; autoFocus: boolean; isActive: boolean }
type Step =
  | { op: "set"; items: Item[] }
  | { op: "key"; text: string }
  | { op: "focus"; id: string }
  | { op: "next" } | { op: "previous" } | { op: "enable" } | { op: "disable" };

const settle = (ms = 0) => new Promise<void>((resolve) => setTimeout(resolve, ms));

// biome-ignore lint/suspicious/noExplicitAny: Ink's manager object is untyped here.
let manager: any = null;
let setItems: (items: Item[]) => void = () => {};
/** Whether each mounted component saw itself focused at its last render. */
const focusState = new Map<string, boolean>();

function Focusable({ item }: { item: Item }) {
  const { isFocused } = useFocus({ id: item.id, autoFocus: item.autoFocus, isActive: item.isActive });
  focusState.set(item.key, isFocused);
  React.useEffect(() => () => void focusState.delete(item.key), [item.key]);
  return React.createElement(Text, null, `${item.key}${isFocused ? "*" : ""}`);
}

function Harness() {
  const [items, update] = React.useState([] as Item[]);
  setItems = update;
  manager = useFocusManager();
  // The application reads its input for the whole session, whatever is focused. Without a
  // reader, Ink leaves keys unread until some component asks for raw mode.
  useInput(() => {});
  return React.createElement(React.Fragment, null, ...items.map((item: Item) => React.createElement(Focusable, { key: item.key, item })));
}

function streams() {
  const stdin = new PassThrough() as PassThrough & { isTTY: boolean; setRawMode: () => void; ref: () => void; unref: () => void };
  stdin.isTTY = true;
  stdin.setRawMode = () => {};
  stdin.ref = () => {};
  stdin.unref = () => {};
  const stdout = new EventEmitter() as EventEmitter & { columns: number; rows: number; isTTY: boolean; write: (chunk: string) => boolean };
  stdout.columns = 80;
  stdout.rows = 24;
  stdout.isTTY = true;
  stdout.write = () => true;
  return { stdin, stdout };
}

const IDS = ["composer", "panel", "picker", "list", "entry"];
const KEYS = ["k1", "k2", "k3", "k4", "k5", "k6"];
const TEXTS = ["\t", "\t", "\t", "\u001B[Z", "\u001B[Z", "\u001B", "a", "\r", "\u001B[9;2u", "\u001B[A"];

function randomItems(random: () => number, allowDuplicateIds: boolean): Item[] {
  const count = int(random, 0, 5);
  const keys = [...KEYS].sort(() => random() - 0.5).slice(0, count);
  const ids = allowDuplicateIds ? null : [...IDS].sort(() => random() - 0.5);
  return keys.map((key, index) => ({
    key,
    id: ids ? (ids[index] as string) : pick(random, IDS),
    autoFocus: random() < 0.4,
    isActive: random() < 0.8,
  }));
}

/** A change to the mounted components that keeps most of them, as a screen change does. */
function mutate(random: () => number, items: Item[], allowDuplicateIds: boolean): Item[] {
  const next = items.map((item) => ({ ...item }));
  const roll = random();
  const used = new Set(next.map((item) => item.id));
  const freshId = () => (allowDuplicateIds ? pick(random, IDS) : (IDS.find((id) => !used.has(id)) ?? null));
  if (roll < 0.3 && next.length < KEYS.length) {
    const key = KEYS.find((candidate) => !next.some((item) => item.key === candidate));
    const id = freshId();
    if (key && id) next.splice(int(random, 0, next.length), 0, { key, id, autoFocus: random() < 0.5, isActive: random() < 0.85 });
  } else if (roll < 0.55 && next.length > 0) {
    next.splice(int(random, 0, next.length - 1), 1);
  } else if (roll < 0.75 && next.length > 0) {
    const item = pick(random, next);
    item.isActive = !item.isActive;
  } else if (roll < 0.85 && next.length > 0) {
    const item = pick(random, next);
    item.autoFocus = !item.autoFocus;
  } else if (roll < 0.92 && next.length > 0) {
    const id = freshId();
    if (id) pick(random, next).id = id;
  } else {
    return randomItems(random, allowDuplicateIds);
  }
  return next;
}

const random = rng(20261209);
const cases = [];
const CASES = 420;
for (let index = 0; index < CASES; index++) {
  const allowDuplicateIds = index % 5 === 4;
  const { stdin, stdout } = streams();
  focusState.clear();
  const app = render(React.createElement(Harness), { stdin, stdout, exitOnCtrlC: false, patchConsole: false });
  await settle();
  let items: Item[] = [];
  const steps = [];
  const length = int(random, 4, 14);
  for (let step = 0; step < length; step++) {
    const roll = random();
    let action: Step;
    if (step === 0 || roll < 0.34) {
      items = step === 0 ? randomItems(random, allowDuplicateIds) : mutate(random, items, allowDuplicateIds);
      action = { op: "set", items: items.map((item) => ({ ...item })) };
      setItems(action.items);
    } else if (roll < 0.7) {
      action = { op: "key", text: pick(random, TEXTS) };
      stdin.write(action.text);
      // A lone Escape waits 20 ms for the rest of a sequence before it counts as a key.
      if (action.text === "\u001B") await settle(45);
    } else if (roll < 0.84) {
      action = { op: "focus", id: random() < 0.85 && items.length > 0 ? pick(random, items).id : pick(random, [...IDS, "missing"]) };
      manager.focus(action.id);
    } else if (roll < 0.9) {
      action = { op: "next" };
      manager.focusNext();
    } else if (roll < 0.96) {
      action = { op: "previous" };
      manager.focusPrevious();
    } else {
      action = random() < 0.5 ? { op: "disable" } : { op: "enable" };
      if (action.op === "disable") manager.disableFocus();
      else manager.enableFocus();
    }
    // React commits and runs effects over a few turns of the event loop: wait until what
    // the components report has stopped changing.
    const read = () => JSON.stringify([manager.activeId ?? null, items.filter((item) => focusState.get(item.key) === true).map((item) => item.key)]);
    await settle();
    await settle();
    let seen = read();
    for (let quiet = 0; quiet < 3; ) {
      await settle(1);
      const now = read();
      quiet = now === seen ? quiet + 1 : 0;
      seen = now;
    }
    const [activeId, focused] = JSON.parse(seen);
    steps.push({ ...action, activeId, focused });
  }
  cases.push({ steps });
  app.unmount();
  await settle();
}

writeGolden("cli", "focus.json", { runtime: runtimeInfo(), cases });
console.log(`${cases.length} cases, ${cases.reduce((sum, item) => sum + item.steps.length, 0)} steps`);
process.exit(0);

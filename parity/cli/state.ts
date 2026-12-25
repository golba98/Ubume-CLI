/**
 * Goldens for the application's state cells: what `useState` gives the key handlers of one
 * read, what is rendered after it, and which effects run.
 *
 * A component with three states runs under the reference's Ink and React. Each step writes a
 * few keys in one chunk; every key's handler records the values it sees and then changes some
 * of them. `count` is a number (equal values count as unchanged), `record` is replaced by new
 * objects (never equal), and `follower` is set by an effect that depends on `count`, so a
 * change there causes a second render.
 */
import { EventEmitter } from "node:events";
import { PassThrough } from "node:stream";
import { int, oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const React = (await import(oracle("node_modules/react/index.js"))).default;
const { render, Text, useInput } = await import(oracle("node_modules/ink/build/index.js"));

type Op =
  | { op: "set"; value: number } // setCount(value)
  | { op: "setFromRendered"; value: number } // setCount(count + value), with the rendered count
  | { op: "update"; value: number } // setCount((latest) => latest + value)
  | { op: "keep" } // setCount((latest) => latest)
  | { op: "replace"; value: number }; // setRecord({ value })

interface Seen { count: number; record: number; follower: number }

const settle = (ms = 0) => new Promise<void>((resolve) => setTimeout(resolve, ms));
let keys: Op[][] = [];
let seen: Seen[] = [];
let effects: string[] = [];
let rendered: Seen = { count: 0, record: 0, follower: 0 };

function Harness() {
  const [count, setCount] = React.useState(0);
  const [record, setRecord] = React.useState({ value: 0 });
  const [follower, setFollower] = React.useState(0);
  rendered = { count, record: record.value, follower };
  useInput(() => {
    seen.push({ count, record: record.value, follower });
    for (const op of keys.shift() ?? []) {
      if (op.op === "set") setCount(op.value);
      else if (op.op === "setFromRendered") setCount(count + op.value);
      else if (op.op === "update") setCount((latest: number) => latest + op.value);
      else if (op.op === "keep") setCount((latest: number) => latest);
      else setRecord({ value: op.value });
    }
  });
  React.useEffect(() => {
    effects.push(`count ${count}`);
    // Adding zero turns -0 into 0, which React would tell apart.
    setFollower(Math.trunc(count / 2) + 0);
  }, [count]);
  React.useEffect(() => void effects.push(`record ${record.value}`), [record]);
  React.useEffect(() => void effects.push(`follower ${follower}`), [follower]);
  return React.createElement(Text, null, `${count} ${record.value} ${follower}`);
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

const random = rng(20261216);
function randomOp(): Op {
  const roll = random();
  if (roll < 0.3) return { op: "set", value: int(random, 0, 4) };
  if (roll < 0.5) return { op: "setFromRendered", value: pick(random, [-1, 0, 1, 2]) };
  if (roll < 0.75) return { op: "update", value: pick(random, [-2, -1, 0, 1, 2]) };
  if (roll < 0.82) return { op: "keep" };
  return { op: "replace", value: int(random, 0, 2) };
}

const cases = [];
for (let index = 0; index < 200; index++) {
  const { stdin, stdout } = streams();
  effects = [];
  const app = render(React.createElement(Harness), { stdin, stdout, exitOnCtrlC: false, patchConsole: false });
  await settle();
  await settle(2);
  const mounted = effects;
  const steps = [];
  for (let step = int(random, 3, 12); step > 0; step--) {
    const planned: Op[][] = Array.from({ length: int(random, 1, 4) }, () => Array.from({ length: int(random, 0, 4) }, randomOp));
    keys = planned.map((ops) => [...ops]);
    seen = [];
    effects = [];
    // Up arrows: unlike letters, each is a key of its own however many share a chunk.
    stdin.write("\u001B[A".repeat(planned.length));
    await settle();
    await settle();
    for (let quiet = 0, last = ""; quiet < 3; ) {
      await settle(1);
      const now = JSON.stringify([rendered, effects]);
      quiet = now === last ? quiet + 1 : 0;
      last = now;
    }
    if (seen.length !== planned.length) throw new Error(`${seen.length} of ${planned.length} keys arrived`);
    steps.push({ keys: planned, seen, rendered, effects });
  }
  cases.push({ mounted, steps });
  app.unmount();
  await settle();
}

writeGolden("cli", "state.json", { runtime: runtimeInfo(), cases });
console.log(`${cases.length} cases, ${cases.reduce((sum, item) => sum + item.steps.length, 0)} steps`);
process.exit(0);

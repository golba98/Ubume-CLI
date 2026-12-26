/**
 * Goldens for `ubume_term::input::parser`: how Ink turns raw stdin chunks into the strings and
 * pastes its input handlers receive.
 *
 * The decoding, chunk loop and pending-Escape timer live inside Ink's `App` component, so this
 * script reproduces its call sequence: the chunk bytes go through a `PassThrough` stream with
 * `setEncoding("utf8")` (what `App` does to stdin), each non-null `read()` is pushed into
 * `createInputParser()`, and the 20 ms flush timer is modelled with the step times. Ubume
 * registers no `usePaste` listener, so `App` emits each paste as ordinary input.
 *
 * Before writing the golden, a sample of sequences is replayed through a real Ink render with
 * `useInput`, and the handler calls must equal the reproduction (gaps of 0 or 60 ms, so real
 * timers cannot land on the edge).
 *
 * Run: bun parity/term/input_parser.ts
 */
import { PassThrough } from "node:stream";
import { int, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { compactInput, toBytes, vocabItem } from "./input_vocab.ts";

const { createInputParser } = await load("node_modules/ink/build/input-parser.js");
const FLUSH_DELAY = 20;

type Step = { at: number; bytes: number[] };

function reproduce(steps: Step[]) {
  const stream = new PassThrough();
  stream.setEncoding("utf8");
  const parser = createInputParser();
  let deadline: number | undefined;
  const emitted: string[] = [];
  const results = steps.map((step) => {
    const record: Record<string, unknown> = {};
    if (deadline !== undefined && step.at >= deadline) {
      deadline = undefined;
      const pending = parser.flushPendingEscape();
      if (pending) {
        record.flushed = pending;
        emitted.push(pending);
      }
    }
    stream.write(Buffer.from(step.bytes));
    const chunk = stream.read();
    if (chunk !== null) {
      deadline = undefined;
      record.text = chunk;
      const events = parser.push(chunk);
      record.events = events;
      for (const event of events) emitted.push(typeof event === "string" ? event : event.paste);
      record.pendingEscape = parser.hasPendingEscape();
      if (record.pendingEscape) deadline = step.at + FLUSH_DELAY;
    }
    record.deadline = deadline ?? null;
    return record;
  });
  let finalFlush: string | null = null;
  if (deadline !== undefined) {
    finalFlush = parser.flushPendingEscape() ?? null;
    if (finalFlush) emitted.push(finalFlush);
  }
  const leftover = parser.flushPendingEscape() ?? null;
  return { results, finalFlush, leftover, emitted };
}

function makeSteps(random: () => number, gaps: number[]): Step[] {
  const bytes: number[] = [];
  for (let n = int(random, 1, 8); n > 0; n -= 1) bytes.push(...toBytes(vocabItem(random)));
  const cuts = new Set<number>();
  const mode = random();
  if (mode < 0.15) {
    // One chunk.
  } else if (mode < 0.3) {
    for (let i = 1; i < bytes.length; i += 1) cuts.add(i);
  } else {
    for (let n = int(random, 1, 6); n > 0; n -= 1) cuts.add(int(random, 1, Math.max(1, bytes.length - 1)));
  }
  const bounds = [0, ...[...cuts].filter((cut) => cut > 0 && cut < bytes.length).sort((a, b) => a - b), bytes.length];
  const steps: Step[] = [];
  let at = 1000;
  for (let i = 0; i + 1 < bounds.length; i += 1) {
    if (i > 0) at += pick(random, gaps);
    steps.push({ at, bytes: bytes.slice(bounds[i], bounds[i + 1]) });
  }
  return steps;
}

// --- Check the reproduction against a real Ink render. ---------------------------------------

const ink = await load("node_modules/ink/build/index.js");
const React = (await load("node_modules/react/index.js")).default;

class TestInput extends PassThrough {
  readonly isTTY = true;
  isRaw = false;
  setRawMode(mode: boolean): this {
    this.isRaw = mode;
    return this;
  }
  ref(): this {
    return this;
  }
  unref(): this {
    return this;
  }
}
class TestOutput extends PassThrough {
  readonly isTTY = true;
  columns = 80;
  rows = 24;
}
const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const tick = () => new Promise((resolve) => setImmediate(resolve));

async function throughInk(steps: Step[]): Promise<unknown[]> {
  const stdin = new TestInput();
  const stdout = new TestOutput();
  stdout.on("data", () => {});
  const calls: unknown[] = [];
  function Probe() {
    ink.useInput((input: string, key: Record<string, unknown>) => {
      calls.push([input, key]);
    });
    return React.createElement(ink.Text, null, "probe");
  }
  const instance = ink.render(React.createElement(Probe), {
    stdin,
    stdout,
    debug: true,
    patchConsole: false,
    exitOnCtrlC: false,
  });
  await instance.waitUntilRenderFlush();
  await tick();
  let previous = steps[0]?.at ?? 0;
  for (const step of steps) {
    const gap = step.at - previous;
    previous = step.at;
    if (gap > 0) await sleep(gap);
    stdin.write(Buffer.from(step.bytes));
    await tick();
    await tick();
  }
  await sleep(60);
  instance.unmount();
  instance.cleanup();
  return calls.map((call) => {
    const [input, key] = call as [string, Record<string, unknown>];
    return [input, key];
  });
}

function compactCall(input: string, key: Record<string, unknown>): [string, string, string | null] {
  const flags = Object.keys(key)
    .filter((name) => name !== "eventType" && key[name] === true)
    .join(" ");
  return [input, flags, (key.eventType as string | undefined) ?? null];
}

const checkRandom = rng(5150);
let inkChecked = 0;
let inkCalls = 0;
for (let i = 0; i < 160; i += 1) {
  const steps = makeSteps(checkRandom, [0, 0, 60]);
  const want = reproduce(steps).emitted.map((data) => compactInput(data));
  const got = (await throughInk(steps)).map((call) => compactCall(...(call as [string, Record<string, unknown>])));
  if (JSON.stringify(got) !== JSON.stringify(want)) {
    console.error("reproduction differs from Ink for", JSON.stringify(steps));
    console.error(" ink:", JSON.stringify(got));
    console.error("repr:", JSON.stringify(want));
    process.exit(1);
  }
  inkChecked += 1;
  inkCalls += got.length;
}
console.log(`reproduction matches a real Ink render on ${inkChecked} sequences (${inkCalls} handler calls)`);

// --- The golden. ---------------------------------------------------------------------------

const random = rng(4242);
const sequences = [];
for (let i = 0; i < 2800; i += 1) {
  const steps = makeSteps(random, [0, 0, 0, 1, 5, 19, 20, 21, 50]);
  const { results, finalFlush, leftover, emitted } = reproduce(steps);
  sequences.push({
    steps,
    results,
    finalFlush,
    leftover,
    handler: emitted.map((data) => compactInput(data)),
  });
}

writeGolden("term", "input_parser.json", { runtime: runtimeInfo(), flushDelay: FLUSH_DELAY, sequences });
process.exit(0);

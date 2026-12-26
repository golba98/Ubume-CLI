/**
 * Goldens for `ubume_term::input::terminal_query_input`: the reply filter on its own, and the
 * whole query input (UTF-8 decoding, filtering, the 40/250/750 ms timers, deferred queries)
 * driven with a virtual clock. The reference's timers are replaced by a fake scheduler while
 * its code runs, so the golden does not depend on real timing.
 *
 * Run: bun parity/term/input_query.ts
 */
import { EventEmitter } from "node:events";
import { StringDecoder } from "node:string_decoder";
import { int, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { ESC, toBytes, vocabItem } from "./input_vocab.ts";

const { createTerminalReplyFilter, createTerminalQueryInput } = await load(
  "src/core/terminal/terminalQueryInput.ts",
);

const random = rng(777);

/** Splits a string at random code point boundaries. */
function chop(text: string): string[] {
  const points = [...text];
  if (points.length === 0) return [text];
  const mode = random();
  if (mode < 0.15) return [text];
  if (mode < 0.3 && points.length <= 80) return points;
  const cuts = new Set<number>();
  for (let n = int(random, 1, 6); n > 0; n -= 1) cuts.add(int(random, 1, Math.max(1, points.length - 1)));
  const bounds = [0, ...[...cuts].filter((c) => c > 0 && c < points.length).sort((a, b) => a - b), points.length];
  const parts: string[] = [];
  for (let i = 0; i + 1 < bounds.length; i += 1) parts.push(points.slice(bounds[i], bounds[i + 1]).join(""));
  return parts;
}

function chopBytes(bytes: number[]): number[][] {
  const mode = random();
  if (mode < 0.15 || bytes.length < 2) return [bytes];
  if (mode < 0.3 && bytes.length <= 80) return bytes.map((b) => [b]);
  const cuts = new Set<number>();
  for (let n = int(random, 1, 6); n > 0; n -= 1) cuts.add(int(random, 1, bytes.length - 1));
  const bounds = [0, ...[...cuts].sort((a, b) => a - b), bytes.length];
  const parts: number[][] = [];
  for (let i = 0; i + 1 < bounds.length; i += 1) parts.push(bytes.slice(bounds[i], bounds[i + 1]));
  return parts;
}

const extraFilterItems = [
  `${ESC}P>|${"x".repeat(600)}`,
  `${ESC}_Gi=314159;${"y".repeat(520)}${ESC}\\`,
  `${ESC}P>|${"😀".repeat(300)}`,
  `${ESC}[?${"1;".repeat(300)}c`,
  `${ESC}[6;${"9".repeat(600)}`,
  `${ESC}]11;rgb:${"f".repeat(510)}\u0007`,
  `${ESC}[?62;4`,
  `${ESC}[6;24;`,
  `${ESC}_Gi=314159`,
  `${ESC}]1337;Report`,
  `${ESC}]1337;ReportCellSize=1;2${ESC}x`,
  `${ESC}_Gi=314159;OK${ESC}x`,
];

const replyItems = [
  `${ESC}[?62;4c`,
  `${ESC}[?1;2c`,
  `${ESC}P>|kitty(0.35.2)${ESC}\\`,
  `${ESC}_Gi=314159;OK${ESC}\\`,
  `${ESC}_Gi=314159;ENOENT${ESC}\\`,
  `${ESC}]11;rgb:ffff/aaaa/0000\u0007`,
  `${ESC}]11;rgb:1e1e/1e1e/2e2e${ESC}\\`,
  `${ESC}[6;24;12t`,
  `${ESC}]1337;ReportCellSize=20;9;2\u0007`,
  `${ESC}]1337;Capabilities=F${ESC}\\`,
  `${ESC}[?31u`,
  `${ESC}[12;40R`,
];

function filterItem(): string {
  if (random() < 0.03) return pick(random, extraFilterItems);
  if (random() < 0.3) return pick(random, replyItems);
  const item = vocabItem(random);
  return typeof item === "string" ? item : Buffer.from(item).toString("utf8");
}

// --- Reply filter. -------------------------------------------------------------------------

const filterSequences = [];
for (let i = 0; i < 2500; i += 1) {
  const filter = createTerminalReplyFilter();
  let text = "";
  for (let n = int(random, 1, 8); n > 0; n -= 1) text += filterItem();
  const switchAt = random() < 0.15 ? int(random, 0, 4) : -1;
  const pushes = chop(text).map((chunk, index) => {
    const active = switchAt < 0 ? true : index >= switchAt ? random() < 0.5 : true;
    const result = filter.push(chunk, active);
    return {
      chunk,
      active,
      input: result.input,
      replies: result.replies,
      hasPending: filter.hasPending(),
      isReplyPrefix: filter.isReplyPrefix(),
    };
  });
  filterSequences.push({ pushes, flush: filter.flush() });
}

// --- Whole query input with fake timers. ---------------------------------------------------

type Timer = { id: number; due: number; fn: () => void };
let now = 0;
let nextId = 1;
let timers: Timer[] = [];
const fakeSetTimeout = (fn: () => void, delay: number) => {
  const timer = { id: nextId++, due: now + delay, fn };
  timers.push(timer);
  return timer.id;
};
const fakeClearTimeout = (id: number | undefined) => {
  timers = timers.filter((timer) => timer.id !== id);
};
function advanceTo(target: number) {
  for (;;) {
    const due = timers.filter((timer) => timer.due <= target).sort((a, b) => a.due - b.due || a.id - b.id)[0];
    if (!due) break;
    timers = timers.filter((timer) => timer !== due);
    now = due.due;
    due.fn();
  }
  now = target;
}

class FakeSource extends EventEmitter {
  isTTY = true;
  isRaw = false;
  setRawMode(enabled: boolean) {
    this.isRaw = enabled;
    return this;
  }
  resume() {
    return this;
  }
  pause() {
    return this;
  }
  ref() {
    return this;
  }
  unref() {
    return this;
  }
}

const QUERY = `${ESC}_Ga=q,i=314159,s=1,v=1,f=24,t=d;AAAA${ESC}\\${ESC}[>q${ESC}[c`;
const realSetTimeout = globalThis.setTimeout;
const realClearTimeout = globalThis.clearTimeout;

const sessions = [];
const decoderChecks: { chunks: number[][]; texts: string[] }[] = [];
for (let i = 0; i < 1000; i += 1) {
  now = 0;
  timers = [];
  const source = new FakeSource();
  if (random() < 0.7) source.isRaw = true;
  const initialRaw = source.isRaw;
  // biome-ignore lint/suspicious/noExplicitAny: test double replaces the global timer API.
  (globalThis as any).setTimeout = fakeSetTimeout;
  // biome-ignore lint/suspicious/noExplicitAny: test double replaces the global timer API.
  (globalThis as any).clearTimeout = fakeClearTimeout;
  const steps: Record<string, unknown>[] = [];
  try {
    const written: string[] = [];
    let output: { kind: string; value: string; query?: number }[] = [];
    const queryInput = createTerminalQueryInput(source, (data: string) => written.push(data));
    queryInput.stream.write = (data: string) => {
      output.push({ kind: "input", value: String(data) });
      return true;
    };
    let queryCount = 0;
    const record = (step: Record<string, unknown>) => {
      steps.push({ ...step, now, written: written.splice(0), output });
      output = [];
    };
    const plan: string[] = [];
    const items = int(random, 1, 10);
    for (let n = 0; n < items; n += 1) {
      const r = random();
      if (r < 0.15) plan.push("query");
      else if (r < 0.25) plan.push(pick(random, ["raw-on", "raw-off"]));
      else if (r < 0.5) plan.push("wait");
      else plan.push("data");
    }
    if (random() < 0.8) plan.splice(int(random, 0, Math.min(2, plan.length)), 0, "query");
    plan.push("end");
    for (const action of plan) {
      if (action === "query") {
        const id = queryCount++;
        queryInput.query(QUERY, (reply: string) => output.push({ kind: "reply", value: reply, query: id }));
        record({ action: "query", raw: source.isRaw });
      } else if (action === "raw-on" || action === "raw-off") {
        queryInput.stream.setRawMode(action === "raw-on");
        record({ action });
      } else if (action === "wait") {
        advanceTo(now + pick(random, [0, 1, 10, 39, 40, 41, 100, 249, 250, 251, 700, 749, 750, 751, 800]));
        record({ action: "wait" });
      } else if (action === "data") {
        let bytes: number[] = [];
        for (let n = int(random, 1, 5); n > 0; n -= 1) {
          bytes = bytes.concat(random() < 0.4 ? [...Buffer.from(filterItem())] : toBytes(vocabItem(random)));
        }
        const chunks = chopBytes(bytes);
        for (const chunk of chunks) {
          source.emit("data", Buffer.from(chunk));
          record({ action: "data", bytes: chunk });
          if (random() < 0.3) {
            advanceTo(now + pick(random, [0, 5, 39, 40, 41, 249, 250, 251]));
            record({ action: "wait" });
          }
        }
        const decoder = new StringDecoder("utf8");
        decoderChecks.push({ chunks, texts: chunks.map((chunk) => decoder.write(Buffer.from(chunk))) });
      } else {
        advanceTo(now + 100_000);
        record({ action: "wait" });
      }
    }
    queryInput.dispose();
  } finally {
    globalThis.setTimeout = realSetTimeout;
    globalThis.clearTimeout = realClearTimeout;
  }
  sessions.push({ initialRaw, steps });
}

// --- Raw byte decoding on its own. ---------------------------------------------------------

const decoderCases = [];
for (let i = 0; i < 1500; i += 1) {
  const bytes: number[] = [];
  for (let n = int(random, 1, 12); n > 0; n -= 1) {
    const r = random();
    if (r < 0.4) bytes.push(int(random, 0x80, 0xff));
    else if (r < 0.6) bytes.push(int(random, 0, 0x7f));
    else bytes.push(...Buffer.from(pick(random, ["é", "€", "😀", "中", "\u{10ffff}", "\u0080", "߿", "￿"])));
  }
  const chunks = chopBytes(bytes);
  const decoder = new StringDecoder("utf8");
  decoderCases.push({ chunks, texts: chunks.map((chunk) => decoder.write(Buffer.from(chunk))) });
}

writeGolden("term", "input_filter.json", { runtime: runtimeInfo(), filter: filterSequences });
writeGolden("term", "input_query.json", {
  runtime: runtimeInfo(),
  query: QUERY,
  sessions,
  decoder: [...decoderCases, ...decoderChecks],
});

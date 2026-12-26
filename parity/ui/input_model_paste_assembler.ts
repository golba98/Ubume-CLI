/**
 * Goldens for `ubume_ui::chrome::composer::paste_assembler`: seeded scripts of input chunks,
 * settle-timer firings and disposal fed to the reference's `PasteAssembler` with a hand-driven
 * timer, recording what each operation emits and whether the timer is armed afterwards.
 */
import { load, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { assertWellFormed, FRAGMENTS, int, pick, randomText } from "./input_model_corpus.ts";

const { PasteAssembler } = await load("src/ui/chrome/composer/pasteAssembler.ts");

const random = rng(4_242);
const chance = (probability: number) => random() < probability;

const markers = ["\x1b[200~", "[200~", "\x1b[201~", "[201~", "\x1b[200", "[20", "1~", "\x1b"];
const chunkFragments = [...FRAGMENTS, ...markers, ...markers];

function chunk(): string {
  const roll = random();
  if (roll < 0.45) return pick(random, ["a", "b", " ", "\n", "😀", "字", "\r", "\r\n", "\x7f", "\x1b[A"]);
  if (roll < 0.7) return randomText(random, int(random, 1, 6), chunkFragments);
  if (roll < 0.9) return randomText(random, int(random, 20, 60), chunkFragments);
  return "x".repeat(int(random, 60, 70)) + randomText(random, int(random, 0, 3), chunkFragments);
}

const scripts = Array.from({ length: 220 }, () => {
  let pending: number | null = null;
  let events: string[][] = [];
  const assembler = new PasteAssembler(
    { text: (text: string) => events.push(["text", text]), paste: (text: string) => events.push(["paste", text]) },
    {
      setTimeout: (callback: () => void, ms: number) => {
        pending = ms;
        pendingCallback = callback;
        return 1;
      },
      clearTimeout: () => {
        pending = null;
        pendingCallback = null;
      },
    },
  );
  let pendingCallback: (() => void) | null = null;
  const steps: unknown[] = [];
  for (let index = 0; index < int(random, 5, 60); index += 1) {
    events = [];
    const roll = random();
    let step: Record<string, unknown>;
    if (roll < 0.75) {
      const text = chunk();
      assembler.feed(text);
      step = { op: "feed", chunk: text };
    } else if (roll < 0.97) {
      const callback = pendingCallback;
      pending = null;
      pendingCallback = null;
      callback?.();
      step = { op: "fire" };
    } else {
      assembler.dispose();
      step = { op: "dispose" };
    }
    step.events = events;
    step.pending = pending;
    steps.push(step);
  }
  return steps;
});

const golden = { runtime: runtimeInfo(), scripts };
assertWellFormed(golden);
writeGolden("ui", "input_model_paste_assembler.json", golden);

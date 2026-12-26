/**
 * Goldens for `ubume_term::input::raw_arrow_keys` and the mouse-report test in
 * `ubume_term::input::raw_stdin_signals`: the raw-chunk detectors, over real sequences, their
 * concatenations and random fragments of them.
 *
 * Run: bun parity/term/input_raw.ts
 */
import { int, load, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { ESC, vocabItem } from "./input_vocab.ts";

const { getArrowDirection, getHorizontalArrowDirection } = await load("src/ui/input/rawArrowKeys.ts");
const { isMouseReportSequence } = await load("src/ui/input/rawStdinSignals.ts");

const random = rng(31337);
const asText = (item: string | number[]) => (typeof item === "string" ? item : Buffer.from(item).toString("utf8"));
const raws = new Set<string>(["", ESC, `${ESC}[`, `${ESC}[M`, `${ESC}[<`, `${ESC}[<1;2;3`, `${ESC}[<1;2;3M`, "[<0;26;24M", `${ESC}[1;2;3;4;5;6A`, `${ESC}O`, `${ESC}OA`, `${ESC}[٣A`, `${ESC}[<١;2;3M`, `x${ESC}[Ay`, `${ESC}${ESC}[D`]);
for (let i = 0; i < 6000; i += 1) {
  const parts: string[] = [];
  for (let n = int(random, 1, 4); n > 0; n -= 1) parts.push(asText(vocabItem(random)));
  let text = parts.join("");
  if (random() < 0.4) {
    const points = [...text];
    const start = int(random, 0, points.length);
    text = points.slice(start, int(random, start, points.length)).join("");
  }
  raws.add(text);
}
const cases = [...raws].map((raw) => [
  raw,
  getArrowDirection(raw),
  getHorizontalArrowDirection(raw),
  isMouseReportSequence(raw),
]);
writeGolden("term", "input_raw.json", { runtime: runtimeInfo(), cases });

/**
 * Goldens for `responsivePickerViewport.ts`: an exhaustive sweep of list lengths, selections,
 * row budgets, chrome rows and previous offsets, plus a seeded corpus of hostile inputs (NaN,
 * infinities, fractions, negatives, large integers and a missing offset).
 *
 * The sweep is stored compactly: the ranges, then one character per output field in base 36,
 * in the loop order item count, selection, rows, chrome, offset.
 */
import { int, oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const { calculateResponsivePickerViewport } = await import(oracle("src/ui/panels/responsivePickerViewport.ts"));

const ranges = {
  itemCount: [0, 11],
  selectedIndex: [-1, 12],
  availableRows: [0, 11],
  chromeRows: [0, 4],
  scrollOffset: [-1, 12],
};
const digit = (value: number) => {
  if (!Number.isInteger(value) || value < 0 || value >= 36) throw new Error(`sweep value ${value} out of range`);
  return value.toString(36);
};
let sweep = "";
for (let itemCount = ranges.itemCount[0]!; itemCount <= ranges.itemCount[1]!; itemCount++) {
  for (let selectedIndex = ranges.selectedIndex[0]!; selectedIndex <= ranges.selectedIndex[1]!; selectedIndex++) {
    for (let availableRows = ranges.availableRows[0]!; availableRows <= ranges.availableRows[1]!; availableRows++) {
      for (let chromeRows = ranges.chromeRows[0]!; chromeRows <= ranges.chromeRows[1]!; chromeRows++) {
        for (let scrollOffset = ranges.scrollOffset[0]!; scrollOffset <= ranges.scrollOffset[1]!; scrollOffset++) {
          const v = calculateResponsivePickerViewport({ itemCount, selectedIndex, availableRows, chromeRows, scrollOffset });
          sweep += digit(v.start) + digit(v.end) + digit(v.capacity) + digit(v.selectedIndex) + (v.hasOverflow ? "1" : "0")
            + digit(v.hiddenAbove) + digit(v.hiddenBelow);
        }
      }
    }
  }
}

/** A JSON-safe number: non-finite values are written as strings. */
const enc = (value: number | undefined) =>
  value === undefined ? null : Number.isFinite(value) ? value : String(value);

const random = rng(0x5e1ec7);
const SPECIAL = [Number.NaN, Infinity, -Infinity, -0, 0.5, 1.5, 2.999, -0.5, -1, -7, 2 ** 31, 2 ** 40, 2 ** 52, 2 ** 53 - 1];
function value(max: number): number {
  const roll = random();
  if (roll < 0.15) return pick(random, SPECIAL);
  if (roll < 0.3) return int(random, -5, max) + pick(random, [0.25, 0.5, 0.75, 0.999]);
  if (roll < 0.4) return int(random, 0, 2 ** 40);
  return int(random, -3, max);
}
const cases: unknown[] = [];
for (let i = 0; i < 6000; i++) {
  const max = pick(random, [5, 30, 200, 5000]);
  const options: Record<string, number> = {
    itemCount: value(max),
    selectedIndex: value(max),
    availableRows: value(Math.min(max, 80)),
    chromeRows: value(12),
  };
  const withOffset = random() < 0.85;
  if (withOffset) options.scrollOffset = value(max);
  const out = calculateResponsivePickerViewport(options);
  cases.push({
    itemCount: enc(options.itemCount), selectedIndex: enc(options.selectedIndex), availableRows: enc(options.availableRows),
    chromeRows: enc(options.chromeRows), scrollOffset: enc(options.scrollOffset),
    out,
  });
}

writeGolden("ui", "panels_generic_viewport.json", { runtime: runtimeInfo(), ranges, sweep, cases });

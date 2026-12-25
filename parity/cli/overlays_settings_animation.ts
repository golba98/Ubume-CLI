/**
 * Records the logo rendering preview over time in the reference App: the frames it writes after
 * a replay, with the startup animation allowed and not allowed, on a tall and on a low terminal.
 * What `golden/cli/overlays_settings_animation.json` holds; `tests/overlays_settings_animation.rs`
 * replays the same keys and compares every frame the reference wrote.
 */
import { DOWN, ENTER, resetSettings, setup, sleep, start, writeProviders } from "./overlays_settings_support.ts";
import { writeGolden } from "../lib.ts";

const h = await setup();

interface Scenario {
  name: string;
  /** Keys that reach the logo rendering picker. */
  keys: string[];
  /** The key that replays. */
  replay: string[];
  size: [number, number];
}
const TO_PICKER = [DOWN, DOWN, DOWN, ENTER];
const ANIMATION_OFF = [DOWN, ENTER, DOWN, ENTER];
const SCENARIOS: Scenario[] = [
  { name: "replay-key-100x30", keys: TO_PICKER, replay: ["r"], size: [100, 30] },
  { name: "replay-key-80x24", keys: TO_PICKER, replay: ["r"], size: [80, 24] },
  { name: "replay-item-100x30", keys: TO_PICKER, replay: [DOWN, DOWN, DOWN, DOWN, DOWN, ENTER], size: [100, 30] },
  { name: "replay-low-60x20", keys: TO_PICKER, replay: ["r"], size: [60, 20] },
  { name: "replay-low-60x10", keys: TO_PICKER, replay: ["r"], size: [60, 10] },
  { name: "replay-low-then-again", keys: TO_PICKER, replay: ["r", "r"], size: [60, 20] },
  { name: "replay-animation-off", keys: [...ANIMATION_OFF, ...TO_PICKER.map((k) => k)], replay: ["r"], size: [100, 30] },
  { name: "replay-low-animation-off", keys: [...ANIMATION_OFF, ...TO_PICKER], replay: ["r"], size: [60, 20] },
];

const runs: unknown[] = [];
for (const scenario of SCENARIOS) {
  resetSettings(h);
  writeProviders(h, {});
  const [columns, rows] = scenario.size;
  const app = await start(h, columns, rows);
  await app.open("/preferences");
  for (const key of scenario.keys) await app.key(key);
  await app.key("", 300);
  const base = app.all();
  // Record every change of the output for a second after the replay.
  const deltas: { at: number; text: string }[] = [];
  let seen = app.writes.length;
  const began = performance.now();
  const timer = setInterval(() => {
    if (app.writes.length > seen) {
      deltas.push({ at: Math.round(performance.now() - began), text: app.writes.slice(seen).join("") });
      seen = app.writes.length;
    }
  }, 5);
  for (const key of scenario.replay) await app.key(key, 40);
  await sleep(1100);
  clearInterval(timer);
  await app.stop();
  runs.push({ name: scenario.name, columns, rows, keys: scenario.keys, replay: scenario.replay, base, deltas });
}
writeGolden("cli", "overlays_settings_animation.json", { runs });
process.exit(0);

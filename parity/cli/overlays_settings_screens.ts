/**
 * Renders the reference App in-process and records the overlay frame of each settings screen at
 * three sizes: what `golden/cli/overlays_settings_screens.json` holds. Rust draws the same
 * screens in `tests/overlays_settings_screens.rs` and compares them cell by cell.
 */
import {
  DOWN, END, ENTER, ESC, LEFT, RIGHT, UP,
  resetSettings, setup, start, writeProviders,
} from "./overlays_settings_support.ts";
import { writeGolden } from "../lib.ts";

const h = await setup();

const CODEXA = { activeRoute: { providerId: "codexa-native", modelId: "codexa-934m-base", backendKind: "codexa-native-pytorch", reasoning: "none" } };
const codexa = (codexaNative: unknown) => ({ ...CODEXA, providers: { "codexa-native": { codexaNative } } });

interface Scenario {
  name: string;
  open: string;
  keys: string[];
  /** Saved provider choices, when the scenario needs a route. */
  providers?: unknown;
  /** Environment variables for this scenario. */
  env?: Record<string, string>;
}
const SCENARIOS: Scenario[] = [
  { name: "preferences", open: "/preferences", keys: [] },
  { name: "preferences-rendering-selected", open: "/preferences", keys: [DOWN, DOWN, DOWN] },
  { name: "preferences-last-selected", open: "/preferences", keys: [END] },
  { name: "preferences-after-up", open: "/preferences", keys: [DOWN, DOWN, UP] },
  { name: "preferences-animation-disabled", open: "/preferences", keys: [DOWN, ENTER, DOWN, ENTER] },
  { name: "preferences-theme-picker", open: "/preferences", keys: [DOWN, DOWN, ENTER] },
  { name: "rendering-picker", open: "/preferences", keys: [DOWN, DOWN, DOWN, ENTER] },
  { name: "rendering-picker-highlight", open: "/preferences", keys: [DOWN, DOWN, DOWN, ENTER, DOWN] },
  { name: "rendering-picker-solid", open: "/preferences", keys: [DOWN, DOWN, DOWN, ENTER, END, UP, UP] },
  { name: "rendering-picker-last", open: "/preferences", keys: [DOWN, DOWN, DOWN, ENTER, END] },
  { name: "rendering-replay-still", open: "/preferences", keys: [DOWN, DOWN, DOWN, ENTER, "r"], env: { UBUME_NO_STARTUP_ANIMATION: "1" } },
  { name: "rendering-chosen", open: "/preferences", keys: [DOWN, DOWN, DOWN, ENTER, DOWN, ENTER] },
  { name: "rendering-usage-line", open: "/preferences", keys: [DOWN, DOWN, DOWN, DOWN, ENTER, DOWN, DOWN, DOWN, ENTER, DOWN, DOWN, DOWN, ENTER] },
  { name: "settings-panel", open: "/settings", keys: [] },
  { name: "settings-right", open: "/settings", keys: [RIGHT] },
  { name: "settings-moved", open: "/settings", keys: [DOWN, LEFT, DOWN, RIGHT] },
  { name: "settings-up-clamped", open: "/settings", keys: [UP, LEFT] },
  { name: "codexa-settings", open: "/settings", keys: [], providers: CODEXA },
  { name: "codexa-settings-moved", open: "/settings", keys: [DOWN, RIGHT, DOWN, DOWN, RIGHT, RIGHT], providers: CODEXA },
  { name: "codexa-settings-custom", open: "/settings", keys: [RIGHT, RIGHT], providers: codexa({ generation: { preset: "custom", temperature: 0.3, top_k: 50 } }) },
  { name: "codexa-settings-invalid", open: "/settings", keys: [], providers: codexa({ generation: { temperature: -1 } }) },
  { name: "codexa-settings-invalid-keys", open: "/settings", keys: [DOWN, RIGHT, ENTER, ESC], providers: codexa({ generation: { temperature: -1 } }) },
];
const SIZES: [number, number][] = [
  [100, 30],
  [80, 24],
  [60, 20],
];

const frames: unknown[] = [];
for (const scenario of SCENARIOS) {
  for (const [columns, rows] of SIZES) {
    resetSettings(h);
    writeProviders(h, scenario.providers ?? {});
    for (const [name, value] of Object.entries(scenario.env ?? {})) process.env[name] = value;
    const app = await start(h, columns, rows);
    await app.open(scenario.open);
    for (const key of scenario.keys) await app.key(key);
    await app.key("", 300);
    const ansi = app.all();
    await app.stop();
    for (const name of Object.keys(scenario.env ?? {})) delete process.env[name];
    frames.push({
      name: scenario.name,
      columns,
      rows,
      open: scenario.open,
      keys: scenario.keys,
      providers: scenario.providers ?? null,
      env: scenario.env ?? {},
      ansi,
    });
  }
}
writeGolden("cli", "overlays_settings_screens.json", { frames });
process.exit(0);

/**
 * Goldens for `UpdateAvailableCard.tsx`: the real card rendered by the reference's Ink with
 * `renderToString`, for ordinary, unusual and hostile version strings, the default and custom
 * update commands, widths from none through cramped, fractional and roomy, all eight themes
 * and several terminal widths.
 */
import { h, hostile, ink, THEMES, themeFor, withContexts } from "./panel_lib.ts";
import { oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const card = await import(oracle("src/ui/chrome/UpdateAvailableCard.tsx"));

const random = rng(0xca4d);
const VERSIONS: [string, string][] = [
  ["1.0.3", "1.0.2"], ["2.0.0", "1.9.9"], ["10.20.300", "9.99.999"], ["v1.0.0-beta.1", " 1.2.3 "],
  ["", ""], ["雪", "👩🏽‍💻"], ["1.0.0+build", "x".repeat(40)], ["0.1.19", "0.1.18-dev local"],
];
const COMMANDS = [
  undefined, undefined, "bun add -g @golba98/ubume@latest", "", "pnpm add -g ubume@latest",
  "yarn global add ubume@latest 日本語のコマンド 👩🏽‍💻",
];
const WIDTHS = [undefined, undefined, 1, 5, 8, 9, 10, 11, 12, 20, 30, 38, 40, 41, 60, 100, 10.5, 0, -3];
const COLUMNS = [120, 40, 20, 200];

const cases: unknown[] = [];
function record(theme: string, columns: number, props: Record<string, unknown>) {
  const element = withContexts(theme, null, h(card.UpdateAvailableCard, props));
  cases.push({ theme, columns, props, frame: ink.renderToString(element, { columns }) });
}

let index = 0;
for (const [latestVersion, currentVersion] of VERSIONS) {
  for (const updateCommand of COMMANDS) {
    for (const width of WIDTHS) {
      if (random() > 0.35) continue;
      record(themeFor(index++), pick(random, COLUMNS), { latestVersion, currentVersion, updateCommand, width });
    }
  }
}
for (let i = 0; i < 40; i++) {
  record(themeFor(index++), pick(random, COLUMNS), {
    latestVersion: hostile(random, 3), currentVersion: hostile(random, 3),
    updateCommand: random() < 0.5 ? undefined : hostile(random, 4), width: pick(random, WIDTHS),
  });
}
for (const theme of THEMES) {
  record(theme, 120, { latestVersion: "1.0.3", currentVersion: "1.0.2" });
  record(theme, 120, { latestVersion: "1.0.3", currentVersion: "1.0.2", width: 40 });
}

writeGolden("ui", "chrome_update_card.json", {
  runtime: runtimeInfo(), contentRows: card.UPDATE_CARD_CONTENT_ROWS, rows: card.UPDATE_CARD_ROWS, cases,
});

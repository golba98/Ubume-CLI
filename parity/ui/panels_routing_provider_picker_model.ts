/**
 * Goldens for `providerPickerModel.ts`, the pure half of the provider picker: the Codexa Native
 * grouping and drill-in rows, the Local backend rows, the initial row, titles and hints, the
 * table layout for every inner width, the responsive window swept exhaustively over list
 * lengths, selections and row budgets, and the key resolver over every key against random
 * picker contexts. Provider lists come from the real registry (with and without the local-dev
 * channel, saved defaults and active routes) and from generated records with hostile names
 * and random default, active and unavailable flags. Registry records name files in the isolated
 * data folder; it is written as `/fixture`.
 *
 * The window sweep is stored compactly: one character per output field in base 36, in the
 * loop order of `ranges`.
 */
import { isolate, oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const root = isolate();

const model = await import(oracle("src/ui/panels/providerPickerModel.ts"));
const { buildProviderRegistry } = await import(oracle("src/core/providerLauncher/registry.ts"));

// biome-ignore lint/suspicious/noExplicitAny: reference values are untyped here.
type Any = any;

const random = rng(0x9c0de);
const chance = (p: number) => random() < p;

const IDS = ["openai", "anthropic", "google", "mistral", "local", "codexa-native", "codexa-cupy"];
const NAMES = ["OpenAI", "Anthropic", "Google", "Local", "Mistral Vibe", "Codexa PyTorch", "", " ", "日本語のプロバイダー", "😀 Provider", "x".repeat(70), "a\tb", "Ünïcödé"];
const MODES = ["providers", "codexa-native-models", "local-backends"];
const BACKENDS = ["lm-studio", "unsloth"];

function mock(id: string): Any {
  return {
    id,
    displayName: chance(0.6) ? pick(random, NAMES) : id,
    currentModel: pick(random, ["gpt-5.4-mini", "claude-opus", "", `${id}-model`, "Local server"]),
    backendType: pick(random, ["openai-api-key", "codex-cli-auth", "local-openai-compatible", "codexa-cupy", "unavailable"]),
    routeMode: pick(random, ["in-ubume", "launch-only"]),
    enabled: chance(0.7),
    statusLabel: pick(random, ["Enabled", "Disabled", ""]),
    launchCommand: chance(0.3) ? { executable: "tool", args: ["--x"] } : null,
    isDefault: chance(0.2),
    isActiveRoute: chance(0.2),
    routeUnavailableReason: chance(0.3) ? pick(random, ["Not installed", "", "No GPU"]) : null,
  };
}

/** A registry result with the isolated data folder written as `/fixture`, so no path of this machine is kept. */
const scrub = (providers: Any[]): Any[] => JSON.parse(JSON.stringify(providers).split(root).join("/fixture"));
const registries: Any[][] = [
  buildProviderRegistry({ activeModel: "gpt-5.4" }),
  buildProviderRegistry({ activeModel: "gpt-5.4-mini", workspaceConfig: { workspaceDefaultProviderId: "openai" } }),
  buildProviderRegistry({ activeModel: "gpt-5.4-mini", env: { UBUME_CHANNEL: "local-dev" } }),
  buildProviderRegistry({ activeModel: "gpt-5.4", env: { UBUME_CHANNEL: "local-dev" }, workspaceConfig: { workspaceDefaultProviderId: "codexa-cupy", activeRoute: { providerId: "codexa-cupy", modelId: "cupy-model" } } }),
  buildProviderRegistry({ activeModel: "gpt-5.4", workspaceConfig: { workspaceDefaultProviderId: "local", activeRoute: { providerId: "local", modelId: "qwen", localBackend: "unsloth" } } }),
  buildProviderRegistry({ activeModel: "gpt-5.4", env: { UBUME_CHANNEL: "local-dev" }, workspaceConfig: { activeRoute: { providerId: "codexa-native", modelId: "native-model" } } }),
];
const lists: Any[][] = [...registries.map(scrub), []];
for (let i = 0; i < 150; i++) {
  lists.push(Array.from({ length: Math.floor(random() * 9) }, () => mock(pick(random, chance(0.4) ? ["codexa-native", "codexa-cupy", "local"] : IDS))));
}

const providerCases = lists.map((providers) => ({
  providers,
  grouped: model.groupCodexaNativeProviders(providers),
  nativeModels: model.getCodexaNativeModelProviders(providers),
  localRows: BACKENDS.map((backend) => model.buildLocalBackendRows(providers, backend)),
  initialIndex: [undefined, ...IDS].map((id) => model.getInitialProviderIndex(model.groupCodexaNativeProviders(providers), id)),
}));

const localBackendAt = Array.from({ length: 7 }, (_, index) => [index - 2, model.localBackendAt(index - 2)]);
const titles = MODES.map((mode) => [mode, model.getProviderPickerTitle(mode), model.getProviderPickerHelp(mode)]);
const tableLayouts: unknown[] = [];
for (let innerWidth = -5; innerWidth <= 260; innerWidth++) {
  for (const isMicro of [false, true]) tableLayouts.push([innerWidth, isMicro, model.getTableLayout(innerWidth, isMicro)]);
}

// ─── Window sweep ────────────────────────────────────────────────────────────

const ranges = {
  itemCount: [0, 12],
  selectedIndex: [-1, 13],
  availableRows: [0, 15],
  scrollOffset: [0, 1, 3, 7, 12],
  activeRouteIndex: [-1, 0, 2, 5, 9, 12],
};
const digit = (value: number) => {
  if (!Number.isInteger(value) || value < 0 || value >= 36) throw new Error(`sweep value ${value} out of range`);
  return value.toString(36);
};
const bit = (value: boolean) => (value ? "1" : "0");
let sweep = "";
for (let itemCount = ranges.itemCount[0]!; itemCount <= ranges.itemCount[1]!; itemCount++) {
  for (let selectedIndex = ranges.selectedIndex[0]!; selectedIndex <= ranges.selectedIndex[1]!; selectedIndex++) {
    for (let availableRows = ranges.availableRows[0]!; availableRows <= ranges.availableRows[1]!; availableRows++) {
      for (const scrollOffset of ranges.scrollOffset) {
        for (const activeRouteIndex of ranges.activeRouteIndex) {
          const w = model.calculateProviderPickerWindow({ itemCount, selectedIndex, availableRows, scrollOffset, activeRouteIndex });
          if (w.renderMode !== "compact") throw new Error("unexpected render mode");
          sweep += digit(w.start) + digit(w.end) + digit(w.capacity) + digit(w.selectedIndex) + bit(w.hasOverflow)
            + digit(w.hiddenAbove) + digit(w.hiddenBelow) + bit(w.showRange) + bit(w.showBorder) + bit(w.showTitle);
        }
      }
    }
  }
}
const windows: unknown[] = [];
for (let i = 0; i < 1500; i++) {
  const itemCount = Math.floor(random() * 200);
  const params = {
    itemCount,
    selectedIndex: Math.floor(random() * (itemCount + 4)) - 2,
    availableRows: Math.floor(random() * 60),
    scrollOffset: Math.floor(random() * (itemCount + 4)),
    activeRouteIndex: Math.floor(random() * (itemCount + 2)) - 1,
  };
  windows.push({ params, out: model.calculateProviderPickerWindow(params) });
}

// ─── Key resolver ────────────────────────────────────────────────────────────

const FLAGS = ["ctrl", "escape", "home", "end", "pageUp", "pageDown", "upArrow", "downArrow", "return"];
const INPUTS = ["", "j", "k", "m", "M", "u", "U", "s", "S", "x", "q", "c", "r", "R", "\r", "mu", "é"];
const noKey = () => Object.fromEntries(FLAGS.map((flag) => [flag, false]));
const KEYS: [string, Any][] = [];
for (const input of INPUTS) KEYS.push([input, noKey()]);
for (const flag of FLAGS) KEYS.push([flag === "return" ? "\r" : "", { ...noKey(), [flag]: true }]);
KEYS.push(["c", { ...noKey(), ctrl: true }], ["q", { ...noKey(), ctrl: true }], ["m", { ...noKey(), ctrl: true }]);
KEYS.push(["", { ...noKey(), escape: true, ctrl: true }], ["j", { ...noKey(), upArrow: true }], ["m", { ...noKey(), return: true }]);
KEYS.push(["s", { ...noKey(), home: true }], ["", { ...noKey(), pageDown: true, pageUp: true }]);

const keyCases: unknown[] = [];
for (let i = 0; i < 260; i++) {
  const groupedSource = pick(random, lists);
  const groupedProviders = model.groupCodexaNativeProviders(groupedSource);
  const codexaNativeModels = chance(0.7) ? model.getCodexaNativeModelProviders(pick(random, lists)) : [];
  const mode = pick(random, MODES);
  const rows = mode === "providers" ? groupedProviders : mode === "codexa-native-models" ? codexaNativeModels : model.buildLocalBackendRows(groupedSource, pick(random, BACKENDS));
  const selectedIndex = Math.floor(random() * (rows.length + 3)) - 1;
  const context = {
    mode,
    rowCount: chance(0.9) ? rows.length : Math.floor(random() * 10),
    pageSize: 1 + Math.floor(random() * 9),
    selectedProvider: chance(0.9) ? rows[Math.max(0, Math.min(rows.length - 1, selectedIndex))] : chance(0.5) ? undefined : mock(pick(random, IDS)),
    selectedIndex,
    groupedProviders,
    codexaNativeModels,
    localBackendRowCount: pick(random, [0, 2, 2]),
    activeLocalBackend: pick(random, BACKENDS),
  };
  keyCases.push({ context, commands: KEYS.map(([input, key]) => model.resolveProviderPickerKey(input, key, context)) });
}

writeGolden("ui", "panels_routing_provider_picker_model.json", {
  runtime: runtimeInfo(), providerCases, localBackendAt, titles, tableLayouts, keys: KEYS, keyCases,
});
writeGolden("ui", "panels_routing_provider_picker_window.json", { runtime: runtimeInfo(), ranges, sweep, windows });
process.exit(0);

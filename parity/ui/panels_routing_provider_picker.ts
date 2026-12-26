/**
 * Goldens for `ProviderPicker.tsx`: the real component drawn by the reference's Ink, inside the
 * layout contexts AppShell gives the `provider-picker` screen and on its own with only a
 * terminal layout (as the reference's tests draw it). Provider lists come from the real
 * registry (with and without the local-dev channel, saved defaults and active routes) and from
 * generated records (many rows, long, wide and hostile names, an active route far down, none at
 * all). Every theme and every size of `SIZES` is drawn; key sequences (moves past both ends,
 * paging, the drill-ins into Codexa Native and Local, every action key, R in the Local list,
 * Esc to go back and to close, refocusing with Tab, several keys in one chunk) record the frame
 * and the callbacks after each key; and props changes while open (a provider list that shrinks
 * under the picker, new backend statuses, a selection message, a new active backend, a resize)
 * record how the picker follows them.
 *
 * Static frames go to `panels_routing_provider_picker_frames.json`, key sequences at every size to
 * `panels_routing_provider_picker_keys.json`, the named sequences to `..._named.json`, the props
 * changes to `..._changes.json`, and the registry lists the ported reference
 * tests use to `panels_routing_provider_picker_registry.json`.
 */
import { h, hostile, layoutModule, SIZES, type Step, THEMES, themeFor } from "./panel_lib.ts";
import { driveFresh } from "./panels_generic_lib.ts";
import { scrub, shellContexts, withShell } from "./panels_routing_lib.ts";
import { oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const { ProviderPicker } = await import(oracle("src/ui/panels/ProviderPicker.tsx"));
const model = await import(oracle("src/ui/panels/providerPickerModel.ts"));
const { buildProviderRegistry } = await import(oracle("src/core/providerLauncher/registry.ts"));

// biome-ignore lint/suspicious/noExplicitAny: reference values are untyped here.
type Any = any;

const random = rng(0x70c1d3);
const chance = (p: number) => random() < p;

// ─── Provider lists ──────────────────────────────────────────────────────────

const registry = (options: Any) => scrub(buildProviderRegistry(options));
const REGISTRIES: Record<string, Any[]> = {
  plain: registry({ activeModel: "gpt-5.4" }),
  mini: registry({ activeModel: "gpt-5.4-mini" }),
  harness: registry({ activeModel: "gpt-5.4", workspaceConfig: { workspaceDefaultProviderId: "openai" } }),
  miniDefault: registry({ activeModel: "gpt-5.4-mini", workspaceConfig: { workspaceDefaultProviderId: "openai" } }),
  localDev: registry({ activeModel: "gpt-5.4-mini", env: { UBUME_CHANNEL: "local-dev" } }),
  localDevDefault: registry({
    activeModel: "gpt-5.4-mini", workspaceConfig: { workspaceDefaultProviderId: "openai" }, env: { UBUME_CHANNEL: "local-dev" },
  }),
  cupyActive: registry({
    activeModel: "gpt-5.4", env: { UBUME_CHANNEL: "local-dev" },
    workspaceConfig: { workspaceDefaultProviderId: "codexa-cupy", activeRoute: { providerId: "codexa-cupy", modelId: "cupy-model" } },
  }),
  localActive: registry({
    activeModel: "gpt-5.4",
    workspaceConfig: { workspaceDefaultProviderId: "local", activeRoute: { providerId: "local", modelId: "qwen", localBackend: "unsloth" } },
  }),
  nativeActive: registry({
    activeModel: "gpt-5.4", env: { UBUME_CHANNEL: "local-dev" },
    workspaceConfig: { activeRoute: { providerId: "codexa-native", modelId: "native-model" } },
  }),
};

function mock(overrides: Any): Any {
  return {
    id: "openai", displayName: "OpenAI", currentModel: "gpt-5.4-mini", backendType: "openai-api-key", routeMode: "in-ubume",
    enabled: true, statusLabel: "Enabled", launchCommand: null, isDefault: false, isActiveRoute: false, routeUnavailableReason: null,
    ...overrides,
  };
}
const five = ["ProviderOne", "ProviderTwo", "ProviderThree", "ProviderFour", "ProviderFive"].map((displayName, i) =>
  mock({ id: ["openai", "anthropic", "google", "local", "mistral"][i], displayName }));
const names = ["OpenAI", "Anthropic", "Google", "Local", "Mistral", "ProviderSix", "ProviderSeven", "ProviderEight", "ProviderNine", "ProviderTen"];
// The reference's tests give the extra providers made-up ids; the typed id here takes the real ones.
const EXTRA = ["google", "mistral", "anthropic", "google", "mistral"];
const ten = names.map((displayName, i) => mock({ id: i < 5 ? ["openai", "anthropic", "google", "local", "mistral"][i] : EXTRA[i - 5], displayName }));
const many = Array.from({ length: 10 }, (_, i) => mock({ id: i === 0 ? "openai" : EXTRA[i % 5], displayName: `Provider${i + 1}` }));
const wide = [
  mock({ id: "openai", displayName: "日本語のプロバイダー名がとても長いプロバイダー日本語のプロバイダー名がとても長いプロバイダー" }),
  mock({ id: "anthropic", displayName: "😀 Emoji 👩🏽‍💻 provider 🇯🇵 with a family" }),
  mock({ id: "google", displayName: `${"Very long provider name ".repeat(10)}end` }),
  mock({ id: "local", displayName: "ｆｕｌｌｗｉｄｔｈ 한국어" }),
  mock({ id: "mistral", displayName: hostile(random, 3) }),
  mock({ id: "mistral", displayName: "" }),
];
const LISTS: Record<string, Any[]> = {
  ...REGISTRIES,
  one: [mock({ isDefault: true, isActiveRoute: true })],
  two: [mock({}), mock({ id: "anthropic", displayName: "Anthropic", currentModel: "claude-3-opus" })],
  five, ten, many, wide,
  activeLast: ten.map((provider, i) => (i === 9 ? { ...provider, isActiveRoute: true } : provider)),
  localOnly: [mock({ id: "local", displayName: "Local" })],
  empty: [],
};

const STATUSES = {
  mixed: { "lm-studio": { state: "not-running", label: "Not running" }, unsloth: { state: "no-model", label: "No model loaded" } },
  ready: { "lm-studio": { state: "ready", label: "Ready · qwen3-coder" }, unsloth: { state: "checking", label: "Checking…" } },
  loading: { "lm-studio": { state: "loading", label: "Loading model" }, unsloth: { state: "auth-required", label: "Sign-in required" } },
  failed: { "lm-studio": { state: "server-error", label: "Server error 500" }, unsloth: { state: "timeout", label: "日本語のとても長いステータスメッセージ😀 timed out after a long wait" } },
  half: { unsloth: { state: "auth-failed", label: "Authentication failed" } },
  idle: { "lm-studio": { state: "idle", label: "" }, unsloth: { state: "idle", label: "Idle" } },
};

interface Props {
  providers: Any[];
  initialProviderId?: string;
  activeLocalBackend?: string;
  localBackendStatuses?: Any;
  localSelectionMessage?: string;
  /** Explicit props the reference's tests pass. */
  availableRows?: number;
  panelLayout?: { mode: string; availableRows: number; availableCols: number };
  debug?: boolean;
}

const SHAPES: [string, Props][] = [
  ["plain", { providers: LISTS.plain! }],
  ["mini-default", { providers: LISTS.miniDefault!, initialProviderId: "anthropic" }],
  ["local-dev", { providers: LISTS.localDevDefault!, localBackendStatuses: STATUSES.mixed }],
  ["cupy-active", { providers: LISTS.cupyActive!, initialProviderId: "codexa-cupy", localBackendStatuses: STATUSES.ready }],
  ["local-active", { providers: LISTS.localActive!, activeLocalBackend: "unsloth", localBackendStatuses: STATUSES.failed, initialProviderId: "local" }],
  ["native-active", { providers: LISTS.nativeActive!, localBackendStatuses: STATUSES.loading }],
  ["one", { providers: LISTS.one! }],
  ["two", { providers: LISTS.two! }],
  ["five", { providers: LISTS.five! }],
  ["ten", { providers: LISTS.ten! }],
  ["active-last", { providers: LISTS.activeLast! }],
  ["many", { providers: LISTS.many!, initialProviderId: "mistral" }],
  ["wide", { providers: LISTS.wide!, localSelectionMessage: "  Connection\n unavailable.\t日本語 😀  " }],
  ["local-only", { providers: LISTS.localOnly!, localBackendStatuses: STATUSES.half }],
  ["empty", { providers: [] }],
];

function element(props: Props, theme: string, contexts: Any, layout: Any, log: unknown[]) {
  const { debug, ...rest } = props;
  return withShell(theme, contexts, h(ProviderPicker, {
    layout,
    ...rest,
    onAction: (...args: unknown[]) => log.push({ action: args }),
    onCancel: () => log.push("cancel"),
    onLocalBackendsOpen: () => log.push("open"),
    onLocalBackendsLeave: () => log.push("leave"),
  }));
}

function surroundings(cols: number, rows: number, shell: boolean) {
  const contexts = shell ? shellContexts(cols, rows, "provider-picker") : null;
  const layout = contexts ? contexts.layout : layoutModule.createLayoutSnapshot(cols, rows);
  const columns = contexts ? contexts.contentWidth : cols;
  return { contexts, layout, columns };
}

const record = (contexts: Any, layout: Any) => ({
  layout: { cols: layout.cols, rows: layout.rows, mode: layout.mode, contentWidth: layout.contentWidth },
  contexts: contexts
    ? {
        panelAvailableRows: contexts.panelAvailableRows,
        activePanelLayout: contexts.activePanelLayout,
        panelLayout: contexts.panelLayout,
        appLayoutBudget: contexts.appLayoutBudget,
      }
    : null,
});

async function drawCase(name: string, props: Props, theme: string, cols: number, rows: number, shell: boolean, steps: Step[] = []) {
  const { contexts, layout, columns } = surroundings(cols, rows, shell);
  const log: unknown[] = [];
  if (props.debug) process.env.UBUME_DEBUG_LAYOUT = "1";
  try {
    const result = await driveFresh(element(props, theme, contexts, layout, log), columns, rows, steps, log);
    return { name, theme, cols, rows, columns, shell, ...record(contexts, layout), props, ...result };
  } finally {
    delete process.env.UBUME_DEBUG_LAYOUT;
  }
}

// ─── Static frames ───────────────────────────────────────────────────────────

const staticCases: unknown[] = [];
let index = 0;
for (const [cols, rows] of SIZES) {
  for (const [name, props] of SHAPES) {
    for (const shell of [true, false]) {
      if (!shell && (index + cols) % 4 !== 0) continue;
      staticCases.push(await drawCase(name, props, themeFor(index++), cols, rows, shell));
    }
  }
}
for (const theme of THEMES) {
  for (const name of ["local-dev", "wide", "ten"]) {
    const props = SHAPES.find(([shape]) => shape === name)![1];
    staticCases.push(await drawCase(`${name}-theme`, props, theme, 120, 40, true));
  }
}
// The reference's own test sizes, drawn on their own as its tests do.
for (const [cols, rows] of [[100, 21], [100, 22], [44, 18], [70, 15], [110, 32], [150, 30], [80, 24], [180, 24], [220, 24], [120, 40], [120, 11], [120, 13], [42, 20], [44, 12]] as [number, number][]) {
  for (const name of ["mini-default", "two", "five", "ten", "local-dev", "one"]) {
    const props = SHAPES.find(([shape]) => shape === name)![1];
    staticCases.push(await drawCase(`${name}-test-size`, props, "purple", cols, rows, false));
  }
}
// Explicit props: a fixed row budget, and an explicit panel layout.
const explicit: [string, Partial<Props>, number, number][] = [
  ["rows-7", { availableRows: 7 }, 120, 40],
  ["rows-7-narrow", { availableRows: 7, localSelectionMessage: "Connection unavailable. " + "Endpoint details and retry instructions. ".repeat(20) }, 42, 20],
  ["rows-0", { availableRows: 0 }, 100, 22],
  ["rows-1", { availableRows: 1 }, 100, 22],
  ["rows-2", { availableRows: 2 }, 100, 22],
  ["rows-3", { availableRows: 3 }, 100, 22],
  ["rows-4", { availableRows: 4 }, 100, 22],
  ["panel-regular", { panelLayout: { mode: "regular", availableRows: 15, availableCols: 56 } }, 60, 28],
  ["panel-regular-40", { panelLayout: { mode: "regular", availableRows: 15, availableCols: 36 } }, 40, 28],
  ["panel-compact", { panelLayout: { mode: "compact", availableRows: 2, availableCols: 42 } }, 44, 12],
  ["panel-wide", { panelLayout: { mode: "expanded", availableRows: 30, availableCols: 150 } }, 200, 40],
  ["debug", { debug: true }, 120, 30],
];
for (const [label, extra, cols, rows] of explicit) {
  for (const name of ["ten", "local-only", "plain"]) {
    const props = { ...SHAPES.find(([shape]) => shape === name)![1], ...extra };
    staticCases.push(await drawCase(`${name}-${label}`, props, "purple", cols, rows, false));
    if (label === "debug") staticCases.push(await drawCase(`${name}-${label}`, props, "dark", cols, rows, true));
  }
}

// ─── Key sequences ───────────────────────────────────────────────────────────

const UP = "\x1b[A", DOWN = "\x1b[B", ESC = "\x1b";
const HOME = "\x1b[H", END = "\x1b[F", PGUP = "\x1b[5~", PGDN = "\x1b[6~";
const keys = (...writes: string[]): Step[] => writes.map((write) => (write === ESC ? { write, wait: 60 } : { write }));
const downs = (count: number) => Array.from({ length: count }, () => DOWN);
const rowOf = (providers: Any[], id: string) => model.groupCodexaNativeProviders(providers).findIndex((provider: Any) => provider.id === id);

const NAVIGATE = keys(DOWN, DOWN, "j", UP, "k", "k", "k", "k", "k", END, DOWN, HOME, UP, PGDN, PGDN, PGUP, "x", "j", "m", "s", "u", "\r");
const ACTIONS = keys("u", "M", "S", DOWN, "\r", "m", "s", "U", "j", "\r", "mu", "ms");
const BURSTS = keys(DOWN + DOWN + "\r", UP + UP + UP, "jjj", "kkkk" + "u", END + "\r", HOME + PGDN + PGDN, "\r\r", DOWN + "s");
const ESCAPES = keys(DOWN, ESC, DOWN, "\r", "\t", DOWN, "\x03", "\x11", "q", "\x1b[27u", "\x1b[1;5C", "\x1b[Z", "\r", ESC, "\t", ESC);
const drillLocal = (providers: Any[]) => keys(...downs(Math.max(0, rowOf(providers, "local"))), "\r");
const drillNative = (providers: Any[]) => keys(...downs(Math.max(0, rowOf(providers, "codexa-native"))), "\r");
const LOCAL = (providers: Any[]) => [
  ...drillLocal(providers), "r", "R", DOWN, "r", UP, "\r", DOWN, "\r", "m", "s", "u", "U", "M", "S", "j", "k", END, HOME, PGDN, PGUP,
  ...keys(ESC, "\t", ESC, "\t"),
].map((step) => (typeof step === "string" ? { write: step } : step));
const LOCAL_LEAVE = (providers: Any[]) => [...drillLocal(providers), ...keys(ESC, "\t", DOWN, "\r", ESC, "\t", ESC, "\t", "\x03")];
const NATIVE = (providers: Any[]) => [
  ...drillNative(providers), ...keys(DOWN, DOWN, UP, "m", "s", "u", HOME, END, PGDN, "\r", "\r", ESC, "\t", "\r", ESC, "\t", ESC),
];

const keyCases: unknown[] = [];
const sequence = async (name: string, shape: string, theme: string, cols: number, rows: number, shell: boolean, steps: Step[], override: Partial<Props> = {}) => {
  const props = { ...SHAPES.find(([candidate]) => candidate === shape)![1], ...override };
  keyCases.push(await drawCase(name, props, theme, cols, rows, shell, steps));
};

let themeIndex = 0;
for (const [cols, rows] of [[120, 40], [80, 24], [60, 20], [100, 22], [40, 12], [100, 21], [139, 30], [140, 30], [140, 24], [140, 25]] as [number, number][]) {
  await sequence("navigate", "ten", themeFor(themeIndex++), cols, rows, true, NAVIGATE);
  await sequence("actions", "mini-default", themeFor(themeIndex++), cols, rows, true, ACTIONS);
  await sequence("bursts", "ten", themeFor(themeIndex++), cols, rows, true, BURSTS);
  await sequence("escapes", "plain", themeFor(themeIndex++), cols, rows, true, ESCAPES);
  await sequence("local", "local-dev", themeFor(themeIndex++), cols, rows, true, LOCAL(LISTS.localDevDefault!));
  await sequence("local-leave", "local-active", themeFor(themeIndex++), cols, rows, true, LOCAL_LEAVE(LISTS.localActive!));
  await sequence("native", "local-dev", themeFor(themeIndex++), cols, rows, true, NATIVE(LISTS.localDevDefault!));
}
const sizeCases = keyCases.splice(0);
await sequence("wide", "wide", "dark", 80, 24, true, [...NAVIGATE, ...drillLocal(LISTS.wide!), ...keys(DOWN, "r", ESC, "\t")]);
await sequence("local-ready", "cupy-active", "nordic", 100, 30, true, LOCAL(LISTS.cupyActive!));
await sequence("local-failed", "local-active", "purple", 120, 40, true, LOCAL(LISTS.localActive!));
await sequence("local-loading", "native-active", "dark", 60, 20, true, LOCAL(LISTS.nativeActive!));
await sequence("local-half", "local-only", "dark", 80, 24, true, LOCAL(LISTS.localOnly!));
await sequence("local-no-status", "plain", "dark", 80, 24, true, LOCAL(LISTS.plain!));
await sequence("local-message", "local-only", "dark", 42, 20, false, [...drillLocal(LISTS.localOnly!)],
  { localSelectionMessage: "Connection unavailable. " + "Endpoint details and retry instructions. ".repeat(20), availableRows: 7 });
await sequence("local-message-short", "local-only", "dark", 100, 22, true, drillLocal(LISTS.localOnly!), { localSelectionMessage: "Failed" });
await sequence("empty", "empty", "dark", 120, 40, true, keys(DOWN, "\r", "m", "s", "u", UP, END, HOME, PGDN, ESC, "\t"));
await sequence("one", "one", "dark", 80, 24, true, NAVIGATE);
await sequence("tiny", "ten", "dark", 40, 12, true, [...NAVIGATE, ...BURSTS]);
await sequence("smallest", "ten", "dark", 20, 8, true, NAVIGATE);
await sequence("many", "many", "dark", 120, 11, false, keys(...downs(9), "\r"));
await sequence("many-active", "active-last", "dark", 120, 13, false, keys(...downs(9), UP, PGUP, PGDN, END, HOME));
await sequence("bare-test-harness", "mini-default", "purple", 100, 22, false, keys(DOWN, "s", "\r", "m", "u", ESC));
await sequence("bare-native-compact", "local-dev", "purple", 44, 12, false, NATIVE(LISTS.localDevDefault!), { panelLayout: { mode: "compact", availableRows: 2, availableCols: 42 } });
await sequence("bare-rows-7", "ten", "purple", 120, 40, false, keys(DOWN, DOWN, DOWN, DOWN, DOWN, DOWN, DOWN, DOWN, DOWN, UP), { availableRows: 7 });
await sequence("bare-test-cursor-native", "local-dev", "purple", 100, 21, false, keys(...downs(rowOf(LISTS.localDevDefault!, "codexa-native"))));
await sequence("bare-test-cursor-local", "local-dev", "purple", 100, 21, false, keys(...downs(rowOf(LISTS.localDevDefault!, "local"))));

const namedCases = keyCases.splice(0);
// Props that change while the picker is open.
async function rerenders(name: string, theme: string, cols: number, rows: number, shell: boolean, initial: Props, opening: Step[], changes: [Props, number, number, string[]][]) {
  const log: unknown[] = [];
  const { contexts, layout, columns } = surroundings(cols, rows, shell);
  const first = element(initial, theme, contexts, layout, log);
  const steps: Step[] = [...opening];
  for (const [props, nextCols, nextRows, writes] of changes) {
    const next = surroundings(nextCols, nextRows, shell);
    steps.push({
      rerender: {
        element: element(props, theme, next.contexts, next.layout, log),
        columns: next.columns,
        rows: nextRows,
        props: { cols: nextCols, rows: nextRows, columns: next.columns, ...record(next.contexts, next.layout), props },
      },
    });
    for (const write of writes) steps.push(write === ESC ? { write, wait: 60 } : { write });
  }
  const result = await driveFresh(first, columns, rows, steps, log);
  keyCases.push({ name, theme, cols, rows, columns, shell, ...record(contexts, layout), props: initial, ...result });
}

const devList = LISTS.localDevDefault!;
const dev = SHAPES[2]![1];
const without = (id: string, list = devList) => list.filter((provider: Any) => provider.id !== id);
await rerenders("providers-shrink", "dark", 120, 40, true, dev, keys(...downs(5)), [
  [{ ...dev, providers: without("mistral") }, 120, 40, [DOWN]],
  [{ ...dev, providers: without("mistral").slice(0, 2) }, 120, 40, [DOWN, "u"]],
  [{ ...dev, providers: [] }, 120, 40, [DOWN, "\r"]],
  [dev, 120, 40, [DOWN, "\r"]],
]);
await rerenders("local-shrink", "nordic", 100, 30, true, dev, drillLocal(devList), [
  [{ ...dev, providers: without("local") }, 100, 30, [DOWN]],
  [{ ...dev, providers: devList }, 100, 30, ["r", DOWN, "\r"]],
  [{ ...dev, providers: [] }, 100, 30, [DOWN, "\r"]],
]);
await rerenders("native-shrink", "purple", 100, 22, true, dev, drillNative(devList), [
  [{ ...dev, providers: devList.filter((provider: Any) => provider.id !== "codexa-cupy") }, 100, 22, [DOWN, "\r"]],
  [{ ...dev, providers: without("codexa-native") }, 100, 22, [UP, "\r", ESC, "\t"]],
]);
await rerenders("statuses", "dark", 100, 30, true, dev, drillLocal(devList), [
  [{ ...dev, localBackendStatuses: STATUSES.ready }, 100, 30, ["r"]],
  [{ ...dev, localBackendStatuses: STATUSES.loading }, 100, 30, [DOWN]],
  [{ ...dev, localBackendStatuses: STATUSES.failed }, 100, 30, [UP]],
  [{ ...dev, localBackendStatuses: STATUSES.idle }, 100, 30, ["r"]],
  [{ ...dev, localBackendStatuses: {} }, 100, 30, ["r"]],
]);
await rerenders("message", "dark", 80, 24, true, dev, drillLocal(devList), [
  [{ ...dev, localSelectionMessage: "Unsloth is not running." }, 80, 24, ["r"]],
  [{ ...dev, localSelectionMessage: "x".repeat(200) }, 80, 24, [DOWN]],
  [{ ...dev, localSelectionMessage: "   " }, 80, 24, [UP]],
  [{ ...dev, localSelectionMessage: undefined }, 80, 24, ["r"]],
]);
await rerenders("active-backend", "dark", 100, 30, true, dev, drillLocal(devList), [
  [{ ...dev, activeLocalBackend: "unsloth" }, 100, 30, ["\r"]],
  [{ ...dev, activeLocalBackend: "lm-studio" }, 100, 30, [ESC, "\t", "\r", "\r"]],
]);
await rerenders("resize", "purple", 120, 40, true, SHAPES.find(([n]) => n === "ten")![1], keys(DOWN, DOWN, DOWN), [
  [SHAPES.find(([n]) => n === "ten")![1], 80, 24, [END]],
  [SHAPES.find(([n]) => n === "ten")![1], 60, 20, [UP, UP]],
  [SHAPES.find(([n]) => n === "ten")![1], 40, 12, [HOME]],
  [SHAPES.find(([n]) => n === "ten")![1], 200, 60, [PGDN, "\r"]],
  [SHAPES.find(([n]) => n === "ten")![1], 20, 8, [DOWN, DOWN]],
]);
await rerenders("resize-drill", "dark", 100, 22, true, dev, drillLocal(devList), [
  [dev, 60, 14, [DOWN]],
  [dev, 100, 22, ["\r"]],
]);

// ─── The registry lists the ported reference tests use ───────────────────────

const registryGolden = {
  runtime: runtimeInfo(),
  lists: Object.fromEntries(Object.entries(REGISTRIES)),
  visibleNames: Object.fromEntries(Object.entries(REGISTRIES).map(([name, list]) => [name, list.map((p: Any) => (p.id === "mistral" ? "Mistral Vibe" : p.displayName))])),
};

writeGolden("ui", "panels_routing_provider_picker_frames.json", { runtime: runtimeInfo(), cases: staticCases });
writeGolden("ui", "panels_routing_provider_picker_keys.json", { runtime: runtimeInfo(), cases: sizeCases });
writeGolden("ui", "panels_routing_provider_picker_named.json", { runtime: runtimeInfo(), cases: namedCases });
writeGolden("ui", "panels_routing_provider_picker_changes.json", { runtime: runtimeInfo(), cases: keyCases });
writeGolden("ui", "panels_routing_provider_picker_registry.json", registryGolden);
void pick; void chance;
process.exit(0);

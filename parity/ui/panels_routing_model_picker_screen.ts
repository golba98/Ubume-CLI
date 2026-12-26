/**
 * Goldens for `ModelPickerScreen.tsx`: the real component drawn by the reference's Ink, inside
 * the layout contexts AppShell gives the `model-picker` screen and on its own with only a
 * terminal layout (as the reference's tests draw it). Model lists cover discrete levels,
 * thinking budgets, fixed and absent controls, Gemini effort families (collapsed for Google
 * and Antigravity), Claude discovery markers, unavailable runtime models, long lists that
 * scroll, wide and hostile labels, and empty lists while loading and after. Every theme and
 * every size of `SIZES` is drawn; key sequences (moves past both ends, paging, reasoning steps,
 * budget shortcuts, refresh, Enter, Esc and refocusing with Tab, several keys in one chunk)
 * record the frame and the callbacks after each key; and props changes while open (a refreshed
 * or shrunken list, a new active model, a resize) record how the draft follows them.
 *
 * Static frames go to `panels_routing_model_picker_screen.json`, key sequences to
 * `panels_routing_model_picker_keys.json`.
 */
import { h, hostile, layoutModule, SIZES, type Step, THEMES, themeFor } from "./panel_lib.ts";
import { driveFresh } from "./panels_generic_lib.ts";
import { shellContexts, withShell } from "./panels_routing_lib.ts";
import { oracle, rng, runtimeInfo, writeGolden } from "../lib.ts";

const { ModelPickerScreen } = await import(oracle("src/ui/panels/ModelPickerScreen.tsx"));
const settings = await import(oracle("src/config/settings.ts"));

// biome-ignore lint/suspicious/noExplicitAny: reference values are untyped here.
type Any = any;

const random = rng(0x3f1c4e);

const levels = (ids: string[]) => ids.map((id) => ({ id, label: settings.formatReasoningLabel(id), description: null }));

function capability(id: string, label: string, extra: Any = {}): Any {
  const supported = extra.supportedReasoningLevels === undefined ? levels(["low", "medium", "high"]) : extra.supportedReasoningLevels;
  return {
    id,
    model: id,
    label,
    description: null,
    available: true,
    hidden: false,
    isDefault: false,
    defaultReasoningLevel: "medium",
    reasoningLevelCount: supported ? supported.length : null,
    source: "runtime",
    raw: null,
    ...extra,
    supportedReasoningLevels: supported,
  };
}

const plain = (count: number, prefix = "Model") =>
  Array.from({ length: count }, (_, i) => capability(`model-${i}`, `${prefix} ${i}`, {
    defaultReasoningLevel: "", supportedReasoningLevels: null, source: "fallback",
  }));

const OPENAI = [
  capability("gpt-5.4", "GPT-5.4", {
    description: "Frontier model", supportedReasoningLevels: levels(["low", "medium", "high", "xhigh"]),
    reasoningControl: { kind: "levels", levels: levels(["low", "medium", "high", "xhigh"]), default: "medium", transport: "parameter" },
  }),
  capability("gpt-5.4-mini", "GPT-5.4 mini", { isDefault: true }),
  capability("gpt-5.3-codex", "GPT-5.3 Codex", { supportedReasoningLevels: levels(["low", "medium", "high", "xhigh"]) }),
  capability("o3", "o3", { available: false }),
  capability("gpt-4.1", "GPT-4.1", { supportedReasoningLevels: [], defaultReasoningLevel: null }),
];

const CLAUDE_RAW = { source: "claude-code-package", discoveryKind: "aliases", providerId: "anthropic" };
const CLAUDE = [
  capability("claude-opus-4-1", "Claude Opus 4.1", {
    raw: CLAUDE_RAW, supportedReasoningLevels: null, defaultReasoningLevel: null,
    reasoningControl: { kind: "budget", min: 1024, max: 32000, default: 4096, auto: true, canDisable: true },
  }),
  capability("claude-sonnet-4-5", "Claude Sonnet 4.5", {
    raw: CLAUDE_RAW, supportedReasoningLevels: null, defaultReasoningLevel: null,
    reasoningControl: { kind: "budget", min: 1024, max: 16000, default: 2048, auto: false, canDisable: false },
  }),
  capability("claude-haiku-4-5", "Claude Haiku 4.5", {
    raw: CLAUDE_RAW, supportedReasoningLevels: levels(["low", "medium", "high"]),
    reasoningControl: { kind: "levels", levels: levels(["low", "medium", "high"]), default: "medium", transport: "parameter" },
  }),
  capability("claude-instant", "Claude Instant", {
    raw: CLAUDE_RAW, supportedReasoningLevels: null, reasoningControl: { kind: "fixed", label: "Reasoning is fixed for this model" },
  }),
];

const geminiFamily = (family: string, label: string) =>
  ["low", "medium", "high"].map((level) => capability(`${family}-${level}`, `${label} (${level})`, {
    supportedReasoningLevels: levels([level]), defaultReasoningLevel: level,
    reasoningControl: { kind: "levels", levels: levels([level]), default: level, transport: "variant" },
  }));
const GOOGLE = [
  ...geminiFamily("gemini-3-pro", "Gemini 3 Pro"),
  ...geminiFamily("gemini-3-flash", "Gemini 3 Flash"),
  capability("gemini-2.5-flash-lite", "Gemini 2.5 Flash Lite", { supportedReasoningLevels: null, reasoningControl: { kind: "unsupported" } }),
  capability("gemini-1.5-pro-high", "Gemini 1.5 Pro (high)", {
    supportedReasoningLevels: levels(["high"]), reasoningControl: { kind: "levels", levels: levels(["high"]), default: "high", transport: "variant" },
  }),
];

const MANY = Array.from({ length: 40 }, (_, i) => capability(`model-${i}`, `Model ${i}`, {
  available: i % 7 !== 3,
  source: i % 2 === 0 ? "runtime" : "fallback",
  supportedReasoningLevels: i % 5 === 0 ? null : levels(["low", "medium", "high", "xhigh"].slice(0, 1 + (i % 4))),
  description: i % 3 === 0 ? `Description ${i}` : null,
}));

const WIDE = [
  capability("ja-model", "日本語のモデル名がとても長いモデル日本語のモデル名がとても長いモデル", { supportedReasoningLevels: levels(["low", "high"]) }),
  capability("emoji-model", "😀 Emoji 👩🏽‍💻 model 🇯🇵 with a family", { supportedReasoningLevels: levels(["minimal", "low", "medium", "high", "xhigh"]) }),
  capability("long-model", `${"Very long model label ".repeat(12)}end`, { available: false }),
  capability("ko-model", "한국어 ｆｕｌｌｗｉｄｔｈ 모델", { supportedReasoningLevels: null }),
  capability("", "", { supportedReasoningLevels: null, reasoningControl: { kind: "fixed", label: "" } }),
  capability("hostile-model", hostile(random, 3), { supportedReasoningLevels: levels(["medium"]) }),
];

const FIXED = [
  capability("fixed-label", "Fixed label model", { supportedReasoningLevels: null, reasoningControl: { kind: "fixed", label: "Provider decides the effort" } }),
  capability("single-level", "Single level model", { supportedReasoningLevels: levels(["high"]) }),
  capability("unknown-control", "Unknown control model", { supportedReasoningLevels: [], reasoningControl: { kind: "unknown" } }),
  capability("budget-zero", "Budget model", {
    supportedReasoningLevels: null,
    reasoningControl: { kind: "budget", min: 0, max: 8192, default: 0, auto: true, canDisable: true },
  }),
];

interface Props {
  models: Any[];
  currentModel: string;
  currentReasoning: string;
  activeProviderLabel?: string;
  isLoading?: boolean;
  emptyMessage?: string;
  routeTextOverride?: string;
  refresh?: boolean;
  refreshMessage?: string;
}

const SHAPES: [string, Props][] = [
  ["two", { models: OPENAI.slice(0, 2), currentModel: "gpt-5.4", currentReasoning: "high", activeProviderLabel: "OpenAI" }],
  ["openai", { models: OPENAI, currentModel: "gpt-5.4-mini", currentReasoning: "medium", refresh: true }],
  ["claude", { models: CLAUDE, currentModel: "claude-sonnet-4-5", currentReasoning: "budget:2048", activeProviderLabel: "Claude", refresh: true }],
  ["google", { models: GOOGLE, currentModel: "gemini-3-pro-high", currentReasoning: "high", activeProviderLabel: "Google" }],
  ["antigravity", { models: GOOGLE, currentModel: "gemini-3-flash-low", currentReasoning: "low", activeProviderLabel: "Antigravity CLI", routeTextOverride: "Model selection is managed by the active provider route." }],
  ["many", { models: MANY, currentModel: "model-31", currentReasoning: "low", activeProviderLabel: "Unsloth", refreshMessage: "Refreshing models from Unsloth…" }],
  ["wide", { models: WIDE, currentModel: "emoji-model", currentReasoning: "minimal", activeProviderLabel: "日本語プロバイダー 😀" }],
  ["fixed", { models: FIXED, currentModel: "budget-zero", currentReasoning: "auto", activeProviderLabel: "Mistral Vibe CLI" }],
  ["loading", { models: [], currentModel: "gpt-5.4", currentReasoning: "medium", isLoading: true }],
  ["loading-other", { models: [], currentModel: "x", currentReasoning: "", activeProviderLabel: "Mistral Vibe CLI", isLoading: true }],
  ["empty", { models: [], currentModel: "x", currentReasoning: "medium", activeProviderLabel: "Local", emptyMessage: "No Mistral models available.", refreshMessage: "" }],
  ["plain-15", { models: plain(15), currentModel: "model-10", currentReasoning: "medium" }],
];

function element(props: Props, theme: string, contexts: Any, layout: Any, log: unknown[]) {
  const { refresh, ...rest } = props;
  return withShell(theme, contexts, h(ModelPickerScreen, {
    layout,
    ...rest,
    onSelect: (model: string, reasoning: string) => log.push({ select: [model, reasoning] }),
    onCancel: (reason?: string) => log.push({ cancel: reason ?? null }),
    ...(refresh ? { onRefresh: () => log.push("refresh") } : {}),
  }));
}

/** Where a case is drawn: inside AppShell's contexts, or on its own with a terminal layout. */
function surroundings(cols: number, rows: number, shell: boolean) {
  const contexts = shell ? shellContexts(cols, rows, "model-picker") : null;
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
  const result = await driveFresh(element(props, theme, contexts, layout, log), columns, rows, steps, log);
  return { name, theme, cols, rows, columns, shell, ...record(contexts, layout), props, ...result };
}

// ─── Static frames ───────────────────────────────────────────────────────────

const staticCases: unknown[] = [];
let index = 0;
for (const [cols, rows] of SIZES) {
  for (const [name, props] of SHAPES) {
    for (const shell of [true, false]) {
      if (!shell && (index + cols) % 3 !== 0) continue;
      staticCases.push(await drawCase(name, props, themeFor(index++), cols, rows, shell));
    }
  }
}
for (const theme of THEMES) {
  for (const name of ["claude", "many", "google"]) {
    const props = SHAPES.find(([shape]) => shape === name)![1];
    staticCases.push(await drawCase(`${name}-theme`, props, theme, 120, 40, true));
  }
}
// The reference's own test sizes, drawn on their own as its tests do.
for (const [cols, rows] of [[120, 40], [180, 40], [80, 15], [120, 22], [100, 21], [120, 11], [120, 13]] as [number, number][]) {
  for (const name of ["plain-15", "two", "loading"]) {
    const props = SHAPES.find(([shape]) => shape === name)![1];
    staticCases.push(await drawCase(`${name}-test-size`, props, "purple", cols, rows, false));
  }
}
staticCases.push(await drawCase("plain-5-test", { models: plain(5), currentModel: "model-0", currentReasoning: "medium" }, "purple", 80, 15, false));
staticCases.push(await drawCase("plain-5-test", { models: plain(5), currentModel: "model-0", currentReasoning: "medium" }, "purple", 100, 21, false));

// ─── Key sequences ───────────────────────────────────────────────────────────

const UP = "\x1b[A", DOWN = "\x1b[B", RIGHT = "\x1b[C", LEFT = "\x1b[D", ESC = "\x1b";
const HOME = "\x1b[H", END = "\x1b[F", PGUP = "\x1b[5~", PGDN = "\x1b[6~";
const keys = (...writes: string[]): Step[] => writes.map((write) => (write === ESC ? { write, wait: 60 } : { write }));

const NAVIGATE = keys(DOWN, DOWN, "j", UP, "k", "k", "k", END, DOWN, HOME, UP, PGDN, PGDN, PGUP, "x", "j", "\r");
const REASON = keys(RIGHT, RIGHT, RIGHT, RIGHT, "l", LEFT, "h", LEFT, LEFT, LEFT, LEFT, RIGHT, "\r", DOWN, RIGHT, "\r");
const BUDGET = keys(RIGHT, RIGHT, "a", LEFT, "d", LEFT, RIGHT, "A", "D", DOWN, "a", "d", RIGHT, RIGHT, "\r", UP, UP, "\r");
const BURSTS = keys(DOWN + RIGHT + "\r", DOWN + DOWN + DOWN, UP + LEFT + LEFT, "jjj", "kkkk" + RIGHT, END + "\r", HOME + PGDN + PGDN, "r" + DOWN, "\r\r");
const ESCAPES = keys(DOWN, ESC, DOWN, "\r", "\t", DOWN, "\x03", "\x11", "q", "\x1b[27u", "\x1b[1;5C", "\x1b[Z", "\r");
const REFRESH = keys("r", "R", DOWN, "r", "\r");
const EMPTY = keys(DOWN, RIGHT, "a", "r", "\r", ESC);

const keyCases: unknown[] = [];
const sequence = async (name: string, shape: string, theme: string, cols: number, rows: number, shell: boolean, steps: Step[], override: Partial<Props> = {}) => {
  const props = { ...SHAPES.find(([candidate]) => candidate === shape)![1], ...override };
  keyCases.push(await drawCase(name, props, theme, cols, rows, shell, steps));
};

let themeIndex = 0;
for (const [cols, rows] of [[120, 40], [80, 24], [60, 20], [100, 22]] as [number, number][]) {
  await sequence("navigate", "many", themeFor(themeIndex++), cols, rows, true, NAVIGATE);
  await sequence("reason", "openai", themeFor(themeIndex++), cols, rows, true, REASON);
  await sequence("budget", "claude", themeFor(themeIndex++), cols, rows, true, BUDGET);
  await sequence("bursts", "many", themeFor(themeIndex++), cols, rows, true, BURSTS);
  await sequence("escapes", "openai", themeFor(themeIndex++), cols, rows, true, ESCAPES);
}
await sequence("google", "google", "dark", 120, 40, true, REASON);
await sequence("antigravity", "antigravity", "nordic", 100, 30, true, [...REASON, ...BURSTS]);
await sequence("fixed", "fixed", "purple", 120, 40, true, [...REASON, ...BUDGET]);
await sequence("wide", "wide", "dark", 80, 24, true, [...NAVIGATE, ...REASON]);
await sequence("refresh", "openai", "dark", 120, 40, true, REFRESH);
await sequence("no-refresh", "two", "dark", 120, 40, true, REFRESH);
await sequence("empty", "empty", "dark", 120, 40, true, EMPTY);
await sequence("loading", "loading", "dark", 80, 24, true, EMPTY);
await sequence("tiny", "many", "dark", 40, 12, true, [...NAVIGATE, ...BURSTS]);
await sequence("smallest", "many", "dark", 20, 8, true, NAVIGATE);
await sequence("bare-navigate", "plain-15", "purple", 120, 13, false, keys(...Array.from({ length: 10 }, () => "k"), DOWN, END, "\r"));
await sequence("bare-test-chunk", "two", "purple", 100, 30, false, keys(DOWN + RIGHT + "\r"));
await sequence("bare-reason", "openai", "dark", 80, 24, false, [...REASON, ...BURSTS]);

// Props that change while the picker is open.
const antigravity = (props: Props) => {
  const label = props.activeProviderLabel ?? "OpenAI";
  return label === "Google" || label.toLowerCase().includes("antigravity");
};
async function rerenders(name: string, theme: string, cols: number, rows: number, shell: boolean, initial: Props, changes: [Props, number, number, string[]][]) {
  const log: unknown[] = [];
  let { contexts, layout, columns } = surroundings(cols, rows, shell);
  const first = element(initial, theme, contexts, layout, log);
  const steps: Step[] = [];
  let previous = initial;
  for (const [props, nextCols, nextRows, writes] of changes) {
    const next = surroundings(nextCols, nextRows, shell);
    // Whether the component's sync effect runs: its dependencies are the displayed list (the
    // models array, collapsed for Google and Antigravity) and the active model and reasoning.
    const sync = previous.models !== props.models || antigravity(previous) !== antigravity(props)
      || previous.currentModel !== props.currentModel || previous.currentReasoning !== props.currentReasoning;
    previous = props;
    steps.push({
      rerender: {
        element: element(props, theme, next.contexts, next.layout, log),
        columns: next.columns,
        rows: nextRows,
        props: { cols: nextCols, rows: nextRows, columns: next.columns, ...record(next.contexts, next.layout), props, sync },
      },
    });
    for (const write of writes) steps.push(write === ESC ? { write, wait: 60 } : { write });
  }
  const result = await driveFresh(first, columns, rows, steps, log);
  keyCases.push({ name, theme, cols, rows, columns, shell, ...record(contexts, layout), props: initial, ...result });
}

const openai = SHAPES[1]![1];
const refreshed = { ...openai, models: [...OPENAI, capability("gpt-5.5", "GPT-5.5", { supportedReasoningLevels: levels(["low", "medium", "high", "xhigh"]) })] };
const shrunk = { ...openai, models: OPENAI.slice(0, 2) };
await rerenders("list-changes", "dark", 120, 40, true, openai, [
  [openai, 120, 40, [DOWN, DOWN, DOWN, RIGHT]],
  [refreshed, 120, 40, [DOWN, RIGHT]],
  [shrunk, 120, 40, [DOWN, "\r"]],
  [{ ...shrunk, models: [], isLoading: true }, 120, 40, [DOWN]],
  [{ ...openai, isLoading: false }, 120, 40, ["\r"]],
]);
await rerenders("active-changes", "nordic", 100, 30, true, openai, [
  [{ ...openai, currentModel: "gpt-5.3-codex", currentReasoning: "high" }, 100, 30, [RIGHT]],
  [{ ...openai, currentModel: "gpt-5.3-codex", currentReasoning: "xhigh" }, 100, 30, [LEFT, "\r"]],
  [{ ...openai, currentModel: "missing", currentReasoning: "low" }, 100, 30, [UP, "\r"]],
]);
await rerenders("resize", "purple", 120, 40, true, SHAPES[5]![1], [
  [SHAPES[5]![1], 80, 24, [END]],
  [SHAPES[5]![1], 60, 20, [UP, UP]],
  [SHAPES[5]![1], 40, 12, [HOME]],
  [SHAPES[5]![1], 200, 60, [PGDN, "\r"]],
]);
const claude = SHAPES[2]![1];
await rerenders("claude-route", "dark", 120, 40, true, claude, [
  [{ ...claude, currentModel: "claude-opus-4-1", currentReasoning: "auto" }, 120, 40, [RIGHT, "a", "\r"]],
  [{ ...claude, activeProviderLabel: "Anthropic" }, 120, 40, [DOWN, "\r"]],
]);
const google = SHAPES[3]![1];
await rerenders("google-label", "dark", 120, 40, true, google, [
  [{ ...google, activeProviderLabel: "OpenAI" }, 120, 40, [DOWN, RIGHT, "\r"]],
  [google, 120, 40, [DOWN, RIGHT, "\r"]],
]);

writeGolden("ui", "panels_routing_model_picker_screen.json", { runtime: runtimeInfo(), cases: staticCases });
writeGolden("ui", "panels_routing_model_picker_keys.json", { runtime: runtimeInfo(), cases: keyCases });
process.exit(0);

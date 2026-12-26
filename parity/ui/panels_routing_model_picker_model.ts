/**
 * Goldens for `modelPickerModel.ts`, the pure half of the model picker: every exported function
 * over a seeded pool of models (plain, per-effort variants, budget, fixed and absent reasoning
 * controls, Claude, Mistral and hostile raw records, odd labels and ids), the draft-selection
 * reducer as state traces over long random action sequences (the model list changing under an
 * open picker among them), and the responsive window swept exhaustively over list lengths,
 * selections and row budgets for a set of scroll offsets, source markers, layouts and active
 * models.
 *
 * Which reasoning a model takes is Ubume's own rule since the redesign. So the draft's reasoning
 * is left out of what is recorded, as are the reference's normalisation and level list: of the
 * draft only the highlighted row and its model are compared.
 *
 * A grouped row of Antigravity variants starts with the level chosen for any name of the family,
 * the reference's with that of the first: `reasoningPreference` of grouped rows is left out.
 *
 * The window goes to its own file (`panels_routing_model_picker_window.json`); its sweep is stored
 * compactly: one character per output field in base 36, in the loop order of `ranges`.
 */
import { oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const model = await import(oracle("src/ui/panels/modelPickerModel.ts"));
const settings = await import(oracle("src/config/settings.ts"));

// biome-ignore lint/suspicious/noExplicitAny: reference values are untyped here.
type Any = any;

const random = rng(0x40de1);
const chance = (p: number) => random() < p;

const LEVEL_IDS = ["low", "medium", "high", "xhigh", "max"];
const ODD_LEVELS = ["LOW", "High", "XHigh", "MAX", "Medium", "minimal", "none", "ultra", "x_high-plus", "İ", "Σ", "ΑΣ"];
const levels = (ids: string[]) => ids.map((id) => ({ id, label: settings.formatReasoningLabel(id), description: chance(0.3) ? `About ${id}` : null }));
const FAMILIES = ["gemini-3-pro", "gemini-2.5-flash", "Gemini-X", "a-b", "fam\nline", "fam x", "x-high", "日本-モデル", ""];
const PLAIN = ["gpt-5.4", "gpt-5.4-mini", "o3", "claude-opus-4", "devstral", "local-model", "gemini-flash", "a-b-c", "-low", "low", "m-HIGH", "q-xhigh"];
const HOSTILE = ["", " ", "😀", "👩🏽‍💻", "雪", "é", "zero​width", "\t", "x".repeat(80), "Pro  (high) ", "(low)", "A (low) (HIGH)", "B(medium)　", "C (max)", "D (xhigh", "E ( low)"];

function reasoningControl(): Any {
  const roll = random();
  if (roll < 0.2) return undefined;
  if (roll < 0.45) {
    const ids = [...new Set(Array.from({ length: Math.floor(random() * 4) }, () => pick(random, [...LEVEL_IDS, ...ODD_LEVELS])))];
    return { kind: "levels", levels: levels(ids), default: chance(0.8) && ids.length > 0 ? pick(random, ids) : pick(random, ["medium", "nope", ""]), transport: pick(random, ["parameter", "variant"]) };
  }
  if (roll < 0.6) {
    const min = pick(random, [0, 128, 1024]);
    return { kind: "budget", min, max: min + pick(random, [0, 1024, 4096, 30000]), default: pick(random, [-1, min, 2048, 99999]), auto: chance(0.5), canDisable: chance(0.5) };
  }
  if (roll < 0.7) return { kind: "fixed", label: pick(random, ["Reasoning is fixed for this model", "", "固定 😀"]) };
  if (roll < 0.8) return { kind: pick(random, ["unknown", "unsupported"]) };
  const level = pick(random, LEVEL_IDS);
  return { kind: "levels", levels: levels([level]), default: level, transport: "variant" };
}

function raw(): Any {
  const roll = random();
  if (roll < 0.25) return null;
  if (roll < 0.3) return {};
  if (roll < 0.36) return { variantIds: Array.from({ length: Math.floor(random() * 4) }, () => pick(random, [...PLAIN, `${pick(random, FAMILIES)}-${pick(random, LEVEL_IDS)}`])) };
  if (roll < 0.4) return { raw: { variantIds: [`${pick(random, FAMILIES)}-${pick(random, LEVEL_IDS)}`, 7, null] } };
  if (roll < 0.42) return { variantIds: null, raw: { variantIds: ["gpt-5.4"] } };
  if (roll < 0.44) return { variantIds: "gpt-5.4", raw: { variantIds: ["o3"] } };
  if (roll < 0.52) return { mistralExecutionClass: pick(random, ["native-vibe", "custom-vibe", "local-vibe", "unsupported", "constructor", "toString", "__proto__", "other", 3]) };
  if (roll < 0.58) return { providerId: pick(random, ["anthropic", "openai", null]) };
  if (roll < 0.62) return { effortSource: pick(random, [null, "settings", 0]) };
  if (roll < 0.74) {
    const record: Any = { source: pick(random, ["claude-code-package", "claude-code-command", "claude-code-cache", "claude-code-config", "claude-code", "discovered", "settings", "config", "fallback", "runtime", "claude-codex", null]) };
    if (chance(0.5)) record.discoveryKind = pick(random, ["aliases", "models", null]);
    return record;
  }
  if (roll < 0.78) return pick(random, ["raw text", 5, true, false]);
  if (roll < 0.82) return pick(random, [[1, 2], ["a"], []]);
  if (roll < 0.86) return { 2: "two", 0: "zero", name: "x", variantIds: ["gpt-5.4"] };
  return { note: "extra", nested: { deep: [1, { two: 2 }] } };
}

function makeModel(): Any {
  const roll = random();
  let id: string;
  let label: string;
  if (roll < 0.45) {
    const family = pick(random, FAMILIES);
    const level = chance(0.85) ? pick(random, LEVEL_IDS) : pick(random, ODD_LEVELS);
    id = `${family}-${level}`;
    const familyLabel = chance(0.5) ? "Gemini 3 Pro" : pick(random, HOSTILE);
    label = chance(0.7) ? `${familyLabel} (${level})` : pick(random, [id, familyLabel, `${familyLabel}(${level.toUpperCase()})  `]);
  } else if (roll < 0.85) {
    id = pick(random, PLAIN);
    label = chance(0.6) ? id : pick(random, HOSTILE);
  } else {
    id = pick(random, [...HOSTILE, ...FAMILIES]);
    label = pick(random, HOSTILE);
  }
  const control = chance(0.35) && roll < 0.45
    ? { kind: "levels", levels: levels([id.split("-").pop()!.toLowerCase()]), default: id.split("-").pop()!.toLowerCase(), transport: "variant" }
    : reasoningControl();
  const supported = chance(0.25) ? null : chance(0.15) ? [] : levels([...new Set(Array.from({ length: 1 + Math.floor(random() * 4) }, () => pick(random, [...LEVEL_IDS, ...ODD_LEVELS])))]);
  const m: Any = {
    id: chance(0.85) ? id : pick(random, [...PLAIN, ...FAMILIES, `${id}-catalog`]),
    model: id,
    label,
    description: chance(0.5) ? null : `Model ${id}`,
    available: chance(0.8),
    hidden: chance(0.1),
    isDefault: chance(0.1),
    defaultReasoningLevel: pick(random, [null, null, "", "medium", "high", "low", "ultra"]),
    supportedReasoningLevels: supported,
    reasoningLevelCount: supported ? supported.length : null,
    source: pick(random, ["runtime", "fallback"]),
    raw: raw(),
  };
  if (control) m.reasoningControl = control;
  if (chance(0.15)) m.reasoningPreference = pick(random, ["high", "low", "", "budget:2048", "auto", "medium"]);
  return m;
}

const POOL_SIZE = 160;
const pool: Any[] = Array.from({ length: POOL_SIZE }, makeModel);
// Families with every effort, so collapsing has full groups to work with.
for (const family of ["gemini-3-pro", "Gemini-X"]) {
  for (const level of LEVEL_IDS) {
    pool.push({
      id: `${family}-${level}`, model: `${family}-${level}`, label: `Gemini 3 Pro (${level})`, description: null, available: true,
      hidden: false, isDefault: false, defaultReasoningLevel: null, supportedReasoningLevels: levels([level]), reasoningLevelCount: 1,
      reasoningControl: { kind: "levels", levels: levels([level]), default: level, transport: "variant" }, source: "runtime", raw: null,
    });
  }
}
const list = (max: number) => Array.from({ length: Math.floor(random() * (max + 1)) }, () => Math.floor(random() * pool.length));
// Grouped rows as the Antigravity picker lists them, so the variant functions see real groups.
for (let i = 0; i < 40; i++) {
  const grouped = model.collapseGeminiEffortVariants(list(14).map((index) => pool[index]));
  for (const row of grouped) if (row.raw && Array.isArray(row.raw.variantIds)) pool.push(row);
}
const resolve = (indexes: number[]) => indexes.map((index) => pool[index]);
const MODEL_IDS = [...new Set(pool.flatMap((m) => [m.model, m.id]))];
const REASONINGS = [...LEVEL_IDS, ...ODD_LEVELS, "", "auto", "budget:0", "budget:1024", "budget:2048", "budget:4096", "budget:99999", "budget:", "budget:12x", "budget:000"];
const anyId = () => (chance(0.85) ? pick(random, MODEL_IDS) : pick(random, [...HOSTILE, "missing"]));

// ─── Per-model functions ─────────────────────────────────────────────────────

const perModel = pool.map((m) => {
  const ids = [m.model, m.id, ...model.getVariantModelIds(m), anyId(), anyId()];
  const reasonings = [pick(random, REASONINGS), pick(random, REASONINGS), pick(random, REASONINGS)];
  return {
    variantIds: model.getVariantModelIds(m),
    identifiedBy: ids.map((id) => [id, model.isModelIdentifiedBy(m, id)]),
    name: model.getModelName(m),
    compactName: model.getCompactModelName(m),
    variantReasoning: ids.map((id) => [id, model.getVariantReasoning(m, id)]),
    resolved: reasonings.flatMap((reasoning) => ids.slice(0, 3).map((current) => [reasoning, current, model.resolveVariantModelId(m, reasoning, current)])),
  };
});

// ─── List functions ──────────────────────────────────────────────────────────

/** The part of a draft that is compared. */
const row = ({ cursor, identity }: Any) => ({ cursor, identity });

const LABELS = ["Claude", "OpenAI", "Google", "claude", "Antigravity"];
const lists: unknown[] = [];
for (let i = 0; i < 500; i++) {
  const indexes = list(i % 3 === 0 ? 12 : 6);
  const models = resolve(indexes);
  const current = anyId();
  const currentReasoning = pick(random, REASONINGS);
  lists.push({
    models: indexes,
    current,
    currentReasoning,
    initialCursor: model.getInitialCursor(models, current),
    sourceMarkers: LABELS.map((label) => model.getModelSourceMarker(models, label)),
    collapsed: model.collapseGeminiEffortVariants(models).map((entry: Any) => {
      if (!(entry.raw && Array.isArray(entry.raw.variantIds))) return entry;
      const { reasoningPreference: _, ...rest } = entry;
      return rest;
    }),
    init: row(model.initModelPickerSelection({ models, currentModel: current, currentReasoning })),
  });
}

// ─── Reducer traces ──────────────────────────────────────────────────────────

const traces: unknown[] = [];
for (let t = 0; t < 300; t++) {
  let indexes = list(8);
  const current = anyId();
  const currentReasoning = pick(random, REASONINGS);
  let state = model.initModelPickerSelection({ models: resolve(indexes), currentModel: current, currentReasoning });
  const init = { models: indexes, currentModel: current, currentReasoning, state: row(state) };
  const steps: unknown[] = [];
  const length = 20 + Math.floor(random() * 30);
  for (let s = 0; s < length; s++) {
    const roll = random();
    let action: Any;
    let recorded: Any;
    if (roll < 0.25) {
      const direction = chance(0.5) ? -1 : 1;
      action = { type: "move", models: resolve(indexes), direction };
      recorded = { type: "move", models: indexes, direction };
    } else if (roll < 0.35) {
      const index = Math.floor(random() * (indexes.length + 8)) - 4;
      action = { type: "select", models: resolve(indexes), index };
      recorded = { type: "select", models: indexes, index };
    } else if (roll < 0.6) {
      const direction = chance(0.5) ? -1 : 1;
      action = { type: "stepReasoning", models: resolve(indexes), direction };
      recorded = { type: "stepReasoning", models: indexes, direction };
    } else if (roll < 0.7) {
      const reasoning = pick(random, REASONINGS);
      action = { type: "setReasoning", reasoning };
      recorded = action;
    } else {
      if (chance(0.6)) indexes = chance(0.5) ? list(8) : [...indexes].sort(() => random() - 0.5).slice(0, Math.max(0, indexes.length - Math.floor(random() * 3)));
      const sync = { currentModel: anyId(), currentReasoning: pick(random, REASONINGS), activeChanged: chance(0.4) };
      action = { type: "sync", models: resolve(indexes), ...sync };
      recorded = { type: "sync", models: indexes, ...sync };
    }
    state = model.modelPickerSelectionReducer(state, action);
    steps.push({ action: recorded, state: row(state) });
  }
  traces.push({ init, steps });
}

// ─── Window sweep ────────────────────────────────────────────────────────────

const ranges = {
  itemCount: [0, 10],
  selectedIndex: [-1, 11],
  availableRows: [0, 13],
  scrollOffset: [0, 2, 5, 11],
  hasSourceMarker: [false, true],
  allowFull: [false, true],
  activeModelIndex: [-1, 0, 4, 9],
};
const digit = (value: number) => {
  if (!Number.isInteger(value) || value < 0 || value >= 36) throw new Error(`sweep value ${value} out of range`);
  return value.toString(36);
};
const MODES: Record<string, string> = { full: "f", compact: "c", windowed: "w" };
const bit = (value: boolean) => (value ? "1" : "0");
let sweep = "";
for (let itemCount = ranges.itemCount[0]!; itemCount <= ranges.itemCount[1]!; itemCount++) {
  for (let selectedIndex = ranges.selectedIndex[0]!; selectedIndex <= ranges.selectedIndex[1]!; selectedIndex++) {
    for (let availableRows = ranges.availableRows[0]!; availableRows <= ranges.availableRows[1]!; availableRows++) {
      for (const scrollOffset of ranges.scrollOffset) {
        for (const hasSourceMarker of ranges.hasSourceMarker) {
          for (const allowFull of ranges.allowFull) {
            for (const activeModelIndex of ranges.activeModelIndex) {
              const w = model.calculateModelPickerWindow({ itemCount, selectedIndex, availableRows, scrollOffset, hasSourceMarker, allowFull, activeModelIndex });
              sweep += digit(w.start) + digit(w.end) + digit(w.capacity) + digit(w.selectedIndex) + bit(w.hasOverflow)
                + digit(w.hiddenAbove) + digit(w.hiddenBelow) + MODES[w.mode] + bit(w.showCurrentLine) + bit(w.showRouteText)
                + bit(w.showReasoningText) + bit(w.showSourceMarker);
            }
          }
        }
      }
    }
  }
}
// Larger lists and budgets, sampled.
const windows: unknown[] = [];
for (let i = 0; i < 1500; i++) {
  const itemCount = Math.floor(random() * 300);
  const params = {
    itemCount,
    selectedIndex: Math.floor(random() * (itemCount + 4)) - 2,
    availableRows: Math.floor(random() * 80),
    scrollOffset: Math.floor(random() * (itemCount + 4)),
    hasSourceMarker: chance(0.5),
    allowFull: chance(0.7),
    activeModelIndex: Math.floor(random() * (itemCount + 2)) - 1,
  };
  windows.push({ params, out: model.calculateModelPickerWindow(params) });
}

writeGolden("ui", "panels_routing_model_picker_model.json", { runtime: runtimeInfo(), pool, perModel, lists, traces });
writeGolden("ui", "panels_routing_model_picker_window.json", { runtime: runtimeInfo(), ranges, sweep, windows });

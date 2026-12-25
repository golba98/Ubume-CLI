/**
 * Goldens for the Antigravity model metadata: `agy models` output parsed into models (both
 * the two-column format and the older display-only one), the native selector chosen for a
 * model and reasoning pair, display labels, legacy id migration, the `/effort` probe's
 * metadata and the permission mode a request maps to.
 *
 * Every parse case records the models it produced, the exact text of each model's `raw`
 * record (so key order is checked) and a sample of selector lookups against that list.
 *
 * Object.prototype member names (`constructor`, `toString`, ...) are never used as model ids
 * or reasoning names: the reference reads its lookup tables as plain objects, so those names
 * return inherited functions there.
 */
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

isolate();
const agy = await load("src/core/providerRuntime/antigravity.ts");
const runtimeConfig = await load("src/config/runtimeConfig.ts");

const random = rng(20261216);
const chance = (probability: number) => random() < probability;

// ── agy models output ────────────────────────────────────────────────────────────────────
const AGY_MODELS_OUTPUT = [
  "Gemini 3.5 Flash (Medium)",
  "Gemini 3.5 Flash (High)",
  "Gemini 3.5 Flash (Low)",
  "Gemini 3.1 Pro (Low)",
  "Gemini 3.1 Pro (High)",
  "Claude Sonnet 4.6 (Thinking)",
  "Claude Opus 4.6 (Thinking)",
  "GPT-OSS 120B (Medium)",
].join("\n");
const CURRENT_AGY_MODELS_OUTPUT = [
  "gemini-3.7-flash-high  Gemini 3.7 Flash (High)",
  "gemini-3.7-flash-medium  Gemini 3.7 Flash (Medium)",
  "gemini-3.7-flash-low  Gemini 3.7 Flash (Low)",
  "gemini-3.6-flash-high  Gemini 3.6 Flash (High)",
  "gemini-3.6-flash-medium  Gemini 3.6 Flash (Medium)",
  "gemini-3.6-flash-low  Gemini 3.6 Flash (Low)",
  "claude-sonnet-4-6  Claude Sonnet 4.6 (Thinking)",
  "claude-opus-4-6-thinking  Claude Opus 4.6 (Thinking)",
  "gpt-oss-120b-medium  GPT-OSS 120B (Medium)",
].join("\n");

const FIXED_OUTPUTS: string[] = [
  AGY_MODELS_OUTPUT,
  CURRENT_AGY_MODELS_OUTPUT,
  "Gemini Future (Ultra)\nGemini Future (Nano)",
  "\n",
  "",
  "   ",
  "Available models:\nMODEL   NAME\n-----   ----\ngemini-3.7-flash-high   Gemini 3.7 Flash (High)\ngemini-3.7-flash-low   Gemini 3.7 Flash (Low)\n",
  "Fetching models...\n═══════\ngemini-x\tGemini X\ngemini-x-high\tGemini X (High)\n",
  "gemini-3.7-flash-high\tGemini 3.7 Flash (High)\r\ngemini-3.7-flash-low\t\tGemini 3.7 Flash (Low)\r\n",
  "\u001b[32mgemini-3.7-flash-high\u001b[0m  Gemini 3.7 Flash (High)\n\u001b[1mGemini 3.5 Flash (Low)\u001b[0m\n",
  "Gemini\u001b[0m \u001b[0m Foo\nGemini 3.5 Flash (High)\n",
  "Gemini 3.5 Flash (High)\nGemini 3.5 Flash (High)\nGemini 3.5 Flash\n",
  "Gemini Foo (1)\nGemini Foo (2)\nGemini Foo (10)\nGemini Foo (High)\n",
  "Gemini Foo (Extra High)\nGemini Foo (extra_high)\nGemini Foo (!!!)\nGemini Foo ()\n",
  "Gemini Foo (1.5)\nGemini Foo (2.5)\n",
  "gemini-a-high  A (High)\ngemini-a-HIGH  A (HIGH)\ngemini-a  A\n",
  "gemini-a-max  A Max\ngemini-a-xhigh  A XHigh\ngemini-a-low  A Low\ngemini-a-medium  A Medium\n",
  "claude-sonnet-4.6-thinking  Claude Sonnet 4.6 (Thinking)\nclaude-opus-4.6-thinking  Claude Opus 4.6 (Thinking)\n",
  "model  Name\nmodels  available\nfetching  x\n",
  "error: not signed in\nPlease run agy login\n",
  "Error: unauthorized (401)\n",
  "gemini-only\nclaude-only\nsome-thing\nnothing\n",
  "x  y\n",
  "😀-model  Emoji Model (High)\nmodèle-a  Modèle À\n",
  "gemini-3.7-flash-high  Gemini 3.7 Flash (High)\nGemini 3.5 Flash (Low)\n",
  "a b  c\n",
  "gemini-x   Gemini X\n",
  "gemini-x \tGemini X\n",
  "gemini-x\t Gemini X\n",
  "gemini-x  Gemini\rX\n",
  "gemini-x  Gemini X\n",
  "Gemini 3.5 Flash (High)\r\r\nGemini 3.5 Flash (Low)\r",
  "GPT-OSS 120B (Medium)\nGPT-OSS 120B (Low)\n",
  "gpt-oss-120b-medium  GPT-OSS 120B (Medium)\ngpt-oss-120b-low  GPT-OSS 120B (Low)\n",
  "claude-sonnet-4-6-low  Claude (Low)\nclaude-sonnet-4-6-high  Claude (High)\nclaude-sonnet-4-6  Claude\n",
  "foo-bar-high  Foo\nfoo-bar-HIGH  Foo Two\n",
  "GEMINI X (HIGH)\ngemini x (low)\n",
  "Gemini X (High\nGemini X High)\nGemini (X) (Y)\n",
  "Claude Foo   (Thinking)\nClaude Foo (Fast)\n",
  "gemini-1  One (A)\ngemini-1  One (B)\n",
];

const SELECTORS = [
  "gemini-3.7-flash", "gemini-3.6-pro", "claude-sonnet-4-6", "claude-opus-4-6-thinking", "gpt-oss-120b",
  "Gemini-X", "model", "foo_bar", "x", "😀-model", "gémini-2", "a.b.c", "-weird-", "fetching", "MODEL",
  "gemini-a", "claude.x", "gpt", "z-",
];
const SUFFIXES = ["", "", "", "-low", "-medium", "-high", "-xhigh", "-max", "-HIGH", "-Max", "-ultra", "-nano", "-1", "-low-high"];
const LABELS = [
  "Gemini 3.7 Flash (High)", "Gemini 3.7 Flash (Low)", "Claude Sonnet 4.6 (Thinking)", "Claude Opus 4.6 (Thinking)",
  "GPT-OSS 120B (Medium)", "Display Name", "日本語モデル", "Émoji 😀 (Low)", "x", "Label  with  spaces", "(Paren)",
  "Model (a) (b)", "Model ()", "Model (!!!)", "Model (1.5)", "Model (Extra High)", "Model\t(High)", "  padded  ",
  "Σίσυφος (ΣΣ)", "İstanbul (İ)", "straße (ß)", "Kelvin K (K)", "ſtar (ſ)",
];
const SEPARATORS = ["  ", "  ", "   ", "\t", "\t\t", " \t", "\t ", " ", "  ", "  　"];
const LEGACY = [
  "Gemini 3.5 Flash (Medium)", "Gemini 3.5 Flash (High)", "Gemini 3.5 Flash (Low)", "Gemini 3.1 Pro (Low)",
  "Gemini 3.1 Pro (High)", "Claude Sonnet 4.6 (Thinking)", "Claude Opus 4.6 (Thinking)", "GPT-OSS 120B (Medium)",
  "GPT-OSS 120B (Low)", "Gemini Future (Ultra)", "Gemini Future (Nano)", "gemini lower (high)", "CLAUDE X (LOW)",
  "Gemini 2.0", "Gemini 2.0 (1)", "Gemini 2.0 (2)", "Gemini_Under (Max)", "Gemini_Under (XHigh)", "Gemini Ünï (High)",
  "GPT 5 (Thinking)", "Claude Foo   (Thinking)", "Gemini-Dash-Name (High)", "Gemini-Dash-Name (Low)",
];
const NOISE = [
  "Available models:", "Fetching models...", "MODEL   NAME", "Model\tLabel", "-----", "═════", "─── ───", "",
  "  ", "!!!", "error: not signed in", "Please login", '{"error":"x"}', "models", "available models",
];

function wrap(line: string): string {
  const roll = random();
  if (roll < 0.06) return `\u001b[32m${line}\u001b[0m`;
  if (roll < 0.09) return `\u001b]0;title\u0007${line}`;
  if (roll < 0.15) return `  ${line}`;
  if (roll < 0.2) return `${line}  `;
  if (roll < 0.23) return `${line}\r`;
  return line;
}

function randomLine(legacy: boolean): string {
  const roll = random();
  if (legacy) {
    if (roll < 0.8) return pick(random, LEGACY);
    return pick(random, NOISE);
  }
  if (roll < 0.75) return `${pick(random, SELECTORS)}${pick(random, SUFFIXES)}${pick(random, SEPARATORS)}${pick(random, LABELS)}`;
  if (roll < 0.85) return `${pick(random, SELECTORS)}${pick(random, SUFFIXES)}`;
  if (roll < 0.92) return pick(random, NOISE);
  return pick(random, LEGACY);
}

function randomOutput(): string {
  const legacy = chance(0.35);
  const count = int(random, 0, 9);
  const lines: string[] = [];
  for (let index = 0; index < count; index++) lines.push(wrap(randomLine(legacy)));
  // Repeat a line now and then, so duplicate selectors and variant groups occur.
  if (lines.length && chance(0.3)) lines.splice(int(random, 0, lines.length), 0, pick(random, lines));
  const join = pick(random, ["\n", "\n", "\n", "\r\n", "\n\n"]);
  return lines.join(join) + (chance(0.5) ? join : "");
}

const MIGRATE_IDS = [
  "gemini-3.5-flash-high", "gemini-3.5-flash-medium", "gemini-3.5-flash-low", "gemini-3.1-pro-high",
  "gemini-3.1-pro-low", "claude-sonnet-4-6-think", "claude-opus-4-6-think", "gpt-oss-120b", "gemini-3.5-flash",
  "gemini-3.1-pro", "claude-sonnet-4.6-thinking", "claude-opus-4.6-thinking", "gpt-oss-120b-medium", "missing", "",
  "GEMINI-3.5-FLASH-HIGH", " gemini-3.5-flash-high",
];
const REASONINGS: (string | null)[] = [null, "", "low", "medium", "high", "xhigh", "max", "ultra", "nano", "null", "1", "HIGH"];

function selectorQueries(models: Record<string, unknown>[]): [string, string | null, unknown][] {
  const ids = new Set<string>(MIGRATE_IDS);
  for (const model of models) {
    ids.add(model.id as string);
    ids.add(model.modelId as string);
    if (typeof model.canonicalId === "string") ids.add(model.canonicalId);
    const raw = model.raw as Record<string, unknown> | undefined;
    for (const alias of (raw?.aliases as string[] | undefined) ?? []) ids.add(alias);
    ids.add(String(model.label).toLowerCase().replace(/[^a-z0-9.]+/g, "-").replace(/^-+|-+$/g, ""));
  }
  const reasonings = new Set<string | null>(REASONINGS);
  for (const model of models)
    for (const level of (model.supportedReasoningLevels as { id: string }[] | null) ?? []) reasonings.add(level.id);
  const queries: [string, string | null, unknown][] = [];
  const idList = [...ids];
  const reasoningList = [...reasonings];
  const total = Math.min(idList.length * reasoningList.length, 48);
  const seen = new Set<string>();
  for (let index = 0; index < total; index++) {
    const id = index < idList.length ? idList[index]! : pick(random, idList);
    const reasoning = pick(random, reasoningList);
    const key = JSON.stringify([id, reasoning]);
    if (seen.has(key)) continue;
    seen.add(key);
    queries.push([id, reasoning, agy.getAgyModelSelector(id, reasoning, models) ?? null]);
  }
  return queries;
}

function describeModels(models: Record<string, unknown>[]) {
  return models.map((model) => ({ model, rawText: JSON.stringify(model.raw) ?? null }));
}

const parses: unknown[] = [];
const outputs = [...FIXED_OUTPUTS];
for (let index = 0; index < 420; index++) outputs.push(randomOutput());
for (const stdout of outputs) {
  const models = agy.parseAgyModelsOutput(stdout) as Record<string, unknown>[];
  parses.push({ stdout, models: describeModels(models), selectors: selectorQueries(models) });
}

// ── Selector lookups against hand-made catalogs ──────────────────────────────────────────
const level = (id: string) => ({ id, label: id.toUpperCase(), description: null });
const CATALOGS: Record<string, unknown>[][] = [
  [
    { id: "a", modelId: "a", label: "A", description: null, defaultReasoningLevel: "high", supportedReasoningLevels: [level("low"), level("high")], raw: { provider: "google", selectors: { "": "a", low: "a-low", high: "a-high" } } },
    { id: "b", modelId: "b", label: "B", description: null, defaultReasoningLevel: null, supportedReasoningLevels: null, raw: { provider: "antigravity", selectors: { "": "b-native" } } },
    { id: "c", modelId: "c", label: "C", description: null, defaultReasoningLevel: null, supportedReasoningLevels: [], raw: { provider: "google", selectors: {} } },
    { id: "d", modelId: "d", label: "D", description: null, defaultReasoningLevel: "low", supportedReasoningLevels: [level("low")], raw: { provider: "other", selectors: { low: "d-low" } } },
    { id: "e", modelId: "e", label: "E", description: null, defaultReasoningLevel: null, supportedReasoningLevels: null, raw: null },
    { id: "f", modelId: "f", label: "F", description: null, defaultReasoningLevel: null, supportedReasoningLevels: null, raw: ["x"] },
    { id: "g", modelId: "g", label: "G", description: null, defaultReasoningLevel: "", supportedReasoningLevels: [level("low")], raw: { provider: "google", selectors: { low: "g-low", "": "g" } } },
    { id: "h", modelId: "h", label: "H", description: null, defaultReasoningLevel: "0", supportedReasoningLevels: [level("0")], raw: { provider: "google", selectors: ["h-zero", "h-one"] } },
    { id: "i-id", modelId: "i-model", canonicalId: "i-canonical", label: "Gemini 3.5 Flash", description: null, defaultReasoningLevel: null, supportedReasoningLevels: null, raw: { provider: "google", selectors: { "": "i" }, aliases: ["i-alias"] } },
    { id: "j", modelId: "j", label: "J", description: null, defaultReasoningLevel: null, supportedReasoningLevels: null, raw: { provider: "google", selectors: "j" } },
    { id: "k", modelId: "k", label: "Claude Sonnet 4.6 (Thinking)", description: null, defaultReasoningLevel: null, supportedReasoningLevels: null, raw: { provider: "google", selectors: { "": "k" }, vibeAliases: ["k-vibe"] } },
  ],
];
const catalogQueries: unknown[] = [];
for (const models of CATALOGS) {
  const ids = ["a", "b", "c", "d", "e", "f", "g", "h", "i-id", "i-model", "i-canonical", "i-alias", "j", "k", "k-vibe",
    "gemini-3.5-flash", "gemini-3.5-flash-high", "claude-sonnet-4-6-think", "claude-sonnet-4.6-thinking", "missing"];
  const queries: unknown[] = [];
  for (const id of ids)
    for (const reasoning of [null, "", "low", "high", "0", "1", "ultra"])
      queries.push([id, reasoning, agy.getAgyModelSelector(id, reasoning, models) ?? null]);
  catalogQueries.push({ models, queries });
}

// ── Labels and legacy ids ────────────────────────────────────────────────────────────────
const migrations = MIGRATE_IDS.map((id) => ({ id, result: agy.migrateAntigravityLegacyModelId(id) }));

const labelCases: unknown[] = [];
const LABEL_IDS = [...MIGRATE_IDS, "unknown-model", "gemini-3.7-flash-high", "Gemini 3.5 Flash (High)", "gemini-3.5-flash"];
for (const stdout of ["", AGY_MODELS_OUTPUT, CURRENT_AGY_MODELS_OUTPUT, "x  Label X\ngemini-3.5-flash  Renamed Flash\n"]) {
  agy.resetAntigravityRouteValidationCacheForTests();
  // A successful `agy models` run is what publishes a discovered list in the reference.
  await agy.discoverAgyModels({
    executable: "agy",
    cwd: "/tmp",
    platform: "linux",
    runCommandImpl: () => ({
      child: null,
      result: Promise.resolve({ status: "completed", exitCode: 0, signal: null, stdout, stderr: "", startedAt: 0, endedAt: 0, durationMs: 0, userMessage: "" }),
      cancel: () => undefined,
    }),
  });
  const active = agy.antigravityRuntime.discoverModels().models;
  labelCases.push({ active, labels: LABEL_IDS.map((id) => [id, agy.getAntigravityModelLabel(id)]) });
}
agy.resetAntigravityRouteValidationCacheForTests();

// ── /effort probe output ─────────────────────────────────────────────────────────────────
const effort = (data: unknown) => JSON.stringify({ command: { name: "effort", data } });
const EFFORT_OUTPUTS = [
  effort({ adjustable: true, available: ["low", "medium", "high"], current: "medium" }),
  effort({ adjustable: true, available: ["low", "high"], current: "max" }),
  effort({ adjustable: true, available: ["high", "low", "high"], current: "high" }),
  effort({ adjustable: true, available: ["low", "High"], current: "low" }),
  effort({ adjustable: true, available: ["x1"] }),
  effort({ adjustable: true, available: [""] }),
  effort({ adjustable: true, available: [5] }),
  effort({ adjustable: true, available: [] }),
  effort({ adjustable: true, available: "low" }),
  effort({ adjustable: true }),
  effort({ adjustable: false }),
  effort({ adjustable: false, available: ["low"] }),
  effort({ adjustable: "true", available: ["low"] }),
  effort({ adjustable: true, available: ["ultra", "nano", "max", "low"], current: "nano" }),
  effort({ adjustable: true, available: ["low"], current: null }),
  effort(null),
  effort("text"),
  JSON.stringify({ command: { name: "other", data: { adjustable: false } } }),
  JSON.stringify({ command: { name: "effort" } }),
  JSON.stringify({ command: null }),
  JSON.stringify({ command: "effort" }),
  JSON.stringify({}),
  "null",
  "5",
  '"text"',
  "[]",
  "",
  "not json",
  `  ${effort({ adjustable: true, available: ["low"] })}  `,
  `${effort({ adjustable: true, available: ["low"] })}\n${effort({ adjustable: false })}`,
  '{"command":{"name":"effort","data":{"adjustable":true,"available":["low","medium"],"current":"medium"}},"__proto__":{}}',
];
const EFFORT_MODELS: Record<string, unknown>[] = [
  { id: "claude-sonnet-4-6", modelId: "claude-sonnet-4-6", label: "Claude Sonnet 4.6 (Thinking)", description: null, providerId: "google", deployment: "remote", source: "discovered", available: true, defaultReasoningLevel: null, supportedReasoningLevels: null, reasoningControl: { kind: "unknown" }, raw: { provider: "google", selectors: { "": "claude-sonnet-4-6" }, aliases: ["claude-sonnet-4.6-thinking", "claude-sonnet-4-6-think"] } },
  { id: "plain", modelId: "plain-model", label: "Plain", description: "d", defaultReasoningLevel: "high", supportedReasoningLevels: [level("high")], raw: null },
];
const efforts: unknown[] = [];
for (const model of EFFORT_MODELS)
  for (const output of EFFORT_OUTPUTS) {
    const result = agy.applyAgyEffortMetadata(model, output);
    efforts.push({ model, output, same: result === model, result, rawText: JSON.stringify(result.raw) ?? null });
  }

// ── Permission mode ──────────────────────────────────────────────────────────────────────
const resolved = runtimeConfig.resolveRuntimeConfig(runtimeConfig.normalizeRuntimeConfig({}));
const permissions: unknown[] = [];
for (const runIntent of [undefined, "normal", "plan", "approved-execution"])
  for (const mode of ["suggest", "auto-edit", "full-auto"])
    permissions.push({
      runIntent: runIntent ?? null,
      mode,
      result: agy.agyPermissionMode({ runIntent, runtime: { ...resolved, mode } }),
    });


// The raw JSON text of what the catalog publishes for a listing (`modelCatalog.ts`: every entry
// becomes `{ ...model, providerId, verifiedAt }`), which is what `ubume models` prints and the
// model cache keeps. Appended after the original goldens; the Rust side compares the text.
const PUBLISHED_AT = 1797768629252;
const published = (models: Record<string, unknown>[], providerId: string) =>
  JSON.stringify(models.map((model) => ({ ...model, providerId, verifiedAt: PUBLISHED_AT })));
const listings = outputs.slice(0, 150).map((stdout) => ({
  stdout,
  text: published(agy.parseAgyModelsOutput(stdout) as Record<string, unknown>[], "google"),
}));

writeGolden("core", "antigravity_models.json", {
  runtime: runtimeInfo(),
  constants: {
    defaultModelId: agy.ANTIGRAVITY_DEFAULT_MODEL_ID,
    defaultReasoning: agy.ANTIGRAVITY_DEFAULT_REASONING,
    googleDefaultModelId: agy.GOOGLE_DEFAULT_MODEL_ID,
  },
  parses,
  catalogQueries,
  migrations,
  labelCases,
  efforts,
  permissions,
  listings,
});

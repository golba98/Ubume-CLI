/**
 * Goldens for the small model rules: which reasoning values a control accepts and how a budget
 * steps (`reasoningControl.ts`), and how a selected model is found in a catalog and when the
 * catalog proves it unavailable (`modelSelection.ts`). What becomes of a level that a model does
 * not offer is Ubume's own rule since the redesign and is tested in `reasoning_control.rs`.
 *
 * Reasoning is compared exhaustively over every control in a grid crossed with every value in
 * a list that includes hostile spellings. Model selection runs over a seeded corpus of
 * catalogs with duplicate ids, canonical ids and alias lists of every shape.
 */
import { int, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const reasoning = await load("src/core/models/reasoningControl.ts");
const selection = await load("src/core/models/modelSelection.ts");

// ── Reasoning controls ────────────────────────────────────────────────────────────────────
const level = (id: string) => ({ id, label: id.toUpperCase(), description: null });
const controls: unknown[] = [
  null,
  { kind: "unknown" },
  { kind: "unsupported" },
  { kind: "fixed", label: "fixed" },
  { kind: "levels", levels: [], default: "high", transport: "parameter" },
  { kind: "levels", levels: [level("low")], default: "low", transport: "parameter" },
  { kind: "levels", levels: [level("low"), level("high")], default: "high", transport: "variant" },
  { kind: "levels", levels: [level("low"), level("high")], default: "medium", transport: "parameter" },
  { kind: "levels", levels: [level(""), level("auto")], default: "", transport: "parameter" },
  {
    kind: "levels",
    levels: ["minimal", "low", "medium", "high", "xhigh", "max"].map(level),
    default: "xhigh",
    transport: "parameter",
  },
  { kind: "levels", levels: [level("élevé"), level("😀")], default: "😀", transport: "parameter" },
];
for (const min of [0, 1, 128, 1024])
  for (const max of [0, 1024, 32768, 100000])
    for (const def of [-1, 0, 128, 2048, 50000])
      for (const auto of [false, true])
        for (const canDisable of [false, true])
          controls.push({ kind: "budget", min, max, default: def, auto, canDisable });
controls.push({ kind: "budget", min: 5000, max: 100, default: -7, auto: true, canDisable: true });

const values = [
  "",
  "auto",
  "Auto",
  "high",
  "low",
  "medium",
  "xhigh",
  "max",
  "minimal",
  "élevé",
  "😀",
  "budget:",
  "budget:0",
  "budget:00",
  "budget:1",
  "budget:127",
  "budget:128",
  "budget:129",
  "budget:1023",
  "budget:1024",
  "budget:2048",
  "budget:32767",
  "budget:32768",
  "budget:32769",
  "budget:100000",
  "budget:100001",
  "budget:0128",
  "budget:-1",
  "budget:+5",
  "budget: 5",
  "budget:5 ",
  "budget:5\n",
  "budget:1e3",
  "budget:0x10",
  "budget:12.5",
  "budget:NaN",
  "budget:Infinity",
  "budget:٣",
  "budget:１２",
  "Budget:5",
  "budget:5:6",
  "budget:99999999999999999999",
  `budget:${"9".repeat(400)}`,
  "budget:9007199254740993",
];

const reasoningCases = controls.map((control) => ({
  control,
  values: values.map((value) => [
    reasoning.isSupportedReasoning(control ?? undefined, value),
    (control as { kind?: string } | null)?.kind === "budget"
      ? [
          reasoning.stepReasoningBudget(control, value, -1),
          reasoning.stepReasoningBudget(control, value, 1),
        ]
      : null,
  ]),
}));

// ── Model selection ───────────────────────────────────────────────────────────────────────
const random = rng(20261209);
const IDS = ["gpt-5", "gpt-5-mini", "claude-opus", "opus", "a", "A", "", "😀", "vendor/model", "x y"];
function aliasList(): unknown {
  const roll = random();
  if (roll < 0.15) return undefined;
  if (roll < 0.25) return pick(random, ["opus", null, 3, { opus: true }]);
  return Array.from({ length: int(random, 0, 3) }, () =>
    random() < 0.8 ? pick(random, IDS) : pick(random, [null, 1, ["opus"]]),
  );
}
function raw(): unknown {
  const roll = random();
  if (roll < 0.3) return undefined;
  if (roll < 0.38) return pick(random, [null, "opus", 4, ["opus"]]);
  const record: Record<string, unknown> = {};
  const aliases = aliasList();
  if (aliases !== undefined) record.aliases = aliases;
  const vibe = aliasList();
  if (vibe !== undefined) record.vibeAliases = vibe;
  if (random() < 0.2) record.other = pick(random, IDS);
  return record;
}
function model(): Record<string, unknown> {
  const id = pick(random, IDS);
  const result: Record<string, unknown> = {};
  const availability = random();
  if (availability < 0.2) result.available = false;
  else if (availability < 0.35) result.available = true;
  else if (availability < 0.45) result.available = null;
  result.id = id;
  result.modelId = random() < 0.7 ? id : pick(random, IDS);
  result.label = id;
  result.description = null;
  result.defaultReasoningLevel = null;
  result.supportedReasoningLevels = null;
  if (random() < 0.3) result.canonicalId = pick(random, IDS);
  const rawValue = raw();
  if (rawValue !== undefined) result.raw = rawValue;
  return result;
}
const selectionCases = Array.from({ length: 1500 }, () => {
  const catalog: Record<string, unknown> = {};
  const completeRoll = random();
  if (completeRoll < 0.4) catalog.complete = true;
  else if (completeRoll < 0.6) catalog.complete = false;
  catalog.status = pick(random, ["ready", "not-configured"]);
  catalog.providerId = pick(random, ["openai", "mistral", "google"]);
  catalog.backendKind = "mistral-vibe-cli-auth";
  catalog.models = Array.from({ length: int(random, 0, 5) }, model);
  const freshness = random();
  if (freshness < 0.55) catalog.freshness = "verified";
  else if (freshness < 0.8) catalog.freshness = "unverified";
  const queries = [...IDS, "missing"];
  return {
    catalog,
    results: queries.map((query) => {
      const found = selection.resolveCatalogModel(catalog.models, query);
      return [
        query,
        found === undefined ? null : (catalog.models as unknown[]).indexOf(found),
        selection.isCatalogModelUnavailable(catalog, query),
      ];
    }),
  };
});

writeGolden("core", "models_rules.json", {
  runtime: runtimeInfo(),
  values,
  reasoning: reasoningCases,
  selection: selectionCases,
});

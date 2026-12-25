/**
 * Goldens for Claude Code capability discovery: auth status and help parsing, and whole
 * discoveries driven by a scripted command runner, settings files and package metadata files.
 *
 * Each discovery scenario is data: rules that answer the runner's calls, the settings and
 * metadata files to write, and environment variables. The reference's own test scenarios come
 * first under their test names, then random ones. The Rust side interprets the same data.
 * Every path is written with `<root>` in place of the temporary folder.
 */
import { setSystemTime } from "bun:test";
import { existsSync, mkdirSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const root = isolate();
// `where.exe` is asked from the temporary folder, which must not be this machine's.
process.env.TMPDIR = `${root}/tmp`;
const NOW = 1_765_432_100_000;
setSystemTime(new Date(NOW));
const discovery = await load("src/core/providerRuntime/claudeCodeDiscovery.ts");
const resolver = await load("src/core/executables/executableResolver.ts");

for (const managed of [
  "/Library/Application Support/ClaudeCode/managed-settings.json",
  "/etc/claude-code/managed-settings.json",
])
  if (existsSync(managed)) throw new Error(`${managed} exists; the layered settings goldens would depend on it`);

const random = rng(20261212);
const chance = (probability: number) => random() < probability;
const mask = (data: unknown): unknown =>
  data === undefined ? null : JSON.parse(JSON.stringify(data).replaceAll(root, "<root>"));
const fill = (text: string) => text.replaceAll("<root>", root);

type Result = Record<string, unknown>;
type Rule = { exe?: string; args?: string[]; result: Result };
interface Scenario {
  name: string;
  rules: Rule[];
  fallback: Result;
  /** `null`: no settings; a string: one settings file with that text; absent: the layers. */
  settings?: string | null;
  layers?: { user?: string; project?: string; local?: string };
  /** Contents of metadata files; a `null` entry is a missing file. Absent: search PATH. */
  metadata?: (string | null)[];
  /** Files to put on a synthetic PATH when `metadata` is absent. */
  pathFiles?: { claude?: string; packageJson?: string };
  env?: Record<string, string>;
  configuredPath?: string;
  timeoutMs?: number;
}

function commandResult(overrides: Result): Result {
  return {
    status: "completed",
    exitCode: 0,
    signal: null,
    stdout: "",
    stderr: "",
    startedAt: 0,
    endedAt: 0,
    durationMs: 0,
    userMessage: "Command completed.",
    ...overrides,
  };
}
const ok = (stdout: string) => commandResult({ stdout });
const fail = () => commandResult({ status: "failed", exitCode: 1, userMessage: "Command failed." });
const exit1 = () => commandResult({ exitCode: 1 });

function matches(rule: Rule, executable: string, args: string[]): boolean {
  if (rule.exe !== undefined && rule.exe !== executable) return false;
  if (rule.exe === undefined && executable === "where.exe") return false;
  return (rule.args ?? []).every((arg, index) => args[index] === arg);
}

const ENV_KEYS = [
  "ANTHROPIC_DEFAULT_OPUS_MODEL",
  "ANTHROPIC_DEFAULT_SONNET_MODEL",
  "ANTHROPIC_DEFAULT_HAIKU_MODEL",
  "CLAUDE_CODE_USE_BEDROCK",
  "CLAUDE_CODE_USE_VERTEX",
  "CLAUDE_CODE_USE_FOUNDRY",
  "CLAUDE_EXECUTABLE",
];
const basePath = process.env.PATH;

async function run(scenario: Scenario): Promise<unknown> {
  resolver.resetClaudeExecutableCacheForTests();
  const work = join(root, "work");
  rmSync(work, { recursive: true, force: true });
  rmSync(join(root, "claude"), { recursive: true, force: true });
  rmSync(join(root, "project", ".claude"), { recursive: true, force: true });
  mkdirSync(work, { recursive: true });
  for (const key of ENV_KEYS) delete process.env[key];
  process.env.PATH = basePath;
  for (const [key, value] of Object.entries(scenario.env ?? {})) process.env[key] = fill(value);

  let settingsPath: string | null | undefined;
  if (scenario.settings === null) settingsPath = null;
  else if (typeof scenario.settings === "string") {
    settingsPath = join(work, "settings.json");
    writeFileSync(settingsPath, scenario.settings);
  } else {
    const layers = scenario.layers ?? {};
    const write = (dir: string, name: string, text?: string) => {
      if (text === undefined) return;
      mkdirSync(dir, { recursive: true });
      writeFileSync(join(dir, name), text);
    };
    write(join(root, "claude"), "settings.json", layers.user);
    write(join(root, "project", ".claude"), "settings.json", layers.project);
    write(join(root, "project", ".claude"), "settings.local.json", layers.local);
  }
  let metadataPaths: string[] | undefined;
  if (scenario.metadata) {
    metadataPaths = scenario.metadata.map((text, index) => {
      const path = join(work, `metadata-${index}.bin`);
      if (text !== null) writeFileSync(path, text);
      return path;
    });
  } else {
    const bin = join(work, "bin");
    const pkg = join(work, "lib", "node_modules", "claude-code");
    mkdirSync(bin, { recursive: true });
    mkdirSync(join(pkg, "bin"), { recursive: true });
    if (scenario.pathFiles?.claude !== undefined) {
      writeFileSync(join(pkg, "bin", "claude.js"), scenario.pathFiles.claude);
      symlinkSync(join(pkg, "bin", "claude.js"), join(bin, "claude"));
    }
    if (scenario.pathFiles?.packageJson !== undefined) writeFileSync(join(pkg, "package.json"), scenario.pathFiles.packageJson);
    process.env.PATH = `${join(work, "empty")}::${bin}`;
  }

  const calls: unknown[] = [];
  const runCommandImpl = (spec: { executable: string; args: string[]; cwd: string; timeoutMs?: number }) => {
    calls.push({ executable: spec.executable, args: spec.args, cwd: spec.cwd, timeoutMs: spec.timeoutMs ?? null });
    const rule = scenario.rules.find((item) => matches(item, spec.executable, spec.args));
    return { child: null, result: Promise.resolve(rule ? rule.result : scenario.fallback), cancel: () => undefined };
  };
  const options: Record<string, unknown> = { cwd: join(root, "project"), runCommandImpl };
  if (settingsPath !== undefined) options.settingsPath = settingsPath;
  if (metadataPaths !== undefined) options.metadataPaths = metadataPaths;
  if (scenario.configuredPath !== undefined) options.configuredPath = fill(scenario.configuredPath);
  if (scenario.timeoutMs !== undefined) options.timeoutMs = scenario.timeoutMs;
  let output: unknown = null;
  let error: string | null = null;
  try {
    output = await discovery.discoverClaudeCodeCapabilities(options);
  } catch (caught) {
    error = (caught as Error).message;
  }
  const result = output as { models: unknown[] } | null;
  const providerModels = result ? discovery.claudeCodeModelsToProviderModels(result.models) : [];
  const lookups: unknown[] = [];
  if (result) {
    const ids = new Set<string>(["opus", "sonnet", "haiku", "fable", "OPUS", "claude-opus-4-6", "claude-opus-5-5", "custom-model", "missing"]);
    for (const model of providerModels as { modelId: string; canonicalId?: string }[]) {
      ids.add(model.modelId);
      if (model.canonicalId) ids.add(model.canonicalId);
    }
    for (const id of ids)
      lookups.push({
        id,
        found: discovery.findClaudeModel(id, providerModels)?.modelId ?? null,
        defaultEffort: discovery.getClaudeModelDefaultEffort(id, providerModels),
        supports: ["low", "medium", "high", "xhigh", "max", "ultra", ""].map((effort) =>
          discovery.modelSupportsClaudeEffort(id, effort, providerModels),
        ),
      });
  }
  return mask({ scenario, calls, output, error, providerModels, lookups });
}

// ── The reference's scenarios ────────────────────────────────────────────────────────────
const loggedIn = (extra: Result = {}) => ok(JSON.stringify({ loggedIn: true, ...extra }));
const wrappedEffortHelp = [
  "  --effort <level>                      Effort level for the current session",
  "                                        (low, medium, high, xhigh, max)",
  "  --output-format <format>              Output (text, json, stream-json)",
].join("\n");
const effortScenario = (name: string, rawModels: unknown[], extra: Partial<Scenario> = {}, help = wrappedEffortHelp): Scenario => ({
  name,
  rules: [
    { args: ["auth"], result: ok('{"loggedIn":true,"apiProvider":"anthropic"}') },
    { args: ["--help"], result: ok(help) },
    { args: ["model", "list"], result: ok(JSON.stringify(rawModels)) },
  ],
  fallback: exit1(),
  settings: null,
  metadata: [],
  ...extra,
});
const scenarios: Scenario[] = [
  {
    name: "auth info parsed from claude auth status output",
    rules: [
      { exe: "where.exe", result: ok("claude\n") },
      { args: ["auth"], result: loggedIn({ authMethod: "firstParty", apiProvider: "anthropic", subscriptionType: "pro" }) },
    ],
    fallback: ok(""),
    settings: null,
    metadata: [],
  },
  {
    name: "model list --json as array of model objects",
    rules: [
      { args: ["auth"], result: loggedIn() },
      { args: ["--help"], result: ok("Commands:\n  model list --json") },
      { args: ["model", "--help"], result: ok("model list --json") },
      {
        args: ["model", "list", "--json"],
        result: ok(JSON.stringify([{ value: "claude-3-5-sonnet-custom", label: "Discovered Sonnet", family: "sonnet", canonicalId: "canonical-custom-sonnet", effortLevels: ["low", "medium"], defaultEffort: "low" }])),
      },
    ],
    fallback: ok(""),
    settings: null,
    metadata: [],
  },
  {
    name: "model list --json returning an object with a models key",
    rules: [
      { args: ["auth"], result: loggedIn() },
      { args: ["--help"], result: ok("Commands:\n  model list --json") },
      { args: ["model", "--help"], result: ok("model list --json") },
      {
        args: ["model", "list", "--json"],
        result: ok(JSON.stringify({ models: [{ value: "claude-3-5-sonnet-custom-2", label: "Discovered Sonnet 2", family: "sonnet", canonicalId: "canonical-custom-sonnet-2", effortLevels: ["low", "medium"], defaultEffort: "medium" }] })),
      },
    ],
    fallback: ok(""),
    settings: null,
    metadata: [],
  },
  {
    name: "model list --json returning plain string model ids",
    rules: [
      { args: ["auth"], result: loggedIn() },
      { args: ["--help"], result: ok("Commands:\n  model list --json") },
      { args: ["model", "--help"], result: ok("model list --json") },
      { args: ["model", "list", "--json"], result: ok(JSON.stringify(["claude-3-5-sonnet-custom-3"])) },
    ],
    fallback: ok(""),
    settings: null,
    metadata: [],
  },
  effortScenario(
    "CLI effort truth and settings default without overriding per-model metadata",
    [{ value: "claude-sonnet-5", family: "sonnet" }, { value: "haiku", family: "haiku", effortLevels: ["low", "ultra"], defaultEffort: "ultra" }],
    { settings: JSON.stringify({ effortLevel: "xhigh" }) },
    "  --effort <level>  Set effort (low, medium, high, xhigh, max)",
  ),
  {
    name: "versioned Claude Code ids become clear labels",
    rules: [
      { args: ["auth"], result: loggedIn() },
      { args: ["model", "list", "--json"], result: ok(JSON.stringify(["claude-opus-4-8", "claude-sonnet-4-6", "claude-haiku-4-5"])) },
    ],
    fallback: exit1(),
    settings: null,
    metadata: [],
  },
  {
    name: "aliases are version unknown when Claude Code exposes no version",
    rules: [
      { args: ["auth"], result: loggedIn() },
      { args: ["model", "list", "--json"], result: ok(JSON.stringify(["opus", "sonnet", "haiku"])) },
    ],
    fallback: exit1(),
    settings: null,
    metadata: [],
  },
  {
    name: "alias-only command output resolved with installed package metadata",
    rules: [
      { args: ["auth"], result: loggedIn() },
      { args: ["model", "list", "--json"], result: ok(JSON.stringify(["opus", "sonnet", "haiku"])) },
    ],
    fallback: exit1(),
    settings: null,
    metadata: [["claude-opus-4-6", "claude-opus-4-8", "claude-sonnet-4-5", "claude-sonnet-4-6", "claude-haiku-4-5"].join("\n")],
  },
  {
    name: "package metadata before fallback when command discovery is unavailable",
    rules: [{ args: ["auth"], result: loggedIn() }],
    fallback: exit1(),
    settings: null,
    metadata: ["claude-opus-4-8\nclaude-sonnet-4-6\nclaude-haiku-4-5\n"],
  },
  {
    name: "major-only ids win over older versioned ids",
    rules: [{ args: ["auth"], result: loggedIn() }],
    fallback: exit1(),
    settings: null,
    metadata: [["claude-opus-4-8", "claude-sonnet-4-6", "claude-sonnet-5", "claude-haiku-4-5-20251001"].join("\n")],
  },
  {
    name: "a family from a major-only id alone",
    rules: [{ args: ["auth"], result: loggedIn() }],
    fallback: exit1(),
    settings: null,
    metadata: ["claude-sonnet-5\n"],
  },
  {
    name: "settings fallback with modelOverrides",
    rules: [
      { args: ["auth"], result: loggedIn() },
      { args: ["--help"], result: ok("no model json command here") },
    ],
    fallback: ok(""),
    settings: JSON.stringify({ modelOverrides: { "custom-override-model": { label: "Overridden Label", family: "opus", effortLevels: ["low", "high"], defaultEffort: "high" } } }),
    metadata: [],
  },
  {
    name: "settings availableModels allowlist with the settings model prepended",
    rules: [
      { args: ["auth"], result: loggedIn() },
      { args: ["--help"], result: ok("no model json command here") },
    ],
    fallback: ok(""),
    settings: JSON.stringify({ model: "claude-3-opus-custom", availableModels: ["opus", "sonnet"] }),
    metadata: [],
  },
  {
    name: "complete fallback when the CLI fails and there are no settings",
    rules: [],
    fallback: exit1(),
    layers: {},
    settings: undefined,
    metadata: [null],
  },
  {
    name: "direct probe succeeds when help has no matching pattern",
    rules: [
      { args: ["auth"], result: loggedIn() },
      { args: ["--help"], result: ok("Usage: claude [options]\n  --model <m>  Set model\n") },
      { args: ["model", "--help"], result: ok("Usage: claude model\n  list  List models\n") },
      {
        args: ["model", "list", "--json"],
        result: ok(JSON.stringify({ models: [
          { value: "claude-opus-4-8", label: "Claude Opus 4.8", family: "opus", effortLevels: ["low", "medium", "high", "xhigh", "max"], defaultEffort: "xhigh" },
          { value: "claude-sonnet-4-7", label: "Claude Sonnet 4.7", family: "sonnet", effortLevels: ["low", "medium", "high", "max"], defaultEffort: "high" },
        ] })),
      },
    ],
    fallback: exit1(),
    settings: null,
    metadata: [],
  },
  {
    name: "model objects use the name field when value and id are absent",
    rules: [
      { args: ["auth"], result: ok(JSON.stringify({ loggedIn: false })) },
      { args: ["--help"], result: ok("model list --json") },
      { args: ["model", "--help"], result: ok("model list --json") },
      { args: ["model", "list", "--json"], result: ok(JSON.stringify([{ name: "claude-sonnet-4-7", label: "Claude Sonnet 4.7", family: "sonnet" }])) },
    ],
    fallback: exit1(),
    settings: null,
    metadata: [],
  },
];
for (const id of ["claude-fable-5", "claude-fable-5-1", "claude-opus-4-7", "claude-opus-4-8", "claude-opus-5", "claude-opus-5-5", "claude-sonnet-5", "claude-sonnet-5-5", "claude-haiku-5-5", "claude-opus-4-6", "claude-sonnet-4-6"])
  scenarios.push(effortScenario(`exact supported efforts for ${id}`, [id]));
scenarios.push(
  effortScenario("never inherits newer alias capabilities", ["claude-opus-5-5", "claude-opus-4-6", "claude-haiku-4-5", "claude-sonnet-99-1", "sonnet"]),
  effortScenario("older CLIs intersect known levels", ["claude-opus-4-7"], {}, "  --effort <level> Set effort (low, medium, high)"),
  effortScenario("no effort flag means no levels", ["claude-opus-5-5"], {}, "Usage: claude"),
  effortScenario("explicit empty, fixed and single-level controls", [
    { id: "claude-opus-5-5", effortLevels: [] },
    { id: "claude-sonnet-5", effortLevels: ["high"], reasoningControl: { kind: "fixed", label: "Always High" } },
    { id: "custom-model", effortLevels: ["max"], defaultEffort: "max" },
  ]),
  effortScenario("package alias keeps explicit restrictions", [{ id: "opus", effortLevels: ["low", "max"], defaultEffort: "max" }], {
    metadata: ["claude-opus-4-6 claude-opus-5-5 claude-sonnet-5-5"],
  }),
  effortScenario("package alias honors an environment pin", ["opus"], {
    metadata: ["claude-opus-4-6 claude-opus-5-5 claude-sonnet-5-5"],
    env: { ANTHROPIC_DEFAULT_OPUS_MODEL: "claude-opus-4-6" },
  }),
  effortScenario("an unresolved alias has no levels", ["opus"]),
  effortScenario("settings defaults per model", ["claude-opus-5-5", "claude-sonnet-4-6"], {
    settings: JSON.stringify({ effortLevel: "high", modelSettings: { "claude-opus-5-5": { effortLevel: "max" } } }),
  }),
  effortScenario("settings effort cap", ["claude-opus-5-5"], { settings: JSON.stringify({ effortLevel: "max", maxEffortLevel: "high" }) }),
  effortScenario("native canonical ids beat the latest package alias", [{ id: "opus", canonicalId: "claude-opus-4-6" }], { metadata: ["claude-opus-5-5"] }),
);

// ── Random scenarios ─────────────────────────────────────────────────────────────────────
const HELPS = [
  wrappedEffortHelp,
  wrappedEffortHelp.replaceAll("\n", "\r\n"),
  "  --effort <level>  Set effort (low, medium, high)",
  "  --effort <level> Set effort\n  --format <value> (text, json)",
  "Usage: claude",
  "Commands:\n  model list --json\n  models list --json",
  "  --permission-mode <mode>  Mode (choices: \"acceptEdits\", \"auto\", \"bypassPermissions\", \"default\", \"dontAsk\", \"plan\")\n  --permission-prompts <t>  host or none\n  --input-format <f>  text\n  --effort <level>  (low, medium, high, max)",
  "  --permission-mode <mode>  Mode\n      (choices: \"acceptEdits\", \"manual\",\n      \"plan\")\n  --input-format <format>  x\n  --permission-prompt-tool <tool>  y",
  "\t--EFFORT <Level>  (Low, medium, x-high, max_2, 9)",
  "",
];
const MODEL_ENTRIES: unknown[] = [
  "opus",
  "sonnet",
  "haiku",
  "fable",
  "claude-opus-4-8",
  "claude-sonnet-4-6",
  "claude-sonnet-5",
  "claude-haiku-4-5-20251001",
  "claude-fable-5-1",
  "custom-model",
  "Opus",
  "",
  42,
  null,
  { id: "claude-opus-5-5", effortLevels: ["low", "max", "low", " "] },
  { value: "x-sonnet", label: "sonnet 4.6", family: "sonnet" },
  { model: "claude-haiku-5-5", displayName: "Claude haiku 5.5" },
  { modelId: "opus", discovery_kind: "aliases", effort_levels: ["high"] },
  { name: "claude-opus-4-6", label: "Claude Opus", supported_efforts: [] },
  { id: "claude-sonnet-5-5", reasoningControl: { kind: "unsupported" } },
  { id: "claude-sonnet-4-6", reasoningControl: { kind: "unknown" }, effortLevels: ["low"] },
  { id: "claude-opus-4-7", effortLevels: "high" },
  { id: "sonnet", canonical_id: "claude-sonnet-4-5", default_effort: "max", effortLevels: ["max", "low"] },
  { value: "", id: "claude-opus-4-8" },
  { id: "Mystery Model", description: "desc" },
];
const METADATA_TEXT = [
  "claude-opus-4-6 claude-opus-4-8 claude-sonnet-4-6 claude-haiku-4-5",
  "xclaude-opus-4-8 claude-opus-4-10 claude-opus-4-9 claude-sonnet-5",
  "claude-fable-5\0claude-fable-5-1\nclaude-haiku-4-5-20251001",
  "nothing here",
  "claude-sonnet-123-4 claude-opus-4-777",
  "é😀claude-haiku-5-5é",
];
const SETTINGS: unknown[] = [
  {},
  { model: "claude-opus-4-8" },
  { model: "  sonnet " },
  { defaultModel: "custom-default" },
  { effortLevel: "xhigh" },
  { effort_level: "low" },
  { availableModels: ["opus", "claude-sonnet-4-6"] },
  { available_models: ["Haiku"], model: "opus" },
  { availableModels: ["nothing-matches"] },
  { modelOverrides: { "claude-opus-5-5": { effortLevels: ["low", "high"], defaultEffort: "high" }, "plain-override": "x" } },
  { model_overrides: { sonnet: {} } },
  { maxEffortLevel: "medium" },
  { maxEffortLevel: "bogus", effortLevel: "max" },
  { env: { ANTHROPIC_DEFAULT_SONNET_MODEL: "claude-sonnet-4-6" } },
  { env: { CLAUDE_CODE_USE_BEDROCK: "1" } },
  { modelSettings: { "claude-opus-4-8": { effortLevel: "low" }, opus: { effortLevel: "max" } } },
];
const settingsText = () => {
  if (chance(0.1)) return pick(random, ["{bad", "[]", "null", ""]);
  const merged = Object.assign({}, ...Array.from({ length: int(random, 1, 3) }, () => pick(random, SETTINGS)));
  return JSON.stringify(merged);
};
const AUTHS = [
  () => loggedIn({ authMethod: "claude.ai", apiProvider: "anthropic", subscriptionType: "max" }),
  () => loggedIn({ apiProvider: "bedrock" }),
  () => ok(JSON.stringify({ loggedIn: false })),
  () => ok("not json"),
  () => commandResult({ exitCode: 1, stdout: JSON.stringify({ loggedIn: true }) }),
  () => commandResult({ status: "spawn_error", exitCode: null, userMessage: "Command not found." }),
  () => commandResult({ status: "timeout", exitCode: null, userMessage: "Timed out." }),
  () => ok(JSON.stringify({ loggedIn: "true", authMethod: "  ", subscriptionType: 3 })),
];
for (let index = 0; index < 260; index++) {
  const rules: Rule[] = [];
  if (chance(0.3)) rules.push({ exe: "where.exe", result: chance(0.5) ? ok(pick(random, ["claude\n", "\n  \n", "C:\\bin\\claude.exe\r\nclaude"])) : fail() });
  rules.push({ args: ["auth"], result: pick(random, AUTHS)() });
  if (chance(0.85)) rules.push({ args: ["--help"], result: chance(0.9) ? ok(pick(random, HELPS)) : fail() });
  for (const probe of [["model", "list", "--json"], ["models", "--json"], ["models", "list", "--json"], ["model", "--help"]]) {
    if (!chance(0.35)) continue;
    const entries = Array.from({ length: int(random, 0, 4) }, () => pick(random, MODEL_ENTRIES));
    const shape = random();
    const stdout =
      probe[1] === "--help"
        ? pick(random, ["models list --json", "model list --json", "nothing"])
        : shape < 0.5
          ? JSON.stringify(entries)
          : shape < 0.7
            ? JSON.stringify({ models: entries })
            : shape < 0.85
              ? JSON.stringify({ data: entries })
              : pick(random, ["{bad", "{}", '"x"']);
    rules.push({ args: probe, result: chance(0.85) ? ok(stdout) : fail() });
  }
  const scenario: Scenario = { name: `random ${index}`, rules, fallback: pick(random, [exit1(), ok(""), fail()]) };
  const settingsRoll = random();
  if (settingsRoll < 0.3) scenario.settings = null;
  else if (settingsRoll < 0.65) scenario.settings = settingsText();
  else {
    scenario.layers = {};
    if (chance(0.6)) scenario.layers.user = settingsText();
    if (chance(0.5)) scenario.layers.project = settingsText();
    if (chance(0.4)) scenario.layers.local = settingsText();
  }
  if (chance(0.85)) scenario.metadata = Array.from({ length: int(random, 0, 2) }, () => (chance(0.85) ? pick(random, METADATA_TEXT) : null));
  else scenario.pathFiles = { ...(chance(0.7) ? { claude: pick(random, METADATA_TEXT) } : {}), ...(chance(0.6) ? { packageJson: pick(random, METADATA_TEXT) } : {}) };
  if (chance(0.3)) {
    scenario.env = {};
    for (const key of ENV_KEYS.slice(0, 6)) if (chance(0.25)) scenario.env[key] = key.startsWith("CLAUDE_CODE") ? pick(random, ["1", "0"]) : pick(random, ["claude-opus-4-6", "claude-sonnet-5", " "]);
  }
  if (chance(0.08)) scenario.configuredPath = pick(random, ["claude-custom", "<root>/missing/claude", "  "]);
  if (chance(0.05)) scenario.env = { ...(scenario.env ?? {}), CLAUDE_EXECUTABLE: pick(random, ["claude-env", "<root>/missing-executable"]) };
  if (chance(0.1)) scenario.timeoutMs = pick(random, [2500, 15000]);
  scenarios.push(scenario);
}

const runs: unknown[] = [];
for (const scenario of scenarios) runs.push(await run(scenario));

// ── Text parsers ─────────────────────────────────────────────────────────────────────────
const auths: unknown[] = [];
for (const text of [
  JSON.stringify({ loggedIn: true, authMethod: "firstParty", apiProvider: "anthropic", subscriptionType: "pro", extraField: "ignored" }),
  JSON.stringify({ loggedIn: false, extraField: 123 }),
  "{bad json",
  "plain string",
  '"valid json string but not object"',
  "42",
  "[]",
  "null",
  "  {\"loggedIn\": true, \"authMethod\": \"  oauth  \"}\n",
  '{"loggedIn": 1, "apiProvider": ""}',
  "",
])
  auths.push({ text, result: discovery.parseClaudeAuthStatus(text) });

const HELP_LINES = [
  "Usage: claude [options]",
  "  --effort <level>  Effort level (low, medium, high, xhigh, max)",
  "                    (low, medium)",
  "  --effort-x <level>  (low)",
  "  --effortless  (high)",
  "--effort",
  "  --permission-mode <mode>  (choices: \"default\", \"plan\")",
  "      \"acceptEdits\", \"dontAsk\")",
  "  --permission-mode <m> Mode",
  "  --input-format <format>",
  "  --permission-prompts <x>",
  "  --permission-prompt-tool <tool>",
  "  -p, --print",
  "",
  "  (Medium, high)",
  "\t--effort\t(low , , max)",
  "  --EFFORT () (low)",
  "  --permission-mode (choices: plan)",
  "x --effort (low)",
];
const helps: unknown[] = [];
for (let index = 0; index < 500; index++) {
  const text = Array.from({ length: int(random, 1, 6) }, () => pick(random, HELP_LINES)).join(pick(random, ["\n", "\r\n", "\n", "\u2028", "\r"]));
  helps.push({
    text,
    effort: discovery.parseClaudeEffortLevelsFromHelp(text),
    modes: discovery.parseClaudePermissionModesFromHelp(text),
    host: discovery.claudeHelpSupportsHostApprovals(text),
  });
}

writeGolden("core", "claude_code_discovery.json", { runtime: runtimeInfo(), now: NOW, runs, auths, helps });

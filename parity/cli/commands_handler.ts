/**
 * Goldens for `commands/handler.ts`: every slash command and alias, with no argument, each
 * valid argument, invalid and extra arguments, odd spacing and case, unicode, very long input,
 * unknown commands and near misses, each run against a set of generated command contexts
 * (every mode, several providers, models, reasoning levels and policies, with and without
 * model capabilities, writable roots of many shapes, route and project-instruction reports).
 *
 * `golden/cli/commands_handler.json` holds the contexts, the inputs, a table of distinct
 * results, and for every input the index of its result under each context (-1 for null).
 * `golden/cli/commands_render_counts.json` holds `/debug renders` after components were
 * counted, with the counts the reference recorded.
 *
 * `/reasoning` with a value is left out: since the redesign the command only reads the value,
 * and Ubume decides which values a model takes (tests in `commands_handler.rs`).
 *
 * Run: bun parity/cli/commands_handler.ts
 */
import { int, isolate, load, oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const root = isolate();
const { handleCommand, formatWritableRoots } = await load("src/commands/handler.ts");
const runtimeConfig = await load("src/config/runtimeConfig.ts");
const capabilities = await load("src/core/models/codexModelCapabilities.ts");
const renderDebug = await load("src/core/perf/renderDebug.ts");

const { normalizeRuntimeConfig, resolveRuntimeConfig } = runtimeConfig;
const random = rng(2026_1216);

// ─── Contexts ──────────────────────────────────────────────────────────────────

const levels = (...ids: string[]) => ids.map((reasoningEffort) => ({ reasoningEffort, description: reasoningEffort }));

const DYNAMIC = capabilities.normalizeCodexModelListResponses(
  [
    {
      data: [
        {
          id: "dynamic-four",
          model: "dynamic-four",
          displayName: "Dynamic Four",
          hidden: false,
          isDefault: true,
          defaultReasoningEffort: "medium",
          supportedReasoningEfforts: levels("low", "medium", "high", "xhigh"),
        },
        {
          id: "dynamic-two",
          model: "dynamic-two",
          displayName: "Dynamic Two",
          hidden: false,
          isDefault: false,
          defaultReasoningEffort: "medium",
          supportedReasoningEfforts: levels("medium", "high"),
        },
      ],
    },
  ],
  { discoveredAt: 1_765_000_000_000, executable: "/opt/codex" },
);

const ULTRA = capabilities.normalizeCodexModelListResponses(
  [
    {
      data: [
        { id: "gpt-5.6-sol", model: "gpt-5.6-sol", supportedReasoningEfforts: levels("low", "medium", "high", "xhigh", "max", "ultra") },
        { id: "gpt-5.5", model: "gpt-5.5", supportedReasoningEfforts: ["low", "medium", "high", "xhigh"] },
      ],
    },
  ],
  { discoveredAt: 1_765_000_000_001, executable: null },
);

/** Hidden models, an id differing from the model name, no levels, empty levels and case. */
const MIXED = capabilities.normalizeCodexModelListResponses(
  [
    {
      data: [
        { id: "alias-id", model: "Native-Model", hidden: false, supported_reasoning_efforts: levels("low", "Extra High", "xhigh") },
        { id: "hidden-model", model: "hidden-model", hidden: true, supportedReasoningEfforts: levels("low") },
        { id: "gpt-5.4", model: "gpt-5.4", hidden: false },
        { id: "GPT-5.4-MINI", model: "gpt-5.4-mini", hidden: false, supportedReasoningEfforts: [] },
        { id: "日本モデル", model: "日本モデル", supportedReasoningEfforts: levels("ΣΑΣ", "medium") },
        { model: "only-model", supportedReasoningEfforts: levels("minimal", "none") },
      ],
    },
  ],
  { discoveredAt: 1_765_000_000_002, executable: "C:\\Tools\\codex.exe" },
);

const FALLBACK = capabilities.createFallbackModelCapabilities("discovery failed", { discoveredAt: 1_765_000_000_003 });
const CAPABILITIES = [undefined, null, DYNAMIC, ULTRA, MIXED, FALLBACK];

const MODES = ["suggest", "auto-edit", "full-auto"];
const PROVIDERS = ["codex-subprocess", "anthropic", "openai-native", "local"];
const MODELS = ["gpt-5.4", "dynamic-two", "Dynamic-Four", "gpt-5.6-sol", "gpt-5.5", "native-model", "alias-id", "GPT-5.4-MINI", "hidden-model", "日本モデル", "only-model", "unknown-model", "gpt-5.4 spaced"];
const REASONING = ["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "extra-high", "custom_level two", "σας"];
const APPROVALS = ["inherit", "untrusted", "on-request", "never"];
const SANDBOXES = ["inherit", "read-only", "workspace-write", "danger-full-access"];
const NETWORK = ["inherit", "enabled", "disabled"];
const TIERS = ["flex", "fast"];
const PERSONALITIES = ["none", "friendly", "pragmatic"];
const ROOT_SETS = [
  [],
  ["/repo"],
  ["C:\\Extra\\", "/tmp/x y"],
  ["/日本/パス", "/emoji😀/dir", "/tab\tdir"],
  ["\\\\server\\share\\x", "relative/dir", "./x", ".."],
  Array.from({ length: 12 }, (_, index) => `/roots/r${index}`),
];
const WORKSPACES = [
  { root: "C:\\Workspace", summaryMessage: ["Active workspace:", "  C:\\Workspace", "", "Launch mode: installed ubume"].join("\n") },
  { root: "/Users/test/project", summaryMessage: ["Active workspace:", "  /Users/test/project", "", "Launch mode: dev/repo launch"].join("\n") },
  { root: "/home/u/日本 プロジェクト", summaryMessage: "Active workspace:\n  /home/u/日本 プロジェクト" },
  { root: "/", summaryMessage: "" },
  { root: "", summaryMessage: "  \n" },
];
const ROUTE_MESSAGES = [
  undefined,
  "",
  ["Route status:", "  Active chat route: Google / gemini-3.5-flash", "  Backend kind: antigravity-cli-auth"].join("\n"),
  ["Route status:", "  Workspace default: Anthropic", "  Active chat route: OpenAI / gpt-5.4", "  Anthropic in-Ubume routing: not configured yet"].join("\n"),
];
const INSTRUCTIONS = [
  undefined,
  null,
  { status: "loaded", instructions: { path: "C:\\Workspace\\AGENTS.md", content: "Be brief." } },
  { status: "missing" },
  { status: "error", path: "/repo/AGENTS.md", message: "EACCES: permission denied, open '/repo/AGENTS.md'" },
];
const TOKENS = [undefined, 0, 1200, 999, 1_234_567, 12.5, 987_654_321_012];
const LABELS = ["Built-in defaults", "User config", "Project config (/repo/.codex/config.toml)", "Profile work", "CLI override", "日本"];
const FIELDS = [
  "provider", "model", "reasoningLevel", "mode", "planMode", "antigravityCommandPath", "codexCommandPath",
  "policy.approvalPolicy", "policy.sandboxMode", "policy.networkAccess", "policy.writableRoots", "policy.serviceTier",
  "policy.personality",
];

function randomRuntime(overrides: Record<string, unknown> = {}) {
  const partial: Record<string, unknown> = {
    provider: pick(random, PROVIDERS),
    model: pick(random, MODELS),
    mode: pick(random, MODES),
    planMode: random() < 0.3,
    reasoningLevel: pick(random, REASONING),
    ...overrides,
    policy: {
      approvalPolicy: pick(random, APPROVALS),
      sandboxMode: pick(random, SANDBOXES),
      networkAccess: pick(random, NETWORK),
      writableRoots: pick(random, ROOT_SETS),
      serviceTier: pick(random, TIERS),
      personality: pick(random, PERSONALITIES),
    },
  };
  if (random() < 0.3) partial.codexCommandPath = pick(random, ["/opt/codex", "C:\\Tools\\codex.exe"]);
  if (random() < 0.2) partial.antigravityCommandPath = "/opt/antigravity";
  if (overrides.policy) partial.policy = { ...(partial.policy as object), ...(overrides.policy as object) };
  return normalizeRuntimeConfig(partial);
}

/** A model of `capabilities` in a random case, so lookups that ignore case are exercised. */
function modelOf(capabilities: { models: { model: string; id: string }[] } | null | undefined): string {
  if (!capabilities) return pick(random, MODELS);
  const found = pick(random, capabilities.models);
  const name = random() < 0.5 ? found.model : found.id;
  const roll = random();
  return roll < 0.2 ? name.toUpperCase() : roll < 0.4 ? name.toLowerCase() : name;
}

function randomConfig(runtime: unknown) {
  const layers = [
    { label: "Built-in defaults", status: "loaded" },
    pick(random, [
      { label: "User config", status: "missing", path: "C:\\Users\\Test\\.codex\\config.toml" },
      { label: "User config", status: "loaded", path: "/home/u/.codex/config.toml" },
      { label: "User config", status: "error", path: "/home/u/.codex/config.toml", reason: "TOML parse error at line 3" },
    ]),
  ];
  if (random() < 0.6) {
    layers.push(pick(random, [
      { label: "Project config", status: "blocked", path: "/repo/.codex/config.toml", reason: "project is not trusted" },
      { label: "Project config", status: "loaded", path: "/repo/日本/.codex/config.toml" },
      { label: "Project config", status: "missing", reason: "no project config" },
    ]));
  }
  const fieldSources: Record<string, string> = {};
  for (const field of FIELDS) fieldSources[field] = pick(random, LABELS);
  const profile = pick(random, [null, "work", "日本"]);
  return {
    runtime,
    diagnostics: {
      projectRoot: pick(random, ["C:\\Workspace", "/repo", "/home/u/日本 プロジェクト"]),
      projectTrusted: random() < 0.5,
      selectedProfile: profile,
      selectedProfileSource: profile ? pick(random, [null, "User config", "CLI override"]) : null,
      cliOverrides: pick(random, [[], ["model=gpt-5.4"], ["model=gpt-5.4", "policy.sandboxMode=\"read-only\""]]),
      layers,
      ignoredEntries: pick(random, [[], ["Ignored unknown key profiles.work.bogus"], ["a", "b — ünïcode"]]),
      fieldSources,
    },
  };
}

const BASE_RUNTIME = normalizeRuntimeConfig({ provider: "codex-subprocess", model: "gpt-5.4", mode: "suggest", reasoningLevel: "high" });
const contexts: Record<string, unknown>[] = [
  {
    // The reference test's base context.
    config: {
      runtime: BASE_RUNTIME,
      diagnostics: {
        projectRoot: "C:\\Workspace",
        projectTrusted: false,
        selectedProfile: null,
        selectedProfileSource: null,
        cliOverrides: [],
        layers: [
          { label: "Built-in defaults", status: "loaded" },
          { label: "User config", status: "missing", path: "C:\\Users\\Test\\.codex\\config.toml" },
        ],
        ignoredEntries: [],
        fieldSources: Object.fromEntries(FIELDS.map((field) => [field, "Built-in defaults"])),
      },
    },
    runtime: BASE_RUNTIME,
    resolvedRuntime: resolveRuntimeConfig(BASE_RUNTIME),
    settings: { workspaceDisplayMode: "dir", terminalTitleMode: "dir", showBusyLoader: true },
    workspace: WORKSPACES[0],
    tokensUsed: 1200,
  },
];

for (let index = 0; index < 35; index += 1) {
  const capabilitiesHere = CAPABILITIES[index % CAPABILITIES.length];
  // Half the contexts run a model of their own capabilities; every mode, plan state and
  // reasoning level appears.
  const runtime = randomRuntime({
    model: index % 2 === 0 ? modelOf(capabilitiesHere) : pick(random, MODELS),
    mode: MODES[index % MODES.length],
    planMode: index % 4 === 3,
    reasoningLevel: REASONING[index % REASONING.length],
    policy: { writableRoots: ROOT_SETS[index % ROOT_SETS.length] },
  });
  // Now and then the resolved runtime belongs to another configuration, as the reference
  // tests do when they override only `runtime`.
  const resolvedRuntime = resolveRuntimeConfig(random() < 0.2 ? randomRuntime() : runtime);
  const context: Record<string, unknown> = {
    config: randomConfig(random() < 0.7 ? runtime : randomRuntime()),
    runtime,
    resolvedRuntime,
    settings: {
      workspaceDisplayMode: pick(random, ["dir", "name", "simple"]),
      terminalTitleMode: pick(random, ["dir", "name", "simple"]),
      showBusyLoader: random() < 0.5,
    },
    workspace: pick(random, WORKSPACES),
  };
  const optional: [string, unknown][] = [
    ["tokensUsed", pick(random, TOKENS)],
    ["modelCapabilities", capabilitiesHere],
    ["routeStatusMessage", pick(random, ROUTE_MESSAGES)],
    ["activeRouteProviderLabel", pick(random, [undefined, "OpenAI", "Google"])],
    ["projectInstructions", pick(random, INSTRUCTIONS)],
  ];
  for (const [key, value] of optional) {
    if (value !== undefined) context[key] = value;
  }
  contexts.push(context);
}

// ─── Inputs ────────────────────────────────────────────────────────────────────

const COMMANDS = [
  "exit", "quit", "clear", "resume", "queue", "transcript", "diff", "rewind", "send-now", "login", "logout", "copy",
  "paste-image", "providers", "provider", "route", "model", "models", "mode", "reasoning", "plan", "setting", "settings",
  "preferences", "theme", "themes", "workspace", "config", "auth", "status", "permissions", "runtime", "verbose", "debug",
  "diagnose", "help", "update", "usage",
];

const NEAR_MISSES = [
  "helpp", "hel", "exitt", "quitt", "setings", "settingss", "modelss", "mod", "modes", "send_now", "sendnow", "paste_image",
  "pasteimage", "permission", "runtimes", "themez", "provders", "diagnostics", "updates", "usages", "reasoning-level",
  "__proto__", "constructor", "toString", "hasOwnProperty", "valueOf", "isPrototypeOf", "prototype", "length", "0", "-",
  "/", "//", "?", "módel", "ΜΟΝΤΕΛΟ", "日本語", "😀", "İ", "mode\u0301", "he\u200blp", "help\u180e",
];

const ARGS: Record<string, string[]> = {
  model: [
    "gpt-5.5", "gpt-5.4", "gpt-5.4-mini", "gpt-5.3-codex", "gpt-5.2", "GPT-5.4", "dynamic-two", "dynamic-four", "Dynamic-Two",
    "hidden-model", "gpt-5.6-sol", "Native-Model", "native-model", "alias-id", "GPT-5.4-MINI", "only-model", "日本モデル",
    "not-a-real-model", "gpt-5.4 extra", "gpt 5.4",
  ],
  mode: [
    "suggest", "auto-edit", "full-auto", "default", "ask", "add", "auto", "plan", "PLAN", "Plan", "Auto-Edit", "FULL-AUTO",
    "DEFAULT", "bogus", "auto edit", "as\u212a", "full-auto now", "plan now", "SUGGEST", "İ",
  ],
  reasoning: [
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "extra high", "Extra High", "EXTRA HIGH",
    "extra-high", "XHIGH", "Medium", "bogus", "custom_level", "ΣΑΣ", "σας", "extra high now",
  ],
  plan: ["on", "off", "status", "ON", "Off", "STATUS", "maybe", "on now", "enabled"],
  setting: [
    "workspace", "workspace-display", "directory", "WORKSPACE", "Directory", "workspace dir", "workspace name",
    "workspace simple", "workspace normal", "workspace NORMAL", "workspace compact", "workspace-display name",
    "workspace-display normal", "directory normal", "directory compact", "directory Simple", "terminal-title", "terminal",
    "TERMINAL", "terminal-title dir", "terminal name", "terminal-title normal", "terminal-title compact", "terminal SIMPLE",
    "busy-loader", "BUSY-LOADER", "busy-loader true", "busy-loader false", "busy-loader TRUE", "busy-loader maybe",
    "busy-loader true false", "theme", "workspace dir extra", "workspacex", "terminal-titles", "busy-loaders true", "dir",
  ],
  theme: ["dark", "purple", "mono", "black", "nordic", "dracula", "gruvbox", "ocean", "custom", "MONO", "Dark", "unknown-theme-xyz", "dark extra"],
  workspace: [
    "relaunch", "RELAUNCH", "relaunch C:\\Next Workspace", "RELAUNCH /tmp/x", "Relaunch ./日本 フォルダ", "relaunch .",
    "relaunch 😀/a b c", "frobnicate", "status", "relaunchx /tmp",
  ],
  config: ["status", "STATUS", "trust", "TRUST", "trust status", "trust on", "trust off", "TRUST ON", "Trust Off", "trust maybe", "trust on now", "bogus"],
  auth: ["status", "STATUS", "Status", "chatgpt-login-goal", "api-key-first", "runner-managed", "Api-Key-First", "bogus", "status now"],
  debug: ["renders", "RENDERS", "Renders", "other", "renders now"],
  diagnose: ["github", "providers", "GITHUB", "Providers", "other", "github extra", "provider"],
  update: ["check", "status", "STATUS", "Check", "check now", "bogus", "日本"],
};

const POLICY_ARGS = [
  "status", "STATUS",
  "approval-policy", "approval-policy status", "approval-policy inherit", "approval-policy untrusted",
  "approval-policy on-request", "approval-policy never", "approval-policy NEVER", "approval-policy On-Request",
  "approval-policy maybe", "approval-policy never again", "APPROVAL-POLICY never", "Approval-Policy Status",
  "sandbox", "sandbox status", "sandbox inherit", "sandbox read-only", "sandbox workspace-write",
  "sandbox danger-full-access", "sandbox READ-ONLY", "sandbox bogus",
  "network", "network status", "network inherit", "network on", "network off", "network ON", "network enabled",
  "network disabled", "network maybe", "NETWORK Off",
  "writable-roots", "writable-roots list", "writable-roots status", "writable-roots LIST", "writable-roots clear",
  "writable-roots CLEAR", "writable-roots add", "writable-roots remove", "writable-roots add .\\tmp",
  "writable-roots add /tmp/x y", "writable-roots ADD /Tmp/Case", "writable-roots remove .\\tmp",
  "writable-roots Remove /X", "writable-roots add 日本/パス", "writable-roots add 😀", "writable-roots addx /tmp",
  "writable-roots bogus", "WRITABLE-ROOTS add C:\\Mixed Case\\Path", "writable-roots remove C:\\Users\\İ",
  "service-tier", "service-tier status", "service-tier flex", "service-tier fast", "service-tier FAST", "service-tier slow",
  "personality", "personality status", "personality none", "personality friendly", "personality pragmatic",
  "personality Friendly", "personality rude",
  "frobnicate", "frobnicate now",
];
ARGS.permissions = POLICY_ARGS;
ARGS.runtime = POLICY_ARGS;
ARGS.settings = ARGS.setting;
ARGS.models = ["dynamic-two", "anything"];

const GENERIC_ARGS = ["now", "NOW please", "日本", "😀", "--force", "status", "a  b"];
const SPACES = [" ", "  ", "\t", "\n", "\r\n", "\u00a0", "\u3000", "\u2028", "\ufeff", "\u2003", " \t ", "\u180e", "\u200b", "\u000b", "\u000c", "\u1680", "\u202f", "\u205f"];

const inputs: string[] = [];
const seen = new Set<string>();
function add(input: string): void {
  if (!seen.has(input)) {
    seen.add(input);
    inputs.push(input);
  }
}

// Every command bare, in other cases, with generic extra arguments, and with each of its
// own arguments.
for (const command of COMMANDS) {
  add(`/${command}`);
  add(`/${command.toUpperCase()}`);
  add(`/${command[0]?.toUpperCase()}${command.slice(1)}`);
  add(`?${command}`);
  for (const arg of GENERIC_ARGS) add(`/${command} ${arg}`);
  for (const arg of ARGS[command] ?? []) {
    add(`/${command} ${arg}`);
    add(`/${command.toUpperCase()}   ${arg}  `);
  }
}

// Unknown commands and near misses.
for (const name of NEAR_MISSES) {
  add(`/${name}`);
  add(`/${name} status`);
  add(`?${name}`);
}

// Odd prefixes and plain text.
for (const text of [
  "", "/", "?", "/ ", "? ", "//help", "/ help", " /help", "\t/help", "?/help", "??x", "hello", "hello world", "!ls -la",
  "\\help", "/\u3000help\u3000", "/\nhelp\nnow", "?\tmodel\tnow", "? model", "?CLEAR now", "?日本", "/?", "?/", "/-",
  "/\u00a0", "/\ufeffhelp", "/help\ufeff", "?\ufeff", "/ /", "/ ?", "/help /help", "\u00a0/help", "\ufeff/help",
]) {
  add(text);
}

// Long input.
add(`/model ${"x".repeat(5000)}`);
add(`/${"a".repeat(10_000)}`);
add(`/workspace relaunch ${"/very/long/path".repeat(300)}`);
add(`/runtime writable-roots add ${"日本".repeat(1000)}`);
add(`?${"q".repeat(3000)} tail`);
add(`/mode ${"auto ".repeat(500)}`);
add(`/reasoning ${"extra high ".repeat(200)}`);
add(`/${"  ".repeat(500)}help${"\t".repeat(500)}`);

// Every command and argument with unusual spacing between and around the words.
const words: string[][] = [];
for (const command of COMMANDS) {
  for (const arg of (ARGS[command] ?? []).slice(0, 6)) words.push([command, ...arg.split(" ")]);
  words.push([command]);
}
for (const [index, parts] of words.entries()) {
  const space = SPACES[index % SPACES.length] as string;
  add(`/${space}${parts.join(space)}${space}`);
}

// Random combinations of every vocabulary.
const VOCABULARY = [
  ...COMMANDS, ...NEAR_MISSES, ...Object.values(ARGS).flat().flatMap((arg) => arg.split(" ")),
  "ON", "Off", "add", "remove", "list", "clear", "relaunch", "trust", "workspace", "terminal-title", "busy-loader",
  "ΣΑΣ", "ς", "ẞ", "ß", "\u212a", "İstanbul", "e\u0301", "👩‍💻", "🇯🇵", "\u202e", "\u0000", "\u001b[31m", "a/b\\c",
];
const PREFIXES = ["/", "/", "/", "/", "/", "?", " /", "", "//"];
for (let index = 0; index < 1600; index += 1) {
  const count = int(random, 0, 5);
  const parts: string[] = [];
  for (let part = 0; part < count; part += 1) {
    let word = pick(random, VOCABULARY);
    const caseRoll = random();
    if (caseRoll < 0.15) word = word.toUpperCase();
    else if (caseRoll < 0.25) word = word.toLowerCase();
    parts.push(word);
  }
  const gap = () => (random() < 0.7 ? " " : pick(random, SPACES).repeat(int(random, 1, 3)));
  const lead = random() < 0.2 ? gap() : "";
  const trail = random() < 0.2 ? gap() : "";
  add(`${pick(random, PREFIXES)}${lead}${parts.map((word, at) => (at === 0 ? word : `${gap()}${word}`)).join("")}${trail}`);
}

// ─── Results ───────────────────────────────────────────────────────────────────

const resultTable: unknown[] = [];
const resultIndex = new Map<string, number>();
function intern(result: unknown): number {
  if (result === null) return -1;
  const key = JSON.stringify(result);
  let found = resultIndex.get(key);
  if (found === undefined) {
    found = resultTable.length;
    resultTable.push(result);
    resultIndex.set(key, found);
  }
  return found;
}

const kept = inputs.filter((input) => !/^\s*[/?]\s*reasoning\s+\S/iu.test(input));
const results = kept.map((input) => contexts.map((context) => intern(handleCommand(input, context))));

// The action names, read from the reference's `CommandAction` union.
const handlerSource = await Bun.file(oracle("src/commands/handler.ts")).text();
const union = handlerSource.match(/type CommandAction =([^;]*);/)?.[1] ?? "";
const actions = [...union.matchAll(/"([a-z_]+)"/g)].map((match) => match[1]);

writeGolden("cli", "commands_handler.json", {
  runtime: runtimeInfo(),
  actions,
  contexts,
  inputs: kept,
  results: resultTable,
  cases: results,
  writableRoots: ROOT_SETS.concat([[""], ["", ""], ["  spaced  "], ["a\nb"]]).map((roots) => ({
    roots,
    text: formatWritableRoots(roots),
  })),
});

// ─── Render counts ─────────────────────────────────────────────────────────────

const COMPONENTS = ["App", "Timeline", "BottomComposer", "123", "0", "7", "日本", "a b", "", "render.x", "TopHeader", "Z"];
const renderEnv = { UBUME_RENDER_DEBUG: "1", UBUME_RENDER_DEBUG_FILE: `${root}/render-debug.jsonl` };
const scenarios: unknown[] = [];
for (let scenario = 0; scenario < 40; scenario += 1) {
  renderDebug.configureRenderDebug(scenario === 0 ? {} : renderEnv);
  const traces = scenario === 0 ? 0 : int(random, 0, 30);
  for (let trace = 0; trace < traces; trace += 1) renderDebug.traceRender(pick(random, COMPONENTS), "parity");
  renderDebug.traceEvent?.("terminal", "write", {});
  const counts = renderDebug.dumpRenderCounts();
  const messages = ["/debug renders", "/DEBUG Renders", "/debug  renders "].map((input) => ({
    input,
    result: handleCommand(input, contexts[0]),
  }));
  scenarios.push({ counts, messages });
}
renderDebug.configureRenderDebug({});

writeGolden("cli", "commands_render_counts.json", { runtime: runtimeInfo(), scenarios });

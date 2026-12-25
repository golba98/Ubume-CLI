/**
 * Goldens for `commands/diagnosticsFormat.ts`: the `/diagnose providers` report, the
 * `/diagnose github` table and the route diagnostics lines, over generated diagnostics that
 * include empty and partial records, every value type (with the falsy ones), and long, wide,
 * multi-line and emoji text.
 *
 * Where the GitHub table cuts an emoji in half, the reference keeps an unpaired surrogate,
 * which the terminal shows as U+FFFD; the golden records the text as the terminal shows it
 * (`toWellFormed`) and marks the case with `halfCut`.
 *
 * Run: bun parity/cli/commands_diagnostics_format.ts
 */
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

isolate();
const format = await load("src/commands/diagnosticsFormat.ts");
const random = rng(2026_1216_2);

const maybe = (chance: number) => random() < chance;

const TEXTS = [
  "codex", "", " ", "chatgpt", "Pro", "registry", "/usr/local/bin/gemini", "C:\\Tools\\codex.exe", "line one\nline two",
  "日本語の値", "emoji 😀 value", "e\u0301", "\t tabbed", "x".repeat(300), "null", "undefined", "0", "false",
];
const NUMBERS = [0, 1, -1, 1.5, 12, 128000, 1_234_567, 1e21, 1e-7, 2 ** 53, 0.1 + 0.2, -0];
function randomValue(): string | number | boolean | null {
  const roll = random();
  if (roll < 0.45) return pick(random, TEXTS);
  if (roll < 0.7) return pick(random, NUMBERS);
  if (roll < 0.85) return random() < 0.5;
  return null;
}

/** Replaces every entry of `record` by its JSON round trip. */
function roundTripInPlace(record: Record<string, unknown>): void {
  for (const key of Object.keys(record)) record[key] = roundTrip(record[key]);
}

/** The value as the golden stores it, so the reference sees exactly what the port reads (`-0` becomes `0`). */
function roundTrip<T>(value: T): T {
  return value === undefined ? value : JSON.parse(JSON.stringify(value));
}

function randomRecord(keys: readonly string[], chance: number): Record<string, string | number | boolean | null> {
  const record: Record<string, string | number | boolean | null> = {};
  for (const key of keys) {
    if (maybe(chance)) record[key] = randomValue();
  }
  return record;
}

// ─── /diagnose providers ───────────────────────────────────────────────────────

const PROVIDER_IDS = ["openai", "anthropic", "google", "codexa-native", "local", "mistral", "OPENAI", "", "constructor"];
const PROVIDER_FIELDS = [
  "resolvedCommand", "executablePath", "loggedIn", "authMethod", "subscriptionType", "apiProvider", "modelSource",
  "discoveredModelCount", "ResolvedCommand", "other",
];
const providers: unknown[] = [{ diags: {}, output: format.formatProviderDiagnostics({}) }];
for (let index = 0; index < 400; index += 1) {
  const diags: Record<string, unknown> = {};
  for (const id of PROVIDER_IDS) {
    if (maybe(0.5)) diags[id] = maybe(0.15) ? {} : randomRecord(PROVIDER_FIELDS, random());
  }
  roundTripInPlace(diags);
  providers.push({ diags, output: format.formatProviderDiagnostics(diags) });
}

// ─── /diagnose github ──────────────────────────────────────────────────────────

const PATHS = ["gh --version", "GH CLI", "Local git remote", "GitHub connector/MCP", "", "a".repeat(25), "x".repeat(20), "日本語パス", "emoji😀path", "tab\tpath"];
const EVIDENCE = [
  "", "gh 2.40.0", "git 2.43", "no user.name", "TUI cannot directly probe MCP", "a".repeat(29), "a".repeat(30), "a".repeat(31),
  "a".repeat(50), `${"a".repeat(29)}😀tail`, `${"a".repeat(28)}😀b`, `${"a".repeat(30)}😀`, "日".repeat(40), "line\nbreak",
  "\u0000control", "e\u0301".repeat(20), "👩‍💻".repeat(10),
];
const BLOCKERS = [null, "", "Configure git identity", "Run /diagnose through the agent for a full probe", "日本", "x".repeat(80)];
const FLOWS = ["Local Git + GH CLI", "Local Git + connector PR creation", "Connector-only", "Cannot publish yet", "flow", ""];
const REPOS = [
  null,
  { owner: "example", repo: "ubume", provider: "github", remoteUrl: "https://github.com/example/ubume" },
  { owner: "", repo: "", provider: "other", remoteUrl: "https://gitlab.com/x/y" },
  { owner: "日本", repo: "repo😀", provider: "github", remoteUrl: "git@github.com:日本/repo😀.git" },
];

function randomResult() {
  return {
    path: pick(random, PATHS),
    status: pick(random, ["PASS", "FAIL", "PARTIAL"]),
    evidence: pick(random, EVIDENCE),
    blocker: pick(random, BLOCKERS),
    recommendedUse: random() < 0.5,
  };
}

const github: unknown[] = [];
for (let index = 0; index < 300; index += 1) {
  const repo = pick(random, REPOS);
  const results = [randomResult(), randomResult(), randomResult(), randomResult()];
  const flow = pick(random, FLOWS);
  const raw: string = format.formatGithubDiagnostics(repo, ...results, flow);
  const output = raw.toWellFormed();
  github.push({ repo, results, flow, output, halfCut: output !== raw });
}

// ─── Route diagnostics ─────────────────────────────────────────────────────────

const LINES = ["Route status.", "  Google routing: Usable inside Ubume (antigravity-cli-auth)", "", "multi\nline", "日本 😀"];
const ROUTE_PROVIDERS = ["google", "local", "openai", "anthropic", "codexa-native", "Google", ""];
const ROUTE_FIELDS = [
  "resolvedCommand", "executablePath", "modelSource", "discoveredModelCount", "baseUrl", "selectedModel",
  "discoveredModels", "endpointCheckResult", "errorMessage", "contextLength", "contextSource", "contextConfidence",
  "contextRawField", "contextError", "other",
];
const routes: unknown[] = [];
for (let index = 0; index < 800; index += 1) {
  const line = pick(random, LINES);
  const providerId = pick(random, ROUTE_PROVIDERS);
  const diagnostics = roundTrip(maybe(0.15) ? undefined : randomRecord(ROUTE_FIELDS, random()));
  routes.push({ line, providerId, diagnostics, output: format.formatProviderRouteDiagnostics(line, providerId, diagnostics) });
}

writeGolden("cli", "commands_diagnostics_format.json", { runtime: runtimeInfo(), providers, github, routes });

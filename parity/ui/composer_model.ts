/**
 * Goldens for `composerModel.ts`, every exported function over a seeded corpus: footer label
 * fitting, the height geometry, the elapsed timer, the context meter, personas, slash-command
 * suggestion state, status lines, placeholders and the row measurement, with hostile drafts
 * (wide, combining, emoji, chips, control characters, CRLF) and numbers JSON cannot carry
 * (written as strings: "NaN", "Infinity", "-Infinity", "-0").
 */
import { isolate, oracle, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { alignedOffsets, assertWellFormed, int, pick, randomText } from "./input_model_corpus.ts";

isolate();
const model = await import(oracle("src/ui/chrome/composer/composerModel.ts"));
const layoutModule = await import(oracle("src/ui/layout.ts"));

const random = rng(0xc0_3905);
const chance = (p: number) => random() < p;

/** A number as JSON can hold it, or its JavaScript spelling. */
export function num(value: number): number | string {
  if (Number.isNaN(value)) return "NaN";
  if (value === Infinity) return "Infinity";
  if (value === -Infinity) return "-Infinity";
  if (Object.is(value, -0)) return "-0";
  return value;
}

const SPECIAL = [NaN, Infinity, -Infinity, -0, 0, -1, 0.5, 0.999, 1.5, 4.9, 5, 1e21, 2 ** 53];

// ── fitFooterRuntimeLabel ──────────────────────────────────────────────────────────────────
const LABELS = [
  "", "/", " / ", "a/b", "OpenAI Codex CLI / gpt-5.4 (High)", "Claude Code CLI / Sonnet 4.6 (Low)",
  "Local / fixture", "gpt-5.4", "gpt-5.4 (medium)", "  spaced  /  model  ", "a//b", "/model", "provider/",
  "開発👩🏽‍💻 provider".repeat(10) + " / model👩🏽‍💻".repeat(20), "雪 / 日本語のモデル (高)", "é / é",
  "Antigravity CLI / gemini-3-pro-preview (High)", "x".repeat(150) + " / " + "y".repeat(150),
  "　/　", "a‍/b", "🇯🇵 / 🇯🇵", "tab\t/\tmodel",
];
const fit: unknown[] = [];
for (const label of LABELS) {
  for (let width = 0; width <= 60; width++) fit.push({ label, width, out: model.fitFooterRuntimeLabel(label, width) });
  for (const width of [...SPECIAL, 100, 160, 300, 2.5, 7.9, 12.1]) {
    fit.push({ label, width: num(width), out: model.fitFooterRuntimeLabel(label, width) });
  }
}

// ── composerGeometry ───────────────────────────────────────────────────────────────────────
const geometry: unknown[] = [];
for (const rows of [...SPECIAL, ...Array.from({ length: 70 }, (_, i) => i), 2.7, 5.99, 11.5, 12.01]) {
  for (const aux of [0, 1, 2, 3]) {
    for (const status of [0, 1]) {
      geometry.push({ rows: num(rows), aux, status, out: model.composerGeometry(rows, aux, status) });
    }
  }
}

// ── formatElapsed ──────────────────────────────────────────────────────────────────────────
const elapsed: unknown[] = [];
for (const seconds of [...Array.from({ length: 200 }, (_, i) => i), 599, 600, 3599, 3600, 5999, 6000, 59999, 86400, ...SPECIAL, 1.25, 61.5, -61]) {
  elapsed.push({ seconds: num(seconds), out: model.formatElapsed(seconds) });
}

// ── getTokenBarDisplay ─────────────────────────────────────────────────────────────────────
const WINDOWS = [0, 1, 999, 1000, 1500, 32000, 64000, 99999, 100000, 128000, 200000, 400000, 999999, 1000000, 1048576, 2000000, 1e15];
const USED = [0, -0, 1, 5, 999, 1000, 1999, 2400, 10000, 12345.678, 0.0005, 32000, 64000, 199999, 200000, 400001, 1e9, -5, -12345.5, NaN, Infinity, -Infinity, 2 ** 53];
const specs: unknown[] = [
  { status: "unknown", contextWindow: null, maxOutputTokens: null, sourceUrl: "", verifiedAt: null, error: null },
  { status: "loading", contextWindow: null, maxOutputTokens: null, sourceUrl: "", verifiedAt: null, error: "x" },
];
for (const contextWindow of WINDOWS) {
  for (const isEstimated of [undefined, true, false]) {
    const spec: Record<string, unknown> = { status: "verified", contextWindow, maxOutputTokens: 1000, sourceUrl: "known-registry", verifiedAt: 0 };
    if (isEstimated !== undefined) spec.isEstimated = isEstimated;
    specs.push(spec);
  }
}
const tokenBar: unknown[] = [];
for (const spec of specs) {
  for (const used of USED) {
    const out = model.getTokenBarDisplay(used, spec);
    tokenBar.push({ used: num(used), spec, out: { ...out, percentage: out.percentage === null ? null : num(out.percentage) } });
  }
}

// ── UI states ──────────────────────────────────────────────────────────────────────────────
const MESSAGES = ["Boom", "", "Gemini CLI failed to start", "multi\nline", "\x1b[31mred\x1b[0m", "雪👩🏽‍💻", "x".repeat(300)];
function uiState(): Record<string, unknown> {
  const kind = pick(random, ["IDLE", "THINKING", "RESPONDING", "ANSWER_VISIBLE", "AWAITING_USER_ACTION", "ERROR", "SHELL_RUNNING"]);
  switch (kind) {
    case "IDLE":
      return { kind };
    case "AWAITING_USER_ACTION":
      return { kind, turnId: int(random, 1, 9), question: pick(random, ["Need Redis?", ""]) };
    case "ERROR":
      return { kind, turnId: int(random, 1, 9), message: pick(random, MESSAGES) };
    case "SHELL_RUNNING":
      return { kind, shellId: int(random, 1, 9) };
    default:
      return { kind, turnId: int(random, 1, 9) };
  }
}
const ALL_STATES = [
  { kind: "IDLE" }, { kind: "THINKING", turnId: 1 }, { kind: "RESPONDING", turnId: 1 }, { kind: "ANSWER_VISIBLE", turnId: 1 },
  { kind: "AWAITING_USER_ACTION", turnId: 2, question: "Need Redis?" }, { kind: "ERROR", turnId: 3, message: "Boom" },
  { kind: "ERROR", turnId: 3, message: "" }, { kind: "SHELL_RUNNING", shellId: 7 },
];
const personas = ALL_STATES.map((state) => ({ state, out: model.getComposerPersona(state) }));
const placeholders = ["idle", "busy", "answer", "error"].map((persona) => ({ persona, out: model.getPlaceholder(persona) }));

// ── Command suggestions ────────────────────────────────────────────────────────────────────
const { SLASH_COMMANDS } = await import(oracle("src/ui/input/slashCommands.ts"));
const commandValues = new Set<string>(["", "/", " /", "/ ", "/clea", "/clear", "/CLEAR", "/provider", "/providers", "/setting", "/settings", "/p", "/pr", "/pro", "/x", "//", "/model now", "/mo\n", "/mode", "/models", "/ Model", "/İ", "/Σ", "/　", "hello", "@src", "/ü"]);
for (const command of SLASH_COMMANDS) {
  for (let i = 1; i <= command.cmd.length; i++) commandValues.add(command.cmd.slice(0, i));
  commandValues.add(command.cmd.toUpperCase());
  commandValues.add(`${command.cmd} `);
  for (const alias of command.aliases ?? []) commandValues.add(alias);
}
for (let i = 0; i < 200; i++) commandValues.add("/" + randomText(random, int(random, 0, 3)));
const commands: unknown[] = [];
for (const value of commandValues) {
  for (const allowCommands of [true, false]) {
    const out = model.getCommandSuggestionState({ value, allowCommands });
    commands.push({ value, allowCommands, out: { ...out, suggestions: out.suggestions.map((s: { cmd: string }) => s.cmd) } });
  }
}

// ── Labels and status lines ────────────────────────────────────────────────────────────────
const PROVIDERS = ["", "openai", "anthropic", "google", "local", "mistral", "OpenAI", "google ", undefined];
const labels = PROVIDERS.filter((p) => p !== undefined).map((id) => ({ id, external: model.getExternalCliLabel(id), ready: model.getProviderReadyLabel(id) }));
const CLI = [undefined, "idle", "starting", "ready", "failed"];
const ELAPSED = [undefined, 0, 1, 3, 4, 5, 6, 14, 15, 16, 30, 59, 60, 61, 3600, 0.5, -1, NaN];
const statusLines: unknown[] = [];
for (const [stateIndex, state] of ALL_STATES.entries()) {
  for (const provider of PROVIDERS) {
    for (const seconds of ELAPSED) {
      for (const cli of CLI) {
        statusLines.push({
          state: stateIndex, provider: provider ?? null, seconds: seconds === undefined ? null : num(seconds), cli: cli ?? null,
          out: model.getStatusLine(state, provider, seconds, cli),
        });
      }
    }
  }
}
const visible: unknown[] = [];
const DRAFTS = ["", "/", "/clear", "hello", " /x", "/model now", "@src"];
for (let i = 0; i < 2500; i++) {
  const params = {
    uiState: chance(0.5) ? pick(random, ALL_STATES) : uiState(),
    value: chance(0.8) ? pick(random, DRAFTS) : randomText(random, int(random, 0, 3)),
    allowCommands: chance(0.8),
    activeProviderId: pick(random, PROVIDERS),
    runElapsedSeconds: pick(random, ELAPSED),
    externalCliStatus: pick(random, CLI),
    interruptHint: chance(0.2) ? pick(random, ["stopping", "confirm-exit", null, undefined]) : undefined,
  };
  visible.push({
    ...params,
    activeProviderId: params.activeProviderId ?? null,
    runElapsedSeconds: params.runElapsedSeconds === undefined ? null : num(params.runElapsedSeconds),
    externalCliStatus: params.externalCliStatus ?? null,
    interruptHint: params.interruptHint ?? null,
    out: model.getVisibleComposerStatusLine(params),
  });
}

// ── measureBottomComposerRows ──────────────────────────────────────────────────────────────
const TOKEN = "[Pasted Content 22,703 chars]⁣︁︂⁣";
const VALUE_PIECES = [
  "hello", "x".repeat(40), "字".repeat(30), "é👩‍💻字", "\n", "\r\n", "\r", "\t", "@", "@src/a", " @", "/clea", "/clear",
  "/", TOKEN, " ", "word ", "\x1b[31m", "\x07", "\u0085", "　", "🇯🇵", "a".repeat(200),
];
const measures: unknown[] = [];
const SIZES = [
  [100, 30], [80, 24], [120, 40], [60, 20], [40, 12], [200, 60], [20, 8], [100, 22], [101, 30], [139, 30], [140, 30],
  [8, 3], [5, 2], [30, 5], [30, 6], [30, 11], [30, 12], [1, 1], [120, 24],
];
for (let i = 0; i < 5000; i++) {
  const [cols, rows] = pick(random, SIZES) as [number, number];
  const layout = layoutModule.createLayoutSnapshot(cols, rows);
  let value = "";
  const pieces = int(random, 0, 6);
  for (let p = 0; p < pieces; p++) value += chance(0.7) ? pick(random, VALUE_PIECES) : randomText(random, 1);
  const offsets = alignedOffsets(value);
  const cursor = chance(0.85) ? pick(random, offsets) : chance(0.5) ? value.length + int(random, 1, 5) : int(random, 0, value.length);
  const params: Record<string, unknown> = {
    layout,
    uiState: chance(0.6) ? pick(random, ALL_STATES) : uiState(),
    value,
    cursor,
  };
  if (chance(0.5)) params.width = pick(random, [cols, layoutModule.getContentWidth(cols), 20, 40, 1, 0, 3, 7]);
  if (chance(0.3)) params.queueCount = int(random, 0, 3);
  if (chance(0.15)) params.permissionPending = chance(0.5);
  if (chance(0.2)) params.interruptHint = pick(random, ["stopping", "confirm-exit", null]);
  measures.push({
    cols: layout.cols, rows: layout.rows, mode: layout.mode,
    width: params.width ?? null, uiState: params.uiState, value, cursor,
    queueCount: params.queueCount ?? null, permissionPending: params.permissionPending ?? null,
    interruptHint: params.interruptHint ?? null,
    out: model.measureBottomComposerRows(params),
  });
}

const golden = {
  runtime: runtimeInfo(),
  maxVisibleInputRows: model.MAX_VISIBLE_INPUT_ROWS,
  fallbackModelSpec: model.FALLBACK_MODEL_SPEC,
  states: ALL_STATES,
  fit, geometry, elapsed, tokenBar, personas, placeholders, commands, labels, statusLines, visible, measures,
};
assertWellFormed(golden);
writeGolden("ui", "composer_model.json", golden);

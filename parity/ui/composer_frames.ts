/**
 * Goldens for `BottomComposer.tsx` as drawn: the real component rendered by the reference's
 * Ink with `renderToString`, inside a theme provider and a focus context that gives the
 * composer the keyboard (or not), as the application's focus manager does.
 *
 * Cases sweep every prop that changes the drawing (run states, status text and interrupt
 * hints, queue counts, pending permission, command suggestions of every kind and length, `@`
 * queries, pasted and image chips, the context meter at every threshold, each mode, long and
 * wide runtime labels, busy and idle footers, the status-animation switches), drafts that are
 * empty, one row, a full row, wrapped and taller than the window (CJK, emoji, combining marks,
 * tabs), the cursor at every position of a set of drafts, all eight themes (and `custom` and
 * unknown theme names) and every required terminal size, including both sides of the 100/101
 * and 139/140 column boundaries. Each case records the reference's row measurement and the
 * number of rows drawn.
 */
import { h, ink, layoutModule, THEMES } from "./panel_lib.ts";
import { oracle, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { alignedOffsets, assertWellFormed, int, pick } from "./input_model_corpus.ts";

const composerModule = await import(oracle("src/ui/chrome/BottomComposer.tsx"));
const composerModel = await import(oracle("src/ui/chrome/composer/composerModel.ts"));
const inputBuffer = await import(oracle("src/ui/input/inputBuffer.ts"));
const themeModule = await import(oracle("src/ui/theme.tsx"));
const FocusContext = (await import(oracle("node_modules/ink/build/components/FocusContext.js"))).default;

const random = rng(0xb0_77c0);
const chance = (p: number) => random() < p;

const SIZES: [number, number][] = [
  [100, 22], [80, 24], [120, 40], [60, 20], [40, 12], [200, 60], [20, 8],
  [100, 30], [101, 30], [139, 30], [140, 30], [99, 24], [141, 40],
  [60, 5], [60, 6], [60, 7], [60, 8], [60, 9], [60, 10], [60, 11], [60, 12], [60, 13], [30, 4], [12, 6], [6, 3],
];

const STATES = [
  { kind: "IDLE" },
  { kind: "THINKING", turnId: 1 },
  { kind: "RESPONDING", turnId: 1 },
  { kind: "ANSWER_VISIBLE", turnId: 1 },
  { kind: "AWAITING_USER_ACTION", turnId: 2, question: "Need Redis?" },
  { kind: "ERROR", turnId: 3, message: "Boom" },
  { kind: "ERROR", turnId: 3, message: "Gemini CLI failed to start: \x1b[31mspawn ENOENT\x1b[0m\nretry later" },
  { kind: "ERROR", turnId: 3, message: "雪の日本語エラー👩🏽‍💻 ".repeat(12) },
  { kind: "ERROR", turnId: 3, message: "" },
  { kind: "SHELL_RUNNING", shellId: 7 },
];
const PROVIDERS = ["", "openai", "anthropic", "google", "local", "mistral"];
const CLI = [undefined, "idle", "starting", "ready", "failed"];
const MODES = ["", "suggest", "auto-edit", "full-auto", "weird-mode"];
const MODELS = ["gpt-5.4", "", "Sonnet 4.6", "gemini-3-pro-preview", "雪のモデル👩🏽‍💻", "x".repeat(90)];
const REASONING = ["", "high", "Low", "medium", "最大"];
const FOOTERS = [
  undefined,
  "OpenAI Codex CLI / gpt-5.4 (High)",
  "Claude Code CLI / Sonnet 4.6 (Low)",
  "Antigravity CLI / gemini-3-pro-preview (High)",
  "Local · LM Studio / qwen3-coder-30b-a3b-instruct-mlx@4bit",
  "gpt-5.4",
  "",
  "雪 Provider 👩🏽‍💻 / 日本語のとても長いモデル名 (高)",
  "Mistral Vibe CLI / devstral-medium-2507 (medium) (extra)",
  "  / x ( y ",
];
const CONTEXT_DISPLAYS = [undefined, undefined, undefined, "", "12K / 128K", "雪 128K · ~3%", "x".repeat(80)];

function spec(window: number | null, isEstimated?: boolean) {
  if (window === null) {
    return { status: "unknown", contextWindow: null, maxOutputTokens: null, sourceUrl: "", verifiedAt: null, error: null };
  }
  const value: Record<string, unknown> = { status: "verified", contextWindow: window, maxOutputTokens: 1000, sourceUrl: "known-registry", verifiedAt: 0 };
  if (isEstimated !== undefined) value.isEstimated = isEstimated;
  return value;
}
/** The context meter at each threshold: unknown window, 0%, just under and at 1%, half, full, over. */
const METERS: { tokens: number; spec: Record<string, unknown> }[] = [
  { tokens: 0, spec: spec(null) },
  { tokens: 5000, spec: spec(null) },
  { tokens: 0, spec: spec(128000) },
  { tokens: 1279, spec: spec(128000) },
  { tokens: 1280, spec: spec(128000) },
  { tokens: 64000, spec: spec(128000, false) },
  { tokens: 127999, spec: spec(128000) },
  { tokens: 128000, spec: spec(128000, true) },
  { tokens: 250000, spec: spec(128000) },
  { tokens: 40000, spec: spec(400000, true) },
  { tokens: 999999, spec: spec(1000000, true) },
  { tokens: 12345, spec: spec(32000, false) },
  { tokens: 1999, spec: spec(200000) },
  { tokens: 0, spec: spec(0) },
];

const TOKEN = "[Pasted Content 22,703 chars]⁣︁︂⁣";
const IMAGE = "[Image: clipboard-image.png]⁣︀⁣";
const FILE = "[File: src/app/App.tsx]⁣︉︃⁣";
const DRAFTS = [
  "", "", "hello", "/", "/m", "/mo", "/model", "/model ", "/p", "/pr", "/provider", "/providers", "/settings", "/x", "/clear now",
  " /help", "@", "@src", "look at @src/ui", "@nope ", "e-mail me@host", "line one\nline two", "a\n\n\nb",
  "字".repeat(37), "é".repeat(20), "👩‍💻👨‍👩‍👧🇯🇵❤️1️⃣", "tab\there\tand\tthere", `${TOKEN} explain this`,
  `${IMAGE}${FILE} what is ${TOKEN}`, "word ".repeat(60), "x".repeat(300), "1\n2\n3\n4\n5\n6\n7\n8\n9\n10",
  "\x1b[31mred\x1b[0m \x07 bell \u0085 nel", "\r\nwindows\r\nlines\r\n", "😀".repeat(50), "ｆｕｌｌｗｉｄｔｈ ".repeat(8),
];

const noop = () => undefined;
const CALLBACKS = {
  onChangeInput: noop, onRegisterPaste: noop, onPasteImage: noop, onSubmit: noop, onInterrupt: noop, onRedraw: noop,
  onTranscript: noop, onExternalEditor: noop, onSendNow: noop, onRegisterFile: noop, onCancel: noop, onHistoryUp: noop,
  onHistoryDown: noop, onOpenProviderPicker: noop, onOpenModelPicker: noop, onCycleMode: noop, onQuit: noop,
};

interface Env {
  staticStatus?: boolean;
  noColor?: boolean;
}

function draw(inherited: string, focused: boolean, env: Env, props: Record<string, unknown>, columns: number) {
  delete process.env.UBUME_DEBUG_STATIC_STATUS;
  delete process.env.NO_COLOR;
  if (env.staticStatus) process.env.UBUME_DEBUG_STATIC_STATUS = "1";
  if (env.noColor) process.env.NO_COLOR = "1";
  try {
    const focus = { ...FocusContext._currentValue, activeId: focused ? "composer" : undefined };
    const element = h(themeModule.ThemeProvider, { theme: inherited },
      h(FocusContext.Provider, { value: focus },
        h(composerModule.BottomComposer, { ...props, ...CALLBACKS })));
    return ink.renderToString(element, { columns });
  } finally {
    delete process.env.UBUME_DEBUG_STATIC_STATUS;
    delete process.env.NO_COLOR;
  }
}

const cases: unknown[] = [];
let mismatches = 0;

function record(cols: number, rows: number, inherited: string, focused: boolean, env: Env, props: Record<string, unknown>) {
  const snapshot = layoutModule.createLayoutSnapshot(cols, rows);
  const full = { ...props, layout: { cols: snapshot.cols, rows: snapshot.rows, mode: snapshot.mode } };
  const frame = draw(inherited, focused, env, full, cols);
  const measured = composerModel.measureBottomComposerRows(full);
  const drawn = frame === "" ? 0 : frame.split("\n").length;
  if (measured !== drawn) mismatches += 1;
  cases.push({ cols, rows, inherited, focused, env, props: full, measured, drawn, frame });
}

function cursorFor(value: string): number {
  const offsets = alignedOffsets(value);
  const roll = random();
  if (roll < 0.3) return value.length;
  if (roll < 0.45) return 0;
  return pick(random, offsets);
}

function randomProps(cols: number): Record<string, unknown> {
  const props: Record<string, unknown> = {};
  const state = pick(random, STATES);
  props.uiState = state;
  if (chance(0.15)) props.interruptHint = pick(random, ["stopping", "confirm-exit"]);
  if (chance(0.25)) props.queueCount = pick(random, [1, 2, 3, 12, 140]);
  if (chance(0.15)) props.queuePaused = true;
  if (chance(0.06)) props.permissionPending = true;
  props.mode = pick(random, MODES);
  if (chance(0.2)) props.planMode = true;
  props.model = pick(random, MODELS);
  props.reasoningLevel = pick(random, REASONING);
  const footer = pick(random, FOOTERS);
  if (footer !== undefined) props.footerModelDisplay = footer;
  const contextDisplay = pick(random, CONTEXT_DISPLAYS);
  if (contextDisplay !== undefined) props.contextDisplay = contextDisplay;
  props.showContext = chance(0.6);
  const meter = pick(random, METERS);
  props.tokensUsed = meter.tokens;
  props.modelSpec = meter.spec;
  if (chance(0.15)) props.showBusyLoader = false;
  props.activeProviderId = pick(random, PROVIDERS);
  const cli = pick(random, CLI);
  if (cli !== undefined) props.externalCliStatus = cli;
  props.themeName = chance(0.9) ? pick(random, THEMES) : pick(random, ["custom", "no-such-theme"]);
  const value = pick(random, DRAFTS);
  props.value = value;
  props.cursor = cursorFor(value);
  if (chance(0.35)) props.width = pick(random, [layoutModule.getContentWidth(cols), Math.max(1, cols - 7), 20]);
  if (chance(0.1)) props.inputEnabled = false;
  return props;
}

// 1. Random sweep over every size, theme and prop.
SIZES.forEach(([cols, rows], sizeIndex) => {
  for (let i = 0; i < 64; i++) {
    const inherited = THEMES[(i + sizeIndex) % THEMES.length]!;
    const env: Env = chance(0.08) ? { staticStatus: true } : chance(0.06) ? { noColor: true } : {};
    const props = randomProps(cols);
    if (i < THEMES.length) props.themeName = THEMES[i];
    record(cols, rows, inherited, chance(0.88), env, props);
  }
});

// 2. The cursor at every position of drafts that fill, wrap and overflow the editor, at
// widths where a row ends exactly at the edge.
const REQUIRED: [number, number][] = [[100, 22], [80, 24], [40, 12], [20, 8], [101, 30], [139, 30], [140, 30], [200, 60]];
for (const [cols, rows] of REQUIRED) {
  const width = cols;
  const editor = inputBuffer.getComposerRowLayout(width).editorWidth;
  const drafts = [
    "x".repeat(editor),
    "x".repeat(editor - 1) + "字",
    "字".repeat(Math.ceil(editor / 2)),
    "ab cd ".repeat(Math.ceil((editor * 2) / 6)),
    `${"y".repeat(editor)}\n${"z".repeat(Math.max(1, editor - 3))}\n\tq`,
    `é👩‍💻 ${TOKEN} 🇯🇵`,
    "1\n2\n3\n4\n5\n6\n7",
  ];
  drafts.forEach((value, draftIndex) => {
    const offsets = alignedOffsets(value);
    const step = Math.max(1, Math.floor(offsets.length / 40));
    const chosen = offsets.filter((_, index) => index % step === 0 || index === offsets.length - 1);
    for (const cursor of chosen) {
      const theme = THEMES[(draftIndex + cursor) % THEMES.length]!;
      record(cols, rows, theme, true, {}, {
        uiState: STATES[(cursor + draftIndex) % 3]!,
        themeName: theme,
        mode: "auto-edit",
        model: "gpt-5.4",
        reasoningLevel: "high",
        activeProviderId: "openai",
        value,
        cursor,
      });
    }
  });
}

// 3. Every theme with each run state and the context meter, focused and not, at three sizes.
for (const [cols, rows] of [[100, 22], [60, 20], [139, 30]] as [number, number][]) {
  THEMES.forEach((theme, themeIndex) => {
    STATES.forEach((uiState, stateIndex) => {
      const meter = METERS[(themeIndex + stateIndex) % METERS.length]!;
      record(cols, rows, theme, stateIndex % 4 !== 3, {}, {
        uiState,
        themeName: theme,
        mode: MODES[(themeIndex + stateIndex) % MODES.length],
        planMode: stateIndex === 2,
        model: "gpt-5.4",
        reasoningLevel: "medium",
        footerModelDisplay: FOOTERS[1 + ((themeIndex + stateIndex) % (FOOTERS.length - 1))],
        showContext: true,
        tokensUsed: meter.tokens,
        modelSpec: meter.spec,
        activeProviderId: PROVIDERS[(stateIndex + themeIndex) % PROVIDERS.length],
        externalCliStatus: CLI[(stateIndex + 1) % CLI.length],
        queueCount: stateIndex % 3 === 0 ? 2 : 0,
        queuePaused: themeIndex % 2 === 0,
        value: DRAFTS[(themeIndex * 7 + stateIndex) % DRAFTS.length],
        cursor: 0,
      });
    });
  });
}

const golden = { runtime: runtimeInfo(), themes: THEMES, measureMismatches: mismatches, count: cases.length };
assertWellFormed(cases);

// Split so that no golden file passes 4 MB.
const files: unknown[][] = [[]];
let size = 0;
for (const item of cases) {
  const bytes = Buffer.byteLength(JSON.stringify(item));
  if (size + bytes > 2_500_000) {
    files.push([]);
    size = 0;
  }
  files.at(-1)!.push(item);
  size += bytes;
}
files.forEach((part, index) => writeGolden("ui", `composer_frames_${index}.json`, { ...golden, part: index, parts: files.length, cases: part }));
console.log(`composer_frames: ${cases.length} cases in ${files.length} files, ${mismatches} measure/draw mismatches`);
// Effects the component ran inside renderToString can leave timers behind; nothing else is pending.
process.exit(0);

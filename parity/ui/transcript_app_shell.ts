/**
 * Goldens for `AppShell.tsx` as the application uses it: the overlay shell. The real shell is
 * drawn by the reference's Ink with `renderToString` around a stand-in panel (a block of lines
 * of a chosen height that also records the layout contexts it is given), a stand-in composer
 * of 3 to 12 rows and an optional two-row hint. Every overlay screen id, every theme, the
 * terminal sizes with both sides of each layout boundary, the update notice, the header
 * settings, sign-in states, the layout debug line and cramped sizes are covered.
 *
 *   bun parity/ui/transcript_app_shell.ts
 */
import { oracle, pick, int, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { h, ink, layoutModule, React as reactModule, SIZES, THEMES } from "./panel_lib.ts";

const appShell = await import(oracle("src/ui/chrome/AppShell.tsx"));
const settings = await import(oracle("src/config/settings.ts"));
const themeModule = await import(oracle("src/ui/theme.tsx"));

const random: () => number = rng(20262302);
const chance = (probability: number) => random() < probability;

const SCREENS = [
  "resume-picker", "external-session-viewer", "saved-session-viewer", "resume-workspace", "workbench-panel",
  "model-picker", "mode-picker", "provider-picker", "provider-setup", "auth-panel", "reasoning-picker",
  "theme-picker", "preferences", "startup-logo-picker", "startup-animation-picker", "startup-header-picker",
  "startup-rendering-picker", "settings-panel", "permissions-panel", "permissions-approval-picker",
  "permissions-sandbox-picker", "permissions-network-picker", "permissions-add-writable-root",
  "permissions-remove-writable-root", "import-confirmation", "tool-approval", "update-prompt", "usage-panel",
];
const AUTH = ["authenticated", "checking", "unauthenticated", "unknown"];
const D = settings.HEADER_CONFIG_DEFAULTS;
const CONFIGS = [
  D, D, D,
  { ...D, showAuthStatus: true, showContext: true },
  { ...D, showBrand: false, showAuthStatus: false, showWorkspace: false, showProvider: false },
  { ...D, showWorkspace: false, showProvider: false },
  { ...D, showBrand: false, showAuthStatus: true },
];
const UPDATES = [
  null, null,
  { latestVersion: "1.0.3", currentVersion: "1.0.2" },
  { latestVersion: "0.2.0", currentVersion: "0.1.18", updateCommand: "bun add -g @golba98/ubume@latest" },
];
const SUMMARIES = [
  null,
  { providerLabel: "Local", model: "gpt-5.4", modelLabel: "qwen/qwen3.6-35b-a3b", reasoningLabel: "High", contextLabel: "115 / 262K", modeLabel: "Full Auto", sandboxLabel: "Workspace Write", approvalLabel: "Never", networkLabel: "Enabled", writableRootsLabel: "none" },
  { providerLabel: "OpenAI Codex CLI", model: "gpt-5.4-mini", modelLabel: null, reasoningLabel: "Low", contextLabel: null, modeLabel: "Suggest", sandboxLabel: "Read Only", approvalLabel: "Always", networkLabel: "Disabled", writableRootsLabel: "none" },
];
const WORKSPACES = ["/home/me/projects/ubume", "/開発/👩🏽‍💻/long-workspace", "ubume", "x".repeat(150), ""];
const SHELL_SIZES: [number, number][] = [
  ...SIZES, [8, 3], [7, 3], [20, 2], [9, 4], [71, 24], [72, 24], [71, 25], [72, 25], [130, 40], [129, 40],
  [300, 80], [60, 60], [100, 12], [100, 8], [40, 9], [40, 10],
];
const PANEL_HEIGHTS = [0, 1, 2, 3, 4, 6, 8, 10, 14, 20, 40];

function withEnv<T>(env: Record<string, string>, run: () => T): T {
  for (const key of ["UBUME_DEBUG_LAYOUT", "UBUME_NO_ASCII_LOGO", "UBUME_COMPACT_LOGO", "UBUME_CHANNEL"]) delete process.env[key];
  Object.assign(process.env, env);
  try {
    return run();
  } finally {
    for (const key of Object.keys(env)) delete process.env[key];
  }
}

const cases: unknown[] = [];
for (let c = 0; c < 560; c += 1) {
  const screen = SCREENS[c % SCREENS.length]!;
  const theme = THEMES[c % THEMES.length]!;
  const [cols, rows] = c < SHELL_SIZES.length * 3 ? SHELL_SIZES[c % SHELL_SIZES.length]! : pick(random, SHELL_SIZES);
  const authState = pick(random, AUTH);
  const headerConfig = pick(random, CONFIGS);
  const update = pick(random, UPDATES);
  const summary = pick(random, SUMMARIES);
  const workspaceLabel = pick(random, WORKSPACES);
  const composerRows = int(random, 3, 12);
  const composerLines = Array.from({ length: composerRows }, (_, i) => (i === 0 ? "│ ❯ composer" : `  composer row ${i + 1}`));
  const hint = chance(0.4);
  const panelRows = pick(random, PANEL_HEIGHTS);
  const env: Record<string, string> = chance(0.12) ? { UBUME_DEBUG_LAYOUT: "1" } : chance(0.08) ? { UBUME_NO_ASCII_LOGO: "1" } : {};
  const viewport = layoutModule.createTerminalViewport(cols, rows);
  let seen: any = null;
  const Panel = () => {
    const ctx = {
      panelAvailableRows: useCtx(layoutModule.PanelAvailableRowsContext),
      activePanelLayout: useCtx(layoutModule.ActivePanelLayoutContext),
      panelLayout: useCtx(layoutModule.PanelLayoutContext),
    };
    seen = ctx;
    return h(
      ink.Box,
      { flexDirection: "column" },
      ...Array.from({ length: panelRows }, (_, i) => h(ink.Text, { key: i }, `panel row ${i + 1} ${"=".repeat(i)}`)),
    );
  };
  const frame = withEnv(env, () =>
    ink.renderToString(
      h(themeModule.ThemeProvider, { theme },
        h(appShell.AppShell, {
          layout: viewport,
          screen,
          authState,
          workspaceLabel,
          runtimeSummary: summary,
          staticEvents: [],
          activeEvents: [],
          uiState: { kind: "IDLE" },
          panel: h(Panel),
          panelHint: hint ? h(ink.Text, null, "hint: press Enter") : undefined,
          composer: h(ink.Text, null, composerLines.join("\n")),
          composerRows,
          headerConfig,
          updateAvailable: update,
        })),
      { columns: cols },
    ),
  );
  cases.push({ screen, theme, cols, rows, authState, headerConfig, update, summary, workspaceLabel, composerRows, hint, panelRows, env, frame, contexts: seen });
}

function useCtx(context: any) {
  return reactModule.useContext(context);
}

writeGolden("ui", "transcript_app_shell.json", { runtime: runtimeInfo(), cases });

// ── Whole-screen scenes ────────────────────────────────────────────────────────────────────────
/**
 * The application's own composition, as `App.tsx` mounts it: `TranscriptShell` for the main
 * screen (kept mounted, hidden, behind an overlay) and `AppShell` for every other screen, both
 * around the real `BottomComposer`, in the reference's Ink test terminal. After every step the
 * frames Ink wrote are recorded (the static rows appended, and the live output), so Rust is
 * compared with the reference's real frames, cell by cell. `transcript_app_shell_scenes.json`.
 */
const { createTestTerminal } = await import(oracle("src/test/terminal.tsx"));
const { resolveInkRenderInstance } = await import(oracle("src/core/terminal/inkRenderReset.ts"));
const { TranscriptShell } = await import(oracle("src/ui/timeline/TranscriptShell.tsx"));
const { BottomComposer } = await import(oracle("src/ui/chrome/BottomComposer.tsx"));
const composerModelModule = await import(oracle("src/ui/chrome/composer/composerModel.ts"));
const runtimeConfigModule = await import(oracle("src/config/runtimeConfig.ts"));
const planPickerModule = await import(oracle("src/ui/panels/PlanActionPicker.tsx"));
const { createTestRuntime } = await import(oracle("src/test/runtimeTestUtils.ts"));
const { Pool } = await import("./stream_rows_corpus.ts");

const TEST_RUNTIME = createTestRuntime();
const SCENE_SUMMARY = runtimeConfigModule.buildRuntimeSummary(TEST_RUNTIME);
const noop = () => {};

const EVENTS = [
  { id: 1, type: "system", createdAt: 1, title: "Launch mode", content: "Dev shell attached" },
  { id: 2, type: "user", createdAt: 2, prompt: "Reproduce the resize flicker and fix it.", turnId: 1 },
  {
    id: 3, type: "run", createdAt: 3, startedAt: 3, durationMs: 1250, backendId: "codex-subprocess", backendLabel: "Ubume",
    runtime: TEST_RUNTIME, prompt: "Reproduce the resize flicker and fix it.", progressEntries: [], status: "completed",
    summary: "Completed", truncatedOutput: false, toolActivities: [], activity: [], touchedFileCount: 1, errorMessage: null, turnId: 1,
  },
  {
    id: 4, type: "assistant", createdAt: 4,
    content: "Root cause looks like a layout gutter mismatch during resize.\n\nThis response is intentionally a bit longer to force wrapping at smaller widths.",
    contentChunks: [], turnId: 1,
  },
];
const turn2 = [
  { id: 30, type: "user", createdAt: 30, prompt: "Second prompt marker", turnId: 2 },
  {
    id: 31, type: "run", createdAt: 31, startedAt: 31, durationMs: 200, backendId: "codex-subprocess", backendLabel: "Ubume",
    runtime: TEST_RUNTIME, prompt: "Second prompt marker", progressEntries: [], status: "completed", summary: "Completed",
    truncatedOutput: false, toolActivities: [], activity: [], touchedFileCount: 0, errorMessage: null, turnId: 2,
  },
  { id: 32, type: "assistant", createdAt: 32, content: "Second assistant response marker", contentChunks: [], turnId: 2 },
];
const COMMAND_EVENTS = [
  { id: 20, type: "shell", createdAt: 20, command: "echo command output marker", lines: ["command output marker"], stderrLines: [], summary: "command output marker", status: "completed", exitCode: 0, durationMs: 10 },
  { id: 21, type: "system", createdAt: 21, title: "Model settings updated", content: "model notice marker" },
  { id: 22, type: "system", createdAt: 22, title: "Settings", content: "Workspace display set to Name (name)." },
];
const ROUTE_EVENTS = [
  { id: 50, type: "system", createdAt: 50, title: "Provider migrated", content: "Antigravity provider is no longer supported. Reverted to OpenAI." },
  { id: 51, type: "system", createdAt: 51, title: "Provider route active", content: "Google is active via gemini-cli-auth: gemini-3-flash-preview." },
];
const PROJECT_EVENTS = [
  { id: 60, type: "system", createdAt: 60, title: "Project instructions", content: "Loaded C:\\Development\\1-JavaScript\\13-Custom-CLI-Normal\\AGENTS.md." },
];
const SYSTEM_EVENTS = [{ id: 100, type: "system", title: "Model updated", content: "Switching to gpt-4", createdAt: 100 }];

interface SceneComposer {
  plan?: boolean;
  mode: string; model: string; footerModelDisplay?: string; reasoningLevel?: string; contextDisplay?: string; tokensUsed: number;
}
const PLAIN_COMPOSER: SceneComposer = { mode: "auto-edit", model: "gpt-5.4", reasoningLevel: "medium", tokensUsed: 0 };
const STARTUP_HEADER = { ...D, showModel: false, showReasoning: false, showContext: false };

interface SceneProps {
  cols: number; rows: number; screen: string; authState: string; workspaceLabel: string; clearCount: number;
  staticEvents: unknown[]; activeEvents: unknown[]; ui: unknown; panel: string[]; composer: SceneComposer; headerConfig: unknown;
}
const sceneProps = (extra: Partial<SceneProps> = {}): SceneProps => ({
  cols: 120, rows: 40, screen: "main", authState: "authenticated", workspaceLabel: "C:\\Test", clearCount: 0,
  staticEvents: [], activeEvents: [], ui: { kind: "IDLE" }, panel: [], composer: PLAIN_COMPOSER, headerConfig: D, ...extra,
});

function sceneElement(props: SceneProps, state: { mounted: boolean }) {
  const layout = layoutModule.createTerminalViewport(props.cols, props.rows);
  const composer = props.composer;
  const busy = props.ui && (props.ui as { kind: string }).kind !== "IDLE";
  const composerRows = composer.plan
    ? planPickerModule.measurePlanActionPickerRows()
    : composerModelModule.measureBottomComposerRows({
        layout, uiState: props.ui, mode: composer.mode, model: composer.model, reasoningLevel: composer.reasoningLevel ?? "",
        tokensUsed: composer.tokensUsed, value: "", cursor: 0,
      });
  const composerElement = composer.plan ? h(planPickerModule.PlanActionPicker, { onSelect: noop, onCancel: noop }) : h(BottomComposer, {
    layout, uiState: props.ui, mode: composer.mode, model: composer.model, footerModelDisplay: composer.footerModelDisplay,
    themeName: "purple", reasoningLevel: composer.reasoningLevel ?? "", contextDisplay: composer.contextDisplay,
    tokensUsed: composer.tokensUsed, value: "", cursor: 0, showBusyLoader: !busy,
    onChangeInput: noop, onSubmit: noop, onCancel: noop, onHistoryUp: noop, onHistoryDown: noop,
    onOpenProviderPicker: noop, onOpenModelPicker: noop, onCycleMode: noop, onQuit: noop,
  });
  if (props.screen === "main") state.mounted = true;
  return h(
    themeModule.ThemeProvider,
    { theme: "purple" },
    state.mounted
      ? h(TranscriptShell, {
          layout, authState: props.authState, workspaceLabel: props.workspaceLabel, workspaceRoot: null,
          runtimeSummary: SCENE_SUMMARY, logoStyle: "normal", startupAnimation: false, startupHeaderMiddleLine: "provider",
          startupModelLabel: null, startupUsageLabel: null, staticEvents: props.staticEvents, activeEvents: props.activeEvents,
          uiState: props.ui, composer: composerElement, composerRows, notice: null, verboseMode: false,
          clearCount: props.clearCount, repaintGeneration: 0, visible: props.screen === "main",
        })
      : null,
    props.screen === "main"
      ? null
      : h(appShell.AppShell, {
          layout, screen: props.screen, authState: props.authState, workspaceLabel: props.workspaceLabel, workspaceRoot: null,
          runtimeSummary: SCENE_SUMMARY, staticEvents: props.staticEvents, activeEvents: props.activeEvents, uiState: props.ui,
          verboseMode: false, clearCount: props.clearCount, headerConfig: props.headerConfig, updateAvailable: null,
          panel: h(ink.Text, null, props.panel.join("\n")), composer: composerElement, composerRows,
        }),
  );
}

type SceneFrame = { static: string; reset: boolean; live: string };

async function playScene(name: string, steps: { note: string; props: SceneProps }[], pool: InstanceType<typeof Pool>) {
  const state = { mounted: false };
  const first = steps[0]!.props;
  const terminal = createTestTerminal(sceneElement(first, state), { columns: first.cols, rows: first.rows });
  const inkInstance = resolveInkRenderInstance(terminal.stdout);
  const frames: SceneFrame[] = [];
  let pending = { reset: false, text: "" };
  let full: string = inkInstance.fullStaticOutput ?? "";
  const mounted = full;
  Object.defineProperty(inkInstance, "fullStaticOutput", {
    get: () => full,
    set: (value: string) => {
      if (value.startsWith(full)) pending.text += value.slice(full.length);
      else pending = { reset: true, text: value };
      full = value;
    },
  });
  terminal.stdout.on("data", () => {
    frames.push({ static: pending.text, reset: pending.reset, live: inkInstance.lastOutput });
    pending = { reset: false, text: "" };
  });
  frames.push({ static: mounted, reset: false, live: inkInstance.lastOutput ?? "" });
  const quiesce = async (quiet = 40, limit = 3000) => {
    let seen = -1;
    let stable = 0;
    const started = Date.now();
    while (stable * 10 < quiet && Date.now() - started < limit) {
      await new Promise((resolve) => setTimeout(resolve, 10));
      await terminal.instance.waitUntilRenderFlush();
      if (frames.length === seen) stable += 1;
      else {
        seen = frames.length;
        stable = 0;
      }
    }
  };
  const encode = (props: SceneProps) => ({
    ...props,
    staticEvents: props.staticEvents.map((event) => pool.event(event as never)),
    activeEvents: props.activeEvents.map((event) => pool.event(event as never)),
  });
  await quiesce();
  const records = [{ note: steps[0]!.note, props: encode(first), frames: frames.slice() }];
  for (const step of steps.slice(1)) {
    const before = frames.length;
    terminal.stdout.columns = step.props.cols;
    terminal.stdout.rows = step.props.rows;
    terminal.instance.rerender(sceneElement(step.props, state));
    await quiesce();
    const written: SceneFrame[] = [];
    for (const frame of frames.slice(before)) {
      const last = written[written.length - 1];
      if (last && !frame.static && !frame.reset && frame.live === last.live) continue;
      written.push(frame);
    }
    records.push({ note: step.note, props: encode(step.props), frames: written });
  }
  await terminal.dispose();
  return { name, steps: records };
}

const scenePool = new Pool();
const sceneCases: unknown[] = [];
const scene = async (name: string, ...steps: [string, SceneProps][]) => {
  sceneCases.push(await playScene(name, steps.map(([note, props]) => ({ note, props })), scenePool));
};
const claude: SceneComposer = {
  mode: "full-auto", model: "Claude Code CLI / Sonnet 4.6 / reasoning: Low", footerModelDisplay: "Claude Code CLI / Sonnet 4.6 (Low)",
  reasoningLevel: "", contextDisplay: "0 / 200K", tokensUsed: 0,
};
const mini: SceneComposer = {
  mode: "auto-edit", model: "OpenAI Codex CLI / gpt-5.4-mini", footerModelDisplay: "OpenAI Codex CLI / gpt-5.4-mini (Low)",
  contextDisplay: "0 / ~200K", tokensUsed: 0,
};
const used: SceneComposer = { ...PLAIN_COMPOSER, tokensUsed: 1200 };
const WORKSPACE = "C:\\Development\\1-JavaScript\\13-Custom CLI";
const idle = { kind: "IDLE" };

await scene("idle 120x40", ["idle", sceneProps({ staticEvents: EVENTS, workspaceLabel: WORKSPACE, composer: used })]);
await scene("claude footer 130x40", ["idle", sceneProps({ cols: 130, rows: 40, workspaceLabel: "13-Custom-CLI-Normal", composer: claude })]);
await scene("provider footer 100x22", ["idle", sceneProps({ cols: 100, rows: 22, workspaceLabel: "13-Custom-CLI-Normal", composer: mini })]);
for (const [cols, rows] of [[120, 30], [100, 24], [39, 13]] as [number, number][]) {
  await scene(`startup ${cols}x${rows}`, ["startup", sceneProps({ cols, rows, workspaceLabel: WORKSPACE })]);
}
await scene("history 80x24", ["idle", sceneProps({ cols: 80, rows: 24, staticEvents: EVENTS, workspaceLabel: WORKSPACE, composer: used })]);
await scene("history 100x30", ["idle", sceneProps({ cols: 100, rows: 30, staticEvents: EVENTS, workspaceLabel: WORKSPACE, composer: used })]);
await scene("thinking 80x24", ["thinking", sceneProps({ cols: 80, rows: 24, staticEvents: EVENTS, ui: { kind: "THINKING", turnId: 1 }, composer: used })]);
await scene("responding 80x24", ["responding", sceneProps({ cols: 80, rows: 24, staticEvents: EVENTS, ui: { kind: "RESPONDING", turnId: 1 }, composer: used })]);
await scene("responding 100x30", ["responding", sceneProps({ cols: 100, rows: 30, staticEvents: EVENTS, ui: { kind: "RESPONDING", turnId: 1 }, composer: used })]);
await scene("plan action picker", ["plan", sceneProps({ cols: 100, rows: 30, staticEvents: EVENTS, workspaceLabel: WORKSPACE, composer: { ...PLAIN_COMPOSER, plan: true } })]);
await scene("multiple turns", ["two turns", sceneProps({ staticEvents: [...EVENTS, ...turn2] })]);
await scene("command output and notices", ["events", sceneProps({ staticEvents: COMMAND_EVENTS })]);
await scene("route events", ["events", sceneProps({ staticEvents: ROUTE_EVENTS })]);
await scene("project instructions", ["event", sceneProps({ staticEvents: PROJECT_EVENTS })]);
await scene("system event on a cold start", ["event", sceneProps({ staticEvents: SYSTEM_EVENTS })]);
await scene("first prompt", ["startup", sceneProps({})], ["first prompt completed", sceneProps({ staticEvents: EVENTS })]);
await scene("workspace label update", ["long", sceneProps({ workspaceLabel: "C:\\Development\\1-JavaScript\\13-Custom-CLI-Normal" })], ["short", sceneProps({ workspaceLabel: "Ubume" })]);
await scene("auth resolves", ["checking", sceneProps({ authState: "checking", headerConfig: { ...D, showAuthStatus: true } })], ["authenticated", sceneProps({ authState: "authenticated", headerConfig: { ...D, showAuthStatus: true } })]);
await scene("clear", ["history", sceneProps({ staticEvents: EVENTS })], ["cleared", sceneProps({ staticEvents: [], clearCount: 1 })]);
await scene("cleared start", ["cleared", sceneProps({ clearCount: 1 })]);
await scene("resize on startup", ["120x40", sceneProps({})], ["140x45", sceneProps({ cols: 140, rows: 45 })]);
await scene("model picker over history", ["history", sceneProps({ staticEvents: EVENTS })], ["picker", sceneProps({ staticEvents: EVENTS, screen: "model-picker", panel: ["Select model command panel"], headerConfig: STARTUP_HEADER })], ["closed", sceneProps({ staticEvents: EVENTS })]);
await scene("model picker on a cold start", ["startup", sceneProps({})], ["picker", sceneProps({ screen: "model-picker", panel: ["Model picker"], headerConfig: STARTUP_HEADER })], ["closed", sceneProps({})]);
await scene("provider picker on a cold start", ["startup", sceneProps({})], ["picker", sceneProps({ screen: "provider-picker", panel: ["Provider Picker"] })], ["closed", sceneProps({})]);
await scene("settings panel over history", ["history", sceneProps({ staticEvents: EVENTS })], ["settings", sceneProps({ staticEvents: EVENTS, screen: "settings-panel", panel: ["Settings panel marker"] })]);
await scene("panel only", ["picker", sceneProps({ screen: "model-picker", panel: ["Transient Picker"] })]);
for (const [cols, rows, screen, panel] of [
  [100, 30, "theme-picker", ["Theme panel"]],
  [100, 22, "theme-picker", ["Midnight Purple", "Codex the Black", "Dracula Night", "Deep Oceanic"]],
  [120, 30, "model-picker", ["Select model command panel"]],
] as [number, number, string, string[]][]) {
  await scene(`${screen} ${cols}x${rows}`, ["history", sceneProps({ cols, rows, staticEvents: EVENTS, workspaceLabel: WORKSPACE })], ["overlay", sceneProps({ cols, rows, staticEvents: EVENTS, workspaceLabel: WORKSPACE, screen, panel, composer: used })]);
}
await scene("overlay resizes", ["main", sceneProps({ cols: 100, rows: 22, staticEvents: EVENTS })], ["160x40", sceneProps({ cols: 160, rows: 40, staticEvents: EVENTS, screen: "resume-picker", panel: ["Resume fixture"] })], ["60x20", sceneProps({ cols: 60, rows: 20, staticEvents: EVENTS, screen: "resume-picker", panel: ["Resume fixture"] })], ["100x22", sceneProps({ cols: 100, rows: 22, staticEvents: EVENTS, screen: "resume-picker", panel: ["Resume fixture"] })], ["main again", sceneProps({ cols: 100, rows: 22, staticEvents: EVENTS })]);

writeGolden("ui", "transcript_app_shell_scenes.json", { runtime: runtimeInfo(), runRuntime: TEST_RUNTIME, summary: SCENE_SUMMARY, events: scenePool.events, cases: sceneCases });
process.exit(0);

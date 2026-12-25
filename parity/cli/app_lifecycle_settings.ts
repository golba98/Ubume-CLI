/**
 * Goldens for the settings side of the app lifecycle: `buildSettingsPayload`, the setters of
 * `useSettings`, and the theme and startup-logo commits with their notices and timers.
 *
 * The first two parts run in this process. The commits write the settings file, whose saved
 * baseline is module state, so each case runs in a child process of its own (`--case N`).
 */
import { readFileSync, writeFileSync, existsSync, mkdirSync } from "node:fs";
import { join } from "node:path";
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";

const caseArg = process.argv.indexOf("--case");
const root = isolate();
const { React, renderHook, virtualTimers } = await import("./app_lifecycle_support.ts");

const { buildSettingsPayload, useSettings } = await import(oracle("src/app/settings/useSettings.ts"));
const { useThemeCommit } = await import(oracle("src/app/settings/useThemeCommit.ts"));
const { useAppLifecycleEffects } = await import(oracle("src/app/lifecycle/useAppLifecycleEffects.ts"));
const { useStartupLogoCommit } = await import(oracle("src/app/settings/useStartupLogoCommit.ts"));
const { loadSettings } = await import(oracle("src/config/persistence.ts"));
const runtimeConfig = await import(oracle("src/config/runtimeConfig.ts"));

const random = rng(20261217);

// ─── Commit cases, one per child process ────────────────────────────────────

interface Step {
  at: number;
  action: "theme" | "logo";
  value: string;
  /** Draw again after the action, so the next one reads what this one set. */
  rerender: boolean;
}

interface CommitCase {
  initialFile: string | null;
  steps: Step[];
}

const SETTINGS_FILE = join(root, "home", ".ubume-settings.json");

const tick = () => new Promise<void>((resolve) => setImmediate(resolve));

async function runCommitCase(testCase: CommitCase) {
  mkdirSync(join(root, "home"), { recursive: true });
  if (testCase.initialFile !== null) writeFileSync(SETTINGS_FILE, testCase.initialFile);
  const initialSettings = { current: loadSettings() };
  const state = {
    themeSelection: { committedTheme: initialSettings.current.ui.theme, previewTheme: null as string | null },
    startupLogoStyle: initialSettings.current.ui.startupLogoStyle,
    themeNotice: null as string | null,
    repaints: 0,
  };
  const themeTimer = { current: null as unknown };
  const timers = virtualTimers();
  timers.install();
  const base = {
    initialSettings,
    workspaceDisplayMode: initialSettings.current.ui.workspaceDisplayMode,
    terminalTitleMode: initialSettings.current.ui.terminalTitleMode,
    showBusyLoader: initialSettings.current.ui.showBusyLoader,
    startupAnimation: initialSettings.current.ui.startupAnimation,
    customTheme: initialSettings.current.ui.customTheme,
    authPreference: initialSettings.current.auth.preference,
    headerConfig: initialSettings.current.header,
    setThemeNotice: (value: string | null) => {
      state.themeNotice = value;
    },
    themeNoticeTimerRef: themeTimer,
    requestHomeRepaint: () => {
      state.repaints += 1;
    },
  };
  const hook = renderHook(() => {
    // The settings effect of the application saves whatever the commits left behind.
    useAppLifecycleEffects({
      baseRuntimeConfigRef: { current: null },
      baseLayeredConfig: { runtime: {} },
      providerOverride: undefined,
      initialSettings,
      themeSelection: state.themeSelection,
      workspaceDisplayMode: base.workspaceDisplayMode,
      terminalTitleMode: base.terminalTitleMode,
      showBusyLoader: base.showBusyLoader,
      startupLogoStyle: state.startupLogoStyle,
      startupAnimation: base.startupAnimation,
      startupHeaderMiddleLine: initialSettings.current.ui.startupHeaderMiddleLine,
      startupLogoRendering: initialSettings.current.ui.startupLogoRendering,
      customTheme: base.customTheme,
      authPreference: base.authPreference,
      headerConfig: base.headerConfig,
      isMountedRef: { current: true },
      cleanupRef: { current: null },
      themePreviewTimerRef: { current: null },
      themeNoticeTimerRef: themeTimer,
    });
    return {
    ...useThemeCommit({
      ...base,
      startupLogoStyle: state.startupLogoStyle,
      setThemeSelection: (update: (current: unknown) => { committedTheme: string; previewTheme: null }) => {
        state.themeSelection = update(state.themeSelection);
      },
    }),
    ...useStartupLogoCommit({
      ...base,
      themeSelection: state.themeSelection,
      setStartupLogoStyle: (style: string) => {
        state.startupLogoStyle = style;
      },
    }),
    };
  });
  await tick();
  const read = () => ({
    committedTheme: state.themeSelection.committedTheme,
    previewTheme: state.themeSelection.previewTheme,
    startupLogoStyle: state.startupLogoStyle,
    themeNotice: state.themeNotice,
    repaints: state.repaints,
    file: existsSync(SETTINGS_FILE) ? readFileSync(SETTINGS_FILE, "utf8") : null,
  });
  const observed: unknown[] = [];
  for (const step of testCase.steps) {
    timers.advanceTo(step.at);
    if (step.action === "theme") hook.result().repaintCommittedTheme(step.value);
    else hook.result().commitStartupLogoStyle(step.value);
    // Without drawing, the next action of the same moment still sees what was drawn before.
    if (!step.rerender) continue;
    hook.rerender();
    await tick();
    timers.advanceTo(step.at + 1);
    observed.push({ ...read(), pending: timers.pendingDelays() });
  }
  timers.advanceTo(10_000);
  observed.push({ ...read(), pending: timers.pendingDelays() });
  timers.restore();
  hook.unmount();
  return observed;
}

if (caseArg >= 0) {
  const testCase = JSON.parse(process.argv[caseArg + 1] as string) as CommitCase;
  console.log(`RESULT ${JSON.stringify(await runCommitCase(testCase))}`);
  process.exit(0);
}

// ─── Part 1: buildSettingsPayload ────────────────────────────────────────────

const THEMES = ["dark", "light", "purple", "custom", "ocean", "mystery"];
const bool = () => random() < 0.5;
function randomUi() {
  const ui: Record<string, unknown> = {
    layoutStyle: pick(random, ["gemini-shell", "other"]),
    theme: pick(random, THEMES),
    startupLogoStyle: pick(random, ["normal", "minimal", "simple"]),
    startupAnimation: bool(),
    startupHeaderMiddleLine: pick(random, ["provider", "model", "provider-model", "usage", "hidden"]),
    startupLogoRendering: pick(random, ["auto", "kitty", "iterm2", "sixel", "solid"]),
    workspaceDisplayMode: pick(random, ["dir", "name", "simple"]),
    terminalTitleMode: pick(random, ["dir", "name", "simple"]),
    showBusyLoader: bool(),
  };
  if (bool()) ui.customTheme = { accent: pick(random, ["#112233", "red"]), b: int(random, 0, 9), a: [1, { z: 1, y: 2 }] };
  return ui;
}
const payloadCases = [] as unknown[];
for (let index = 0; index < 400; index += 1) {
  const initial = {
    ui: randomUi(),
    auth: { preference: pick(random, ["chatgpt-login-goal", "api-key-first", "runner-managed"]) },
    header: {
      showBrand: bool(), showWorkspace: bool(), showProvider: bool(), showModel: bool(),
      showReasoning: bool(), showContext: bool(), showAuthStatus: bool(),
    },
    updateCheck: {
      enabled: bool(),
      intervalHours: pick(random, [6, 1.5, 24]),
      ...(bool() ? { skippedUpdateVersion: "0.9.0" } : {}),
    },
  };
  const next = randomUi();
  const ui: Record<string, unknown> = {
    theme: next.theme,
    workspaceDisplayMode: next.workspaceDisplayMode,
    terminalTitleMode: next.terminalTitleMode,
    showBusyLoader: next.showBusyLoader,
    startupLogoStyle: next.startupLogoStyle,
    startupAnimation: next.startupAnimation,
    customTheme: next.customTheme,
  };
  if (bool()) {
    ui.startupHeaderMiddleLine = next.startupHeaderMiddleLine;
    ui.startupLogoRendering = next.startupLogoRendering;
  }
  const auth = pick(random, ["chatgpt-login-goal", "api-key-first", "runner-managed"]);
  const header = { ...initial.header, showModel: bool() };
  payloadCases.push({
    initial,
    ui,
    auth,
    header,
    output: JSON.parse(JSON.stringify(buildSettingsPayload(initial, ui, auth, header))),
  });
}

// ─── Part 2: the setters of useSettings ──────────────────────────────────────

interface Call { name: string; value?: unknown }
const settingsCases = [] as unknown[];
{
  const calls: Call[] = [];
  const notices: unknown[] = [];
  let config = structuredClone(runtimeConfig.DEFAULT_RUNTIME_CONFIG);
  const state = {
    workspaceDisplayMode: "dir",
    terminalTitleMode: "dir",
    showBusyLoader: true,
  };
  const projectRoot = "/ROOT/project";
  const hook = renderHook(() =>
    useSettings({
      setAuthPreference: (value: string) => calls.push({ name: "setAuthPreference", value }),
      appendEvent: (type: string, title: string, content: string) => notices.push({ type, title, content }),
      setWorkspaceDisplayMode: (value: string) => {
        state.workspaceDisplayMode = value;
        calls.push({ name: "setWorkspaceDisplayMode", value });
      },
      setTerminalTitleMode: (value: string) => {
        state.terminalTitleMode = value;
        calls.push({ name: "setTerminalTitleMode", value });
      },
      workspaceDisplayMode: state.workspaceDisplayMode,
      terminalTitleMode: state.terminalTitleMode,
      showBusyLoader: state.showBusyLoader,
      setShowBusyLoader: (value: boolean) => {
        state.showBusyLoader = value;
        calls.push({ name: "setShowBusyLoader", value });
      },
      setScreen: (value: string) => calls.push({ name: "setScreen", value }),
      returnFromUpdateOverlay: () => calls.push({ name: "returnFromUpdateOverlay" }),
      updateRuntimePolicy: (update: (policy: unknown) => unknown) => {
        config = { ...config, policy: update(config.policy) };
        calls.push({ name: "updateRuntimePolicy" });
      },
      updateRuntimeConfig: (update: (current: unknown) => unknown) => {
        config = update(config);
        calls.push({ name: "updateRuntimeConfig" });
      },
      workspaceRoot: "/ROOT/work",
      baseLayeredConfig: { diagnostics: { projectRoot } },
      reloadBaseLayeredConfig: () => calls.push({ name: "reloadBaseLayeredConfig" }),
    }),
  );
  const trustFile = join(root, "codex", "ubume-trust.json");
  const run = (name: string, args: unknown[]) => {
    calls.length = 0;
    notices.length = 0;
    (hook.result() as Record<string, (...values: unknown[]) => void>)[name](...args);
    hook.rerender();
    settingsCases.push({
      name,
      args,
      calls: structuredClone(calls),
      notices: structuredClone(notices),
      policy: JSON.parse(JSON.stringify(config.policy)),
      trust: existsSync(trustFile) ? readFileSync(trustFile, "utf8") : null,
    });
  };
  for (const value of ["chatgpt-login-goal", "api-key-first", "runner-managed"]) run("setAuthPreferenceWithNotice", [value]);
  for (const value of ["dir", "name", "simple"]) run("setWorkspaceDisplayModeWithNotice", [value]);
  for (const value of ["dir", "name", "simple"]) run("setTerminalTitleModeWithNotice", [value]);
  for (const [workspaceDisplayMode, terminalTitleMode, showBusyLoader] of [
    ["name", "simple", "false"], ["name", "simple", "false"], ["dir", "simple", "true"], ["dir", "dir", "true"],
  ]) run("saveSettingsFromPanel", [{ workspaceDisplayMode, terminalTitleMode, showBusyLoader }]);
  run("handleSkipUpdateForSession", []);
  for (const value of ["untrusted", "on-request", "never", "inherit"]) run("setApprovalPolicyWithNotice", [value]);
  for (const value of ["read-only", "workspace-write", "danger-full-access", "inherit"]) run("setSandboxModeWithNotice", [value]);
  for (const value of ["enabled", "disabled", "inherit"]) run("setNetworkAccessWithNotice", [value]);
  for (const value of ["fast", "flex"]) run("setServiceTierWithNotice", [value]);
  for (const value of ["friendly", "pragmatic", "none"]) run("setPersonalityWithNotice", [value]);
  for (const path of ["sub/dir", "~/docs", "/abs/path/", "", "   ", "  spaced out  ", "../up", "a//b/./c", "sub/dir", "/abs/path"]) run("addWritableRootWithNotice", [path]);
  for (const path of ["sub/dir", "/abs/path", "nothing/here", "", "~/docs"]) run("removeWritableRootWithNotice", [path]);
  run("addWritableRootWithNotice", ["x"]);
  run("clearWritableRootsWithNotice", []);
  for (const trusted of [true, true, false, false]) run("setProjectTrustWithNotice", [trusted]);
  hook.unmount();
}

// ─── Part 3: the commits, in child processes ─────────────────────────────────

function randomCommitCase(index: number): CommitCase {
  const files = [
    null,
    "{}",
    '{"ui":{"theme":"purple","startup_logo_style":"simple","custom_theme":{"accent":"#112233"},"future":1},"extra":{"keep":true}}',
    '{"ui":{"theme":"custom","startupHeaderMiddleLine":"none","startupLogoRendering":"text","startup_animation":false},"auth":{"preference":"api-key-first"}}',
    "not json",
  ];
  const steps: Step[] = [];
  let at = 10;
  for (let count = 0; count < 4 + (index % 3); count += 1) {
    const theme = bool();
    const last = count === 3 + (index % 3);
    const rerender = last || random() < 0.7;
    steps.push({
      at,
      action: theme ? "theme" : "logo",
      value: theme ? pick(random, THEMES) : pick(random, ["normal", "minimal", "simple"]),
      rerender,
    });
    // An action that is not drawn is followed by another in the same moment.
    if (rerender) at += pick(random, [10, 100, 1500, 2500]);
  }
  return { initialFile: files[index % files.length] as string | null, steps };
}
const commitCases = [] as unknown[];
for (let index = 0; index < 10; index += 1) {
  const testCase = randomCommitCase(index);
  const child = Bun.spawnSync([process.execPath, import.meta.path, "--case", JSON.stringify(testCase)], {
    env: process.env as Record<string, string>,
    stdout: "pipe",
    stderr: "pipe",
  });
  const out = child.stdout.toString();
  const line = out.split("\n").find((entry) => entry.startsWith("RESULT "));
  if (!line) throw new Error(`case ${index} failed: ${child.stderr.toString()}\n${out}`);
  commitCases.push({ ...testCase, observed: JSON.parse(line.slice(7)) });
}

writeGolden("cli", "app_lifecycle_settings.json", { payloadCases, settingsCases, commitCases });
void React;

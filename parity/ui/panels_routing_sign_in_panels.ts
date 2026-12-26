/**
 * Goldens for the sign-in, permission and setup panels: `AuthPanel.tsx`, `PermissionsPanel.tsx`
 * and `ProviderSetupPrompt.tsx`, the real components drawn by the reference's Ink inside the
 * layout contexts AppShell gives their screens (and on their own), for every prop combination
 * that changes what is drawn, all eight themes and the terminal sizes on both sides of each
 * layout boundary; plus key sequences with the frame and the callbacks after each key.
 *
 * The auth panel prints the time of the last probe with `toLocaleTimeString()`, which follows
 * the process time zone, and the runtime reads `TZ` only at start: the script starts itself
 * again under `TZ=UTC` and the replay pins UTC.
 *
 * Goldens: `panels_routing_auth_panel.json`, `panels_routing_permissions_panel.json`,
 * `panels_routing_provider_setup_prompt.json`.
 */
if (process.env.TZ !== "UTC") {
  const run = Bun.spawnSync([process.execPath, import.meta.path], { env: { ...process.env, TZ: "UTC" }, stdio: ["inherit", "inherit", "inherit"] });
  process.exit(run.exitCode ?? 1);
}

import { h, hostile, panelContexts, SIZES, type Step, THEMES, themeFor, withContexts } from "./panel_lib.ts";
import { driveFresh } from "./panels_generic_lib.ts";
import { oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const { AuthPanel } = await import(oracle("src/ui/panels/AuthPanel.tsx"));
const { PermissionsPanel } = await import(oracle("src/ui/panels/PermissionsPanel.tsx"));
const { ProviderSetupPrompt } = await import(oracle("src/ui/panels/ProviderSetupPrompt.tsx"));
const runtimeConfig = await import(oracle("src/config/runtimeConfig.ts"));
const settings = await import(oracle("src/config/settings.ts"));

// biome-ignore lint/suspicious/noExplicitAny: reference values are untyped here.
type Any = any;

const random = rng(0x51a9e);
const UP = "\x1b[A", DOWN = "\x1b[B", ESC = "\x1b", HOME = "\x1b[H", END = "\x1b[F", PGUP = "\x1b[5~", PGDN = "\x1b[6~";
const keys = (...writes: string[]): Step[] => writes.map((write) => (write === ESC ? { write, wait: 60 } : { write }));

const NOW = Date.parse("2026-10-09T12:34:56Z");

// ─── Auth panel ──────────────────────────────────────────────────────────────

const PROVIDERS = [
  { label: "OpenAI", authLabel: "ChatGPT sign-in (codex login)", statusMessage: "Ready to run prompts through the Codex runtime." },
  { label: "Claude Code", authLabel: "Claude subscription", statusMessage: "" },
  { label: "日本語のプロバイダー 😀", authLabel: "ｆｕｌｌｗｉｄｔｈ 認証", statusMessage: "とても長いステータスメッセージ ".repeat(8) },
  { label: "x".repeat(90), authLabel: hostile(random, 3), statusMessage: hostile(random, 4) },
];
const STATUSES = [
  { state: "authenticated", checkedAt: NOW, rawSummary: "Logged in using ChatGPT", recommendedAction: "" },
  { state: "unauthenticated", checkedAt: NOW - 3_600_000, rawSummary: "Not logged in", recommendedAction: "Run `codex login` in your terminal." },
  { state: "checking", checkedAt: 0, rawSummary: "", recommendedAction: "" },
  { state: "unknown", checkedAt: NOW + 1, rawSummary: "codex exited with 127: command not found ".repeat(4), recommendedAction: "Install the Codex CLI first, then run /auth status. ".repeat(3) },
  { state: "authenticated", checkedAt: 1, rawSummary: "日本語 😀 summary", recommendedAction: "日本語の次のステップ" },
  { state: "unknown", checkedAt: 8.64e15 + 1, rawSummary: hostile(random, 4), recommendedAction: hostile(random, 3) },
  { state: "checking", checkedAt: -5, rawSummary: "", recommendedAction: "x" },
];
const PREFERENCES = ["chatgpt-login-goal", "api-key-first", "runner-managed", "custom-pref", ""];

interface AuthProps { provider: Any; authPreference: string; authStatus: Any; authStatusBusy: boolean }
const authCases: unknown[] = [];

async function authCase(name: string, props: AuthProps, theme: string, cols: number, rows: number, shell: boolean, zoneIndex: number, steps: Step[] = []) {
  void zoneIndex;
  const contexts = shell ? panelContexts(cols, rows, "auth-panel", false) : null;
  const columns = contexts ? contexts.contentWidth : cols;
  const log: unknown[] = [];
  const element = withContexts(theme, contexts, h(AuthPanel, {
    focusId: "auth-panel", ...props,
    onSetPreference: (value: string) => log.push({ preference: value }),
    onRefreshAuthStatus: () => log.push("refresh"),
    onClose: () => log.push("close"),
  }));
  const result = await driveFresh(element, columns, rows, steps, log);
  authCases.push({ name, theme, cols, rows, columns, panelLayout: contexts?.panelLayout ?? null, props, zone: "UTC", offset: 0, ...result });
}

let index = 0;
for (const [cols, rows] of SIZES) {
  for (let i = 0; i < STATUSES.length; i++) {
    const props = {
      provider: PROVIDERS[i % PROVIDERS.length], authPreference: PREFERENCES[(i + cols) % PREFERENCES.length]!,
      authStatus: STATUSES[i], authStatusBusy: (i + rows) % 3 === 0,
    };
    await authCase(`status-${i}`, props, themeFor(index), cols, rows, true, index, []);
    index++;
  }
}
for (const theme of THEMES) {
  await authCase("theme", { provider: PROVIDERS[0], authPreference: "api-key-first", authStatus: STATUSES[1], authStatusBusy: true }, theme, 120, 40, true, 0);
  await authCase("theme-compact", { provider: PROVIDERS[0], authPreference: "runner-managed", authStatus: STATUSES[3], authStatusBusy: false }, theme, 60, 20, true, 1);
}
for (const [cols, rows] of [[100, 30], [80, 15], [80, 16], [60, 16], [40, 40]] as [number, number][]) {
  await authCase("bare", { provider: PROVIDERS[0], authPreference: "chatgpt-login-goal", authStatus: STATUSES[0], authStatusBusy: false }, "dark", cols, rows, false, index++);
}
for (const preference of PREFERENCES) {
  for (const status of STATUSES) {
    await authCase("combo", { provider: PROVIDERS[0], authPreference: preference, authStatus: status, authStatusBusy: false }, "purple", 120, 40, true, 0);
  }
}
const AUTH_KEYS = keys("1", "2", "3", "4", "0", "r", "R", "q", "Q", "12", " 2", "+3", "2x", "x2", "-1", "3.9", "٣", "\t", "\x03", ESC, "\t", "r", "\r", DOWN, "1r", "r1", "a", "²");
await authCase("keys", { provider: PROVIDERS[0], authPreference: "chatgpt-login-goal", authStatus: STATUSES[0], authStatusBusy: false }, "dark", 120, 40, true, 1, AUTH_KEYS);
await authCase("keys-compact", { provider: PROVIDERS[1], authPreference: "api-key-first", authStatus: STATUSES[1], authStatusBusy: true }, "dark", 60, 20, true, 2, AUTH_KEYS);
await authCase("keys-q", { provider: PROVIDERS[0], authPreference: "api-key-first", authStatus: STATUSES[1], authStatusBusy: true }, "dark", 100, 30, true, 0, keys("q"));
await authCase("keys-esc", { provider: PROVIDERS[0], authPreference: "api-key-first", authStatus: STATUSES[1], authStatusBusy: true }, "dark", 100, 30, true, 0, keys(ESC, "1", "\t", "1"));

// ─── Permissions panel ───────────────────────────────────────────────────────

const MODES: string[] = settings.AVAILABLE_MODES.map((mode: Any) => mode.key);
const ROOTS = [[], ["/work/one"], ["/work/one", "/work/two", "C:\\Users\\me\\proj"], Array.from({ length: 12 }, (_, i) => `/very/long/path/${"segment/".repeat(i)}root`)];
function runtimeFor(i: number) {
  const base = runtimeConfig.DEFAULT_RUNTIME_CONFIG;
  const mode = MODES[i % MODES.length];
  return {
    ...base,
    mode,
    policy: {
      ...base.policy,
      approvalPolicy: ["inherit", "untrusted", "on-request", "never"][i % 4],
      sandboxMode: ["inherit", "read-only", "workspace-write", "danger-full-access"][(i * 3 + 1) % 4],
      networkAccess: ["inherit", "enabled", "disabled"][(i * 2) % 3],
      writableRoots: ROOTS[(i * 5) % ROOTS.length],
    },
  };
}

const permissionCases: unknown[] = [];
async function permissionCase(name: string, runtime: Any, providerManaged: boolean | undefined, theme: string, cols: number, rows: number, shell: boolean, steps: Step[] = []) {
  const resolved = runtimeConfig.resolveRuntimeConfig(runtime);
  const contexts = shell ? panelContexts(cols, rows, "permissions-panel", false) : null;
  const columns = contexts ? contexts.contentWidth : cols;
  const log: unknown[] = [];
  const element = withContexts(theme, contexts, h(PermissionsPanel, {
    runtime, resolvedRuntime: resolved,
    ...(providerManaged === undefined ? {} : { providerManaged }),
    onSelect: (action: string) => log.push({ select: action }),
    onCancel: () => log.push("cancel"),
  }));
  const result = await driveFresh(element, columns, rows, steps, log);
  permissionCases.push({ name, theme, cols, rows, columns, panelLayout: contexts?.panelLayout ?? null, runtime, resolved, providerManaged: providerManaged ?? null, ...result });
}
index = 0;
for (const [cols, rows] of SIZES) {
  for (let i = 0; i < 6; i++) {
    await permissionCase(`runtime-${i}`, runtimeFor(i + cols), i % 3 === 2 ? true : i % 3 === 1 ? false : undefined, themeFor(index++), cols, rows, true);
  }
}
for (const theme of THEMES) await permissionCase("theme", runtimeFor(5), false, theme, 120, 40, true);
for (const [cols, rows] of [[100, 30], [80, 10], [60, 5], [140, 3], [90, 2]] as [number, number][]) {
  await permissionCase("bare", runtimeFor(7), false, "dark", cols, rows, false);
}
const PERMISSION_KEYS = keys(DOWN, DOWN, "j", UP, "k", "k", "k", "k", END, DOWN, HOME, UP, PGDN, PGUP, "x", "\r", "j", "\r", "j", "\r", "j", "\r", "j", "\r", "j", "\r", "j", "\r", ESC, "\t", "\r");
for (const managed of [false, true]) {
  await permissionCase("keys", runtimeFor(2), managed, "dark", 120, 40, true, PERMISSION_KEYS);
  await permissionCase("keys-small", runtimeFor(9), managed, "purple", 60, 8, true, PERMISSION_KEYS);
}
await permissionCase("keys-bursts", runtimeFor(4), false, "dark", 100, 24, true, keys(DOWN + DOWN + "\r", "jjj" + "\r", END + "\r"));

// ─── Provider setup prompt ───────────────────────────────────────────────────

const LABELS = ["Gemini CLI", "Mistral Vibe", "日本語のプロバイダー 😀", "x".repeat(70), "Claude Code"];
const EXECUTABLES = ["gemini", "vibe", "claude", "日本語コマンド", "x".repeat(120), "a`b"];
const INSTALLS: (string | null)[] = ["npm install -g @google/gemini-cli", null, "", "curl -fsSL https://example.com/install.sh | sh"];
const SETUPS = ["gemini", "vibe --setup", "日本語 setup 😀", "x ".repeat(60)];

const setupCases: unknown[] = [];
async function setupCase(name: string, props: Any, theme: string, cols: number, rows: number, shell: boolean, steps: Step[] = []) {
  const contexts = shell ? panelContexts(cols, rows, "provider-setup", false) : null;
  const columns = contexts ? contexts.contentWidth : cols;
  const log: unknown[] = [];
  const element = withContexts(theme, contexts, h(ProviderSetupPrompt, {
    ...props,
    onInstall: () => log.push("install"),
    onCancel: () => log.push("cancel"),
  }));
  const result = await driveFresh(element, columns, rows, steps, log);
  setupCases.push({ name, theme, cols, rows, columns, panelLayout: contexts?.panelLayout ?? null, props, ...result });
}
index = 0;
for (const [cols, rows] of SIZES) {
  for (let i = 0; i < 6; i++) {
    const props = {
      providerLabel: LABELS[(i + cols) % LABELS.length], executable: EXECUTABLES[i % EXECUTABLES.length],
      installCommand: INSTALLS[(i + rows) % INSTALLS.length], setupCommand: SETUPS[i % SETUPS.length],
    };
    await setupCase(`props-${i}`, props, themeFor(index++), cols, rows, true);
  }
}
for (const theme of THEMES) {
  await setupCase("theme", { providerLabel: "Gemini CLI", executable: "gemini", installCommand: INSTALLS[0], setupCommand: SETUPS[0] }, theme, 120, 40, true);
  await setupCase("theme-manual", { providerLabel: "Mistral Vibe", executable: "vibe", installCommand: null, setupCommand: SETUPS[1] }, theme, 80, 24, true);
}
for (const [cols, rows] of [[100, 30], [80, 10], [60, 5], [140, 3]] as [number, number][]) {
  await setupCase("bare", { providerLabel: "Gemini CLI", executable: "gemini", installCommand: INSTALLS[0], setupCommand: SETUPS[0] }, "dark", cols, rows, false);
}
const SETUP_KEYS = keys(DOWN, DOWN, "j", UP, "k", "\r", "j", "\r", END, HOME, PGDN, "x", "\r", ESC, "\t", "\r", ESC);
for (const [name, props] of [
  ["install", { providerLabel: "Gemini CLI", executable: "gemini", installCommand: INSTALLS[0], setupCommand: SETUPS[0] }],
  ["retry", { providerLabel: "Mistral Vibe", executable: "vibe", installCommand: null, setupCommand: SETUPS[1] }],
  ["empty-command", { providerLabel: "Claude Code", executable: "claude", installCommand: "", setupCommand: "" }],
] as [string, Any][]) {
  await setupCase(`keys-${name}`, props, "dark", 120, 40, true, SETUP_KEYS);
  await setupCase(`keys-${name}-small`, props, "purple", 60, 12, true, SETUP_KEYS);
}
void pick;

writeGolden("ui", "panels_routing_auth_panel.json", { runtime: runtimeInfo(), cases: authCases });
writeGolden("ui", "panels_routing_permissions_panel.json", { runtime: runtimeInfo(), cases: permissionCases });
writeGolden("ui", "panels_routing_provider_setup_prompt.json", { runtime: runtimeInfo(), cases: setupCases });
process.exit(0);

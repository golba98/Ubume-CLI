/**
 * Goldens for `ubume_core::config::settings` and the shapes in `session::types`: every label
 * formatter and normalizer over a fixed corpus, and sample events as the reference builds them.
 */
import { load, writeGolden } from "../lib.ts";

const settings = await load("src/config/settings.ts");
const runtime = await load("src/config/runtimeConfig.ts");

const words = [
  "suggest", "auto-edit", "full-auto", "default", "ask", "add", "auto", "plan", "SUGGEST", "Full-Auto", "ASK", "",
  "straße", "ǆemal", "none", "minimal", "low", "medium", "high", "xhigh", "max", "extra-high", "very_high effort",
  "  padded  ", "a--b__c", "-", "ultra wide", "ßeta", "𝒳-ray", "codex-subprocess", "other-backend", "dark",
  "purple", "mono", "black", "nordic", "dracula", "gruvbox", "ocean", "custom", "neon", "chatgpt-login-goal",
  "api-key-first", "runner-managed", "normal", "minimal", "simple", "dir", "name", "true", "false", "TRUE",
  "x\ty", "i̇stanbul", "ﬁne", "ŉ-level", "tab　ideographic", "line sep", "bom﻿here", "nel\u0085here",
];
const values = [...words, null, true, false, 0, 1, {}, [], "provider", "model", "provider-model", "usage", "hidden", "auto", "kitty", "iterm2", "sixel", "solid"];
const modes = settings.AVAILABLE_MODES.map((mode: { key: string }) => mode.key);

writeGolden("core", "settings.json", {
  constants: {
    appName: settings.APP_NAME,
    appVersion: settings.APP_VERSION,
    defaultBackend: settings.DEFAULT_BACKEND,
    defaultModel: settings.DEFAULT_MODEL,
    defaultMode: settings.DEFAULT_MODE,
    defaultReasoningLevel: settings.DEFAULT_REASONING_LEVEL,
    defaultLayoutStyle: settings.DEFAULT_LAYOUT_STYLE,
    defaultTheme: settings.DEFAULT_THEME,
    defaultShowBusyLoader: settings.DEFAULT_SHOW_BUSY_LOADER,
    defaultStartupAnimation: settings.DEFAULT_STARTUP_ANIMATION,
    defaultAuthPreference: settings.DEFAULT_AUTH_PREFERENCE,
    defaultStartupLogoStyle: settings.DEFAULT_STARTUP_LOGO_STYLE,
    maxChatLines: settings.MAX_CHAT_LINES,
    modeCommandHelp: settings.formatModeCommandHelp(),
    backends: settings.AVAILABLE_BACKENDS,
    fallbackModels: settings.LEGACY_FALLBACK_MODELS,
    modes: settings.AVAILABLE_MODES,
    userSettings: settings.USER_SETTING_DEFINITIONS,
    authPreferences: settings.AUTH_PREFERENCES,
    headerDefaults: settings.HEADER_CONFIG_DEFAULTS,
    themes: settings.AVAILABLE_THEMES,
    startupLogoStyles: settings.STARTUP_LOGO_STYLES,
    startupHeaderLines: settings.STARTUP_HEADER_LINES,
    startupLogoRenderers: settings.STARTUP_LOGO_RENDERERS,
    approvalPolicies: runtime.AVAILABLE_APPROVAL_POLICIES,
    sandboxModes: runtime.AVAILABLE_SANDBOX_MODES,
    networkAccess: runtime.AVAILABLE_NETWORK_ACCESS_VALUES,
    serviceTiers: runtime.AVAILABLE_SERVICE_TIERS,
    personalities: runtime.AVAILABLE_PERSONALITIES,
    defaultRuntimeConfig: runtime.DEFAULT_RUNTIME_CONFIG,
  },
  strings: words.map((text) => ({
    text,
    modeLabel: settings.formatModeLabel(text),
    modeCommand: settings.resolveModeCommand(text),
    backendLabel: settings.formatBackendLabel(text),
    reasoningLabel: settings.formatReasoningLabel(text),
    authLabel: settings.formatAuthPreferenceLabel(text),
    themeLabel: settings.formatThemeLabel(text),
    logoStyleLabel: settings.formatStartupLogoStyleLabel(text),
    busyLoader: settings.parseBusyLoaderSettingValue(text),
  })),
  values: values.map((value) => ({
    value,
    logoStyle: settings.normalizeStartupLogoStyle(value),
    animation: settings.normalizeStartupAnimation(value),
    middleLine: settings.normalizeStartupHeaderMiddleLine(value),
    rendering: settings.normalizeStartupLogoRendering(value),
  })),
  rotation: modes.flatMap((mode: string) =>
    [false, true].map((planMode) => ({
      mode,
      planMode,
      next: settings.getNextMode(mode),
      rotating: settings.getNextRotatingMode(mode, planMode),
    })),
  ),
  tokens: [0, 1, 3, 4, 5, 8, 9, 1000, 1001, 123457].map((chars) => ({ chars, tokens: settings.estimateTokens(chars) })),
});

/**
 * Goldens for `app/input/commandDispatch.ts`: the calls the real `dispatchCommand` makes for
 * every command action, with and without a value and a message, with the models known or
 * not, and with verbose mode on or off. The context is a recorder, so each case lists the
 * calls in order. `update` and the two diagnostics are left out: they read the machine.
 *
 * Run: bun parity/cli/app_input_command_dispatch.ts
 */
import { isolate, load, runtimeInfo, writeGolden } from "../lib.ts";

isolate();
const dispatch = await load("src/app/input/commandDispatch.ts");

const ACTIONS = [
  "exit", "clear", "resume", "copy", "paste_image", "workspace_relaunch", "status", "workspace", "help",
  "model", "mode", "reasoning", "plan_mode", "models", "backends",
  "runtime_approval_policy", "runtime_sandbox_mode", "runtime_network_access", "runtime_service_tier",
  "runtime_personality", "runtime_writable_roots_list", "runtime_writable_roots_add",
  "runtime_writable_roots_remove", "runtime_writable_roots_clear", "permissions_status",
  "route_status", "config_status", "config_trust_status", "config_trust_set",
  "setting_status", "setting_workspace_display", "setting_terminal_title", "setting_busy_loader",
  "theme", "themes", "verbose_toggle", "auth", "auth_status", "login", "logout",
  "open_provider_picker", "open_model_picker", "open_mode_picker", "open_reasoning_picker",
  "open_settings_panel", "open_theme_picker", "open_preferences_panel", "open_permissions_panel",
  "open_auth_panel", "open_usage_panel", "unknown",
];
const VALUES = [undefined, "", "on", "off", "true", "false", "gpt-5", "/tmp/日本語 😀", "x".repeat(40)];
const MESSAGES = [undefined, "", "Usage: /x", "Current: 日本語 — ok"];

function record(action: string, value: string | undefined, message: string | undefined, known: boolean, verbose: boolean) {
  const calls: unknown[][] = [];
  const rec = (name: string) => (...args: unknown[]) => {
    calls.push([name, ...args]);
    return Promise.resolve(null);
  };
  const names = [
    "handleQuit", "handleClear", "openResumePicker", "setModelWithNotice", "setModeWithNotice",
    "setReasoningWithNotice", "setPlanModeWithNotice", "setApprovalPolicyWithNotice",
    "setSandboxModeWithNotice", "setNetworkAccessWithNotice", "addWritableRootWithNotice",
    "removeWritableRootWithNotice", "clearWritableRootsWithNotice", "setServiceTierWithNotice",
    "setPersonalityWithNotice", "setProjectTrustWithNotice", "setAuthPreferenceWithNotice",
    "refreshAuthStatus", "setWorkspaceDisplayModeWithNotice", "setTerminalTitleModeWithNotice",
    "setShowBusyLoader", "repaintCommittedTheme", "openProviderPicker", "openModelPicker",
    "openModePicker", "openReasoningPicker", "openSettingsPanel", "openThemePicker",
    "openPreferencesPanel", "openPermissionsPanel", "openAuthPanel", "openUsagePanel", "handleCopy",
    "handlePasteImage", "handleWorkspaceRelaunch", "refreshModelCapabilities",
  ];
  const context: Record<string, unknown> = {
    commandResult: { action, value, message },
    appendEvent: (type: string, title: string, content: string) => calls.push(["appendEvent", type, title, content]),
    setVerboseMode: (update: (current: boolean) => boolean) => {
      calls.push(["setVerboseMode", update(true) === false && update(false) === true ? "toggle" : "other"]);
    },
    verboseMode: verbose,
    modelCapabilities: known ? {} : null,
    providerDiagnosticsRef: { current: {} },
    globalPackageManager: "npm",
    updateCheckResult: null,
  };
  for (const name of names) context[name] = rec(name);
  dispatch.dispatchCommand(context);
  return calls;
}

const cases: unknown[] = [];
for (const action of ACTIONS) {
  for (const value of VALUES) {
    for (const message of MESSAGES) {
      for (const known of action === "models" ? [false, true] : [true]) {
        for (const verbose of action === "verbose_toggle" ? [false, true] : [false]) {
          cases.push({ action, value, message, known, verbose, calls: record(action, value, message, known, verbose) });
        }
      }
    }
  }
}
writeGolden("cli", "app_input_command_dispatch.json", { runtime: runtimeInfo(), actions: ACTIONS, cases });

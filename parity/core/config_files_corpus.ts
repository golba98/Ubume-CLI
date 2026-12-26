/**
 * Shared generators for the settings parity scripts: settings-file contents in every shape
 * versions have written (nested and flat, camelCase and snake_case, legacy runtime fields),
 * with wrong types, unknown values, unknown keys, and custom themes whose keys JavaScript
 * treats specially (`__proto__`, inherited method names, array indexes).
 *
 * Objects are built with own properties only (`setOwn`), so `__proto__` is a key like any
 * other, as `JSON.parse` makes it.
 */
import { int, pick } from "../lib.ts";

export type Random = () => number;

export function setOwn(target: Record<string, unknown>, key: string, value: unknown): void {
  Object.defineProperty(target, key, { value, enumerable: true, writable: true, configurable: true });
}

/** An object from key/value pairs, `undefined` values left out. */
export function own(pairs: [string, unknown][]): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const [key, value] of pairs) if (value !== undefined) setOwn(out, key, value);
  return out;
}

const NOISE = [null, 0, 1, -1, 2.5, true, false, "", "x", "yes", [], {}, ["a"], { k: 1 }];

/** A value from `valid` most of the time, otherwise something wrong or missing. */
function maybe(random: Random, valid: unknown[]): unknown {
  const roll = random();
  if (roll < 0.35) return undefined;
  if (roll < 0.8) return pick(random, valid);
  return pick(random, NOISE);
}

export const THEME_KEYS = [
  "text", "accent", "border", "background", "0", "1", "10", "2", "__proto__", "constructor", "toString",
  "valueOf", "hasOwnProperty", "with space", "é", "😀", "",
];

/** A custom theme: usually an object of color strings, sometimes nested or not an object. */
export function customTheme(random: Random, depth = 0): unknown {
  const roll = random();
  if (roll < 0.08) return null;
  if (roll < 0.12) return pick(random, ["purple", 5, true, [], ["#fff"]]);
  const out: Record<string, unknown> = {};
  for (let count = int(random, 0, 4); count > 0; count -= 1) {
    const key = pick(random, THEME_KEYS);
    const value =
      depth < 2 && random() < 0.15
        ? customTheme(random, depth + 1)
        : pick(random, ["#fff", "#000000", "red", "cyan", "rgb(1,2,3)", "", 7, null, true, "\u0000\n"]);
    setOwn(out, key, value);
  }
  return out;
}

const UI_FIELDS: [string, string, unknown[]][] = [
  ["layoutStyle", "layout_style", ["gemini-shell", "classic", ""]],
  ["theme", "theme", ["dark", "purple", "custom", "ocean", "nonexistent", ""]],
  ["startupLogoStyle", "startup_logo_style", ["normal", "minimal", "simple", "hologram"]],
  ["startupAnimation", "startup_animation", [true, false]],
  ["startupHeaderMiddleLine", "startup_header_middle_line", ["provider", "model", "provider-model", "usage", "hidden", "old-mode"]],
  ["startupLogoRendering", "startup_logo_rendering", ["auto", "kitty", "iterm2", "sixel", "solid", "png"]],
  ["workspaceDisplayMode", "workspace_display_mode", ["dir", "name", "simple", "normal", "bogus"]],
  ["terminalTitleMode", "terminal_title_mode", ["dir", "name", "simple", "normal"]],
  ["directoryDisplayMode", "directory_display_mode", ["normal", "simple", "dir", "name", "weird"]],
  ["showBusyLoader", "show_busy_loader", [true, false]],
];

const HEADER_FIELDS: [string, string][] = [
  ["showBrand", "show_brand"], ["showWorkspace", "show_workspace"], ["showProvider", "show_provider"],
  ["showModel", "show_model"], ["showReasoning", "show_reasoning"], ["showContext", "show_context"],
  ["showAuthStatus", "show_auth_status"],
];

function fields(random: Random, out: Record<string, unknown>, list: [string, string, unknown[]][]): void {
  for (const [camel, snake, valid] of list) {
    const which = random();
    if (which < 0.4) setOwn(out, snake, maybe(random, valid) ?? pick(random, valid));
    else if (which < 0.6) setOwn(out, camel, maybe(random, valid) ?? pick(random, valid));
    else if (which < 0.7) {
      setOwn(out, camel, maybe(random, valid) ?? null);
      setOwn(out, snake, maybe(random, valid) ?? pick(random, valid));
    }
  }
}

export function uiObject(random: Random): Record<string, unknown> {
  const ui: Record<string, unknown> = {};
  fields(random, ui, UI_FIELDS);
  const theme = random();
  if (theme < 0.3) setOwn(ui, "custom_theme", customTheme(random));
  else if (theme < 0.45) setOwn(ui, "customTheme", customTheme(random));
  else if (theme < 0.5) {
    setOwn(ui, "customTheme", null);
    setOwn(ui, "custom_theme", random() < 0.5 ? null : customTheme(random));
  }
  if (random() < 0.15) setOwn(ui, "future_option", pick(random, [1, "x", { a: [1] }]));
  return ui;
}

const WRITABLE_ROOTS = [
  ["C:\\safe"], ["/tmp/a", "/tmp/a/", " /tmp/b ", "", 3, null], "abc", "/x", 5, true, {}, null, [],
  ["C:\\Work", "c:\\work\\", "\\\\server\\share\\x\\"], ["./rel", "../up", "/a/./b/../c"],
];

export function runtimeObject(random: Random): unknown {
  if (random() < 0.06) return pick(random, [[], null, "runtime", 3]);
  const policy =
    random() < 0.2
      ? pick(random, [null, [], "p", 1])
      : own([
          ["approvalPolicy", maybe(random, ["inherit", "untrusted", "on-request", "never", "always"])],
          ["sandboxMode", maybe(random, ["inherit", "read-only", "workspace-write", "danger-full-access", "x"])],
          ["networkAccess", maybe(random, ["inherit", "enabled", "disabled", "on"])],
          ["writableRoots", random() < 0.5 ? undefined : pick(random, WRITABLE_ROOTS)],
          ["serviceTier", maybe(random, ["flex", "fast", "slow"])],
          ["personality", maybe(random, ["none", "friendly", "pragmatic", "grumpy"])],
          ["allowExternalFileImport", maybe(random, [true, false])],
          ["attachmentDir", maybe(random, ["attachments", "  files  ", "", "uploads"])],
        ]);
  return own([
    ["provider", maybe(random, ["codex-subprocess", "openai-native", "gemini"])],
    ["model", maybe(random, ["gpt-5.4-mini", "gpt-5.4", "  spaced  ", "", "o3"])],
    ["mode", maybe(random, ["suggest", "auto-edit", "full-auto", "yolo"])],
    ["planMode", maybe(random, [true, false])],
    ["reasoningLevel", maybe(random, ["low", "medium", "high", "  xhigh ", ""])],
    ["codexCommandPath", maybe(random, ["/usr/local/bin/codex", "  /opt/codex  ", "   "])],
    ["antigravityCommandPath", maybe(random, ["/usr/bin/ag", " "])],
    ["policy", random() < 0.25 ? undefined : policy],
  ]);
}

/** The parsed contents of a settings file. */
export function settingsData(random: Random): unknown {
  const roll = random();
  if (roll < 0.04) return pick(random, [null, [], [1, 2], "text", 42, true, false, 0]);
  const out: Record<string, unknown> = {};
  const shape = random();
  if (shape < 0.55) {
    setOwn(out, "ui", random() < 0.08 ? pick(random, [null, [], "ui", 1]) : uiObject(random));
  } else if (shape < 0.85) {
    for (const [key, value] of Object.entries(uiObject(random))) setOwn(out, key, value);
  }
  const auth = random();
  if (auth < 0.4) {
    setOwn(out, "auth", random() < 0.1 ? pick(random, [null, [], "a"]) : own([
      ["preference", maybe(random, ["chatgpt-login-goal", "api-key-first", "runner-managed", "other"])],
      ["auth_preference", maybe(random, ["api-key-first", "runner-managed"])],
    ]));
  } else if (auth < 0.6) {
    setOwn(out, random() < 0.5 ? "preference" : "auth_preference", maybe(random, ["api-key-first", "runner-managed", "nope"]) ?? "runner-managed");
  }
  if (random() < 0.5) {
    const header: Record<string, unknown> = {};
    for (const [camel, snake] of HEADER_FIELDS) {
      const which = random();
      if (which < 0.3) setOwn(header, snake, maybe(random, [true, false]) ?? false);
      else if (which < 0.5) setOwn(header, camel, maybe(random, [true, false]) ?? true);
      else if (which < 0.55) {
        setOwn(header, camel, pick(random, [null, "x", true]));
        setOwn(header, snake, pick(random, [false, true]));
      }
    }
    setOwn(out, "header", random() < 0.08 ? pick(random, [null, [], "h"]) : header);
  }
  const update = random();
  if (update < 0.45) {
    const check = own([
      ["enabled", maybe(random, [true, false])],
      [random() < 0.5 ? "interval_hours" : "intervalHours", maybe(random, [6, 1, 0.5, 0, -1, 1e21, 24, "12"])],
      [random() < 0.5 ? "skipped_update_version" : "skippedUpdateVersion", maybe(random, ["v1.2.3", "0.1.18", ""])],
    ]);
    if (random() < 0.15) setOwn(check, "interval_hours", pick(random, [3, -2, "x"]));
    if (random() < 0.15) setOwn(check, "skipped_update_version", pick(random, ["v9", 1]));
    setOwn(out, random() < 0.6 ? "update_check" : "updateCheck", random() < 0.08 ? pick(random, [null, [], 1]) : check);
    if (random() < 0.1) setOwn(out, "update_check", own([["enabled", false], ["interval_hours", 2]]));
  }
  const legacy = random();
  if (legacy < 0.2) setOwn(out, "runtime", runtimeObject(random));
  else if (legacy < 0.35) {
    for (const key of ["backend", "model", "mode", "reasoning_level"]) {
      if (random() < 0.6) {
        setOwn(out, key, maybe(random, {
          backend: ["codex-subprocess", "openai-native"],
          model: ["gpt-5.4-mini", "gpt-5.4", "  custom  "],
          mode: ["suggest", "auto-edit", "full-auto", "bad"],
          reasoning_level: ["low", "medium", "high", ""],
        }[key] as unknown[]) ?? null);
      }
    }
  }
  if (random() < 0.2) setOwn(out, pick(random, ["extra", "future", "0", "7", "__proto__", "zz"]), pick(random, [1, "x", { nested: true }, [1, 2]]));
  return out;
}

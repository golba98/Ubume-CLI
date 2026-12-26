/**
 * Goldens for the file side of `config/persistence.ts`: `loadSettings`, `saveSettings` and
 * `saveRuntimeModePreference` against real files in a fresh home and Codex home per case.
 *
 * Each case starts from generated contents for `~/.ubume-settings.json`,
 * `~/.codexa-settings.json` and `~/.codex/config.toml` (missing, valid in every shape,
 * corrupt, a folder in the way, or a Codex home that is a file), then runs a sequence of
 * steps: loads, saves of settings the app could hold (often edits of what it loaded), writes
 * by "another copy" of the app (edits of the file on disk, replacements, deletions), saves
 * of the execution mode, and replacements of `config.toml`. After every step the exact
 * bytes of the three files and the names in both folders are recorded, so a temporary file
 * left behind shows.
 *
 * A second set of cases (`config_files_disk_themes.json`) aims at the three-way merge inside
 * a custom theme.
 *
 * Every case imports the module afresh, so what it remembers between loads and saves starts
 * empty. Paths are recorded relative to the two folders.
 */
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { int, isolate, oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { customTheme, setOwn, settingsData, THEME_KEYS } from "./config_files_corpus.ts";

const root = isolate();
const PERSISTENCE = oracle("src/config/persistence.ts");
const random = rng(261_208);

type FileState = null | { dir: true } | { text: string } | { hex: string };

function writeState(path: string, state: FileState): void {
  rmSync(path, { recursive: true, force: true });
  if (state === null) return;
  if ("dir" in state) mkdirSync(path, { recursive: true });
  else if ("text" in state) writeFileSync(path, state.text);
  else writeFileSync(path, Buffer.from(state.hex, "hex"));
}

function readState(path: string): FileState {
  if (!existsSync(path)) return null;
  if (statSync(path).isDirectory()) return { dir: true };
  const bytes = readFileSync(path);
  try {
    return { text: new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes) };
  } catch {
    return { hex: bytes.toString("hex") };
  }
}

function listing(dir: string): string[] | null {
  try {
    return readdirSync(dir).sort();
  } catch {
    return null;
  }
}

// ─── Initial and replacement contents ────────────────────────────────────────

function settingsText(): string {
  const data = settingsData(random);
  const roll = random();
  if (roll < 0.5) return JSON.stringify(data, null, 2);
  if (roll < 0.85) return JSON.stringify(data);
  return `  ${JSON.stringify(data, null, 4)}\n\n`;
}

const ODD_SETTINGS: FileState[] = [
  { text: "" },
  { text: "NOT_VALID_JSON{{{" },
  { text: '﻿{"ui":{"theme":"purple"}}' },
  { text: '{"ui":{"theme":"purple"}} trailing' },
  { text: '{"ui":{"theme":"purple"},"ui":{"theme":"ocean"}}' },
  { text: '{"ui":{"theme":"caf\\u00e9","custom_theme":{"text":"\\ud83d\\ude00"}}}' },
  { hex: "7b227569223a7b227468656d65223a22e9227d7d" },
  { dir: true },
];

function settingsState(): FileState {
  const roll = random();
  if (roll < 0.25) return null;
  if (roll < 0.35) return pick(random, ODD_SETTINGS);
  return { text: settingsText() };
}

const TOML_STATES: FileState[] = [
  null,
  null,
  { text: "" },
  { text: 'model = "kept-model"\n[ubume]\nbackend = "openai-native"\n' },
  { text: '[codexa]\nbackend = "codex-subprocess"\nmode = "suggest"\n' },
  { text: '[codexa]\nbackend = "codex-subprocess"\n[ubume]\nmode = "full-auto"\nplan_mode = true\n' },
  { text: 'ubume = 5\n[codexa]\nmode = "suggest"\n' },
  { text: '[[ubume]]\nmode = "suggest"\n' },
  { text: 'model = "gpt-5.4"\nmodel_reasoning_effort = "low"\napproval_policy = "never"\n[sandbox_workspace_write]\nnetwork_access = false\n' },
  { text: '"quoted key" = 1\n[projects."/home/u/My Project"]\ntrust_level = "trusted"\n[mcp_servers.github]\ncommand = "npx"\nargs = ["-y", "server"]\n[mcp_servers.github.env]\nTOKEN = "x"\n' },
  { text: 'a = 1\n[[profiles]]\nname = "p"\nmodel = "m"\n[[profiles]]\nname = "q"\n' },
  { text: "d = 1979-05-27T07:32:00Z\nx = 0x10\ns = '''\nmulti'''\n" },
  { text: "this is = = not toml" },
  { text: "[ubume\nmode = 1" },
  { dir: true },
];

// ─── Edits ───────────────────────────────────────────────────────────────────

const THEMES = ["dark", "purple", "ocean", "custom", "mono"];

/** An edit the app could make to settings it holds. */
function editSettings(settings: Record<string, any>): Record<string, any> {
  const next = JSON.parse(JSON.stringify(settings));
  for (let count = int(random, 1, 3); count > 0; count -= 1) {
    const roll = random();
    if (roll < 0.15) next.ui.theme = pick(random, THEMES);
    else if (roll < 0.25) next.ui.showBusyLoader = !next.ui.showBusyLoader;
    else if (roll < 0.33) next.ui.startupLogoStyle = pick(random, ["normal", "minimal", "simple"]);
    else if (roll < 0.4) next.ui.workspaceDisplayMode = pick(random, ["dir", "name", "simple"]);
    else if (roll < 0.47) next.header.showModel = !next.header.showModel;
    else if (roll < 0.52) next.auth.preference = pick(random, ["api-key-first", "runner-managed", "chatgpt-login-goal"]);
    else if (roll < 0.6) next.updateCheck.skippedUpdateVersion = pick(random, ["v2.0.0", null, "0.1.19"]);
    else if (roll < 0.65) next.updateCheck.intervalHours = pick(random, [1, 12, 0.25, 6]);
    else if (roll < 0.7) next.updateCheck.enabled = !next.updateCheck.enabled;
    else {
      const theme = next.ui.customTheme;
      const which = random();
      if (which < 0.1) delete next.ui.customTheme;
      else if (which < 0.15) next.ui.customTheme = null;
      else if (which < 0.3 || typeof theme !== "object" || theme === null || Array.isArray(theme)) {
        next.ui.customTheme = customTheme(random);
      } else if (which < 0.7) {
        setOwn(theme, pick(random, THEME_KEYS), pick(random, ["#123456", "blue", 3, null, { deep: "x" }]));
      } else {
        const keys = Object.keys(theme);
        if (keys.length > 0) delete theme[pick(random, keys)];
      }
    }
  }
  return next;
}

/** What another copy of the app (or a hand edit) leaves in the settings file. */
function externalState(path: string): FileState {
  const roll = random();
  if (roll < 0.12) return null;
  if (roll < 0.2) return pick(random, ODD_SETTINGS);
  if (roll < 0.4) return { text: settingsText() };
  let data: any;
  try {
    data = JSON.parse(readFileSync(path, "utf8"));
  } catch {
    return { text: settingsText() };
  }
  if (typeof data !== "object" || data === null || Array.isArray(data)) return { text: settingsText() };
  for (let count = int(random, 1, 3); count > 0; count -= 1) {
    const edit = random();
    const ui = data.ui;
    if (edit < 0.3 && ui && typeof ui === "object" && ui.custom_theme && typeof ui.custom_theme === "object") {
      if (random() < 0.7) setOwn(ui.custom_theme, pick(random, THEME_KEYS), pick(random, ["#abcdef", "green", 9, null]));
      else {
        const keys = Object.keys(ui.custom_theme);
        if (keys.length > 0) delete ui.custom_theme[pick(random, keys)];
      }
    } else if (edit < 0.45 && ui && typeof ui === "object") {
      setOwn(ui, pick(random, ["theme", "show_busy_loader", "future_flag", "custom_theme"]), pick(random, ["ocean", false, 1, customTheme(random)]));
    } else if (edit < 0.6) {
      setOwn(data, pick(random, ["future", "0", "zz", "__proto__"]), pick(random, [1, "x", { a: [1] }]));
    } else if (edit < 0.7) {
      delete data[pick(random, ["update_check", "header", "auth", "ui"])];
    } else if (edit < 0.8 && data.header && typeof data.header === "object") {
      setOwn(data.header, pick(random, ["show_model", "show_brand", "show_extra"]), random() < 0.5);
    } else if (edit < 0.9) {
      setOwn(data, "update_check", { enabled: random() < 0.5, interval_hours: pick(random, [2, 6, -1]), skipped_update_version: "v3" });
    } else {
      setOwn(data, "ui", pick(random, ["broken", null, []]));
    }
  }
  return { text: random() < 0.7 ? JSON.stringify(data, null, 2) : JSON.stringify(data) };
}

// ─── Cases ───────────────────────────────────────────────────────────────────

const cases = [];
for (let index = 0; index < 330; index += 1) {
  const dir = join(root, `case-${index}`);
  const home = join(dir, "home");
  const codex = join(dir, "codex");
  mkdirSync(home, { recursive: true });
  const codexIsFile = random() < 0.04;
  if (codexIsFile) {
    mkdirSync(dir, { recursive: true });
    writeFileSync(codex, "blocked");
  } else {
    mkdirSync(codex, { recursive: true });
  }
  Object.assign(process.env, { HOME: home, USERPROFILE: home, CODEX_HOME: codex });
  const settingsFile = join(home, ".ubume-settings.json");
  const legacyFile = join(home, ".codexa-settings.json");
  const configFile = join(codex, "config.toml");

  const initial = {
    codexIsFile,
    settings: settingsState(),
    legacy: random() < 0.45 ? { text: settingsText() } : random() < 0.2 ? pick(random, ODD_SETTINGS) : null,
    config: codexIsFile ? null : pick(random, TOML_STATES),
  };
  writeState(settingsFile, initial.settings);
  writeState(legacyFile, initial.legacy);
  if (!codexIsFile) writeState(configFile, initial.config);

  const persistence = await import(`${PERSISTENCE}?case=${index}`);
  let held: Record<string, any> | null = null;
  const steps = [];
  const count = int(random, 1, 7);
  for (let number = 0; number < count; number += 1) {
    const roll = number === 0 ? random() * 0.6 : random();
    let step: Record<string, unknown>;
    if (roll < 0.3) {
      held = persistence.loadSettings();
      step = { op: "load", result: JSON.stringify(held) };
    } else if (roll < 0.55) {
      const settings =
        held && random() < 0.8 ? editSettings(held) : persistence.parseSettingsData(settingsData(random));
      persistence.saveSettings(settings);
      held = settings;
      step = { op: "save", settings: JSON.stringify(settings) };
    } else if (roll < 0.75) {
      const state = externalState(settingsFile);
      writeState(settingsFile, state);
      step = { op: "external", state };
    } else if (roll < 0.92) {
      const mode = pick(random, ["suggest", "auto-edit", "full-auto"]);
      const planMode = random() < 0.5;
      persistence.saveRuntimeModePreference(mode, planMode);
      step = { op: "mode", mode, planMode };
    } else {
      const state = pick(random, TOML_STATES);
      if (!codexIsFile) writeState(configFile, state);
      step = { op: "toml", state: codexIsFile ? null : state };
    }
    steps.push({
      ...step,
      settings_file: readState(settingsFile),
      legacy_file: readState(legacyFile),
      config_file: codexIsFile ? null : readState(configFile),
      home: listing(home),
      codex: listing(codex),
    });
  }
  cases.push({ initial, steps });
  rmSync(dir, { recursive: true, force: true });
}

// Cases aimed at the three-way merge inside a custom theme: this copy loads a theme, another
// copy edits it on disk, then this copy saves its own edit of it. Theme keys include the
// names JavaScript treats specially.

function themeObject(): Record<string, unknown> {
  for (;;) {
    const theme = customTheme(random);
    if (typeof theme === "object" && theme !== null && !Array.isArray(theme)) return theme as Record<string, unknown>;
  }
}

function editTheme(theme: Record<string, unknown>): void {
  for (let count = int(random, 1, 3); count > 0; count -= 1) {
    const roll = random();
    const keys = Object.keys(theme);
    if (roll < 0.25 && keys.length > 0) {
      delete theme[pick(random, keys)];
      continue;
    }
    const key = pick(random, THEME_KEYS);
    const inner = Object.hasOwn(theme, key) ? theme[key] : undefined;
    if (roll < 0.5 && typeof inner === "object" && inner !== null && !Array.isArray(inner)) {
      setOwn(inner as Record<string, unknown>, pick(random, THEME_KEYS), pick(random, ["#111", 2, null, { z: 1 }]));
    } else {
      setOwn(theme, key, pick(random, ["#222", "magenta", 4, null, true, { a: "#333" }, themeObject()]));
    }
  }
}

const themeCases = [];
for (let index = 0; index < 260; index += 1) {
  const dir = join(root, `theme-case-${index}`);
  const home = join(dir, "home");
  const codex = join(dir, "codex");
  mkdirSync(home, { recursive: true });
  mkdirSync(codex, { recursive: true });
  Object.assign(process.env, { HOME: home, USERPROFILE: home, CODEX_HOME: codex });
  const settingsFile = join(home, ".ubume-settings.json");
  const legacyFile = join(home, ".codexa-settings.json");
  const configFile = join(codex, "config.toml");
  const start: Record<string, unknown> = {};
  const ui: Record<string, unknown> = { theme: "custom" };
  setOwn(ui, "custom_theme", themeObject());
  setOwn(start, "ui", ui);
  if (random() < 0.3) setOwn(start, pick(random, ["future", "__proto__", "5"]), { keep: true });
  const initial = { codexIsFile: false, settings: { text: JSON.stringify(start, null, 2) }, legacy: null, config: null };
  writeState(settingsFile, initial.settings);

  const persistence = await import(`${PERSISTENCE}?theme-case=${index}`);
  const steps = [];
  const record = (step: Record<string, unknown>) =>
    steps.push({
      ...step,
      settings_file: readState(settingsFile),
      legacy_file: readState(legacyFile),
      config_file: readState(configFile),
      home: listing(home),
      codex: listing(codex),
    });
  let held = persistence.loadSettings();
  record({ op: "load", result: JSON.stringify(held) });
  for (let round = int(random, 1, 3); round > 0; round -= 1) {
    const disk = JSON.parse(readFileSync(settingsFile, "utf8"));
    const diskTheme = disk?.ui?.custom_theme;
    if (typeof diskTheme === "object" && diskTheme !== null && !Array.isArray(diskTheme)) editTheme(diskTheme);
    const state = { text: JSON.stringify(disk, null, 2) };
    writeState(settingsFile, state);
    record({ op: "external", state });
    const next = JSON.parse(JSON.stringify(held));
    if (typeof next.ui.customTheme === "object" && next.ui.customTheme !== null && !Array.isArray(next.ui.customTheme)) {
      editTheme(next.ui.customTheme);
    } else {
      next.ui.customTheme = themeObject();
    }
    persistence.saveSettings(next);
    held = next;
    record({ op: "save", settings: JSON.stringify(next) });
  }
  held = persistence.loadSettings();
  record({ op: "load", result: JSON.stringify(held) });
  themeCases.push({ initial, steps });
  rmSync(dir, { recursive: true, force: true });
}

// The file a first save of the defaults with the purple theme leaves, and what the reference
// reads back from it: the Rust test reads this file and must write the same bytes.
const interopDir = join(root, "interop");
mkdirSync(join(interopDir, "home"), { recursive: true });
Object.assign(process.env, { HOME: join(interopDir, "home"), USERPROFILE: join(interopDir, "home"), CODEX_HOME: join(interopDir, "codex") });
const first = await import(`${PERSISTENCE}?case=interop-save`);
const purple = first.getDefaultSettings();
purple.ui.theme = "purple";
first.saveSettings(purple);
const written = readFileSync(join(interopDir, "home", ".ubume-settings.json"), "utf8");
const second = await import(`${PERSISTENCE}?case=interop-load`);
const interop = { written, loaded: JSON.stringify(second.loadSettings()) };

writeGolden("core", "config_files_disk.json", { runtime: runtimeInfo(), cases, interop });
writeGolden("core", "config_files_disk_themes.json", { runtime: runtimeInfo(), cases: themeCases });

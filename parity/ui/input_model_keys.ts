/**
 * Goldens for the composer's key handling: the key-to-action map over random key events and
 * composer states, the raw escape-sequence tests, history search steps, slash-command
 * suggestions, Enter resolution, and the screen-to-focus mapping.
 */
import { load, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { assertWellFormed, int, pick, randomText } from "./input_model_corpus.ts";

const keymap = await load("src/ui/chrome/composer/composerKeymap.ts");
const { stepHistorySearch } = await load("src/ui/chrome/composer/historySearch.ts");
const { getSlashCommandSuggestions, SLASH_COMMANDS } = await load("src/ui/input/slashCommands.ts");
const { resolveSubmit } = await load("src/ui/chrome/composer/composerEditing.ts");
const { FOCUS_IDS, getFocusTargetForScreen } = await load("src/ui/input/focus.ts");

const random = rng(31_337);
const chance = (probability: number) => random() < probability;

// ── Key map ────────────────────────────────────────────────────────────────────────────────
const KEY_FIELDS = [
  "upArrow", "downArrow", "leftArrow", "rightArrow", "pageDown", "pageUp", "home", "end", "return", "escape", "ctrl",
  "shift", "tab", "backspace", "delete", "meta", "super", "hyper", "capsLock", "numLock",
];
const INPUTS = [
  "", "a", "b", "c", "e", "f", "g", "j", "k", "l", "n", "o", "p", "q", "r", "s", "t", "u", "v", "w", "x", "y", "_",
  "\x1f", "\n", "\r", "\b", "\x7f", "\x1b", "\t", " ", "hello", "😀", "字", "[200~", "\x1b[A", "ab", "A", "O", "P",
];
const keys = Array.from({ length: 6000 }, () => {
  const key: Record<string, boolean> = {};
  const density = pick(random, [0.02, 0.05, 0.1, 0.3]);
  for (const field of KEY_FIELDS) key[field] = chance(density);
  const input = pick(random, INPUTS);
  const ctx = {
    mouseEvent: chance(0.03),
    backtabEvent: chance(0.03),
    ctrlMEvent: chance(0.03),
    ctrlAltPEvent: chance(0.03),
    searchQuery: chance(0.06) ? pick(random, ["", "git"]) : null,
    fileSuggestionCount: chance(0.2) ? int(random, 1, 4) : 0,
    fileQuery: chance(0.2) ? pick(random, ["", "sr"]) : undefined,
    showSuggestions: chance(0.25),
    suggestionCount: chance(0.5) ? int(random, 0, 5) : 0,
    chord: chance(0.1),
  };
  const pressed = KEY_FIELDS.filter((field) => key[field]);
  return { input, pressed, ctx: { ...ctx, fileQuery: ctx.fileQuery ?? null }, action: keymap.composerKeymap(input, key, ctx) };
});

// ── Raw sequences ──────────────────────────────────────────────────────────────────────────
const raws = [
  "", "\b", "\x08", "\x7f", "\x1b\x7f", "\x1b[3~", "\x1b[3;5~", "\x1b[3;~", "\x1b[3;12~", "\x1b[3~x", "x\x1b[3~",
  "\x1b[Z", "a\x1b[Z", "\x1b[1;2Z", "\x1b[9;2u", "\x1b[27;2;9~", "\x1b[109;5u", "\x1b[109;5ux", "\x1b\x10", "x\x1b\x10",
  "\x1b[112;7u", "\x1b[112;8u", "\x1b[112;9u", "\x1b[200~", "[200~", "\x1b[201~", "[201~", "\x1b[3;١~", "\x7f\x7f",
  "\x1b[3;5~\n", "\x1b[109;5u\n",
  ...Array.from({ length: 300 }, () => randomText(random, int(random, 1, 3), [
    "\x1b", "[", "3", ";", "5", "~", "Z", "1", "2", "9", "u", "\x7f", "\b", "109", "112", "7", "8", "\x10", "27", "200~", "201~", "a",
  ])),
];
const rawCases = raws.map((raw) => ({
  raw,
  deleteIntent: keymap.resolveDeleteIntentFromRawInput(raw),
  backtab: keymap.isBacktabSequence(raw),
  ctrlM: keymap.CTRL_M_ESCAPE_SEQUENCE.test(raw),
  ctrlAltP: keymap.CTRL_ALT_P_ESCAPE_SEQUENCE.test(raw),
  pasteStart: keymap.BRACKETED_PASTE_START.exec(raw)?.index ?? null,
  pasteEnd: keymap.BRACKETED_PASTE_END.exec(raw)?.index ?? null,
}));

// ── History search ─────────────────────────────────────────────────────────────────────────
const HISTORY_POOL = ["git status", "npm test", "git log --oneline", "ship it 🚀", "ΣΑΣ", "İ", "字字", "é", "", "GIT"];
const history = Array.from({ length: 1500 }, () => {
  const items = Array.from({ length: int(random, 0, 6) }, () => pick(random, HISTORY_POOL));
  const state = { query: randomText(random, int(random, 0, 3), ["g", "i", "t", "🚀", "Σ", "字", "é", " ", "S"]), offset: int(random, 0, 4) };
  const key = {
    escape: chance(0.08),
    return: chance(0.08),
    ctrl: chance(0.25),
    meta: chance(0.1),
    backspace: chance(0.2),
  };
  const input = pick(random, ["", "r", "x", "g", "🚀", "it", "Σ"]);
  return { items, state, input, key, step: stepHistorySearch(state, input, key, items) };
});

// ── Slash commands and Enter ───────────────────────────────────────────────────────────────
const prefixes = new Set<string>(["", "/", "/US", "/Pref", "/PROVIDER", "/setting", "/x", "model", "/mode ", "/İ"]);
for (const command of SLASH_COMMANDS) {
  for (const name of [command.cmd, ...(command.aliases ?? [])])
    for (let length = 1; length <= name.length; length += 1) prefixes.add(name.slice(0, length));
}
const slash = [...prefixes].map((prefix) => ({
  prefix,
  suggestions: getSlashCommandSuggestions(prefix).map((command: { cmd: string }) => command.cmd),
}));

const submitValues = [
  "", "   ", "\\", "a\\", "first\\rest", "/mo", "/model", "/MODEL", "/provider", "/providers", "/ settings", " /model ",
  "/mode", "/models", "/zzz", "hello", "\t", "/setting", "/sett", "　", "﻿/help", "/help\n", "😀\\",
  ...Array.from({ length: 300 }, () => randomText(random, int(random, 0, 4), ["/", "mo", "del", "\\", " ", "a", "set", "ting", "\n", "😀", "MO"])),
];
const submit = Array.from({ length: 2500 }, () => {
  const value = pick(random, submitValues);
  const offsets = [0];
  for (const char of value) offsets.push(offsets.at(-1)! + char.length);
  const cursor = pick(random, offsets);
  const suggestionSource = chance(0.7) ? value.trim() : pick(random, ["/", "/mo", "/se", "/pro", ""]);
  const suggestions = getSlashCommandSuggestions(suggestionSource);
  const showSuggestions = chance(0.6);
  const selectedIndex = int(random, 0, 6);
  return {
    value,
    cursor,
    suggestionSource,
    showSuggestions,
    selectedIndex,
    resolution: resolveSubmit({ draft: { value, cursor }, showSuggestions, suggestions, selectedIndex }),
  };
});

// ── Focus ──────────────────────────────────────────────────────────────────────────────────
const screens = [
  "main", "resume-picker", "external-session-viewer", "saved-session-viewer", "resume-workspace", "workbench-panel",
  "model-picker", "mode-picker", "provider-picker", "provider-setup", "auth-panel", "reasoning-picker", "theme-picker",
  "preferences", "startup-logo-picker", "startup-animation-picker", "startup-header-picker", "startup-rendering-picker",
  "settings-panel", "permissions-panel", "permissions-approval-picker", "permissions-sandbox-picker",
  "permissions-network-picker", "permissions-add-writable-root", "permissions-remove-writable-root",
  "import-confirmation", "tool-approval", "update-prompt", "usage-panel", "unknown-screen", "",
];
const focus = screens.map((screen) => ({ screen, target: getFocusTargetForScreen(screen) }));

const golden = {
  runtime: runtimeInfo(),
  constants: {
    pasteChunkCandidateMin: keymap.PASTE_CHUNK_CANDIDATE_MIN,
    pasteChunkSettleMs: keymap.PASTE_CHUNK_SETTLE_MS,
  },
  keys,
  rawCases,
  history,
  slashCommands: SLASH_COMMANDS,
  slash,
  submit,
  focusIds: FOCUS_IDS,
  focus,
};
assertWellFormed(golden);
writeGolden("ui", "input_model_keys.json", golden);

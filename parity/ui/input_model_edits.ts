/**
 * Goldens for long composer editing sessions: seeded random scripts of thousands of edits
 * (typing, pastes, chips, cursor and word movement, line and vertical movement with a sticky
 * column, readline kill and yank, undo, history search, Enter resolution, file and command
 * completion) driven through the reference's editing functions the way the composer drives
 * them. After every step the full draft, the sticky column, the viewport and the rendered
 * cursor row window are recorded.
 */
import { load, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { assertWellFormed, FRAGMENTS, int, pick, pinClock, randomText } from "./input_model_corpus.ts";

pinClock();
const buffer = await load("src/ui/input/inputBuffer.ts");
const pasted = await load("src/ui/input/pastedContent.ts");
const editing = await load("src/ui/chrome/composer/composerEditing.ts");
const { stepHistorySearch } = await load("src/ui/chrome/composer/historySearch.ts");
const { getSlashCommandSuggestions } = await load("src/ui/input/slashCommands.ts");

const random = rng(5_202_612);
const chance = (probability: number) => random() < probability;

const HISTORY = ["git status", "npm test", "git log --oneline", "ship it 🚀", "ΣΑΣ", "字字 é", "/model gpt", "multi\nline\nentry"];
const TYPED = FRAGMENTS.filter((fragment) => Array.from(fragment).length <= 2);
const OPS: [string, number][] = [
  ["type", 30], ["paste", 4], ["chip", 2], ["left", 8], ["right", 8], ["ctrlB", 2], ["ctrlF", 2], ["home", 3],
  ["end", 3], ["ctrlA", 1], ["ctrlE", 1], ["wordLeft", 4], ["wordRight", 4], ["killW", 2], ["killU", 1], ["killK", 1],
  ["yank", 2], ["undo", 4], ["backspace", 9], ["delete", 4], ["rawBackspace", 1], ["newline", 3], ["up", 5],
  ["down", 5], ["submit", 3], ["typeCommand", 2], ["typeBackslash", 1], ["acceptFile", 1], ["acceptCommand", 1], ["search", 1], ["resize", 1],
];
const totalWeight = OPS.reduce((sum, [, weight]) => sum + weight, 0);
function pickOp(): string {
  let roll = random() * totalWeight;
  for (const [name, weight] of OPS) {
    roll -= weight;
    if (roll < 0) return name;
  }
  return "type";
}

function runScript(width: number, length: number) {
  const undo = new buffer.InputUndo();
  let value = "";
  let cursor = 0;
  let desired: number | undefined;
  let kill = "";
  let now = 1_000_000;
  let scrollRow = 0;
  let editorWidth = width;
  const steps: unknown[] = [];

  const commit = (nextValue: string, nextCursor: number) => {
    const normalizedValue = buffer.normalizeInputText(nextValue);
    const normalizedCursor = buffer.normalizeCursorOffset(normalizedValue, nextCursor);
    undo.record({ value, cursor }, { value: normalizedValue, cursor: normalizedCursor }, now);
    value = normalizedValue;
    cursor = normalizedCursor;
  };
  const insertText = (text: string) => {
    if (!text) return;
    const next = buffer.insertInputText({ value, cursorOffset: cursor, text });
    commit(next.value, next.cursorOffset);
  };
  const insertPaste = (text: string) => {
    const pastedText = buffer.normalizeInputText(text);
    if (pasted.isLargePaste(pastedText)) insertText(pasted.createPastedContentToken(pastedText));
    else insertText(pastedText);
  };

  for (let index = 0; index < length; index += 1) {
    now += pick(random, [0, 5, 30, 100, 599, 600, 601, 2000]);
    let op = pickOp();
    if (buffer.normalizeInputText(value).length > 260 && chance(0.5)) op = pick(random, ["killU", "killK", "backspace", "submit"]);
    const step: Record<string, unknown> = { op, now };
    const draft = { value, cursor };
    switch (op) {
      case "type": {
        const text = chance(0.9) ? pick(random, TYPED) : randomText(random, int(random, 1, 3));
        step.text = text;
        desired = undefined;
        insertText(text);
        break;
      }
      case "typeCommand":
      case "typeBackslash": {
        const text = op === "typeBackslash" ? "\\" : pick(random, ["/mo", "/pro", "/provider", "/model", "/setting", "/xyz", "/", "/us", "/MO", "/sett"]);
        step.text = text;
        desired = undefined;
        insertText(text);
        break;
      }
      case "paste": {
        const text = chance(0.15)
          ? randomText(random, 2).repeat(int(random, 500, 700))
          : randomText(random, int(random, 1, 20));
        step.text = text;
        desired = undefined;
        insertPaste(text);
        break;
      }
      case "chip": {
        const name = pick(random, ["a.png", "clipboard-image.png", "😀.png", "src/a.ts", "README.md", "字.txt"]);
        const image = chance(0.5);
        step.image = image;
        step.name = name;
        insertText(
          image
            ? pasted.createImageAttachmentToken({ path: `/tmp/${name}`, name, mediaType: "image/png", bytes: 1 })
            : pasted.createAtomicContentToken(`[File: ${name}]`),
        );
        break;
      }
      case "left":
      case "ctrlB":
        desired = undefined;
        commit(value, editing.moveDraftLeft(value, cursor));
        break;
      case "right":
      case "ctrlF":
        desired = undefined;
        commit(value, editing.moveDraftRight(value, cursor));
        break;
      case "home":
      case "ctrlA":
        desired = undefined;
        commit(value, buffer.lineBoundary(value, cursor, false));
        break;
      case "end":
      case "ctrlE":
        desired = undefined;
        commit(value, buffer.lineBoundary(value, cursor, true));
        break;
      case "wordLeft":
      case "wordRight":
        desired = undefined;
        commit(value, buffer.wordBoundary(value, cursor, op === "wordLeft" ? -1 : 1));
        break;
      case "killW":
      case "killU":
      case "killK": {
        const next = editing.killDraftText(draft, op.slice(4).toLowerCase());
        kill = next.killed;
        commit(next.value, next.cursor);
        break;
      }
      case "yank":
        insertText(kill);
        break;
      case "undo": {
        const previous = undo.undo();
        if (previous) {
          value = previous.value;
          cursor = previous.cursor;
        }
        break;
      }
      case "backspace": {
        desired = undefined;
        const next = editing.deleteDraftBackward(draft);
        commit(next.value, next.cursor);
        break;
      }
      case "delete":
      case "rawBackspace": {
        desired = undefined;
        const intent = op === "rawBackspace" ? "backspace" : chance(0.5) ? "delete" : null;
        step.intent = intent;
        const next = editing.deleteDraftForward(draft, intent);
        commit(next.value, next.cursor);
        break;
      }
      case "newline":
        insertText("\n");
        break;
      case "up":
      case "down": {
        const next = buffer.verticalCursor(value, cursor, editorWidth, op === "up" ? -1 : 1, desired);
        desired = next.column;
        if (!next.boundary) commit(value, next.cursor);
        else desired = undefined;
        break;
      }
      case "submit": {
        desired = undefined;
        const showSuggestions = value.startsWith("/") && !value.includes(" ");
        const suggestions = getSlashCommandSuggestions(value);
        const selectedIndex = int(random, 0, 5);
        step.selectedIndex = selectedIndex;
        const resolution = editing.resolveSubmit({ draft, showSuggestions, suggestions, selectedIndex });
        step.resolution = resolution.kind;
        if (resolution.kind === "continue-line" || resolution.kind === "complete-command") {
          commit(resolution.draft.value, resolution.draft.cursor);
        } else if (resolution.kind === "submit") {
          value = "";
          cursor = 0;
        }
        break;
      }
      case "acceptFile": {
        desired = undefined;
        const match = /@([^\s@]*)$/u.exec(value.slice(0, cursor));
        if (match) {
          const token = pasted.createAtomicContentToken(`[File: ${match[1] || "x"}]`);
          const next = editing.insertFileToken(draft, match[1], token);
          commit(next.value, next.cursor);
        }
        break;
      }
      case "acceptCommand": {
        desired = undefined;
        const showSuggestions = value.startsWith("/") && !value.includes(" ");
        const suggestions = getSlashCommandSuggestions(value);
        const selectedIndex = int(random, 0, 4);
        step.selectedIndex = selectedIndex;
        const selected = showSuggestions ? suggestions[selectedIndex]?.cmd : undefined;
        if (selected) {
          const next = editing.completeSlashCommand(selected);
          commit(next.value, next.cursor);
        }
        break;
      }
      case "search": {
        const original = { value, cursor };
        let state = { query: "", offset: 0 };
        const opened = buffer.searchHistory(HISTORY, "");
        if (opened !== undefined) commit(opened, opened.length);
        const keys: unknown[] = [];
        for (let press = 0; press < int(random, 1, 6); press += 1) {
          const kind = pick(random, ["text", "text", "ctrlR", "backspace", "escape", "return", "ctrlX"]);
          const key = { escape: kind === "escape", return: kind === "return", ctrl: kind === "ctrlR" || kind === "ctrlX", meta: false, backspace: kind === "backspace" };
          const input = kind === "text" ? pick(random, ["g", "i", "t", " ", "s", "🚀", "Σ", "字", "e"]) : kind === "ctrlR" ? "r" : kind === "ctrlX" ? "x" : "";
          keys.push({ input, ...key });
          const result = stepHistorySearch(state, input, key, HISTORY);
          if (result.kind === "cancel") {
            commit(original.value, original.cursor);
            break;
          }
          if (result.kind === "accept") break;
          if (result.kind === "update") {
            state = result.state;
            if (result.match !== undefined) commit(result.match, result.match.length);
          }
        }
        step.keys = keys;
        break;
      }
      case "resize":
        editorWidth = pick(random, [1, 2, 3, 5, 8, 13, 21, 40, 80]);
        step.width = editorWidth;
        break;
    }

    const viewport = buffer.createInputViewport({ text: value, cursorOffset: cursor, width: editorWidth, maxVisibleRows: 5, scrollRow });
    scrollRow = viewport.scrollRow;
    const row = viewport.visibleRows[viewport.cursorRow - viewport.scrollRow];
    const window = buffer.createInputRowWindow(row?.text ?? "", editorWidth, viewport.cursorColumn);
    step.after = [value, cursor, desired ?? null, kill, scrollRow, viewport.cursorRow, viewport.cursorColumn, viewport.rows.length,
      window.before, window.current, window.after, window.cursorColumn];
    steps.push(step);
  }
  return { width, steps };
}

const scripts = Array.from({ length: 14 }, () => runScript(pick(random, [4, 7, 12, 20, 33, 60]), 700));
const golden = { runtime: runtimeInfo(), history: HISTORY, scripts };
assertWellFormed(golden);
writeGolden("ui", "input_model_edits.json", golden);
console.log(`steps ${scripts.reduce((sum, script) => sum + script.steps.length, 0)}`);

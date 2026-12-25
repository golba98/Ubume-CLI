/**
 * Goldens for `ubume_ui::input::input_buffer`: every helper of the reference's
 * `src/ui/input/inputBuffer.ts` over a seeded hostile corpus, one function at a time, plus the
 * Unicode facts the editing model leans on (what counts as a word character, what
 * `toLowerCase` does to each scalar).
 */
import { load, rng, runtimeInfo, scalarRanges, writeGolden } from "../lib.ts";
import {
  alignedOffsets,
  allOffsets,
  assertWellFormed,
  FRAGMENTS,
  int,
  pick,
  pinClock,
  randomAligned,
  randomText,
} from "./input_model_corpus.ts";

pinClock();
const buffer = await load("src/ui/input/inputBuffer.ts");
const pasted = await load("src/ui/input/pastedContent.ts");

const random = rng(20261208);
const chance = (probability: number) => random() < probability;

// ── Unicode facts ──────────────────────────────────────────────────────────────────────────
const wordRanges = scalarRanges((cp) => /[\p{L}\p{N}]/u.test(String.fromCodePoint(cp)));
const lowercase: [number, string][] = [];
for (let cp = 0; cp <= 0x10ffff; cp += 1) {
  if (cp >= 0xd800 && cp <= 0xdfff) continue;
  const char = String.fromCodePoint(cp);
  if (char.toLowerCase() !== char) lowercase.push([cp, char.toLowerCase()]);
}
const lowercaseStrings = [
  "Σ", "ΑΣ", "ΑΣ ", "ΑΣΑ", "Α.Σ", "ΑΣ.", "ΆΣ", "ΣΑΣ ΣΑΣ", "İstanbul", "ẞ", "ǅ", "ÅNGSTRÖM", "Ⅻ",
  "GIT STATUS", "Ship It 🚀", "ΑΣ́", "ΑΣ­", "Ａ", "𐐀", "ΑΣ1", "1Σ", "aΣb", "aΣ", "a'Σ", "a'Σ'",
];
const sigmaFragments = ["Σ", "Σ", "Σ", "a", "A", "'", "\u0345", "\u0301", ".", " ", "1", "ǅ", "ᾼ", "\u00ad", "ʰ", "\u200d", "😀", "ß", "İ", ":", "\u05f4", "ꭜ", "ⓐ", "Ⓐ", "\u{1e94b}"];
for (let index = 0; index < 600; index += 1) lowercaseStrings.push(randomText(random, int(random, 1, 7), sigmaFragments));
const lowercaseContext = lowercaseStrings.map((text) => ({ text, lower: text.toLowerCase() }));

// ── Normalizing ────────────────────────────────────────────────────────────────────────────
const fixedTexts = [
  "", "a\r\nb\rc", "[<0;26;24M[<0;26;24m", "text[<0;26;24Mmore", "\x1b[<0;83;19M", "\x1b[<64;83;19m",
  "hello\x1b[<0;83;19M", "hello[<64;83;19Mworld", "[<0;83;19", "[<a;1;2M", "[<١;1;2M", "\x1b[31mred\x1b[0m",
  "tab\there", "\x1b]0;t\x07x", "\x1b[<0;1;2M\x1b[<0;1;2M", "\x1b\x1b[<0;1;2M", "[<<0;1;2M",
];
const texts = [...fixedTexts, ...Array.from({ length: 400 }, () => randomText(random, int(random, 1, 14)))];
const normalize = texts.map((text) => ({
  text,
  normalized: buffer.normalizeInputText(text),
  stripped: buffer.stripMouseEscapes(text),
}));

// ── Cursor movement over every offset ──────────────────────────────────────────────────────
const cursorTexts = [
  "", "A😀B", "😀", "😀😀", "é", "👩‍💻x", "🇯🇵🇯🇵", "\u{10eeee}̅",
  ...Array.from({ length: 120 }, () => randomText(random, int(random, 1, 8))),
];
const cursor = cursorTexts.map((text) => {
  const offsets = [...allOffsets(text), text.length + 1, text.length + 7];
  return {
    text,
    offsets,
    normalized: offsets.map((offset) => buffer.normalizeCursorOffset(text, offset)),
    left: offsets.map((offset) => buffer.moveCursorLeft(text, offset)),
    right: offsets.map((offset) => buffer.moveCursorRight(text, offset)),
  };
});

// ── Insert and delete ──────────────────────────────────────────────────────────────────────
const edits = Array.from({ length: 1500 }, () => {
  const value = randomText(random, int(random, 0, 8));
  const offsets = [...allOffsets(value), value.length + 3];
  const cursorOffset = pick(random, offsets);
  const text = chance(0.6) ? pick(random, FRAGMENTS) : randomText(random, int(random, 0, 5));
  return {
    value,
    cursorOffset,
    text,
    inserted: buffer.insertInputText({ value, cursorOffset, text }),
    backward: buffer.deleteInputBackward({ value, cursorOffset }),
    forward: buffer.deleteInputForward({ value, cursorOffset }),
  };
});

// ── Wrapping, cursor location and the viewport ─────────────────────────────────────────────
const proseFragments = [
  ...FRAGMENTS, " ", " ", " ", "word", "longerword", "supercalifragilistic", "a b c", "  ", "\n",
];
const wrap = Array.from({ length: 450 }, () => {
  const text = randomText(random, int(random, 0, 20), proseFragments);
  const width = pick(random, [0, 1, 2, 3, 4, 5, 6, 8, 10, 13, 20, 40, 80]);
  const rows = buffer.wrapInputRows(text, width);
  const normalized = buffer.normalizeInputText(text);
  const offsets = [...alignedOffsets(normalized), normalized.length + 2];
  return {
    text,
    width,
    rows,
    located: offsets.map((offset) => ({ offset, ...buffer.locateCursor(rows, offset) })),
  };
});

const clamp = Array.from({ length: 800 }, () => {
  const scrollRow = int(random, 0, 30);
  const cursorRow = int(random, 0, 30);
  const visible = int(random, 0, 10);
  const total = chance(0.2) ? null : int(random, 0, 40);
  return {
    scrollRow,
    cursorRow,
    visible,
    total,
    result:
      total === null
        ? buffer.clampScrollToCursor(scrollRow, cursorRow, visible)
        : buffer.clampScrollToCursor(scrollRow, cursorRow, visible, total),
  };
});

const viewport = Array.from({ length: 650 }, () => {
  const text = buffer.normalizeInputText(randomText(random, int(random, 0, 25), proseFragments));
  const cursorOffset = chance(0.1) ? text.length + int(random, 1, 5) : randomAligned(random, text);
  const width = pick(random, [1, 2, 3, 5, 8, 12, 20, 33, 60]);
  const maxVisibleRows = int(random, 0, 6);
  const scrollRow = chance(0.3) ? null : int(random, 0, 12);
  const params = { text, cursorOffset, width, maxVisibleRows, ...(scrollRow === null ? {} : { scrollRow }) };
  return { text, cursorOffset, width, maxVisibleRows, scrollRow, result: buffer.createInputViewport(params) };
});

const layout = Array.from({ length: 302 }, (_, width) => ({ width, ...buffer.getComposerRowLayout(width) }));

// ── Row windows ────────────────────────────────────────────────────────────────────────────
const windowFragments = FRAGMENTS.filter((fragment) => !/[\n\r]/.test(fragment));
const windowTexts = [
  "", "abcd", "abcdefgh", "字字字", "ééé", "👩‍💻👩‍💻👩‍💻", "😀abc", "⁣︁⁣abc", "字",
  "éx", "👩‍💻x", "​​", "a​b", "️", "\x1b[31mx",
  ...Array.from({ length: 300 }, () => randomText(random, int(random, 0, 12), windowFragments)),
];
const rowWindow: unknown[] = [];
for (const text of windowTexts) {
  const total = buffer.locateCursor(buffer.wrapInputRows(text, 100000), text.length).column;
  for (let sample = 0; sample < 6; sample += 1) {
    const width = pick(random, [0, 1, 2, 3, 4, 5, 8, 13]);
    const kind = pick(random, ["none", "int", "int", "int", "half", "beyond"]);
    const cursorColumn =
      kind === "none"
        ? undefined
        : kind === "int"
          ? int(random, 0, total)
          : kind === "half"
            ? total / 2
            : total + int(random, 1, 4);
    rowWindow.push({
      text,
      width,
      cursorColumn: cursorColumn ?? null,
      result: buffer.createInputRowWindow(text, width, cursorColumn),
    });
  }
}

// ── Line and word boundaries ───────────────────────────────────────────────────────────────
const token = pasted.createAtomicContentToken("[Pasted Content 3,000 chars]");
const image = pasted.createImageAttachmentToken({ path: "/tmp/a.png", name: "a.png", mediaType: "image/png", bytes: 1 });
const boundaryFragments = [...FRAGMENTS, token, image, " ", "word", "  ", "\n"];
const boundaryTexts = [
  "", "one two three", "  lead", "trail  ", "a\nb\n\nc", `a${token}b`, `x ${image} y`, "😀 😀", "foo_bar-baz",
  ...Array.from({ length: 160 }, () => randomText(random, int(random, 1, 10), boundaryFragments)),
];
const boundaries = boundaryTexts.map((value) => {
  const offsets = [...allOffsets(value), value.length + 2];
  return {
    value,
    offsets,
    lineStart: offsets.map((offset) => buffer.lineBoundary(value, offset, false)),
    lineEnd: offsets.map((offset) => buffer.lineBoundary(value, offset, true)),
    wordLeft: offsets.map((offset) => buffer.wordBoundary(value, offset, -1)),
    wordRight: offsets.map((offset) => buffer.wordBoundary(value, offset, 1)),
    bigWordLeft: offsets.map((offset) => buffer.wordBoundary(value, offset, -1, true)),
    bigWordRight: offsets.map((offset) => buffer.wordBoundary(value, offset, 1, true)),
  };
});

// ── Vertical movement ──────────────────────────────────────────────────────────────────────
const vertical: unknown[] = [];
for (let sample = 0; sample < 200; sample += 1) {
  const value = buffer.normalizeInputText(randomText(random, int(random, 0, 18), [...boundaryFragments, ...proseFragments]));
  const width = pick(random, [1, 2, 3, 4, 6, 9, 14, 30]);
  for (const cursorOffset of alignedOffsets(value)) {
    if (!chance(0.5)) continue;
    const direction = chance(0.5) ? -1 : 1;
    const desiredColumn = chance(0.6) ? undefined : int(random, 0, width + 2);
    vertical.push({
      value,
      cursor: cursorOffset,
      width,
      direction,
      desiredColumn: desiredColumn ?? null,
      result: buffer.verticalCursor(value, cursorOffset, width, direction, desiredColumn),
    });
  }
}

// ── Undo ───────────────────────────────────────────────────────────────────────────────────
const undoScripts = Array.from({ length: 150 }, () => {
  const undo = new buffer.InputUndo();
  let now = int(random, 0, 5000);
  let current = { value: "", cursor: 0 };
  const steps: unknown[] = [];
  for (let step = 0; step < int(random, 10, 160); step += 1) {
    now += pick(random, [0, 1, 50, 200, 599, 600, 601, 1000, 5000]);
    if (chance(0.15)) {
      const previous = undo.undo();
      steps.push({ op: "undo", result: previous ?? null });
      if (previous) current = previous;
      continue;
    }
    const before = chance(0.1) ? { value: randomText(random, 2), cursor: int(random, 0, 3) } : current;
    let after: { value: string; cursor: number };
    const kind = pick(random, ["type", "type", "type", "type", "same", "delete", "paste", "astral"]);
    if (kind === "type") after = { value: `${before.value}${pick(random, ["a", "b", " ", "é"])}`, cursor: before.cursor + 1 };
    else if (kind === "astral") after = { value: `${before.value}😀`, cursor: before.cursor + 2 };
    else if (kind === "same") after = { value: before.value, cursor: int(random, 0, before.value.length) };
    else if (kind === "delete") after = { value: before.value.slice(0, -1), cursor: Math.max(0, before.cursor - 1) };
    else after = { value: `${before.value}${randomText(random, 3)}`, cursor: before.cursor + 3 };
    if (!after.value.isWellFormed()) after = { value: before.value, cursor: before.cursor };
    undo.record(before, after, now);
    steps.push({ op: "record", before, after, now });
    current = after;
  }
  return steps;
});

// ── History search ─────────────────────────────────────────────────────────────────────────
const historyPool = [
  "git status", "npm test", "git log --oneline", "ship it 🚀", "GIT PUSH", "İstanbul", "ΣΑΣ", "σας", "ẞtraße",
  "", "  ", "字字", "é", "Ünïcödé", "/model gpt", "fix bug", "FIX BUG", "ǅemal",
];
const queries = ["", "git", "GIT", "g", "t", "🚀", "i̇", "i", "İ", "σας", "ΣΑΣ", "ς", "ss", "ß", "字", "é", "ü", "Ü", "x", " ", "ǆ", "ǅ", "fix"];
const history = Array.from({ length: 400 }, () => {
  const items = Array.from({ length: int(random, 0, 8) }, () => pick(random, historyPool));
  const query = pick(random, queries);
  const offset = int(random, 0, 4);
  return { history: items, query, offset, match: buffer.searchHistory(items, query, offset) ?? null };
});

const golden = {
  runtime: runtimeInfo(),
  wordRanges,
  lowercase,
  lowercaseContext,
  normalize,
  cursor,
  edits,
  wrap,
  clamp,
  viewport,
  layout,
  rowWindow,
  boundaries,
  vertical,
  undoScripts,
  history,
  chrome: buffer.COMPOSER_ROW_CHROME,
};
assertWellFormed(golden);
writeGolden("ui", "input_model_buffer.json", golden);

/**
 * Goldens for `ubume_layout`: element trees rendered by the reference's React and Ink, with
 * the Yoga layout of every node, Ink's `renderToString` output and the struck-through text of
 * each row; and Ink's text measure function at fractional and undefined widths.
 *
 * Trees are JSON: `{t: "box" | "text" | "static", p: {Ink props}, c: [children]}`, where a
 * text's children are strings or nested texts and a static's children are its rendered items.
 * The Rust replay builds the same tree with the builder API from these props.
 */
import { int, oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

process.env.FORCE_COLOR = "3";
delete process.env.DEV;

const React = (await import(oracle("node_modules/react/index.js"))).default;
const chalk = (await import(oracle("node_modules/chalk/source/index.js"))).default;
chalk.level = 3;
const Yoga = (await import(oracle("node_modules/yoga-layout/dist/src/index.js"))).default;
const { LegacyRoot } = await import(oracle("node_modules/react-reconciler/constants.js"));
const reconciler = (await import(oracle("node_modules/ink/build/reconciler.js"))).default;
const renderer = (await import(oracle("node_modules/ink/build/renderer.js"))).default;
const { createNode } = await import(oracle("node_modules/ink/build/dom.js"));
const renderToString = (await import(oracle("node_modules/ink/build/render-to-string.js"))).default;
const Box = (await import(oracle("node_modules/ink/build/components/Box.js"))).default;
const Text = (await import(oracle("node_modules/ink/build/components/Text.js"))).default;
const Static = (await import(oracle("node_modules/ink/build/components/Static.js"))).default;
const measureText = (await import(oracle("node_modules/ink/build/measure-text.js"))).default;
const wrapText = (await import(oracle("node_modules/ink/build/wrap-text.js"))).default;
const { styledCharsFromTokens, tokenize } = await import(oracle("node_modules/@alcalzone/ansi-tokenize/build/index.js"));

// biome-ignore lint/suspicious/noExplicitAny: tree JSON is loosely typed.
type Json = any;

function toReact(node: Json): Json {
  if (typeof node === "string") return node;
  if (node.t === "static") {
    const render = (item: Json, index: number) => React.cloneElement(toReact(item), { key: String(index) });
    return React.createElement(Static, { items: node.c ?? [] }, render);
  }
  const children = (node.c ?? []).map(toReact);
  return React.createElement(node.t === "box" ? Box : Text, node.p, ...children);
}

function hasStatic(node: Json): boolean {
  return typeof node !== "string" && (node.t === "static" || (node.c ?? []).some(hasStatic));
}

/** `renderToString`, keeping the root node to read the layout of every node before teardown. */
/** Sizes past this are Yoga's float blow-ups; Ink would spend minutes filling such a buffer. */
const DRAWABLE = 2000;

type Rendered = {
  layout: number[][];
  liveLayout: number[][];
  output: string | null;
  staticOutput: string;
  staticRows: number;
  liveRows: number;
};

function walkLayout(rootNode: Json): number[][] {
  const layout: number[][] = [];
  const walk = (node: Json) => {
    if (node.yogaNode) {
      const y = node.yogaNode;
      layout.push([y.getComputedLeft(), y.getComputedTop(), y.getComputedWidth(), y.getComputedHeight()]);
    }
    for (const child of node.childNodes ?? []) if (child.nodeName !== "#text" && child.nodeName !== "ink-virtual-text") walk(child);
  };
  walk(rootNode);
  return layout;
}

const isDrawable = (layout: number[][]) =>
  layout.every((box) => box.every((value) => Number.isNaN(value) || Math.abs(value) < DRAWABLE));

function renderWithLayout(tree: Json, columns: number): Rendered {
  const rootNode = createNode("ink-root");
  rootNode.onComputeLayout = () => {
    rootNode.yogaNode.setWidth(columns);
    rootNode.yogaNode.calculateLayout(undefined, undefined, Yoga.DIRECTION_LTR);
  };
  // As `renderToString` does: keep the static output of each immediate render. The first
  // one comes from the commit that still holds the `<Static>` items, so its layout is the
  // layout of the tree as written.
  let firstLayout: number[][] | null = null;
  let staticOutput = "";
  let staticRows = 0;
  let failure: unknown;
  // An error thrown here would escape React's commit and leave the reconciler unusable for
  // the trees after this one, so it is kept and thrown once the tree is torn down.
  rootNode.onImmediateRender = () => {
    try {
      immediateRender();
    } catch (error) {
      failure ??= error;
    }
  };
  const immediateRender = () => {
    const layout = walkLayout(rootNode);
    const drawable = isDrawable(layout);
    firstLayout ??= layout;
    if (!drawable) return;
    const rendered = renderer(rootNode, false).staticOutput;
    if (rendered && rendered !== "\n") {
      staticOutput += rendered;
      staticRows += rootNode.staticNode.yogaNode.getComputedHeight();
    }
  };
  const container = reconciler.createContainer(
    rootNode, LegacyRoot, null, false, null, "layout-parity",
    (error: unknown) => { failure ??= error; }, () => {}, () => {}, () => {},
  );
  reconciler.updateContainerSync(toReact(tree), container, null, () => {});
  reconciler.flushSyncWork();
  if (failure) {
    reconciler.updateContainerSync(null, container, null, () => {});
    reconciler.flushSyncWork();
    rootNode.yogaNode.free();
    throw failure;
  }
  const finalLayout = walkLayout(rootNode);
  const layout = firstLayout ?? finalLayout;
  // The live output is drawn once the `<Static>` items are gone, as `renderToString` draws it.
  const output = isDrawable(layout) && isDrawable(finalLayout) ? renderer(rootNode, false).output : null;
  const liveRows = finalLayout[0][3];
  reconciler.updateContainerSync(null, container, null, () => {});
  reconciler.flushSyncWork();
  rootNode.yogaNode.free();
  const normalized = staticOutput.endsWith("\n") ? staticOutput.slice(0, -1) : staticOutput;
  return { layout, liveLayout: finalLayout, output, staticOutput: normalized, staticRows, liveRows };
}

/**
 * Each row's struck-through characters, as the cell tokenizer reads Ink's output. Escape
 * characters left over from sequences a wrap split apart are left out: a terminal never
 * prints them (the cell comparison covers what it does with the rest of such a sequence).
 */
function struck(output: string): string[] {
  return output.split("\n").map((row) =>
    styledCharsFromTokens(tokenize(row))
      .filter((char: Json) => char.styles.some((style: Json) => style.code === "\x1b[9m"))
      .map((char: Json) => char.value.replaceAll("\x1b", ""))
      .join(""),
  );
}

// ── Hostile text ───────────────────────────────────────────────────────────────────────────
// No fragment ends in a digit or a dot: Ink's wrap cache key is `text + String(width) + mode`,
// so such a text could be answered with another text's wrapping (see DIVERGENCES.md).
const fragments = [
  "hello", "world", "a", "ab", "abc", "Hi", "x", "lorem ipsum dolor sit amet", "the quick brown fox jumps",
  "supercalifragilisticexpialidocious", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "word word word",
  "  two leading", "trailing  ", " ", "   ", "a b c d e f g h", "one\ntwo", "\n", "line\n\nafter blank", "x\ny\nz",
  "日本語のテキスト", "漢字", "한국어 문장", "ｆｕｌｌｗｉｄｔｈ", "中a文b", "😀", "👍🏽 ok", "👨‍👩‍👧 family", "🇯🇵🇫🇷",
  "café", "café", "ǟb", "zero​width", "é́", "ق", "שלום עולם", "tab\there",
  "\u001b[31mred\u001b[39m tail", "\u001b[1mbold\u001b[22m!", "pre\u001b[2Kcleared", "\u001b[4munder\u001b[24m",
  "\u001b]8;;https://example.com\u0007link\u001b]8;;\u0007 text", "mixed 日本 and 😀 emoji", "dash-separated-words-here",
  "a,b;c:d", "end?", "wow!", "\r\nwin", "–—…", "ok",
];

const colors = [
  "red", "green", "yellow", "blue", "magenta", "cyan", "white", "black", "gray", "grey", "redBright", "greenBright",
  "blueBright", "whiteBright", "blackBright", "#ff8800", "#abc", "#10B981", "#000000", "ansi256(5)", "ansi256(196)",
  "ansi256(244)", "rgb(10,200,30)", "rgb(255, 255, 255)", "orange", "",
];

const borderNames = ["single", "double", "round", "bold", "singleDouble", "doubleSingle", "classic", "arrow"];
const customBorder = {
  topLeft: "1", top: "=", topRight: "2", right: "!", bottomRight: "3", bottom: "~", bottomLeft: "4", left: "|",
};

function corpus(seed: number, count: number, allowStatic = false): { tree: Json; columns: number }[] {
  const random = rng(seed);
  const chance = (p: number) => random() < p;

  const columnsFor = () => {
    const roll = random();
    if (roll < 0.5) return int(random, 1, 19);
    if (roll < 0.85) return int(random, 20, 80);
    return int(random, 81, 200);
  };

  const size = (): number | string => {
    const roll = random();
    if (roll < 0.55) return int(random, 0, 30);
    if (roll < 0.65) return pick(random, [0.5, 1.5, 2.25, 3.7, 7.5, 10.333]);
    if (roll < 0.95) return pick(random, ["0%", "10%", "25%", "33%", "33.9%", "50%", "66%", "75%", "100%", "150%"]);
    return int(random, 31, 120);
  };
  const small = () => (chance(0.9) ? int(random, 0, 3) : pick(random, [4, 5, 0.5, 1.5]));

  // Each tree has a node budget: Yoga re-measures nested content many times over, and large
  // deep trees take minutes in the reference without exercising anything new.
  let budget = 0;

  const text = (depth: number): Json => {
    budget -= 1;
    const p: Json = {};
    if (chance(0.3)) p.color = pick(random, colors);
    if (chance(0.15)) p.backgroundColor = pick(random, colors);
    if (chance(0.1)) p.dimColor = true;
    if (chance(0.15)) p.bold = true;
    if (chance(0.1)) p.italic = true;
    if (chance(0.1)) p.underline = true;
    if (chance(0.12)) p.strikethrough = true;
    if (chance(0.06)) p.inverse = true;
    if (chance(0.4)) p.wrap = pick(random, ["wrap", "hard", "truncate", "truncate-end", "truncate-middle", "truncate-start"]);
    const c: Json[] = [];
    const n = chance(0.05) ? 0 : int(random, 1, 4);
    for (let i = 0; i < n; i++) {
      if (depth < 3 && chance(0.2)) c.push(text(depth + 1));
      else if (chance(0.05)) c.push("");
      else c.push(pick(random, fragments));
    }
    return { t: "text", p, c };
  };

  const box = (depth: number): Json => {
    budget -= 1;
    const p: Json = {};
    if (chance(0.5)) p.flexDirection = pick(random, ["row", "column", "row-reverse", "column-reverse"]);
    if (chance(0.1)) p.flexWrap = pick(random, ["nowrap", "wrap", "wrap-reverse"]);
    if (chance(0.25)) p.flexGrow = pick(random, [0, 1, 1, 2, 0.5, 3]);
    if (chance(0.2)) p.flexShrink = pick(random, [0, 1, 2, 0.5]);
    if (chance(0.1)) p.flexBasis = pick(random, [0, 5, 10, "50%", "auto", 2.5, "25%"]);
    if (chance(0.35)) p.width = size();
    if (chance(0.25)) p.height = size();
    if (chance(0.08)) p.minWidth = size();
    if (chance(0.08)) p.minHeight = size();
    if (chance(0.08)) p.maxWidth = size();
    if (chance(0.06)) p.maxHeight = size();
    for (const key of ["padding", "paddingX", "paddingY", "paddingTop", "paddingBottom", "paddingLeft", "paddingRight"]) {
      if (chance(0.06)) p[key] = small();
    }
    for (const key of ["margin", "marginX", "marginY", "marginTop", "marginBottom", "marginLeft", "marginRight"]) {
      if (chance(0.05)) p[key] = chance(0.1) ? -1 : small();
    }
    if (chance(0.08)) p.gap = small();
    if (chance(0.06)) p.columnGap = small();
    if (chance(0.06)) p.rowGap = small();
    if (chance(0.2)) {
      p.justifyContent = pick(random, ["flex-start", "center", "flex-end", "space-between", "space-around", "space-evenly"]);
    }
    if (chance(0.2)) p.alignItems = pick(random, ["stretch", "flex-start", "center", "flex-end", "baseline"]);
    if (chance(0.1)) p.alignSelf = pick(random, ["auto", "flex-start", "center", "flex-end", "stretch", "baseline"]);
    if (chance(0.06)) {
      p.alignContent = pick(random, ["flex-start", "center", "flex-end", "space-between", "space-around", "space-evenly", "stretch"]);
    }
    if (chance(0.05)) p.display = pick(random, ["none", "flex"]);
    if (chance(0.12)) p.overflow = pick(random, ["hidden", "visible"]);
    if (chance(0.05)) p.overflowX = pick(random, ["hidden", "visible"]);
    if (chance(0.05)) p.overflowY = pick(random, ["hidden", "visible"]);
    if (chance(0.3)) {
      p.borderStyle = chance(0.05) ? customBorder : pick(random, borderNames);
      for (const edge of ["Top", "Bottom", "Left", "Right"]) if (chance(0.1)) p[`border${edge}`] = false;
      if (chance(0.3)) p.borderColor = pick(random, colors);
      for (const edge of ["Top", "Bottom", "Left", "Right"]) if (chance(0.05)) p[`border${edge}Color`] = pick(random, colors);
      if (chance(0.1)) p.borderBackgroundColor = pick(random, colors);
      for (const edge of ["Top", "Bottom", "Left", "Right"]) {
        if (chance(0.03)) p[`border${edge}BackgroundColor`] = pick(random, colors);
      }
      if (chance(0.1)) p.borderDimColor = chance(0.8);
      for (const edge of ["Top", "Bottom", "Left", "Right"]) if (chance(0.03)) p[`border${edge}DimColor`] = chance(0.5);
    }
    if (chance(0.12)) p.backgroundColor = pick(random, colors);
    const c: Json[] = [];
    const n = depth > 5 ? 0 : chance(0.1) ? 0 : int(random, 1, depth < 2 ? 4 : 3);
    for (let i = 0; i < n && budget > 0; i++) c.push(chance(depth < 4 ? 0.45 : 0.2) ? box(depth + 1) : text(0));
    // A `<Static>` among the children, holding boxes and texts (and rarely another one).
    if (allowStatic && depth < 3 && chance(0.35)) c.splice(int(random, 0, c.length), 0, staticNode(depth));
    return { t: "box", p, c };
  };

  const staticNode = (depth: number): Json => {
    budget -= 1;
    const c: Json[] = [];
    const n = chance(0.1) ? 0 : int(random, 1, 3);
    for (let i = 0; i < n; i++) {
      if (depth < 2 && chance(0.04)) c.push(staticNode(depth + 1));
      else c.push(chance(0.5) ? box(depth + 1) : text(0));
    }
    return { t: "static", p: {}, c };
  };

  const out: { tree: Json; columns: number }[] = [];
  for (let i = 0; i < count; i++) {
    budget = int(random, 4, 28);
    const tree = chance(0.08) ? text(0) : box(0);
    out.push({ tree, columns: columnsFor() });
  }
  return out;
}

// ── Hand-written cases for the layout quirks ───────────────────────────────────────────────
const t = (c: Json[] | string, p: Json = {}): Json => ({ t: "text", p, c: typeof c === "string" ? [c] : c });
const b = (c: Json[], p: Json = {}): Json => ({ t: "box", p, c });

const quirks: { name: string; tree: Json; columns: number }[] = [
  { name: "three growing boxes share 10 cells", columns: 10, tree: b([b([t("a")], { flexGrow: 1 }), b([t("b")], { flexGrow: 1 }), b([t("c")], { flexGrow: 1 })]) },
  { name: "thirds of 20 round to the cell grid", columns: 20, tree: b([b([t("x")], { width: "33%" }), b([t("y")], { width: "33%" }), b([t("z")], { width: "33%" })]) },
  { name: "fractional widths accumulate", columns: 30, tree: b([b([t("a")], { width: 2.5 }), b([t("b")], { width: 2.5 }), b([t("c")], { width: 2.5 })]) },
  { name: "percent height of an auto-height parent", columns: 20, tree: b([b([t("tall")], { height: "50%" })], { flexDirection: "column" }) },
  { name: "percent width inside a percent width", columns: 25, tree: b([b([b([t("deep text here")], { width: "50%" })], { width: "50%" })]) },
  { name: "shrink stops at min width", columns: 12, tree: b([b([t("aaaaaaaaaa")], { minWidth: 8 }), b([t("bbbbbbbbbb")])]) },
  { name: "shrink to zero with min height", columns: 8, tree: b([b([t("hello world")], { minHeight: 3, flexShrink: 1 }), b([t("x")], { width: 8, flexShrink: 0 })]) },
  { name: "border eats the last column", columns: 10, tree: b([t("0123456789abcdef")], { borderStyle: "round" }) },
  { name: "border on a full-width box with long text", columns: 12, tree: b([t("one two three four five six")], { borderStyle: "single", width: "100%" }) },
  { name: "text squeezed to zero width", columns: 6, tree: b([b([t("xyz")], { width: 6, flexShrink: 0 }), t("squeezed")]) },
  { name: "text squeezed to zero width truncating", columns: 6, tree: b([b([t("xyz")], { width: 6, flexShrink: 0 }), t("squeezed", { wrap: "truncate" })]) },
  { name: "text in a sub-cell share", columns: 3, tree: b([b([t("a")], { flexGrow: 1 }), b([t("bb")], { flexGrow: 1 }), b([t("ccc")], { flexGrow: 1 }), b([t("d")], { flexGrow: 1 }), b([t("e")], { flexGrow: 1 }), b([t("f")], { flexGrow: 1 }), b([t("g")], { flexGrow: 1 })]) },
  { name: "wide characters straddling a clip", columns: 9, tree: b([b([t("日本語日本語")], { width: 5, overflow: "hidden" }), t("|")]) },
  { name: "wide character cut by a later write", columns: 10, tree: b([t("日本語"), b([t("X")], { marginLeft: -2 })]) },
  { name: "nested clips use the innermost only", columns: 20, tree: b([b([t("abcdefghijklmnopqrstuvwxyz")], { width: 30 })], { width: 6, overflow: "hidden" }) },
  { name: "background fills the content box", columns: 12, tree: b([t("hi")], { backgroundColor: "blue", borderStyle: "round", width: 8, height: 4 }) },
  { name: "text inherits the box background", columns: 20, tree: b([t(["plain ", t("own", { backgroundColor: "red" }), " more"])], { backgroundColor: "#203040" }) },
  { name: "nested styles reopen after inner closes", columns: 30, tree: t(["out ", t(["mid ", t("in", { dimColor: true }), " mid"], { bold: true, color: "green" }), " out"], { bold: true, underline: true }) },
  { name: "strikethrough across wrapped lines", columns: 8, tree: t("strike this whole sentence", { strikethrough: true, color: "red" }) },
  { name: "space-between with gap", columns: 20, tree: b([t("a"), t("b"), t("c")], { justifyContent: "space-between", gap: 2, width: 20 }) },
  { name: "wrap with align-content", columns: 10, tree: b([b([t("aaaa")], { width: 4 }), b([t("bbbb")], { width: 4 }), b([t("cccc")], { width: 4 })], { flexWrap: "wrap", height: 6, alignContent: "space-between" }) },
  { name: "display none keeps no space", columns: 10, tree: b([t("a"), b([t("hidden")], { display: "none" }), t("b")]) },
  { name: "empty box and empty text", columns: 10, tree: b([b([]), t(""), t("x")], { flexDirection: "column" }) },
  { name: "zero sized box with border", columns: 10, tree: b([b([], { width: 0, height: 0, borderStyle: "single" })]) },
  { name: "column of truncations", columns: 7, tree: b([t("truncate me please", { wrap: "truncate" }), t("truncate me please", { wrap: "truncate-middle" }), t("truncate me please", { wrap: "truncate-start" })], { flexDirection: "column" }) },
  { name: "width larger than the terminal", columns: 5, tree: b([t("abcdefghijklmnopqrstuvwxyz")], { width: 12 }) },
  { name: "one column terminal", columns: 1, tree: b([t("hello 世界")], { flexDirection: "column" }) },
  { name: "baseline alignment", columns: 20, tree: b([b([t("a\nb")], { paddingTop: 1 }), t("c")], { alignItems: "baseline" }) },
];

const columnsList = [0, 0.5, 0.75, 1, 1.5, 2, 2.5, 3, 3.25, 4.5, 5, 5.5, 7.9, 10.5, 12.25, 19.99, Number.NaN];
const measureTexts = [
  "hello world", "ab cd", "abc", "supercalifragilistic", "a b c d", "日本語 テキスト", "😀 ok 👍🏽", "ééé x",
  "one\ntwo three", "\u001b[31mred words here\u001b[39m", "  spaced   out  ", "a", "tab\there ok", "ab​​cd",
  "dash-separated-words", "x y", "word\r\nnext line",
];
const modes = ["wrap", "hard", "truncate", "truncate-end", "truncate-middle", "truncate-start"];

/** Ink's `measureTextNode` for a text node's squashed text. */
function measureTextNode(text: string, wrap: string, width: number): [number, number] {
  const dimensions = measureText(text);
  if (dimensions.width <= width) return [dimensions.width, dimensions.height];
  if (dimensions.width >= 1 && width > 0 && width < 1) return [dimensions.width, dimensions.height];
  const wrapped = measureText(wrapText(text, width, wrap));
  return [wrapped.width, wrapped.height];
}

const measures = [];
for (const text of measureTexts) {
  for (const mode of modes) {
    for (const width of columnsList) {
      measures.push({ text, wrap: mode, width: Number.isNaN(width) ? null : width, size: measureTextNode(text, mode, width) });
    }
  }
}

function record(name: string, tree: Json, columns: number) {
  const { layout, liveLayout, output, staticOutput, staticRows, liveRows } = renderWithLayout(tree, columns);
  // Layout only, when Yoga's sizes are too large to draw.
  if (output === null) {
    return hasStatic(tree)
      ? { name, columns, tree, layout, output, struck: null, liveLayout }
      : { name, columns, tree, layout, output, struck: null };
  }
  const direct = renderToString(toReact(tree), { columns });
  if (!hasStatic(tree)) {
    if (direct !== output) throw new Error(`${name}: renderToString differs from the replicated render`);
    return { name, columns, tree, layout, output, struck: struck(output) };
  }
  // `renderToString`: the static output, a line feed and the live output.
  const combined = staticOutput && output ? `${staticOutput}\n${output}` : staticOutput || output;
  if (direct !== combined) throw new Error(`${name}: renderToString differs from the replicated render`);
  return { name, columns, tree, layout, output, struck: struck(combined), static: staticOutput, staticRows, liveRows, rendered: combined, liveLayout };
}

// `bun parity/layout/dump.ts [shard…]` regenerates only the listed tree shards.
const only = process.argv.slice(2).map(Number);
if (only.length === 0) {
  const quirkCases = quirks.map((q) => record(q.name, q.tree, q.columns));
  writeGolden("layout", "quirks.json", { runtime: runtimeInfo(), cases: quirkCases });
  writeGolden("layout", "measure.json", { runtime: runtimeInfo(), cases: measures });
}

const SHARDS = 5;
const PER_SHARD = 500;
let failed = 0;
let layoutOnly = 0;
for (let shard = 0; shard < SHARDS; shard++) {
  if (only.length > 0 && !only.includes(shard)) continue;
  const cases = [];
  for (const [index, { tree, columns }] of corpus(20261208 + shard, PER_SHARD).entries()) {
    if (process.env.TRACE) console.error(`shard ${shard} tree ${index} ${columns} ${JSON.stringify(tree)}`);
    try {
      const recorded = record(`shard ${shard} tree ${index}`, tree, columns);
      if (recorded.output === null) layoutOnly += 1;
      cases.push(recorded);
    } catch (error) {
      failed += 1;
      console.error(`shard ${shard} tree ${index}: ${error}`);
    }
  }
  writeGolden("layout", `trees-${shard}.json`, { runtime: runtimeInfo(), cases });
}
// Trees with `<Static>`: its own corpus and cases, so the shards above keep their trees.
const staticQuirks: { name: string; tree: Json; columns: number }[] = [
  { name: "static above live text", columns: 20, tree: b([{ t: "static", p: {}, c: [t("first"), t("second")] }, t("live")], { flexDirection: "column" }) },
  { name: "static inside padding", columns: 12, tree: b([{ t: "static", p: {}, c: [t("wrapped static text here")] }, t("live")], { flexDirection: "column", paddingX: 2, paddingTop: 1, borderStyle: "round" }) },
  { name: "static in a row parent", columns: 15, tree: b([t("left"), { t: "static", p: {}, c: [t("a static line that wraps")] }, t("right")]) },
  { name: "static centred", columns: 20, tree: b([{ t: "static", p: {}, c: [t("mid")] }, t("x")], { justifyContent: "center", alignItems: "center", height: 3, width: 10 }) },
  { name: "static at the end", columns: 20, tree: b([{ t: "static", p: {}, c: [t("end")] }], { justifyContent: "flex-end", alignItems: "flex-end", height: 3, width: 10 }) },
  { name: "static in a reversed column", columns: 20, tree: b([{ t: "static", p: {}, c: [t("rev")] }, t("a"), t("b")], { flexDirection: "column-reverse", height: 4 }) },
  { name: "static in wrap-reverse", columns: 20, tree: b([{ t: "static", p: {}, c: [t("wr")] }, t("a")], { flexWrap: "wrap-reverse", height: 3 }) },
  { name: "static with sized boxes", columns: 30, tree: b([{ t: "static", p: {}, c: [b([t("50%")], { width: "50%", borderStyle: "single" }), b([t("fixed")], { width: 8, height: 2 })] }, t("live")], { flexDirection: "column" }) },
  { name: "static only", columns: 10, tree: b([{ t: "static", p: {}, c: [t("only static")] }]) },
  { name: "empty static", columns: 10, tree: b([{ t: "static", p: {}, c: [] }, t("live")]) },
  { name: "static with a blank live row", columns: 10, tree: b([{ t: "static", p: {}, c: [t("s")] }, b([], { height: 1 })], { flexDirection: "column" }) },
  { name: "static with blank live rows", columns: 10, tree: b([{ t: "static", p: {}, c: [t("s")] }, b([], { height: 2 })], { flexDirection: "column" }) },
  { name: "static under a background", columns: 16, tree: b([{ t: "static", p: {}, c: [t("inherits")] }, t("live")], { flexDirection: "column", backgroundColor: "blue" }) },
  { name: "two statics keep the last", columns: 20, tree: b([{ t: "static", p: {}, c: [t("one")] }, { t: "static", p: {}, c: [t("two")] }, t("live")], { flexDirection: "column" }) },
  { name: "nested static keeps the outer", columns: 20, tree: b([{ t: "static", p: {}, c: [t("outer"), { t: "static", p: {}, c: [t("inner")] }] }, t("live")], { flexDirection: "column" }) },
  { name: "static with margins", columns: 20, tree: b([{ t: "static", p: {}, c: [b([t("m")], { marginLeft: 2, marginTop: 1 })] }, t("live")], { flexDirection: "column", padding: 1 }) },
  { name: "static in a narrow terminal", columns: 3, tree: b([{ t: "static", p: {}, c: [t("narrow static text")] }, t("live text")], { flexDirection: "column" }) },
  { name: "static whose item draws nothing", columns: 8, tree: b([{ t: "static", p: {}, c: [t([])] }, t("ab")], { width: 2.25, paddingBottom: 1.5, flexShrink: 0 }) },
  { name: "static in a hidden parent", columns: 10, tree: b([b([{ t: "static", p: {}, c: [t("hidden")] }, t("x")], { display: "none" }), t("live")], { flexDirection: "column" }) },
];
if (only.length === 0) {
  writeGolden("layout", "static-quirks.json", { runtime: runtimeInfo(), cases: staticQuirks.map((q) => record(q.name, q.tree, q.columns)) });
}
const STATIC_SHARDS = 4;
for (let shard = 0; shard < STATIC_SHARDS; shard++) {
  if (only.length > 0) continue;
  const cases = [];
  for (const [index, { tree, columns }] of corpus(20261209 + shard, PER_SHARD, true).entries()) {
    if (process.env.TRACE) console.error(`static shard ${shard} tree ${index} ${columns} ${JSON.stringify(tree)}`);
    try {
      const recorded = record(`static shard ${shard} tree ${index}`, tree, columns);
      if (recorded.output === null) layoutOnly += 1;
      cases.push(recorded);
    } catch (error) {
      failed += 1;
      console.error(`static shard ${shard} tree ${index}: ${error}`);
    }
  }
  writeGolden("layout", `static-${shard}.json`, { runtime: runtimeInfo(), cases });
}
console.log(`${failed} trees could not be rendered by the reference, ${layoutOnly} were too large to draw`);

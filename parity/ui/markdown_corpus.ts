/**
 * Seeded generator of assistant-style markdown documents shared by the markdown parity scripts.
 * Documents mix every block kind the parser knows with hostile inline text, and are cut at
 * code-point boundaries (never inside a surrogate pair) to mimic streaming.
 */
import { int, pick } from "../lib.ts";

export type Random = () => number;

export const WORDS = [
  "a", "of", "the", "word", "wrapping", "supercalifragilisticexpialidocious", "漢字", "日本語のテキスト", "한국어",
  "👩🏽‍💻", "🎉", "e\u0301", "שלום", "مرحبا", "𝐀𝐁𝐂", "𝟙𝟚", "x\u200by", "\u00a0nbsp", "Ⅻ", "ǅ", "ſ", "K", "\u3000",
  "foo_bar_baz", "a*b*c", "snake_case_name", "C#", "1.", "2)", "#tag", "+1", "-1", "~tilde", "^caret", "&amp;", "<b>",
  "</div>", "<!-- c -->", "x<y>z", "AT&T", "100%", "%20", "$HOME", "{braces}", "(paren)", "[bracket]", "!bang", "|",
  "\\|", "\\\\", "\\", "`", "``", "***", "___", "~~", "**", "__", "*", "_", "~", "\t", "  ", "e.g.", "i.e.,",
];

export const INLINE = [
  "**bold**", "*italic*", "_italic_", "__bold__", "***both***", "___both___", "~~strike~~", "~single~",
  "**bold and *italic***", "*italic **bold***", "**unclosed", "*unclosed", "~~unclosed", "** spaced**", "* x *",
  "**a**b**c**", "*a*b*", "_a_b_", "a_b_c", "__init__", "**`code` in bold**", "*`x`*", "~~**x**~~",
  "`code`", "``a`b``", "`unclosed", "```triple```", "`` ` ``", "`a|b`", "`C:/home/file.ts#L2`",
  "[label](https://example.org/a_(b))", "[**Docs**](https://example.org)", "[src/a.ts](/Users/me/proj/src/a.ts#L3)",
  "[x](file:///C:/p/src/x.ts)", "[C:\\p\\docs\\a.md](C:\\p\\docs\\a.md#L1-L4)", "[`src/App.tsx`](C:/Users/E/P/src/App.tsx#L22)",
  "![img](a.png)", "[ref]", "[ref][1]", "[partial](https://", "[nested [brackets]](https://x.y)", "[a](<https://x.y>)",
  "[a](b(c)d)", "[](empty)", "[label]()", "\\*esc\\*", "\\_x\\_", "\\[not link\\]", "\\`tick\\`", "\\#", "\\q",
  "C:\\Users\\_test\\file.ts", "C:/Users/_x/__y__.ts", "\\\\server\\share\\_x", "/home/u/__f__.ts", "/Users/me/*star*",
  "/tmp/a_b_c", "d:relative", "x:y", "http://a_b_c.com/_x_", "<https://auto.link>", "<div>html</div>", "&lt;tag&gt;",
  "**[link](https://x.y)**", "_[a](b)_", "~~[a](b)~~", "*a [b](c) d*", "a**b**c", "a__b__c", "𝐀_x_", "é_x_", "1_x_",
  "x_*y*_", "**x__y**", "*", "**", "***", "****", "~~~~", "_", "__", "___", "a * b * c", "**\\***", "[x](a\\)b)",
  "[a\\]b](c)", "`a\\`b`", "path/to/file.ts:12", "src\\win\\path.ts", "x\\", "trailing\\\\",
];

export const LANGS = [
  "", "ts", "typescript", "bash", "sh", "zsh", "PowerShell", " python  ", "diff", "text", "json", "c++", "a b",
  "```", "~~~", "rust,ignore", "漢字",
];

export function inlineText(random: Random, maxPieces = 8): string {
  const pieces: string[] = [];
  const count = int(random, 1, maxPieces);
  for (let i = 0; i < count; i += 1) {
    pieces.push(random() < 0.45 ? pick(random, INLINE) : pick(random, WORDS));
  }
  let joined = "";
  for (const piece of pieces) joined += (joined && random() < 0.85 ? " " : "") + piece;
  return joined;
}

function heading(random: Random): string {
  const level = int(random, 1, 7);
  const lead = " ".repeat(pick(random, [0, 0, 0, 1, 3, 4]));
  const gap = pick(random, [" ", " ", "\t", "  ", ""]);
  const close = pick(random, ["", "", "", " ##", " #  ", "#", " \t###"]);
  return `${lead}${"#".repeat(level)}${gap}${random() < 0.1 ? "" : inlineText(random, 5)}${close}`;
}

function setext(random: Random): string {
  const underline = pick(random, ["===", "---", "=====", "--", " ---  ", "    ===", "=-=", "------"]);
  return `${inlineText(random, 4)}\n${underline}`;
}

const BULLETS = ["-", "*", "+", "1.", "2.", "0.", "007)", "3)", "10.", "99999999999999999999.", "1234567890123456789012345678.", "9".repeat(320) + "."];

function list(random: Random): string {
  const lines: string[] = [];
  const count = int(random, 1, 7);
  const baseIndent = pick(random, ["", "", "", " ", "  ", "\t", "    "]);
  for (let i = 0; i < count; i += 1) {
    const depth = int(random, 0, 3);
    const indent = baseIndent + pick(random, ["  ", "  ", "   ", "    ", "\t", " \t"]).repeat(depth);
    let marker = pick(random, BULLETS);
    if (/^\d/.test(marker) && random() < 0.5) marker = `${i + 1}${pick(random, [".", ")"])}`;
    const gap = pick(random, [" ", " ", " ", "\t", "  ", ""]);
    const task = pick(random, ["", "", "", "[x] ", "[ ] ", "[X] ", "[y] ", "[x]", "[ ]\t"]);
    lines.push(`${indent}${marker}${gap}${task}${inlineText(random, 5)}`);
    if (random() < 0.25) lines.push(`${indent}${pick(random, ["  ", "    ", "\t", " ", ""])}${inlineText(random, 4)}`);
    if (random() < 0.15) lines.push("");
    if (random() < 0.05) lines.push(pick(random, ["  # heading in list", "  > quote in list", "  ```", "  ---", "  | a | b |"]));
  }
  return lines.join("\n");
}

function fence(random: Random): string {
  const char = pick(random, ["`", "`", "~"]);
  const length = int(random, 3, 5);
  const open = `${" ".repeat(pick(random, [0, 0, 1, 3, 4]))}${char.repeat(length)}${pick(random, LANGS)}`;
  const body: string[] = [];
  const count = int(random, 0, 6);
  for (let i = 0; i < count; i += 1) {
    body.push(
      random() < 0.2
        ? pick(random, ["", "\t  exact  ", "# not heading", "- not list", "| not | table |", char.repeat(length - 1), "  ```js", "~~~ trailing"])
        : `${pick(random, ["", "  ", "\t"])}${inlineText(random, 4)}`,
    );
  }
  const closer = pick(random, [
    char.repeat(length), char.repeat(length), char.repeat(length + 1), `${char.repeat(length)}  `, ` ${char.repeat(length)}`,
    char.repeat(length - 1), `${char.repeat(length)} x`, null, null,
  ]);
  return [open, ...body, ...(closer === null ? [] : [closer])].join("\n");
}

function tableRow(random: Random, cells: number): string {
  const values = Array.from({ length: cells }, () => (random() < 0.15 ? "" : inlineText(random, 3)));
  const lead = random() < 0.7 ? "| " : "";
  const tail = random() < 0.7 ? " |" : "";
  return `${lead}${values.join(pick(random, [" | ", " | ", "|", " \\| "]))}${tail}`;
}

function table(random: Random): string {
  const columns = int(random, 1, 5);
  const header = tableRow(random, columns);
  const delimiterCells = Array.from({ length: random() < 0.1 ? columns + pick(random, [-1, 1]) : columns }, () =>
    pick(random, ["---", ":---", "---:", ":---:", "-----", "--", ":-:", "---", " --- "]),
  );
  const lead = random() < 0.8 ? "|" : "";
  const delimiter = `${lead}${delimiterCells.join("|")}${lead}`;
  const rows = Array.from({ length: int(random, 0, 5) }, () => tableRow(random, int(random, Math.max(1, columns - 1), columns + 1)));
  return [header, delimiter, ...rows].join("\n");
}

function quote(random: Random): string {
  const lines: string[] = [];
  for (let i = 0; i < int(random, 1, 5); i += 1) {
    const marker = pick(random, [">", "> ", ">\t", "> > ", ">> ", "   > ", "    > ", "> > > "]);
    const content = random() < 0.2 ? pick(random, ["", "# head", "- item", "```ts", "---", "| a | b |", "|---|---|"]) : inlineText(random, 5);
    lines.push(marker + content);
  }
  return lines.join("\n");
}

function rule(random: Random): string {
  return pick(random, ["---", "***", "___", "- - -", "* * *", "_ _ _", "   ---", "    ---", "----------", "--", "-- -", "*\t*\t*", "---a"]);
}

function diff(random: Random): string {
  return pick(random, [
    "diff --git a/src/x.ts b/src/x.ts\nindex 1111111..2222222 100644\n--- a/src/x.ts\n+++ b/src/x.ts\n@@ -1,3 +1,4 @@\n const a = 1;\n-old\n+new\n+added",
    "@@ -1 +1 @@\n-old\n+new",
    "--- old.txt\n+++ new.txt\n@@ -1 +1 @@\n-old\n+new",
    "--- a\\src\\example.ts\n+++ b\\src\\example.ts\n@@ -1 +1 @@\n-old\n+new",
    "--- not a diff\nplain line",
    "diff --git\tx y\n+only",
    "@@ -x +1 @@\n-nope",
    "@@  -12,7 +12,8 @@ function()\n context\n-gone\n+here\n\\ No newline at end of file",
  ]);
}

function para(random: Random): string {
  const lines: string[] = [];
  for (let i = 0; i < int(random, 1, 4); i += 1) {
    const ending = pick(random, ["", "", "", "  ", "   ", "\\", " \\", "C:\\Users\\x\\", "\\\\srv\\share\\", "\\\\", "\t"]);
    lines.push(`${pick(random, ["", "", " ", "    ", "\t"])}${inlineText(random, 9)}${ending}`);
  }
  return lines.join("\n");
}

function html(random: Random): string {
  return pick(random, [
    "<div>\n  <p>html block</p>\n</div>", "<br>", "<details><summary>x</summary>\n\nbody\n</details>", "<!-- comment -->",
    "<script>alert(1)</script>", "&nbsp;&copy;", "<img src=\"x\" />",
  ]);
}

function hostile(random: Random): string {
  return pick(random, [
    "\u001b[31mred\u001b[0m text", "\u001b]52;c;attack\u0007after", "bell\u0007here", "null\u0000byte", "del\u007fete",
    "c1\u0085next\u009bx", "back\bspace", "line\u2028sep", "para\u2029sep", "form\ffeed", "vert\u000btab",
    "\ufeffbom start", "zero\u200bwidth", "\u001bPdcs\u001b\\after", "\u001b[2Jclear", "a\rb", "a\r\nb", "\r\n\r\n",
    "x".repeat(int(random, 200, 3000)), `${"word ".repeat(int(random, 50, 400))}`, "*".repeat(int(random, 10, 300)),
    "[".repeat(int(random, 10, 300)), "> ".repeat(int(random, 5, 60)) + "deep", "  ".repeat(int(random, 5, 60)) + "- deep",
    "`".repeat(int(random, 1, 12)), "_".repeat(int(random, 3, 40)), "~".repeat(int(random, 3, 40)), "|".repeat(int(random, 1, 20)),
    "#".repeat(int(random, 1, 10)), "-".repeat(int(random, 1, 10)), "=".repeat(int(random, 1, 10)),
    "**".repeat(int(random, 3, 30)) + "x", "*a ".repeat(int(random, 3, 30)), "[a](".repeat(int(random, 2, 20)),
    "\t\t- tabbed\n\t\t\t- deeper", "1.\n2.\n3.", "- \n- x", "-\tx", "+ x\n* y\n- z",
  ]);
}

const BLOCKS: [number, (random: Random) => string][] = [
  [10, heading], [3, setext], [14, list], [10, fence], [9, table], [7, quote], [4, rule], [4, diff], [24, para],
  [2, html], [6, hostile],
];
const TOTAL = BLOCKS.reduce((sum, [weight]) => sum + weight, 0);

export function block(random: Random): string {
  let roll = random() * TOTAL;
  for (const [weight, make] of BLOCKS) {
    roll -= weight;
    if (roll < 0) return make(random);
  }
  return para(random);
}

export function documentText(random: Random, maxBlocks = 7): string {
  const parts: string[] = [];
  for (let i = 0; i < int(random, 1, maxBlocks); i += 1) {
    if (parts.length) parts.push(pick(random, ["\n\n", "\n\n", "\n", "\n\n\n", "\r\n\r\n", "\n  \n", "\n\t\n"]));
    parts.push(block(random));
  }
  let text = parts.join("");
  if (random() < 0.1) text = text.replace(/\n/g, "\r\n");
  if (random() < 0.15) text += pick(random, ["\n", "\n\n", "  ", "\n   ", "\r\n"]);
  if (random() < 0.05) text = pick(random, ["\n", "\n\n", "  \n"]) + text;
  return text;
}

/** Code points of `text`, so cuts never split a surrogate pair. */
export function codePoints(text: string): string[] {
  return Array.from(text);
}

/** `text` cut after `count` code points. */
export function cut(text: string, count: number): string {
  return codePoints(text).slice(0, count).join("");
}

/** A cut chosen at an interesting boundary: before or after a newline, marker or random point. */
export function interestingCut(random: Random, text: string): string {
  const points = codePoints(text);
  if (points.length === 0) return text;
  const boundaries: number[] = [];
  points.forEach((point, index) => {
    if ("\n`*_~|[]()>#-".includes(point)) boundaries.push(index, index + 1);
  });
  const at = boundaries.length && random() < 0.7 ? pick(random, boundaries) : int(random, 0, points.length);
  return points.slice(0, at).join("");
}

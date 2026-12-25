/**
 * Goldens for `timeline/measure/markdownRows.ts`: generated assistant documents (every block
 * kind, blocks nested in quotes, hostile text, streaming tables) laid out by `buildMarkdownRows`
 * at every width from 1 to 160, with and without bright headings. The replay parses the same
 * source with the Rust parser, so the parser is exercised too. Span rows use the compact
 * encoding of `cards_corpus.ts`. Cases are split over `cards_markdown_<n>.json` files to keep each
 * under 4 MB.
 */
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { encodeSpans } from "./cards_corpus.ts";
import { block, documentText, interestingCut, type Random } from "./markdown_corpus.ts";

isolate();
const { parseMarkdown } = await load("src/ui/render/markdownParser.ts");
const { buildMarkdownRows } = await load("src/ui/timeline/measure/markdownRows.ts");

const random = rng(20261218);
const chance = (probability: number) => random() < probability;

/** A block quoted once or twice, so every block kind also appears inside a quote. */
function quoted(random: Random): string {
  const prefix = pick(random, ["> ", ">", "> > ", ">> ", ">\t"]);
  return block(random)
    .split("\n")
    .map((line) => `${prefix}${line}`)
    .join("\n");
}

/** A list whose items carry inline constructs and nested continuation blocks. */
function richList(random: Random): string {
  const lines: string[] = [];
  for (let i = 0; i < int(random, 1, 5); i += 1) {
    lines.push(`${"  ".repeat(int(random, 0, 3))}${pick(random, ["-", "*", "1.", "2)", "- [x]", "- [ ]"])} ${block(random).split("\n")[0]}`);
  }
  return lines.join("\n");
}

const FIXED = [
  "",
  "plain",
  "# Summary\n\n- first item\n  - nested\n3. third\n- [x] complete\n\n```ts\n  const n = 1;\n```",
  "| Section | What it explains |\n|---|---|\n| Overview | What Ubume is |\n| Installation | How to install Ubume |\n| Provider setup | Supported providers |\n| Basic usage | Example commands |",
  "|First|Second|Third|Fourth|Fifth|\n|---|---|---|---|---|\n|long text|long text|long text|long text|long text|",
  "|Left heading|Center heading|Right heading|\n|:---|:---:|---:|\n|L|C|R|",
  "| A | B | C | D | E |\n|---|---|---|---|---|\n| **bold** | *italic* | `x|y` | a\\|b | ~~removed~~ |",
  `|First|Second|Third|Fourth|Fifth|\n|---|---|---|---|---|\n|alpha beta gamma delta epsilon||漢字 日本語 👩🏽‍💻 é|${"unbroken".repeat(15)}|https://example.org/${"x".repeat(70)}|`,
  "```ts\nfile.ts\n  leading  spaces " + "👩🏽‍💻漢字".repeat(12) + " trailing  \n\n```",
  "```bash\n\tprintf 'a  b'  \n\n# Assistant: a meaningful comment\n```",
  "```diff\n\n-old  \n+new  \n context  \n\n```",
  "> **Quote** [Docs](https://example.org/" + "x".repeat(100) + ")\n>\n> > Nested",
  "12. " + "word ".repeat(30),
  "  ".repeat(1000) + "- keep this text",
  "# Summary\n\nThe current rendering path is flattening the assistant response into a dense block.\n\nWhat needs to improve:\n\n- Preserve paragraph spacing.\n- Keep bullet lists readable.\n\nSteps:\n\n1. Sanitize unsafe control characters.\n2. Preserve markdown structure.\n\n```powershell\nnpm run typecheck\nnpm run build\n```\n\nAssistant: Done.",
  "# H1\n## H2\n### H3\n#### H4\n##### H5\n###### H6",
  "---\n***\n___",
  "|First|Second|\n|---|---|\n|a|" + "z".repeat(40),
  "|First|Second|\n|---|---|\n|a|" + "z".repeat(80) + "|\n|next|value|\n",
  "| |\n|---|\n| value |",
  "|a|b|c|\n|---|---|---|",
  // The document the reference pins its React markdown view against the measured rows with.
  "# Overview\n\n| Section | Description |\n|---|---|\n| Install | Run `bun install` |\n| Setup | **Configure** providers |\n\n- first item\n  - nested item\n- [x] completed\n\n```ts\n  const n = 1;\n```\n\n> note [Docs](https://example.org)",
];

type Case = { source: string; streaming: boolean; bright: boolean; width: number; rows: unknown[] };
const cases: Case[] = [];

function addCase(source: string, width: number, streaming: boolean, bright: boolean) {
  const rows = buildMarkdownRows(parseMarkdown(source, { streaming }), width, { brightHeadings: bright });
  cases.push({ source, streaming, bright, width, rows: rows.map(encodeSpans) });
}

for (const source of FIXED) {
  for (const width of [1, 2, 3, 4, 5, 8, 13, 20, 25, 40, 60, 80, 100, 120, 160]) {
    addCase(source, width, false, false);
    if (source.includes("|")) addCase(source, width, true, false);
  }
}

for (let width = 1; width <= 160; width += 1) {
  for (let i = 0; i < 14; i += 1) {
    const roll = random();
    let source =
      roll < 0.55 ? documentText(random, 6) : roll < 0.75 ? quoted(random) : roll < 0.85 ? richList(random) : block(random);
    if (chance(0.15)) source = interestingCut(random, source);
    addCase(source, width, chance(0.2), chance(0.3));
  }
}

// Split into files of about 2.5 MB each.
const meta = { runtime: runtimeInfo() };
let part = 0;
let chunk: Case[] = [];
let size = 0;
const flush = () => {
  writeGolden("ui", `cards_markdown_${part}.json`, { ...meta, cases: chunk });
  part += 1;
  chunk = [];
  size = 0;
};
for (const item of cases) {
  chunk.push(item);
  size += JSON.stringify(item).length;
  if (size > 2_500_000) flush();
}
if (chunk.length) flush();

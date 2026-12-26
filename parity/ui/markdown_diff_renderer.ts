/**
 * Goldens for `ubume_ui::render::diff_renderer`: diff detection with and without `force`, and the
 * per-line classification, over real diffs, near-misses and random line soups.
 */
import { int, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { inlineText } from "./markdown_corpus.ts";

const { isUnifiedDiff, renderUnifiedDiff, maybeRenderDiff } = await load("src/ui/render/diffRenderer.ts");
const random = rng(15402612);

const lineKinds = [
  "diff --git a/src/x.ts b/src/x.ts", "diff --git\ta b", "diff --git", "diff --gitx", "diff --git a",
  "index 1111111..2222222 100644", "index a..b", "index ..b", "index a..", "index\ta..b", "index",
  "--- a/src/x.ts", "--- a\\src\\x.ts", "---\ta", "--- ", "---", "----", "--- 　x", "--", "-",
  "+++ b/src/x.ts", "+++\tb", "+++ ", "+++", "++++", "++", "+",
  "@@ -1,3 +1,4 @@", "@@ -1 +1 @@", "@@  -12,7 +12,8  @@ fn()", "@@ -1 +1@@", "@@-1 +1 @@", "@@ -x +1 @@", "@@ @@", "@@",
  "@@ -1,2 +3 @@", "@@ -1, +1 @@", "@@\t-1\t+1\t@@",
  "-old", "- removed item", "-", "+new", "+ added item", "+", " context", "context", "", "   ", "\t", "\\ No newline at end of file",
  "\\ No newline", "\\ no newline", "\u001b[31m-red\u001b[0m", "\u001b[32m+green\u001b[0m", "+tab\there", "trailing   ",
  "a\r", "\r", "x\u0007", "漢字", "👩🏽‍💻",
];

const texts: string[] = [
  "", " ", "\n", "-old\n+new", "--- old.txt\n+++ new.txt\n@@ -1 +1 @@\n-old\n+new",
  "Here are options:\n- use --help\n+ consider reading docs", "diff --git a/a b/a\nnot enough here",
  "\n\n--- a\n+++ b\n-x\n\n\n", "--- a\r\n+++ b\r\n-x\r\n+y", "@@ -1 +1 @@", "-a", "+a\n", "\n+a\n\n",
];
for (let i = 0; i < 4000; i += 1) {
  const lines: string[] = [];
  for (let j = 0; j < int(random, 0, 12); j += 1) {
    lines.push(random() < 0.85 ? pick(random, lineKinds) : inlineText(random, 3));
  }
  let text = lines.join(pick(random, ["\n", "\n", "\n", "\r\n", "\r"]));
  if (random() < 0.2) text = pick(random, ["\n", "  \n", "\n\n"]) + text + pick(random, ["\n", "\n  ", "\n\n"]);
  texts.push(text);
}

const cases = texts.map((text) => ({
  text,
  plain: isUnifiedDiff(text),
  forced: isUnifiedDiff(text, { force: true }),
  lines: renderUnifiedDiff(text),
  forcedLines: renderUnifiedDiff(text, { force: true }),
  maybe: maybeRenderDiff(text),
}));

writeGolden("ui", "markdown_diff_renderer.json", { runtime: runtimeInfo(), cases });

/**
 * Goldens for the `.gitignore` matcher the workspace file list uses when a folder is not a Git
 * repository: the reference's `ignore` package (`ignore().add(content).test(path)`), over seeded
 * rule sets and paths full of wildcards, character classes, escapes, negations, odd spacing,
 * case differences and characters outside ASCII.
 */
import { int, oracle, pick, rng, writeGolden } from "../lib.ts";

const ignore = (await import(oracle("node_modules/ignore/index.js"))).default;
const random = rng(7122026);

const atoms = [
  "a", "b", "A", "B", "x", "foo", "Foo", "bar", "baz", "src", "lib", "build", "dist", "log", "LOG",
  "é", "É", "日本", "😀", "K", "k", "ſ", "s", "S", "ß", "ẞ", "ı", "İ", "i", "Σ", "σ", "ς", ".", "..", "-", "_",
  " ", "\t", "#", "!", "\\", "\\\\", "\\ ", "\\#", "\\!", "\\*", "\\?", "\\[", "\\]", "\\a", "\\d", "\\/", "\\\\\\",
  "*", "**", "***", "?", "??", "/", "//", "[abc]", "[a-z]", "[!a]", "[^a]", "[]a]", "[!]a]", "[a-]", "[z-a]",
  "[[:alpha:]]", "[[:digit:]x]", "[[:space:]]", "[[:upper:]]", "[[:punct:]]", "[[:bogus:]]", "[[:alpha]", "[a", "[\\]]",
  "[/]", "[a/b]", "[!/]", "[.-0]", "[😀]", "[é-ü]", "[\\", "{a,b}", "(x)", "+", "$", "^", "|", "\u0000", "\uE000",
  "\r", "\uFEFF", "~", "%", "=", ",", "@",
];

function randomPattern(): string {
  const count = int(random, 1, 5);
  let text = "";
  for (let index = 0; index < count; index += 1) text += pick(random, atoms);
  const roll = random();
  if (roll < 0.15) text = `!${text}`;
  else if (roll < 0.2) text = `/${text}`;
  else if (roll < 0.25) text = `**/${text}`;
  else if (roll < 0.3) text = `${text}/`;
  else if (roll < 0.34) text = `${text}/**`;
  else if (roll < 0.37) text = `${text}/**/`;
  else if (roll < 0.4) text = `${text}  `;
  else if (roll < 0.42) text = `${text}\\ `;
  else if (roll < 0.44) text = `#${text}`;
  else if (roll < 0.46) text = `\uFEFF${text}`;
  return text;
}

const pathAtoms = ["a", "b", "A", "foo", "FOO", "bar", "baz", "src", "lib", "build", "x.log", "X.LOG", "keep.log", "é", "É", "日本", "😀", "K", "k", "ſ", "s", "S", "ß", "ẞ", "ı", "İ", "Σ", "σ", "ς", "a b", "a\tb", "#x", "!x", "*", "?", "[a]", "a]", "\\", "-", "x.y.z", ".hidden", "..foo", "abc", "ab", "a.b", "{a,b}", "(x)", "+", "$", "^", "|", "\uE000", "~", "%", "aaa", "zz"];

function randomPath(): string {
  const depth = int(random, 1, 4);
  const parts = Array.from({ length: depth }, () => pick(random, pathAtoms));
  return parts.join("/") + (random() < 0.3 ? "/" : "");
}

const fixedSets = [
  "*.log\nhidden/\n",
  "!keep.log\n",
  "!inside.log\n",
  "foo\n!foo/bar\n",
  "/*\n!/src\n",
  "**/foo\n",
  "a/**/b\n",
  "a/**\n",
  "a/**/\n",
  "*.js\n!*.min.js\nbuild/\n",
  "\\#notcomment\n\\!bang\n#comment\n",
  "trail \ntrail\\ \ntrail\\\\ \n",
  "[[:alpha:]]*\n",
  "f*o/*/*\n",
  "*a*b*c\n",
  "a\\\\\\\n",
  "\uFEFF*.tmp\n",
  "x\r\ny\r\n",
];

const fixedPaths = ["a", "a/", "a/b", "a/b/", "a/x/b", "a/x/y/b", "foo", "foo/", "foo/bar", "foo/bar/", "src/keep.log", "src/omit.log", "hidden/", "hidden/inside.log", "x.log", "X.LOG", "a.js", "a.min.js", "build/", "build/x", "#notcomment", "!bang", "trail", "trail ", "trail\\", "foo/b/c", "abc", "xaybzc", "a\\", "a\\b", "x.tmp", "x", "y", "K", "k", "ſ", "s", "😀", "😀/", "é", "É"];

/** A path shaped after one of the patterns, so that matches are common. */
function pathLike(pattern: string): string {
  let text = pattern.replace(/^[!\uFEFF#]+/, "").replace(/^\/+/, "");
  text = text.replace(/\*\*/g, () => pick(random, ["", "a", "a/b", "x/y/z"]));
  text = text.replace(/\*/g, () => pick(random, ["", "q", "abc", "é", "😀", ".", "K"]));
  text = text.replace(/\?/g, () => pick(random, ["x", "/", "é", "😀"]));
  text = text.replace(/\[[^\]]*\]/g, () => pick(random, ["a", "b", "z", "A", "/", "1", "!", "]", "😀"]));
  text = text.replace(/\\(.)/g, (_, c) => (random() < 0.7 ? c : `\\${c}`));
  text = text.replace(/\/\/+/g, "/").replace(/^\/+/, "");
  if (random() < 0.3) text = text.toUpperCase();
  if (random() < 0.2) text += `/${pick(random, pathAtoms)}`;
  if (random() < 0.2) text = `${pick(random, pathAtoms)}/${text}`;
  if (random() < 0.2 && !text.endsWith("/")) text += "/";
  return text || "a";
}

const cases: unknown[] = [];
for (let index = 0; index < 900; index += 1) {
  const content =
    index < fixedSets.length
      ? (fixedSets[index] as string)
      : Array.from({ length: int(random, 1, 6) }, randomPattern).join(pick(random, ["\n", "\n", "\r\n"]));
  const lines = content.split(/\r?\n/).filter(Boolean);
  const paths = [
    ...(index < fixedSets.length ? fixedPaths : []),
    ...Array.from({ length: 12 }, randomPath),
    ...Array.from({ length: 24 }, () => pathLike(pick(random, lines))),
  ];
  let matcher: { test(path: string): { ignored: boolean; unignored: boolean } };
  try {
    matcher = ignore().add(content);
  } catch (error) {
    cases.push({ content, error: String((error as Error).message) });
    continue;
  }
  const results = paths.map((path) => {
    try {
      const { ignored, unignored } = matcher.test(path);
      return { path, ignored, unignored };
    } catch (error) {
      return { path, error: String((error as Error).message) };
    }
  });
  cases.push({ content, results });
}

writeGolden("core", "workspace_base_ignore.json", { cases });

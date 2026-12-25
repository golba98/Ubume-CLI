/**
 * Goldens for `ubume_ui::render::terminal_answer_format`: compact local paths and the inline
 * rewrite of links, `file://` URLs and absolute paths, over a seeded corpus of answer text.
 */
import { int, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { inlineText } from "./markdown_corpus.ts";

const { formatLocalPathForTerminal, formatTerminalAnswerInline } = await load("src/ui/render/terminalAnswerFormat.ts");
const random = rng(4401208);

const roots = [
  "/Users/me/proj", "/home/u/work", "/workspace", "/workspaces/repo", "/mnt/c/Users/x", "/mnt/C/x", "/MNT/c/x", "/USERS/me",
  "/Uſers/me", "/tmp/x", "/opt", "C:/Users/Example/Projects/Project", "C:\\Users\\Example\\Project", "d:\\code", "Z:/",
  "file:///C:/Users/Example/Project", "file:///Users/me/proj", "file://host/share", "FILE:///home/u", "file:/home/u",
  "file:", "<file:///Users/me/proj", "\\\\server\\share", "https://github.com/o/r/blob/main", "HTTP://x.y", "http:/x",
  "", ".", "..", "~", "src", "proj",
];
const middles = [
  "", "src", "docs", "lib/util", "app/components", "a/b/c", "node_modules/pkg/src", "tests", ".github/workflows",
  "scripts", "bin", "pages", "preview", "test", "Src", "my dir", "%20space", "%E6%BC%A2", "%zz", "%", "漢字", "a?b", "a#b",
];
const files = [
  "App.tsx", "README.md", "readme", "package.json", "tsconfig.base.json", "vite.config.ts", "bun.lock", "CHANGELOG",
  "x.ts", "x.tsx", "x.js", "x.jsx", "x.md", "x.json", "x.yml", "x.yaml", "x.toml", "x.css", "x.html", "x.py", "x.txt",
  "x.mjs", "x.cjs", "x.rs", "x.go", "x.tsxyz", "x.jsonc", "Makefile", "", "a.b.c.ts", "x.ts?raw", "x.ts?x=1#L2",
];
const anchors = ["", "", "#L12", "#L12-L20", "#L12-20", "#l3", "#L3-l4", "#L", "#L1#L2", "#Lx", "#frag", "?q=1", "?q=1#L5", ":12", ":12-30"];

function path(): string {
  const root = pick(random, roots);
  const separator = root.includes("\\") && random() < 0.7 ? "\\" : "/";
  const parts = [root, pick(random, middles), pick(random, files)].filter((part, index) => index === 0 || part);
  return parts.join(separator).replace(/\/\//g, random() < 0.8 ? "/" : "//") + pick(random, anchors);
}

const paths: string[] = [
  "", " ", "/", "//", "\\", "src", "README.md#L3", "  /Users/me/src/a.ts  ", "<C:/x/src/a.ts>", "file:///C:/x/docs/a.md#L1-L2",
  "/C:/x/src/a.ts", "/c:\\x\\lib\\a.ts", "http://x/src/a.ts", " https://x", "x%2Fy/src/a.ts", "a%2", "%F0%9F%98%80/x.ts",
];
for (let i = 0; i < 2500; i += 1) paths.push(path());
const pathCases = paths.map((input) => ({ input, output: formatLocalPathForTerminal(input) }));

const labels = [
  "", " ", "`src/App.tsx`", "**src/App.tsx**", "**Docs**", "App.tsx", "App.tsx:12", "App.tsx:12-20", "a.b", "README",
  "docs", "src/x.ts:3", "C:\\x\\src\\a.ts", "`a`", "**a*b**", "label with spaces", "x.ts#L2", "[nested]", "漢字.md",
];
const texts: string[] = [
  "", "- [`src/App.tsx`](C:/Users/Example/Projects/Project/src/App.tsx#L22)\n- [README.md](file:///C:/Users/Example/Projects/Project/README.md)\n- C:\\Users\\Example\\Projects\\Project\\docs\\proof.md#L26\n- [OpenAI](https://platform.openai.com/docs)",
  "see /Users/me/src/a.ts and /home/u/b.md", "(/Users/me/src/a.ts)", "/Users/me/src/a.ts", "x/Users/me/src/a.ts",
  "\t/home/u/x.ts", "\u00a0/home/u/x.ts", "\u3000/home/u/x.ts", "é C:\\x\\a.ts", "éC:\\x\\a.ts", "_C:\\x\\a.ts", "1C:/x/a.md",
  "file:///a b", "xfile:///a", "-file:///a", "file:///a)b", "![img](/Users/me/a.png)", "[a](/Users/me/src/a.ts) [b](/Users/me/src/b.ts)",
  "/workspaces/x/src/a.ts /workspace/x/src/b.ts", "/mnt/c/x/a.ts", "/mnt/cc/x/a.ts", "C:\\a.json", "C:\\x\\a.tsx.bak",
];
for (let i = 0; i < 3000; i += 1) {
  const pieces: string[] = [];
  for (let j = 0; j < int(random, 1, 5); j += 1) {
    const roll = random();
    if (roll < 0.35) pieces.push(`${random() < 0.1 ? "!" : ""}[${random() < 0.5 ? pick(random, labels) : path()}](${random() < 0.15 ? pick(random, ["https://x.y/a", "<C:/x/src/a.ts>", "#anchor", "mailto:a@b"]) : path()})`);
    else if (roll < 0.65) pieces.push(path());
    else pieces.push(inlineText(random, 4));
  }
  texts.push(pieces.join(pick(random, [" ", " ", "\n", "(", ") ", ", ", "\t", "`"])));
}
const inlineCases = texts.map((input) => ({ input, output: formatTerminalAnswerInline(input) }));

writeGolden("ui", "markdown_terminal_answer_format.json", { runtime: runtimeInfo(), paths: pathCases, inline: inlineCases });

/**
 * Records what the harness makes of skill files, of folders of skills, of the catalog it tells
 * the model about and of `/name` in a message. `crates/ubume-agent/tests/skills.rs` replays
 * them.
 */
import { chmodSync, mkdirSync, mkdtempSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { int, isolate, pick, rng, writeGolden } from "../lib.ts";
import { Context, dsh, internals, url } from "./context_lib.ts";

isolate();
// The harness warns about each header it refuses.
process.emitWarning = () => {};
delete process.env.DSH_BUNDLED_SKILL_DIR;

const skill = await dsh("dsh-skill");
const provider = await dsh("dsh-skill-filesystem");
const fsLocal = await dsh("dsh-fs-local");

const random = rng(20261222);
const chance = (p: number) => random() < p;

// --- Headers ---

const header = await internals(
  "dsh-skill-filesystem",
  "async function parseSkillFile(",
  "//#endregion\nexport {",
  ["parseSkillFile"],
  `import { dirname, join } from "node:path";
import { access, readFile, stat } from "node:fs/promises";
import { parse } from ${JSON.stringify(Bun.resolveSync("yaml", dirname(JSON.parse(url("dsh-skill-filesystem")))))};
import { isSkillName } from ${url("dsh-skill")};`,
);

async function parseText(raw: string): Promise<unknown> {
  const fs = { resolve: async (path: string) => path, stat: async () => ({ type: "file" }), readText: async () => raw };
  const ctx = { get: () => fs, logger: { warn() {} } };
  const found = await header.parseSkillFile("x", ctx, undefined);
  if (found === undefined) return null;
  const { metadata: _, ...kept } = found;
  return kept;
}

const wrap = (yaml: string, body = "Body.\n") => `---\n${yaml}\n---\n${body}`;
const base = "name: demo\ndescription: Does a thing";
const values = [
  "demo", "Demo", "de-mo", "-demo", "demo-", "de--mo", "d1", "123", "1", "0", "1.0", "1.5", ".5", "1e3", "0x1", "0o1", "0b1",
  "+1", "-0", ".inf", "-.Inf", ".nan", ".NaN", "true", "True", "TRUE", "tRue", "false", "False", "yes", "no", "on", "off",
  "YES", "null", "Null", "NULL", "~", "''", '""', "'1'", '"0"', '"true"', "'yes'", "'maybe'", "maybe", "2", "[]", "{}",
  "[a, b]", "{a: b}", "a: b", "- a", "&x demo", "*x", "!!str 123", "!!str true", "!!int 1", "!!int abc", "!!bool true",
  '!!bool "true"', "!!float 1", "!!null x", "!!null ''", "! 123", "! true", "!foo bar", "!!binary aGk=", "!!timestamp 2020-01-01",
  "!!set {a: null}", "!!omap [a: 1]", "!!merge <<", "!!seq [a]", "!!map {a: 1}", "!!str [a]", "a #comment", "a#b", "a  b",
  '"a\\tb\\n c"', '"\\x41\\u00e9\\U0001F600"', '"\\q"', '"\\/"', "'it''s'", '"unclosed', "'unclosed", "[unclosed", "{unclosed",
  "|", "|\n  one\n  two", "|-\n  one\n  two\n", "|+\n  one\n\n", ">\n  one\n  two\n\n  three", ">-\n  one\n   more\n  two",
  "|2\n    indented", "plain\n  continued\n\n  again", '"double\n  continued"', "'single\n\n  continued'", "@at", "`tick",
  "%percent", ",comma", "]close", "}close", "#only", "? q", ": c", "a: ", "x:y", "http://a.b:1/c", "- - -", "---x", "...",
  "é漢👍", "\u00a0x\u00a0", "a\u2028b", "a\tb", "\tx", "x\t", "\ufeffx",
];
const keys = ["name", "description", "whenToUse", "disable-model-invocation", "user-invocable", "metadata", "other"];
const legacy = ["disableModelInvocation", "modelInvocable", "userInvocable"];

const headers: string[] = [
  "", "---", "---\n", "---\n---", "---\n---\n", `---\n${base}\n`, `---\n${base}\n---`, `---\n${base}\n---\n`,
  `\ufeff${wrap(base)}`, `\n${wrap(base)}`, ` ${wrap(base)}`, `--- \n${base}\n---\n`, `---\n${base}\n--- \nB`,
  `---\n${base}\n ---\n---\nB`, `---\r\n${base.replace("\n", "\r\n")}\r\n---\r\nBody\r\nmore\r\n`,
  `---\r\r\n${base}\n---\n`, `---\n${base}\n---\r\r\n`, `---\r${base}\r---\r`, wrap(base, "  \n\n body \u00a0\n\t\n"),
  wrap(base, ""), wrap(base, "---\nmore"), wrap(""), wrap("   "), wrap("# only a comment"), wrap("just text"),
  wrap("- a\n- b"), wrap("null"), wrap("{name: demo, description: d}"), wrap("[name, demo]"),
  wrap("name: demo"), wrap("description: d"), wrap("name: ''\ndescription: d"), wrap("name: demo\ndescription: ''"),
  wrap(`${base}\nname: demo`), wrap(`${base}\n"name": other`), wrap(`${base}\nextra: 1\nextra: 2`),
  wrap(`${base}\n1: a\n"1": b`), wrap(`${base}\n1: a\n1.0: b`), wrap(`${base}\n~: a\nnull: b`), wrap(`${base}\n.nan: a\n.nan: b`),
  wrap(`${base}\ntrue: a\nTrue: b`), wrap(`${base}\nmetadata:\n  a: 1\n  a: 2`), wrap(`${base}\nmetadata: {a: 1, a: 2}`),
  wrap(`${base}\nmetadata:\n  - {a: 1, b: {c: 1, c: 2}}`), wrap(`${base}\n? [a]\n: 1\n? [a]\n: 2`),
  wrap(`k: &k name\n*k : demo\ndescription: d`), wrap(`name: other\nk: &k name\n*k : demo\ndescription: d`),
  wrap(`name: &n demo\ndescription: *n`), wrap(`description: *n\nname: &n demo`), wrap(`${base}\nother: *nothing`),
  wrap(`${base}\nother: &a [*a]`), wrap(`${base}\nother: &a {x: *a}`), wrap(`${base}\nx: &n 1\n*n : a\n*n : b`),
  wrap(`${base}\na: &a x\nb: [${Array(99).fill("*a").join(", ")}]`), wrap(`${base}\na: &a x\nb: [${Array(100).fill("*a").join(", ")}]`),
  wrap(`${base}\na: &a []\nb: [${Array(200).fill("*a").join(", ")}]`),
  wrap(`${base}\na: &a [x, x]\nb: &b [*a, *a, *a, *a, *a, *a, *a, *a, *a]\nc: [*b, *b, *b, *b, *b, *b, *b, *b, *b, *b]`),
  wrap(`${base}\na: &a x\nb: &b [*a, *a]\nc: &c [*b, *b]\nd: &d [*c, *c]\ne: &e [*d, *d]\nf: &f [*e, *e]\ng: [*f, *f]`),
  wrap(`${base}\n<<: {disable-model-invocation: true}`), wrap(`base: &b {name: demo}\n<<: *b\ndescription: d`),
  wrap(`${base}\n!!merge <<: {disable-model-invocation: true}`), wrap(`${base}\n!!merge x: {user-invocable: false}`), wrap(`${base}\nx: !!merge <<`),
  wrap(`${base}\n...`), wrap(`${base}\n...\nmore: 1`), wrap(`${base}\n... x`), wrap(`${base}\n--- x`), wrap(`%YAML 1.1\n${base}`),
  wrap(`!!map\n${base}`), wrap(`!!set\n${base}`), wrap(`!foo\n${base}`), wrap(`!!str\n${base}`), wrap(`&top\n${base}`),
  wrap(`name:\n\tdemo\ndescription: d`), wrap(`\tname: demo\ndescription: d`), wrap(`name: demo\n\tdescription: d`),
  wrap(`${base}\nmetadata:\n\ta: 1`), wrap(`${base}\n\t`), wrap(`${base}\n  \t# c`), wrap(`name:\tdemo\ndescription:\td`),
  wrap(`name : demo\ndescription : d`), wrap(`name:demo\ndescription: d`), wrap(`  name: demo\n  description: d`),
  wrap(`  name: demo\ndescription: d`), wrap(`name: demo\n  description: d`), wrap(`name: demo\ndescription: d: e`),
  wrap(`name: demo\ndescription: "d" x`), wrap(`name: demo\ndescription: d\n - x`), wrap(`${base}\n- x`),
  wrap(`${base}\nlist:\n- a\n- b\nx: 1`), wrap(`${base}\n[a]: 1`), wrap(`${base}\n{a: 1}: 2`), wrap(`${base}\n: 1`),
  wrap(`${base}\n? x`), wrap(`${base}\nx: [a,\nb]`), wrap(`${base}\nx: {a: 1,\n b: 2}`), wrap(`${base}\nx: [a]]`),
  wrap(`${base}\nx: [a: 1, b]`), wrap(`${base}\nx: {a, b}`), wrap(`${base}\nx: [ , ]`), wrap(`${base}\nx: [a, , b]`),
  wrap(`${base}\nx: ["a":b]`), wrap(`${base}\nx: {"a":1}`), wrap(`"name":demo\ndescription: d`), wrap(`${base}\n${"x".repeat(1100)}: 1`),
  wrap(`${base}\nx: ${"[".repeat(40)}${"]".repeat(40)}`), wrap(`name: demo\ndescription: ${"long ".repeat(300)}`),
];
for (const value of values) {
  headers.push(wrap(`name: ${value}\ndescription: d`), wrap(`name: demo\ndescription: ${value}`));
  headers.push(wrap(`${base}\nwhenToUse: ${value}`), wrap(`${base}\ndisable-model-invocation: ${value}`));
  headers.push(wrap(`${base}\nuser-invocable: ${value}`), wrap(`${base}\nmetadata: ${value}`));
}
for (const key of legacy) headers.push(wrap(`${base}\n${key}: false`), wrap(`${base}\n"${key}":`), wrap(`${base}\nmetadata:\n  ${key}: 1`));

// Random headers, put together line by line from pieces that are near the edges of the grammar.
const atoms = ["a", "demo", ":", " ", " ", "  ", "-", "?", "#", "'", '"', "[", "]", "{", "}", ",", "&x", "*x", "!", "!!str", "|", ">", "\\", "\t", "true", "0", ".", "%", "@", "\n", "\n  ", "\r", "é", "---", "...", "~", "+"];
for (let i = 0; i < 2500; i += 1) {
  const lines = [chance(0.9) ? "name: demo" : "name: ", "description: d"];
  if (chance(0.5)) lines.push(`disable-model-invocation: ${pick(random, ["true", "false", "yes"])}`);
  for (let k = int(random, 1, 3); k > 0; k -= 1) {
    const piece = Array.from({ length: int(random, 1, 7) }, () => pick(random, atoms)).join("");
    const line = chance(0.4) ? `${pick(random, keys)}: ${piece}` : chance(0.5) ? `  ${piece}` : piece;
    lines.splice(int(random, 0, lines.length), 0, line);
  }
  headers.push(wrap(lines.join("\n")));
}

const headerCases = [];
for (const raw of headers) headerCases.push([raw, await parseText(raw)]);

// --- Folders ---

type Entry = { path: string; content?: string; bytes?: number[]; link?: string; dir?: true; mode?: number };

const file = (name: string, description = `About ${name}`, extra = "") => `---\nname: ${name}\ndescription: ${description}\n${extra}---\n# ${name}\n\nSteps for ${name}.\n`;
const names = ["demo", "two", "apple", "zebra", "a-1", "b2"];

async function tree(entries: Entry[], cwd: string, bundled: boolean) {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "ubume-skills-")));
  const at = (path: string) => join(root, path);
  mkdirSync(at("work"), { recursive: true });
  for (const entry of entries) {
    mkdirSync(dirname(at(entry.path)), { recursive: true });
    if (entry.dir) mkdirSync(at(entry.path), { recursive: true });
    else if (entry.link !== undefined) symlinkSync(entry.link, at(entry.path));
    else writeFileSync(at(entry.path), entry.bytes ? Uint8Array.from(entry.bytes) : entry.content!);
    if (entry.mode !== undefined) chmodSync(at(entry.path), entry.mode);
  }
  const ctx = new Context();
  await ctx.plugin(skill.default);
  await ctx.plugin(fsLocal.default, { cwd: at("work") });
  await ctx.plugin(provider, { watch: false, dshHome: at("dsh"), agentsHome: at("agents"), ...(bundled ? { bundledSkillDir: at("bundled") } : {}) });
  const skills = ctx.get("skills");
  const lookup = { cwd: at(cwd) };
  const plain = (text: string) => text.replaceAll(root, "${root}");
  const snapshot = await skills.snapshot(lookup);
  const found = [];
  for (const summary of snapshot.skills) {
    const loaded = await skills.get(summary.name, lookup);
    found.push({
      name: summary.name,
      description: summary.description,
      source: summary.source,
      model: summary.invocation.modelInvocable,
      user: summary.invocation.userInvocable,
      rendered: loaded === undefined ? null : plain(skill.renderSkillContent(loaded)),
    });
  }
  await ctx.fiber?.dispose?.();
  for (const entry of entries) if (entry.mode !== undefined) chmodSync(at(entry.path), 0o700);
  rmSync(root, { recursive: true, force: true });
  return { entries, cwd, bundled, complete: snapshot.complete, skills: found };
}

const rootsOf = ["work/.dsh/skills", "work/.agents/skills", "dsh/skills", "agents/skills"];
const trees: [Entry[], string?, boolean?][] = [
  [[]],
  [rootsOf.map((r, i) => ({ path: `${r}/demo/SKILL.md`, content: file("demo", `Rank ${i}`) }))],
  [rootsOf.slice(1).map((r, i) => ({ path: `${r}/demo/SKILL.md`, content: file("demo", `Rank ${i}`) }))],
  [rootsOf.slice(2).map((r, i) => ({ path: `${r}/demo/SKILL.md`, content: file("demo", `Rank ${i}`) }))],
  [names.map((name) => ({ path: `work/.agents/skills/${name}.md`, content: file(name) }))],
  [[{ path: "work/.agents/skills/B.md", content: file("demo", "upper") }, { path: "work/.agents/skills/a.md", content: file("demo", "lower") }]],
  [[{ path: "work/.agents/skills/x-y.md", content: file("demo", "one") }, { path: "work/.agents/skills/x_y.md", content: file("demo", "two") }, { path: "work/.agents/skills/xy/SKILL.md", content: file("demo", "three") }]],
  [[{ path: "work/.agents/skills/10.md", content: file("demo", "ten") }, { path: "work/.agents/skills/9.md", content: file("demo", "nine") }]],
  // The project is the nearest folder above with a `.git`, else the folder itself.
  [[{ path: "work/.git", dir: true }, { path: "work/.agents/skills/two.md", content: file("two") }, { path: "work/sub/deep/.agents/skills/demo.md", content: file("demo") }], "work/sub/deep"],
  [[{ path: "work/.git", content: "gitdir: elsewhere" }, { path: "work/.agents/skills/two.md", content: file("two") }], "work/sub"],
  [[{ path: "work/.agents/skills/two.md", content: file("two") }, { path: "work/sub/.agents/skills/demo.md", content: file("demo") }], "work/sub"],
  [[{ path: "dsh/skills/.system/SKILL.md", content: file("demo") }, { path: "agents/skills/.system/SKILL.md", content: file("two") }, { path: "dsh/skills/.hidden.md", content: file("apple") }]],
  [[{ path: "work/.agents/skills/demo.txt", content: file("demo") }, { path: "work/.agents/skills/demo.MD", content: file("demo") }, { path: "work/.agents/skills/deep/er/SKILL.md", content: file("two") }, { path: "work/.agents/skills/empty", dir: true }, { path: "work/.agents/skills/odd/SKILL.md", dir: true }, { path: "work/.agents/skills/lower/skill.md.bak", content: file("apple") }, { path: "work/.agents/skills/zebra.md/SKILL.md", content: file("zebra") }]],
  [[{ path: "work/.agents/skills", content: "a file" }, { path: "agents/skills/demo.md", content: file("demo") }]],
  [[{ path: "work/.agents/skills/bad.md", content: "no header" }, { path: "work/.agents/skills/demo.md", content: file("demo") }, { path: "work/.agents/skills/nul.md", content: file("two") + "\u0000" }, { path: "work/.agents/skills/latin.md", bytes: [...new TextEncoder().encode(file("apple")), 0xff] }, { path: "work/.agents/skills/bom.md", content: "\ufeff" + file("zebra") }]],
  [[{ path: "work/.agents/skills/big.md", content: file("demo") + "line\n".repeat(30000) }]],
  [[{ path: "work/.agents/skills/hidden.md", content: file("demo", "d", "disable-model-invocation: true\n") }, { path: "work/.agents/skills/quiet.md", content: file("two", "d", "user-invocable: false\n") }]],
  // A hidden skill of a better rank hides an open one of a worse rank.
  [[{ path: "work/.agents/skills/demo.md", content: file("demo", "hidden", "disable-model-invocation: true\n") }, { path: "agents/skills/demo.md", content: file("demo", "open") }]],
  [[{ path: "work/.agents/skills/e.md", content: file("demo", "a < b & \"c\" > d") }, { path: "work/a&b<c>/.agents/skills/x.md", content: file("two") }], "work/a&b<c>"],
  [[{ path: "bundled/demo/SKILL.md", content: file("demo") }, { path: "bundled/two.md", content: file("two") }, { path: "agents/skills/two.md", content: file("two", "nearer") }], "work", true],
  [[{ path: "bundled/bom.md", content: "\ufeff" + file("demo") }, { path: "bundled/latin.md", bytes: [...new TextEncoder().encode(file("two")), 0xff, 0x00] }], "work", true],
  [[{ path: "bundled/odd/SKILL.md", dir: true }, { path: "bundled/demo.md", content: file("demo") }, { path: "agents/skills/two.md", content: file("two") }], "work", true],
  // Links are followed, also out of the roots.
  [[{ path: "outside/real/SKILL.md", content: file("demo") }, { path: "outside/flat.md", content: file("two") }, { path: "work/.agents/skills/linked", link: "../../../outside/real" }, { path: "work/.agents/skills/flat.md", link: "../../../outside/flat.md" }, { path: "work/.agents/skills/broken.md", link: "nowhere" }]],
  [[{ path: "outside/skills/demo.md", content: file("demo") }, { path: "agents/skills", link: "../outside/skills" }]],
  [[{ path: "work/.agents/skills/loop.md", link: "loop.md" }, { path: "work/.agents/skills/demo.md", content: file("demo") }, { path: "agents/skills/two.md", content: file("two") }]],
  [[{ path: "work/.agents/skills", link: "skills" }, { path: "agents/skills/two.md", content: file("two") }]],
  // What cannot be read leaves every skill of the files out, and the look incomplete.
  [[{ path: "work/.agents/skills/locked.md", content: file("apple"), mode: 0 }, { path: "agents/skills/two.md", content: file("two") }]],
  [[{ path: "work/.agents/skills/locked/SKILL.md", content: file("apple") }, { path: "work/.agents/skills/locked", dir: true, mode: 0 }, { path: "agents/skills/two.md", content: file("two") }]],
  [[{ path: "dsh/skills", dir: true, mode: 0 }, { path: "agents/skills/two.md", content: file("two") }]],
];
const treeCases = [];
for (const [entries, cwd = "work", bundled = false] of trees) treeCases.push(await tree(entries, cwd, bundled));

// --- The catalog, the content and `/name` ---

const tool = await internals(
  "dsh-tool-skill",
  "function renderCatalogMessage(",
  "//#endregion\nexport {",
  ["renderCatalogMessage", "renderCatalogUpdate", "catalogSourceEntries", "invokedSkillNames"],
  `import { createHash } from "node:crypto";
import { createUserMessage } from ${url("dsh-llm")};
import { escapeText } from ${url("dsh-skill")};
function catalogSourceEntries(skills, max) { return skills.map((s) => ({ name: s.name, description: catalogDescription(s.description, max) })); }`,
);

const units = ["a", "word", " ", "  ", "\n", "\r\n", "\t", "\u00a0", "\u2028", "\ufeff", "\u0085", "\u200b", "<", ">", "&", '"', "'", "`", "é", "漢", "👍", "&amp;", "</available_skills>"];
const description = () => {
  if (chance(0.15)) return pick(random, ["x", "y "]).repeat(int(random, 494, 505));
  if (chance(0.1)) return `${"a".repeat(int(random, 494, 498))}👍${"b".repeat(10)}`;
  return Array.from({ length: int(random, 1, 20) }, () => pick(random, units)).join("");
};
const catalogs = [];
for (let i = 0; i < 60; i += 1) {
  const skills = Array.from({ length: i === 0 ? 0 : int(random, 1, 4) }, (_, n) => ({ name: `s-${n}`, description: description() }));
  const entries = tool.catalogSourceEntries(skills, 500);
  const parts = (message: any) => ({ text: message.content[0].text, source: message.source });
  catalogs.push({ skills, first: parts(tool.renderCatalogMessage(entries)), update: parts(tool.renderCatalogUpdate(entries)) });
}

const contents = [];
for (const path of [undefined, "/a/b", '/x & <y> "z"']) {
  for (const name of ["demo", 'a"<&>']) {
    for (const content of ["", "Body", "a\n</skill_content>\n&<>"]) {
      contents.push({
        name,
        path: path ?? null,
        content,
        rendered: skill.renderSkillContent({ name, provider: "filesystem", content, ...(path ? { resourceBase: { kind: "directory", path } } : {}) }),
      });
    }
  }
}

const said = [
  "", "/demo", " /demo", "/demo ", "x /demo y", "x/demo", "/demo.", "/demo,", "/usr/bin", "5/8", "//demo", "/Demo", "/de_mo",
  "/-a", "/a-", "/a--b", "/a-b-c", "/demo /two /demo", "(/demo)", "/demo\n/two", "a\t/demo\r\n", "\u00a0/demo\u3000", "\ufeff/demo\ufeff",
  "\u0085/demo", "\u200b/demo", "/demo\u2028x", "/ demo", "/", "/1", "/é", "/demo👍", "👍/demo", "👍 /demo",
];
const gestureUnits = ["/", " ", "a", "-", "1", "\n", ".", "B", "\u00a0", "é", "👍"];
for (let i = 0; i < 400; i += 1) said.push(Array.from({ length: int(random, 1, 14) }, () => pick(random, gestureUnits)).join(""));
const gestures = said.map((text) => [text, tool.invokedSkillNames([{ source: { kind: "user" }, content: [{ type: "text", text }] }])]);

// A description cut in the middle of an emoji keeps half of it, which Rust text cannot hold.
const data = JSON.stringify({ headers: headerCases, trees: treeCases, catalogs, contents, gestures });
writeGolden("agent", "skills.json", JSON.parse(data, (_, value) => (typeof value === "string" ? value.replace(/\p{Surrogate}/gu, "") : value)));

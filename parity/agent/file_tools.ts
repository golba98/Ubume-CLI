/**
 * Records what the harness's own file and search tools do, run through its tool runtime on a
 * temporary folder. Each case is a list of steps (files to set up, calls to make) with what the
 * reference answered and what it left on disk; `crates/ubume-agent/tests/file_tools.rs` replays
 * the steps.
 */
import { execFileSync } from "node:child_process";
import * as fs from "node:fs";
import { join } from "node:path";
import { load, writeGolden } from "../lib.ts";

// Outside `/tmp` (which every session may write) and outside any git work tree (whose ignore
// rules would reach into the searched folders).
const base = fs.realpathSync(fs.mkdtempSync(join(fs.realpathSync("/var/tmp"), "ubume-files-")));
const slashName = `ubume-files-golden-${process.pid}`;
const temporary = join(base, "temporary");
const home = join(base, "home");
for (const folder of [temporary, home]) fs.mkdirSync(folder, { recursive: true });
Object.assign(process.env, { TMPDIR: temporary, HOME: home, USERPROFILE: home });
for (const name of ["XDG_CONFIG_HOME", "GIT_CONFIG_GLOBAL", "RIPGREP_CONFIG_PATH"]) delete process.env[name];

const dsh = (name: string) => load(`node_modules/@deepseek-ai/${name}/lib/index.js`);
const { Context, Service } = await load("node_modules/@deepseek-ai/cordis/lib/index.js");
const plugins: [unknown, object?][] = [];
const systemPrompt = (await dsh("dsh-system-prompt")).default;
const toolRuntime = (await dsh("dsh-tools")).default;
const subprocess = (await dsh("dsh-subprocess-local")).default;
const sandboxed = (await dsh("dsh-fs-sandbox")).default;
const policyPlugin = await dsh("dsh-fs-observation-policy");
const toolFs = await dsh("dsh-tool-fs");
const toolSearch = await dsh("dsh-tool-fs-search");
const toolEditor = await dsh("dsh-tool-str-replace-editor");

const asked: string[] = [];
let answer = "allowed-once";
let spilled: { name: string; content: string }[] = [];
let spillFails = false;

class Policy extends Service {
  defaultMode = "workspace-write";
  constructor(ctx: unknown) {
    super(ctx, "sandboxPolicy");
  }
  resolve({ session }: { session?: { mode: string; header: { cwd: string } } } = {}) {
    return { mode: session?.mode ?? this.defaultMode, workspaceRoot: session?.header.cwd ?? base };
  }
}
class Approval extends Service {
  constructor(ctx: unknown) {
    super(ctx, "approval");
  }
  async request({ toolName, reason }: { toolName: string; reason: string }) {
    asked.push(`${toolName}: ${reason}`);
    return answer;
  }
}
class Spill extends Service {
  constructor(ctx: unknown) {
    super(ctx, "spillStore");
  }
  async saveText({ suggestedName, content }: { suggestedName: string; content: string }) {
    if (spillFails) throw new Error("full");
    spilled.push({ name: suggestedName, content });
    return { locator: `/spill/${suggestedName}`, retrievalHint: "Use read with offset/limit, or grep this path to search within it." };
  }
}

const ctx = new Context();
plugins.push(
  [Policy],
  [Approval],
  [Spill],
  [systemPrompt],
  [toolRuntime],
  [subprocess],
  [sandboxed, { cwd: base }],
  [policyPlugin],
  [toolFs, toolFs.Config({})],
  [toolSearch, toolSearch.Config({ sampleOverCapGlobResults: false })],
  [toolEditor, toolEditor.Config({})],
);
for (const [plugin, config] of plugins) await ctx.plugin(plugin, config);
await new Promise((done) => setTimeout(done, 200));

const names = ["edit", "glob", "grep", "read", "str_replace_editor", "write"];
const schemas = ctx.tools
  .schemas()
  .filter((schema: { name: string }) => names.includes(schema.name))
  .sort((a: { name: string }, b: { name: string }) => (a.name < b.name ? -1 : 1))
  .map(({ name, description, parameters }: Record<string, unknown>) => ({ name, description, parameters }));
if (schemas.length !== names.length) throw new Error(`tools missing: ${JSON.stringify(schemas.map((s: { name: string }) => s.name))}`);

/** Text given as parts, so that long files stay small in the golden. */
type Text = string | [string, number][];
const spell = (text: Text) => (typeof text === "string" ? text : text.map(([unit, count]) => unit.repeat(count)).join(""));

type Step =
  | { write: string; text?: Text; base64?: string; mtime?: number }
  | { mkdir: string }
  | { symlink: string; to: string }
  | { chmod: string; mode: number }
  | { remove: string }
  | { rename: string; to: string }
  | { mtime: string; seconds: number }
  | { answer: string }
  | { spillFails: boolean }
  | { mode: string }
  | { fifo: string }
  | { call: string; args: Record<string, unknown>; got?: unknown };
type Case = { name: string; mode?: string; steps: Step[] };

const cases: Case[] = [];
const add = (name: string, steps: Step[], mode?: string) => cases.push({ name, mode, steps });

const call = (tool: string, args: Record<string, unknown>): Step => ({ call: tool, args });
const read = (file_path: string, more: Record<string, unknown> = {}) => call("read", { file_path, ...more });
const write = (file_path: string, content: string, more: Record<string, unknown> = {}) =>
  call("write", { file_path, content, ...more });
const edit = (file_path: string, old_string: string, new_string: string, more: Record<string, unknown> = {}) =>
  call("edit", { file_path, old_string, new_string, ...more });
const editor = (command: string, path: string, more: Record<string, unknown> = {}) =>
  call("str_replace_editor", { command, path, ...more });
const glob = (pattern: string, more: Record<string, unknown> = {}) => call("glob", { pattern, ...more });
const grep = (pattern: string, more: Record<string, unknown> = {}) => call("grep", { pattern, ...more });
const file = (path: string, text: Text = "one\ntwo\nthree\n"): Step => ({ write: path, text });
const bytes = (path: string, data: number[]): Step => ({ write: path, base64: Buffer.from(data).toString("base64") });

// Arguments of every kind.
add("arguments that do not fit", [
  read(" "),
  call("read", {}),
  call("read", { file_path: 1 }),
  call("read", { file_path: "a", offset: "1", limit: true, extra: 1 }),
  call("write", {}),
  call("write", { file_path: "a", content: null }),
  call("edit", { file_path: "a", old_string: "x" }),
  call("edit", { file_path: "a", old_string: "x", new_string: "y", replace_all: "yes" }),
  call("str_replace_editor", { command: "delete", path: "/a" }),
  call("str_replace_editor", { command: "view", path: "/a", view_range: [1.5, 2] }),
  call("str_replace_editor", { command: "view", path: "/a", view_range: "1" }),
  call("str_replace_editor", { command: "insert", path: "/a", insert_line: "1", new_str: 2 }),
  call("glob", {}),
  call("glob", { pattern: 1, path: 2 }),
  call("grep", { pattern: "a", include: ["x"] }),
  write("a", "x", { sandbox_permissions: "read-only", justification: "why" }),
  write("a", "x", { sandbox_permissions: "all" }),
]);
add("values that do not fit", [
  file("a"),
  read("a", { offset: 0 }),
  read("a", { offset: 1.5 }),
  read("a", { offset: -1 }),
  read("a", { limit: 0 }),
  read("a", { limit: 2001 }),
  read("a", { offset: 4 }),
  read("a", { offset: 1e21 }),
  read("a", { offset: 2, limit: 1, unknown: true }),
  write("", "x"),
  edit("a", "", "x"),
  edit("a", "x", "x"),
  edit("  ", "x", "y"),
  glob(" "),
  glob("*", { path: " " }),
  grep(""),
  grep("x", { path: "" }),
  grep("x", { include: " " }),
  grep("x", { include: "!*.js" }),
  grep("x", { include: "*.js,*.ts" }),
  grep("x", { include: "{a,b}}," }),
]);
add("escalation arguments that come alone", [
  write("a", "x", { sandbox_permissions: "danger-full-access" }),
  write("a", "x", { justification: "why" }),
  write("a", "x", { sandbox_permissions: "danger-full-access", justification: " \n" }),
  edit("a", "x", "y", { sandbox_permissions: "danger-full-access" }),
  edit("a", "x", "y", { justification: "why" }),
  write("a", "x", { sandbox_permissions: "workspace-write", justification: "why" }),
]);

// Reading.
add("reading ordinary files", [
  file("a.txt"),
  read("a.txt"),
  read("${ws}/a.txt", { offset: 3 }),
  file("noeol", "x\ny"),
  read("noeol", { limit: 1 }),
  file("empty", ""),
  read("empty"),
  read("empty", { offset: 2 }),
  file("newline", "\n"),
  read("newline"),
  file("crlf", "a\r\nb\rc\r\n\r\nd\r"),
  read("crlf"),
  file("src/x.TS", "const a = 1;\n"),
  read("src/x.TS"),
  file("src/.gitignore", "x\n"),
  read("src/.gitignore"),
  file("name with ' \" [*]?{a,b}.md", "quoted\n"),
  read("name with ' \" [*]?{a,b}.md"),
  read("src/../a.txt"),
  read("./src//x.TS"),
]);
add("reading what is not text", [
  bytes("nul", [97, 0, 98]),
  read("nul"),
  { write: "late-nul", text: [["a", 8192], ["\0", 1]] },
  read("late-nul", { limit: 1 }),
  bytes("latin", [97, 233, 10]),
  read("latin"),
  bytes("half", [97, 0xe2, 0x82]),
  read("half"),
  bytes("bom", [0xef, 0xbb, 0xbf, 104, 105, 10]),
  read("bom"),
  bytes("boms", [0xef, 0xbb, 0xbf, 0xef, 0xbb, 0xbf, 10]),
  read("boms"),
  bytes("utf16", [0xff, 0xfe, 104, 0]),
  read("utf16"),
  { mkdir: "folder" },
  read("folder"),
  read("missing"),
  read("missing/deeper"),
  file("plain"),
  read("plain/child"),
  read("a\0b"),
]);
add("long lines and many lines", [
  { write: "long", text: [["a", 2000], ["\n", 1], ["b", 2001], ["\n", 1], ["漢", 3000], ["\n", 1]] },
  read("long"),
  { write: "cut", text: [["a", 1999], ["👍", 2], ["\n", 1], ["a", 1998], ["👍", 2], ["\n", 1]] },
  read("cut"),
  { write: "wide", text: [["👩‍👩‍👧‍👦 e\u0301 漢\t\u001b[31m\n", 3]] },
  read("wide"),
  { write: "many", text: [["x\n", 2500]] },
  read("many"),
  read("many", { offset: 2000, limit: 400 }),
  read("many", { offset: 2500 }),
  read("many", { offset: 2501 }),
]);
add("the byte limit of a read", [
  { write: "bytes", text: [[`${"é".repeat(1000)}\n`, 30]] },
  read("bytes"),
  read("bytes", { offset: 26 }),
  read("bytes", { offset: 1, limit: 3 }),
  { write: "exact", text: [[`${"a".repeat(1023)}\n`, 50], [`${"b".repeat(1024)}\n`, 1]] },
  read("exact"),
  { write: "over", text: [[`${"a".repeat(1023)}\n`, 50], [`${"b".repeat(1025)}\n`, 1]] },
  read("over"),
  read("over", { limit: 50 }),
]);
add("a file over ten megabytes is streamed", [
  { write: "big", text: [["0123456789abcde\n", 660000]] },
  read("big", { offset: 659999 }),
  read("big", { offset: 660001 }),
  { write: "big-line", text: [["漢", 3600000], ["\nlast", 1]] },
  read("big-line"),
  { write: "big-nul", text: [["a", 100], ["\0", 1], ["a", 10500000]] },
  read("big-nul"),
  { write: "big-late-nul", text: [["a\n", 5300000], ["\0", 1]] },
  read("big-late-nul", { limit: 1 }),
]);

// Writing.
add("writing new and seen files", [
  write("new.txt", "fresh\n"),
  write("new.txt", "again\n"),
  write("deep/er/new.txt", ""),
  write("deep/er/new.txt", "a\r\nb"),
  file("seen"),
  write("seen", "no"),
  read("seen"),
  write("seen", "one\ntwo\nTHREE\n"),
  write("seen", "one\ntwo\nTHREE\n"),
  read("later"),
  write("later", "made"),
  { write: "diff", text: [["line\n", 30], ["mid\n", 1], ["line\n", 30]] },
  read("diff"),
  write("diff", `head\n${"line\n".repeat(30)}MID\n${"line\n".repeat(30)}tail`),
  file("crlf", "a\r\nb\r\n"),
  read("crlf"),
  write("crlf", "a\nc\n"),
  bytes("bin", [0, 1, 2]),
  { mtime: "bin", seconds: 1000 },
  write("bin", "text"),
  bytes("latin", [233]),
  write("name with spaces & 'quotes' [x]*.txt", "q"),
  write("bom", "\ufeffkept"),
  write("unicode", "👩‍👩‍👧‍👦 漢 e\u0301\n"),
]);
add("writing over what changed or is no file", [
  file("a"),
  read("a"),
  file("a", "changed by someone\n"),
  write("a", "mine"),
  read("a"),
  { remove: "a" },
  write("a", "mine"),
  read("a"),
  write("a", "mine"),
  { remove: "a" },
  { mkdir: "a" },
  write("a", "mine"),
  write("folder-never-read", "x"),
  { mkdir: "d" },
  write("d", "x"),
  file("f"),
  write("f/child", "x"),
]);
add("a diff is not made against ten megabytes", [
  { write: "big", text: [["a\n", 5242880]] },
  read("big", { limit: 1 }),
  write("big", "small\n"),
  write("big", [..."ab"].join("\n")),
]);

// Editing.
add("editing", [
  file("a", "alpha\nbeta\ngamma\nbeta\n"),
  edit("a", "alpha", "x"),
  read("a"),
  edit("a", "delta", "x"),
  edit("a", "beta", "x"),
  edit("a", "beta", "BETA", { replace_all: true }),
  edit("a", "alpha\nBETA", "one line"),
  edit("a", "gamma\n", ""),
  edit("a", "a", "a\n", { replace_all: false }),
  edit("never", "a", "b"),
  read("gone"),
  edit("gone", "a", "b"),
  write("made", "by me\n"),
  edit("made", "me", "you"),
]);
add("editing keeps the line endings most lines have", [
  file("crlf", "a\r\nb\r\nc\n"),
  read("crlf"),
  edit("crlf", "a\nb", "A\nB"),
  edit("crlf", "A\r\n", "a\r\n"),
  edit("crlf", "a\r\n", "a\n"),
  file("lf", "a\nb\nc\r\n"),
  read("lf"),
  edit("lf", "c\n", "C\n"),
  file("tie", "a\r\nb\n"),
  read("tie"),
  edit("tie", "b", "B\r\n"),
  { write: "late", text: [["x", 4094], ["\r\n", 1], ["y\n", 3]] },
  read("late"),
  edit("late", "y\ny", "z"),
  file("lone", "a\r\r\nb\rc\r\n"),
  read("lone"),
  edit("lone", "b\rc", "d"),
  file("noeol", "a\nb"),
  read("noeol"),
  edit("noeol", "b", "c"),
  bytes("bom", [0xef, 0xbb, 0xbf, 104, 105, 10]),
  read("bom"),
  edit("bom", "hi", "ho"),
]);
add("editing what changed or is not text", [
  file("a"),
  read("a"),
  file("a", "one\ntwo\nfour\n"),
  edit("a", "one", "1"),
  { remove: "a" },
  edit("a", "one", "1"),
  { mkdir: "a" },
  edit("a", "one", "1"),
  bytes("nul", [97]),
  read("nul"),
  bytes("nul", [97, 0]),
  edit("nul", "a", "b"),
  read("nul"),
  { write: "late-nul", text: [["a", 9000], ["\0", 1]] },
  read("late-nul"),
  edit("late-nul", "aaa", "b"),
  bytes("latin", [97]),
  read("latin"),
  bytes("latin", [97, 233]),
  edit("latin", "a", "b"),
]);

// str_replace_editor.
add("the editor views files", [
  file("a"),
  editor("view", "a"),
  editor("view", "  "),
  editor("view", "${ws}/a"),
  editor("view", "${ws}/a", { view_range: [2, 3] }),
  editor("view", "${ws}/a", { view_range: [2, -1] }),
  editor("view", "${ws}/a", { view_range: [4, 4] }),
  editor("view", "${ws}/a", { view_range: null, file_text: null, old_str: null, new_str: null, insert_line: null }),
  editor("view", "${ws}/a", { view_range: [] }),
  editor("view", "${ws}/a", { view_range: [1] }),
  editor("view", "${ws}/a", { view_range: [1, 2, 3] }),
  editor("view", "${ws}/a", { view_range: [0, 1] }),
  editor("view", "${ws}/a", { view_range: [5, 5] }),
  editor("view", "${ws}/a", { view_range: [1, 5] }),
  editor("view", "${ws}/a", { view_range: [3, 2] }),
  editor("view", "${ws}/a", { view_range: [2, -2] }),
  editor("view", "${ws}/missing"),
  file("crlf", "a\r\nb"),
  editor("view", "${ws}/crlf"),
  file("empty", ""),
  editor("view", "${ws}/empty"),
  bytes("nul", [0]),
  editor("view", "${ws}/nul"),
  { write: "long", text: [["0123456789\n", 3000]] },
  editor("view", "${ws}/long"),
  { write: "cut", text: [["a", 15850], ["👍", 80]] },
  editor("view", "${ws}/cut"),
]);
add("the editor lists folders", [
  file("b.txt"),
  file("Z.txt"),
  file("a-dir/z"),
  file("a-dir/deeper/er/est"),
  file("a/y"),
  file("a.d/y"),
  file(".hidden/x"),
  file("a-dir/.dot"),
  file("node_modules/m"),
  file("a-dir/__pycache__/p"),
  file("é/漢"),
  file("😀"),
  file("\ufb01"),
  { symlink: "l-folder", to: "a-dir" },
  { symlink: "l-file", to: "b.txt" },
  { symlink: "l-gone", to: "nowhere" },
  { symlink: "l-out", to: "${outside}" },
  { write: "${outside}/seen.txt", text: "x" },
  editor("view", "${ws}"),
  editor("view", "${ws}/a-dir/"),
  editor("view", "${ws}", { view_range: [1, 2] }),
]);
add("the editor lists a large folder", [
  ...Array.from({ length: 400 }, (_, index) => file(`many/file-number-${index}-with-a-long-name`, "")),
  editor("view", "${ws}/many"),
]);
add("the editor creates files", [
  editor("create", "${ws}/new/file", { file_text: "a\r\nb\n" }),
  editor("create", "${ws}/new/file", { file_text: "other" }),
  editor("create", "${ws}/new", { file_text: "other" }),
  editor("create", "${ws}/x"),
  editor("create", "${ws}/x", { file_text: null }),
  editor("create", "rel", { file_text: "" }),
  editor("create", "${ws}/empty", { file_text: "" }),
  editor("str_replace", "${ws}/empty", { old_str: "x" }),
]);
add("the editor replaces text", [
  file("a", "alpha\nbeta\ngamma\nbeta\n"),
  editor("str_replace", "${ws}/a", { old_str: "alpha" }),
  editor("view", "${ws}/a"),
  editor("str_replace", "${ws}/a"),
  editor("str_replace", "${ws}/a", { old_str: "" }),
  editor("str_replace", "${ws}/a", { old_str: null, new_str: "x" }),
  editor("str_replace", "${ws}/a", { old_str: "alpha", new_str: null }),
  editor("str_replace", "${ws}/a", { old_str: "nothing", new_str: "x" }),
  editor("str_replace", "${ws}/a", { old_str: "beta", new_str: "x" }),
  editor("str_replace", "${ws}/a", { old_str: "alpha\n", new_str: "A\n" }),
  editor("str_replace", "${ws}/a", { old_str: "gamma\n" }),
  editor("str_replace", "${ws}", { old_str: "a" }),
  editor("str_replace", "${ws}/missing", { old_str: "a" }),
  file("crlf", "a\r\nb\r\n"),
  editor("view", "${ws}/crlf"),
  editor("str_replace", "${ws}/crlf", { old_str: "a\nb", new_str: "x" }),
  editor("str_replace", "${ws}/crlf", { old_str: "a\r\n", new_str: "x\n" }),
  file("changed"),
  editor("view", "${ws}/changed"),
  file("changed", "different\n"),
  editor("str_replace", "${ws}/changed", { old_str: "different", new_str: "x" }),
  editor("str_replace", "${ws}/changed", { old_str: "nothing", new_str: "x" }),
]);
add("the editor inserts lines", [
  file("a"),
  editor("insert", "${ws}/a", { insert_line: 0, new_str: "x" }),
  editor("view", "${ws}/a"),
  editor("insert", "${ws}/a", { new_str: "x" }),
  editor("insert", "${ws}/a", { insert_line: 0 }),
  editor("insert", "${ws}/a", { insert_line: null, new_str: null }),
  editor("insert", "${ws}/a", { insert_line: -1, new_str: "x" }),
  editor("insert", "${ws}/a", { insert_line: 5, new_str: "x" }),
  editor("insert", "${ws}/a", { insert_line: 0, new_str: "zero\nhalf" }),
  editor("insert", "${ws}/a", { insert_line: 6, new_str: "" }),
  editor("insert", "${ws}/a", { insert_line: 2, new_str: "two\n" }),
  editor("insert", "${ws}", { insert_line: 0, new_str: "x" }),
  editor("insert", "${ws}/missing", { insert_line: 0, new_str: "x" }),
]);

// Searching.
const tree: Step[] = [
  { write: "a.js", text: "const needle = 1;\nneedle();\n", mtime: 3000 },
  { write: "src/b.js", text: "// needle\n", mtime: 1000 },
  { write: "src/deep/c.ts", text: "let Needle = 2;\nnee\ndle\n", mtime: 2000 },
  { write: "docs/a b 'c' [d].md", text: "needle in a quoted name\n", mtime: 4000 },
  { write: ".hidden/h.js", text: "needle hidden\n", mtime: 5000 },
  { write: ".dotfile", text: "needle dot\n", mtime: 500 },
  { write: ".gitignore", text: "ignored/\n*.log\n", mtime: 100 },
  { write: ".ignore", text: "dot-ignored\n", mtime: 101 },
  { write: ".rgignore", text: "rg-ignored\n", mtime: 102 },
  { write: "ignored/i.js", text: "needle ignored\n", mtime: 6000 },
  { write: "x.log", text: "needle log\n", mtime: 7000 },
  { write: "dot-ignored", text: "needle\n", mtime: 7100 },
  { write: "rg-ignored", text: "needle\n", mtime: 7200 },
  { write: ".git/config", text: "needle git\n", mtime: 8000 },
  { write: "src/.git/deeper", text: "needle git\n", mtime: 8100 },
  { write: ".svn/entries", text: "needle svn\n", mtime: 8200 },
  { write: "bin", text: "needle\n\0needle\n", mtime: 900 },
  { symlink: "l-file", to: "a.js" },
  { symlink: "l-folder", to: "src" },
  { symlink: "l-gone", to: "nowhere" },
  { write: "${outside}/o.js", text: "needle outside\n", mtime: 1500 },
  { symlink: "l-out", to: "${outside}" },
  { fifo: "pipe" },
];
add("glob finds files oldest first", [
  ...tree,
  glob("*"),
  glob("*.js"),
  glob("**/*.js"),
  glob("src/*.js"),
  glob("src/**"),
  glob("/a.js"),
  glob("a.js"),
  glob("*.{js,ts}"),
  glob("?.ts"),
  glob("[ab].js"),
  glob("!*.js"),
  glob("**/.git/**"),
  glob("*", { path: "src" }),
  glob("*.js", { path: "src/" }),
  glob("*", { path: "." }),
  glob("*", { path: "./src" }),
  glob("*", { path: "${ws}/src" }),
  glob("*", { path: "${ws}" }),
  glob("*", { path: "src/deep/.." }),
  glob("src/*", { path: "src" }),
  glob("*", { path: ".git" }),
  glob("*", { path: "a.js" }),
  glob("*.ts", { path: "a.js" }),
  glob("*", { path: "${outside}" }),
  glob("*", { path: "../outside" }),
  glob("*", { path: "l-folder" }),
  glob("*", { path: "l-file" }),
  glob("*.none"),
  glob("-x"),
  glob("A.JS"),
  glob("docs/a b 'c' \\[d\\].md"),
]);
add("glob refuses bad patterns and paths", [
  file("a"),
  glob("["),
  glob("{a"),
  glob("a**b/["),
  glob("*", { path: "nowhere" }),
  glob("*", { path: "a/child" }),
  glob("*", { path: "a\0b" }),
  glob("a\0b"),
]);
add("glob reports a folder it cannot read", [
  file("open/a"),
  file("locked/b"),
  { chmod: "locked", mode: 0 },
  glob("*"),
  grep("one"),
  { chmod: "locked", mode: 0o755 },
]);
add("glob keeps the oldest hundred", [
  ...Array.from({ length: 101 }, (_, index): Step => ({ write: `f${index}`, text: "", mtime: 10000 - index })),
  glob("*"),
  { spillFails: true },
  glob("*"),
  { spillFails: false },
  glob("f1?"),
  { remove: "f100" },
  glob("*"),
]);
add("glob bounds what the interface gets", [
  ...Array.from({ length: 100 }, (_, index): Step => ({
    write: `${"d".repeat(200)}/${"e".repeat(200)}/${"f".repeat(200)}/${"g".repeat(100)}${index}`,
    text: "",
    mtime: 1000 + index,
  })),
  glob("*"),
]);
add("grep searches what is not hidden or ignored", [
  ...tree,
  grep("needle"),
  grep("Needle"),
  grep("(?i)needle", { include: "*.ts" }),
  grep("needle", { include: "*.{js,ts}" }),
  grep("needle", { include: "src/**" }),
  grep("needle", { include: ".*" }),
  grep("needle", { include: "*.log" }),
  grep("needle", { path: "src" }),
  grep("needle", { path: "src/" }),
  grep("needle", { path: "." }),
  grep("needle", { path: "${ws}/src" }),
  grep("needle", { path: "a.js" }),
  grep("needle", { path: "a.js", include: "*.ts" }),
  grep("needle", { path: "x.log" }),
  grep("needle", { path: ".hidden" }),
  grep("needle", { path: ".dotfile" }),
  grep("needle", { path: ".git" }),
  grep("needle", { path: "bin" }),
  grep("needle", { path: "l-file" }),
  grep("needle", { path: "l-folder" }),
  grep("needle", { path: "${outside}" }),
  grep("needle", { path: "ignored" }),
  grep("no such text"),
  grep(" "),
  grep("^$"),
  grep("\\bneedle\\b"),
  grep("needle\\s*=\\s*\\d+"),
  grep("-x"),
]);
add("grep applies ignore files of a git work tree", [
  { mkdir: ".git" },
  file(".git/info/exclude", "excluded\n"),
  file(".gitignore", "ignored\n"),
  file("ignored", "needle\n"),
  file("excluded", "needle\n"),
  file("sub/.gitignore", "!ignored\n"),
  file("sub/ignored", "needle\n"),
  file("kept", "needle\n"),
  grep("needle"),
  grep("needle", { path: "sub" }),
]);
add("grep reads a global ignore file in a git work tree only", [
  { write: "${home}/.gitconfig", text: "[core]\n\texcludesFile = ~/global-ignore\n" },
  { write: "${home}/global-ignore", text: "globally\n" },
  file("globally", "needle\n"),
  file("kept", "needle\n"),
  grep("needle"),
  { mkdir: ".git" },
  grep("needle"),
  { remove: "${home}/.gitconfig" },
  { write: "${home}/.config/git/ignore", text: "kept\n" },
  grep("needle"),
  { remove: "${home}/.config/git/ignore" },
  { remove: "${home}/global-ignore" },
]);
add("grep shows lines as they are", [
  file("crlf", "needle\r\nneedle \r\r\nneedle"),
  bytes("latin", [...Buffer.from("needle "), 233, 10, ...Buffer.from("needle\n")]),
  bytes("bom", [0xef, 0xbb, 0xbf, ...Buffer.from("needle\n")]),
  bytes("utf16", [0xff, 0xfe, ...Buffer.from("needle\n", "utf16le")]),
  { write: "long", text: [["needle ", 1], ["漢", 700], ["\n", 1], ["needle", 1], ["a", 1994], ["\n", 1], ["needle", 1], ["a", 1995], ["\n", 1]] },
  file("wide", "needle 👩‍👩‍👧‍👦 e\u0301\t\u001b[31m\n"),
  grep("needle", { path: "crlf" }),
  grep("needle$", { path: "crlf" }),
  grep("needle", { path: "latin" }),
  grep("needle", { path: "bom" }),
  grep("^needle", { path: "utf16" }),
  grep("needle", { path: "long" }),
  grep("needle", { path: "wide" }),
]);
add("grep handles binary files", [
  { write: "early", text: "needle\n\0\nneedle\n" },
  { write: "late", text: [["needle\n", 1], ["x\n", 100000], ["\0needle\n", 1]] },
  grep("needle"),
  grep("needle", { path: "early" }),
]);
add("grep refuses bad patterns and paths", [
  file("a"),
  grep("("),
  grep("[z-a]"),
  grep("a{2,1}"),
  grep("(?<=a)b"),
  grep("\\1"),
  grep("a\nb"),
  grep("a\\nb"),
  grep("\0"),
  grep("\\x00"),
  grep("one", { include: "[" }),
  grep("one", { include: "{a" }),
  grep("one", { path: "nowhere" }),
  grep("one", { path: "a/child" }),
  grep("one", { path: "a\0b" }),
  grep("(", { path: "nowhere" }),
]);
add("grep keeps two hundred and fifty matches", [
  { write: "a", text: [["needle\n", 250]] },
  grep("needle"),
  { write: "a", text: [["needle\n", 251]] },
  grep("needle"),
  { spillFails: true },
  grep("needle"),
  { spillFails: false },
  { write: "a", text: [["needle\n", 1]] },
  grep("needle"),
  { write: "a", text: [[`needle ${"x".repeat(3000)}\n`, 260]] },
  grep("needle"),
]);
add("grep stops at twenty million bytes of output", [
  { write: "a", text: [[`${"a".repeat(999)}\n`, 21000]] },
  grep("a{999}"),
]);

// What may be written where.
for (const mode of ["read-only", "workspace-write", "danger-full-access"]) {
  const t = `\${tmp}`;
  add(
    `sandbox ${mode} writes`,
    [
      { write: "${outside}/seen", text: "outside\n" },
      { write: "inside", text: "inside\n" },
      { write: ".git/config", text: "git\n" },
      { symlink: "l-out", to: "${outside}" },
      { symlink: "l-out-file", to: "${outside}/seen" },
      { symlink: "l-dangling", to: "${outside}/not-yet" },
      { symlink: "l-in", to: "inside" },
      { write: `${t}/seen`, text: "temporary\n" },
      write("new", "x"),
      write("deep/new", "x"),
      write("inside", "x"),
      read("inside"),
      write("inside", "changed\n"),
      edit("inside", "changed", "edited"),
      read(".git/config"),
      edit(".git/config", "git", "GIT"),
      write(".git/new", "x"),
      write("${outside}/new", "x"),
      write("../outside/new2", "x"),
      write("sub/../../outside/new3", "x"),
      write("l-out/new4", "x"),
      write("${ws}-sibling/new", "x"),
      read("${outside}/seen"),
      write("${outside}/seen", "x"),
      edit("${outside}/seen", "outside", "changed"),
      edit("../outside/unread", "a", "b"),
      read("l-out-file"),
      write("l-out-file", "through\n"),
      edit("l-out-file", "outside", "through"),
      write("l-dangling", "x"),
      edit("l-dangling", "a", "b"),
      read("l-dangling"),
      write("l-dangling", "x"),
      read("l-in"),
      write("l-in", "by link\n"),
      write(`${t}/new`, "x"),
      read(`${t}/seen`),
      edit(`${t}/seen`, "temporary", "edited"),
      write("${slashtmp}/new", "x"),
      editor("create", "${ws}/by-editor", { file_text: "x" }),
      editor("create", "${outside}/by-editor", { file_text: "x" }),
      editor("view", "${outside}/seen"),
      editor("str_replace", "${outside}/seen", { old_str: "outside", new_str: "x" }),
      editor("insert", "${outside}/seen", { insert_line: 0, new_str: "x" }),
      editor("str_replace", "${outside}/seen", { old_str: "nothing", new_str: "x" }),
    ],
    mode,
  );
  add(
    `sandbox ${mode} link swapped in after reading`,
    [
      { write: "${outside}/a", text: "outside\n" },
      { write: "folder/a", text: "inside\n" },
      { write: "file", text: "inside\n" },
      read("folder/a"),
      read("file"),
      { rename: "folder", to: "folder-was" },
      { symlink: "folder", to: "${outside}" },
      write("folder/a", "swapped\n"),
      edit("folder/a", "outside", "swapped"),
      { remove: "file" },
      { symlink: "file", to: "${outside}/a" },
      write("file", "swapped\n"),
      edit("file", "outside", "swapped"),
    ],
    mode,
  );
  add(
    `sandbox ${mode} escalation`,
    [
      write("${outside}/a", "1", { sandbox_permissions: "danger-full-access", justification: "to write outside" }),
      write("${outside}/a", "2"),
      write("${outside}/b", "3", { sandbox_permissions: "workspace-write", justification: "to write" }),
      { answer: "rejected" },
      write("${outside}/c", "4", { sandbox_permissions: "danger-full-access", justification: "please" }),
      { answer: "cancelled" },
      write("${outside}/c", "4", { sandbox_permissions: "danger-full-access", justification: "please" }),
      { answer: "unavailable" },
      write("${outside}/c", "4", { sandbox_permissions: "danger-full-access", justification: "please" }),
      { answer: "allowed-once" },
      read("${outside}/a"),
      edit("${outside}/a", "1", "5", { sandbox_permissions: "danger-full-access", justification: "to edit" }),
      edit("${outside}/a", "5", "6"),
    ],
    mode,
  );
}

/** Every file, folder and link below `root`, with what it holds. */
function snapshot(root: string): Record<string, unknown> {
  const found: Record<string, unknown> = {};
  const walk = (folder: string, under: string) => {
    for (const name of fs.readdirSync(folder).sort()) {
      // The subprocess service's own folder has a random name.
      if (name.startsWith("dsh-subprocess-")) continue;
      const path = join(folder, name);
      const key = under + name;
      const info = fs.lstatSync(path);
      if (info.isSymbolicLink()) found[key] = { link: fs.readlinkSync(path) };
      else if (info.isDirectory()) {
        found[key] = { folder: true };
        walk(path, `${key}/`);
      } else if (info.isFile()) {
        const data = fs.readFileSync(path);
        const mode = info.mode & 0o777;
        if (data.length > 2000) {
          const sha = new Bun.CryptoHasher("sha256").update(data).digest("hex");
          found[key] = { mode, sha256: sha, length: data.length };
        } else found[key] = { mode, base64: data.toString("base64") };
      }
    }
  };
  walk(root, "");
  return found;
}

/** The script runs under Bun, the product under Node: a refused NUL byte is quoted as Node does. */
function asNode(text: string): string {
  if (!text.includes("without null bytes")) return text;
  return text.replace(/Received "(.*)"$/s, (_, path: string) => `Received '${path.replaceAll("\\u0000", "\\x00")}'`);
}

/** ripgrep lists files in the order it finishes them, so record them in path order. */
function byPath(a: string, b: string): number {
  return Buffer.compare(Buffer.from(a), Buffer.from(b));
}
function sortSections(text: string): string {
  if (!text.startsWith("Found ")) return text;
  const [header, ...sections] = text.split("\n\n");
  const footer = sections.at(-1)?.startsWith("(") ? sections.splice(-1) : [];
  sections.sort((a, b) => byPath(a.split("\n")[0]!, b.split("\n")[0]!));
  return [header, ...sections, ...footer].join("\n\n");
}

process.umask(0o022);
let number = 0;
const recorded = [];
for (const each of cases) {
  number += 1;
  const root = join(base, `case-${number}`);
  const ws = join(root, "ws");
  const outside = join(root, "outside");
  const slashtmp = `/tmp/${slashName}-${number}`;
  for (const folder of [ws, outside, slashtmp]) fs.mkdirSync(folder, { recursive: true });
  fs.rmSync(temporary, { recursive: true, force: true });
  fs.rmSync(home, { recursive: true, force: true });
  for (const folder of [temporary, home]) fs.mkdirSync(folder, { recursive: true });

  const places: [string, string][] = [
    ["${ws}", ws],
    ["${outside}", outside],
    ["${tmp}", temporary],
    ["${slashtmp}", slashtmp],
    ["${home}", home],
  ];
  const real = (text: string) => places.reduce((out, [mark, path]) => out.replaceAll(mark, path), text);
  const under = (path: string) => (real(path).startsWith("/") ? real(path) : join(ws, real(path)));
  const marked = (value: unknown): unknown => {
    if (typeof value === "string") {
      let out = value.toWellFormed();
      // `/tmp` resolves elsewhere on macOS.
      for (const [mark, path] of places) out = out.replaceAll(path, mark);
      return out
        .replaceAll(/\.(\d+)\.[0-9a-f-]{36}\.tmpdir/g, ".PID.UUID.tmpdir")
        .replaceAll(root, "${root}");
    }
    if (Array.isArray(value)) return value.map(marked);
    if (value !== null && typeof value === "object")
      return Object.fromEntries(Object.entries(value).map(([key, entry]) => [key, marked(entry)]));
    return value;
  };
  const withPlaces = (value: unknown): unknown => {
    if (typeof value === "string") return real(value);
    if (Array.isArray(value)) return value.map(withPlaces);
    if (value !== null && typeof value === "object")
      return Object.fromEntries(Object.entries(value).map(([key, entry]) => [key, withPlaces(entry)]));
    return value;
  };

  const session = { id: "s", mode: each.mode ?? "workspace-write", header: { cwd: ws, id: "s" } };
  const agent = { session, options: {} };
  answer = "allowed-once";
  spillFails = false;
  let calls = 0;
  for (const step of each.steps) {
    if ("call" in step) {
      asked.length = 0;
      spilled = [];
      calls += 1;
      const result = await ctx.tools.execute({
        callId: `c${calls}`,
        name: step.call,
        arguments: withPlaces(step.args),
        agent,
        signal: new AbortController().signal,
      });
      let text = asNode(result.content.map((block: { text: string }) => block.text).join(""));
      let meta = result.meta as { files?: { path: string }[] } | undefined;
      if (step.call === "grep" && !result.isError) {
        text = sortSections(text);
        if (meta?.files) meta = { ...meta, files: [...meta.files].sort((a, b) => byPath(a.path, b.path)) };
        spilled = spilled.map((each) => ({ ...each, content: sortSections(each.content) }));
      }
      step.got = marked({
        text,
        ...(result.isError ? { isError: true } : {}),
        ...(result.error?.info ? { info: result.error.info } : {}),
        ...(meta !== undefined ? { meta } : {}),
        ...(asked.length > 0 ? { asked: [...asked] } : {}),
        ...(spilled.length > 0 ? { spilled } : {}),
      });
    } else if ("write" in step) {
      const path = under(step.write);
      fs.mkdirSync(join(path, ".."), { recursive: true });
      fs.writeFileSync(path, step.base64 === undefined ? spell(step.text ?? "") : Buffer.from(step.base64, "base64"));
      if (step.mtime !== undefined) fs.utimesSync(path, step.mtime, step.mtime);
    } else if ("mkdir" in step) fs.mkdirSync(under(step.mkdir), { recursive: true });
    else if ("symlink" in step) fs.symlinkSync(real(step.to), under(step.symlink));
    else if ("chmod" in step) fs.chmodSync(under(step.chmod), step.mode);
    else if ("remove" in step) fs.rmSync(under(step.remove), { recursive: true });
    else if ("rename" in step) fs.renameSync(under(step.rename), under(step.to));
    else if ("mtime" in step) fs.utimesSync(under(step.mtime), step.seconds, step.seconds);
    else if ("answer" in step) answer = step.answer;
    else if ("spillFails" in step) spillFails = step.spillFails;
    else if ("fifo" in step) execFileSync("mkfifo", [under(step.fifo)]);
  }
  const after = marked({ ws: snapshot(ws), outside: snapshot(outside), tmp: snapshot(temporary), slashtmp: snapshot(slashtmp) });
  recorded.push({ name: each.name, ...(each.mode ? { mode: each.mode } : {}), steps: each.steps, after });
  fs.rmSync(slashtmp, { recursive: true, force: true });
}
fs.rmSync(base, { recursive: true, force: true });
writeGolden("agent", "file_tools.json", { schemas, cases: recorded });
process.exit(0);

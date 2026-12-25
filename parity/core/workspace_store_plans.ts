/**
 * Goldens for reviewed-plan storage (`src/core/workspace/planStorage.ts`): plan markdown as the
 * review shows it, the plan folder for each platform and set of variables, the name and bytes
 * of a saved plan, and what reading a plan file gives.
 *
 * Machine paths are written as `<base>`. Windows is left out of the folder cases: the reference
 * joins with the host's separator whatever platform it is asked about, which only matches
 * Windows when run there.
 */
import { setSystemTime } from "bun:test";
import { mkdirSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { int, isolate, load, pick, rng, writeGolden } from "../lib.ts";

const base = isolate();
const { normalizePlanReviewMarkdown, resolvePlanDir, savePlan, readPlan } = await load(
  "src/core/workspace/planStorage.ts",
);
// The random part of a plan's name is written as `<random>`.
const mask = (text: string) => text.replace(/(-[0-9a-f]{8})-[0-9a-f]{8}\.md/g, "$1-<random>.md");
const norm = (text: string | null) => (text === null ? null : mask(text.split(base).join("<base>")));

// ─── Markdown ─────────────────────────────────────────────────────────────────

const roots: (string | null | undefined)[] = [
  undefined,
  null,
  "",
  "   ",
  "/work/app",
  "/work/app/",
  "/work/app///",
  " /work/app ",
  "C:\\work\\app",
  "C:\\work\\app\\\\",
  "C:/work/app/",
  "/",
];

const hand: string[] = [
  "",
  "\n",
  "**Summary**\n- item:\n1. step:\nGoals:",
  "## Plan\n### Steps:\n# Risks\n#### Too deep",
  "Summary:\n  Context  \n**Bold Label:**\n**Not closed\nA very long label that has more than forty-nine characters in it:",
  "Edit /work/app/src/a.ts now",
  "Edit /work/app/src/a.ts and `/work/app/docs/b.md` (and /work/app/tests/c.ts)",
  "See C:\\Users\\me\\proj\\src\\main.rs.",
  "See D:\\data\\notes\\x.txt, then E:/x/y/z/w.md; and F:\\a",
  "Open C:\\work\\app\\src\\lib.rs and C:/work/app/bin/run",
  "Path //work/app/src/a.ts and /etc/hosts and /a/b",
  "\u001b[31mred\u001b[0m text\r\nnext\rline",
  "tabs\there\tand\t\tthere",
  "one\n\n\n\n\nfive blanks\n\n\n\nfour",
  "tokens used\nuser\nreal line\nassistant\nTask:\ncodex",
  "Reading additional input from stdin...\nkeep me",
  "──────────\n-----\n=====\ntext",
  "- bullet: with colon\n* star: item\n10. numbered: item\n1) paren: item",
  "Résumé:\n日本語:\nemoji 😀:\nA/B & C-D:",
  "   Indented Label   \n\tTabbed Label:\t",
  "Label\u00a0With\u00a0Nbsp:",
  "**Risks**:\n__Under__:\n*Star*:",
  "Step 1: do x\nStep 2: do y",
  "\u0007bell\u0008back\u007fdel\u009bcsi",
  "\u001b]0;title\u0007after osc",
  "C:\\\nC:/\nC:\\a",
];

const tokens = [
  "Summary",
  "**Plan**",
  "## Steps",
  "Goals:",
  "- item",
  "* item",
  "1. step",
  "text",
  " ",
  "  ",
  "\t",
  "\n",
  "\n\n",
  "\r\n",
  "\r",
  ":",
  "/work/app",
  "/work/app/src/a.ts",
  "C:\\work\\app\\src\\x.ts",
  "D:/other/place/file.md",
  "`",
  "(",
  ")",
  "\u001b[1m",
  "\u001b[0m",
  "\u001b]8;;http://x\u0007",
  "tokens used",
  "user",
  "assistant",
  "─────",
  "é",
  "😀",
  "\u00a0",
  "\u3000",
  "\ufeff",
  "Task:",
  "/",
  "\\",
  "#",
  "###",
  "####",
  "**",
];
const random = rng(0x91a7);
const generated: string[] = [];
for (let index = 0; index < 600; index += 1) {
  let text = "";
  const length = int(random, 1, 30);
  for (let part = 0; part < length; part += 1) text += pick(random, tokens);
  generated.push(text);
}

const markdown: unknown[] = [];
for (const text of hand) {
  for (const root of roots) {
    markdown.push({
      text,
      root: root === undefined ? "<undefined>" : root,
      out: normalizePlanReviewMarkdown(text, root),
    });
  }
}
generated.forEach((text, index) => {
  const root = roots[index % roots.length];
  markdown.push({
    text,
    root: root === undefined ? "<undefined>" : root,
    out: normalizePlanReviewMarkdown(text, root),
  });
});

// ─── Plan folder ──────────────────────────────────────────────────────────────

const variables = ["UBUME_PLAN_DIR", "UBUME_DATA_DIR", "XDG_DATA_HOME", "CODEXA_PLAN_DIR"];
const values: Record<string, (string | undefined)[]> = {
  UBUME_PLAN_DIR: [undefined, "", "/custom/plans", "  /spaced/plans  "],
  UBUME_DATA_DIR: [undefined, "", "/custom/data", "  /spaced/data  "],
  XDG_DATA_HOME: [undefined, "", "/custom/xdg", "   "],
  CODEXA_PLAN_DIR: [undefined, "/legacy/plans"],
};
const saved = Object.fromEntries(variables.map((name) => [name, process.env[name]]));
const folders: unknown[] = [];
const combos: Record<string, string | undefined>[] = [{}];
for (const name of variables) {
  const next: Record<string, string | undefined>[] = [];
  for (const combo of combos)
    for (const value of values[name]!) next.push({ ...combo, [name]: value });
  combos.splice(0, combos.length, ...next);
}
for (const platform of ["darwin", "linux"]) {
  for (const env of combos) {
    for (const name of variables) {
      if (env[name] === undefined) delete process.env[name];
      else process.env[name] = env[name];
    }
    folders.push({ platform, env, dir: norm(resolvePlanDir(platform)) });
  }
}
for (const name of variables) {
  if (saved[name] === undefined) delete process.env[name];
  else process.env[name] = saved[name];
}

// ─── Saving ───────────────────────────────────────────────────────────────────

const plans = join(base, "plans");
const saves: unknown[] = [];
const contents = ["# My Plan", "", "# Test Plan\n\n- Step 1\n- Step 2\n", "crlf\r\nline", "😀 é\u0000nul"];
const workspaces = ["/some/workspace", "/workspace", "", "C:\\work\\app", "/日本語/プロジェクト", "/a b/c"];
const times = [
  "2026-03-04T05:06:07.089Z",
  "1999-12-31T23:59:59.999Z",
  "2026-01-01T00:00:00.000Z",
  "1970-01-01T00:00:00.000Z",
  "+010000-01-01T00:00:00.000Z",
];
let saveIndex = 0;
for (const time of times) {
  for (const workspace of workspaces) {
    const content = contents[saveIndex % contents.length]!;
    saveIndex += 1;
    setSystemTime(new Date(time));
    process.env.UBUME_PLAN_DIR = join(plans, `save-${saveIndex}`);
    const path = savePlan(content, workspace);
    saves.push({
      time,
      workspace,
      content,
      dir: `<base>/plans/save-${saveIndex}`,
      path: norm(path),
      files: path === null ? [] : readdirSync(join(plans, `save-${saveIndex}`)).map(mask),
      mode: path === null ? null : statSync(path).mode & 0o777,
      dirMode: path === null ? null : statSync(join(plans, `save-${saveIndex}`)).mode & 0o777,
      readBack: path === null ? null : readPlan(path),
    });
  }
}
setSystemTime();

// A plan folder that cannot be made, or holds a NUL, gives no path.
writeFileSync(join(base, "a-file"), "x");
const failures: unknown[] = [];
for (const dir of [join(base, "a-file"), join(base, "a-file", "below"), `${base}/bad\u0000/path`]) {
  process.env.UBUME_PLAN_DIR = dir;
  failures.push({ dir: norm(dir), path: norm(savePlan("content", "/workspace")) });
}
process.env.UBUME_PLAN_DIR = plans;

// ─── Reading ──────────────────────────────────────────────────────────────────

const reads: unknown[] = [];
const samples: [string, number[] | "dir" | "missing"][] = [
  ["plain.md", [...Buffer.from("hello plan")]],
  ["empty.md", []],
  ["bom.md", [0xef, 0xbb, 0xbf, 0x68, 0x69]],
  ["invalid.md", [0x61, 0xff, 0x62, 0xc3, 0x28, 0xe2, 0x82, 0x63, 0xf0, 0x9f, 0x98]],
  ["surrogate.md", [0xed, 0xa0, 0x80, 0x7a]],
  ["overlong.md", [0xc0, 0xaf, 0xe0, 0x80, 0xaf]],
  ["nul.md", [0x00, 0x41]],
  ["folder", "dir"],
  ["missing.md", "missing"],
];
mkdirSync(join(base, "reads"), { recursive: true });
for (const [name, bytes] of samples) {
  const path = join(base, "reads", name);
  if (bytes === "dir") mkdirSync(path);
  else if (bytes !== "missing") writeFileSync(path, Buffer.from(bytes));
  reads.push({ name, bytes, text: readPlan(path) });
}
reads.push({ name: "<nul in path>", bytes: "missing", text: readPlan(`${base}/x\u0000.md`) });

writeGolden("core", "workspace_store_plans.json", { markdown, folders, saves, failures, reads });

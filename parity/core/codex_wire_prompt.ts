/**
 * Goldens for `core/codex/codexPrompt.ts`: write-intent and cleanup detection, execution-mode
 * upgrades, hollow-response classification and its message, blocked-cleanup detection, and
 * the exact text of the wrapped, planning and plan-execution prompts.
 *
 * Writes `codex_wire_prompt_heuristics.json` and `codex_wire_prompt_build.json`.
 */
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";

isolate();
const prompt = await import(oracle("src/core/codex/codexPrompt.ts"));

const random = rng(7_120_826);
const bool = () => random() < 0.5;

const WORDS = [
  // actions
  "create", "Create", "MAKE", "make", "build", "implement", "add", "generate", "write",
  "scaffold", "fix", "edit", "update", "refactor", "cleanup", "clean up", "Clean Up", "delete",
  "remove", "prune", "purge", "wipe", "nuke", "format", "rm -rf", "rm  -RF", "rmdir /s",
  "del /f", "del /q", "del /x",
  // nouns
  "file", "files", "folder", "folders", "directory", "directories", "artifact", "artifacts",
  "generated", "cache", "caches", "cached", "dist", "coverage", "app", "component", "script",
  "cli", "project", "test", "tests", "bug", "feature", "everything", "entire", "whole", "repo",
  "repository", "workspace", "all", "contents", "clearly safe", "safe generated",
  "build artifact", "build artifacts", "temporary", "temp", "tmp", "out", ".cache",
  "node_modules", "document",
  // file types
  "py", "python", "ts", "tsx", "js", "jsx", "json", "md", "html", "css", "sql", "yaml", "yml",
  "toml", "text", "markdown", "new", "a", "an",
  // glue and prose
  "about", "saying", "for", "called", "named", "with", "save as", "the", "please", "only",
  "explain", "how", "array", "sorting", "works", "hello", "Hello", "weather", "and",
  "notes.txt", "'my file'", "\"quoted name\"", "x.tar.gz", "report.md", "a.b", "file.toolongext",
  // hostile
  "ma\u212ae", "\u212aelvin", "ta\u017fk", "\u017fcript", "fi\u0131e", "\u0130mplement",
  "créate", "日本語", "👩🏽‍💻", "e\u0301", "\u0000", "\u0007", "\u001b[31m", "\u0085",
  "fileé", "éfile", "_file", "file_", "file-", "-file", "file1", "\u00a0", "\ufeff",
];
const SEPARATORS = [" ", " ", " ", "  ", "\t", "\n", "\r\n", "\u00a0", "\u2028", "\u3000", "\u0085", "", ".", ", ", "/"];

function sentence(min = 0, max = 7): string {
  let text = "";
  const count = int(random, min, max);
  for (let index = 0; index < count; index += 1) {
    if (index > 0) text += pick(random, SEPARATORS);
    text += pick(random, WORDS);
  }
  const roll = random();
  if (roll < 0.1) text = `  ${text}  `;
  else if (roll < 0.15) text = `\n${text}\n`;
  else if (roll < 0.18) text = `\ufeff${text}\u00a0`;
  return text;
}

const FILE_PROMPTS = [
  "make a file",
  "create a new file",
  "Create a text file about my cat",
  "write a markdown document",
  "make a file called notes.txt",
  "create file named \"todo list\"",
  "generate a python script for scraping",
  "add a js file with hello world",
  "make a file how much i love rean go",
  "create a file save as out.md",
  "make a script",
  "write an file",
  "create new document about x.y z",
  "make a file\nwith two lines",
  "make a file\u2028sep",
  "create a ts file called index.ts",
  "make\ta\tfile\tnamed\tx",
  "MAKE A FILE CALLED README.MD",
  "make a file called 'a b.txt'",
  "make filecalled x",
  "make a files",
  "create a document",
  "  create a file   ",
  "create a file ",
  "make a file about .hidden",
  "make a file called x.abcdef",
  "make a file called x.abcde",
  "ma\u212ae a file",
  "make a \u017fcript",
];

const RESPONSES = [
  "", "   ", "Hello.", "Hi!", "Hey", "Sure.", "Okay", "Sounds good", "ok!", "OK.", "got it",
  "Understood!!", "I'm ready.", "I am here", "i'm happy to help!", "How can I help you today?",
  "how can i assist now!", "How can I help", "Thanks.", "Thank you!", "No problem", "Will do",
  "Noted", "you're welcome!", "Can you clarify?", "Could you specify the path?",
  "What do you mean?", "Which file should I edit, can you tell me?", "Please explain more.",
  "where is it? please provide", "Let me think about that.", "Done, created the file.",
  "I wrote it", "Here:\n```js\nconsole.log('hi');\n```", "[QUESTION]: which one?",
  "[question]: lower", "Updated the module.",
  "I've created the file at src/utils/helper.ts with the requested utility functions. The module exports three helpers.",
  "This is a fairly long response that does not confirm anything at all but keeps talking for more than eighty characters.",
  "Hello.\nSecond line", "Hello\u2028", "Hello\u00a0", "Hello\ufeff", "Hello\u0085",
  "\u212aelvin", "Hi there friend", "Sure!.", "Ok?", "what\u2028do you mean", "Can you mean",
  "Can you explain", "could you  tell me something", "日本語", "👩🏽‍💻".repeat(30),
  "é".repeat(79), "é".repeat(80), "x".repeat(79), "x".repeat(80),
];

const COMMANDS = [
  "rm -rf dist", "Remove-Item -Recurse -Force node_modules", "del /f /q build\\out.js",
  "erase cache", "unlink tmp/a.lock", "rmdir build", "ls -la", "xrm foo", "echo rm",
  "git status; rm .git/index.lock", "cd x && rm -r y", "cmd|del x", "RM -RF dist",
  "remove-itemx", "", "   ", "rm\u00a0x", "rm\u2028x", "unlinked", "del", "rm\r\n-rf x",
];
const SUMMARIES = [
  undefined, null, "", "EPERM: operation not permitted, unlink 'C:\\repo\\dist\\a.js'",
  "Access to the path 'C:\\repo\\node_modules\\x' is denied.",
  "rm: cannot remove 'dist/x': Permission denied",
  "fatal: Unable to create '/repo/.git/index.lock': File exists.",
  "The process cannot access the file because it is being used by another process: 'C:\\a\\b.dll'",
  "EBUSY: resource busy or locked, rmdir \"/repo/build\"", "access to /a/b was denied",
  "Access is denied.", "permission denied 'x.txt'", "text file busy", "config.lock present",
  "error: .git\\refs\\heads\\main.lock exists", "EACCES, open '/repo/x'", "Completed",
  "Exit code 1", "failed to delete \"/tmp/x,;:\"", "unable to unlink 'a.lock'.",
  "device or resource busy", "EPERMx", "access   to   the   path   z   denied",
  "file is in use \"q\"", "something.lockfile", "foo.lock.", "Access to the path '' is denied",
  "EPERM, rm \n'x'", "cannot remove '   '",
];
const STATUSES = ["failed", "failed", "failed", "completed", "running"];

const heuristics = [];
for (let index = 0; index < 4000; index += 1) {
  const text = index < FILE_PROMPTS.length * 2 ? pick(random, FILE_PROMPTS) : sentence();
  const response = random() < 0.5 ? pick(random, RESPONSES) : sentence(0, 5);
  const hollow = prompt.detectHollowResponse(text, response);
  const raw = random() < 0.2 ? undefined : pick(random, [response, "", "raw text"]);
  const verbose = random() < 0.3 ? undefined : bool();
  heuristics.push({
    prompt: text,
    response,
    writeIntent: prompt.promptHasWriteIntent(text),
    safeCleanup: prompt.isClearlySafeGeneratedCleanupRequest(text),
    upgrade: prompt.resolveExecutionMode(pick(random, ["suggest", "auto-edit", "full-auto"]), text),
    hollow,
    raw,
    verbose,
    formatted: prompt.formatHollowResponse(hollow, raw, verbose),
  });
}
// The execution-mode decision for every mode, kept beside the requested mode.
const upgrades = [];
for (const entry of heuristics.slice(0, 600)) {
  for (const mode of ["suggest", "auto-edit", "full-auto"]) {
    upgrades.push({ mode, prompt: entry.prompt, decision: prompt.resolveExecutionMode(mode, entry.prompt) });
  }
}
for (const entry of heuristics) delete (entry as Record<string, unknown>).upgrade;

const cleanups = [];
for (let index = 0; index < 3000; index += 1) {
  let command = pick(random, COMMANDS);
  if (random() < 0.3) command = `${command}${pick(random, SEPARATORS)}${sentence(0, 3)}`;
  let summary = pick(random, SUMMARIES);
  if (random() < 0.25) summary = `${summary ?? ""}${pick(random, SEPARATORS)}${pick(random, SUMMARIES) ?? ""}`;
  const activity: Record<string, unknown> = {
    id: `tool-${index}`,
    command,
    status: pick(random, STATUSES),
    startedAt: 1000,
  };
  if (summary !== undefined) activity.summary = summary;
  cleanups.push({ activity, failure: prompt.getBlockedCleanupFailure(activity) });
}

writeGolden("core", "codex_wire_prompt_heuristics.json", { heuristics, upgrades, cleanups });

const SANDBOXES = ["read-only", "workspace-write", "danger-full-access", "weird"];
const INSTRUCTIONS = [
  undefined,
  null,
  { path: "/workspace/AGENTS.md", content: "Prefer small, focused changes." },
  { path: "C:\\repo\\AGENTS.md", content: "   " },
  { path: "AGENTS.md", content: "\n  Line one\nLine two\u00a0\n" },
  { path: "", content: "日本語の指示" },
];

const builds = [];
for (let index = 0; index < 900; index += 1) {
  const text = random() < 0.15 ? pick(random, FILE_PROMPTS) : sentence(0, 9);
  const mode = pick(random, ["suggest", "auto-edit", "full-auto"]);
  const form = random();
  let runtime: Record<string, unknown>;
  let result: string;
  const instructionsRoll = random();
  const options =
    instructionsRoll < 0.15 ? undefined : { projectInstructions: pick(random, INSTRUCTIONS) };
  if (form < 0.2) {
    runtime = { kind: "mode", mode };
    result = prompt.buildCodexPrompt(text, mode, undefined, options);
  } else if (form < 0.6) {
    const policy: Record<string, unknown> = {
      approvalPolicy: pick(random, ["untrusted", "on-request", "never"]),
      sandboxMode: pick(random, SANDBOXES),
    };
    const plan = random();
    if (plan < 0.33) policy.planMode = true;
    else if (plan < 0.66) policy.planMode = false;
    runtime = { kind: "mode", mode, policy };
    result = prompt.buildCodexPrompt(text, mode, policy, options);
  } else {
    const resolved = {
      mode,
      planMode: bool(),
      policy: { sandboxMode: pick(random, SANDBOXES.slice(0, 3)) },
    };
    runtime = { kind: "runtime", ...resolved };
    result = prompt.buildCodexPrompt(text, resolved, undefined, options);
  }
  builds.push({ prompt: text, runtime, options: options ?? null, result });
}

const FEEDBACK = [undefined, null, { mode: "revise", text: "Make it shorter." }, { mode: "constraints", text: "  Use Rust.  " }, { mode: "revise", text: "   " }, { mode: "constraints", text: "" }];
const PLANS = [undefined, null, "", "   ", "## Files\n- hello.py", "\n  1. Step\n"];
const planning = [];
for (let index = 0; index < 400; index += 1) {
  const constraints = [];
  const count = int(random, 0, 3);
  for (let c = 0; c < count; c += 1) constraints.push(sentence(0, 4));
  const params: Record<string, unknown> = { task: sentence(0, 6) };
  if (bool()) params.constraints = constraints;
  const plan = pick(random, PLANS);
  if (plan !== undefined) params.currentPlan = plan;
  const feedback = pick(random, FEEDBACK);
  if (feedback !== undefined) params.pendingFeedback = feedback;
  planning.push({ params, result: prompt.buildPlanningPrompt(params) });
}

const executions = [];
for (let index = 0; index < 300; index += 1) {
  const constraints = [];
  const count = int(random, 0, 3);
  for (let c = 0; c < count; c += 1) constraints.push(sentence(0, 4));
  const params: Record<string, unknown> = { task: sentence(0, 6), approvedPlan: pick(random, PLANS.slice(2)) as string };
  if (bool()) params.constraints = constraints;
  executions.push({ params, result: prompt.buildPlanExecutionPrompt(params) });
}

writeGolden("core", "codex_wire_prompt_build.json", { builds, planning, executions });

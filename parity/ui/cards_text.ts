/**
 * Goldens for the text helpers of the `cards` package: the sanitize and normalize stages of the
 * output pipeline, progress-block body lines, shell-wrapper stripping and friendly action labels,
 * tool consent labels, visible run activity and its stats line, thinking-block coalescing, and
 * the cache-key helpers (`textCacheToken`, `rowCacheKey`).
 */
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { INLINE, inlineText, WORDS } from "./markdown_corpus.ts";

isolate();
const { sanitizeOutput, normalizeOutput } = await load("src/ui/render/outputPipeline.ts");
const { formatProgressBlockBodyLines } = await load("src/ui/timeline/progressEntries.ts");
const view = await load("src/ui/timeline/runActivityView.ts");
const { textCacheToken, rowCacheKey } = await load("src/ui/timeline/measure/caches.ts");
const { summarizeRunActivity } = await load("src/core/workspace/workspaceActivity.ts");
const { createTestRuntime } = await load("src/test/runtimeTestUtils.ts");

const random = rng(20261216);
const chance = (probability: number) => random() < probability;

// ── Hostile text ─────────────────────────────────────────────────────────────────────────────
const HOSTILE = [
  "", " ", "\n", "\n\n\n\n\n\n", "a\r\nb", "a\rb", "a\r\n\r\n\r\n\r\n\r\nb", "\t", "a\tb", "\t\tindented",
  "\u001b[31mred\u001b[0m", "\u001b]52;c;attack\u0007after", "bell\u0007", "null\u0000byte", "del\u007fete",
  "c1\u0085next\u009bx", "back\bspace", "line\u2028sep", "para\u2029sep", "form\ffeed", "vert\u000btab",
  "\ufeffbom", "zero\u200bwidth", "\u001bPdcs\u001b\\after", "\u001b[2Jclear", "trailing   \nspaces\t\t\nend",
  "tokens used\nanswer", "tokens used: 1234", "codex\n", "thinking\nreal", "exec\nbash -lc ls", "user\nprompt",
  "[2025-01-01T00:00:00] codex", "----", "--------", "OpenAI Codex v0.1", "workdir: /tmp", "model: gpt",
  "漢字 日本語のテキスト 👩🏽‍💻 e\u0301", "x".repeat(300), "word ".repeat(80), "   leading", "only   ",
  "a\n\n\n\nb\n\n\n\n\nc", "\n\n\n\n", "\r\n\r\n\r\n\r\n", "\u3000ideographic\u3000space",
];

function hostileText(): string {
  const pieces: string[] = [];
  const count = int(random, 1, 6);
  for (let i = 0; i < count; i += 1) {
    pieces.push(chance(0.5) ? pick(random, HOSTILE) : inlineText(random, 6));
  }
  let text = "";
  for (const piece of pieces) text += (text ? pick(random, ["\n", " ", "", "\n\n", "\r\n", "\n\n\n\n\n"]) : "") + piece;
  return text;
}

const pipelineInputs = [...HOSTILE, ...Array.from({ length: 300 }, hostileText)];
const pipeline = pipelineInputs.map((raw) => {
  const sanitized = sanitizeOutput(raw);
  return { raw, sanitized, normalized: normalizeOutput(raw), normalizedSanitized: normalizeOutput(sanitized) };
});

// ── Progress block bodies ────────────────────────────────────────────────────────────────────
const progress: { text: string; width: number; lines: string[] }[] = [];
for (const text of HOSTILE) {
  for (const width of [0, 1, 2, 3, 5, 8, 13, 20, 40, 80]) {
    progress.push({ text, width, lines: formatProgressBlockBodyLines(text, width) });
  }
}
for (let i = 0; i < 400; i += 1) {
  const text = hostileText();
  const width = int(random, 1, 170);
  progress.push({ text, width, lines: formatProgressBlockBodyLines(text, width) });
}

// ── Commands ─────────────────────────────────────────────────────────────────────────────────
const WRAPPERS = [
  "", "pwsh ", "pwsh.exe ", "PWSH.EXE ", "powershell ", "PowerShell.exe ", "powershell.exe\t",
  '"C:\\Program Files\\PowerShell\\7\\pwsh.exe" ', '"C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe" ',
  '"C:\\x\\POWERSHELL" ', '"pwsh.exe" ', '"C:\\a"b\\pwsh.exe" ', "cmd ", "cmd.exe ", "CMD.exe ", "cmd.EXE ",
  "bash ", "bash  ", "bash\u00a0", "Bash ", "sh ", "zsh ", "pwshx ", "xpwsh ",
];
const FLAGS = [
  "-Command ", "-command  ", "-COMMAND\t", "-Command\u3000", "-Command", "/c ", "/C ", "/c\t", "-lc ", "-lc\u00a0",
  "-c ", "", "-Command\n", "/c\n",
];
const INNER = [
  "git status", "'git status'", '"npm install"', "'unterminated", 'unterminated"', '"a"b"', "'", '"', '""', "''",
  "  spaced  ", "'  padded  '", 'grep -r \\"TODO\\" ./src', 'grep \\"x\\" C:\\Users\\me\\proj\\src\\a.ts',
  "Get-Content C:\\Users\\Example\\Project\\README.md", "Get-Content /Users/me/project/README.md", "ls -la",
  "rg --files", "tsc --noEmit", "bun run typecheck", "line1\nline2", "dir\u3000/b", "cat src/index.ts",
  "'Get-ChildItem | Where-Object { $_.Name -match \\\"requirements\\\" }'", "filesystem:read_file",
  "web search: TypeScript union types", "[a.ts](/Users/me/p/a.ts#L3)", "file:///C:/p/src/x.ts", "漢字 👩🏽‍💻",
  "echo 'a' 'b'", "\"quoted\" middle \"quoted\"", "x", "", "\\\"", "-Command 'nested'",
];

const commands = new Set<string>([
  `"C:\\Program Files\\PowerShell\\7\\pwsh.exe" -Command 'Get-ChildItem -Force | Select-Object Name,Mode,Length'`,
  `"C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe" -Command "Get-Content package.json"`,
  `pwsh.exe -Command 'git status'`, `pwsh -Command "npm install"`, `powershell.exe -Command 'dir'`,
  `powershell -Command "Get-Content readme.md"`, `cmd.exe /c "dir /b"`, `cmd /C "npm test"`, `bash -lc 'bun install'`,
  `bash -lc "git diff"`, "git status", "bun test", "python -m pytest", "tsc --noEmit",
  `pwsh.exe -Command 'Get-Content C:\\Users\\Example\\Project\\README.md'`, `Get-Content C:/Users/Example/Project/src/App.tsx`,
  `pwsh.exe -command 'ls'`, `pwsh.exe -COMMAND 'ls'`,
  `pwsh.exe -Command 'Get-ChildItem | Where-Object { $_.Name -match \\"requirements\\" }'`, `grep -r \\"TODO\\" ./src`,
  `cmd.exe /c "grep \\"error\\" log.txt"`, "filesystem:read_file", "github:create_issue", "web search: TypeScript union types",
  "", " ", "\t", "\n", "pwsh -Command ", "pwsh -Command  x", "bash -lc", "bash -lc ''", "cmd /c \"\"", "cmd /c '",
  "pwsh.exe -Command 'a'\n'b'", "  pwsh -Command 'x'", "pwsh -Command 'x'  ", "pwsh\u2028-Command\u2028'x'",
]);
for (const wrapper of WRAPPERS) {
  for (const flag of FLAGS) {
    for (const inner of INNER) {
      if (chance(0.12)) commands.add(`${wrapper}${flag}${inner}`);
    }
  }
}
for (let i = 0; i < 200; i += 1) {
  commands.add(`${pick(random, WRAPPERS)}${pick(random, FLAGS)}${pick(random, INNER)}${chance(0.3) ? ` ${inlineText(random, 3)}` : ""}`);
}
const normalized = [...commands].map((command) => {
  const result = view.normalizeCommand(command);
  return { command, normalized: result, label: view.getFriendlyActionLabel(result), rawLabel: view.getFriendlyActionLabel(command) };
});

const LABEL_INPUTS = [
  "Get-ChildItem -Force | Select-Object Name,Mode,Length", "Get-ChildItem", "dir /b", "ls -la", "rg --files",
  "Get-Content package.json", "cat src/index.ts", "git status", "git status --short", "git diff", "git diff HEAD~1",
  "bun install", "npm install", "npm install --save-dev", "bun test", "npm test", "tsc --noEmit", "bun run typecheck",
  "python -m pytest", "echo hello", "node scripts/build.js", "filesystem:read_file", "github:list_issues",
  "web search: TypeScript generics tutorial", "lsof", "ls-la", "ls_x", "ls1", "dir.", "dirx", "cat\u00e9", "catalog",
  "cat_x", "GET-CHILDITEM", "get-content x", "Ls", "LS", "DIR", "CAT x", "RG --FILES", "rg  --files", "rg\t--files",
  "rg --filesx", "rg --files-with-matches", "rg --files_x", "git  status", "git\tstatus", "git Status", "GIT status",
  "git statusx", "git status-x", "git diff-tree", "git diffx", "npm\u00a0install", "npm\u3000test", "bun installx",
  "bun install-x", "npm tests", "npm test:unit", "tscx", "tsc", "tsc-watch", "tsc_x", "bun run typecheckx",
  "bun run typecheck:all", "bun  run\ttypecheck", "Bun run typecheck", "  ls  ", "\u00a0ls", "\ufeffls", "\u2028cat x",
  "ſ", "K", "lſ", "ı", "", " ", "dir\u00e9", "ls\u200b", "cat\u0301", "Get-ChildItem\u00a0-Force", "ls👩🏽‍💻",
];
const labels = LABEL_INPUTS.map((command) => ({ command, label: view.getFriendlyActionLabel(command) }));

// ── Tool consent labels ──────────────────────────────────────────────────────────────────────
const toolLabels: unknown[] = [];
for (const authorization of [undefined, "requested", "pending", "approved", "denied", "cancelled", "executing"]) {
  for (const status of ["running", "completed", "failed"]) {
    for (const command of ["printf test", "git status", "ls", ""]) {
      const tool = { id: "a", command, status, startedAt: 0, ...(authorization ? { authorization } : {}) };
      toolLabels.push({ tool, command, label: view.toolActivityLabel(tool, command) });
    }
  }
}

// ── Runs ─────────────────────────────────────────────────────────────────────────────────────
const runtime = createTestRuntime();
const PATHS = [
  "src/app.tsx", "README.md", "old.txt", "a/b/c/d/e/f/g/h.ts", "漢字/ファイル.ts", "space name.md", "👩🏽‍💻.txt",
  "C:\\win\\path.ts", "x".repeat(120), "\u001b[31mred.ts", "",
];
const OPERATIONS = ["created", "modified", "deleted"];

function fileActivity(index: number) {
  const entry: Record<string, unknown> = {
    path: chance(0.8) ? `${pick(random, PATHS)}${chance(0.5) ? `-${index}` : ""}` : `src/file-${index}.ts`,
    operation: pick(random, OPERATIONS),
    detectedAt: index,
  };
  if (chance(0.4)) entry.addedLines = int(random, 0, 500);
  if (chance(0.4)) entry.removedLines = int(random, 0, 500);
  return entry;
}

/** A run event like the reference tests build, without its runtime (the replay adds it back). */
function makeRun(overrides: Record<string, unknown> = {}) {
  const activity = (overrides.activity as { path: string }[]) ?? [];
  return {
    id: 1,
    type: "run",
    createdAt: 1,
    startedAt: 1,
    durationMs: null,
    backendId: "codex-subprocess",
    backendLabel: "Codex CLI",
    runtime,
    prompt: "Build something",
    progressEntries: [],
    status: "running",
    summary: "Running",
    truncatedOutput: false,
    toolActivities: [],
    activity,
    touchedFileCount: new Set(activity.map((item) => item.path)).size,
    activitySummary: summarizeRunActivity(activity),
    errorMessage: null,
    turnId: 1,
    ...overrides,
  };
}

function withoutRuntime(run: Record<string, unknown>) {
  const { runtime: _runtime, ...rest } = run;
  return rest;
}

const runs: unknown[] = [];
for (let i = 0; i < 160; i += 1) {
  const activity = Array.from({ length: int(random, 0, 12) }, (_, index) => fileActivity(index));
  const overrides: Record<string, unknown> = { activity, status: pick(random, ["running", "completed", "failed", "canceled"]) };
  if (chance(0.3)) overrides.touchedFileCount = int(random, 0, 3);
  if (chance(0.2)) overrides.activitySummary = undefined;
  if (chance(0.15)) {
    const recent = Array.from({ length: int(random, 0, 9) }, (_, index) => fileActivity(index + 100));
    overrides.activitySummary = { created: int(random, 0, 4), modified: int(random, 0, 4), deleted: int(random, 0, 4), totalActivityCount: recent.length, recent };
  }
  const run = makeRun(overrides);
  if (run.activitySummary === undefined) delete (run as Record<string, unknown>).activitySummary;
  const { visible, hiddenCount } = view.selectVisibleRunActivity(run);
  runs.push({
    run: withoutRuntime(run),
    visible,
    hiddenCount,
    stats: view.formatRunActivityStats(run),
    rawFallback: view.shouldShowRawOutputFallback(run),
    rawLines: view.getVisibleRawOutputLines(run),
  });
}

// ── Thinking coalescing ──────────────────────────────────────────────────────────────────────
const THOUGHTS = ["first thought", "second", "   ", "", "\n", "\t\u00a0", "漢字", "x".repeat(50), "a\n\nb", " lead", "trail "];
const coalesce: unknown[] = [];
for (let i = 0; i < 200; i += 1) {
  const events: unknown[] = [];
  const length = int(random, 0, 9);
  for (let index = 0; index < length; index += 1) {
    if (chance(0.65)) {
      const block: Record<string, unknown> = {
        id: `b${index}`,
        text: pick(random, THOUGHTS),
        sequence: int(random, 1, 5),
        createdAt: int(random, 0, 50),
        updatedAt: pick(random, [int(random, 0, 100), -0, 0, 0.5, 1e15]),
        status: pick(random, ["active", "completed"]),
      };
      if (chance(0.5)) block.streamSeq = index;
      events.push({ kind: "thinking", streamSeq: index + 1, block });
    } else {
      events.push({ kind: "action", streamSeq: index + 1, tool: { id: `t${index}` } });
    }
  }
  coalesce.push({ events, result: view.coalesceConsecutiveThinking(events) });
}

// ── Cache-key helpers ────────────────────────────────────────────────────────────────────────
const tokenInputs: (string | null)[] = [
  null, "", "a", "ab", "hello world", "漢字", "👩🏽‍💻", "\u0000", "\uffff", "x".repeat(10000), "e\u0301", ...WORDS, ...INLINE,
];
for (let i = 0; i < 100; i += 1) tokenInputs.push(hostileText());
const tokens = tokenInputs.map((value) => ({ value, token: textCacheToken(value) }));
const keyParts: unknown[][] = [
  [], [""], ["a", 1, true, null], [1.5, -5, 0, 1e21, 0.1], ["\"quoted\"", "\\", "\n\t", "\u2028", "漢字👩🏽‍💻"],
  [[1, [2]], { a: 1, b: [null] }], ["key", 80, false, "verbose", textCacheToken("content")],
];
const keys = keyParts.map((parts) => ({ parts, key: rowCacheKey(parts) }));

writeGolden("ui", "cards_text.json", {
  runtime: runtimeInfo(),
  runRuntime: runtime,
  pipeline,
  progress,
  normalized,
  labels,
  toolLabels,
  runs,
  coalesce,
  tokens,
  keys,
});

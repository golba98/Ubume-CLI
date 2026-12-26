/**
 * Goldens for the pure parts of `core/process/commandRunner.ts` and `outputCapture.ts`:
 * the user message of a finished run, the display summary, and the bounded output buffer.
 *
 * `buildUserMessage` is private in the reference, so the script loads a copy of the module
 * with that one function exported; the copy is written to a temporary folder, with its
 * relative imports pointed back at the reference, and nothing in the reference changes.
 */
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";

isolate();

function exposed(path: string, names: string[]): string {
  const source = readFileSync(oracle(path), "utf8").replace(
    /from "(\.\.?\/[^"]+)"/g,
    (_, relative: string) => `from ${JSON.stringify(resolve(dirname(oracle(path)), relative))}`,
  );
  const file = join(mkdtempSync(join(tmpdir(), "ubume-parity-runner-")), "module.ts");
  writeFileSync(file, `${source}\nexport { ${names.join(", ")} };\n`);
  return file;
}

const runner = await import(exposed("src/core/process/commandRunner.ts", ["buildUserMessage"]));
const capture = await import(oracle("src/core/process/outputCapture.ts"));

const random = rng(20261208);

const STDERR_LINES = [
  "",
  "   ",
  "fatal: not a git repository",
  "bash: foo: command not found",
  "'foo' is not recognized as an internal or external command,",
  "ls: cannot access 'x': No such file or directory",
  "NO SUCH FILE",
  "nOt FoUnD here",
  "no ſuch file",
  "not  found",
  "\x1b[31merror: red\x1b[0m",
  "\x1b]0;title\x07warning",
  "\tindented error",
  "line\r",
  "Ünïcödé failure — 日本語",
  "👩🏽‍💻 crashed",
  "\u0000\u0007bell",
  "\u0085next line",
  " nbsp ",
  "error: 𝔘𝔫𝔦𝔠𝔬𝔡𝔢",
];
const EXECUTABLES = ["rg", "git", "codex", "RG", "rg.exe", "/usr/bin/rg", "echo hi && rg", "", "`x`"];
const STATUSES = ["completed", "failed", "spawn_error", "timeout", "canceled"];
const CODES = [undefined, "ENOENT", "EACCES", "EPERM", "enoent", ""];
const EXIT_CODES = [null, 0, 1, 2, 127, 255, -1, 3221225477];
const SIGNALS = [null, "SIGTERM", "SIGKILL", ""];
const SEPARATORS = ["\n", "\r\n", "\r", "\n\n", "\n  \n"];

function stderrText(): string {
  const count = int(random, 0, 4);
  let text = "";
  for (let index = 0; index < count; index += 1) {
    text += pick(random, STDERR_LINES);
    if (index + 1 < count || random() < 0.5) text += pick(random, SEPARATORS);
  }
  return text;
}

const messages = [];
for (let index = 0; index < 3000; index += 1) {
  const input = {
    executable: pick(random, EXECUTABLES),
    code: pick(random, CODES),
    exitCode: pick(random, EXIT_CODES),
    stderr: stderrText(),
    signal: pick(random, SIGNALS),
    status: pick(random, STATUSES),
  };
  messages.push({ input, output: runner.buildUserMessage(input) });
}

const COMMANDS = [
  "rg --files",
  "RG --FILES src",
  "rg --files-with-matches foo",
  "rg --filesx",
  "rgx --files",
  "ripgrep --files",
  "ls -la",
  "LS",
  "lsof -i",
  "dir /b",
  "Get-ChildItem -Recurse",
  "get-childitemx",
  "grep -rn foo .",
  "egrep foo",
  "Select-String foo",
  "findstr /s foo",
  "node script.js",
  "git status",
  "cat file.txt",
  "echo hi",
  "find . -name '*.ts'",
  "İrg --files",
  "éls",
  "ls_dir",
  "rg-files",
  "a.rg --files",
  "dir-list",
  "",
];
const STDOUT_LINES = [
  "src/app.tsx",
  "src\\ui\\BottomComposer.tsx",
  "README.md",
  "file.TXT",
  "archive.tar.gz",
  "name.",
  ".hidden",
  "no extension",
  "trailing.ext ",
  "  padded.rs  ",
  "alpha",
  "beta gamma",
  "\x1b[32mgreen.ts\x1b[0m",
  "\x1b]0;title\x07after.md",
  "tab\there.js",
  "日本語.txt",
  "file.ſ",
  "file.K",
  "file.é",
  "👩🏽‍💻",
  "\u0000\u0001",
  "",
  "   ",
  " ",
  "x.y_z-1",
  "a.b c",
];

function stdoutText(): string {
  const count = int(random, 0, 6);
  let text = "";
  for (let index = 0; index < count; index += 1) {
    text += pick(random, STDOUT_LINES);
    if (index + 1 < count || random() < 0.6) text += pick(random, SEPARATORS);
  }
  return text;
}

const summaries = [];
for (let index = 0; index < 4000; index += 1) {
  const completed = random() < 0.85;
  const result = {
    status: completed ? "completed" : pick(random, STATUSES),
    exitCode: completed && random() < 0.9 ? 0 : pick(random, EXIT_CODES),
    signal: random() < 0.9 ? null : pick(random, SIGNALS),
    stdout: stdoutText(),
    stderr: "",
    userMessage: pick(random, ["Command completed.", "git exited with code 1.", "Command was canceled."]),
  };
  const command = pick(random, COMMANDS);
  summaries.push({ command, result, output: runner.summarizeCommandResult(command, result) });
}

const PIECES = ["a", "bc", "0123456789", "👩", "a👩b", "é", "日本語", "\n", "x".repeat(37), "🇿🇦", "", "👩🏽‍💻"];
const buffers = [];
for (let index = 0; index < 600; index += 1) {
  const maxChars = pick(random, [2, 3, 4, 5, 6, 7, 10, 16, 33, 64, 100]);
  const buffer = capture.createOutputBuffer(index % 10 === 0 ? "full" : { maxChars });
  const chunks: string[] = [];
  const steps = [];
  const count = int(random, 0, 30);
  for (let step = 0; step < count; step += 1) {
    let chunk = "";
    const parts = int(random, 0, 4);
    for (let part = 0; part < parts; part += 1) chunk += pick(random, PIECES);
    chunks.push(chunk);
    buffer.append(chunk);
    if (random() < 0.3) steps.push({ after: step, text: buffer.text(), omitted: buffer.omittedChars });
  }
  buffers.push({
    maxChars: index % 10 === 0 ? null : maxChars,
    chunks,
    steps,
    text: buffer.text(),
    omitted: buffer.omittedChars,
  });
}
const invalid = [];
for (const maxChars of [Number.NaN, Infinity, -1, 0, 1, 2.5, 2, 3, 9007199254740991, 9007199254740992]) {
  try {
    capture.createOutputBuffer({ maxChars });
    invalid.push({ maxChars: String(maxChars), error: null });
  } catch (error) {
    invalid.push({ maxChars: String(maxChars), error: `${(error as Error).name}: ${(error as Error).message}` });
  }
}

writeGolden("core", "process_runner.json", {
  markers: [0, 1, 10, 123456].map((count) => ({ count, marker: capture.omissionMarker(count) })),
  messages,
  summaries,
  buffers,
  invalid,
});

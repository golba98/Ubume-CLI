/**
 * Goldens for the `ubume exec` argument parser (`src/headless/execArgs.ts`): a hand-written
 * list of edge cases (every option in both spellings, missing values, values that start with a
 * dash, the `--` separator, empty strings, unicode) and a large generated corpus of argument
 * vectors in every order, each with the parser's whole result as `JSON.stringify` writes it.
 */
import { int, load, pick, rng, writeGolden } from "../lib.ts";

const { parseHeadlessExecArgs } = await load("src/headless/execArgs.ts");

const random = rng(0x5e7a_2026);

const flags = [
  "--json",
  "--stdin",
  "--no-save",
  "--help",
  "-h",
  "--benchmark-diagnostics",
  "--timing",
  "--skip-git-repo-check",
  "--prompt",
  "--profile",
  "--model",
  "-m",
  "--reasoning",
  "-c",
  "--config",
  "--resume",
  "--provider",
  "--cwd",
  "--file",
  "--ubume-prompt-policy",
  "--codexa-prompt-policy",
  "--bogus",
  "-",
  "--",
  "-x",
  "--json=1",
  "-m=gpt",
  "--help=yes",
];
const values = [
  "",
  " ",
  "  \t ",
  "hi",
  "  padded  ",
  "gpt-5.4-mini",
  "medium",
  "raw",
  "wrapped",
  " wrapped ",
  "Raw",
  "verbose",
  "a=b",
  "=b",
  "a=",
  "ab",
  "=",
  " key = value ",
  'sandbox_mode="workspace-write"',
  "--json",
  "--x=y",
  "-x",
  "-",
  "--",
  " --x",
  " -x",
  "chat_1",
  "chat_abc-DEF",
  "local",
  "src/a.ts",
  "../up",
  "é",
  "😀 emoji",
  "é",
  "宽字符",
  "tab\there",
  "line\nbreak",
  "cr\r\nlf",
  " nbsp ",
  "﻿bom",
  " sep",
  "quote\"back\\slash",
  "\u0000nul",
  "\u001b[31mred",
  "x".repeat(300),
];
const inlineFlags = [
  "--prompt",
  "--profile",
  "--model",
  "--reasoning",
  "-c",
  "--config",
  "--resume",
  "--provider",
  "--cwd",
  "--file",
  "--ubume-prompt-policy",
  "--codexa-prompt-policy",
  "--json",
  "-m",
];

const handWritten: string[][] = [
  [],
  [""],
  ["", ""],
  ["--"],
  ["--", ""],
  ["--", "  "],
  ["--", "--json", " x "],
  ["--json", "--", "--json", " x "],
  ["Print", "the", "directory"],
  ["--prompt", "Print the directory"],
  ["--prompt=Print the directory"],
  ["--prompt", "   "],
  ["--prompt"],
  ["--prompt=  "],
  ["--prompt=--json"],
  ["--prompt=a=b"],
  ["--prompt", "-x"],
  ["--prompt", " -x"],
  ["--profile=", "hi"],
  ["--model= ", "hi"],
  ["--reasoning=", "hi"],
  ["-c", "ab", "hi"],
  ["--config", "=b", "hi"],
  ["-c=ab", "hi"],
  ["--config=a=", "hi"],
  ["-c", "--x=y", "hi"],
  ["-c"],
  ["-c", "--json", "hi"],
  ["--ubume-prompt-policy", "bad", "hi"],
  ["--ubume-prompt-policy=bad", "hi"],
  ["--ubume-prompt-policy", "wrapped", "hi"],
  ["--ubume-prompt-policy=raw", "hi"],
  ["--ubume-prompt-policy"],
  ["--codexa-prompt-policy", "wrapped", "Prompt"],
  ["--codexa-prompt-policy=wrapped", "Prompt"],
  ["--resume"],
  ["--resume=", "hi"],
  ["--resume", "--x", "hi"],
  ["--resume", "-x", "hi"],
  ["--resume=--x", "hi"],
  ["--cwd", "--json"],
  ["--file"],
  ["--provider=  ", "hi"],
  ["--bogus"],
  ["a", "--prompt", "b"],
  ["--prompt", "p", "--stdin"],
  ["--resume", "chat_1", "--no-save", "hi"],
  ["--help"],
  ["-h", "--json"],
  ["--stdin", "--no-save"],
  ["--stdin", "  "],
  ["--stdin", "--", "x"],
  ["--file=a", "--file", "b", "hi", "--provider", "local"],
  ["--model", "gpt-5.4-mini", "--reasoning", "medium", "Reply with exactly: UBUME_READY"],
  ["--profile", "p", "-m", "m", "--reasoning", "high", "hi"],
  ["--profile=p", "--model=m", "--reasoning=high", "-c=a=b", "hi"],
  ["-m=m", "hi"],
  ["--json=1", "hi"],
  ["--skip-git-repo-check=1", "hi"],
  ["-", "hi"],
  ["hi", "-"],
  ["--timing", "--benchmark-diagnostics", "hi"],
  ["--model", 'quote"d', "hi"],
  ["--model=é😀", "hi"],
  ["--model", " ", "hi"],
  ["  spaced  ", "  words  "],
  ["﻿", "x"],
  ["--model", "a", "--model", "b", "--prompt", "p", "--prompt", "q"],
  ["--resume=chat_1", "--resume=chat_2", "hi"],
  [
    "--benchmark-diagnostics",
    "--skip-git-repo-check",
    "--profile",
    "bench",
    "--model",
    "gpt-5.4-mini",
    "-c",
    "model_reasoning_effort=medium",
    "--config",
    'sandbox_mode="workspace-write"',
    '--config=approval_policy="never"',
    "Print",
    "files",
  ],
];

/** One generated argument: an option with or without a value, or a prompt word. */
function argument(): string[] {
  const roll = random();
  if (roll < 0.25) return [pick(random, values)];
  if (roll < 0.45) return [`${pick(random, inlineFlags)}=${pick(random, values)}`];
  if (roll < 0.85) return [pick(random, flags), pick(random, values)];
  return [pick(random, flags)];
}

const generated: string[][] = [];
for (let index = 0; index < 6000; index += 1) {
  const argv: string[] = [];
  const count = int(random, 0, 7);
  for (let part = 0; part < count; part += 1) argv.push(...argument());
  // Many vectors that parse: a prompt at a random place.
  if (random() < 0.4) argv.splice(int(random, 0, argv.length), 0, pick(random, ["hi", "Print files", "  x  "]));
  generated.push(argv);
}

// A second corpus biased towards vectors that parse: only known options, and values that are
// neither blank nor option-like, so long successful vectors are well covered.
const knownFlags = flags.slice(0, 20);
const plainValues = values.filter((value) => value.trim() && !value.startsWith("-") && !value.startsWith(" -"));
for (let index = 0; index < 4000; index += 1) {
  const argv: string[] = [];
  const count = int(random, 1, 9);
  for (let part = 0; part < count; part += 1) {
    const roll = random();
    if (roll < 0.3) argv.push(pick(random, plainValues));
    else if (roll < 0.5) argv.push(`${pick(random, inlineFlags.slice(0, 11))}=${pick(random, plainValues)}`);
    else argv.push(pick(random, knownFlags), pick(random, plainValues));
  }
  generated.push(argv);
}

// Appended after the seeded corpus so that earlier cases keep their place: the reasoning value
// is validated and written JSON-quoted.
const reasoningCases: string[][] = [
  ["--reasoning", "medium", "hi"],
  ["--reasoning=high", "hi"],
  ["--reasoning", "x-high_2", "hi"],
  ["--reasoning", 'high"\nmodel="x', "hi"],
  ["--reasoning=a b", "hi"],
  ["--reasoning=a=b", "hi"],
  ["--reasoning=é", "hi"],
  ["--reasoning=high\n", "hi"],
  ["--reasoning", " high ", "hi"],
  ["--reasoning=low;rm", "hi"],
  ["--reasoning=$(id)", "hi"],
];

const cases = [...handWritten, ...generated, ...reasoningCases].map((argv) => ({
  argv,
  result: JSON.stringify(parseHeadlessExecArgs(argv)),
}));

writeGolden("core", "headless_base_exec_args.json", { cases });

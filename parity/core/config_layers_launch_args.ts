/**
 * Goldens for `config/launchArgs.ts`: `parseLaunchArgs` over a seeded corpus of argument
 * lists, recording the parsed value (as JSON text, so key order is checked) or the error.
 */
import { int, load, pick, rng, writeGolden } from "../lib.ts";

const { parseLaunchArgs } = await load("src/config/launchArgs.ts");

const random = rng(4_620_261);

const FLAGS = [
  "--help", "-h", "--version", "-v", "--no-clear", "--", "--profile", "--config", "-c", "--model", "-m",
  "--resume", "--import-session", "--provider", "--unknown", "-x", "--verbose", "-", "--no-clear=1",
  "--help=1", "-hv", "--Profile", "--configs", "-cfoo", "--model-x", "--resumes",
];
const VALUES = [
  "", " ", "   ", "review", " review ", "fast", "gpt-5.4", "gpt-5.4-mini", " gpt-5.5 ", "model=\"x\"",
  'model="gpt-5.4"', "ubume.mode=\"suggest\"", "key=", "=value", "=", "a=b", " a = b ", "model",
  "chat_abc", "chat_ABC-123", "chat_", "chat_a_b", "chat_a/b", "../escape", "chat_é",
  "codex:native", "claude:abc_1-2", "vibe:native_1", "google:x", "antigravity:sess", "gemini:native",
  "codex:", ":native", "codex", "codex:a:b", "codex:a b", "--help", "--model", "-m", "--", "-c",
  "日本語", "emoji 😀", "tab\there", "line\nbreak", "\u00a0nbsp\u00a0", "\ufeffbom", "a\u0000b",
  "Say", "READY", "only.", "explain this", "  spaced  out  ", "C:\\Users\\x", "/abs/path",
  "model=\"a\\\"b\"", "sandbox_workspace_write.writable_roots=[\"./x\"]", "x\r\n",
];

function token(): string {
  const roll = random();
  if (roll < 0.35) return pick(random, FLAGS);
  if (roll < 0.55) {
    const flag = pick(random, ["--profile", "--config", "-c", "--model", "-m", "--resume", "--import-session", "--provider"]);
    return `${flag}=${pick(random, VALUES)}`;
  }
  return pick(random, VALUES);
}

const fixed: string[][] = [
  [],
  [""],
  ["", "", ""],
  ["--profile", "review", "--config", 'model="gpt-5.4"', "-c", 'ubume.mode="suggest"'],
  ["--profile"],
  ["--config", "model"],
  ["--profile=review", '--config=model="gpt-5.4-mini"', '-c=ubume.mode="auto-edit"'],
  ["--model", "gpt-5.3-codex", "-m", "gpt-5.4-mini", "Say", "READY", "only."],
  ["--model=gpt-5.5", "compare", "this"],
  ["-m=gpt-5.4", "task"],
  ["--profile", "review", "some", "prompt"],
  ["--model"],
  ["-m"],
  ["-m="],
  ["--help", "-v"],
  ["--profile", "review", "explain", "this", "repo"],
  ["--", "--help", "as", "text"],
  ["--no-clear"],
  ["--profile", "review"],
  ["--no-clear", "my prompt here"],
  ["--no-clear", "--profile", "fast", "do something"],
  ["--resume", "chat_abc"],
  ["--import-session=vibe:native_1"],
  ["--resume", "chat_abc", "--import-session", "codex:native"],
  ["--resume=../escape"],
  ["--import-session=gemini:native"],
  ["--resume", "chat_abc", "execute this"],
  ["--provider", "google", "--model", "gemini-3.8-flash-low"],
  ["--profile", "   "],
  ["--model", "   "],
  ["--config", "=value"],
  ["--config", "key="],
  ["--resume"],
  ["--resume", "--help"],
  ["--resume", ""],
  ["--import-session"],
  ["--import-session", "antigravity:abc"],
  ["--import-session", "antigravity"],
  ["--import-session", "codex:a.b"],
  ["--resume", "chat_x", "--", "  ", ""],
  ["--resume", "chat_x", "--", "prompt"],
  ["--", ""],
  ["--", " ", "  "],
  ["-c", " a=b "],
  ["-c= a=b "],
  ["--config", "a==b"],
  ["--config", "a=="],
  ["--profile", "--help"],
  ["--provider=codex"],
  ["--providers"],
  ["prompt", "--help"],
  ["--weird", "--x=1", "prompt"],
  ["-", "prompt"],
  ["--model", "gpt\"quote"],
  ["--model", "back\\slash"],
  ["--model", "ctl\u0001\u001f"],
  ["--model", "line\u2028sep"],
  ["--model", "😀"],
];

const cases: { argv: string[]; ok: boolean; value?: string; error?: string }[] = [];
const corpus: string[][] = [...fixed];
for (let index = 0; index < 4000; index += 1) {
  const count = int(random, 0, 7);
  corpus.push(Array.from({ length: count }, token));
}
for (const argv of corpus) {
  const result = parseLaunchArgs(argv);
  cases.push(
    result.ok
      ? { argv, ok: true, value: JSON.stringify(result.value) }
      : { argv, ok: false, error: result.error },
  );
}
writeGolden("core", "config_layers_launch_args.json", { cases });

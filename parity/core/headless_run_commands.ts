/**
 * Goldens for the headless terminal commands, driven through the reference's real
 * `runTerminalCommand`: help in every form, usage errors, every inspection command, `sessions`,
 * and `exec` against fake provider executables (Node scripts), including saving, resuming,
 * interrupts, busy locks and missing executables.
 *
 * Each command runs in its own Bun process (a "worker" of this script), as the real CLI does,
 * so no in-process catalog or cache carries from one command to the next. The worker's
 * environment is exactly the scenario's: a search path holding only `node`, the fakes and a
 * fake `git`; every provider variable cleared or pointed at a fake or a missing file; and the
 * Local server pointed at a port nothing listens on. No request leaves the machine.
 *
 * A scenario is a list of steps over one workspace, data folder and home. A run step records
 * stdout, stderr and the exit code, plus the files the step created, changed or removed in the
 * data folder, the home, the workspace and the fakes' logs. Everything that differs between
 * runs is made repeatable by `normalize`: the root path, chat ids, uuids, hex keys, dates,
 * durations, process ids, host names and the doctor's runtime row (which names the reference's
 * runtime). The Rust test applies the same normalization to what it records.
 *
 * The scenarios (inputs, fakes and expected outputs) are all in the golden, so the Rust test
 * needs nothing from the reference.
 */
import { spawnSync } from "node:child_process";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { dirname, join, relative } from "node:path";
import { isolate, oracle, rng, runtimeInfo, writeGolden } from "../lib.ts";

const random = rng(7101);
const only = process.env.PARITY_ONLY;

/** One command of a worker, as the parent describes it. */
interface WorkerRequest {
  argv: string[];
  cwd: string;
  env: Record<string, string>;
  stdinText?: string;
  stdinBase64?: string;
  stdinRepeat?: { text: string; count: number };
  interrupt?: "pid-file" | "immediately";
  pidFile: string;
  result: string;
}

// ─── Worker ──────────────────────────────────────────────────────────────────────────────

async function worker(requestPath: string): Promise<void> {
  const scratch = isolate();
  const request = JSON.parse(readFileSync(requestPath, "utf8")) as WorkerRequest;
  for (const key of Object.keys(process.env)) delete process.env[key];
  Object.assign(process.env, request.env);
  process.chdir(request.cwd);
  const { runTerminalCommand } = await import(oracle("src/headless/commands.ts"));

  let stdout = "";
  let stderr = "";
  const io = {
    stdout: { write: (text: string) => ((stdout += text), true) },
    stderr: { write: (text: string) => ((stderr += text), true) },
  };
  const controller = new AbortController();
  let stdin: AsyncIterable<string | Buffer> | undefined;
  if (request.stdinText !== undefined) {
    const text = request.stdinText;
    stdin = (async function* () {
      yield Buffer.from(text, "utf8");
    })();
  } else if (request.stdinBase64 !== undefined) {
    const bytes = Buffer.from(request.stdinBase64, "base64");
    stdin = (async function* () {
      yield bytes;
    })();
  } else if (request.stdinRepeat) {
    const { text, count } = request.stdinRepeat;
    stdin = (async function* () {
      const chunk = Buffer.from(text.repeat(65536));
      let left = count * text.length;
      while (left > 0) {
        const part = chunk.subarray(0, Math.min(chunk.length, left));
        left -= part.length;
        yield part;
      }
    })();
  }
  if (request.interrupt === "immediately") controller.abort();
  if (request.interrupt === "pid-file") {
    const started = Date.now();
    const timer = setInterval(() => {
      if (existsSync(request.pidFile) || Date.now() - started > 30000) {
        clearInterval(timer);
        setTimeout(() => controller.abort(), 100);
      }
    }, 20);
  }
  const exit = await runTerminalCommand(request.argv, io, { signal: controller.signal, stdin });
  writeFileSync(request.result, JSON.stringify({ stdout, stderr, exit }));
  rmSync(scratch, { recursive: true, force: true });
  process.exit(0);
}

const workerAt = Bun.argv.indexOf("--worker");
if (workerAt >= 0) {
  await worker(Bun.argv[workerAt + 1] as string);
}

// ─── Fakes ───────────────────────────────────────────────────────────────────────────────

const ROOT = isolate();
const BIN = join(ROOT, "bin");
mkdirSync(BIN, { recursive: true });
const node = Bun.which("node");
if (!node) throw new Error("node is needed for the fake providers");
symlinkSync(node, join(BIN, "node"));

const FIXTURES = "src/test/fixtures";
const HEADLESS = readFileSync(oracle(`${FIXTURES}/headlessProvider.mjs`), "utf8");
const ANTIGRAVITY = readFileSync(oracle(`${FIXTURES}/antigravityProvider.mjs`), "utf8");

/** A Codex-shaped provider with the failure shapes the fixture lacks, chosen by prompt markers. */
const VARIANT = String.raw`#!/usr/bin/env node
import { appendFileSync, writeFileSync } from "node:fs";
const args = process.argv.slice(2);
if (args.includes("--version")) { console.log("variant 1.0"); process.exit(0); }
if (args[0] === "login" || args[0] === "auth") { console.log('{"loggedIn":true}'); process.exit(0); }
if (args[0] === "model" && args[1] === "list") { console.log(JSON.stringify({ models: [] })); process.exit(0); }
let prompt = "";
for await (const chunk of process.stdin) prompt += chunk;
if (process.env.UBUME_TEST_PROMPT_LOG) appendFileSync(process.env.UBUME_TEST_PROMPT_LOG, JSON.stringify(prompt) + "\n");
if (process.env.UBUME_TEST_ARGV_LOG) appendFileSync(process.env.UBUME_TEST_ARGV_LOG, JSON.stringify(args) + "\n");
const event = (type, item, extra) => console.log(JSON.stringify({ type, ...(item ? { item } : {}), ...extra }));
const answer = (text) => {
  event("item.started", { id: "answer", type: "agent_message", text: text.slice(0, 5) });
  event("item.completed", { id: "answer", type: "agent_message", text });
};
if (prompt.includes("FAIL_EXIT")) {
  console.error("variant provider failed on purpose");
  process.exit(1);
} else if (prompt.includes("PARTIAL_FAIL")) {
  event("item.started", { id: "answer", type: "agent_message", text: "half an answ" });
  console.error("variant provider broke mid-answer");
  process.exit(2);
} else if (prompt.includes("ERROR_EVENT")) {
  event("error", undefined, { message: "variant error event" });
  event("turn.failed", undefined, { error: { message: "variant turn failed" } });
  process.exit(1);
} else if (prompt.includes("NO_ANSWER")) {
  event("turn.completed");
} else if (prompt.includes("SILENT")) {
  process.exit(0);
} else if (prompt.includes("TOOLS")) {
  event("item.started", { id: "t1", type: "command_execution", command: "ls -la", status: "in_progress" });
  event("item.completed", { id: "t1", type: "command_execution", command: "ls -la", status: "completed", aggregated_output: "total 0", exit_code: 0 });
  event("item.completed", { id: "t2", type: "command_execution", command: "false", status: "failed", aggregated_output: "", exit_code: 1 });
  event("item.completed", { id: "r1", type: "reasoning", text: "thinking about the files" });
  answer("tools used");
  event("turn.completed");
} else if (prompt.includes("ECHO_SECRET")) {
  answer("the key is " + process.env.OPENAI_API_KEY);
  event("turn.completed");
} else if (prompt.includes("MULTILINE")) {
  answer("line one\nline two\n");
  event("turn.completed");
} else if (prompt.includes("UNICODE")) {
  answer("caf\u00e9 \u{1F600} done");
  event("turn.completed");
} else if (prompt.includes("WAIT_FOR_INTERRUPT")) {
  event("item.started", { id: "answer", type: "agent_message", text: "partial reply" });
  if (process.env.UBUME_TEST_PID_FILE) writeFileSync(process.env.UBUME_TEST_PID_FILE, String(process.pid));
  setInterval(() => {}, 1000);
} else {
  answer("variant answer for: " + prompt.slice(0, 60).replaceAll("\n", " "));
  event("turn.completed");
}
`;

const GIT = String.raw`#!/usr/bin/env node
import { existsSync } from "node:fs";
const all = process.argv.slice(2);
// Hardened callers lead with fixed -c flags; refuse a call without all of them.
const SAFE = ["-c", "core.fsmonitor=false", "-c", "core.sshCommand=false", "-c", "protocol.ext.allow=never", "-c", "credential.helper="];
if (SAFE.some((flag, index) => all[index] !== flag)) { console.error("unsafe git call"); process.exit(97); }
const args = all.slice(SAFE.length);
if (args[0] === "rev-parse") {
  if (existsSync(".git")) { console.log(process.cwd() + "/.git"); process.exit(0); }
  console.error("fatal: not a git repository");
  process.exit(128);
}
if (args[0] === "ls-remote") { console.log("0000000000000000000000000000000000000000\tHEAD"); process.exit(0); }
process.exit(1);
`;

/** The fakes by file name; `{BIN}` stands for the folder they are installed in. */
const FAKES: Record<string, string> = {
  "headless.mjs": HEADLESS,
  "variant.mjs": VARIANT,
  "agy.mjs": ANTIGRAVITY,
  "git.mjs": GIT,
  git: '#!/bin/sh\nexec node "{BIN}/git.mjs" "$@"\n',
};
for (const [name, source] of Object.entries(FAKES)) {
  writeFileSync(join(BIN, name), source.replaceAll("{BIN}", BIN));
  chmodSync(join(BIN, name), 0o755);
}

// ─── Scenarios ───────────────────────────────────────────────────────────────────────────

type Step =
  | {
      run: string[];
      env?: Record<string, string | null>;
      stdin?: string;
      stdinBase64?: string;
      stdinRepeat?: { text: string; count: number };
      interrupt?: "pid-file" | "immediately";
    }
  | { write: Record<string, string> }
  | { providers: Record<string, unknown> }
  | { remove: string[] }
  | { hold: string }
  | { release: string };

interface Scenario {
  name: string;
  env?: Record<string, string | null>;
  steps: Step[];
}

const MISSING = "{ROOT}/missing";
const FIXTURE = "{BIN}/headless.mjs";
const VARIANT_EXE = "{BIN}/variant.mjs";

const scenarios: Scenario[] = [];
const add = (name: string, steps: Step[], env?: Record<string, string | null>) => {
  scenarios.push({ name, steps, env });
};
const run = (...argv: string[]): Step => ({ run: argv });
/**
 * The reasoning level of Codex's own configuration. Every scenario that shows a level sets it:
 * without one the reference falls back to `high`, and Ubume leaves the level to Codex.
 */
const codexConfig = (more = ""): Step => ({
  write: { "{HOME}/codex/config.toml": `model_reasoning_effort = "high"\n${more}` },
});
const withEnv = (env: Record<string, string | null>, ...argv: string[]): Step => ({ run: argv, env });

/** Places `--json` first, last or in the middle, as the generator decides. */
function jsonPlaced(command: string[]): string[][] {
  const middle = Math.floor(random() * Math.max(1, command.length));
  return [
    ["--json", ...command],
    [...command, "--json"],
    [...command.slice(0, middle), "--json", ...command.slice(middle)],
  ];
}

// help in every form
add("help", [
  run(),
  run("help"),
  run("--help"),
  run("-h"),
  run("help", "--json"),
  run("--json"),
  run("--json", "help"),
  run("--json", "--help"),
  run("-h", "--json"),
  run("status", "--help"),
  run("status", "-h", "--json"),
  run("exec", "--help"),
  run("exec", "-h", "--json"),
  run("--headless-benchmark", "--help"),
  run("doctor", "-h"),
  run("models", "--help", "--json"),
  run("sessions", "--help"),
  run("config", "--json", "--help"),
  run("providers", "--help", "extra"),
]);

// usage errors of the inspection commands
add("usage_inspect", [
  run("bogus"),
  run("bogus", "--json"),
  run("--json", "bogus"),
  run("--json", "--json", "status"),
  run("status", "extra"),
  run("status", "extra", "--json"),
  run("status", "--bogus"),
  run("status", "--bogus=1", "--json"),
  run("status", "--cwd"),
  run("status", "--cwd", "--json"),
  run("status", "--cwd="),
  run("status", "--cwd", "{ROOT}/no-such-folder"),
  run("status", "--cwd={ROOT}/no-such-folder", "--json"),
  run("status", "--cwd", "{WS}/demo.ts"),
  run("status", "--json=1"),
  run("status", "--probe"),
  run("config", "--refresh"),
  run("doctor", "--probe=1"),
  run("doctor", "--provider", "openai"),
  run("providers", "extra", "--json"),
  run("models", "--provider"),
  run("models", "--provider", "--refresh"),
  run("models", "--provider="),
  run("models", "--provider", "nope"),
  run("models", "--provider=nope", "--json"),
  run("models", "extra"),
  run("models", "--turn", "1"),
  run("sessions"),
  run("sessions", "list", "extra"),
  run("sessions", "show"),
  run("sessions", "show", "bad-id"),
  run("sessions", "show", "chat_missing"),
  run("sessions", "show", "chat_00000000-0000-0000-0000-000000000000"),
  run("sessions", "transcript", "chat_00000000-0000-0000-0000-000000000000", "--json"),
  run("sessions", "list", "--turn", "1"),
  run("sessions", "list", "--file", "a"),
  run("sessions", "diff", "chat_00000000-0000-0000-0000-000000000000", "--turn", "x"),
  run("sessions", "diff", "chat_00000000-0000-0000-0000-000000000000", "--turn"),
  run("sessions", "frob", "chat_00000000-0000-0000-0000-000000000000"),
  run("sessions", "list", "--cwd", "{ROOT}/no-such-folder", "--json"),
  { write: { "{WS}/data.txt": "x\n" } },
  run("status", "--cwd", "{WS}/data.txt"),
]);

// usage errors of exec
add("usage_exec", [
  run("exec"),
  run("exec", "--json"),
  run("--json", "exec"),
  run("exec", "--bogus", "hi"),
  run("exec", "--provider"),
  run("exec", "--provider", "nope", "hi"),
  run("exec", "--provider", "nope", "hi", "--json"),
  run("exec", "--resume", "chat_x", "--no-save", "hi"),
  run("exec", "--resume", "chat_x", "hi"),
  run("exec", "--resume", "chat_00000000-0000-0000-0000-000000000000", "hi", "--json"),
  run("exec", "--stdin", "hi"),
  run("exec", "--file", "missing.txt", "hi"),
  run("exec", "--file", "missing.txt", "hi", "--json"),
  run("exec", "--cwd", "{ROOT}/no-such-folder", "hi"),
  run("exec", "-c", "bad", "hi"),
  run("exec", "--model"),
  run("exec", "--ubume-prompt-policy", "weird", "hi"),
  run("exec", "--reasoning", "ludicrous", "hi"),
  run("exec", "--prompt", "one", "two"),
  run("exec", "a", "b"),
  run("exec", "--help", "--json"),
  run("--headless-benchmark"),
  run("--headless-benchmark", "--json"),
  run("exec", "--", "--json"),
  run("exec", "--", "--help"),
]);

// stdin prompts
add("stdin", [
  { run: ["exec", "--stdin", "--no-save"], stdin: "" },
  { run: ["exec", "--stdin", "--no-save"], stdin: "  \n\t " },
  { run: ["exec", "--stdin", "--no-save", "--json"], stdin: "" },
  { run: ["exec", "--stdin", "--no-save"], stdinBase64: Buffer.from([0xff, 0xfe, 0xfd]).toString("base64") },
  { run: ["exec", "--stdin", "--no-save", "--json"], stdinBase64: Buffer.from([0xc3, 0x28]).toString("base64") },
  { run: ["exec", "--stdin", "--no-save"], stdinRepeat: { text: "a", count: 8 * 1024 * 1024 + 1 } },
  { run: ["exec", "--stdin", "--no-save", "--json"], stdinRepeat: { text: "a", count: 8 * 1024 * 1024 + 1 } },
  { run: ["exec", "--stdin", "--no-save"], stdin: "stdin prompt text\n" },
  { run: ["exec", "--stdin", "--json", "--no-save"], stdin: "  padded stdin prompt  " },
  { run: ["exec", "--no-save", "--stdin", "--json"], stdin: "\ufeffwith a byte order mark" },
]);

// inspection commands in a bare workspace
const inEveryForm = (command: string): Step[] => [
  run(command),
  ...jsonPlaced([command]).map((argv) => run(...argv)),
];
add("inspect_bare", [
  ...["providers", "doctor", "models"].flatMap(inEveryForm),
  run("sessions", "list"),
  run("sessions", "list", "--json"),
  run("--json", "sessions", "list"),
  run("doctor", "--probe"),
  run("doctor", "--probe", "--json"),
  run("models", "--provider", "anthropic"),
  run("models", "--provider", "google", "--json"),
  run("models", "--provider", "mistral"),
  run("models", "--provider", "openai", "--refresh"),
  run("models", "--provider", "anthropic", "--refresh", "--json"),
  { run: ["config", "--bogus"], interrupt: "immediately" },
  { run: ["help"], interrupt: "immediately" },
]);

// the inspection commands that show the route or the configuration
add("inspect_route", [
  codexConfig(),
  ...["status", "config"].flatMap(inEveryForm),
  run("status", "--cwd", "{WS}"),
  run("status", "--cwd={WS}", "--json"),
  { run: ["status", "--json"], interrupt: "immediately" },
  { run: ["status"], interrupt: "immediately" },
]);

// inspection with configuration: layers, profiles, ignored entries, providers.json
add("inspect_configured", [
  codexConfig('model = "gpt-5.5"\nunknown_key = 1\n\n[profiles.fast]\nmodel = "gpt-5.5-mini"\n'),
  { write: { "{WS}/.codex/config.toml": 'sandbox_mode = "workspace-write"\n' } },
  run("config"),
  run("config", "--json"),
  run("doctor", "--json"),
  { write: { "{WS}/.codex/config.toml": "this is [not toml\n" } },
  run("config", "--json"),
  run("doctor"),
  run("exec", "--profile", "fast", "--no-save", "--json", "PLAIN prompt"),
  { providers: { activeRoute: { providerId: "anthropic", modelId: "sonnet", backendKind: "claude-code-auth", reasoning: "high" }, providers: { anthropic: { apiKey: "sk-ant-secret-config-value-0001", enabled: true } } } },
  run("status", "--json"),
  run("config", "--json"),
  run("providers", "--json"),
  run("providers"),
  run("doctor"),
  { providers: { providers: { openai: { enabled: false } } } },
  run("providers", "--json"),
  run("doctor", "--json"),
  { providers: { providers: { google: { enabled: true } }, workspaceDefaultProviderId: "google" } },
  run("status", "--json"),
  run("doctor"),
  { providers: { providers: { local: { baseUrl: "http://127.0.0.1:1/v1", apiKey: "sk-local-secret-value-0002" }, activeRoute: { providerId: "local", modelId: "tiny", backendKind: "local-openai-compatible", localBackend: "lm-studio" } } } },
  run("status", "--json"),
  run("models", "--provider", "local", "--json"),
  run("models", "--refresh"),
  run("doctor", "--probe"),
  run("config", "--json"),
  { providers: "{not json" as unknown as Record<string, unknown> },
  run("status", "--json"),
  run("config", "--json"),
]);

// git checks
add("inspect_git", [
  run("doctor"),
  { write: { "{WS}/.git/HEAD": "ref: refs/heads/main\n" } },
  run("doctor"),
  run("doctor", "--probe", "--json"),
  { write: { "{WS}/.git/index.lock": "" } },
  run("doctor", "--json"),
]);

/** Everything exec scenarios share: the Codex fixture as the OpenAI executable. */
const CODEX = { CODEX_EXECUTABLE: FIXTURE };
const VARIANT_ENV = { CODEX_EXECUTABLE: VARIANT_EXE };

add("exec_success", [
  codexConfig(),
  { write: { "{WS}/demo.ts": "export const result = 0;\n" } },
  run("exec", "hello world"),
  run("sessions", "list"),
  run("sessions", "show", "{CHAT1}"),
  run("sessions", "transcript", "{CHAT1}"),
  run("sessions", "diff", "{CHAT1}"),
  run("status", "--json"),
  run("exec", "second", "--json"),
  run("--json", "exec", "third"),
  run("sessions", "list", "--json"),
  run("exec", "--resume", "{CHAT1}", "follow up"),
  run("exec", "--resume", "{CHAT1}", "again", "--json"),
  run("sessions", "transcript", "{CHAT1}", "--json"),
  run("sessions", "show", "{CHAT1}", "--json"),
  run("sessions", "diff", "{CHAT1}", "--json"),
  run("sessions", "diff", "{CHAT1}", "--turn", "1"),
  run("sessions", "diff", "{CHAT1}", "--turn", "99"),
  run("exec", "--no-save", "transient"),
  run("exec", "--no-save", "transient", "--json"),
  run("exec", "--timing", "timed prompt", "--no-save"),
  run("--headless-benchmark", "benchmark prompt"),
  run("--headless-benchmark", "--json", "benchmark prompt"),
  withEnv({ UBUME_HEADLESS_BENCHMARK: "1" }, "exec", "env benchmark"),
  withEnv({ UBUME_EXEC_TIMING: "1" }, "exec", "env timing", "--no-save"),
  withEnv({ UBUME_EXEC_TIMING: "1", UBUME_EXEC_TIMING_EPOCH_MS: "1700000000000" }, "exec", "epoch timing", "--no-save"),
  run("exec", "--", "--json", "dashed prompt"),
  run("exec", "dashed prompt", "--", "--no-save"),
  run("exec", "--prompt", "via prompt flag", "--no-save"),
  run("exec", "--model", "gpt-5.5-mini", "--reasoning", "low", "model flags", "--no-save"),
  run("exec", "--profile", "ghost", "profile flag", "--no-save"),
  run("exec", "-c", "model=gpt-5.5", "config flag", "--no-save"),
  run("exec", "--skip-git-repo-check", "skip flag", "--no-save"),
  run("exec", "--ubume-prompt-policy", "wrapped", "wrapped prompt", "--no-save"),
  { write: { "{WS}/AGENTS.md": "Always be brief.\n" } },
  run("exec", "--ubume-prompt-policy", "wrapped", "wrapped prompt with instructions", "--no-save", "--timing"),
  run("exec", "--ubume-prompt-policy=raw", "raw prompt", "--no-save"),
], CODEX);

add("exec_files", [
  codexConfig(),
  { write: { "{WS}/demo.ts": "export const result = 0;\n", "{WS}/notes.txt": "some notes\n", "{WS}/empty.txt": "" } },
  run("exec", "CHANGE_FILE", "--json", "--file", "demo.ts"),
  run("sessions", "diff", "{CHAT1}"),
  run("sessions", "diff", "{CHAT1}", "--file", "demo.ts", "--json"),
  run("sessions", "diff", "{CHAT1}", "--file", "other.ts"),
  run("exec", "--file", "demo.ts", "--file", "notes.txt", "two files"),
  run("exec", "--file", "empty.txt", "empty file", "--no-save"),
  run("exec", "--file", "{WS}/notes.txt", "absolute file", "--no-save"),
  run("exec", "--file", "../outside.txt", "outside", "--no-save"),
  run("exec", "--file", ".", "directory", "--no-save"),
  { write: { "{WS}/big.txt": "x".repeat(300000) } },
  run("exec", "--file", "big.txt", "big file", "--no-save"),
  run("exec", "CHANGE_FILE again", "--resume", "{CHAT1}"),
  run("sessions", "diff", "{CHAT1}", "--turn", "2", "--json"),
  { write: { "{WS}/demo.ts": "edited outside\n" } },
  run("sessions", "diff", "{CHAT1}", "--json"),
], CODEX);

add("exec_variants", [
  codexConfig(),
  run("exec", "plain"),
  run("exec", "TOOLS please", "--json"),
  run("exec", "TOOLS please"),
  run("exec", "MULTILINE"),
  run("exec", "MULTILINE", "--json", "--no-save"),
  run("exec", "UNICODE", "--json", "--no-save"),
  run("exec", "FAIL_EXIT"),
  run("exec", "FAIL_EXIT", "--json"),
  run("exec", "PARTIAL_FAIL"),
  run("exec", "PARTIAL_FAIL", "--json"),
  run("exec", "ERROR_EVENT"),
  run("exec", "ERROR_EVENT", "--json", "--no-save"),
  run("exec", "NO_ANSWER"),
  run("exec", "NO_ANSWER", "--json"),
  run("exec", "SILENT", "--json"),
  run("exec", "SILENT"),
  run("sessions", "list"),
  run("sessions", "transcript", "{CHAT2}"),
  run("sessions", "show", "{CHAT3}", "--json"),
  run("exec", "--resume", "{CHAT1}", "resume after variants"),
  run("exec", "--resume", "{CHAT4}", "resume a failed chat"),
  withEnv({ OPENAI_API_KEY: "sk-test-secret-value-1234" }, "exec", "ECHO_SECRET", "--json"),
  withEnv({ OPENAI_API_KEY: "sk-test-secret-value-1234" }, "exec", "ECHO_SECRET", "--no-save"),
  withEnv({ OPENAI_API_KEY: "sk-test-secret-value-1234" }, "status", "--json"),
], VARIANT_ENV);

add("exec_locks", [
  codexConfig(),
  run("exec", "first"),
  { hold: "execution" },
  run("exec", "blocked by workspace"),
  run("exec", "blocked by workspace", "--json"),
  run("exec", "blocked, not saved", "--no-save"),
  run("status", "--json"),
  { release: "execution" },
  { hold: "{CHAT1}" },
  run("exec", "--resume", "{CHAT1}", "blocked by session"),
  run("exec", "--resume", "{CHAT1}", "blocked by session", "--json"),
  run("sessions", "show", "{CHAT1}", "--json"),
  run("status", "--json"),
  run("doctor"),
  { release: "{CHAT1}" },
  run("exec", "--resume", "{CHAT1}", "free again"),
], CODEX);

add("exec_interrupt", [
  codexConfig(),
  run("exec", "first answer"),
  { run: ["exec", "WAIT_FOR_INTERRUPT"], interrupt: "pid-file" },
  { run: ["exec", "WAIT_FOR_INTERRUPT", "--json"], interrupt: "pid-file" },
  { run: ["exec", "WAIT_FOR_INTERRUPT", "--no-save"], interrupt: "pid-file" },
  { run: ["exec", "interrupted before it starts"], interrupt: "immediately" },
  { run: ["exec", "interrupted before it starts", "--json"], interrupt: "immediately" },
  { run: ["exec", "--stdin", "--no-save"], interrupt: "immediately", stdin: "never read" },
  run("sessions", "list"),
  run("sessions", "show", "{CHAT2}", "--json"),
  run("sessions", "transcript", "{CHAT2}"),
  run("exec", "--resume", "{CHAT1}", "continue after interrupt"),
  run("status", "--json"),
], CODEX);

add("exec_providers", [
  codexConfig(),
  { write: { "{WS}/demo.ts": "x\n" } },
  withEnv({ CODEX_EXECUTABLE: FIXTURE }, "exec", "--provider", "openai", "to openai"),
  withEnv({ CLAUDE_EXECUTABLE: FIXTURE }, "exec", "--provider", "anthropic", "to anthropic"),
  withEnv({ CLAUDE_EXECUTABLE: FIXTURE }, "exec", "--provider", "anthropic", "--model", "sonnet", "--reasoning", "high", "to anthropic with effort", "--json"),
  withEnv({ CLAUDE_EXECUTABLE: FIXTURE }, "exec", "--provider", "anthropic", "--reasoning", "ludicrous", "bad effort", "--json"),
  withEnv({ AGY_EXECUTABLE: "{BIN}/agy.mjs", UBUME_TEST_AGY_LOG: "{LOG}/agy.jsonl" }, "exec", "--provider", "google", "--model", "gemini-fixture-high", "to google"),
  withEnv({ AGY_EXECUTABLE: "{BIN}/agy.mjs", UBUME_TEST_AGY_LOG: "{LOG}/agy.jsonl" }, "exec", "--provider", "google", "--model", "gemini-fixture-high", "to google", "--json"),
  withEnv({ AGY_EXECUTABLE: "{BIN}/agy.mjs", UBUME_TEST_AGY_LOG: "{LOG}/agy.jsonl" }, "exec", "AUTH_FAILURE", "--provider", "google", "--model", "gemini-fixture-high", "--json"),
  withEnv({ AGY_EXECUTABLE: "{BIN}/agy.mjs", UBUME_TEST_AGY_LOG: "{LOG}/agy.jsonl", UBUME_TEST_PID_FILE: "{LOG}/pid" }, "exec", "--provider", "google", "--model", "claude-fixture", "to google again", "--no-save"),
  run("exec", "--provider", "mistral", "to mistral"),
  run("exec", "--provider", "mistral", "to mistral", "--json"),
  run("exec", "--provider", "codexa-native", "to the native model", "--json"),
  run("sessions", "list", "--json"),
  { run: ["exec", "WAIT_FOR_INTERRUPT", "--provider", "google", "--model", "gemini-fixture-low"], interrupt: "pid-file", env: { AGY_EXECUTABLE: "{BIN}/agy.mjs", UBUME_TEST_AGY_LOG: "{LOG}/agy.jsonl", UBUME_TEST_PID_FILE: "{LOG}/pid" } },
], { CODEX_EXECUTABLE: FIXTURE });

// The Local provider's inspection output against a port nothing listens on.
add("exec_local", [
  { providers: { providers: { local: { baseUrl: "http://127.0.0.1:1/v1", localBackend: "lm-studio" } } } },
  run("sessions", "list", "--json"),
  run("models", "--provider", "local", "--json"),
  run("models", "--provider", "local", "--refresh", "--json"),
  run("models", "--provider", "local", "--refresh"),
  run("doctor", "--probe"),
  run("doctor", "--json"),
]);

add("exec_missing", [
  codexConfig(),
  run("exec", "no codex"),
  run("exec", "no codex", "--json"),
  run("exec", "no claude", "--provider", "anthropic"),
  run("exec", "no claude", "--provider", "anthropic", "--json"),
  run("exec", "no agy", "--provider", "google"),
  run("exec", "no vibe", "--provider", "mistral", "--json"),
  run("sessions", "list", "--json"),
  run("status", "--json"),
  run("doctor"),
  run("providers", "--json"),
]);

add("exec_resume_edges", [
  codexConfig(),
  run("exec", "start"),
  { write: { "{WS}/AGENTS.md": "Rules.\n" } },
  run("exec", "--resume", "{CHAT1}", "--provider", "anthropic", "switch provider", "--json"),
  run("exec", "--resume", "{CHAT1}", "--model", "gpt-5.5-mini", "switch model"),
  run("exec", "--resume", "{CHAT1}", "--ubume-prompt-policy", "wrapped", "wrapped resume"),
  { providers: { providers: { google: { enabled: true } }, workspaceDefaultProviderId: "google", googleMigrationRequired: true } },
  run("exec", "legacy google migration"),
  run("exec", "legacy google migration", "--json"),
  run("exec", "--provider", "openai", "explicit provider overrides it", "--no-save"),
  run("status", "--json"),
], CODEX);

// ─── Normalization ───────────────────────────────────────────────────────────────────────

/**
 * Per-scenario state of the normalizer: which chat id got which number. Every pattern is
 * spelled with explicit ASCII classes so the Rust test's regular expressions mean the same.
 */
class Normalizer {
  readonly chats: string[] = [];
  constructor(private readonly root: string) {}

  apply(text: string): string {
    let out = text.split(this.root).join("<ROOT>");
    out = out.split(this.root.replace(/[\\/:]/g, "-")).join("<ROOTDASH>");
    out = out.replace(/chat_[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, (id) => {
      let index = this.chats.indexOf(id);
      if (index < 0) index = this.chats.push(id) - 1;
      return `<CHAT${index + 1}>`;
    });
    out = out.replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, "<UUID>");
    out = out.replace(/\b[0-9a-f]{16,}\b/g, "<HEX>");
    out = out.replace(/[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]+)?Z/g, "<TIME>");
    out = out.replace(/\b1[67][0-9]{11}(?:\.[0-9]+)?\b/g, "<MS>");
    out = out.replace(/("(?:durationMs|elapsedMs|pid|startTime|updatedAtMs)":[ \t\r\n]*)"?[0-9.]+"?/g, "$1<N>");
    out = out.replace(/("revision":[ \t\r\n]*)"[^"]*"/g, '$1"<REV>"');
    out = out.replace(/\b[0-9]{1,2}:[0-9]{2}:[0-9]{2} [AP]M\b/g, "<CLOCK>");
    out = out.replace(/\b(elapsed_ms|delta_ms|provider_elapsed_ms)=-?[0-9.]+/g, "$1=<N>");
    out = out.replace(/\b(prompt_character_count_after_wrapping)=[0-9]+/g, "$1=<N>");
    out = out.replace(/("browserReason": ?)"[^"]*"/g, '$1"<BROWSER>"');
    out = out.replace(/"host":"[^"]*"/g, '"host":"<HOST>"');
    out = out.replace(/process [0-9]+ on [^ \t\r\n)]+/g, "process <N> on <HOST>");
    out = out.replace(/(runtime: )(?:Bun [^ \t\r\n]+|Ubume [^ \t\r\n]+ \(native\))/g, "$1<RUNTIME>");
    out = out.replace(/("name":"runtime","status":"pass","message":")[^"]*"/g, '$1<RUNTIME>"');
    return out;
  }
}

// ─── Running ─────────────────────────────────────────────────────────────────────────────

function walk(dir: string, files: Map<string, string>, base: string): void {
  if (!existsSync(dir)) return;
  for (const entry of readdirSync(dir, { withFileTypes: true }).sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0))) {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) walk(path, files, base);
    else if (entry.isFile()) {
      const bytes = readFileSync(path);
      const text = bytes.toString("utf8");
      const lossless = Buffer.from(text, "utf8").equals(bytes);
      files.set(relative(base, path), lossless ? text : "<binary>");
    }
  }
}

interface World {
  name: string;
  ws: string;
  data: string;
  home: string;
  log: string;
  env: Record<string, string>;
  held: Map<string, unknown>;
}

function templated(world: World, chats: string[], text: string): string {
  let out = text
    .replaceAll("{ROOT}", ROOT)
    .replaceAll("{WS}", world.ws)
    .replaceAll("{DATA}", world.data)
    .replaceAll("{HOME}", world.home)
    .replaceAll("{BIN}", BIN)
    .replaceAll("{LOG}", world.log);
  out = out.replace(/\{CHAT(\d+)\}/g, (_match, n) => chats[Number(n) - 1] ?? `chat_unknown-${n}`);
  return out;
}

function snapshot(world: World): Map<string, string> {
  const files = new Map<string, string>();
  const parts: [string, string][] = [
    ["data", world.data],
    ["home", world.home],
    ["ws", world.ws],
    ["log", world.log],
  ];
  for (const [label, dir] of parts) {
    const found = new Map<string, string>();
    walk(dir, found, dir);
    for (const [path, content] of found) files.set(`${label}/${path}`, path === "pid" ? "<PID>" : content);
  }
  return files;
}

const ownership = await import(oracle("src/core/workspace/ownership.ts"));
const providerConfig = await import(oracle("src/core/providerLauncher/workspaceConfig.ts"));

const baseEnv = (world: World): Record<string, string> => ({
  PATH: BIN,
  HOME: world.home,
  USERPROFILE: world.home,
  TZ: "UTC",
  CODEX_HOME: join(world.home, "codex"),
  CLAUDE_CONFIG_DIR: join(world.home, "claude"),
  VIBE_HOME: join(world.home, "vibe"),
  XDG_DATA_HOME: join(world.home, "xdg-data"),
  XDG_CONFIG_HOME: join(world.home, "xdg-config"),
  UBUME_DATA_DIR: world.data,
  CODEXA_DATA_DIR: join(ROOT, `legacy-${world.name}`),
  UBUME_UPDATE_CHECK: "0",
  CODEX_EXECUTABLE: join(ROOT, "missing"),
  CLAUDE_EXECUTABLE: join(ROOT, "missing"),
  AGY_EXECUTABLE: join(ROOT, "missing"),
  VIBE_EXECUTABLE: join(ROOT, "missing"),
  UBUME_TEST_PROMPT_LOG: join(world.log, "prompts.jsonl"),
  UBUME_TEST_ARGV_LOG: join(world.log, "argv.jsonl"),
  UBUME_TEST_PID_FILE: join(world.log, "pid"),
});

interface RecordedStep {
  kind: "run" | "write" | "providers" | "remove" | "hold" | "release";
  stdout?: string;
  stderr?: string;
  exit?: number;
  changed?: Record<string, string>;
  removed?: string[];
  note?: string;
}

/**
 * The reference writes the level of Codex's configuration into the conversations of every
 * provider. Ubume writes one into another provider's only when it was chosen.
 */
function ownLevel(path: string, content: string): string {
  if (!path.endsWith("snapshot.json")) return content;
  const { metadata } = JSON.parse(content);
  if (metadata.providerId === "openai" || metadata.reasoning !== undefined) return content;
  return content.replace(/"reasoningLevel": "[^"]*"/g, '"reasoningLevel": ""');
}

const recorded: { name: string; env?: Record<string, string | null>; steps: Step[]; outcomes: RecordedStep[] }[] = [];

for (const scenario of scenarios) {
  if (only && scenario.name !== only) continue;
  const safe = scenario.name;
  const world: World = {
    name: safe,
    ws: join(ROOT, "ws", safe),
    data: join(ROOT, "data", safe),
    home: join(ROOT, "homes", safe),
    log: join(ROOT, "logs", safe),
    env: {},
    held: new Map(),
  };
  for (const dir of [world.ws, world.data, world.home, world.log]) mkdirSync(dir, { recursive: true });
  writeFileSync(join(world.ws, "demo.ts"), "export const result = 0;\n");
  world.env = baseEnv(world);
  const normalizer = new Normalizer(ROOT);
  const chats = normalizer.chats;
  const outcomes: RecordedStep[] = [];
  let before = snapshot(world);

  const applyEnv = (env: Record<string, string | null> | undefined, target: Record<string, string>) => {
    for (const [key, value] of Object.entries(env ?? {})) {
      if (value === null) delete target[key];
      else target[key] = templated(world, chats, value);
    }
  };
  applyEnv(scenario.env, world.env);

  for (const step of scenario.steps) {
    if ("run" in step) {
      const env = { ...world.env };
      applyEnv(step.env, env);
      const argv = step.run.map((arg) => templated(world, chats, arg));
      const requestPath = join(ROOT, `request-${safe}.json`);
      const resultPath = join(ROOT, `result-${safe}.json`);
      rmSync(resultPath, { force: true });
      rmSync(join(world.log, "pid"), { force: true });
      const request: WorkerRequest = {
        argv,
        cwd: world.ws,
        env,
        interrupt: step.interrupt,
        pidFile: join(world.log, "pid"),
        result: resultPath,
      };
      if (step.stdin !== undefined) request.stdinText = templated(world, chats, step.stdin);
      if (step.stdinBase64 !== undefined) request.stdinBase64 = step.stdinBase64;
      if (step.stdinRepeat) request.stdinRepeat = step.stdinRepeat;
      writeFileSync(requestPath, JSON.stringify(request));
      const child = spawnSync(process.execPath, [import.meta.path, "--worker", requestPath], {
        env: {
          HOME: process.env.HOME ?? "",
          PATH: dirname(process.execPath),
          TMPDIR: process.env.TMPDIR ?? "/tmp",
          BUN_RUNTIME_TRANSPILER_CACHE_PATH: "0",
        },
        encoding: "utf8",
        timeout: 120000,
      });
      if (!existsSync(resultPath)) {
        throw new Error(`worker for ${safe} ${argv.join(" ")} produced no result (status ${child.status} signal ${child.signal}):\n${child.stdout}\n${child.stderr}`);
      }
      const result = JSON.parse(readFileSync(resultPath, "utf8")) as { stdout: string; stderr: string; exit: number };
      const after = snapshot(world);
      const changed: Record<string, string> = {};
      for (const [path, content] of after) {
        if (before.get(path) !== content) changed[normalizer.apply(path)] = normalizer.apply(ownLevel(path, content));
      }
      const removed = [...before.keys()].filter((path) => !after.has(path)).map((path) => normalizer.apply(path));
      before = after;
      outcomes.push({
        kind: "run",
        stdout: normalizer.apply(result.stdout),
        stderr: normalizer.apply(result.stderr),
        exit: result.exit,
        changed,
        removed,
      });
    } else if ("write" in step) {
      for (const [path, content] of Object.entries(step.write)) {
        const target = templated(world, chats, path);
        mkdirSync(dirname(target), { recursive: true });
        writeFileSync(target, templated(world, chats, content));
      }
      before = snapshot(world);
      outcomes.push({ kind: "write" });
    } else if ("providers" in step) {
      Object.assign(process.env, world.env);
      const file = providerConfig.getProviderWorkspaceConfigFile(world.ws);
      mkdirSync(dirname(file), { recursive: true });
      const body = typeof step.providers === "string" ? step.providers : JSON.stringify(step.providers, null, 2);
      writeFileSync(file, templated(world, chats, body));
      before = snapshot(world);
      outcomes.push({ kind: "providers", note: normalizer.apply(relative(world.data, file)) });
    } else if ("remove" in step) {
      for (const path of step.remove) rmSync(templated(world, chats, path), { recursive: true, force: true });
      before = snapshot(world);
      outcomes.push({ kind: "remove" });
    } else if ("hold" in step) {
      Object.assign(process.env, world.env);
      const resource = templated(world, chats, step.hold);
      world.held.set(resource, await ownership.acquireOwnership(world.ws, resource));
      before = snapshot(world);
      outcomes.push({ kind: "hold" });
    } else {
      Object.assign(process.env, world.env);
      const resource = templated(world, chats, step.release);
      const lease = world.held.get(resource) as { release: () => void } | undefined;
      lease?.release();
      world.held.delete(resource);
      before = snapshot(world);
      outcomes.push({ kind: "release" });
    }
  }
  for (const lease of world.held.values()) (lease as { release: () => void }).release();
  recorded.push({ name: scenario.name, env: scenario.env, steps: scenario.steps, outcomes });
  console.log(`scenario ${scenario.name}: ${scenario.steps.length} steps`);
}

writeGolden("core", "headless_run_commands.json", {
  runtime: runtimeInfo(),
  fakes: FAKES,
  scenarios: recorded,
});
rmSync(ROOT, { recursive: true, force: true });

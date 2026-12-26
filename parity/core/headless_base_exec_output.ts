/**
 * Goldens for how a headless run's output and timings are printed
 * (`src/headless/execOutput.ts`, `src/headless/execTiming.ts`).
 *
 * - `texts`: hostile text (escapes, controls, line breaks of every kind, tabs, unicode spaces,
 *   wide characters) through `formatDiagnosticText`, `sanitizeAssistantText` and
 *   `writeDiagnostic`.
 * - `chunks`: assistant chunks built from Codex event lines, `taskkill` confirmations, near
 *   misses and real text, through `shouldSuppressAssistantChunk`, with each line through
 *   `isProcessTerminationNoise`.
 * - `tools`: `formatToolActivity` over tool activities.
 * - `startups`: `formatRuntimeStartup` over runtimes, providers and backend kinds.
 * - `timings`: sequences of marks against a controlled clock, with what they wrote.
 */
import { int, load, pick, rng, writeGolden } from "../lib.ts";

const output = await load("src/headless/execOutput.ts");
const { createHeadlessExecTiming } = await load("src/headless/execTiming.ts");

const random = rng(0x0e7_2026);

function capture() {
  let text = "";
  return {
    stream: {
      write: (chunk: string) => {
        text += chunk;
        return true;
      },
    },
    text: () => text,
  };
}

const pieces = [
  "line one",
  "two",
  " ",
  "  ",
  "\t",
  "\n",
  "\r\n",
  "\r",
  "\n\n",
  "\u000b",
  "\u000c",
  "\u0000",
  "\u0007",
  "\u007f",
  "\u0085",
  "\u009b31m",
  "\u001b[32m",
  "\u001b[0m",
  "\u001b[2J",
  "\u001b]0;title\u0007",
  "\u001b]8;;http://x\u001b\\",
  "\u001bPdcs\u001b\\",
  "\u001bM",
  "\u001b",
  "\u00a0",
  "\u2028",
  "\u2029",
  "\ufeff",
  "\u3000",
  "é",
  "e\u0301",
  "😀",
  "宽字符",
  "[ubume exec]",
  "{\"type\":\"item.completed\"}",
];

function text(): string {
  return Array.from({ length: int(random, 0, 10) }, () => pick(random, pieces)).join("");
}

const kinds = ["tool", "progress", "error", "session", "", "k i n d", "😀"];
const texts = [
  "\u001b[32mline one\r\nline two\u001b[0m",
  "  \n ",
  "",
  ...Array.from({ length: 2500 }, text),
].map((value) => {
  const kind = pick(random, kinds);
  const stderr = capture();
  output.writeDiagnostic(stderr.stream, kind, value);
  return {
    value,
    kind,
    diagnostic: output.formatDiagnosticText(value),
    assistant: output.sanitizeAssistantText(value),
    written: stderr.text(),
  };
});

// ─── Chunks ───────────────────────────────────────────────────────────────────

const lines = [
  '{"type":"item.completed","item":{}}',
  '{"type":"thread.started","thread_id":"x"}',
  '{"type":"turn.completed"}',
  '{"type":"turn"}',
  '{"type":"item"}',
  '{"type":"items.x"}',
  '{"type":"message"}',
  '{"type":1}',
  '{"type":null}',
  '{"type":"item.x","type":"message"}',
  '{"type":"message","type":"item.x"}',
  "{not json}",
  "{}",
  "{ }",
  '  {"type":"item.started"}  ',
  '\u00a0{"type":"item.started"}\ufeff',
  '{"type":"item.started"}\u2028',
  "SUCCESS: The process with PID 42 (child process of PID 7) has been terminated.",
  "SUCCESS: The process with PID 1 (x) has been terminated.",
  "  SUCCESS: The process with PID 99 x has been terminated.  ",
  "SUCCESS: The process with PID  has been terminated.",
  "SUCCESS: The process with PID 42 has been terminated.",
  "SUCCESS: The process with PID 42  has been terminated.",
  "SUCCESS: The process with PID ٤٢ x has been terminated.",
  "SUCCESS: The process with PID 42 a\u2028b has been terminated.",
  "SUCCESS: The process with PID 42 a\u0085b has been terminated.",
  "success: the process with pid 42 x has been terminated.",
  "SUCCESS: The process with PID 42 x has been terminated",
  "real answer",
  "",
  " ",
  "\t",
  "\u3000",
];
const separators = ["\n", "\r\n", "\r", "\n\n", "\u2028"];
const chunks = [
  `${lines[0]}\n${lines[17]}\n`,
  `${lines[0]}\nreal answer`,
  '{"type":"message"}',
  "{not json}",
  "\n  \n",
  ...Array.from({ length: 2500 }, () =>
    Array.from({ length: int(random, 0, 5) }, () => pick(random, lines)).join(pick(random, separators)),
  ),
].map((chunk) => ({ chunk, suppressed: output.shouldSuppressAssistantChunk(chunk) }));
const noise = lines.map((line) => ({ line, noise: output.isProcessTerminationNoise(line) }));

// ─── Tool activity ────────────────────────────────────────────────────────────

const summaries = [
  undefined,
  null,
  "",
  "   ",
  " 3 files ",
  "listed\nmore",
  "SUCCESS: The process with PID 1 (x) has been terminated.",
  " SUCCESS: The process with PID 12 y has been terminated. ",
  "\u00a0trimmed\ufeff",
  "😀",
];
const tools = Array.from({ length: 300 }, (_, index) => {
  const activity: Record<string, unknown> = {
    id: String(index),
    command: pick(random, ["ls", "git status", "", "  spaced  ", "rm -rf /tmp/x", "宽"]),
    status: pick(random, ["running", "completed", "failed"]),
    startedAt: 1_700_000_000_000 + index,
  };
  const summary = pick(random, summaries);
  if (summary !== undefined) activity.summary = summary;
  return { activity: JSON.stringify(activity), text: output.formatToolActivity(activity) };
});

// ─── Startup line ─────────────────────────────────────────────────────────────

const startups = Array.from({ length: 400 }, () => {
  const runtime = {
    provider: pick(random, ["openai", "anthropic", "local"]),
    model: pick(random, ["gpt-5.4", "claude-opus", "", "model with spaces", "😀"]),
    mode: pick(random, ["suggest", "auto-edit", "full-auto"]),
    planMode: random() < 0.5,
    reasoningLevel: "medium",
    policy: {
      approvalPolicy: pick(random, ["untrusted", "on-request", "never"]),
      sandboxMode: pick(random, ["read-only", "workspace-write", "danger-full-access"]),
      networkAccess: random() < 0.5,
      writableRoots: [],
      serviceTier: "flex",
      personality: "none",
      allowExternalFileImport: false,
      attachmentDir: ".ubume/attachments",
    },
  };
  const workspace = pick(random, ["/work/project", "C:\\Users\\me\\proj", "/tmp/with space", "/é/😀"]);
  const provider = pick(random, [
    { id: "codex-subprocess", label: "Codex CLI" },
    { id: "anthropic", label: "Claude Code" },
    { id: "x", label: "" },
  ]);
  const backendKind = pick(random, [undefined, "antigravity-cli-auth", "codex-cli-auth", "local-api", ""]);
  return {
    runtime: JSON.stringify(runtime),
    workspace,
    provider,
    backendKind: backendKind ?? null,
    text: output.formatRuntimeStartup(runtime, workspace, provider, backendKind),
  };
});

// ─── Timing ───────────────────────────────────────────────────────────────────

const realNow = Date.now;
let now = 0;
Date.now = () => now;
const fieldValues: unknown[] = [
  "text",
  "with space",
  'quo"te',
  "",
  "é😀",
  "line\nbreak",
  0,
  -0,
  1.5,
  -3,
  1e21,
  1e-7,
  0.1 + 0.2,
  Number.NaN,
  true,
  false,
  null,
  [],
  ["a"],
  ["a", 'b"', "😀"],
];
const fieldKeys = ["provider", "model", "ok", "files", "count", "2", "10", "1", "x y"];
const timings = Array.from({ length: 300 }, () => {
  now = pick(random, [0, 1_700_000_000_000, 1_700_000_000_000.5]);
  const createdAt = now;
  const enabled = random() < 0.85;
  const startTimeMs = random() < 0.5 ? undefined : now - int(random, 0, 5000) - (random() < 0.2 ? 0.25 : 0);
  const stderr = capture();
  const timing = createHeadlessExecTiming({ enabled, stderr: stderr.stream, startTimeMs });
  const marks = Array.from({ length: int(random, 0, 5) }, () => {
    const advance = pick(random, [0, 1, 17, 250, 0.5]);
    now += advance;
    const fields: [string, unknown][] = Array.from({ length: int(random, 0, 4) }, () => [
      pick(random, fieldKeys),
      pick(random, fieldValues),
    ]);
    const phase = pick(random, ["start", "context", "provider_spawn", "first_output", "done"]);
    timing.mark(phase, Object.fromEntries(fields));
    // NaN has no JSON spelling, so numbers are written tagged.
    const tagged = fields.map(([key, value]) => [
      key,
      typeof value === "number" ? { number: Number.isNaN(value) ? "NaN" : value } : value,
    ]);
    return { advance, phase, fields: tagged };
  });
  return { enabled, createdAt, startTimeMs: startTimeMs ?? null, marks, written: stderr.text(), timingEnabled: timing.enabled };
});
Date.now = realNow;

writeGolden("core", "headless_base_exec_output.json", { texts, chunks, noise, tools, startups, timings });

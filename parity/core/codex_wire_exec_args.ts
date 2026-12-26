/**
 * Goldens for `core/codex/codexExecArgs.ts`: the exact argument vector (or the refusal) for a
 * large generated set of resolved runtime configurations, capability sets, working
 * directories, image attachments, resume references and output modes.
 *
 * The working directory is `/` while the script runs, so the fallback for an unsafe `--cd`
 * value carries no path of this machine.
 */
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";

isolate();
process.chdir("/");
const { buildCodexExecArgs } = await import(oracle("src/core/codex/codexExecArgs.ts"));

const random = rng(20_261_208);
const bool = () => random() < 0.5;

const MODELS = [
  "gpt-5.4",
  "gpt-5.4-mini",
  "gpt-5.3-codex",
  "o3",
  "",
  " ",
  "-rf",
  "--sandbox",
  "model with space",
  'quote"d',
  "back\\slash",
  "日本語モデル",
  "👩🏽‍💻",
  "line\nbreak",
  "tab\there",
  "nul\u0000byte",
];
const REASONING = ["none", "minimal", "low", "medium", "high", "xhigh", "", "weird level", 'x"y'];
const APPROVALS = ["untrusted", "on-request", "never"];
const SANDBOXES = ["read-only", "workspace-write", "danger-full-access"];
const TIERS = ["flex", "fast"];
const PERSONALITIES = ["none", "friendly", "pragmatic"];
const MODES = ["suggest", "auto-edit", "full-auto"];
const ROOTS = [
  "/repo/tmp",
  "/repo/cache",
  "C:\\repo\\tmp",
  "C:\\Users\\example\\My Files",
  "\\\\server\\share\\dir",
  "relative/dir",
  "",
  "with \"quotes\"",
  "日本/語",
  "emoji 👩🏽‍💻",
  "ctrl\u0001char",
  "new\nline",
];
const CWDS = [
  "/repo",
  "C:/repo",
  "C:\\repo",
  "",
  " ",
  "/path with spaces",
  "/repo\nnext",
  "/repo\rnext",
  "/repo\u0000nul",
  "\n",
  "/日本",
  "-dash",
  "relative",
];
const IMAGE_PATHS = [
  "/images/one.png",
  "/images/two.png",
  "C:\\images\\three.jpg",
  "",
  "-starts-with-dash.png",
  "space name.webp",
  "日本.gif",
  "new\nline.png",
];
const MEDIA = ["image/png", "image/jpeg", "image/webp", "image/gif"];
const SESSION_IDS = [
  undefined,
  "",
  "019d4984-90c0-7402-80c9-3d55a8e0373f",
  "thread_abc",
  "-flag",
  "--",
  "a b",
  "tab\tid",
  "del\u007fid",
  "nul\u0000id",
  "日本",
  "x",
  "\u00a0nbsp",
];

function runtime() {
  const count = int(random, 0, 3);
  const writableRoots: string[] = [];
  for (let index = 0; index < count; index += 1) writableRoots.push(pick(random, ROOTS));
  return {
    provider: "codex-subprocess",
    model: pick(random, MODELS),
    mode: pick(random, MODES),
    planMode: bool(),
    reasoningLevel: pick(random, REASONING),
    policy: {
      approvalPolicy: pick(random, APPROVALS),
      sandboxMode: pick(random, SANDBOXES),
      networkAccess: bool(),
      writableRoots,
      serviceTier: pick(random, TIERS),
      personality: pick(random, PERSONALITIES),
      allowExternalFileImport: bool(),
      attachmentDir: "attachments",
    },
  };
}

function capabilities() {
  const caps: Record<string, unknown> = {
    askForApproval: bool(),
    sandbox: bool(),
    config: random() < 0.8,
    fullAuto: bool(),
  };
  const image = random();
  if (image < 0.33) caps.image = true;
  else if (image < 0.66) caps.image = false;
  if (random() < 0.5) {
    caps.resume = {
      jsonFlag: pick(random, ["--json", "--experimental-json"]),
      image: bool(),
      skipGit: bool(),
    };
  }
  return caps;
}

function images() {
  const roll = random();
  if (roll < 0.4) return undefined;
  if (roll < 0.5) return [];
  const list = [];
  const count = int(random, 1, 3);
  for (let index = 0; index < count; index += 1) {
    list.push({
      path: pick(random, IMAGE_PATHS),
      mediaType: pick(random, MEDIA),
      name: `image-${index}`,
      bytes: int(random, 0, 5000),
    });
  }
  return list;
}

const cases = [];
for (let index = 0; index < 3500; index += 1) {
  const options: Record<string, unknown> = { runtime: runtime(), cwd: pick(random, CWDS) };
  const structured = random();
  if (structured < 0.25) options.structuredOutput = true;
  else if (structured < 0.5) options.structuredOutput = false;
  const attached = images();
  if (attached !== undefined) options.imageAttachments = attached;
  const session = random() < 0.6 ? pick(random, SESSION_IDS) : undefined;
  if (session !== undefined) options.nativeSessionId = session;
  const caps = capabilities();
  cases.push({ options, capabilities: caps, result: buildCodexExecArgs(options, caps) });
}

// Plan runs force a read-only sandbox with untrusted approvals; appended so the seeded cases
// above do not shift.
const planRandom = rng(20_261_220);
const INTENTS = ["plan", "normal", "approved-execution"];
for (let index = 0; index < 300; index += 1) {
  const options: Record<string, unknown> = { runtime: runtime(), cwd: pick(planRandom, CWDS) };
  options.runIntent = pick(planRandom, INTENTS);
  const attached = images();
  if (attached !== undefined) options.imageAttachments = attached;
  const caps = capabilities();
  cases.push({ options, capabilities: caps, result: buildCodexExecArgs(options, caps) });
}

writeGolden("core", "codex_wire_exec_args.json", { cwd: process.cwd(), cases });

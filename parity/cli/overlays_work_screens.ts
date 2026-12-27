/**
 * Renders the reference App in-process and records the screens of the work overlays (the
 * workbench, the tool approval, the import confirmation, the usage and the update prompt) after
 * several key sequences at three sizes: what `golden/cli/overlays_work_screens.json` holds. The
 * scenarios themselves (files, provider, steps) are in the golden too, so that
 * `tests/overlays_work_screens.rs` replays exactly what was done here.
 *
 * Times: `Date.now` is fixed at 1765000000000 (the Rust clock's first moment). The script
 * starts itself again under `TZ=UTC`, as the runtime reads `TZ` only at start.
 */
if (process.env.TZ !== "UTC") {
  const run = Bun.spawnSync([process.execPath, import.meta.path, ...process.argv.slice(2)], {
    env: { ...process.env, TZ: "UTC" },
    stdio: ["inherit", "inherit", "inherit"],
  });
  process.exit(run.exitCode ?? 1);
}

import {
  chmodSync,
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  rmSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { EventEmitter } from "node:events";
import { PassThrough } from "node:stream";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { REPO, isolate, oracle, writeGolden } from "../lib.ts";

const START = 1_765_000_000_000;
Date.now = () => START;
// The spinner, the busy label and the run clock advance by their own timers, so which frame a picture shows
// depends on how long the machine took. This application's clock is as frozen as `Date.now`:
// the same animations stay on their first frame here, whatever the machine's speed.
const realSetInterval = globalThis.setInterval;
// biome-ignore lint/suspicious/noExplicitAny: the timer's signature is not needed.
(globalThis as any).setInterval = (fn: () => void, ms?: number, ...rest: unknown[]) =>
  realSetInterval(ms === 80 || ms === 120 || ms === 900 || ms === 1000 ? () => {} : fn, ms, ...rest);

const root = isolate();
process.chdir(join(root, "project"));
process.env.PATH = `${join(root, "bin")}:/usr/bin:/bin`;
process.env.FORCE_COLOR = "3";
// A missing provider tool at a path that is the same on every machine: its error is on screen.
process.env.CODEX_EXECUTABLE = "/ubume-missing/codex";
process.env.CLAUDE_EXECUTABLE = "/ubume-missing/claude";
delete process.env.UBUME_CHANNEL;

const React = (await import(oracle("node_modules/react/index.js"))).default;
const { render } = await import(oracle("node_modules/ink/build/index.js"));
const { App } = await import(oracle("src/app/App.tsx"));
const { parseLaunchArgs } = await import(oracle("src/config/launchArgs.ts"));

/** `SLOWER=3` waits three times as long, for a recording on a busy machine. */
const sleep = (ms: number) =>
  new Promise((done) => setTimeout(done, ms * Number(process.env.SLOWER ?? 1)));

const KEYS: Record<string, string> = {
  enter: "\r",
  esc: "\x1b",
  up: "\x1b[A",
  down: "\x1b[B",
  right: "\x1b[C",
  left: "\x1b[D",
  tab: "\t",
  pgup: "\x1b[5~",
  pgdn: "\x1b[6~",
  home: "\x1b[H",
  end: "\x1b[F",
  delete: "\x1b[3~",
  space: " ",
};

type Op =
  | { op: "type"; text: string }
  | { op: "key"; key: string }
  | { op: "chars"; text: string }
  | { op: "release" }
  | { op: "wait"; ms: number }
  | { op: "snap"; name: string };

interface Scenario {
  name: string;
  /** What runs prompts: nothing (the Codex tool is missing), or a scripted provider. */
  provider: "none" | "writer" | "gated" | "approving" | "approving-twice";
  /** The saved route: Codex, or the default. */
  route: "default" | "openai" | "anthropic";
  /** Files to create, relative to the sandbox root. */
  files: Record<string, string>;
  /** Variables set for the run, over the sandbox's. */
  env: Record<string, string>;
  /** The body of a fake package manager, or null. */
  fakeNpm: string | null;
  /** What the dist-tags server answers, or null for no server. */
  distTags: string | null;
  steps: Op[];
  sizes: [number, number][];
}

const ALL_SIZES: [number, number][] = [
  [100, 30],
  [80, 24],
  [60, 20],
];
const SETTINGS =
  '{"ui":{"theme":"custom","customTheme":{"accent":"#112233"}},"updateCheck":{"enabled":false}}';

const type = (text: string): Op => ({ op: "type", text });
const key = (name: string): Op => ({ op: "key", key: name });
const chars = (text: string): Op => ({ op: "chars", text });
const snap = (name: string): Op => ({ op: "snap", name });
const wait = (ms: number): Op => ({ op: "wait", ms });
const release: Op = { op: "release" };

function scenario(partial: Partial<Scenario> & { name: string; steps: Op[] }): Scenario {
  return {
    provider: "none",
    route: "default",
    files: {},
    env: {},
    fakeNpm: null,
    distTags: null,
    sizes: ALL_SIZES,
    ...partial,
  };
}

const FAKE_NPM_OK = `#!/bin/sh
printf 'added 1 package in 2s\\n'
printf 'ubume updated\\n'
exit 0
`;
// The pause keeps the order in which the two lines arrive the same on every machine.
const FAKE_NPM_FAILS = `#!/bin/sh
printf 'npm error code E404\\n'
sleep 0.3
printf 'npm error 404 Not Found\\n' >&2
exit 1
`;
const FAKE_NPM_DENIED = `#!/bin/sh
printf 'npm error code EACCES\\n' >&2
sleep 0.3
printf 'npm error Error: EACCES: permission denied, mkdir /usr/lib/node_modules\\n' >&2
exit 243
`;
/** Prints a line, waits for the gate file to appear, then succeeds. */
const FAKE_NPM_SLOW = `#!/bin/sh
printf 'added 1 package in 2s\\n'
while [ ! -f "$UBUME_FAKE_GATE" ]; do sleep 0.02; done
printf 'ubume updated\\n'
exit 0
`;

// The import question names the folder the copies go to, which follows from the workspace's
// path. A workspace and a data folder that do not exist, at the same place on every machine,
// make the question the same everywhere.
const FIXED = {
  CODEX_WORKSPACE_ROOT: "/ubume-fixture/project",
  UBUME_DATA_DIR: "/ubume-fixture/data",
};

const OUTSIDE = {
  "home/outside/notes.txt": "outside notes\n",
  "home/outside/picture.png": "not really a picture",
};

const scenarios: Scenario[] = [
  // The workbench with nothing in it.
  scenario({ name: "queue-empty", steps: [type("/queue"), snap("queue")] }),
  scenario({
    name: "transcript-startup",
    steps: [
      type("/transcript"),
      snap("transcript"),
      key("down"),
      key("enter"),
      snap("transcript opened"),
      chars("/"),
      chars("keep"),
      snap("transcript search"),
      key("esc"),
      snap("transcript search cleared"),
    ],
  }),
  scenario({ name: "diff-empty", steps: [type("/diff"), snap("diff"), key("right"), snap("turn")] }),
  scenario({ name: "rewind-empty", steps: [type("/rewind"), snap("rewind")] }),
  // After a run that changed a file.
  scenario({
    name: "after-a-run",
    provider: "writer",
    route: "openai",
    files: { "project/keep.txt": "keep\n" },
    steps: [
      type("add the notes file"),
      wait(1500),
      type("/transcript"),
      snap("transcript"),
      key("down"),
      key("down"),
      key("enter"),
      snap("transcript entry opened"),
      key("pgdn"),
      snap("transcript scrolled"),
      key("esc"),
      type("/diff"),
      snap("diff"),
      key("enter"),
      snap("patch"),
      key("pgdn"),
      key("esc"),
      key("left"),
      snap("diff of the session"),
      key("esc"),
      type("/rewind"),
      snap("rewind"),
      chars("c"),
      wait(300),
      snap("conversation preview"),
      key("esc"),
      chars("f"),
      wait(500),
      snap("files preview"),
      key("pgdn"),
      snap("files preview scrolled"),
      key("esc"),
      chars("b"),
      wait(500),
      snap("both preview"),
      key("esc"),
      key("esc"),
      snap("back in the chat"),
    ],
  }),
  // Prompts queued behind a run that has not ended.
  scenario({
    name: "queue-filled",
    provider: "gated",
    route: "openai",
    steps: [
      type("first prompt"),
      wait(500),
      type("second prompt"),
      wait(300),
      type("third prompt that is queued"),
      wait(300),
      type("/queue"),
      snap("queue"),
      key("down"),
      snap("second selected"),
      chars("]"),
      wait(200),
      snap("moved down"),
      chars("["),
      wait(200),
      chars(" "),
      wait(200),
      snap("paused"),
      chars("d"),
      wait(200),
      snap("one removed"),
      chars("e"),
      wait(200),
      snap("edited"),
      release,
      wait(800),
    ],
  }),
  // The usage.
  scenario({
    name: "usage",
    steps: [
      type("/usage"),
      wait(600),
      snap("usage"),
      key("down"),
      key("pgdn"),
      snap("scrolled"),
      chars("r"),
      wait(600),
      snap("refreshed"),
      chars("q"),
      snap("closed"),
    ],
  }),
  scenario({
    name: "usage-claude",
    route: "anthropic",
    steps: [type("/usage"), wait(600), snap("usage"), key("esc"), snap("closed")],
  }),
  // The import of files from outside the workspace.
  scenario({
    name: "import-one-file",
    env: FIXED,
    files: OUTSIDE,
    steps: [
      type("read ../home/outside/notes.txt carefully"),
      wait(300),
      snap("question"),
      key("right"),
      snap("cancel highlighted"),
      key("left"),
      key("tab"),
      snap("tab"),
      key("enter"),
      wait(300),
      snap("cancelled"),
    ],
  }),
  scenario({
    name: "import-two-files",
    env: FIXED,
    files: OUTSIDE,
    steps: [
      type("compare ../home/outside/notes.txt and ../home/outside/picture.png"),
      wait(300),
      snap("question"),
      key("esc"),
      wait(300),
      snap("escaped"),
    ],
  }),
  // The update prompt.
  scenario({
    name: "update-question",
    distTags: '{"latest":"0.2.0"}',
    steps: [
      type("/update"),
      wait(600),
      snap("question"),
      key("right"),
      snap("later"),
      key("left"),
      snap("update now"),
      key("esc"),
      wait(200),
      snap("closed"),
    ],
  }),
  scenario({
    name: "update-installs",
    distTags: '{"latest":"0.2.0"}',
    fakeNpm: FAKE_NPM_OK,
    steps: [
      type("/update"),
      wait(600),
      key("enter"),
      wait(2500),
      snap("installed"),
      key("esc"),
      wait(200),
      snap("stayed"),
    ],
  }),
  scenario({
    name: "update-fails",
    distTags: '{"latest":"0.2.0"}',
    fakeNpm: FAKE_NPM_FAILS,
    steps: [type("/update"), wait(600), key("enter"), wait(2500), snap("failed")],
  }),
  scenario({
    name: "update-permission-denied",
    distTags: '{"latest":"0.2.0"}',
    fakeNpm: FAKE_NPM_DENIED,
    steps: [type("/update"), wait(600), key("enter"), wait(2500), snap("denied")],
  }),
  scenario({
    name: "update-installing",
    distTags: '{"latest":"0.2.0"}',
    fakeNpm: FAKE_NPM_SLOW,
    steps: [
      type("/update"),
      wait(600),
      key("enter"),
      wait(1500),
      snap("installing"),
      key("esc"),
      wait(300),
      snap("cancelled"),
      key("enter"),
      wait(1500),
      snap("installing again"),
      release,
      wait(2000),
      snap("installed"),
    ],
  }),
  // The tool approval.
  scenario({
    name: "approval-allow",
    provider: "approving",
    route: "openai",
    steps: [
      type("write the notes"),
      wait(900),
      snap("question"),
      key("down"),
      snap("second choice"),
      key("up"),
      key("enter"),
      wait(900),
      snap("answered"),
    ],
  }),
  scenario({
    name: "approval-choices",
    provider: "approving",
    route: "openai",
    steps: [
      type("write the notes"),
      wait(900),
      key("down"),
      key("down"),
      snap("deny highlighted"),
      key("tab"),
      snap("wrapped round"),
      chars("2"),
      wait(900),
      snap("second option taken"),
    ],
  }),
  scenario({
    name: "approval-deny-by-escape",
    provider: "approving",
    route: "openai",
    steps: [
      type("write the notes"),
      wait(900),
      key("pgdn"),
      key("end"),
      snap("scrolled"),
      key("esc"),
      wait(900),
      snap("denied"),
    ],
  }),
  scenario({
    name: "approval-twice",
    provider: "approving-twice",
    route: "openai",
    steps: [
      type("write the notes"),
      wait(900),
      key("down"),
      snap("first question"),
      key("enter"),
      wait(900),
      snap("second question"),
      key("enter"),
      wait(900),
      snap("answered"),
    ],
  }),
];

// ─── Machinery ────────────────────────────────────────────────────────────────────────────

function clear(dir: string) {
  for (const name of readdirSync(dir)) rmSync(join(dir, name), { recursive: true, force: true });
}

/** The request the scripted provider asks about. */
function approvalRequest(n: number) {
  return {
    requestId: `req-${n}`,
    tool: "Write",
    signature: `Write notes.txt (${n})`,
    paths: ["notes.txt"],
    provider: "Claude",
    kind: "file",
    description: "Create the notes file in the project folder.",
    details: `Request ${n}: the notes file does not exist yet.`,
    actions: [
      { id: "allow-once", label: "Allow once", decision: "allow-once" },
      { id: "allow-run", label: "Allow this exact action for this run", decision: "allow-for-run" },
      { id: "deny", label: "Deny", decision: "deny" },
    ],
  };
}

function makeProvider(kind: Scenario["provider"], gate: string) {
  let runs = 0;
  return {
    id: "codex-subprocess",
    label: "Scripted",
    description: "",
    authState: "delegated",
    authLabel: "",
    statusMessage: "",
    supportsModels: () => true,
    run(
      _prompt: string,
      options: { workspaceRoot: string },
      // biome-ignore lint/suspicious/noExplicitAny: the reference's handler type is not needed.
      handlers: any,
    ) {
      runs += 1;
      const run = runs;
      const abort = new AbortController();
      const notes = join(options.workspaceRoot, "notes.txt");
      (async () => {
        await sleep(30);
        if (kind === "gated") {
          while (!existsSync(gate) && !abort.signal.aborted) await sleep(20);
          writeFileSync(notes, `gated run ${run}\n`);
          handlers.onResponse(`Finished run ${run}.`);
          return;
        }
        if (kind === "approving" || kind === "approving-twice") {
          const asks = kind === "approving" ? 1 : 2;
          const answers: unknown[] = [];
          for (let n = 1; n <= asks; n += 1) {
            answers.push(await handlers.onToolApproval(approvalRequest(n), abort.signal));
          }
          const allowed = answers.every((answer) => {
            const id = typeof answer === "string" ? answer : (answer as { actionId: string }).actionId;
            return id === "allow-once" || id === "allow-run" || id === "allow-for-run";
          });
          if (allowed) writeFileSync(notes, "approved notes\n");
          handlers.onResponse(`Answers: ${JSON.stringify(answers)}`);
          return;
        }
        // The writer: a tool call, a file, an answer.
        handlers.onToolActivity?.({
          id: "tool-1",
          command: "cat keep.txt",
          status: "running",
          startedAt: START,
        });
        writeFileSync(notes, run === 1 ? "line one\nline two\nline three\n" : `run ${run}\n`);
        handlers.onToolActivity?.({
          id: "tool-1",
          command: "cat keep.txt",
          status: "completed",
          startedAt: START,
          completedAt: START,
          summary: "Read keep.txt",
          output: "keep\n",
        });
        handlers.onAssistantDelta?.("Working on it. ");
        handlers.onResponse("Done: wrote notes.txt with three lines.");
      })();
      return () => abort.abort();
    },
  };
}

async function runScenario(sc: Scenario, columns: number, rows: number) {
  for (const dir of ["home", "data", "project", "bin", "plans", "codex", "claude", "vibe"]) {
    mkdirSync(join(root, dir), { recursive: true });
    clear(join(root, dir));
  }
  for (const [path, text] of Object.entries(sc.files)) {
    mkdirSync(dirname(join(root, path)), { recursive: true });
    writeFileSync(join(root, path), text);
  }
  writeFileSync(join(root, "home", ".ubume-settings.json"), SETTINGS);
  for (const name of Object.keys(FIXED)) delete process.env[name];
  Object.assign(process.env, sc.env);
  const gate = join(root, "gate");
  process.env.UBUME_FAKE_GATE = gate;
  if (sc.route !== "default") {
    const { getProviderWorkspaceConfigFile } = await import(
      oracle("src/core/providerLauncher/workspaceConfig.ts")
    );
    const { resolveWorkspaceRoot } = await import(oracle("src/core/workspace/workspaceRoot.ts"));
    const file = getProviderWorkspaceConfigFile(resolveWorkspaceRoot());
    mkdirSync(dirname(file), { recursive: true });
    writeFileSync(
      file,
      sc.route === "openai"
        ? '{"activeRoute":{"providerId":"openai","modelId":"gpt-5.4","backendKind":"codex-cli-auth"}}'
        : '{"activeRoute":{"providerId":"anthropic","modelId":"opus","backendKind":"claude-code-auth"}}',
    );
  }
  if (sc.fakeNpm) {
    writeFileSync(join(root, "bin", "npm"), sc.fakeNpm);
    chmodSync(join(root, "bin", "npm"), 0o755);
  }
  let server: ReturnType<typeof Bun.serve> | null = null;
  if (sc.distTags !== null) {
    const body = sc.distTags;
    server = Bun.serve({ port: 0, fetch: () => new Response(body) });
    process.env.UBUME_UPDATE_DIST_TAGS_URL = `http://127.0.0.1:${server.port}/dist-tags`;
  } else {
    delete process.env.UBUME_UPDATE_DIST_TAGS_URL;
  }

  const stdin = new PassThrough() as PassThrough & Record<string, unknown>;
  stdin.isTTY = true;
  stdin.setRawMode = () => {};
  stdin.ref = () => {};
  stdin.unref = () => {};
  const stdout = new EventEmitter() as EventEmitter & Record<string, unknown>;
  stdout.columns = columns;
  stdout.rows = rows;
  stdout.isTTY = true;
  const writes: string[] = [];
  stdout.write = (chunk: string) => {
    writes.push(String(chunk));
    return true;
  };
  const launchArgs = parseLaunchArgs([]).value;
  const providerOverride = sc.provider === "none" ? undefined : makeProvider(sc.provider, gate);
  const instance = render(React.createElement(App, { launchArgs, providerOverride }), {
    stdin,
    stdout,
    stderr: stdout,
    debug: false,
    patchConsole: false,
    exitOnCtrlC: false,
  });
  await sleep(700);
  const frames: { name: string; ansi: string }[] = [];
  let taken = 0;
  for (const step of sc.steps) {
    if (step.op === "type") {
      stdin.write(step.text);
      await sleep(250);
      stdin.write("\r");
      await sleep(400);
    } else if (step.op === "key") {
      stdin.write(KEYS[step.key]);
      await sleep(300);
    } else if (step.op === "chars") {
      stdin.write(step.text);
      await sleep(300);
    } else if (step.op === "release") {
      writeFileSync(gate, "");
      await sleep(100);
    } else if (step.op === "wait") {
      await sleep(step.ms);
    } else {
      await sleep(300);
      const all = writes.join("");
      frames.push({ name: step.name, ansi: all.slice(taken) });
      taken = all.length;
    }
  }
  instance.unmount();
  await sleep(100);
  if (existsSync(gate)) unlinkSync(gate);
  server?.stop(true);
  return frames;
}

const out: {
  scenarios: Scenario[];
  results: { scenario: string; columns: number; rows: number; frames: { name: string; ansi: string }[] }[];
} = { scenarios, results: [] };

// One process per scenario and size: the reference keeps its usage cache for the life of the
// process, and a second run in the same process would find the first one's answers.
if (process.argv[2] === "--one") {
  const [, , , name, columns, rows, file] = process.argv;
  const sc = scenarios.find((candidate) => candidate.name === name);
  if (!sc) throw new Error(`no scenario ${name}`);
  const frames = await runScenario(sc, Number(columns), Number(rows));
  writeFileSync(file as string, JSON.stringify(frames));
  process.exit(0);
}

// `--merge name...` runs only those scenarios and puts their results in the golden that is
// already there, in the places the old ones had.
const merging = process.argv[2] === "--merge";
const names = merging ? process.argv.slice(3) : [];
const only = merging ? undefined : process.argv[2];
const scratch = join(tmpdir(), `overlays-work-${process.pid}`);
mkdirSync(scratch, { recursive: true });
for (const sc of scenarios) {
  if (only && sc.name !== only) continue;
  if (merging && !names.includes(sc.name)) continue;
  for (const [columns, rows] of sc.sizes) {
    const file = join(scratch, "frames.json");
    const run = Bun.spawnSync(
      [process.execPath, import.meta.path, "--one", sc.name, String(columns), String(rows), file],
      { env: process.env, stdio: ["inherit", "inherit", "inherit"] },
    );
    if (run.exitCode !== 0) throw new Error(`${sc.name} ${columns}x${rows} failed`);
    const frames = JSON.parse(readFileSync(file, "utf8"));
    console.log(`${sc.name} ${columns}x${rows}: ${frames.length} frames`);
    out.results.push({ scenario: sc.name, columns, rows, frames });
  }
}
rmSync(scratch, { recursive: true, force: true });
if (merging) {
  const file = join(REPO, "golden", "cli", "overlays_work_screens.json");
  const old = JSON.parse(readFileSync(file, "utf8")) as typeof out;
  old.scenarios = old.scenarios.map((sc) => scenarios.find((fresh) => fresh.name === sc.name && names.includes(sc.name)) ?? sc);
  const fresh = new Map(out.results.map((r) => [`${r.scenario} ${r.columns}`, r]));
  old.results = old.results.map((r) => fresh.get(`${r.scenario} ${r.columns}`) ?? r);
  writeGolden("cli", "overlays_work_screens.json", old);
} else if (!only) writeGolden("cli", "overlays_work_screens.json", out);
process.exit(0);

/**
 * Records what the harness's shell and job tools say: their schemas, how they word a command's
 * ending, what they keep of a long output, the environment a command gets and the texts about
 * background jobs.
 */
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { isolate, load, rng, writeGolden } from "../lib.ts";

const root = isolate();
process.env.TMPDIR = join(root, "project");

const packages = "node_modules/@deepseek-ai";
const module = (name: string) => load(`${packages}/${name}/lib/index.js`);
const bashTool = await module("dsh-tool-bash");
const pwshTool = await module("dsh-tool-pwsh");
const jobTools = await module("dsh-tool-jobs");
const { LocalBashExecutor } = await module("dsh-bash-local");
const { PwshLocalExecutor } = await module("dsh-pwsh-local");
const { LocalSubprocessRuntime } = await module("dsh-subprocess-local");
const { scrubbedParentEnv } = await module("dsh-subprocess");

const random = rng(20261224);
const pick = <T>(from: readonly T[]): T => from[Math.floor(random() * from.length)] as T;

/** A shell tool registered against stand-ins for the services it asks for. */
const register = (plugin: any, shell: any, jobs: any = undefined) => {
  const registered: any[] = [];
  const sections: string[] = [];
  plugin.apply({
    shell: Object.assign(shell, { sandboxMode: "workspace-write" }),
    get: (name: string) =>
      name === "sandboxPolicy"
        ? { resolve: () => ({ mode: "workspace-write", workspaceRoot: join(root, "project") }) }
        : name === "jobs"
          ? jobs
          : undefined,
    systemPrompt: { section: (s: any) => sections.push(s.text), getSectionOrder: () => 0 },
    shellEnv: { collect: () => ({}) },
    tools: { register: (tool: any) => registered.push(tool) },
  });
  return { tool: registered[0], section: sections[0] };
};
const exec = () => ({ signal: new AbortController().signal, callId: "call" });

const shells = [bashTool, pwshTool].map((plugin) => {
  const { tool, section } = register(plugin, {});
  return { name: tool.name, description: tool.description, parameters: tool.parameters, prompt: section };
});

// How a finished command is worded.
const outputs = ["", "a", "a\n", "x\ny", "\n", "漢字 👍🏽", "[stderr]\n"];
const stream = () => {
  const truncated = random() < 0.3;
  const spillPath = truncated && random() < 0.6 ? "/spill/file.log" : undefined;
  return { text: pick(outputs), truncated, ...(spillPath ? { spillPath } : {}) };
};
const bash = register(bashTool, {}).tool;
const pwsh = register(pwshTool, {}).tool;
const results = Array.from({ length: 700 }, () => {
  const sandbox = random() < 0.6 ? { mode: pick(["read-only", "workspace-write", "danger-full-access"]), denied: random() < 0.5 } : undefined;
  const value = {
    kind: "foreground",
    exitCode: pick([0, 0, 1, 3, 127, 255, null]),
    signal: pick([null, null, null, "SIGTERM", "SIGKILL"]),
    timedOut: random() < 0.25,
    aborted: false,
    timeoutMs: pick([1, 1500, 60000, 600000, 0.5]),
    stdout: stream(),
    stderr: stream(),
    ...(sandbox ? { sandbox } : {}),
  };
  const text = bash.output.render({}, value)[0].text;
  if (pwsh.output.render({}, value)[0].text !== text) throw new Error("the two tools differ");
  return { value, text };
});

// What a background command's reads and ending say.
const reads = [];
for (let index = 0; index < 500; index += 1) {
  const chunk = () => {
    const spillPath = random() < 0.3 ? pick(["/spill/a.log", "/spill/b.log"]) : undefined;
    return { text: pick(outputs), nextOffset: 1, lossy: random() < 0.3, ...(spillPath ? { spillPath } : {}) };
  };
  const out = chunk();
  const err = chunk();
  const facts = random() < 0.6
    ? { mode: pick(["read-only", "workspace-write"]), denied: random() < 0.5, ...(random() < 0.25 ? { runnerFailed: true, denied: false } : {}) }
    : undefined;
  const collected = { stdout: { readFrom: () => out }, stderr: { readFrom: () => err } };
  const executor = Object.assign(Object.create(LocalBashExecutor.prototype), {
    source: () => ({ maxOutputBytes: 1, maxSpillBytes: 1, graceMs: 1 }),
    ctx: { subprocess: { spawn: () => ({ collected, done: new Promise(() => {}), terminate: () => {} }) } },
  });
  const proc = executor.startArgv({ workdir: "/", timeoutMs: 1 }, ["true"]);
  proc.sandbox = facts;
  let spec: any;
  const jobs = { start: (given: any) => ((spec = given), "bash-1") };
  const { tool } = register(bashTool, { resolve: (request: any) => request, start: () => proc }, jobs);
  await tool.execute({ command: "true", description: "d", run_in_background: true }, exec());
  const read = spec.run().readOutput();
  reads.push({ out, err, sandbox: facts ?? null, text: read });
}
const outcomes = [];
for (const status of ["completed", "killed"]) {
  for (const [exitCode, signal] of [[0, null], [7, null], [null, "SIGTERM"], [null, null]]) {
    let spec: any;
    const jobs = { start: (given: any) => ((spec = given), "bash-1") };
    const proc = { status, exitCode, signal, done: Promise.resolve(), kill: () => true };
    const { tool } = register(bashTool, { resolve: (request: any) => request, start: () => proc }, jobs);
    await tool.execute({ command: "true", description: "d", run_in_background: true }, exec());
    outcomes.push({ killed: status === "killed", exitCode, signal, ...(await spec.run().done) });
  }
}

// What is wrong with the arguments, before anything runs.
const given: Record<string, unknown>[] = [];
for (const command of ["true", "", " \n\t", "\u00a0\ufeff", "\u0085"]) given.push({ command, description: "d" });
for (const description of ["", "  ", "\u2028"]) given.push({ command: "true", description });
for (const timeoutMs of [0, -0, -1, -1.5, 1e-7, -1e21, 0.5, 5]) given.push({ command: "true", description: "d", timeoutMs });
for (const sandbox_permissions of [undefined, "workspace-write", "nonsense"]) {
  for (const justification of [undefined, "", " \n", "why"]) {
    given.push({ command: "true", description: "d", sandbox_permissions, justification });
  }
}
given.push({ command: "", description: "", timeoutMs: -1 });
const validation = [];
for (const args of JSON.parse(JSON.stringify(given))) {
  const shell = { resolve: (request: any) => request, run: async () => { throw new Error("ran"); } };
  const { tool } = register(bashTool, shell);
  const error = await tool.execute(args, exec()).then(() => "", (error: any) => error.message);
  validation.push({ args, error });
}

// What is kept of a command's output, through the real process layer.
const subprocess = Object.assign(Object.create(LocalSubprocessRuntime.prototype), { live: new Set(), terminals: new Set(), internals: {} });
const piece = (letter: string, length: number, to = "") => `head -c ${length} /dev/zero | tr '\\0' ${letter}${to}`;
const scripts = [
  `printf hi`,
  `printf out; printf err >&2; exit 4`,
  `${piece("a", 10)}; ${piece("b", 10)}; ${piece("c", 10)}`,
  `${piece("a", 100)}; sleep 0.05; ${piece("b", 1)}`,
  `${piece("a", 99)}; sleep 0.05; ${piece("b", 1)}; sleep 0.05; ${piece("c", 1)}`,
  `${piece("a", 250, " >&2")}; ${piece("b", 30)}`,
  `${piece("a", 64000)}; printf z`,
  `${piece("a", 64000)}`,
  `${piece("q", 200000)}; ${piece("r", 3, " >&2")}`,
  `printf '\\377\\376ok\\200'`,
  `printf '漢字漢字漢字'`,
  `printf 'ab\\360\\237\\221\\215cd'; printf '\\342\\202' >&2`,
];
const limits = [[64000, 67108864], [100, 67108864], [8, 67108864], [8, 20], [100, 100], [100, 99], [7, 7]];
const collected = [];
for (const [index, command] of scripts.entries()) {
  for (const [maxOutputBytes, maxSpillBytes] of limits) {
    // The long scripts are recorded at the real limit only, to keep the file small.
    if (index >= 6 && index <= 8 && maxOutputBytes !== 64000 && !(index === 8 && maxOutputBytes === 100)) continue;
    const executor = Object.assign(Object.create(LocalBashExecutor.prototype), {
      source: () => ({ timeoutMs: 30000, maxTimeoutMs: 600000, maxOutputBytes, maxSpillBytes, graceMs: 3000 }),
      ctx: { subprocess },
    });
    const result = await executor.run(executor.resolve({ command, workdir: join(root, "project") }));
    const spills: Record<string, string> = {};
    for (const name of ["stdout", "stderr"] as const) {
      const path = result[name].spillPath;
      if (path === undefined) continue;
      spills[name] = readFileSync(path).toString("base64");
      result[name].spillPath = `<${name}>`;
    }
    const text = bash.output.render({}, { kind: "foreground", ...result })[0].text;
    collected.push({ command, maxOutputBytes, maxSpillBytes, text, spills });
  }
}

// The command lines and the environment.
const argv = {
  pwsh: Object.assign(Object.create(PwshLocalExecutor.prototype), { resolvedPwshPath: "PWSH" }).argv({ command: "Get-Item 'a b'; exit 2" }),
};
const parent = {
  PATH: "/bin", HOME: "/home/someone", TERM: "xterm", PAGER: "less", NO_COLOR: "0", GIT_PAGER: "delta", EMPTY: "",
  API_KEY: "1", api_key: "2", MONKEY: "3", PASSWORD_FILE: "4", Secret: "5", token: "6", TOKENIZER: "7", "ſECRET": "8",
  DSH_HOME: "9", dsh_session_id: "10", Dsh_X: "11", "dſh_y": "12", DSHX: "13", XDSH_: "14", NODE_OPTIONS: "15",
  UBUME_DSH_APPROVAL_POLICY: "ask", PASSWD: "16",
};
const shellEnv = { DSH_HOME: "/dsh", DSH_SESSION_ID: "s", DSH_SESSION_JSONL: "/dsh/s.jsonl", DSH_SHELL: "1" };
for (const key of Object.keys(process.env)) delete process.env[key];
Object.assign(process.env, parent);
const environment = [LocalBashExecutor, PwshLocalExecutor].map((executor) => {
  const instance = Object.assign(Object.create(executor.prototype), { source: () => ({ maxSpillBytes: 1, maxOutputBytes: 1, graceMs: 1 }) });
  const spec = instance.spawnSpec(...(executor === LocalBashExecutor ? [{ dshEnv: shellEnv }, [], 1] : [{ dshEnv: shellEnv }, 1, undefined, []]));
  return { parent, shellEnv, child: { ...scrubbedParentEnv(), ...spec.env } };
});

// The job tools, over a registry that only answers.
const registry = (job: any, extra: Record<string, unknown> = {}) => {
  const registered: Record<string, any> = {};
  const listeners: any[] = [];
  let section = "";
  jobTools.apply({
    jobs: {
      attachController: () => {},
      onJobDone: (listener: any) => listeners.push(listener),
      list: () => (job ? [job] : []),
      get: () => job,
      ...extra,
    },
    on: () => {},
    systemPrompt: { section: (s: any) => (section = s.text), getSectionOrder: () => 0 },
    tools: { register: (tool: any) => (registered[tool.name] = tool) },
  }, {});
  return { tools: registered, listeners, section };
};
const described = registry(undefined);
const jobSchemas = Object.values(described.tools).map((tool: any) => ({ name: tool.name, description: tool.description, parameters: tool.parameters }));

const labels = ["sleep 1", "a — b", "x".repeat(200), "漢字".repeat(70), "👍🏽".repeat(50), "line\nbreak", `${"y".repeat(100)}👍🏽${"z".repeat(30)}`];
const snapshot = (number = pick([1, 1, 3, 12])) => {
  const status = pick(["running", "stopping", "completed", "killed", "failed"]);
  const ended = status !== "running" && status !== "stopping";
  const detail = ended && random() < 0.7 ? pick(["exit code: 0", "signal: SIGTERM", "killed before exit", "漢".repeat(30)]) : undefined;
  const kind = pick(["bash", "pwsh", "subagent"]);
  return {
    id: `${kind}-${number}`,
    kind,
    label: pick(labels),
    status,
    ...(detail !== undefined ? { detail } : {}),
    startedAt: 1,
    reported: false,
  };
};
const limit = () => (random() < 0.7 ? Math.floor(random() * (random() < 0.5 ? 60 : 500)) + 1 : undefined);

const notices = Array.from({ length: 500 }, () => {
  const job = { ...snapshot(), ...(((bytes) => (bytes ? { outputLimitBytes: bytes } : {}))(limit())) };
  let message: any;
  registry(job).listeners[0](job, { status: "running", inject: (given: any) => (message = given) });
  return { job, text: message.content[0].text, summary: message.source.summary };
});

const rendered = [];
for (let index = 0; index < 500; index += 1) {
  const job = { ...snapshot(), ...(((bytes) => (bytes ? { outputLimitBytes: bytes } : {}))(limit())) };
  const text = pick(["", "a", "a\n", "tick 1\ntick 2\n", "漢字".repeat(40), "o".repeat(300), "[output truncated]", "👍🏽\n".repeat(20)]);
  const finished = job.status !== "running" && job.status !== "stopping";
  const { tools } = registry(job, {
    read: () => ({ text, snapshot: job }),
    kill: () => (finished ? "already-finished" : "requested"),
  });
  const name = pick(["job_output", "job_kill"]);
  const args = { job_id: job.id };
  const value = await tools[name].execute(args, exec());
  const content = tools[name].output.render(args, value);
  const final = tools[name].finalizeContent({ name, arguments: args }, { content, value, isError: false }) ?? content;
  rendered.push({ name, job, read: text, finished, text: final[0].text });
}

const lists = [];
for (let count = 0; count < 5; count += 1) {
  const numbers: Record<string, number> = {};
  const jobs = Array.from({ length: count }, () => {
    const job = snapshot();
    numbers[job.kind] = (numbers[job.kind] ?? 0) + 1;
    return { ...job, id: `${job.kind}-${numbers[job.kind]}` };
  });
  const { tools } = registry(undefined, { list: () => jobs });
  lists.push({ jobs, text: tools.job_list.output.render({}, await tools.job_list.execute({}, exec()))[0].text });
}

const empty = [];
for (const name of ["job_output", "job_kill"]) {
  empty.push(await registry(undefined).tools[name].execute({ job_id: "" }, exec()).catch((error: any) => error.message));
}

writeGolden("agent", "shell_tools.json", {
  shells, results, reads, outcomes, validation, collected, argv, environment,
  jobSchemas, jobsPrompt: described.section, notices, rendered, lists, empty,
});
process.exit(0);

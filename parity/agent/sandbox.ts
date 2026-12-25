/**
 * Records how the harness confines a shell command on each system, and how it reads the way a
 * confined command ended.
 */
import { load, rng, writeGolden } from "../lib.ts";

// Before the reference is loaded: the folder temporary files go to is part of a profile.
const temp = '/ubume-nowhere/te"mp\\dir';
process.env.TMPDIR = temp;

const packages = "node_modules/@deepseek-ai";
const { LocalSandboxProvider } = await load(`${packages}/dsh-sandbox-local/lib/index.js`);
const { SandboxBashExecutor } = await load(`${packages}/dsh-bash-sandbox/lib/index.js`);

/** A provider that has already chosen `runner`, without the services it normally needs. */
const provider = (runner: string) =>
  Object.assign(Object.create(LocalSandboxProvider.prototype), {
    internals: { landlockLauncher: "LAUNCHER" },
    selectedRunner: { runner, enforcement: "full" },
  });

const runners = {
  darwin: "seatbelt",
  bubblewrap: "bwrap",
  landlock: "landlock",
  windows: "windows-acl",
} as const;

// None of these folders exist, so no link in them is resolved.
const workspaces = [
  "/ubume-nowhere/work",
  "/ubume-nowhere/with space",
  '/ubume-nowhere/quote"d',
  "/ubume-nowhere/back\\slash",
  '/ubume-nowhere/\\"both\\\\"',
  "/ubume-nowhere/a) (allow file-write* (subpath \"/\")",
  "/ubume-nowhere/line\nbreak",
  "/ubume-nowhere/--bind",
  "--rw",
  "/ubume-nowhere/$HOME`id`",
  "/ubume-nowhere/漢字/👍🏽/e\u0301",
  temp,
  `/ubume-nowhere/${"long/".repeat(200)}end`,
];
const commands = [["bash", "-c", "true"], ["bash", "-c", "echo '--' \"$1\"\n"], ["--", "-p"]];

const profiles = Object.entries(runners).filter(([name]) => name !== "windows").flatMap(([name, runner]) =>
  ["read-only", "workspace-write"].flatMap((mode) =>
    workspaces.map((workspaceRoot, index) => {
      const command = commands[index % commands.length];
      const { argv } = provider(runner).confine(command, { mode, workspaceRoot });
      // `/tmp` is a link on macOS, where this may have been recorded.
      const portable = argv.map((part: string) => part.replaceAll('"/private/tmp"', '"/tmp"'));
      return { backend: name, mode, workspaceRoot, command, argv: portable };
    }),
  ),
);

const windows = await load(`${packages}/dsh-sandbox-windows-acl/lib/index.js`);
const { spawnInheritedJobProcess } = await load(`${packages}/dsh-win32-process/lib/index.js`);
const random = rng(20261223);
const pick = <T>(from: readonly T[]): T => from[Math.floor(random() * from.length)] as T;

const folders = ["C:\\Users\\Some One\\work", "c:\\", "\\\\server\\share\\漢字", "D:\\👍🏽", "", ...workspaces];
const identities = folders.map((folder) => ({
  folder,
  workspace: windows.workspaceWriteSid(folder),
  temp: windows.tempWriteSid(folder),
}));

/** The command line the reference would start, taken from a call that is made to fail. */
const commandLine = (command: string, args: string[]) => {
  let line = "";
  const api = new Proxy(
    {
      createProcessAsUserW: (_token: unknown, _name: unknown, text: string) => {
        line = text;
        return 0;
      },
      getLastError: () => 5,
    } as Record<string, unknown>,
    { get: (known, name: string) => known[name] ?? (() => 1) },
  );
  try {
    spawnInheritedJobProcess(api, { command, args, cwd: "C:\\", token: 1n });
  } catch {
    return line;
  }
  throw new Error("the reference started something");
};
const pieces = ["\\", "\\", '"', " ", "\t", "\n", "a", "b c", "漢", "\u00a0", "\ufeff", "\u0085", "\u2028", "%PATH%", "^", "'", "&"];
const word = () => Array.from({ length: Math.floor(random() * 7) }, () => pick(pieces)).join("");
const commandLines = Array.from({ length: 400 }, () => {
  const command = [`C:\\${word()}`, ...Array.from({ length: Math.floor(random() * 4) }, word)];
  return { command, line: commandLine(command[0] as string, command.slice(1)) };
});

const texts = [
  "",
  "bash: line 1: x: Operation not permitted",
  "OPERATION NOT PERMITTED",
  "bash: x: Read-only file system",
  "bash: x: Permission denied",
  "sandbox-exec: execvp() of 'bash' failed: No such file or directory",
  "sandbox-exec:",
  "bwrap: Can't find source path /x: No such file or directory",
  "BWRAP: loud",
  "landlock-run: partial enforcement (older Landlock ABI)",
  "LANDLOCK-RUN: partial enforcement (older Landlock ABI)",
  "landlock-run: partial enforcement (older Landlock ABI) and more",
  "landlock-run: exec failed: No such file or directory",
  "prefix landlock-run: usage error: missing",
  "windows-acl-run: missing --workspace",
  "Access is denied.",
  "Set-Content : Access to the path 'C:\\x' is denied.",
  "漢字 permission denied",
  "\u212Aelvin permission deni\u0130ed",
  "plain text",
];
const endings = [];
for (let index = 0; index < 800; index += 1) {
  const count = Math.floor(random() * 4);
  let stderr = "";
  for (let line = 0; line < count; line += 1) stderr += pick(texts) + pick(["\n", "\r\n", "\r", "", "\n\n"]);
  const exitCode = pick([0, 1, 1, 2, 65, 71, 125, 125, 125, 126, 127, 255, null]);
  const [name, runner] = pick(Object.entries(runners));
  // Its arguments need Windows; how a command ended is read without them.
  const chosen = provider(runner);
  if (name === "windows") chosen.runnerArgv = () => ["RUNNER"];
  const executor = Object.assign(Object.create(SandboxBashExecutor.prototype), {
    ctx: { sandbox: chosen },
    runArgv: async () => ({ exitCode, stderr: { text: stderr } }),
  });
  const mode = pick(["read-only", "workspace-write"]);
  const sandboxPolicy = { mode, workspaceRoot: "/ubume-nowhere/work" };
  const ending = await executor.run({ command: "true", workdir: "/", sandboxPolicy }).then(
    (result: any) => ({ denied: result.sandbox.denied }),
    (error: any) => ({ error: error.message, name: error.name, code: error.code }),
  );
  endings.push({ backend: name, mode, exitCode, stderr, ...ending });
}

writeGolden("agent", "sandbox.json", { temp, profiles, endings, identities, commandLines });

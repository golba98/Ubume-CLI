/**
 * Goldens for `core/version/packageManager.ts`: package-manager detection from launcher paths
 * (POSIX and Windows layouts, case and slash variants, hostile text), the update commands,
 * permission-error detection over command results, the permission guidance, and how
 * `runUpdateCommand` routes the command on each platform (with fake runners, so nothing runs).
 *
 * Detection without any launcher path is left out: the reference then reads `process.argv[1]`,
 * the script Bun runs, which the single Rust binary does not have.
 */
import { int, oracle, pick, rng, writeGolden } from "../lib.ts";

const pm = await import(oracle("src/core/version/packageManager.ts"));
const random = rng(26_120_8);

const HAND_PATHS = [
  "", "/usr/local/lib/node_modules/ubume/bin/ubume.js",
  "C:\\Users\\Example\\AppData\\Roaming\\npm\\node_modules\\ubume\\bin\\ubume.js",
  "/home/user/.local/share/pnpm/global/5/node_modules/ubume/bin/ubume.js",
  "C:\\Users\\Example\\AppData\\Local\\pnpm\\global\\5\\node_modules\\ubume\\bin\\ubume.js",
  "/home/user/.bun/install/global/node_modules/ubume/bin/ubume.js",
  "C:\\Users\\Example\\.bun\\install\\global\\node_modules\\ubume\\bin\\ubume.js",
  "/home/user/.config/yarn/global/node_modules/ubume/bin/ubume.js",
  "C:\\Users\\Example\\AppData\\Local\\Yarn\\config\\global\\node_modules\\ubume\\bin\\ubume.js",
  "/opt/homebrew/lib/node_modules/ubume/bin/ubume", "/usr/local/lib/node_modules/ubume/bin/ubume",
  "/Users/me/Library/pnpm/global/5/node_modules/ubume/bin/ubume", "/Users/me/.yarn/bin/ubume", "/usr/share/yarn/ubume",
  "/home/me/.config/yarn", "/home/me/yarn", "/home/me/myyarn/x", "/home/me/bun/install/global/x", "/home/me/.bun",
  "/home/me/.bun/", "/home/me/bun/install/global", "/HOME/ME/.BUN/BIN/UBUME", "C:/Users/Me/.Bun/x", "D:\\PNPM-store\\ubume",
  "\\\\server\\share\\.yarn\\ubume", "/home/me/.yarn", "/x/.YARN/y", "/x/Yarn/y", "/x/.config\\yarn/y", "pnpm",
  "/x/\u212Aelvin/.bun/y", "/x/\u0130nstall/.bun/y", "/x/.\u0412un/y", "/ΣΑΣ/.yarn/y", "/x/ｐｎｐｍ/y", "/x/p\u0000npm",
  "/x/.bun\\install", "relative/.bun/x", "./yarn/x", "/a b/.config/yarn/c", "/日本/pnpm/😀",
];
const SEGMENTS = ["usr", "local", "lib", "node_modules", "ubume", "bin", ".bun", "bun", "install", "global", "pnpm", "PNPM", ".yarn", "Yarn", ".config", "yarn", "npm", "AppData", "Roaming", "x"];
function randomPath(): string {
  const separator = pick(random, ["/", "\\"]);
  const prefix = pick(random, ["/", "C:\\", "C:/", "", "\\\\srv\\"]);
  return prefix + Array.from({ length: int(random, 1, 7) }, () => pick(random, SEGMENTS)).join(separator);
}
const paths = [...HAND_PATHS, ...Array.from({ length: 600 }, randomPath)];

const detection = paths.flatMap((path) => [
  { via: "env", path, pm: pm.detectGlobalPackageManager({ UBUME_LAUNCHER_SCRIPT: path }) },
  { via: "override", path, pm: pm.detectGlobalPackageManager({ UBUME_LAUNCHER_SCRIPT: "/x/.bun/y" }, path) },
]);

const MANAGERS = ["npm", "pnpm", "yarn", "bun"];
const commands = MANAGERS.map((name) => ({ pm: name, ...pm.getUpdateCommand(name), guidance: pm.formatPermissionGuidance(name) }));

const STDERRS = [
  "", "npm ERR! Error: EACCES: permission denied, access '/usr/local/lib/node_modules'", "npm ERR! network timeout", "eacces",
  "EPERM: operation not permitted", "Permission Denied", "PERMISSION DENIED", "permission  denied", "permissiondenied",
  "ſermission denied", "EACCESS", "xEPERMx", "\u212Aeacces", "perm\nission denied", "Error: E A C C E S",
];
const permission: unknown[] = [];
for (const stderr of STDERRS) {
  for (const exitCode of [0, 1, 243, null]) {
    for (const errorCode of [undefined, "EACCES", "EPERM", "ENOENT", "eacces"]) {
      const result: Record<string, unknown> = {
        status: exitCode === 0 ? "completed" : "failed",
        exitCode,
        signal: null,
        stdout: "EACCES on stdout",
        stderr,
        startedAt: 0,
        endedAt: 0,
        durationMs: 0,
        userMessage: "x",
      };
      if (errorCode !== undefined) result.errorCode = errorCode;
      permission.push({ exitCode, errorCode: errorCode ?? null, stderr, permission: pm.isPermissionError(result) });
    }
  }
}

/**
 * The reference now passes the whole process environment plus `NoDefaultCurrentDirectoryInExePath`
 * to the runner on Windows. The environment is the machine's, so the golden keeps only whether the
 * flag is set (`noDefaultCwd`), and whether the environment is passed at all.
 */
function scrub(options: Record<string, unknown>): Record<string, unknown> {
  const { env, ...rest } = options as { env?: Record<string, string> } & Record<string, unknown>;
  return { ...rest, noDefaultCwd: env?.NoDefaultCurrentDirectoryInExePath ?? null };
}

const routing: unknown[] = [];
for (const platform of ["linux", "darwin", "win32", "freebsd"]) {
  for (const name of MANAGERS) {
    for (const cwd of ["/work/project", "C:\\Work\\Project", ""]) {
      let call: unknown = null;
      const fake = { child: null, result: Promise.resolve(null), cancel: () => {} };
      pm.runUpdateCommand(name, {}, {
        platform,
        cwd,
        runCommandFn: (spec: Record<string, unknown>) => ((call = { kind: "argv", spec: scrub(spec) }), fake),
        runShellCommandFn: (command: string, options: Record<string, unknown>) => ((call = { kind: "shell", command, options: scrub(options) }), fake),
      });
      routing.push({ platform, pm: name, cwd, call });
    }
  }
}

writeGolden("core", "version_package_manager.json", { detection, commands, permission, routing });

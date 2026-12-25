/**
 * Goldens for where the app keeps things: `config/settings.ts` path functions,
 * `core/workspace/workspaceRoot.ts` and `core/workspace/appData.ts`.
 *
 * Run without arguments. The script runs itself once per host kind, because the reference
 * reads the platform, environment and working directory from process globals:
 *  - `posix`: the real path module, with the platform reported as macOS or Linux per case;
 *  - `win32`: `node:path` replaced by its Windows flavor and the working directory pinned to
 *    `C:\work\proj`, which is what the reference sees in a Windows process.
 * The legacy-data import is replaced by a no-op so nothing is copied or created.
 */
import { mock } from "bun:test";
import * as realPath from "node:path";
import { int, oracle, pick, rng, writeGolden } from "../lib.ts";

const mode = process.argv[2];

if (!mode) {
  const out: Record<string, unknown> = {};
  for (const kind of ["posix", "win32"]) {
    const child = Bun.spawnSync(["bun", import.meta.path, kind], { stdout: "pipe", stderr: "inherit" });
    if (child.exitCode !== 0) throw new Error(`${kind} run failed`);
    out[kind] = JSON.parse(child.stdout.toString());
  }
  writeGolden("core", "paths.json", out);
  process.exit(0);
}

// Resolved now: once the Windows path rules are installed, joining would mangle them.
const SETTINGS = oracle("src/config/settings.ts");
const WORKSPACE_ROOT = oracle("src/core/workspace/workspaceRoot.ts");
const APP_DATA = oracle("src/core/workspace/appData.ts");
const LEGACY_IMPORT = oracle("src/core/workspace/legacyDataMigration.ts");

const windows = mode === "win32";
const WINDOWS_CWD = "C:\\work\\proj";
if (windows) {
  const win = realPath.win32;
  const drives = Array.from({ length: 26 }, (_, index) => `${String.fromCharCode(65 + index)}:\\`);
  const resolve = (...parts: string[]) => win.resolve(...drives, WINDOWS_CWD, ...parts);
  const shim = { ...win, resolve, win32: win, posix: realPath.posix };
  const module = { ...shim, default: shim };
  mock.module("node:path", () => module);
  mock.module("path", () => module);
  process.cwd = () => WINDOWS_CWD;
} else {
  process.chdir("/usr/bin");
}
mock.module(LEGACY_IMPORT, () => ({ importLegacyData: () => false }));

const settings = await import(SETTINGS);
const workspaceRoot = await import(WORKSPACE_ROOT);
const appData = await import(APP_DATA);

const random = rng(windows ? 20261208 : 8122026);
const KEYS = ["HOME", "USERPROFILE", "CODEX_HOME", "UBUME_DATA_DIR", "CODEXA_DATA_DIR", "LOCALAPPDATA", "APPDATA", "XDG_DATA_HOME", "CODEXA_PLAN_DIR", "UBUME_PLAN_DIR"];
const homes = windows
  ? ["C:\\Users\\parity", "C:\\Users\\parity user", "D:\\home", "\\\\server\\share\\parity", "C:/Users/parity", "", "C:\\Users\\parity\\"]
  : ["/parity-home/user", "/Users/parity user", "/parity-root", "", "/parity-home/user/", "C:\\Users\\parity", "relative-home"];
const dirs = windows
  ? ["C:\\parity-data", "  D:\\parity data\\x  ", "", "   ", "relative\\dir", "\\\\server\\share\\data", "C:/parity/forward", "/posix/style"]
  : ["/parity-data", "  /parity data/x  ", "", "   ", "relative/dir", "/parity-data/", "C:\\parity\\win", "\\\\server\\share\\data"];

const fragments = ["a", "b c", "proj", "é", "日本", "..", ".", "x.y", "ubume", "A"];
function randomPath(): string {
  const roots = windows
    ? ["", "", "C:\\", "c:/", "D:", "\\\\server\\share\\", "\\", "/", "\\\\", "C:"]
    : ["", "", "/", "//", "/parity-home/user/", "C:\\", "c:/", "\\\\server\\share\\", "~/"];
  const separators = windows ? ["\\", "\\", "/", "\\\\"] : ["/", "/", "//", "\\"];
  let text = pick(random, roots);
  const count = int(random, 0, 4);
  for (let index = 0; index < count; index += 1) {
    text += pick(random, fragments);
    if (index + 1 < count || random() < 0.4) text += pick(random, separators);
  }
  const roll = random();
  if (roll < 0.08) text = ` ${text}  `;
  else if (roll < 0.11) text = `${text}\n`;
  else if (roll < 0.13) text = `a\r${text}`;
  else if (roll < 0.15) text = `${text}\0x`;
  else if (roll < 0.18) text = `\t${text}\u00a0`;
  return text;
}

const fixedRoots = windows
  ? ["", " ", "C:\\", "C:", "C:\\Users\\parity", "C:\\Users\\parity\\", "C:\\Users\\parity\\code\\proj", "C:\\Users\\parity user\\x", "\\\\server\\share", "\\\\server\\share\\", "\\\\server\\share\\parity\\deep", "D:\\home\\a\\\\", "C:/Users/parity/code", "\\", "/", "proj", "proj\\", ".", "..", "C:\\Users\\parityX"]
  : ["", " ", "/", "//", "/parity-home/user", "/parity-home/user/", "/parity-home/user/code/proj", "/Users/parity user/x", "/parity-home/userX", "/parity-root/a//", "C:\\", "C:\\Users\\parity\\code", "C:\\Users\\parity", "\\\\server\\share\\x\\", "proj", "proj/", ".", "..", "relative-home/x", "/parity-home/user\\x"];
const configured = ["attachments", "", "  ", ".ubume/attachments", ".codexa/files", ".ubume", ".codexa/", ".ubumex", "..", "../..", "../../x", "..\\..\\x", "a/../../b", "a\\b", " files ", "./x", "x/./y/", "/abs/dir", "C:\\abs\\dir", "\\\\server\\share\\a", "\\rooted", "..x", ".../y", "é/日本"];

const MODES = ["dir", "name", "simple"];
const cases = [];
for (let index = 0; index < 220; index += 1) {
  const platform = windows ? "win32" : index % 2 === 0 ? "darwin" : "linux";
  Object.defineProperty(process, "platform", { value: platform, configurable: true });
  const env: Record<string, string> = {};
  for (const key of KEYS) delete process.env[key];
  // A home is always named, so the machine's own home directory never leaks in.
  const homeKey = random() < 0.5 ? "HOME" : "USERPROFILE";
  env[homeKey] = pick(random, homes);
  if (random() < 0.25) env[homeKey === "HOME" ? "USERPROFILE" : "HOME"] = pick(random, homes);
  for (const key of KEYS.slice(2)) if (random() < 0.3) env[key] = pick(random, dirs);
  Object.assign(process.env, env);

  const roots = [pick(random, fixedRoots), pick(random, fixedRoots), randomPath(), randomPath(), randomPath()];
  if (env[homeKey]) roots.push(env[homeKey], `${env[homeKey]}/sub dir`, `${env[homeKey]}\\sub`, `  ${env[homeKey]}  `);
  cases.push({
    platform,
    env,
    cwd: process.cwd(),
    home: settings.getHomeDir(),
    codexHome: settings.getCodexHome(),
    configFile: settings.getCodexConfigFile(),
    trustFile: settings.getUbumeTrustStoreFile(),
    legacyTrustFile: settings.getLegacyCodexaTrustStoreFile(),
    settingsFile: settings.getSettingsFile(),
    legacySettingsFile: settings.getLegacySettingsFile(),
    dataDir: appData.resolveUbumeDataDir(),
    legacyDataDir: appData.resolveLegacyCodexaDataDir(),
    debugLog: appData.resolveUbumeDebugLogPath(),
    roots: roots.map((root) => ({
      root,
      normalized: workspaceRoot.normalizeWorkspaceRoot(root),
      key: appData.workspaceStorageKey(root),
      workspaceDir: appData.resolveUbumeWorkspaceDataDir(root),
      workspaceDirReadOnly: appData.resolveUbumeWorkspaceDataDir(root, { readOnly: true }),
      chatDir: appData.resolveUbumeChatWorkspaceDir(root),
      conversationDir: appData.resolveUbumeConversationDir(root),
      legacyConversationDir: appData.resolveLegacyConversationDir(root),
      display: MODES.map((displayMode) => settings.formatWorkspaceDisplayPath(root, displayMode)),
      title: MODES.map((titleMode) => settings.formatTerminalTitlePath(root, titleMode)),
      branding: settings.formatWorkspaceBrandingPath(root),
      attachments: [pick(random, configured), pick(random, configured), pick(random, configured)].map((dir) => ({
        configured: dir,
        dir: appData.resolveUbumeAttachmentDir(root, dir),
      })),
    })),
  });
}
process.stdout.write(JSON.stringify({ cases }));

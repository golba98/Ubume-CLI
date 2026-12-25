/**
 * Records where the reference's Playwright registry puts Chromium, what it downloads and how it
 * names the host, for every platform and environment `ubume browser install` supports.
 *
 * The registry reads the host and the environment when it is loaded, so each case runs in its
 * own process, with the operating system it asks about replaced by the case's answers. Nothing
 * is downloaded and no folder is read or written.
 */
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { runtimeInfo, oracle, writeGolden } from "../lib.ts";

const CORE = oracle("node_modules/playwright-core");

const CHILD = `
const spec = JSON.parse(process.env.PARITY_CASE);
for (const key of Object.keys(process.env)) delete process.env[key];
Object.assign(process.env, spec.env);
const os = require("os");
const fs = require("fs");
const path = require("path");
Object.defineProperty(process, "platform", { value: spec.platform });
if (spec.platform === "win32") Object.assign(path, path.win32);
os.platform = () => spec.platform;
os.release = () => spec.release;
os.arch = () => spec.arch;
os.cpus = () => [{ model: spec.cpu }];
os.homedir = () => spec.home;
const read = fs.readFileSync;
fs.readFileSync = (file, ...rest) => {
  if (file !== "/etc/os-release") return read(file, ...rest);
  if (spec.osRelease === null) throw new Error("ENOENT");
  return spec.osRelease;
};
const core = require(spec.core + "/lib/coreBundle.js");
const registry = core.registry.registry;
const chromium = registry.findExecutable("chromium");
process.stdout.write(JSON.stringify({
  hostPlatform: core.utils.hostPlatform,
  official: core.utils.isOfficiallySupportedPlatform,
  title: registry.calculateDownloadTitle(chromium),
  directory: chromium.directory,
  executable: chromium.executablePath() ?? null,
  urls: chromium.downloadURLs,
}));
`;

interface Case {
  platform: "darwin" | "linux" | "win32";
  release: string;
  arch: string;
  cpu: string;
  home: string;
  osRelease: string | null;
  env: Record<string, string>;
}

const mac: Case = { platform: "darwin", release: "25.2.0", arch: "arm64", cpu: "Apple M3", home: "/Users/u", osRelease: null, env: {} };
const linux: Case = { platform: "linux", release: "6.8.0", arch: "x64", cpu: "x", home: "/home/u", osRelease: 'ID=ubuntu\nVERSION_ID="24.04"\n', env: {} };
const win: Case = { platform: "win32", release: "10.0.26100", arch: "x64", cpu: "x", home: "C:\\Users\\u", osRelease: null, env: {} };

const cases: Case[] = [];

// Host detection.
for (const release of ["16.0.0", "17.7.0", "18.2.0", "19.6.0", "20.1.0", "21.0.0", "22.3.0", "23.0.0", "24.6.0", "25.2.0", "26.0.0", "27.2.0", "30.0.0"]) {
  cases.push({ ...mac, release }, { ...mac, release, arch: "x64", cpu: "Intel Core i9" });
}
const distros: [string, string][] = [
  ["ubuntu", "18.04"], ["ubuntu", "20.04"], ["ubuntu", "21.10"], ["ubuntu", "22.04"], ["ubuntu", "23.10"], ["ubuntu", "24.04"],
  ["ubuntu", "25.10"], ["ubuntu", "26.04"], ["ubuntu", "28.04"], ["pop", "22.04"], ["neon", "24.04"], ["tuxedo", "22.04"],
  ["linuxmint", "20.3"], ["linuxmint", "21"], ["linuxmint", "22.1"], ["debian", "11"], ["debian", "12"], ["debian", "13"],
  ["debian", ""], ["debian", "14"], ["raspbian", "12"], ["raspbian", "11"], ["fedora", "42"], ["arch", ""],
];
for (const [id, version] of distros) {
  for (const arch of ["x64", "arm64"]) {
    cases.push({ ...linux, arch, osRelease: `NAME="X"\nID=${id}\nVERSION_ID="${version}"\n` });
  }
}
cases.push(
  { ...linux, arch: "ia32" },
  { ...linux, osRelease: null },
  { ...linux, osRelease: "" },
  { ...linux, osRelease: "garbage\n=x\nID = ubuntu\nID=debian\nVERSION_ID=12" },
  { ...linux, osRelease: 'ID="ubuntu"\r\nVERSION_ID="22.04"\r\n' },
  win,
  { ...win, arch: "arm64" },
);

// Every platform name, given outright.
const names = ["<unknown>", "win64", "ubuntu28.04-x64", "nonsense"];
for (const v of ["18.04", "20.04", "22.04", "24.04", "26.04"]) names.push(`ubuntu${v}-x64`, `ubuntu${v}-arm64`);
for (const v of ["11", "12", "13"]) names.push(`debian${v}-x64`, `debian${v}-arm64`);
for (const v of ["10.13", "10.14", "10.15"]) names.push(`mac${v}`);
for (const v of ["11", "12", "13", "14", "15", "26"]) names.push(`mac${v}`, `mac${v}-arm64`);
for (const name of names) cases.push({ ...mac, env: { PLAYWRIGHT_HOST_PLATFORM_OVERRIDE: name } });

// The environment.
const environments: Record<string, string>[] = [
  {},
  { PLAYWRIGHT_BROWSERS_PATH: "0" },
  { PLAYWRIGHT_BROWSERS_PATH: "" },
  { PLAYWRIGHT_BROWSERS_PATH: "/opt/browsers" },
  { PLAYWRIGHT_BROWSERS_PATH: "relative/dir", INIT_CWD: "/work/project" },
  { PLAYWRIGHT_BROWSERS_PATH: "../up", INIT_CWD: "/work/project" },
  { npm_config_playwright_browsers_path: "/from/npm" },
  { npm_package_config_playwright_browsers_path: "/from/package" },
  { PLAYWRIGHT_BROWSERS_PATH: "", npm_config_playwright_browsers_path: "/from/npm" },
  { PLAYWRIGHT_DOWNLOAD_HOST: "http://mirror.invalid" },
  { PLAYWRIGHT_CHROMIUM_DOWNLOAD_HOST: "https://chromium.invalid/base/" },
  { PLAYWRIGHT_DOWNLOAD_HOST: "http://mirror.invalid", PLAYWRIGHT_CHROMIUM_DOWNLOAD_HOST: "https://chromium.invalid" },
  { PLAYWRIGHT_DOWNLOAD_HOST: "http://mirror.invalid", PLAYWRIGHT_CHROMIUM_DOWNLOAD_HOST: "" },
  { PLAYWRIGHT_DOWNLOAD_HOST: "" },
  { npm_config_playwright_download_host: "http://npm.invalid" },
  { npm_package_config_playwright_chromium_download_host: "http://package.invalid" },
  { XDG_CACHE_HOME: "/xdg/cache" },
  { XDG_CACHE_HOME: "" },
  { LOCALAPPDATA: "D:\\Local" },
  { LOCALAPPDATA: "" },
];
for (const base of [mac, linux, win]) {
  for (const env of environments) cases.push({ ...base, env });
}
cases.push({ ...win, env: { PLAYWRIGHT_BROWSERS_PATH: "E:\\browsers" } });

const records = cases.map((spec) => {
  const run = spawnSync(process.execPath, ["-e", CHILD], {
    env: { PARITY_CASE: JSON.stringify({ ...spec, core: CORE }) },
    encoding: "utf8",
  });
  if (run.status !== 0) throw new Error(`${JSON.stringify(spec)}\n${run.stderr}`);
  const answer = JSON.parse(run.stdout);
  // The one machine path that can appear: the folder of the reference's own package.
  for (const key of ["directory", "executable"]) {
    if (typeof answer[key] === "string") {
      answer[key] = answer[key].replaceAll(CORE, "<core>").replaceAll(CORE.replaceAll("/", "\\"), "<core>");
    }
  }
  return { ...spec, ...answer };
});

// What is written while downloading: the colour of the address, the lines of a download that is
// not on a terminal, and the frames of the bar on one.
const colorEnvironments: Record<string, string>[] = [
  {}, { TERM: "xterm-256color" }, { TERM: "dumb" }, { TERM: "vt220" }, { TERM: "SCREEN" }, { TERM: "foo-256" }, { TERM: "linux" },
  { COLORTERM: "" }, { TERM: "xterm", FORCE_COLOR: "0" }, { FORCE_COLOR: "" }, { FORCE_COLOR: "1" }, { FORCE_COLOR: "false" },
  { FORCE_COLOR: "00" }, { FORCE_COLOR: " 0x" }, { CI: "1", TERM: "xterm" }, { CI: "1", FORCE_COLOR: "1" }, { CI: "1", TRAVIS: "1" },
  { CI: "1", CI_NAME: "codeship" }, { TEAMCITY_VERSION: "9.1.2", TERM: "xterm" }, { TEAMCITY_VERSION: "9.0.1" },
  { TEAMCITY_VERSION: "2023.1", TERM: "dumb" }, { TEAMCITY_VERSION: "8.1", TERM: "xterm" }, { TERM_PROGRAM: "iTerm.app" },
  { TERM_PROGRAM: "Apple_Terminal" }, { TERM_PROGRAM: "other" }, { TERM_PROGRAM: "Hyper", TERM: "dumb" },
];
const COLOR_CHILD = `
const spec = JSON.parse(process.env.PARITY_CASE);
for (const key of Object.keys(process.env)) delete process.env[key];
Object.assign(process.env, spec.env);
Object.defineProperty(process, "platform", { value: spec.platform });
const colors = require(spec.core + "/lib/utilsBundle.js").colors;
process.stdout.write(JSON.stringify(colors.dim("x") !== "x"));
`;
const colors = (["darwin", "linux", "win32"] as const).flatMap((platform) =>
  colorEnvironments.map((env) => {
    const run = spawnSync(process.execPath, ["-e", COLOR_CHILD], {
      env: { PARITY_CASE: JSON.stringify({ platform, env, core: CORE }) },
      encoding: "utf8",
    });
    if (run.status !== 0) throw new Error(run.stderr);
    return { platform, env, enabled: JSON.parse(run.stdout) as boolean };
  }),
);

// The reference's own two functions, taken from its bundle: they are not exported.
const bundle = readFileSync(`${CORE}/lib/coreBundle.js`, "utf8");
const source = (name: string) => {
  const match = bundle.match(new RegExp(`\\nfunction ${name}\\([\\s\\S]*?\\n}\\n`));
  if (!match) throw new Error(`no ${name} in the bundle`);
  return match[0];
};
const basic = new Function("console", `${source("getBasicDownloadProgress")}${source("toMegabytes")}return getBasicDownloadProgress();`);

const MiB = 1024 * 1024;
const downloads: [number, number[]][] = [
  [1, [1]],
  [1000, [1, 99, 100, 101, 550, 999, 1000]],
  [190 * MiB + 12345, [65536, MiB, 19 * MiB + 1300, 95 * MiB, 190 * MiB + 12345]],
  [52_428_800, [52_428_800]],
  [3 * MiB, [MiB, MiB, 2 * MiB, 3 * MiB]],
];
const rows = downloads.map(([total, done]) => {
  const lines: string[] = [];
  const report = basic({ log: (line: string) => lines.push(line) });
  const steps = done.map((bytes) => {
    const before = lines.length;
    report(bytes, total);
    return { done: bytes, line: lines[before] ?? null };
  });
  return { total, steps };
});

const ProgressBar = createRequire(import.meta.url)(`${CORE}/lib/utilsBundle.js`).progress;
const RealDate = Date;
const frames = downloads.flatMap(([total, done]) =>
  [undefined, 200, 80, 40, 30, 20].flatMap((columns) =>
    ["darwin", "win32"].map((platform) => {
      let now = 1000;
      // biome-ignore lint/suspicious/noGlobalAssign: the bar reads the time through `Date`.
      globalThis.Date = class extends RealDate {
        constructor() {
          super(now);
        }
        static now() {
          return now;
        }
      } as DateConstructor;
      const platformBefore = process.platform;
      Object.defineProperty(process, "platform", { value: platform });
      let written = "";
      const stream = {
        isTTY: columns !== undefined,
        columns,
        write: (text: string) => void (written += text),
        cursorTo: (column: number) => void (written += `\x1b[${column + 1}G`),
        clearLine: (direction: number) => void (written += direction === 1 ? "\x1b[0K" : "\x1b[2K"),
      };
      const mb = `${Math.round((total / MiB) * 10) / 10} MiB`;
      const bar = new ProgressBar(`${mb} [:bar] :percent :etas`, { complete: "=", incomplete: " ", width: 20, total, stream });
      let last = 0;
      const steps = done.map((bytes, index) => {
        now += [0, 7, 1500, 3, 20_000, 1, 1][index % 7] as number;
        const before = written.length;
        const delta = bytes - last;
        last = bytes;
        bar.tick(delta);
        return { delta, now, written: written.slice(before) };
      });
      globalThis.Date = RealDate;
      Object.defineProperty(process, "platform", { value: platformBefore });
      return { total, columns: columns ?? null, platform, steps };
    }),
  ),
);

writeGolden("core", "browser_install.json", { runtime: runtimeInfo(), cases: records, colors, rows, frames });

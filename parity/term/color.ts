/**
 * Goldens for `ubume_term::color`: the two color-depth detectors the reference uses, and the
 * SGR encoding of theme colors at each depth.
 *
 * - Transcript rows: `measuredColorDepth`, built on the runtime's `getColorDepth(env)`.
 * - Text drawn by Ink: chalk's level, from its vendored supports-color.
 */
import tty from "node:tty";
import { int, load, oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const { measuredColorDepth, measuredRowsToAnsi } = await load("src/ui/timeline/measuredAnsi.ts");
const streamDepth = (env: Record<string, string>) => tty.WriteStream.prototype.getColorDepth.call({}, env) as number;

type Env = Record<string, string>;
type Random = () => number;

const choices: Record<string, readonly string[]> = {
  FORCE_COLOR: ["", "0", "1", "2", "3", "true", "false", "4", "yes"],
  NO_COLOR: ["", "1", "0"],
  NODE_DISABLE_COLORS: ["", "1"],
  TERM: [
    "dumb", "xterm", "xterm-256color", "xterm-kitty", "xterm-ghostty", "wezterm", "screen", "screen-256color",
    "tmux-256color", "linux", "vt100", "vt220", "ansi", "cygwin", "rxvt", "rxvt-unicode-256color",
    "rxvt-unicode-24bit", "alacritty", "foot", "konsole", "putty", "mosh", "st", "terminator", "XTERM-256COLOR",
    "xterm-direct", "con80x25", "eterm", "gnome", "unknown", "", "xterm-color", "st-256color", "foot-direct",
  ],
  COLORTERM: ["truecolor", "24bit", "yes", "1", "", "TRUECOLOR"],
  TERM_PROGRAM: ["iTerm.app", "Apple_Terminal", "HyperTerm", "MacTerm", "vscode", "WezTerm", "ghostty", "kitty"],
  TERM_PROGRAM_VERSION: ["3.5.0", "2.9.1", "0.1", "455", "", "3"],
  TMUX: ["/tmp/tmux-501/default,123,0", ""],
  CI: ["true", "1", ""],
  GITHUB_ACTIONS: ["true"],
  GITEA_ACTIONS: ["true"],
  CIRCLECI: ["true"],
  TRAVIS: ["true"],
  APPVEYOR: ["True"],
  GITLAB_CI: ["true"],
  BUILDKITE: ["true"],
  DRONE: ["true"],
  CI_NAME: ["codeship", "other"],
  TEAMCITY_VERSION: ["9.1.0", "9.0.5", "2023.11", "8.1", "10.0"],
  TF_BUILD: ["True"],
  AGENT_NAME: ["agent"],
  WT_SESSION: ["abc"],
};
const names = Object.keys(choices);

const envs: Env[] = [{}];
// Every single variable on its own, then pairs with TERM, then random mixes.
for (const name of names) for (const value of choices[name] ?? []) envs.push({ [name]: value });
for (const term of choices.TERM ?? [])
  for (const name of ["COLORTERM", "TERM_PROGRAM", "FORCE_COLOR", "NO_COLOR", "TMUX", "CI"])
    for (const value of choices[name] ?? []) envs.push({ TERM: term, [name]: value });
{
  const random: Random = rng(0x55b0_0e31);
  for (let n = 0; n < 2500; n += 1) {
    const env: Env = {};
    for (let k = int(random, 1, 5); k > 0; k -= 1) {
      const name = pick(random, names);
      env[name] = pick(random, choices[name] ?? [""]);
    }
    envs.push(env);
  }
}

// chalk reads `process.env` and `process.argv` when its module is evaluated, and keeps a sticky
// module-level flag. A fresh module instance per case reproduces what one process start sees.
const supportsColorPath = oracle("node_modules/chalk/source/vendor/supports-color/index.js");
const baseEnv = { ...process.env };
const baseArgv = [...process.argv];
async function chalkLevel(env: Env, argv: string[], isTTY: boolean, serial: number): Promise<number> {
  for (const key of Object.keys(process.env)) delete process.env[key];
  Object.assign(process.env, env);
  process.argv.splice(2, process.argv.length, ...argv);
  try {
    const module = await import(`${supportsColorPath}?case=${serial}`);
    const support = module.createSupportsColor({ isTTY });
    return support ? support.level : 0;
  } finally {
    for (const key of Object.keys(process.env)) delete process.env[key];
    Object.assign(process.env, baseEnv);
    process.argv.splice(0, process.argv.length, ...baseArgv);
  }
}

const argvChoices: string[][] = [
  [], [], [], [], ["--no-color"], ["--color"], ["--color=256"], ["--color=16m"], ["--color=never"],
  ["--color=always"], ["--", "--no-color"], ["exec", "--color=truecolor"], ["--colors"], ["--color=full"],
];

const cases: unknown[] = [];
{
  const random: Random = rng(0x55b0_0e32);
  let serial = 0;
  for (const env of envs) {
    const isTTY = random() < 0.85;
    const argv = pick(random, argvChoices);
    serial += 1;
    cases.push({
      env,
      isTTY,
      argv,
      stream: streamDepth(env),
      measured: measuredColorDepth({ isTTY, getColorDepth: streamDepth }, env),
      // The fallback branch, taken when the stream has no `getColorDepth`.
      measuredFallback: measuredColorDepth({ isTTY }, env),
      chalk: await chalkLevel(env, argv, isTTY, serial),
    });
  }
}
// Guard against the fresh-module trick silently not working: FORCE_COLOR must not stick.
if ((await chalkLevel({ FORCE_COLOR: "3" }, [], true, 900001)) !== 3) throw new Error("chalk probe is broken");
if ((await chalkLevel({}, [], true, 900002)) !== 0) throw new Error("chalk module state leaked between cases");

// Encoding of colors at each depth, through the reference's own row serializer.
const colors: string[] = ["#000000", "#ffffff", "#808080", "#080808", "#070707", "#f8f8f8", "#f9f9f9", "#7dcfff"];
{
  const random: Random = rng(0x55b0_0e33);
  for (let n = 0; n < 600; n += 1) {
    const grey = random() < 0.2;
    const r = int(random, 0, 255);
    const channel = (value: number) => value.toString(16).padStart(2, "0");
    colors.push(grey ? `#${channel(r)}${channel(r)}${channel(r)}` : `#${channel(r)}${channel(int(random, 0, 255))}${channel(int(random, 0, 255))}`);
  }
}
// The serializer resolves tones through the theme: "text" reads `theme.text`. A theme whose
// `text` token is the test color drives it with arbitrary colors.
const themeWith = (color: string) => ({ text: color });

writeGolden("term", "color.json", {
  runtime: runtimeInfo(),
  platform: process.platform,
  cases,
  encodings: colors.map((color) => {
    const theme = themeWith(color);
    const fg = { spans: [{ text: "x", tone: "text" }] };
    const bg = {
      spans: [{ text: "x", backgroundTone: "text", bold: true, italic: true, underline: true, strikethrough: true }],
    };
    return {
      color,
      fg: [24, 8, 4].map((depth) => measuredRowsToAnsi([fg], theme, depth)),
      bg: [24, 8, 4].map((depth) => measuredRowsToAnsi([bg], theme, depth)),
    };
  }),
});

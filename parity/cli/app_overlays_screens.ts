/**
 * Renders the reference App in-process and records the overlay frame of each screen at three
 * sizes: what `golden/cli/app_overlays_screens.json` holds. Rust draws the same screens in
 * `tests/app_overlays_screens.rs` and compares them cell by cell.
 */
import { writeFileSync } from "node:fs";
import { EventEmitter } from "node:events";
import { PassThrough } from "node:stream";
import { join } from "node:path";
import { isolate, oracle, writeGolden } from "../lib.ts";

const root = isolate();
process.chdir(join(root, "project"));
process.env.UBUME_CHANNEL = "local-dev";
process.env.FORCE_COLOR = "3";
writeFileSync(
  join(root, "home", ".ubume-settings.json"),
  '{"ui":{"theme":"custom","customTheme":{"accent":"#112233"}}}',
);

const React = (await import(oracle("node_modules/react/index.js"))).default;
const { render } = await import(oracle("node_modules/ink/build/index.js"));
const { App } = await import(oracle("src/app/App.tsx"));
const { parseLaunchArgs } = await import(oracle("src/config/launchArgs.ts"));

const sleep = (ms: number) => new Promise((done) => setTimeout(done, ms));
const ENTER = "\r";
const DOWN = "\x1b[B";

/** The scenarios: a command that opens a screen, then keys. */
const SCENARIOS: { name: string; open: string; keys: string[] }[] = [
  { name: "permissions-panel", open: "/permissions", keys: [] },
  { name: "permissions-approval-picker", open: "/permissions", keys: [ENTER] },
  { name: "permissions-sandbox-picker", open: "/permissions", keys: [DOWN, ENTER] },
  { name: "permissions-network-picker", open: "/permissions", keys: [DOWN, DOWN, ENTER] },
  {
    name: "permissions-add-writable-root",
    open: "/permissions",
    keys: [DOWN, DOWN, DOWN, DOWN, ENTER],
  },
  { name: "theme-picker", open: "/themes", keys: [] },
  { name: "startup-logo-picker", open: "/preferences", keys: [ENTER] },
  { name: "startup-animation-picker", open: "/preferences", keys: [DOWN, ENTER] },
  { name: "startup-header-picker", open: "/preferences", keys: [DOWN, DOWN, DOWN, DOWN, ENTER] },
];
const SIZES: [number, number][] = [
  [100, 30],
  [80, 24],
  [60, 20],
];

async function frame(open: string, keys: string[], columns: number, rows: number) {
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
  const instance = render(React.createElement(App, { launchArgs }), {
    stdin,
    stdout,
    stderr: stdout,
    debug: false,
    patchConsole: false,
    exitOnCtrlC: false,
  });
  await sleep(600);
  stdin.write(open);
  await sleep(300);
  stdin.write(ENTER);
  await sleep(500);
  for (const key of keys) {
    stdin.write(key);
    await sleep(300);
  }
  await sleep(300);
  const last = writes.join("");
  instance.unmount();
  await sleep(100);
  return last;
}

const frames: { name: string; columns: number; rows: number; ansi: string }[] = [];
for (const scenario of SCENARIOS) {
  for (const [columns, rows] of SIZES) {
    const ansi = await frame(scenario.open, scenario.keys, columns, rows);
    frames.push({ name: scenario.name, columns, rows, ansi });
  }
}
writeGolden("cli", "app_overlays_screens.json", { frames });
process.exit(0);

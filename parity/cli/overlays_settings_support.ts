/**
 * Shared harness of the settings overlay parity scripts: the reference's real `App` rendered
 * in-process on a fake terminal, driven with typed keys, in a home laid out like the Rust tests'.
 */
import { mkdirSync, mkdtempSync, realpathSync, writeFileSync } from "node:fs";
import { EventEmitter } from "node:events";
import { PassThrough } from "node:stream";
import { join } from "node:path";
import { isolate, oracle } from "../lib.ts";

export const ENTER = "\r";
export const DOWN = "\x1b[B";
export const UP = "\x1b[A";
export const LEFT = "\x1b[D";
export const RIGHT = "\x1b[C";
export const END = "\x1b[F";
export const ESC = "\x1b";
export const sleep = (ms: number) => new Promise((done) => setTimeout(done, ms));

/** Sets up the isolated home. The workspace is a folder inside the home, so its path reads `~/work`. */
export async function setup() {
  const root = isolate();
  const work = join(root, "home", "work");
  mkdirSync(work, { recursive: true });
  process.chdir(work);
  process.env.UBUME_CHANNEL = "local-dev";
  process.env.FORCE_COLOR = "3";
  const React = (await import(oracle("node_modules/react/index.js"))).default;
  const { render } = await import(oracle("node_modules/ink/build/index.js"));
  const { App } = await import(oracle("src/app/App.tsx"));
  const { parseLaunchArgs } = await import(oracle("src/config/launchArgs.ts"));
  const workspaceConfig = await import(oracle("src/core/providerLauncher/workspaceConfig.ts"));
  return { root, work, React, render, App, parseLaunchArgs, workspaceConfig };
}

export type Harness = Awaited<ReturnType<typeof setup>>;

/** The settings file every scenario starts from: the application saves its changes there. */
export function resetSettings(h: Harness) {
  writeFileSync(
    join(h.root, "home", ".ubume-settings.json"),
    '{"ui":{"theme":"custom","customTheme":{"accent":"#112233"}}}',
  );
}

/** Writes the saved provider choices for the workspace. */
export function writeProviders(h: Harness, config: unknown | null) {
  const file = h.workspaceConfig.getProviderWorkspaceConfigFile(h.work);
  mkdirSync(join(file, ".."), { recursive: true });
  writeFileSync(file, config === null ? "" : JSON.stringify(config));
  if (config === null) writeFileSync(file, "{}");
}

/** A running reference application, its output recorded. */
export async function start(h: Harness, columns: number, rows: number) {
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
  const launchArgs = h.parseLaunchArgs([]).value;
  const instance = h.render(h.React.createElement(h.App, { launchArgs }), {
    stdin,
    stdout,
    stderr: stdout,
    debug: false,
    patchConsole: false,
    exitOnCtrlC: false,
  });
  await sleep(600);
  return {
    writes,
    /** Types a command and presses Enter in a separate write, as a person does. */
    async open(command: string) {
      stdin.write(command);
      await sleep(300);
      stdin.write(ENTER);
      await sleep(500);
    },
    async key(text: string, wait = 300) {
      stdin.write(text);
      await sleep(wait);
    },
    all: () => writes.join(""),
    async stop() {
      instance.unmount();
      await sleep(100);
    },
  };
}

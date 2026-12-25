#!/usr/bin/env node
// The `ubume` command of the npm package: starts the program built for this system.
//
// The program does everything else, including `--help`, `--version` and `--cwd`. This file
// keeps the path the earlier releases had, because they start Ubume again through it.

import { spawn } from "node:child_process";
import { accessSync, constants } from "node:fs";
import { constants as os } from "node:os";
import { fileURLToPath } from "node:url";

/** The builds in `vendor/`, by `<process.platform>-<process.arch>`. */
const BUILDS = {
  "darwin-arm64": "darwin-arm64/ubume",
  "darwin-x64": "darwin-x64/ubume",
  "linux-x64": "linux-x64/ubume",
};

function fail(message) {
  console.error(`Failed to launch Ubume: ${message}`);
  process.exit(1);
}

const system = `${process.platform}-${process.arch}`;
if (!Object.hasOwn(BUILDS, system)) fail(`there is no build for ${system}.`);
const program = fileURLToPath(new URL(`../vendor/${BUILDS[system]}`, import.meta.url));
const args = process.argv.slice(2);

try {
  accessSync(program, constants.X_OK);
} catch (error) {
  fail(`${error.message}\nReinstall it with: npm install -g ubume@latest`);
}

if (process.platform !== "win32" && typeof process.execve === "function") {
  // Becomes the program: no Node process stays behind, and signals and exit codes are its own.
  process.execve(program, [program, ...args], process.env);
}

const child = spawn(program, args, { stdio: "inherit" });
for (const signal of ["SIGINT", "SIGTERM"]) {
  process.on(signal, () => {
    // On Windows the console tells both processes about Ctrl+C, and `kill` would end the
    // program without letting it finish.
    if (process.platform !== "win32") child.kill(signal);
  });
}
child.on("error", (error) => fail(error.message));
child.on("close", (code, signal) => {
  if (!signal) process.exit(code ?? 0);
  // Ends by the same signal, so that whatever started Ubume sees it.
  process.removeAllListeners(signal);
  process.kill(process.pid, signal);
  setTimeout(() => process.exit(128 + (os.signals[signal] ?? 0)), 1000);
});

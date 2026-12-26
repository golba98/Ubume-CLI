/**
 * Goldens for `UpdatePromptPanel.tsx`: the real component rendered by the reference's Ink at
 * the panel stage's width, driven through every state (available, installing with streamed
 * output, success, failure with permission guidance or the runner's message, cancel and
 * retry) by keys and by a fake update runner the script controls. No package manager runs.
 */
import { h, hostile, mount, panelContexts, settle, SIZES, THEMES, themeFor, withContexts } from "./panel_lib.ts";
import { oracle, rng, runtimeInfo, writeGolden } from "../lib.ts";

const { UpdatePromptPanel } = await import(oracle("src/ui/panels/UpdatePromptPanel.tsx"));

const random = rng(0x0bd7);

function result(overrides: Record<string, unknown> = {}) {
  return {
    status: "completed", exitCode: 0, signal: null, stdout: "", stderr: "", startedAt: 0, endedAt: 0,
    durationMs: 0, userMessage: "Command completed.", ...overrides,
  };
}

/** Script steps: a stdin write, output from an attempt, or an attempt's result. */
type Step =
  | { write: string; wait?: number }
  | { emit: "stdout" | "stderr"; attempt?: number; text: string }
  | { resolve: Record<string, unknown>; attempt?: number };

interface Scenario {
  name: string;
  pm: string;
  current: string;
  latest: string;
  /** Output the runner writes synchronously when it starts. */
  startOutput?: string;
  steps: Step[];
}

const ESC = "\x1b";
const permission = result({ status: "failed", exitCode: 243, stderr: "npm ERR! Error: EACCES: permission denied, access '/usr/local/lib/node_modules'", userMessage: "npm ERR! Error: EACCES: permission denied" });
const network = result({ status: "failed", exitCode: 1, stderr: "npm ERR! network request failed", userMessage: "npm ERR! network request failed" });
const many = Array.from({ length: 9 }, (_, i) => `line ${i + 1}: ${"output ".repeat(i)}`).join("\n");

const SCENARIOS: Scenario[] = [
  { name: "available", pm: "npm", current: "1.0.4", latest: "1.0.5", steps: [] },
  { name: "choose", pm: "bun", current: "1.0.4", latest: "1.0.5", steps: [
    { write: "\x1b[C" }, { write: "\x1b[C" }, { write: "\x1b[D" }, { write: "l" }, { write: "h" }, { write: "x" },
    { write: "\x1bOC" }, { write: "\x1b[1;5D" }, { write: "\x1b[C\r" }, { write: "\r" },
  ] },
  { name: "success", pm: "pnpm", current: "1.0.4", latest: "1.0.5", startOutput: "downloading package\n", steps: [
    { write: "\r" }, { emit: "stdout", text: "added 1 package in 2s\r\n\n" }, { emit: "stderr", text: "warn: 日本語 👩🏽‍💻 " + "very long output ".repeat(12) },
    { resolve: result() }, { write: "x" }, { write: "\r" }, { write: ESC, wait: 60 },
  ] },
  { name: "permission", pm: "npm", current: "1.0.4", latest: "1.0.5", steps: [
    { write: "\r" }, { emit: "stderr", text: "npm ERR! code EACCES\nnpm ERR! syscall access\n" }, { resolve: permission }, { write: "x" }, { write: "\r" },
  ] },
  { name: "permission-yarn", pm: "yarn", current: "1.0.4", latest: "2.0.0", steps: [
    { write: "\r" }, { resolve: result({ status: "spawn_error", exitCode: null, errorCode: "EPERM", userMessage: "Could not start yarn." }) }, { write: ESC, wait: 60 },
  ] },
  { name: "network", pm: "npm", current: "1.0.4", latest: "1.0.5", steps: [
    { write: "\r" }, { emit: "stdout", text: many }, { resolve: network },
  ] },
  { name: "empty-message", pm: "bun", current: "1.0.4", latest: "1.0.5", steps: [
    { write: "\r" }, { resolve: result({ status: "timeout", exitCode: null, userMessage: "" }) },
  ] },
  { name: "cancel-retry", pm: "npm", current: "1.0.4", latest: "1.0.5", startOutput: "downloading package\n", steps: [
    { write: "\r" }, { write: ESC, wait: 60 }, { resolve: result(), attempt: 1 }, { emit: "stdout", attempt: 1, text: "late output\n" },
    { write: "\r" }, { emit: "stdout", attempt: 2, text: "second attempt\n" }, { write: ESC, wait: 60 }, { write: "\r" }, { resolve: result(), attempt: 3 },
  ] },
  { name: "enter-escape", pm: "npm", current: "1.0.4", latest: "1.0.5", steps: [{ write: "\r\x1b", wait: 60 }, { write: "j" }] },
  { name: "skip-escape", pm: "npm", current: "1.0.4", latest: "1.0.5", steps: [{ write: ESC, wait: 60 }, { write: "\r" }] },
  { name: "later", pm: "npm", current: "1.0.4", latest: "1.0.5", steps: [{ write: "\x1b[C" }, { write: "\r" }] },
  { name: "long-versions", pm: "yarn", current: "v0.0.1-alpha.1", latest: "99999.99999.99999-rc.1+build.雪" + "x".repeat(60), steps: [
    { write: "\r" }, { emit: "stdout", text: hostile(random, 6) + "\n" + hostile(random, 6) }, { resolve: result() },
  ] },
];

const cases: unknown[] = [];
async function record(scenario: Scenario, theme: string, cols: number, rows: number) {
  const contexts = panelContexts(cols, rows, "update-prompt", false);
  const log: unknown[] = [];
  const attempts: { handlers: Record<string, (text: string) => void>; resolve: (value: unknown) => void }[] = [];
  const runUpdate = (pm: string, handlers: Record<string, (text: string) => void>) => {
    log.push(`run:${pm}`);
    let resolve!: (value: unknown) => void;
    const promise = new Promise((done) => { resolve = done; });
    attempts.push({ handlers, resolve });
    if (scenario.startOutput) handlers.onStdout?.(scenario.startOutput);
    return { result: promise, cancel: () => log.push("cancel") };
  };
  const element = withContexts(theme, contexts, h(UpdatePromptPanel, {
    focusId: "update-prompt", currentVersion: scenario.current, latestVersion: scenario.latest, packageManager: scenario.pm,
    runUpdate, onSkip: () => log.push("skip"), onRestart: () => log.push("restart"),
  }));
  const terminal = await mount(element, contexts.contentWidth, rows);
  await settle(terminal, 5);
  const initial = { frame: terminal.lastFrame(), calls: log.splice(0) };
  const frames: unknown[] = [];
  for (const step of scenario.steps) {
    if ("write" in step) {
      terminal.stdin.write(step.write);
      await settle(terminal, step.wait ?? 0);
    } else if ("emit" in step) {
      const attempt = attempts[(step.attempt ?? attempts.length) - 1]!;
      attempt.handlers[step.emit === "stdout" ? "onStdout" : "onStderr"]?.(step.text);
      await settle(terminal);
    } else {
      attempts[(step.attempt ?? attempts.length) - 1]!.resolve(step.resolve);
      await settle(terminal);
    }
    frames.push({ ...step, frame: terminal.lastFrame(), calls: log.splice(0) });
  }
  await terminal.dispose();
  cases.push({ name: scenario.name, theme, cols, rows, columns: contexts.contentWidth, pm: scenario.pm, current: scenario.current,
    latest: scenario.latest, startOutput: scenario.startOutput ?? null, initial, frames });
}

let index = 0;
for (const scenario of SCENARIOS) {
  const sizes = ["available", "success", "permission", "network", "long-versions"].includes(scenario.name) ? SIZES : [[100, 22], [40, 12]];
  for (const [cols, rows] of sizes) await record(scenario, themeFor(index++), cols!, rows!);
}
for (const theme of THEMES) await record(SCENARIOS[2]!, theme, 100, 22);

writeGolden("ui", "panels_work_update_prompt_panel.json", { runtime: runtimeInfo(), cases });

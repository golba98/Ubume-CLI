#!/usr/bin/env node
// A fake `codex` that speaks the JSON event stream of `codex exec --json`. It plays the
// invocation's script from `$UBUME_FAKE_DIR/plan.json` (an array of invocations, each an array
// of steps; the last invocation repeats). Steps:
//   {"out": <object|string>}   one line on standard output
//   {"err": "text"}            one line on standard error
//   {"wait": "name"}           touch `at-name`, then wait for the file `go-name`
//   {"write": [path, text]}    write a file under the working folder
//   {"exit": n}                leave with that code
//   {"hang": true}             stay until killed
// Every call is logged to `$UBUME_FAKE_DIR/calls.jsonl` with its arguments, working folder and
// standard input.
import fs from "node:fs";
import path from "node:path";

const dir = process.env.UBUME_FAKE_DIR;
const args = process.argv.slice(2);
const log = (record) => fs.appendFileSync(path.join(dir, "calls.jsonl"), JSON.stringify(record) + "\n");
if (args.includes("--help")) {
  // What the real tool prints, as far as the capability probe reads it.
  log({ probe: args });
  if (args[0] === "exec" && args[1] === "resume")
    console.log("Usage: codex exec resume [OPTIONS] [SESSION_ID] [PROMPT]\n  --json\n  -c, --config <key=value>\n  -m, --model <MODEL>\n  -i, --image <FILE>\n  --skip-git-repo-check");
  else if (args[0] === "exec")
    console.log("Usage: codex exec [OPTIONS] [PROMPT] [COMMAND]\nCommands:\n  resume  Resume a previous session\nOptions:\n  -c, --config <key=value>\n  -i, --image <FILE>\n  -m, --model <MODEL>\n  -s, --sandbox <SANDBOX_MODE>\n  --full-auto\n  --skip-git-repo-check\n  --json");
  else console.log("Usage: codex [OPTIONS] [COMMAND]\n  -a, --ask-for-approval <POLICY>\n  -c, --config <key=value>");
  process.exit(0);
}
if (!args.includes("exec")) {
  // Version, login and model-inventory probes: logged, answered with nothing useful.
  log({ probe: args });
  if (args.includes("--version")) console.log("codex-cli 0.99.0");
  process.exit(args.includes("--version") ? 0 : 1);
}
let stdin = "";
if (!process.stdin.isTTY) for await (const chunk of process.stdin) stdin += chunk;
const counter = path.join(dir, "count");
const n = (fs.existsSync(counter) ? Number(fs.readFileSync(counter, "utf8")) : 0) + 1;
fs.writeFileSync(counter, String(n));
log({ call: n, args, cwd: process.cwd(), stdin });
const plan = JSON.parse(fs.readFileSync(path.join(dir, "plan.json"), "utf8"));
const steps = plan[Math.min(n, plan.length) - 1];
const parent = process.ppid;
const sleep = async (ms) => {
  // A run whose application was killed must not outlive the test.
  if (process.ppid !== parent) process.exit(1);
  await new Promise((resolve) => setTimeout(resolve, ms));
};
for (const step of steps) {
  if ("out" in step) console.log(typeof step.out === "string" ? step.out : JSON.stringify(step.out));
  else if ("err" in step) console.error(step.err);
  else if ("wait" in step) {
    fs.writeFileSync(path.join(dir, `at-${step.wait}`), "");
    while (!fs.existsSync(path.join(dir, `go-${step.wait}`))) await sleep(10);
  } else if ("write" in step) {
    fs.mkdirSync(path.dirname(step.write[0]) || ".", { recursive: true });
    fs.writeFileSync(step.write[0], step.write[1]);
  } else if ("exit" in step) process.exit(step.exit);
  else if ("hang" in step) for (;;) await sleep(50);
}

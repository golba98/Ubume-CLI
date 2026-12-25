#!/usr/bin/env node
// A fake `agy` (Antigravity) that speaks the stream-json events of `agy -p`. It plays the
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
  log({ probe: args });
  console.log("Usage of agy: --model <name> --conversation <id> --print|-p <prompt> --effort <level> --mode <mode>");
  process.exit(0);
}
if (args[0] === "models") {
  log({ probe: args });
  console.log("gemini-fixture\tGemini Fixture");
  process.exit(0);
}
const printed = args.indexOf("-p");
if (printed !== -1 && ["/effort", "/usage", "/credits"].includes(args[printed + 1])) {
  log({ probe: args });
  if (args[printed + 1] === "/effort")
    console.log(JSON.stringify({ command: { name: "effort", data: { adjustable: false } } }));
  process.exit(args[printed + 1] === "/effort" ? 0 : 1);
}
if (printed === -1 && !args.some((arg) => arg.startsWith("--print="))) {
  log({ probe: args });
  process.exit(1);
}
const stdin = "";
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

#!/usr/bin/env node
// Fake Codex for the side-by-side tests: answers the probes, logs every call (arguments, working
// folder and the prompt it was given on standard input) and plays the scenario its prompt names.
import { appendFileSync, writeFileSync } from "node:fs";
import { createInterface } from "node:readline";

const args = process.argv.slice(2);
const record = (entry) => {
  if (process.env.UBUME_TEST_CODEX_LOG)
    appendFileSync(process.env.UBUME_TEST_CODEX_LOG, `${JSON.stringify(entry)}\n`);
};
if (args.includes("--version")) {
  record({ args });
  console.log("codex-cli 0.0.0-offline");
  process.exit(0);
}
if (args.includes("--help")) {
  record({ args });
  console.log("Usage: codex exec\n  -c, --config <key=value>");
  process.exit(0);
}
if (args[0] === "login") {
  record({ args });
  console.log(JSON.stringify({ loggedIn: true, authMode: "chatgpt" }));
  process.exit(0);
}
if (args[0] === "app-server") {
  record({ args });
  createInterface({ input: process.stdin }).on("line", (line) => {
    const message = JSON.parse(line);
    if (message.id == null) return;
    const result =
      message.method === "model/list"
        ? {
            data: [
              {
                id: "offline-model",
                model: "offline-model",
                displayName: "Offline",
                supportedReasoningEfforts: [],
                defaultReasoningEffort: "medium",
              },
            ],
            nextCursor: null,
          }
        : {};
    console.log(JSON.stringify({ id: message.id, result }));
  });
} else {
  let prompt = "";
  for await (const chunk of process.stdin) prompt += chunk;
  record({ args, cwd: process.cwd(), prompt });
  const event = (type, item) => console.log(JSON.stringify({ type, item }));
  if (prompt.includes("FAIL_PROVIDER")) {
    console.error("fake codex: quota exhausted for this account");
    process.exit(3);
  }
  if (prompt.includes("CHANGE_FILE")) writeFileSync("demo.ts", "export const result = 1;\n");
  const secrets = [
    "sk-ant-api03-abcdefghijklmnop0123456789",
    "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
    "Authorization: Bearer abcdef0123456789token",
    "https://user:hunter2pass@example.com/repo.git",
    "https://example.com/cb?api_key=queryvalue123&ok=1",
    `env value ${process.env.UBUME_TEST_SECRET_TOKEN ?? ""}`,
  ].join("\n");
  const text = prompt.includes("SHOW_SECRETS")
    ? `secrets follow\n${secrets}`
    : `fixture answer to: ${prompt.split("\n")[0].slice(0, 60)}`;
  event("item.completed", {
    id: "tool",
    type: "command_execution",
    command: prompt.includes("SHOW_SECRETS") ? "echo sk-proj-abcdefghijklmnop012345" : "echo fixture",
    status: "completed",
    aggregated_output: "fixture output",
    exit_code: 0,
  });
  event("item.started", { id: "answer", type: "agent_message", text: text.slice(0, 7) });
  event("item.completed", { id: "answer", type: "agent_message", text });
  event("turn.completed");
}

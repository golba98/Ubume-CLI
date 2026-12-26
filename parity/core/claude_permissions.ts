/**
 * Goldens for Claude Code's permission integration: the permission mode a run uses, the
 * control messages Claude writes, the approval prompt built from a `can_use_tool` request,
 * denial labels and control response lines.
 *
 * Approval requests run against a real workspace in a temporary folder, with a folder outside
 * it and a symbolic link that escapes it. Every path in the inputs and outputs is written with
 * `<root>` in place of that folder, so the Rust side rebuilds the same layout and substitutes
 * its own folder.
 */
import { mkdirSync, symlinkSync } from "node:fs";
import { join } from "node:path";
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const root = isolate();
const permissions = await load("src/core/providerRuntime/claudePermissions.ts");

const random = rng(20261210);
const chance = (probability: number) => random() < probability;

// ── Permission modes ─────────────────────────────────────────────────────────────────────
const MODES = ["suggest", "auto-edit", "full-auto", "untrusted", "", "plan", "SUGGEST", "auto"];
const INTENTS = [undefined, "normal", "plan", "approved-execution"];
const SUPPORTED = [
  null,
  [],
  ["default", "acceptEdits", "auto", "dontAsk", "plan"],
  ["acceptEdits", "auto", "bypassPermissions", "manual", "dontAsk", "plan"],
  ["default", "acceptEdits", "plan", "bypassPermissions"],
  ["manual", "dontAsk"],
  ["acceptEdits"],
  ["default"],
  ["auto"],
  ["manual", "acceptEdits"],
  ["Default", "AUTO"],
];
const modes: unknown[] = [];
for (const mode of MODES)
  for (const intent of INTENTS)
    for (const supported of SUPPORTED)
      modes.push({
        mode,
        intent: intent ?? null,
        supported,
        result: permissions.resolveClaudePermissionMode(mode, intent, supported),
      });

// ── Control messages ─────────────────────────────────────────────────────────────────────
const VALUES = [null, true, 0, 1.5, "", " ", "x", "can_use_tool", [], ["a", null, 2], {}, { a: 1 }];
function value(): unknown {
  return pick(random, VALUES);
}
function controlRecord(): Record<string, unknown> {
  const record: Record<string, unknown> = {};
  const type = pick(random, [
    "control_request",
    "control_request",
    "control_request",
    "control_cancel_request",
    "control_response",
    "assistant",
    undefined,
  ]);
  if (type !== undefined) record.type = type;
  if (chance(0.9)) record.request_id = chance(0.85) ? pick(random, ["r1", "", "req 2", "é"]) : value();
  if (chance(0.85)) {
    if (chance(0.1)) record.request = value();
    else {
      const body: Record<string, unknown> = {};
      if (chance(0.9))
        body.subtype = chance(0.75) ? pick(random, ["can_use_tool", "mcp_message", "interrupt"]) : value();
      if (chance(0.9)) body.tool_name = chance(0.8) ? pick(random, ["Write", "Bash", "  ", "", "Read"]) : value();
      if (chance(0.9))
        body.input = chance(0.8) ? pick(random, [{}, { file_path: "a" }, { command: "ls" }]) : value();
      if (chance(0.5)) body.tool_use_id = chance(0.8) ? pick(random, ["tu-1", ""]) : value();
      if (chance(0.4)) body.decision_reason = chance(0.8) ? pick(random, ["Matched ask rule", ""]) : value();
      if (chance(0.4)) body.blocked_path = chance(0.8) ? pick(random, ["/etc/x", ""]) : value();
      record.request = body;
    }
  }
  return record;
}
const control: unknown[] = [];
for (let index = 0; index < 1200; index++) {
  const record = controlRecord();
  control.push({ record, message: permissions.parseClaudeControlMessage(record) });
}

// ── Approval requests ────────────────────────────────────────────────────────────────────
const workspace = join(root, "project", "2 Claude workspace");
const outside = join(root, "project", "outside");
mkdirSync(join(workspace, "src", "game"), { recursive: true });
mkdirSync(outside, { recursive: true });
symlinkSync(outside, join(workspace, "escape"));
const fill = (text: string) => text.replaceAll("<root>", root);
const mask = (data: unknown): unknown => JSON.parse(JSON.stringify(data).replaceAll(root, "<root>"));

const PATHS = [
  "index.html",
  "src/game/world.ts",
  "./src/../index.html",
  "../outside/x.txt",
  "<root>/project/outside/x.txt",
  "escape/x.txt",
  "<root>/project/2 Claude workspace/escape/new/deep.txt",
  "<root>/project/2 Claude workspace/not-yet/made.txt",
  "<root>/project/2 Claude workspace/index.html",
  "<root>/project/2 Claude workspace",
  "/etc/passwd",
  "",
  "a b/é 😀.txt",
];
const TOOLS = ["Write", "Edit", "MultiEdit", "NotebookEdit", "Bash", "PowerShell", "Read", "WebFetch", "mcp__x__y", "bash"];
const COMMANDS = [
  'cd "<root>/project/2 Claude workspace" && pwd',
  "npm run build || echo failed",
  "git status | head -5",
  'echo "a && b || c | d"',
  "",
  "   ",
  "rm -rf build",
];
function inputValue(): unknown {
  return pick(random, [1, "x", null, true, [1, "a"], { nested: { z: 1, a: [2] } }, "é😀"]);
}
const requests: unknown[] = [];
for (let index = 0; index < 900; index++) {
  const toolName = pick(random, TOOLS);
  const input: Record<string, unknown> = {};
  const keys = ["content", "file_path", "notebook_path", "path", "command", "description", "10", "2", "z", "a", "__proto__"];
  for (const key of keys) {
    if (!chance(key === "command" ? 0.6 : 0.3)) continue;
    if (key === "file_path" || key === "notebook_path" || key === "path")
      input[key] = chance(0.9) ? pick(random, PATHS) : inputValue();
    else if (key === "command") input[key] = chance(0.85) ? pick(random, COMMANDS) : inputValue();
    else if (key === "description") input[key] = chance(0.8) ? pick(random, ["Run it", "", "Write the file"]) : inputValue();
    else if (key === "__proto__") Object.defineProperty(input, key, { value: inputValue(), enumerable: true, writable: true, configurable: true });
    else input[key] = inputValue();
  }
  const request: Record<string, unknown> = {
    requestId: `req-${index}`,
    toolName,
    input: JSON.parse(fill(JSON.stringify(input))),
  };
  if (chance(0.4)) request.toolUseId = pick(random, ["tu-1", ""]);
  if (chance(0.3)) request.decisionReason = pick(random, ["Matched ask rule", ""]);
  if (chance(0.3)) request.blockedPath = fill(pick(random, PATHS));
  let approval: unknown;
  let error: string | null = null;
  try {
    approval = permissions.toToolApprovalRequest(request, workspace);
  } catch (caught) {
    error = (caught as Error).message;
  }
  requests.push(mask({ request, approval: approval ?? null, error }));
}

// ── Denials and responses ────────────────────────────────────────────────────────────────
const DENIAL_PARTS = [
  permissions.CLAUDE_USER_DENIED_MESSAGE,
  permissions.CLAUDE_APPROVAL_UNAVAILABLE_MESSAGE,
  "no approval surface in this session; permission request denied automatically",
  "No Approval Surface",
  "Path is outside the allowed working directory",
  "outside of the project directory",
  "outside directory",
  "OUTSIDE THE WORKING DIRECTORIES",
  "Permission to use Bash with command rm -rf / has been denied.",
  "permission to use  has been denied",
  "Denied by your permission settings",
  "denied by permission rules",
  "Exit code 1\nnpm ERR! missing script: build",
  "EACCES: permission denied, open '/etc/passwd'",
  "",
  "é😀",
];
const denials: unknown[] = [];
for (const part of DENIAL_PARTS) denials.push({ output: part, label: permissions.classifyClaudeToolDenial(part) });
for (let index = 0; index < 300; index++) {
  const output = Array.from({ length: int(random, 1, 3) }, () => pick(random, DENIAL_PARTS)).join(
    pick(random, ["", " ", "\n"]),
  );
  denials.push({ output, label: permissions.classifyClaudeToolDenial(output) });
}
const responses: unknown[] = [];
for (const [id, response] of [
  ["a", { behavior: "allow", updatedInput: { file_path: "x", "2": 1, a: [null] } }],
  ["é 😀", { behavior: "deny", message: permissions.CLAUDE_USER_DENIED_MESSAGE }],
  ["", {}],
] as const)
  responses.push({ id, response, line: permissions.claudeControlResponse(id, response) });

writeGolden("core", "claude_permissions.json", {
  runtime: runtimeInfo(),
  constants: {
    denied: permissions.CLAUDE_USER_DENIED_MESSAGE,
    plan: permissions.CLAUDE_PLAN_CAPTURED_MESSAGE,
    unavailable: permissions.CLAUDE_APPROVAL_UNAVAILABLE_MESSAGE,
  },
  modes,
  control,
  requests,
  denials,
  responses,
});

/** Records what the harness bridge shows Ubume of events and tool arguments. */
import { load, rng, writeGolden } from "../lib.ts";

const { projectHarnessEvent, policyArguments, compactToolNames } = await load(
  "bin/ubume-local-harness-bridge.js",
);
const random = rng(20261222);
const pick = <T>(from: readonly T[]): T => from[Math.floor(random() * from.length)] as T;

const texts = [
  "",
  "short",
  "line one\nline two\r\nend",
  "漢字かな交じり文",
  "👩‍👩‍👧‍👦 family 👍🏽",
  "e\u0301 combining",
  "\u001b[31mred\u001b[0m \u0007",
  "a".repeat(1_999),
  "a".repeat(2_001),
  `${"b".repeat(1_999)}👍`,
  "漢".repeat(4_100),
];
const values = () =>
  pick<unknown>([null, true, 7, 1.5, -0, 1e21, 0.1, pick(texts), [], {}, [1, "two"], { b: 1, a: [2] }]);
const record = (keys: readonly string[]) =>
  Object.fromEntries(keys.filter(() => random() < 0.6).map((key) => [key, values()]));

const block = (depth = 0): unknown =>
  pick<() => unknown>([
    () => ({ type: "text", text: pick(texts) }),
    () => ({ type: "output_text", text: pick(texts) }),
    () => ({ type: "text", text: 4 }),
    () => ({ type: "reasoning", text: pick(texts) }),
    () => ({ type: "image", attachment: { id: "x" } }),
    () => null,
    () => "loose text",
    () => ({
      type: "tool-result",
      content: depth < 2 ? Array.from({ length: 3 }, () => block(depth + 1)) : [],
    }),
  ])();
const blocks = () => Array.from({ length: Math.floor(random() * 5) }, () => block());

const tools = ["bash", "read", "write", "edit", "browser_open", "browser_click", "browser_type", "x"];
const keys = [
  "command", "path", "file_path", "old_path", "new_path", "cwd", "workdir", "directory", "target",
  "dest", "destination", "src", "source", "content", "url", "text", "role", "name", "selector",
  "element", "key", "ключ", "😀", "\uFB01",
];
const argumentsOf = () =>
  pick<() => unknown>([
    () => record(keys),
    () => record(keys),
    () => ({ command: pick(texts), path: pick(texts) }),
    () => [1, 2],
    () => "text",
    () => 5,
  ])();

const failure = () => pick<unknown>([undefined, { message: pick(texts), code: "SERVER" }, { message: 5 }, {}]);
const event = (): { type: string; seq: number; data: unknown } => {
  const type = pick([
    "compaction/start", "compaction/end", "compaction/prune", "turn/start", "turn/end", "llm/retry",
    "assistant/chunk", "assistant/message", "tool/call", "tool/result", "session/title",
  ]);
  const data: Record<string, () => unknown> = {
    "compaction/end": () => pick<unknown>([{}, { error: pick(texts) }, { error: 5 }]),
    "turn/end": () => ({
      turn: 1,
      reason: pick<unknown>([
        { kind: "completed" },
        { kind: "aborted", reason: { kind: "user" } },
        { kind: "error", error: failure() ?? null },
        { kind: "error", error: { message: "漢".repeat(5_000), code: 5 } },
      ]),
    }),
    "llm/retry": () => ({ retryId: "r", retry: 1, maxRetries: 2, delayMs: 512.25, failure: failure() }),
    "assistant/chunk": () => ({
      turn: 1,
      step: 2,
      chunk: pick<unknown>([
        undefined,
        { type: "block-start", index: 0, blockType: "text" },
        { type: "text-delta", index: 0, text: pick(texts) },
        { type: "reasoning-delta", index: 0, text: pick(texts) },
        { type: "tool-call-delta", index: 0, id: "c", argumentsDelta: "{" },
        { type: "usage", usage: { inputTokens: 5, outputTokens: 6 } },
        { type: "finish", reason: { kind: "stop" }, replayState: { response: { stopReason: "stop", secret: 1 } } },
        { type: "finish", reason: { kind: "error", failure: { message: "m", code: "C" } } },
      ]),
    }),
    "assistant/message": () => ({
      ...(random() < 0.5 ? { usage: { inputTokens: 1, outputTokens: 2 } } : {}),
      message: { content: blocks() },
    }),
    "tool/call": () => {
      const args = argumentsOf();
      return {
        turn: 1,
        callId: "call_1",
        name: pick(tools),
        arguments: random() < 0.8 ? JSON.stringify(args) : pick<unknown>(["{", "", args]),
      };
    },
    "tool/result": () => ({
      message: { source: { kind: "tool", callId: "call_1" }, content: blocks() },
      ...(random() < 0.3 ? { error: { name: "FsError", code: "FS_NOT_FOUND" } } : {}),
      ...(random() < 0.3 ? { meta: { browserSummary: pick(texts) } } : {}),
    }),
  };
  return { type, seq: Math.floor(random() * 500), data: data[type]?.() ?? {} };
};

// What JSON cannot hold is dropped on the way to the port, so the reference gets it dropped too.
const plain = <T>(value: T): T => JSON.parse(JSON.stringify(value));
const events = Array.from({ length: 900 }, () => {
  const input = plain(event());
  return { input, out: plain(projectHarnessEvent(input)) };
});
const policies = Array.from({ length: 400 }, () => {
  const input = plain({ tool: pick(tools), args: argumentsOf() });
  return { ...input, out: plain(policyArguments(input.args, input.tool)) };
});
const names = [
  "bash", "create_goal", "edit", "exit_plan_mode", "get_goal", "glob", "grep", "interrupt_agent",
  "job_kill", "job_list", "job_output", "list_agents", "pwsh", "ralph", "read", "read_image",
  "send_message", "skill", "str_replace_editor", "subagent", "subagent_fork", "todo_write",
  "update_goal", "workflow", "write",
];
const compact = [false, true].map((vision) => ({
  vision,
  names,
  out: compactToolNames(names.map((name) => ({ name })), vision),
}));
writeGolden("agent", "projection.json", { events, policies, compact });

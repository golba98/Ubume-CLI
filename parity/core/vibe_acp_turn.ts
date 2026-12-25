/**
 * Goldens for one `vibe-acp` prompt turn: a seeded stand-in agent answers each request the
 * turn writes (sometimes with errors, malformed records, permission requests, unsupported
 * methods and replayed history), and the script records, step by step, what the turn wrote,
 * reported and asked for approval. Microtasks are drained after every chunk, as they are
 * after every stdout event of a real process. `Date.now` is a counter.
 */
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

isolate();
const acp = await load("src/core/providerRuntime/vibeAcp.ts");
const random = rng(20261212);
const chance = (probability: number) => random() < probability;

let tick = 0;
Date.now = () => {
  tick += 1;
  return 2_000_000 + tick * 10;
};
const drain = () => new Promise<void>((resolve) => setImmediate(resolve));

type Choice = "allow-once" | "allow-for-run" | "deny" | "hang" | { select: string };

function permissionLines(rpcId: unknown): string {
  const toolCallId = pick(random, ["call-1", "call-2", undefined]);
  const kind = pick(random, ["execute", "edit", "read", undefined]);
  return `${JSON.stringify({
    jsonrpc: "2.0",
    id: rpcId,
    method: "session/request_permission",
    params: {
      sessionId: "s1",
      toolCall: {
        ...(toolCallId ? { toolCallId } : {}),
        ...(chance(0.8) ? { title: pick(random, ["bash: ls -la", "Edit src/a.ts", "", "  "]) } : {}),
        ...(kind ? { kind } : {}),
        ...(chance(0.8)
          ? { rawInput: pick(random, [{ command: "ls -la" }, { path: "src/a.ts", content: "x" }, { path: "/etc/passwd" }, "str"]) }
          : {}),
        ...(chance(0.4) ? { locations: [{ path: "/ws/src/a.ts" }] } : {}),
      },
      options: pick(random, [
        [
          { optionId: "allow-once", kind: "allow_once", name: "Allow once" },
          { optionId: "allow-always", kind: "allow_always", name: "Always allow" },
          { optionId: "reject-once", kind: "reject_once", name: "Reject" },
        ],
        [
          { optionId: "a", kind: "allow_once" },
          { optionId: "r", kind: "reject_once" },
        ],
        [{ optionId: "always", kind: "allow_always" }],
        [
          { optionId: "x", kind: "allow_once" },
          { optionId: "x", kind: "reject_once" },
        ],
        [],
        "bad",
      ]),
    },
  })}\n`;
}

function updateLine(update: Record<string, unknown>): string {
  return `${JSON.stringify({ jsonrpc: "2.0", method: "session/update", params: { sessionId: "s1", update } })}\n`;
}

function promptUpdates(): string {
  const lines: string[] = [];
  for (let count = int(random, 1, 4); count > 0; count--) {
    const roll = random();
    if (roll < 0.25)
      lines.push(updateLine({ sessionUpdate: "agent_message_chunk", content: pick(random, [{ type: "text", text: pick(random, ["Hello", " world", "😀", ""]) }, { type: "image" }, null]) }));
    else if (roll < 0.4)
      lines.push(updateLine({ sessionUpdate: "agent_thought_chunk", content: { type: "text", text: pick(random, ["Think", "ing", ""]) } }));
    else if (roll < 0.5)
      lines.push(
        updateLine({
          sessionUpdate: "plan",
          entries: pick(random, [
            [{ content: "Step one", status: "completed" }, { content: "Step two", status: "pending" }],
            [{ content: "Dropped", status: "cancelled" }],
            "x",
          ]),
        }),
      );
    else if (roll < 0.8)
      lines.push(
        updateLine({
          sessionUpdate: pick(random, ["tool_call", "tool_call_update"]),
          toolCallId: pick(random, ["call-1", "call-2", "", 0, 5]),
          ...(chance(0.6) ? { title: pick(random, ["bash: ls", "Read file", "x".repeat(130), "  "]) } : {}),
          ...(chance(0.5) ? { kind: pick(random, ["execute", "read"]) } : {}),
          ...(chance(0.7) ? { status: pick(random, ["pending", "in_progress", "completed", "failed", null]) } : {}),
          ...(chance(0.4) ? { rawInput: pick(random, [{ command: "ls -la" }, { path: "a" }, null]) } : {}),
          ...(chance(0.4)
            ? { content: pick(random, [[{ type: "content", content: { type: "text", text: "out" } }, { type: "diff" }], [], "x"]) }
            : {}),
          ...(chance(0.3) ? { rawOutput: pick(random, ["raw out", 4, "y".repeat(240)]) } : {}),
        }),
      );
    else if (roll < 0.9) lines.push(updateLine({ sessionUpdate: pick(random, ["available_commands_update", "unknown"]) }));
    else lines.push(`${JSON.stringify({ jsonrpc: "2.0", method: "session/other", params: {} })}\n`);
  }
  return lines.join("");
}

function split(text: string): string[] {
  const chunks: string[] = [];
  let offset = 0;
  while (offset < text.length) {
    let end = Math.min(text.length, offset + pick(random, [3, 17, 80, 100000]));
    const code = text.charCodeAt(end - 1);
    // A chunk never splits a surrogate pair: Rust strings cannot hold half of one.
    if (end < text.length && code >= 0xd800 && code <= 0xdbff) end++;
    chunks.push(text.slice(offset, end));
    offset = end;
  }
  return chunks;
}

const cases: unknown[] = [];
for (let index = 0; index < 500; index++) {
  tick = 0;
  const writes: string[] = [];
  const events: unknown[] = [];
  const outcomes: unknown[] = [];
  const approvals: unknown[] = [];
  const choices: Choice[] = [];
  const withApprovals = chance(0.85);
  const mode = pick(random, ["accept-edits", "smart-approve"]);
  const resumeSessionId = chance(0.35) ? pick(random, ["saved-1", ""]) : null;
  const turn = acp.createVibeAcpTurn({
    workspaceRoot: "/ws",
    mode,
    freshPrompt: "Previous conversation:\nhi\n\nCurrent request:\nDo it",
    resumePrompt: "Do it",
    resumeSessionId,
    handlers: {
      onProgress: (update: unknown) => events.push(["progress", update]),
      onToolActivity: (activity: unknown) => events.push(["tool", activity]),
      onAssistantDelta: (delta: string) => events.push(["delta", delta]),
      onResponse: () => {},
      onError: () => {},
    },
    ...(withApprovals
      ? {
          onToolApproval: (request: Record<string, unknown>, signal: AbortSignal) => {
            const { requestId: _requestId, ...rest } = request;
            approvals.push(rest);
            const actions = (request.actions as { id: string }[] | undefined) ?? [];
            const choice: Choice = chance(0.3) && actions.length
              ? { select: pick(random, actions).id }
              : pick(random, ["allow-once", "allow-once", "deny", "allow-for-run", "hang"]);
            choices.push(choice);
            if (choice === "hang")
              return new Promise((resolve) => signal.addEventListener("abort", () => resolve("deny")));
            if (typeof choice === "object") return { requestId: request.requestId, actionId: choice.select };
            return choice;
          },
        }
      : {}),
    write: (line: string) => {
      writes.push(line);
      return true;
    },
    onTurnEnd: (result: unknown) => outcomes.push(["end", result]),
    onFailure: (failure: unknown) => outcomes.push(["failure", failure]),
  });
  const initialLine = turn.initialLine;
  const steps: unknown[] = [];
  let answered = new Set<number>();
  let promptPhase = 0;
  let permissionId = 100;
  for (let stepIndex = 0; stepIndex < 14; stepIndex++) {
    const before = { writes: writes.length, events: events.length, outcomes: outcomes.length, approvals: approvals.length };
    const requests = [initialLine, ...writes]
      .flatMap((line) => line.split("\n").filter(Boolean))
      .map((line) => JSON.parse(line))
      .filter((message) => typeof message.method === "string" && typeof message.id === "number" && !answered.has(message.id));
    const open = requests.at(-1);
    let action = "push";
    let text = "";
    const roll = random();
    if (roll < 0.02) action = "cancel";
    else if (roll < 0.035) action = "dispose";
    else if (roll < 0.045) action = "flush";
    else if (roll < 0.06) text = pick(random, ["{broken json\n", "not json at all\n", '{"jsonrpc":"2.0","id":"x"}\n']);
    else if (!open) text = chance(0.5) ? promptUpdates() : updateLine({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "late" } });
    else {
      const reply = (body: Record<string, unknown>) => `${JSON.stringify({ jsonrpc: "2.0", id: open.id, ...body })}\n`;
      const failure = chance(0.04);
      if (failure) {
        answered.add(open.id);
        text = reply({ error: pick(random, [{ code: -32000, message: "Auth failed: api key", data: { details: "401" } }, { message: 3 }, null, "x"]) });
      } else if (open.method === "initialize") {
        answered.add(open.id);
        text = reply({ result: chance(0.95) ? { protocolVersion: 1, agentCapabilities: pick(random, [{ loadSession: true }, { loadSession: true }, { loadSession: false }, {}, [], null]) } : pick(random, [null, "x"]) });
      } else if (open.method === "session/load" && chance(0.3)) {
        answered.add(open.id);
        text = reply({ error: { code: -32002, message: "Session not found" } });
      } else if (open.method === "session/load") {
        answered.add(open.id);
        text =
          updateLine({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "replayed history" } }) +
          reply({ result: { modes: pick(random, [{ currentModeId: mode, availableModes: [{ id: mode }] }, { currentModeId: "default", availableModes: [{ id: mode }, { id: "default" }] }, undefined]) } });
      } else if (open.method === "session/new") {
        answered.add(open.id);
        text = reply({
          result: {
            ...(chance(0.96) ? { sessionId: pick(random, ["s1", "s1", "s1", "s1", "s1", ""]) } : {}),
            modes: pick(random, [
              { currentModeId: mode, availableModes: [{ id: mode }] },
              { currentModeId: mode, availableModes: [{ id: mode }] },
              { currentModeId: "default", availableModes: [{ id: "default" }, { id: mode }] },
              { currentModeId: "default", availableModes: [{ id: "default" }, { id: mode }] },
              { currentModeId: "default", availableModes: [{ id: "default" }] },
              { currentModeId: "default", availableModes: "x" },
              null,
            ]),
          },
        });
      } else if (open.method === "session/set_mode") {
        answered.add(open.id);
        text = reply({ result: {} });
      } else if (open.method === "session/prompt") {
        promptPhase += 1;
        const phaseRoll = random();
        if (promptPhase > 5 || phaseRoll < 0.2) {
          answered.add(open.id);
          text = promptUpdates() + reply({ result: chance(0.9) ? { stopReason: pick(random, ["end_turn", "max_tokens", "cancelled", "refusal"]) } : {} });
        } else if (phaseRoll < 0.6) {
          text = promptUpdates() + permissionLines(chance(0.8) ? permissionId++ : pick(random, ["perm-a", { o: 1 }]));
        } else if (phaseRoll < 0.68) {
          text = `${JSON.stringify({ jsonrpc: "2.0", id: permissionId++, method: pick(random, ["fs/read_text_file", "terminal/create"]), params: {} })}\n`;
        } else text = promptUpdates();
      } else {
        answered.add(open.id);
        text = reply({ result: {} });
      }
    }
    const chunks = text ? split(text) : [];
    if (action === "cancel") turn.cancel();
    else if (action === "dispose") turn.dispose();
    else if (action === "flush") turn.flush();
    else for (const chunk of chunks) {
      turn.push(chunk);
      await drain();
    }
    await drain();
    await drain();
    steps.push({
      action,
      chunks,
      writes: writes.slice(before.writes),
      events: events.slice(before.events),
      outcomes: outcomes.slice(before.outcomes),
      approvals: approvals.slice(before.approvals),
    });
    if (action === "dispose") break;
  }
  turn.dispose();
  await drain();
  cases.push({
    withApprovals,
    mode,
    resumeSessionId,
    initialLine,
    choices,
    steps,
    final: { promptSent: turn.promptSent, sessionId: turn.sessionId, text: turn.text, events: events.slice(), writes: writes.length },
  });
}

writeGolden("core", "vibe_acp_turn.json", { runtime: runtimeInfo(), cases });

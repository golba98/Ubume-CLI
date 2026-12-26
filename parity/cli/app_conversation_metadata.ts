/**
 * Goldens for the pure functions of `conversationMetadata.ts`: the character count, the
 * composer history of a resumed chat, the rewind checkpoints of chats saved before file
 * checkpoints, and the interrupted-run message.
 *
 * The interrupted-run cases describe their events compactly (`kind`, `status`, `turnId`,
 * texts); the script builds the objects the function reads, and the Rust test builds the
 * typed events from the same description.
 */
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";

isolate();
const { conversationCharCount, interruptedRunMessage, promptHistoryFromMessages, rewindCheckpoints } =
  await import(oracle("src/app/conversation/conversationMetadata.ts"));

const random = rng(20261219);
const WORDS = ["alpha", "beta", "", "gamma delta", "x", "emoji \u{1f600}", "café", "line\nbreak"];

interface Message {
  role: "user" | "assistant";
  content: string;
  submittedContent?: string;
  turnId?: number;
}

function messages(count: number): Message[] {
  const out: Message[] = [];
  for (let index = 0; index < count; index++) {
    const message: Message = {
      role: pick(random, ["user", "user", "assistant"] as const),
      content: pick(random, WORDS) + String(int(random, 0, 99)),
    };
    if (message.role === "user" && random() < 0.3) message.submittedContent = `${message.content} (expanded)`;
    if (random() < 0.4) message.turnId = int(random, 1, 40);
    out.push(message);
  }
  return out;
}

const messageCases = [0, 1, 2, 3, 5, 8, 20, 60, 70, 120].flatMap((count) => {
  const list = messages(count);
  return [
    {
      messages: list,
      charCount: conversationCharCount(list),
      history: promptHistoryFromMessages(list),
      rewind: rewindCheckpoints([], list),
    },
  ];
});

interface EventSpec {
  kind: "assistant" | "run" | "user";
  status?: "running" | "completed";
  turnId: number;
  content?: string;
  chunks?: string[];
}

const interruptedCases = Array.from({ length: 80 }, () => {
  const events: EventSpec[] = [];
  const total = int(random, 0, 5);
  for (let index = 0; index < total; index++) {
    const kind = pick(random, ["assistant", "run", "user"] as const);
    events.push({
      kind,
      status: kind === "run" ? pick(random, ["running", "completed"] as const) : undefined,
      turnId: int(random, 1, 3),
      content: pick(random, ["", "partial", "kept text"]),
      chunks: pick(random, [[], [""], ["Hel", "lo"], ["only"]]),
    });
  }
  if (random() < 0.6) {
    // The shape of a chat saved mid-run, with random details that may break it.
    const turnId = int(random, 1, 3);
    events.push({ kind: "assistant", turnId, content: pick(random, ["", "partial"]), chunks: pick(random, [[], [""], ["Hel", "lo"]]) });
    events.push({ kind: "run", status: pick(random, ["running", "running", "completed"] as const), turnId: random() < 0.8 ? turnId : turnId + 1 });
    if (random() < 0.3) events.reverse();
  }
  const list: Message[] = [];
  const last = pick(random, ["user", "user", "user", "assistant", "none"] as const);
  if (last !== "none") list.push({ role: last, content: "q" });
  const built = events.map((spec) =>
    spec.kind === "run"
      ? { type: "run", status: spec.status, turnId: spec.turnId }
      : spec.kind === "assistant"
        ? { type: "assistant", turnId: spec.turnId, content: spec.content, contentChunks: spec.chunks }
        : { type: "user", turnId: spec.turnId },
  );
  return { events, messages: list, result: interruptedRunMessage(built, list) };
});

writeGolden("cli", "app_conversation_metadata.json", { messageCases, interruptedCases });

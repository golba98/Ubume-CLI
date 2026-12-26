/**
 * Goldens for `ubume_core::session::prompt_queue` and `session_continuation`.
 *
 * - queue: random traces of push, remove, move, restore, pause and drain (with a start that
 *   accepts, refuses or throws, and a readiness check that passes, fails or throws). Each
 *   drain finishes before the next operation. Every step records the queue's order, whether
 *   it is paused, and what the drain returned or threw.
 * - continuation: saved conversation records and how the reference says they continue.
 */
import { int, isolate, load, pick, rng, writeGolden } from "../lib.ts";
import { text } from "./session_model_corpus.ts";

isolate();
const { PromptQueue } = await load("src/session/promptQueue.ts");
const continuation = await load("src/session/sessionContinuation.ts");
const random = rng(4242);

type Item = { id: string; display: string; submitted: string; images: unknown[]; createdAt: number };

const traces: unknown[] = [];
let serial = 0;
for (let trace = 0; trace < 250; trace += 1) {
  const queue = new PromptQueue();
  const steps: unknown[] = [];
  const length = int(random, 1, 40);
  for (let step = 0; step < length; step += 1) {
    const ids: string[] = queue.items.map((item: Item) => item.id);
    const someId = () => (ids.length && random() < 0.85 ? pick(random, ids) : "missing");
    const roll = random();
    let op: Record<string, unknown>;
    let outcome: unknown = null;
    if (roll < 0.3) {
      const item: Item = { id: `q${++serial}`, display: `display ${serial}`, submitted: pick(random, ["", "submitted", "漢字 😀", "line\nbreak"]), images: [], createdAt: serial };
      queue.push(item);
      op = { op: "push", item };
    } else if (roll < 0.4) {
      op = { op: "remove", id: someId() };
      queue.remove(op.id);
    } else if (roll < 0.55) {
      op = { op: "move", id: someId(), direction: pick(random, [-2, -1, 0, 1, 2]) };
      queue.move(op.id, op.direction);
    } else if (roll < 0.6) {
      const items = queue.items.filter(() => random() < 0.7);
      op = { op: "restore", ids: items.map((item: Item) => item.id) };
      queue.restore(items);
    } else if (roll < 0.75) {
      op = { op: "pause", paused: random() < 0.25 };
      queue.paused = op.paused;
    } else {
      const start = pick(random, ["accept", "accept", "refuse", "throw"]);
      const ready = pick(random, ["none", "none", "pass", "fail", "throw"]);
      op = { op: "drain", start, ready };
      const started: string[] = [];
      try {
        const result = await queue.drain(
          (item: Item) => {
            started.push(item.id);
            if (start === "throw") throw new Error("start failed");
            return start === "accept";
          },
          ready === "none"
            ? undefined
            : async () => {
                if (ready === "throw") throw new Error("not ready");
                return ready === "pass";
              },
        );
        outcome = { result, started };
      } catch (error) {
        outcome = { error: (error as Error).message, started };
      }
    }
    steps.push({ op, outcome, ids: queue.items.map((item: Item) => item.id), paused: queue.paused });
  }
  traces.push({ steps });
}

const PROVIDERS = [null, "openai", "anthropic", "mistral", "google", "antigravity", "local", "codexa-native", "bogus"];
const SOURCES = ["codex", "claude", "vibe", "google", "antigravity"];
const MODELS = ["gpt-5", "claude-sonnet", "qwen", ""];
const records: unknown[] = [];
for (let index = 0; index < 1500; index += 1) {
  const messages = Array.from({ length: int(random, 0, 5) }, (_, n) => ({ role: n % 2 ? "assistant" : "user", content: text(random) }));
  const modelId = pick(random, MODELS);
  const metadata: Record<string, unknown> = {
    version: 1,
    id: `c${index}`,
    title: "Untitled conversation",
    createdAt: "2026-12-08T00:00:00.000Z",
    updatedAt: "2026-12-08T00:00:00.000Z",
    providerId: pick(random, PROVIDERS),
    modelId,
    backendKind: null,
    messageCount: messages.length,
  };
  if (random() < 0.2) {
    metadata.localHarnessSession = {
      version: 1,
      sessionId: "s",
      harnessVersion: "1",
      routeFingerprint: "f",
      throughMessageCount: messages.length,
      transcriptHash: "h",
      updatedAt: "2026-12-08T00:00:00.000Z",
    };
  }
  if (random() < 0.7) {
    metadata.nativeSessions = Array.from({ length: int(random, 0, 3) }, () => {
      const reference: Record<string, unknown> = { source: pick(random, SOURCES), sessionId: "n" };
      if (random() < 0.8) reference.modelId = random() < 0.7 ? modelId : pick(random, MODELS);
      if (random() < 0.8) reference.throughMessageCount = random() < 0.7 ? messages.length : int(random, 0, 6);
      if (random() < 0.8) reference.transcriptHash = random() < 0.8 ? "abc" : "";
      return reference;
    });
  }
  const record = { metadata, messages };
  const available = random() < 0.9;
  records.push({
    record,
    available,
    mode: continuation.assessContinuation(record, available),
    description: continuation.describeContinuation(record),
  });
}

writeGolden("core", "session_model_queue.json", { traces, records });

/**
 * Goldens for `ubume_core::session::conversation`: saved messages turned into timeline events,
 * provider history, the plain-text history, the request tail, and the route `/resume`
 * restores. `Date.now()` is replaced by a counter so event times are reproducible; the Rust
 * test drives an identical counting clock.
 */
import { int, load, pick, rng, writeGolden } from "../lib.ts";
import { text } from "./session_model_corpus.ts";

const conversation = await load("src/session/conversation.ts");
const random = rng(1208);

let now = 1_700_000_000_000;
Date.now = () => {
  now += 7;
  return now;
};

function message(): Record<string, unknown> {
  const result: Record<string, unknown> = {
    role: random() < 0.45 ? "user" : "assistant",
    content: text(random),
  };
  if (random() < 0.3) result.activitySummary = random() < 0.2 ? "" : text(random);
  if (random() < 0.3) result.submittedContent = random() < 0.1 ? "" : text(random);
  if (random() < 0.3) result.createdAt = int(random, 0, 2_000_000_000_000) + (random() < 0.2 ? 0.5 : 0);
  return result;
}

function messages(): Record<string, unknown>[] {
  return Array.from({ length: int(random, 0, 12) }, message);
}

const timelines: unknown[] = [];
for (let index = 0; index < 600; index += 1) {
  const input = messages();
  const turnMode = pick(random, ["none", "counter", "zero-first"]);
  const turnStart = int(random, 0, 500);
  let eventId = int(random, 0, 1000);
  const eventStart = eventId;
  let turn = turnStart;
  let zeroGiven = false;
  const createTurnId =
    turnMode === "none"
      ? undefined
      : turnMode === "counter"
        ? () => turn++
        : () => {
            if (!zeroGiven) {
              zeroGiven = true;
              return 0;
            }
            return turn++;
          };
  const clockStart = now;
  const events = conversation.conversationMessagesToTimeline(input, () => ++eventId, createTurnId);
  timelines.push({ messages: input, turnMode, turnStart, eventStart, clockStart, events, nextTurn: turn, nextEvent: eventId });
}

const histories: unknown[] = [];
for (let index = 0; index < 400; index += 1) {
  const input = messages();
  histories.push({
    messages: input,
    plain: conversation.toProviderConversationHistory(input, { includeActivitySummaries: false }),
    withSummaries: conversation.toProviderConversationHistory(input, { includeActivitySummaries: true }),
    formatted: conversation.formatConversationHistory(input),
  });
}

const selections: unknown[] = [];
const LIMITS = [null, 0, -5, 1, 2.5, 5, 13, 40, 120, 1000, 100000, "NaN"];
for (let index = 0; index < 400; index += 1) {
  const input = messages();
  const limit = pick(random, LIMITS);
  const max = limit === null ? undefined : limit === "NaN" ? Number.NaN : limit;
  selections.push({ messages: input, limit, selected: conversation.selectConversationContext(input, max) });
}

const PROVIDERS = ["openai", "anthropic", "google", "mistral", "local", "codexa-native", "codexa-cupy"];
const KINDS = ["codex-cli-auth", "claude-code-auth", "local-openai-compatible", "openai-api-key", "unavailable", "antigravity-cli-auth"];
const routes: unknown[] = [];
for (const providerId of PROVIDERS) {
  for (const backendKind of [undefined, null, "", "unavailable", "local-openai-compatible", "codex-cli-auth", "mistral-vibe-cli-auth", "bogus-kind"]) {
    for (const reasoning of [undefined, "", "medium"]) {
      for (const localBackend of [undefined, "unsloth", "lm-studio"]) {
        const metadata: Record<string, unknown> = { modelId: pick(random, ["qwen", "gpt-5", "Ornith-1.5-35B-A3B-Q4_K_M", ""]) };
        if (backendKind !== undefined) metadata.backendKind = backendKind;
        if (reasoning !== undefined) metadata.reasoning = reasoning;
        if (localBackend !== undefined) metadata.localBackend = localBackend;
        const fallback = pick(random, KINDS);
        routes.push({ metadata, providerId, fallback, route: conversation.buildResumedProviderRoute(metadata, providerId, fallback) });
      }
    }
  }
}

writeGolden("core", "session_model_conversation.json", { timelines, histories, selections, routes });

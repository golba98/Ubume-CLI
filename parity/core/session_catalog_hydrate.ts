/**
 * Goldens for `session/restoreConversation.ts`: `hydrateConversationEvents` over generated
 * snapshots of every damaged shape (replies missing at the start, middle and end, unequal prompt
 * counts, resume notices in between, no session, an empty session, a session without a prompt,
 * repeated turn ids). Each case records the full event list after hydration and the counters
 * afterwards. The counters are process-wide in the reference, so a case records the ids it
 * started from; `Date.now()` is fixed per case.
 */
import { int, isolate, load, pick, rng, writeGolden } from "../lib.ts";
import { text } from "./session_model_corpus.ts";

isolate();
const ids = await load("src/session/eventIds.ts");
const restore = await load("src/session/restoreConversation.ts");
const lifecycle = await load("src/session/chatLifecycle.ts");
const runtimeConfig = await load("src/config/runtimeConfig.ts");

const random = rng(2026_12_17_02);
let now = 1_700_000_000_123;
Date.now = () => now;

const runtime = runtimeConfig.resolveRuntimeConfig(runtimeConfig.DEFAULT_RUNTIME_CONFIG);
const NOTICE_TITLES = ["Conversation resumed", "Opening saved workspace", "Continuing in Ubume"];
const SHAPES = [
  "complete",
  "missing-start",
  "missing-middle",
  "missing-end",
  "all-missing",
  "extra-prompt",
  "fewer-prompts",
  "notices",
  "no-session",
  "empty-session",
  "no-user-events",
  "repeated-turn-ids",
  "assistant-first",
  "chunks",
  "live-events",
] as const;

type Rec = Record<string, unknown>;

function message(role: string): Rec {
  const result: Rec = { role, content: text(random) };
  if (random() < 0.35) result.createdAt = int(random, 0, 2_000_000_000_000) + (random() < 0.2 ? 0.5 : 0);
  if (random() < 0.15) result.activitySummary = text(random);
  return result;
}

const cases: unknown[] = [];
for (let index = 0; index < 900; index += 1) {
  const shape = SHAPES[index % SHAPES.length]!;
  const turns = int(random, 0, 6);
  const messages: Rec[] = [];
  const events: Rec[] = [];
  let eventId = int(random, 0, 400);
  let turnId = int(random, 0, 40);
  let clock = int(random, 1_000, 1_000_000);
  if (shape === "assistant-first") messages.push(message("assistant"));
  for (let turn = 0; turn < turns; turn += 1) {
    turnId += 1;
    const user = message("user");
    messages.push(user);
    events.push({ id: (eventId += 1), type: "user", createdAt: (clock += 13), prompt: user.content, turnId });
    const replies = int(random, 0, 2);
    for (let reply = 0; reply < replies; reply += 1) {
      const assistant = message("assistant");
      messages.push(assistant);
      events.push({ id: (eventId += 1), type: "assistant", createdAt: (clock += 13), content: assistant.content, contentChunks: [], turnId });
    }
    if (random() < 0.2) events.push({ id: (eventId += 1), type: "system", createdAt: clock, title: pick(random, NOTICE_TITLES), content: text(random) });
    if (random() < 0.15) events.push({ id: (eventId += 1), type: "system", createdAt: clock, title: "Other notice", content: text(random) });
    if (shape === "live-events" && random() < 0.6) {
      events.push(
        lifecycle.createRunEvent({ id: (eventId += 1), turnId, backendId: "codex-subprocess", backendLabel: "Codex", runtime, prompt: text(random), startedAtMs: clock }),
      );
    }
    if (shape === "live-events" && random() < 0.4) {
      events.push({ id: (eventId += 1), createdAt: clock, type: "shell", command: text(random), lines: [], stderrLines: [], status: "running", exitCode: null, durationMs: null });
    }
  }
  // Damage the snapshot the way older renderers did.
  const users = events.filter((event) => event.type === "user");
  const dropReplyAt = (position: number) => {
    const user = users[position];
    if (!user) return;
    for (let at = events.length - 1; at >= 0; at -= 1) {
      if (events[at]!.type === "assistant" && events[at]!.turnId === user.turnId) events.splice(at, 1);
    }
  };
  let session: Rec | undefined = { events };
  switch (shape) {
    case "missing-start":
      dropReplyAt(0);
      break;
    case "missing-middle":
      dropReplyAt(Math.floor(users.length / 2));
      break;
    case "missing-end":
      dropReplyAt(users.length - 1);
      break;
    case "all-missing":
      users.forEach((_, position) => dropReplyAt(position));
      break;
    case "extra-prompt":
      events.splice(int(random, 0, events.length), 0, { id: (eventId += 1), type: "user", createdAt: (clock += 5), prompt: text(random), turnId: (turnId += 1) });
      break;
    case "fewer-prompts":
      if (users.length) events.splice(events.indexOf(users[int(random, 0, users.length - 1)]!), 1);
      break;
    case "notices":
      for (const title of NOTICE_TITLES) events.splice(int(random, 0, events.length), 0, { id: (eventId += 1), type: "system", createdAt: clock, title, content: text(random) });
      if (users.length > 1) dropReplyAt(0);
      break;
    case "no-session":
      session = undefined;
      break;
    case "empty-session":
      session = { events: [] };
      break;
    case "no-user-events":
      session = { events: events.filter((event) => event.type !== "user") };
      break;
    case "repeated-turn-ids":
      for (const user of users) user.turnId = 7;
      for (const event of events) if (event.type === "assistant") event.turnId = pick(random, [7, 8]);
      if (random() < 0.5) dropReplyAt(0);
      break;
    case "chunks":
      for (const event of events) {
        if (event.type === "assistant" && random() < 0.6) {
          event.contentChunks = [text(random), text(random)];
        }
      }
      dropReplyAt(0);
      break;
    default:
      break;
  }
  if (random() < 0.05 && session) session.events = [...(session.events as Rec[])].reverse();
  const record: Rec = { messages };
  if (session) record.session = session;
  now = int(random, 0, 2_000_000_000_000);
  const startEvent = ids.createEventId();
  const startTurn = ids.createTurnId();
  const out = restore.hydrateConversationEvents(JSON.parse(JSON.stringify(record)));
  cases.push({ shape, now, nextEvent: startEvent + 1, nextTurn: startTurn + 1, record, out, after: [ids.createEventId(), ids.createTurnId()] });
}

writeGolden("core", "session_catalog_hydrate.json", { cases });

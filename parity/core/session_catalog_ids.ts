/**
 * Goldens for `session/eventIds.ts`: the identity counters (create, advance past restored
 * events), the provider migration notice, the startup static events and the initial auth
 * status. The reference's counters are process-wide, so each case records the ids it started
 * from (by drawing one of each) and the Rust test starts its own counters there.
 * `Date.now()` is fixed per case.
 */
import { int, isolate, load, pick, rng, writeGolden } from "../lib.ts";
import { text } from "./session_model_corpus.ts";

isolate();
const ids = await load("src/session/eventIds.ts");
const lifecycle = await load("src/session/chatLifecycle.ts");
const runtimeConfig = await load("src/config/runtimeConfig.ts");

const random = rng(2026_12_17_01);
let now = 1_700_000_000_123;
Date.now = () => now;

const PROVIDERS = ["openai", "anthropic", "google", "mistral", "local", "codexa-native", "codexa-cupy"];
const runtime = runtimeConfig.resolveRuntimeConfig(runtimeConfig.DEFAULT_RUNTIME_CONFIG);

const BIG = [0, 1, 2, 7, 99, 1000, 2 ** 31, 2 ** 40, 9_000_000_000_000_000];

function event(): Record<string, unknown> {
  const id = random() < 0.3 ? pick(random, BIG) : int(random, -5, 5000);
  const turnId = random() < 0.3 ? pick(random, BIG) : int(random, -3, 300);
  const createdAt = int(random, 0, 2_000_000_000_000);
  const roll = random();
  if (roll < 0.25) return { id, type: "user", createdAt, prompt: text(random), turnId };
  if (roll < 0.45) return { id, type: "assistant", createdAt, content: text(random), contentChunks: [], turnId };
  if (roll < 0.6) return { id, type: pick(random, ["system", "error"]), createdAt, title: text(random), content: text(random) };
  if (roll < 0.75) {
    return { id, type: "shell", createdAt, command: text(random), lines: [], stderrLines: [], status: "completed", exitCode: 0, durationMs: 3 };
  }
  const run = lifecycle.createRunEvent({
    id,
    turnId,
    backendId: "codex-subprocess",
    backendLabel: "Codex",
    runtime,
    prompt: text(random),
    startedAtMs: createdAt,
  });
  return run;
}

// ─── Counters ─────────────────────────────────────────────────────────────────

const counters: unknown[] = [];
for (let index = 0; index < 400; index += 1) {
  const startEvent = ids.createEventId();
  const startTurn = ids.createTurnId();
  const steps: Record<string, unknown>[] = [];
  for (let step = 0, count = int(random, 1, 9); step < count; step += 1) {
    const roll = random();
    if (roll < 0.35) steps.push({ op: "event", out: ids.createEventId() });
    else if (roll < 0.6) steps.push({ op: "turn", out: ids.createTurnId() });
    else {
      const events = Array.from({ length: int(random, 0, 5) }, event);
      ids.advanceIdsPast(events);
      steps.push({ op: "advance", events });
    }
  }
  counters.push({ nextEvent: startEvent + 1, nextTurn: startTurn + 1, steps, after: [ids.createEventId(), ids.createTurnId()] });
}

// ─── Migration notices ────────────────────────────────────────────────────────

const DEPRECATED = ["gemini", "openai", "anthropic", "google", "local", "codexa-native", "mistral", "", "x", "weird\u001b[31m\tid\u0007", "Tab\tId", "你好"];
const LABELS = [undefined, null, "Custom", "", "Tab\tLabel\u001b[0m", "\u001b]0;t\u0007Title", "Mistral Vibe CLI"];
const notices: unknown[] = [];
for (let index = 0; index < 120; index += 1) {
  const notice = random() < 0.12 ? undefined : { deprecatedProviderId: pick(random, DEPRECATED), revertedProviderId: pick(random, PROVIDERS) };
  const label = pick(random, LABELS);
  now = int(random, 0, 2_000_000_000_000);
  const startEvent = ids.createEventId();
  const startTurn = ids.createTurnId();
  const out = label === undefined ? ids.createProviderMigrationNoticeEvent(notice) : ids.createProviderMigrationNoticeEvent(notice, label);
  notices.push({ now, nextEvent: startEvent + 1, nextTurn: startTurn + 1, notice: notice ?? null, label: label ?? null, labelGiven: label !== undefined, out, after: ids.createEventId() });
}

// ─── Startup events ───────────────────────────────────────────────────────────

const startup: unknown[] = [];
for (let index = 0; index < 60; index += 1) {
  const config: Record<string, unknown> = {};
  const roll = random();
  if (roll < 0.35) config.googleMigrationRequired = true;
  else if (roll < 0.45) config.googleMigrationRequired = false;
  if (random() < 0.6) config.migrationNotice = { deprecatedProviderId: pick(random, DEPRECATED), revertedProviderId: pick(random, PROVIDERS) };
  now = int(random, 0, 2_000_000_000_000);
  const startEvent = ids.createEventId();
  const startTurn = ids.createTurnId();
  const out = ids.createStartupStaticEvents({ providerWorkspaceConfig: config });
  startup.push({ now, nextEvent: startEvent + 1, nextTurn: startTurn + 1, config, out, after: ids.createEventId() });
}

writeGolden("core", "session_catalog_ids.json", { counters, notices, startup, auth: ids.createInitialAuthStatus() });

/**
 * Goldens for the selection coordinator (`selectionCoordinator.ts`): seeded sequences of
 * operations (begin, local begin/update/bind, navigate, finish, commit, reject, validate,
 * cancel, time passing), each followed by the coordinator's whole observable state: the
 * revision snapshot, ownership of every attempt so far, every connection/model pair's
 * evidence, revision and retry delay, and how many times listeners were told.
 *
 * `Date.now` is replaced by a controlled clock so retry delays are reproducible. Failures
 * are produced by the reference's classifier and stored whole, so the Rust side replays the
 * same failure records.
 */
import { int, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const { SelectionCoordinator } = await load("src/core/models/selectionCoordinator.ts");
const { classifyProviderFailure } = await load("src/core/providerRuntime/failures.ts");

let now = 1_700_000_000_000;
Date.now = () => now;

const MESSAGES = [
  "Authentication expired",
  "HTTP 429",
  "Quota exhausted",
  "ECONNRESET",
  "HTTP 503",
  "Model withdrawn is unavailable",
  "model_not_found: gpt-x",
  "The model `x` does not exist",
  "Unknown error",
  "HTTP 400 invalid model configuration",
];
const failures: unknown[] = MESSAGES.map((message) => classifyProviderFailure(message));
for (const retryAfterMs of [0, -5, 1500, 60_000]) {
  failures.push({ ...classifyProviderFailure("HTTP 429"), retryAfterMs });
  failures.push({ ...classifyProviderFailure("Model x is unavailable"), retryAfterMs });
}

const PROVIDERS = [
  ["openai", "codex-cli-auth"],
  ["anthropic", "claude-code-auth"],
  ["google", "antigravity-cli-auth"],
  ["mistral", "mistral-vibe-cli-auth"],
  ["local", "local-openai-compatible"],
] as const;
const CONNECTIONS = ["account-a", "account-b", '["x"]'];
const MODELS = ["x", "y", "", "😀"];
const PHASES = ["checking", "picking", "failed", "validating"];
const CONFIGS = [
  {},
  { baseUrl: "http://127.0.0.1:1234/v1" },
  { enabled: false, apiKey: "k", localBackend: "unsloth" },
];

function route(random: () => number): Record<string, unknown> {
  const [providerId, backendKind] = pick(random, PROVIDERS);
  const result: Record<string, unknown> = {
    providerId,
    modelId: pick(random, MODELS),
    backendKind,
  };
  if (random() < 0.2) result.reasoning = pick(random, ["high", "low"]);
  return result;
}

function sequence(seed: number) {
  const random = rng(seed);
  now = 1_700_000_000_000;
  const state = new SelectionCoordinator();
  let heard = 0;
  let unsubscribe: (() => void) | null = state.subscribe(() => heard++);
  // biome-ignore lint/suspicious/noExplicitAny: reference objects are untyped here.
  const transitions: any[] = [];
  const steps: unknown[] = [];
  const pickTransition = () =>
    transitions.length ? int(random, 0, transitions.length - 1) : -1;
  for (let step = 0; step < 30; step++) {
    const roll = random();
    let op: Record<string, unknown>;
    let result: unknown = null;
    if (roll < 0.14) {
      const r = route(random);
      const connection = pick(random, CONNECTIONS);
      op = { op: "begin", route: r, connection };
      const transition = state.begin(r, connection);
      transitions.push(transition);
      result = [transition.id, transition.navigation];
    } else if (roll < 0.2) {
      const backend = pick(random, ["lm-studio", "unsloth"]);
      const connection = pick(random, CONNECTIONS);
      const config = pick(random, CONFIGS);
      op = { op: "beginLocal", backend, connection, config };
      const transition = state.beginLocal(backend, connection, config);
      transitions.push(transition);
      result = [transition.id, transition.navigation];
    } else if (roll < 0.27) {
      const index = pickTransition();
      const changes: Record<string, unknown> = {};
      if (random() < 0.7) changes.phase = pick(random, PHASES);
      if (random() < 0.4) changes.message = pick(random, ["Loading", "", "失败", null]);
      if (random() < 0.3) changes.retryable = pick(random, [true, false, null]);
      if (random() < 0.3) changes.checkedAt = pick(random, [1, 1_700_000_000_123, null]);
      if (random() < 0.15) changes.config = pick(random, CONFIGS);
      op = { op: "updateLocal", transition: index, changes };
      if (index >= 0) {
        const applied: Record<string, unknown> = {};
        for (const [key, value] of Object.entries(changes))
          applied[key] = value === null ? undefined : value;
        state.updateLocal(transitions[index], applied);
      }
    } else if (roll < 0.33) {
      const index = pickTransition();
      const model = pick(random, MODELS);
      const backend = pick(random, ["lm-studio", "unsloth"]);
      op = { op: "bindLocalModel", transition: index, modelId: model, backend };
      if (index >= 0)
        state.bindLocalModel(transitions[index], {
          providerId: "local",
          localBackend: backend,
          modelId: model,
          backendKind: "local-openai-compatible",
        });
    } else if (roll < 0.4) {
      const provider = random() < 0.3 ? undefined : pick(random, PROVIDERS)[0];
      op = { op: "navigate", providerId: provider ?? null };
      state.navigate(provider);
    } else if (roll < 0.46) {
      const index = pickTransition();
      op = { op: "finish", transition: index };
      if (index >= 0) state.finish(transitions[index]);
    } else if (roll < 0.58) {
      const index = pickTransition();
      op = { op: "commit", transition: index };
      if (index >= 0) result = state.commit(transitions[index]);
    } else if (roll < 0.74) {
      const connection = pick(random, CONNECTIONS);
      const model = pick(random, MODELS);
      const failure = int(random, 0, failures.length - 1);
      const revisionRoll = random();
      const revision =
        revisionRoll < 0.6
          ? undefined
          : revisionRoll < 0.8
            ? state.revision(connection, model)
            : int(random, 0, 3);
      op = { op: "reject", connection, model, failure, revision: revision ?? null };
      state.reject(connection, model, failures[failure], revision);
    } else if (roll < 0.86) {
      const r = route(random);
      const connection = pick(random, CONNECTIONS);
      const revisionRoll = random();
      const revision =
        revisionRoll < 0.6
          ? undefined
          : revisionRoll < 0.8
            ? state.revision(connection, r.modelId as string)
            : int(random, 0, 3);
      op = { op: "validate", connection, route: r, revision: revision ?? null };
      state.validate(connection, r, revision);
    } else if (roll < 0.91) {
      op = { op: "cancel" };
      state.cancel();
    } else if (roll < 0.98) {
      const ms = pick(random, [1, 500, 1500, 30_000, 120_000]);
      op = { op: "advance", ms };
      now += ms;
    } else {
      op = { op: "unsubscribe" };
      result = unsubscribe ? unsubscribe() : null;
      unsubscribe = null;
    }
    const pairs: unknown[] = [];
    for (const connection of CONNECTIONS)
      for (const model of MODELS)
        pairs.push([
          state.state(connection, model) ?? null,
          state.revision(connection, model),
          state.retryDelay(connection, model),
        ]);
    // A deep copy now: the reference mutates attempts in place after this step.
    steps.push(structuredClone({
      op,
      result,
      version: state.getSnapshot(),
      heard,
      navigation: state.navigationToken,
      selectedProviderId: state.selectedProviderId,
      candidate: state.candidate ? transitions.indexOf(state.candidate) : null,
      committedLocal: state.committedLocal,
      lastValidatedRoute: state.lastValidatedRoute,
      interactiveSelection: state.interactiveSelection,
      transitions: transitions.map((transition) => ({
        current: state.isCurrent(transition),
        owns: state.ownsNavigation(transition),
        aborted: transition.signal.aborted,
        route: transition.route,
        modelGeneration: transition.modelGeneration ?? null,
        local: transition.local ?? null,
      })),
      pairs,
    }));
  }
  return { seed, steps };
}

writeGolden("core", "models_coordinator.json", {
  runtime: runtimeInfo(),
  connections: CONNECTIONS,
  models: MODELS,
  failures,
  sequences: Array.from({ length: 90 }, (_, index) => sequence(9000 + index)),
});

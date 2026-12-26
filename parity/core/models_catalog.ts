/**
 * Goldens for the model catalog (`modelCatalog.ts`).
 *
 * `models_catalog_keys.json`: connection identities from `catalogContextKey` and
 * `providerConnectionKey` over generated environments, settings and sign-in files. The salt
 * is random per process in the reference; here `randomBytes` returns zeros (for the Local
 * connection identity too), so the Rust side replays the digests with a zero salt. Files are
 * served from an in-memory map at fixed paths under `/parity`, so no file of this machine is
 * read and the goldens hold no path of it. The environment is replaced whole, with names
 * inserted in sorted order, which is the order the Rust environment lists them.
 *
 * `models_catalog_sequences.json`: seeded sequences of refreshes (answered at once, failing,
 * or left pending until a later step answers them), caller cancellations, time passing,
 * amendments, invalidation, cancellation and shutdown, over generated discovery results with
 * duplicate ids, fallback-only lists, failures and retry hints. After every step it records
 * which refreshes have settled and what they answered, every provider's published list with
 * an identity number (equal numbers mean the very same publication), the resource counts,
 * and the lists listeners heard.
 */
import { mock } from "bun:test";
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

isolate();
const realCrypto = await import("node:crypto");
mock.module("node:crypto", () => ({
  ...realCrypto,
  default: realCrypto,
  randomBytes: (size: number) => Buffer.alloc(size),
}));
const realFs = await import("node:fs");
const files = new Map<string, string | "directory">();
const realRead = realFs.readFileSync;
const readFileSync = (path: unknown, options?: unknown) => {
  const name = String(path);
  if (!name.startsWith("/parity/")) return realRead(path as never, options as never);
  const entry = files.get(name);
  if (entry === undefined) throw new Error(`ENOENT: no such file or directory, open '${name}'`);
  if (entry === "directory") throw new Error("EISDIR: illegal operation on a directory, read");
  return options ? entry : Buffer.from(entry);
};
mock.module("node:fs", () => ({ ...realFs, readFileSync, default: { ...realFs, readFileSync } }));

const catalogModule = await load("src/core/models/modelCatalog.ts");
const { catalogContextKey, providerConnectionKey, ModelCatalog } = catalogModule;

const random = rng(20261209);
const chance = (p: number) => random() < p;

function setEnv(env: Record<string, string>): void {
  for (const key of Object.keys(process.env)) delete process.env[key];
  for (const key of Object.keys(env).sort()) process.env[key] = env[key] as string;
}

// ── Connection identities ────────────────────────────────────────────────────────────────
const HOME = "/parity/home";
const CWDS = ["/parity/project", "/parity/other", "/parity/项目"];
const FILE_PATHS = [
  "/parity/home/.codex/auth.json",
  "/parity/codex/auth.json",
  "/parity/home/.claude/.credentials.json",
  "/parity/home/.claude/settings.json",
  "/parity/claude/settings.json",
  "/parity/project/.claude/settings.json",
  "/parity/project/.claude/settings.local.json",
  "/parity/home/.vibe/config.toml",
  "/parity/home/.vibe/.env",
  "/parity/vibe/config.toml",
  "/parity/project/.vibe/.env",
  "/parity/home/.gemini/antigravity-cli/settings.json",
];
const CONTENTS = ["", "{}", '{"token":"a"}', '{"token":"b"}', "MISTRAL_API_KEY=x\n", "😀 日本", "directory"];

const OPTIONAL_ENV: [string, string[]][] = [
  ["CODEX_HOME", ["/parity/codex", "", "  "]],
  ["CLAUDE_CONFIG_DIR", ["/parity/claude", ""]],
  ["VIBE_HOME", ["/parity/vibe", ""]],
  ["MISTRAL_API_KEY", ["m-key", "other"]],
  ["MISTRAL_BASE_URL", ["https://api.mistral.test"]],
  ["VIBE_EXECUTABLE", ["/bin/vibe"]],
  ["CLAUDE_EXECUTABLE", ["/bin/claude"]],
  ["CODEX_EXECUTABLE", ["/bin/codex"]],
  ["AGY_EXECUTABLE", ["/bin/agy"]],
  ["PATH", ["/usr/bin:/bin", "/opt/bin"]],
  ["ANTHROPIC_BASE_URL", ["https://anthropic.test"]],
  ["ANTHROPIC_API_KEY", ["a-key"]],
  ["CLAUDE_CODE_EFFORT_LEVEL", ["high"]],
  ["CLAUDE_CODE_USE_BEDROCK", ["1"]],
  ["ANTHROPIC_DEFAULT_OPUS_MODEL", ["claude-opus-5-5", "claude-opus-4-6"]],
  ["ANTHROPIC_DEFAULT_FABLE_MODEL", ["fable-1"]],
  ["UBUME_LOCAL_BASE_URL", ["http://127.0.0.1:1234/v1", "http://localhost:8888"]],
  ["OPENAI_BASE_URL", ["https://openai.test/v1"]],
  ["OPENAI_API_KEY", ["sk-x"]],
  ["UBUME_LOCAL_API_KEY", ["local-key"]],
  ["UNSLOTH_STUDIO_URL", ["http://127.0.0.1:8888"]],
  ["UNSLOTH_API_KEY", ["u-key"]],
  ["UNRELATED", ["x", "😀"]],
];

/** A provider override with keys in the order of the Rust type. */
function override(): Record<string, unknown> | undefined {
  if (chance(0.25)) return undefined;
  const o: Record<string, unknown> = {};
  if (chance(0.15)) o.backends = { unsloth: { baseUrl: pick(random, ["http://127.0.0.1:8888", "http://x:1"]) }, ...(chance(0.5) ? { "lm-studio": { apiKey: "k" } } : {}) };
  if (chance(0.1)) o.interactionMode = pick(random, ["agent", "chat"]);
  if (chance(0.1)) o.backendKind = "antigravity-cli-auth";
  if (chance(0.3)) o.currentModel = pick(random, ["a", "b", "😀"]);
  if (chance(0.2)) o.currentReasoning = pick(random, ["high", "low"]);
  if (chance(0.15)) o.enabled = chance(0.5);
  if (chance(0.1)) o.type = "openai-compatible";
  if (chance(0.4)) o.baseUrl = pick(random, ["https://old.test/v1", "https://new.test/v1", "http://127.0.0.1:1234/v1/", "HTTP://LOCALHOST:1234"]);
  if (chance(0.1)) o.deployment = pick(random, ["local", "remote"]);
  if (chance(0.3)) o.apiKey = pick(random, ["fixture-secret", "rotated", ""]);
  if (chance(0.1)) o.pinnedModel = "p";
  if (chance(0.1)) o.defaultModel = "d";
  if (chance(0.3)) o.localBackend = pick(random, ["lm-studio", "unsloth"]);
  if (chance(0.15)) o.models = { a: { reasoningPreference: "high" } };
  if (chance(0.05)) o.command = pick(random, [null, "/bin/x"]);
  if (chance(0.05)) o.claudeCommandPath = "/bin/claude";
  if (chance(0.05)) o.apiTimeoutMs = 30000;
  return o;
}

const PROVIDERS = ["openai", "anthropic", "google", "mistral", "local", "codexa-native"];
const keyCases = Array.from({ length: 700 }, () => {
  const env: Record<string, string> = { HOME, USERPROFILE: HOME };
  for (const [name, values] of OPTIONAL_ENV) if (chance(0.25)) env[name] = pick(random, values);
  const fileMap: Record<string, string> = {};
  for (const path of FILE_PATHS) if (chance(0.3)) fileMap[path] = pick(random, CONTENTS);
  setEnv(env);
  files.clear();
  for (const [path, text] of Object.entries(fileMap)) files.set(path, text);
  const provider = pick(random, PROVIDERS);
  const context: Record<string, unknown> = { cwd: pick(random, CWDS) };
  const providerConfig = override();
  if (providerConfig) context.providerConfig = providerConfig;
  if (chance(0.3)) context.localConfig = chance(0.2) ? null : override() ?? {};
  if (chance(0.3)) context.localBackend = pick(random, ["lm-studio", "unsloth"]);
  const workspace: Record<string, unknown> = {};
  if (chance(0.7)) {
    const providers: Record<string, unknown> = {};
    for (const id of PROVIDERS) if (chance(0.4)) providers[id] = override() ?? {};
    workspace.providers = providers;
  }
  const routeLocalBackend = chance(0.4) ? pick(random, ["lm-studio", "unsloth"]) : undefined;
  return {
    env,
    files: fileMap,
    provider,
    context,
    key: catalogContextKey(provider, context),
    workspace,
    routeLocalBackend: routeLocalBackend ?? null,
    connectionKey: providerConnectionKey(provider, {
      cwd: context.cwd,
      config: workspace,
      routeLocalBackend,
    }),
  };
});
writeGolden("core", "models_catalog_keys.json", { runtime: runtimeInfo(), home: HOME, cases: keyCases });

// ── Refresh sequences ────────────────────────────────────────────────────────────────────
setEnv({ HOME, USERPROFILE: HOME });
files.clear();

const SEQUENCE_PROVIDERS = [
  ["mistral", "mistral-vibe-cli-auth"],
  ["anthropic", "claude-code-auth"],
  ["local", "local-openai-compatible"],
  ["openai", "codex-cli-auth"],
] as const;
const MODEL_IDS = ["one", "two", "three", "😀", "vendor/model", ""];

function model(): Record<string, unknown> {
  const id = pick(random, MODEL_IDS);
  const m: Record<string, unknown> = {};
  if (chance(0.15)) m.available = pick(random, [true, false, null]);
  m.id = id;
  m.modelId = chance(0.85) ? id : pick(random, MODEL_IDS);
  m.label = chance(0.7) ? id : pick(random, ["Label", "日本語", ""]);
  m.description = chance(0.6) ? null : "desc";
  m.defaultReasoningLevel = chance(0.6) ? null : "high";
  m.supportedReasoningLevels = chance(0.6) ? null : [{ id: "low", label: "Low", description: null }];
  const source = random();
  if (source < 0.55) m.source = "discovered";
  else if (source < 0.8) m.source = "fallback";
  else if (source < 0.9) m.source = "config";
  if (chance(0.1)) m.verifiedAt = 5;
  if (chance(0.1)) m.providerId = "openai";
  return m;
}

function result(providerId: string, backendKind: string): Record<string, unknown> {
  const r: Record<string, unknown> = {};
  if (chance(0.15)) r.complete = chance(0.5);
  r.status = chance(0.8) ? "ready" : "not-configured";
  r.providerId = chance(0.9) ? providerId : "mistral";
  r.backendKind = backendKind;
  r.models = Array.from({ length: int(random, 0, 4) }, model);
  if (chance(0.2)) r.message = pick(random, ["failure", "Sign in required", ""]);
  if (chance(0.3))
    r.diagnostics = chance(0.4)
      ? { refreshFailed: pick(random, [true, false, "true"]) }
      : { retryAfterMs: pick(random, [10000, "2500", " 0x10 ", true, false, null, "abc", -100, 0, ""]) };
  if (chance(0.1)) r.freshness = pick(random, ["verified", "unverified"]);
  if (chance(0.15)) r.refreshState = pick(random, ["auth-required", "unavailable", "failed", "cached"]);
  if (chance(0.1)) r.verifiedAt = 77;
  return r;
}

async function sequence(seed: number) {
  let now = 1_000;
  const catalog = new ModelCatalog(() => now, 60_000);
  const heard: string[] = [];
  const unsubscribe = catalog.subscribe((provider: string, snapshot: unknown) =>
    heard.push(JSON.stringify([provider, snapshot])),
  );
  const deferred: { resolve?: (value: unknown) => void; reject?: (error: unknown) => void }[] = [];
  const callers: AbortController[] = [new AbortController(), new AbortController()];
  const refreshes: { promise: Promise<unknown>; settled: boolean; value?: unknown }[] = [];
  const identities = new Map<object, number>();
  // A publication's identity number, with its content the first time it is seen.
  const identity = (value: unknown): unknown[] | null => {
    if (!value || typeof value !== "object") return null;
    if (identities.has(value)) return [identities.get(value)];
    identities.set(value, identities.size);
    return [identities.size - 1, value];
  };
  const reported = new Set<number>();
  const captured: unknown[] = [];
  let amendments = 0;
  const steps: unknown[] = [];
  const context = (provider: string) => {
    const c: Record<string, unknown> = { cwd: chance(0.85) ? "/parity/project" : "/parity/other" };
    if (provider === "local") {
      if (chance(0.5)) c.localConfig = pick(random, [{}, { baseUrl: "http://127.0.0.1:1234/v1" }, { baseUrl: "http://127.0.0.1:9999/v1" }, null]);
      if (chance(0.3)) c.localBackend = pick(random, ["lm-studio", "unsloth"]);
    } else if (chance(0.5)) {
      c.providerConfig = pick(random, [{}, { baseUrl: "https://old.test/v1" }, { baseUrl: "https://new.test/v1" }, { currentModel: "two" }]);
    }
    return c;
  };
  for (let step = 0; step < 24; step++) {
    const roll = random();
    let op: Record<string, unknown>;
    let answer: unknown = null;
    const [provider, backendKind] = pick(random, SEQUENCE_PROVIDERS);
    if (roll < 0.4) {
      const ctx = context(provider);
      const force = chance(0.3);
      const signal = chance(0.25) ? int(random, 0, callers.length - 1) : null;
      const behaviorRoll = random();
      const behavior =
        behaviorRoll < 0.4
          ? { kind: "result", value: result(provider, backendKind) }
          : behaviorRoll < 0.5
            ? { kind: "throw" }
            : behaviorRoll < 0.58
              ? { kind: "none" }
              : { kind: "deferred", index: deferred.length };
      if (behavior.kind === "deferred") deferred.push({});
      const discover = result(provider, backendKind);
      op = { op: "refresh", provider, backendKind, context: ctx, force, signal, behavior, discover };
      const runtime: Record<string, unknown> = {
        providerId: provider,
        label: provider,
        backendKind,
        routeAvailable: true,
        routeStatus: "test",
        launchAvailable: true,
        discoverModels: () => structuredClone(discover),
      };
      if (behavior.kind !== "none")
        runtime.refreshModels = () => {
          if (behavior.kind === "result") return Promise.resolve(structuredClone(behavior.value));
          if (behavior.kind === "throw") return Promise.reject(new Error("adapter failed"));
          const slot = deferred[behavior.index as number] as (typeof deferred)[number];
          return new Promise((resolve, reject) => {
            slot.resolve = resolve;
            slot.reject = reject;
          });
        };
      const fullContext = {
        ...ctx,
        ...(force ? { forceRefresh: true } : {}),
        ...(signal === null ? {} : { signal: (callers[signal] as AbortController).signal }),
      };
      const promise = catalog.refresh(runtime, fullContext);
      const sharedWith = refreshes.findIndex((entry) => entry.promise === promise);
      const record = { promise, settled: false as boolean, value: undefined as unknown };
      promise.then((value: unknown) => {
        record.settled = true;
        record.value = value;
      });
      refreshes.push(record);
      answer = sharedWith;
    } else if (roll < 0.52) {
      const index = deferred.length ? int(random, 0, deferred.length - 1) : -1;
      const value = result(provider, backendKind);
      op = { op: "resolve", index, value };
      deferred[index]?.resolve?.(structuredClone(value));
    } else if (roll < 0.56) {
      const index = deferred.length ? int(random, 0, deferred.length - 1) : -1;
      op = { op: "reject", index };
      deferred[index]?.reject?.(new Error("late failure"));
    } else if (roll < 0.6) {
      const index = int(random, 0, callers.length - 1);
      op = { op: "abortCaller", index };
      (callers[index] as AbortController).abort();
      callers[index] = new AbortController();
    } else if (roll < 0.68) {
      const ms = pick(random, [1, 4_999, 5_000, 10_000, 30_000, 300_000]);
      op = { op: "advance", ms };
      now += ms;
    } else if (roll < 0.74) {
      const id = pick(random, MODEL_IDS);
      // biome-ignore lint/suspicious/noExplicitAny: reference snapshots are untyped here.
      const found = catalog.get(provider)?.models.find((m: any) => m.modelId === id);
      op = { op: "capture", provider, modelId: id };
      captured.push(found ?? null);
      answer = found ? captured.length - 1 : null;
    } else if (roll < 0.82) {
      const id = pick(random, MODEL_IDS);
      const expectedRoll = random();
      const expected = expectedRoll < 0.4 || !captured.length ? null : int(random, 0, captured.length - 1);
      op = { op: "amend", provider, modelId: id, expected };
      amendments++;
      const label = `amended-${amendments}`;
      answer = catalog.amendModel(
        provider,
        id,
        // biome-ignore lint/suspicious/noExplicitAny: reference models are untyped here.
        (m: any) => ({ ...m, label }),
        expected === null ? undefined : (captured[expected] ?? undefined),
      );
    } else if (roll < 0.86) {
      const ctx = context(provider);
      op = { op: "getForContext", provider, context: ctx };
      const found = catalog.getForContext(provider, ctx);
      answer = found ? identity(found) : null;
    } else if (roll < 0.9) {
      op = { op: "invalidate", provider };
      catalog.invalidate(provider);
    } else if (roll < 0.96) {
      const except = chance(0.5) ? context(provider) : null;
      op = { op: "cancelPending", provider, except };
      catalog.cancelPending(provider, except ?? undefined);
    } else {
      op = { op: "dispose" };
      catalog.dispose();
    }
    await new Promise((done) => setTimeout(done, 0));
    await new Promise((done) => setTimeout(done, 0));
    const lists: Record<string, unknown> = {};
    for (const [id] of SEQUENCE_PROVIDERS) {
      const snapshot = catalog.get(id);
      lists[id] = snapshot ? identity(snapshot) : null;
    }
    steps.push(
      structuredClone({
        op,
        answer,
        settled: refreshes.flatMap((entry, index) => {
          if (!entry.settled || reported.has(index)) return [];
          reported.add(index);
          return [[index, identity(entry.value)]];
        }),
        lists,
        diagnostics: catalog.getDiagnostics(),
        heard: heard.splice(0).sort(),
      }),
    );
  }
  catalog.dispose();
  unsubscribe();
  await new Promise((done) => setTimeout(done, 0));
  return { seed, steps };
}

const sequences = [];
for (let index = 0; index < 120; index++) sequences.push(await sequence(4000 + index));
writeGolden("core", "models_catalog_sequences.json", { runtime: runtimeInfo(), sequences });
process.exit(0);

/**
 * Goldens for `ubume_core::provider_runtime::local_backends`: the LM Studio management API
 * root, the two LM Studio model-list shapes, model-info and model-list requests, and the
 * Unsloth Studio connection (address normalization, key checks, live status, the loopback
 * identity proof, the credential cache and the Studio secret database).
 *
 * Requests go to a scripted loopback server (`local_lib.ts`); every request the reference
 * sends is recorded with its method, URL and Authorization header. Ports are written as
 * `{PORT}` (the server) and `{CLOSED}` (nothing listening); each Unsloth scenario's home
 * folder is `{HOME}`.
 */
import { Database } from "bun:sqlite";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { type Route, report, startServer, unport } from "./local_lib.ts";

const ROOT = isolate();
const backends = await load("src/core/providerRuntime/localBackends.ts");
const server = await startServer();
const random = rng(20261216);
const chance = (p: number) => random() < p;

// ─── The management API root ────────────────────────────────────────────────────────────────

const URLS = [
  "http://localhost:1234/v1",
  "http://localhost:1234/v1/",
  "http://my-server.local:8080/api/v1",
  "not-a-url",
  "",
  "   ",
  "https://LM.Example.COM:443/v1",
  "http://127.0.0.1:80/v1",
  "http://[::1]:1234/v1",
  "http://[::FFFF:127.0.0.1]/v1",
  "foo://bar/v1",
  "file:///tmp/x",
  "blob:https://a.example/x",
  "http://üñí.example/v1",
  "http://user:pass@host:99/v1?x=1#y",
  "  http://localhost:1234/v1  ",
  "http://localhost:99999/v1",
  "http://0x7f.1/v1",
  "HTTP://LOCALHOST/V1",
  "mailto:someone@example.com",
  "http://a b/v1",
  "http://host/%zz",
  "data:text/plain,hi",
  "ws://localhost:1234/v1",
];
const derive = URLS.map((input) => ({ input, output: backends.deriveLmStudioApiRoot(input) }));

// ─── Model-list shapes ──────────────────────────────────────────────────────────────────────

const STRINGS = ["qwen/qwen3", "", "  ", " padded ", "Ünïcødé/模型", "🦙-7b", "a\nb", "embedding"];
const NUMBERS = [0, 1, -1, 4096, 8192.5, 262144, 1e21, -0, 2 ** 53];
function anyScalar(): unknown {
  return pick(random, [
    () => pick(random, STRINGS),
    () => pick(random, NUMBERS),
    () => chance(0.5),
    () => null,
    () => [pick(random, STRINGS), pick(random, NUMBERS)],
    () => ({ nested: pick(random, STRINGS) }),
  ])();
}
function maybe(object: Record<string, unknown>, key: string, value: () => unknown, p = 0.6) {
  if (chance(p)) object[key] = value();
}
function v1Model(): unknown {
  if (chance(0.08)) return anyScalar();
  const model: Record<string, unknown> = {};
  maybe(model, "type", () => pick(random, ["llm", "llm", "llm", "embedding", "vlm", 7, null]), 0.9);
  maybe(model, "key", () => (chance(0.85) ? pick(random, STRINGS) : anyScalar()), 0.92);
  maybe(model, "max_context_length", () => (chance(0.8) ? pick(random, NUMBERS) : anyScalar()));
  maybe(model, "capabilities", () =>
    chance(0.8)
      ? {
          ...(chance(0.7) ? { trained_for_tool_use: chance(0.8) ? chance(0.5) : anyScalar() } : {}),
          ...(chance(0.7) ? { vision: chance(0.8) ? chance(0.5) : anyScalar() } : {}),
        }
      : anyScalar(),
  );
  maybe(model, "loaded_instances", () =>
    chance(0.85)
      ? Array.from({ length: int(random, 0, 3) }, () =>
          chance(0.85)
            ? {
                ...(chance(0.9) ? { id: chance(0.85) ? pick(random, STRINGS) : anyScalar() } : {}),
                ...(chance(0.7)
                  ? {
                      config: chance(0.85)
                        ? { context_length: chance(0.8) ? pick(random, NUMBERS) : anyScalar() }
                        : anyScalar(),
                    }
                  : {}),
              }
            : anyScalar(),
        )
      : anyScalar(),
  );
  maybe(model, "display_name", () => pick(random, STRINGS), 0.3);
  return model;
}
function dataModel(): unknown {
  if (chance(0.08)) return anyScalar();
  const model: Record<string, unknown> = {};
  maybe(model, "id", () => (chance(0.85) ? pick(random, STRINGS) : anyScalar()), 0.93);
  for (const key of ["object", "publisher", "arch", "compatibility_type", "quantization", "state"])
    maybe(model, key, () => (chance(0.8) ? pick(random, [...STRINGS, "loaded", "not-loaded"]) : anyScalar()), 0.5);
  maybe(model, "type", () =>
    pick(random, ["llm", "vlm", "embedding", "embeddings", "decision", "drafter", ["embedding"], ["embedding", "x"], null, 3]),
  );
  maybe(model, "max_context_length", () => (chance(0.8) ? pick(random, NUMBERS) : anyScalar()), 0.5);
  maybe(model, "loaded_context_length", () => (chance(0.8) ? pick(random, NUMBERS) : anyScalar()), 0.5);
  maybe(model, "capabilities", () =>
    chance(0.8) ? Array.from({ length: int(random, 0, 3) }, () => anyScalar()) : anyScalar(),
  );
  maybe(model, "supports_tool_calls", () => chance(0.5), 0.2);
  if (chance(0.1)) model["7"] = "numeric key";
  return model;
}
function body(): unknown {
  const roll = random();
  if (roll < 0.42) {
    const value: Record<string, unknown> = { models: Array.from({ length: int(random, 0, 4) }, v1Model) };
    if (chance(0.2)) value.data = Array.from({ length: int(random, 0, 2) }, dataModel);
    return value;
  }
  if (roll < 0.85) {
    const value: Record<string, unknown> = { data: Array.from({ length: int(random, 0, 4) }, dataModel) };
    maybe(value, "object", () => pick(random, ["list", "", 5, null]));
    if (chance(0.1)) value.models = pick(random, ["x", null, { a: 1 }]);
    return value;
  }
  return pick(random, [null, [], [{ id: "x" }], "text", 3, {}, { data: "x" }, { models: null, data: null }]);
}
const list = (result: { data: unknown[]; object?: string } | null) =>
  result === null ? null : { object: result.object ?? null, data: result.data };
const parse = Array.from({ length: 700 }, () => {
  const input = body();
  return { input, output: list(backends.parseLmStudioModelsResponse(input)) };
});

// ─── Requests ───────────────────────────────────────────────────────────────────────────────

const BASE = "http://127.0.0.1:{PORT}";
const LOCALHOST = "http://localhost:{PORT}";
const CLOSED = "http://127.0.0.1:{CLOSED}";

function jsonReply(value: unknown, status = 200) {
  return { status, contentType: "application/json", body: JSON.stringify(value) };
}
function textReply(text: string, status = 200) {
  return { status, contentType: "text/plain", body: text };
}
const ODD_BODIES = ["", "   ", "not json{{{", "﻿", "null", "[1,2]", '"text"', "{\"id\":"];
function oddReply(status = 200) {
  const text = pick(random, ODD_BODIES);
  return chance(0.15) ? { status, body: "{\"partial\":", mode: "drop" as const } : textReply(text, status);
}
const STATUSES = [200, 200, 200, 201, 204, 301, 302, 400, 401, 403, 404, 405, 429, 500, 501, 503];
/** A status that is usually a success, so the success paths get most of the corpus. */
const status = (ok = 0.6) => (chance(ok) ? 200 : pick(random, STATUSES));

async function run<T>(routes: Record<string, Route>, action: () => Promise<T>) {
  server.setRoutes(report(routes, server));
  server.take();
  let outcome: { result: unknown } | { error: string };
  try {
    outcome = { result: await action() };
  } catch (error) {
    outcome = { error: error instanceof Error ? error.message : String(error) };
  }
  return unport({ requests: server.take(), ...outcome }, server);
}

const MODEL_IDS = ["google/gemma-4-26b-a4b", "plain", "with space", "q?x=1&y=#z", "ü/模型", "🦙", "a%2Fb", "-_.!~*'()"];
const info = [];
for (let index = 0; index < 100; index += 1) {
  const modelId = pick(random, MODEL_IDS);
  const apiRoot = pick(random, [`${BASE}/api/v0`, `${BASE}/api/v0/`, `${CLOSED}/api/v0`, `${LOCALHOST}/api/v0`]);
  const apiKey = pick(random, [undefined, "", "secret", "  spaced "]);
  const path = new URL(`/api/v0/models/${encodeURIComponent(modelId)}`, "http://x").pathname;
  const code = status();
  const reply = chance(0.6)
    ? jsonReply(chance(0.8) ? { id: modelId, object: "model", state: pick(random, ["loaded", "not-loaded"]), n: 1 } : dataModel(), code)
    : oddReply(code);
  const routes: Record<string, Route> = { [path]: reply };
  const outcome = await run(routes, () =>
    backends.fetchLmStudioModelInfo(report({ apiRoot, modelId, apiKey }, server)),
  );
  info.push({ apiRoot, modelId, apiKey: apiKey ?? null, routes, ...outcome });
}

function managementReply(kind: "v1" | "v0"): Route {
  const code = status(0.55);
  if (chance(0.2)) return oddReply(code);
  const payload = kind === "v1" && chance(0.7) ? { models: Array.from({ length: int(random, 0, 3) }, v1Model) } : body();
  return jsonReply(payload, code);
}
const models = [];
for (let index = 0; index < 260; index += 1) {
  const host = pick(random, [BASE, BASE, BASE, LOCALHOST, CLOSED]);
  const apiRoot = pick(random, [`${host}/api/v0`, `${host}/api/v0`, `${host}/api/v1`, `${host}/custom`]);
  const preferV1 = pick(random, [true, true, false, undefined]);
  const apiKey = pick(random, [undefined, "", "private-token"]);
  const routes: Record<string, Route> = {};
  if (chance(0.85)) routes["/api/v1/models"] = managementReply("v1");
  if (chance(0.85)) routes["/api/v0/models"] = managementReply("v0");
  if (chance(0.2)) routes["/custom/models"] = managementReply("v0");
  const outcome = await run(routes, () =>
    backends.fetchLmStudioModels(report({ apiRoot, preferV1, apiKey }, server)),
  );
  const result = "result" in outcome ? { ...outcome, result: list(outcome.result as never) } : outcome;
  models.push({ apiRoot, preferV1: preferV1 ?? null, apiKey: apiKey ?? null, routes, ...result });
}

// ─── Unsloth Studio ─────────────────────────────────────────────────────────────────────────

const SECRET = "07".repeat(32);
const OTHER_SECRET = "3c".repeat(32);

function statusBody(): unknown {
  const roll = random();
  const ids = ["small", "Large-Model", "small", "  ", "", "Ornith-1.5-35B-A3B-Q4_K_M"];
  const idList = () => Array.from({ length: int(random, 0, 3) }, () => (chance(0.96) ? pick(random, ids.slice(0, 2).concat(ids.slice(5))) : pick(random, [...ids, 5, null])));
  if (roll < 0.7) {
    const status: Record<string, unknown> = {};
    if (chance(0.3)) status["1"] = "numeric";
    maybe(status, "active_model", () => (chance(0.94) ? pick(random, ["small", "Large-Model", "", "  ", "other", null]) : pick(random, [12, true, ["small"]])), 0.8);
    for (const key of ["loaded", "serving", "loading"])
      maybe(status, key, () => (chance(0.95) ? idList() : pick(random, ["small", null, 3, { a: 1 }])), 0.6);
    maybe(status, "context_length", () => pick(random, NUMBERS), 0.5);
    maybe(status, "max_context_length", () => pick(random, NUMBERS), 0.3);
    maybe(status, "supports_tools", () => (chance(0.8) ? chance(0.5) : null), 0.5);
    maybe(status, "is_vision", () => chance(0.5), 0.3);
    maybe(status, "id", () => "status-id", 0.1);
    return status;
  }
  return pick(random, [{}, { other: 1 }, [], null, "x", 5]);
}
function catalogueBody(): unknown {
  if (chance(0.15)) return pick(random, [null, [], { data: "x" }, { data: null }, "x"]);
  return {
    data: Array.from({ length: int(random, 0, 4) }, () =>
      chance(0.9)
        ? {
            ...(chance(0.92) ? { id: pick(random, ["exact", " exact ", "EXACT", "other", "", "  ", 5]) } : {}),
            ...(chance(0.7) ? { loaded: pick(random, [true, false, "true", 1]) } : {}),
            ...(chance(0.3) ? { owned_by: "unsloth" } : {}),
            ...(chance(0.1) ? { "2": "numeric" } : {}),
          }
        : anyScalar(),
    ),
  };
}
function unslothRoutes(): Record<string, Route> {
  const routes: Record<string, Route> = {};
  const statusReply = (): Route => {
    const code = pick(random, [200, 200, 200, 200, 200, 200, 401, 403, 404, 405, 501, 500, 503, 302]);
    return chance(0.08) ? oddReply(code) : jsonReply(statusBody(), code);
  };
  if (chance(0.9)) routes["/api/inference/status"] = chance(0.25) ? [statusReply(), statusReply()] : statusReply();
  if (chance(0.7)) {
    const status = pick(random, [200, 200, 200, 401, 403, 404, 500]);
    routes["/v1/models"] = chance(0.12) ? oddReply(status) : jsonReply(catalogueBody(), status);
  }
  if (chance(0.85)) {
    const identity = pick(random, ["valid", "valid", "valid", "valid", "valid", "wrong", "upper", "short", "missing", "number"] as const);
    routes["/api/auth/identity"] = chance(0.1)
      ? pick(random, [oddReply(200), { status: 302, location: "/elsewhere" }, { status: 500 }])
      : { identity, secretHex: SECRET, status: pick(random, [200, 200, 200, 201, 404]) };
  }
  return routes;
}

type DbSpec = { kind: "none" } | { kind: "garbage" } | { kind: "rows"; table: string; rows: [string, unknown][] };
function dbSpec(): DbSpec {
  const roll = random();
  if (roll < 0.2) return { kind: "none" };
  if (roll < 0.26) return { kind: "garbage" };
  const value = pick(random, [SECRET, SECRET, SECRET, SECRET, SECRET.toUpperCase(), OTHER_SECRET, "07".repeat(16), "zz".repeat(32), 42, null, { blob: "07".repeat(32) }]);
  return {
    kind: "rows",
    table: chance(0.92) ? "app_secrets" : "other_table",
    rows: chance(0.9) ? [["studio_identity_secret", value], ["other", "x"]] : [["other", SECRET]],
  };
}
function writeDb(home: string, spec: DbSpec) {
  const dir = join(home, ".unsloth", "studio", "auth");
  mkdirSync(dir, { recursive: true });
  if (spec.kind === "none") return;
  const file = join(dir, "auth.db");
  if (spec.kind === "garbage") {
    writeFileSync(file, "this is not a database");
    return;
  }
  const database = new Database(file);
  database.run(`CREATE TABLE ${spec.table} (key TEXT, value)`);
  for (const [key, value] of spec.rows) {
    const stored =
      value !== null && typeof value === "object" ? Buffer.from((value as { blob: string }).blob, "hex") : value;
    database.query(`INSERT INTO ${spec.table} (key, value) VALUES (?, ?)`).run(key, stored as never);
  }
  database.close();
}
function keyFile(rootKey: string): string | null {
  const roll = random();
  if (roll < 0.25) return null;
  const keys = () => Array.from({ length: int(random, 0, 3) }, () => pick(random, ["sk-unsloth-good", "sk-unsloth-bad", "sk-unsloth-good", "not-a-key", 5, null, ""]));
  if (roll < 0.85) {
    const entry: Record<string, unknown> = {};
    maybe(entry, "saved", () => (chance(0.85) ? keys() : "sk-unsloth-good"), 0.8);
    maybe(entry, "minted", () => (chance(0.85) ? keys() : null), 0.6);
    const servers: Record<string, unknown> = { [chance(0.9) ? rootKey : `${rootKey}/v1`]: chance(0.92) ? entry : pick(random, [null, 5, ["sk-unsloth-good"]]) };
    return JSON.stringify(chance(0.92) ? { servers } : pick(random, [{ servers: null }, { servers: "x" }, null, []]));
  }
  return pick(random, ["", "not json", "﻿{}", "null", "{\"servers\":{}}"]);
}

/** The server address a credential file should name, worked out the way Studio's root is. */
function fixtureRoot(value: string): string {
  try {
    const url = new URL(value.trim() || "http://127.0.0.1:8888");
    if (url.hostname.toLowerCase() === "localhost") url.hostname = "127.0.0.1";
    url.pathname = url.pathname.replace(/\/+$/, "").replace(/\/v1$/i, "") || "/";
    url.search = "";
    url.hash = "";
    return url.toString().replace(/\/$/, "");
  } catch {
    return value;
  }
}

const unsloth = [];
for (let index = 0; index < 420; index += 1) {
  const home = join(ROOT, `unsloth-${index}`);
  mkdirSync(home, { recursive: true });
  const host = pick(random, [BASE, BASE, LOCALHOST, `http://[::1]:{PORT}`, CLOSED]);
  // Every address resolves to the scripted server or to a closed port: an empty address falls
  // back to UNSLOTH_STUDIO_URL, which is then always set, and never to Studio's real default.
  const baseUrl = chance(0.05)
    ? "not a url"
    : pick(random, [undefined, "", `${host}/v1`, `${host}/v1/`, `${host}`, `${host}//V1//`, `${host}/v1?x=1#frag`]);
  const apiKey = pick(random, [undefined, "", "  ", "configured-key", "configured-key"]);
  const envKey = pick(random, [undefined, undefined, "", "env-key"]);
  const envUrl = baseUrl
    ? pick(random, [undefined, `${BASE}/v1`, `  ${LOCALHOST}  `, ""])
    : pick(random, [`${BASE}/v1`, `  ${LOCALHOST}  `, `${CLOSED}`, `${host}/v1`]);
  const homeVars = pick(random, [{ HOME: "{HOME}" }, { USERPROFILE: "{HOME}", HOME: "/nonexistent" }, { USERPROFILE: "  ", HOME: "{HOME}" }]);
  const env: Record<string, string> = { ...homeVars };
  if (envKey !== undefined) env.UNSLOTH_API_KEY = envKey;
  if (envUrl !== undefined) env.UNSLOTH_STUDIO_URL = envUrl;
  const secret = pick(random, ["absent", "absent", "absent", null, SECRET, SECRET, OTHER_SECRET, "07".repeat(16)]);
  const db = dbSpec();
  writeDb(home, db);
  const rootGuess = fixtureRoot(report(baseUrl || envUrl?.trim() || "", server));
  const keys = keyFile(rootGuess);
  if (keys !== null) writeFileSync(join(home, ".unsloth", "studio", "auth", "agent_api_key.json"), keys);
  const routes = unslothRoutes();
  const options: Record<string, unknown> = { env: report(env, server) };
  for (const [name, value] of Object.entries(options.env as Record<string, string>))
    (options.env as Record<string, string>)[name] = value.replace("{HOME}", home);
  if (baseUrl !== undefined) options.baseUrl = report(baseUrl, server);
  if (apiKey !== undefined) options.apiKey = apiKey;
  if (secret !== "absent") options.identitySecret = secret === null ? null : Buffer.from(secret, "hex");
  const outcome = await run(routes, () => backends.resolveUnslothConnection(options));
  unsloth.push({
    baseUrl: baseUrl ?? null,
    apiKey: apiKey ?? null,
    env,
    identitySecret: secret,
    db,
    keyFile: keys === null ? null : unport(keys, server),
    routes,
    ...outcome,
  });
}

await server.close();
writeGolden("core", "local_backends.json", { runtime: runtimeInfo(), derive, parse, info, models, unsloth });

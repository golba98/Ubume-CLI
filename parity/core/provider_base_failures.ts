/**
 * Goldens for provider failure handling: `classifyProviderFailure` over a large generated
 * corpus of messages and evidence, `apiRequestError`, `isUnknownCliOption`,
 * `retryAfterDelay`, `modelRecoveryMessage` and `isMissingNativeSession`.
 *
 * Dates without a zone are read in Asia/Kolkata (+05:30, no daylight saving), so the Rust
 * side replays them with a fixed offset.
 */
process.env.TZ = "Asia/Kolkata";

import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

isolate();

const failures = await load("src/core/providerRuntime/failures.ts");
const continuation = await load("src/core/providerRuntime/nativeContinuation.ts");

if (new Date(0).getTimezoneOffset() !== -330) throw new Error("the time zone did not apply");

const random = rng(20261208);
const chance = (probability: number) => random() < probability;

/** Removes unpaired surrogates, which a Rust string cannot hold. */
const wellFormed = (text: string) =>
  text.replace(/[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/g, "");

const KEYWORDS = [
  "insufficient_quota", "insufficient quota", "insufficient-quota", "insufficientquota", "quota", "exceeded", "exhausted",
  "billing", "credit", "credits exhausted", "credit balance insufficient", "rate limit", "rate_limit", "rate-limit",
  "ratelimit", "Too Many Requests", "RESOURCE_EXHAUSTED", "resource exhausted", "unauthenticated", "Unauthorized",
  "authentication", "invalid_api_key", "invalid api key", "api key required", "API_KEY is missing", "credentials required",
  "credential missing", "not logged in", "signed out", "expired token", "expired OAuth token", "token expired",
  "sign in", "log in", "login", "ECONNRESET", "ECONNREFUSED", "ECONN", "ENOTFOUND", "EAI_AGAIN", "ETIMEDOUT",
  "fetch failed", "network", "socket hang up", "connection reset", "connection refused", "timed out", "time out",
  "timeout", "temporarily", "temporary", "service unavailable", "overloaded", "outage", "model_not_found",
  "model not found", "model-not-available", "model_retired", "model removed", "model_access_denied", "model is not found",
  "model unavailable", "models/gemini-x", "models/x is not found", "is not supported", "not available", "model x",
  "selected model", "Google model", "does not exist", "not accessible", "do not have access to", "doesn't have access to",
  "don't have access to", "not supported for", "unsupported for", "not available for", "not available to",
  "unsupported_model", "unsupported model id", "invalid_model", "invalid model identifier", "no verified selector for",
  "no supported selector for", "invalid", "unsupported", "identifier", "configuration", "not installed",
  "not available on PATH", "missing executable", "could not be executed", "routing is not configured", "forbidden",
  "Forbidden", "HTTP 401", "HTTP 403", "HTTP 429", "HTTP 500", "HTTP 503", "HTTP 404", "http 429", "HTTP 4290",
  "HTTP 42", "HTTP 999", "HTTP 200", "(HTTP 502).", "Model x was retired", "Model gpt-x is unavailable",
  "model    x    has been removed", "session", "conversation", "No conversation found with session ID",
];
const FILLERS = [
  " ", "  ", ": ", ", ", ". ", "\n", "\r\n", "\t", "-", "_", "/", "x", "abc", "lorem ipsum dolor", "😀", "😀😀😀😀😀",
  "é", "É", "ſ", "K", " ", " ", "日本語", "İ", "ı", "K", "k", "﻿", "  　",
];
const CASERS = [
  (text: string) => text,
  (text: string) => text.toUpperCase(),
  (text: string) => text.toLowerCase(),
  (text: string) => text.replace(/s/g, "ſ"),
  (text: string) => text.replace(/k/gi, "K"),
  (text: string) => [...text].map((ch) => (random() < 0.5 ? ch.toUpperCase() : ch)).join(""),
];

function filler(maxUnits: number): string {
  let text = "";
  const target = int(random, 0, maxUnits);
  while (text.length < target) text += pick(random, FILLERS);
  return text;
}

function message(): string {
  const parts: string[] = [];
  const count = int(random, 0, 4);
  for (let index = 0; index < count; index++) {
    if (chance(0.7)) parts.push(pick(random, CASERS)(pick(random, KEYWORDS)));
    parts.push(filler(pick(random, [2, 10, 25, 45, 70, 110])));
  }
  return wellFormed(parts.join(""));
}

const fixedMessages = [
  "MODEL_NOT_FOUND: gemini-nonexistent", "models/retired is not found for API version v1beta",
  "Google model withdrawn is unavailable.", "Model x was retired", "You do not have access to model x",
  "Unsupported model identifier: x", "Antigravity has no verified selector for x", "Authentication expired; sign in",
  "Provider request failed (HTTP 401).", "Provider request failed (HTTP 403).", "Model x unavailable: rate limit exceeded",
  "Provider request failed (HTTP 429).", "Model x unavailable: quota exhausted", "Model x unavailable: network outage",
  "ECONNRESET", "Command timed out before it could finish.", "Model x unavailable: temporary service failure",
  "Provider request failed (HTTP 503).", "Provider request failed (HTTP 404).", "Endpoint not found", "", "\n",
  `quota${"x".repeat(40)}exceeded`, `quota${"x".repeat(41)}exceeded`, `quota${"😀".repeat(20)}exceeded`,
  `quota${"😀".repeat(21)}exceeded`, `credit${"é".repeat(20)}exhausted`, `model${"y".repeat(60)}not supported for`,
  `model${"y".repeat(61)}not supported for`, "model ſ is not found", "rate limit", "RATE LIMIT", "raTe_LiMit",
  "the model claude-x is not available to this organization", "model x is retired", "model x is retired",
];

const evidences: unknown[] = [
  undefined, {}, { code: "insufficient_quota" }, { code: "rate_limit_exceeded" }, { code: "model_not_found" },
  { code: "invalid_api_key" }, { code: "" }, { status: 401 }, { status: 403 }, { status: 404 }, { status: 429 },
  { status: 500 }, { status: 503 }, { status: 499 }, { status: 0 }, { status: 200 }, { retryAfterMs: 1500 },
  { retryAfterMs: 0 }, { code: "overloaded_error", status: 529, retryAfterMs: 30000 }, { code: "forbidden", status: 400 },
  { status: 429, code: "insufficient_quota" }, { status: 1e9 }, { status: -1 },
];

const classify: unknown[] = [];
const allMessages = [...fixedMessages];
for (let index = 0; index < 6000; index++) allMessages.push(message());
for (const text of allMessages) {
  const evidence = chance(0.75) ? undefined : pick(random, evidences);
  const failure = failures.classifyProviderFailure(text, evidence);
  classify.push({
    message: text,
    evidence: evidence ?? null,
    kind: failure.kind,
    retryable: failure.retryable,
    retryAfterMs: failure.retryAfterMs ?? null,
    isModelFailure: failures.isModelFailure(failure),
  });
}

const bodies = [
  "", "Forbidden", "<html>Not found</html>", "null", "[]", "{}", '{"error":null}', '{"error":"text"}', '{"error":[]}',
  '{"error":{}}', '{"error":{"code":"model_access_denied","message":"Model x unavailable"}}',
  '{"error":{"code":"insufficient_quota"}}', '{"error":{"type":"rate_limit_error","message":"slow down"}}',
  '{"error":{"code":42,"type":"invalid_request_error","message":"Invalid model identifier"}}',
  '{"error":{"code":"x","type":"y","message":7}}', '{"error":{"message":"The model gpt-x does not exist"}}',
  '{"error":{"message":""}}', '{"error":{"code":null,"type":"authentication_error","message":"invalid x-api-key"}}',
  '{"error":{"type":"overloaded_error","message":"Overloaded"}}', '{"error":{"code":"","message":"quota exceeded"}}',
  '  {"error":{"code":"model_not_found"}}  ', '{"error":{"code":"a"},"error":{"code":"insufficient_quota"}}',
  '{"error":{"message":"😀 network down"}}', "{bad json", '"string"', "42", "true",
];
const statuses = [200, 400, 401, 403, 404, 408, 409, 422, 429, 500, 502, 503, 504, 529, 599, 600, 999];
const apiErrors: unknown[] = [];
for (const status of statuses) {
  for (const body of bodies) {
    for (const retryAfterMs of [undefined, 2500]) {
      const error = failures.apiRequestError(status, body, retryAfterMs);
      apiErrors.push({
        status,
        body,
        retryAfterMs: retryAfterMs ?? null,
        failure: error.failure,
        message: error.message,
      });
    }
  }
}

const flags = ["--mode", "--agent", "-mode", "mode", "--model", "--permission-mode", "--a.b", "--x+y", "--(z)", "--",
  "--é", "--Kelvin", "--ſtrict", "--[x]", "--$HOME", "--a\\b", "--😀"];
const stderrTemplates = [
  "Error: unknown flag: {f}", "flag provided but not defined: {f}", "error: unknown option '{f}'",
  "vibe: error: unrecognized arguments: {f} plan", "error: unexpected argument '{f}' found",
  "tool output mentioned {f}", "Unknown Option {f}", "UNKNOWN FLAG:\n{f}", "unknown flag: {f}x", "unknown flag: {f}-x",
  "unknown flag: {f}_x", "unknown flag: {f}é", "unrecognized argument: x {f}", "unexpected argument {f}\nmore",
  "unknown option: --other, then {f}", "Error: unknown shorthand flag: 'm' in -{f}", "", "unknown flag: -{f}",
];
const cliOptions: unknown[] = [];
for (const flag of flags) {
  for (const template of stderrTemplates) {
    const stderr = template.replaceAll("{f}", flag);
    cliOptions.push({ stderr, flag, result: failures.isUnknownCliOption(stderr, flag) });
    const other = template.replaceAll("{f}", pick(random, flags));
    cliOptions.push({ stderr: other, flag, result: failures.isUnknownCliOption(other, flag) });
  }
}
cliOptions.push(
  ...[
    ["Error: unknown flag: --model", "--mode"],
    ["Error: unknown flag: --mode", "--mode"],
    ["unknown flag: --MODE", "--mode"],
  ].map(([stderr, flag]) => ({ stderr, flag, result: failures.isUnknownCliOption(stderr, flag) })),
);

const NOW = Date.UTC(2026, 11, 8, 12, 0, 0);
const retryValues: (string | null)[] = [
  null, "", "0", "1", "120", " 30 ", "\t5\n", "1.5", ".5", "5.", "-5", "+5", "1e3", "1E-3", "1e400", "-0", "0x10", "0X1f",
  "0o17", "0b101", "0x", "0xg", "Infinity", "-Infinity", "+Infinity", "infinity", "NaN", "abc", "1_000", "١٢", " 10",
  "5s", "  ", "﻿7", "1,5", "Wed, 21 Oct 2015 07:28:00 GMT", "Wed, 08 Dec 2026 12:00:30 GMT",
  "Tue, 08 Dec 2026 12:05:00 GMT", "Tue, 08 Dec 2026 13:00:00 UTC", "Tue, 08 Dec 2026 12:01:00 +0000",
  "Tue, 08 Dec 2026 17:31:00 +0530", "Tue, 08 Dec 2026 18:00:00", "08 Dec 2026 12:02:00 GMT", "8 Dec 2026 12:02:00 GMT",
  "Tuesday, 08-Dec-26 12:03:00 GMT", "Tue Dec  8 12:04:00 2026", "Tue Dec 8 18:00:00 2026", "2026-12-08T12:00:10Z",
  "2026-12-08T17:31:00", "2026-12-08T12:00:10.500Z", "2026-12-09", "2026-12-08", "2027", "2026-12-08 12:30:00",
  "December 9, 2026", "Dec 9 2026", "2026/12/09", "Thu, 01 Jan 1970 00:00:00 GMT", "Tue, 31 Dec 2026 12:00:00 GMT",
  "Wed, 09 Dec 2026 00:00:00 gmt", "wed, 09 dec 2026 00:00:00 GMT", "Tue, 08 Dec 2026 25:00:00 GMT",
  "Tue, 08 Dec 2026 12:00:61 GMT", "Tue, 32 Dec 2026 12:00:00 GMT", "Tue, 08 Foo 2026 12:00:00 GMT",
];
const retryAfter = retryValues.map((value) => ({
  value,
  delay: failures.retryAfterDelay(value, NOW) ?? null,
}));

const recovery = ["gpt-5", "", "claude-😀", "a\nb"].map((model) => ({ model, text: failures.modelRecoveryMessage(model) }));

const sessionMessages = [
  "No conversation found with session ID: abc", "no conversation found with id 1", "Session abc not found",
  "conversation does not exist", "Error: session resume unsupported", "not found: session", "does not exist for conversation x",
  "session\nnot found", `session${"x".repeat(100)}not found`, `session${"x".repeat(101)}not found`,
  `session${"😀".repeat(50)}not found`, `session${"😀".repeat(51)}not found`, "Session not found: rate limit exceeded",
  "conversation not found (HTTP 404)", "conversation not found (HTTP 401)", "network error: session not found", "",
  "SESSION NOT FOUND", "ſession not found", "something else entirely",
];
const missing: unknown[] = [];
for (const status of ["completed", "failed", "spawn_error", "timeout", "canceled"]) {
  for (const stderr of sessionMessages) {
    for (const providerError of [undefined, "", pick(random, sessionMessages)]) {
      missing.push({
        status,
        stderr,
        providerError: providerError ?? null,
        result: continuation.isMissingNativeSession({ status, stderr }, providerError),
      });
    }
  }
}

writeGolden("core", "provider_base_failures.json", {
  runtime: runtimeInfo(),
  now: NOW,
  classify,
  apiErrors,
  cliOptions,
  retryAfter,
  recovery,
  missing,
});

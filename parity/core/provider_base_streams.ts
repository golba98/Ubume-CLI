/**
 * Goldens for the provider stream and approval helpers: JSON-lines framing over randomly
 * chopped input, canonical JSON, workspace path display and boundary checks, the approval
 * actions and the decision that selects one, native session continuation, and the local
 * server connection with its salted identity.
 *
 * The identity salt is random per process in the reference. Here `randomBytes` returns
 * zeros, so the Rust side can replay identities with a zero salt.
 */
import { mock } from "bun:test";
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const root = isolate();
const realCrypto = await import("node:crypto");
mock.module("node:crypto", () => ({
  ...realCrypto,
  default: realCrypto,
  randomBytes: (size: number) => Buffer.alloc(size),
}));

const jsonLines = await load("src/core/providerRuntime/jsonLines.ts");
const approvalQueue = await load("src/core/providerRuntime/providerApprovalQueue.ts");
const toolApproval = await load("src/core/providers/toolApproval.ts");
const continuation = await load("src/core/providerRuntime/nativeContinuation.ts");
const connection = await load("src/core/providerLauncher/localConnection.ts");

const random = rng(20261209);
const chance = (probability: number) => random() < probability;

// ── JSON lines ───────────────────────────────────────────────────────────────────────────
const STRINGS = ["", "a", "héllo", "😀", "日本", "line\\nbreak", "tab\\t", "quote\\\"", "\\u00e9", "\\ud83d\\ude00", "  "];
function jsonText(depth: number): string {
  const roll = random();
  if (depth > 2 || roll < 0.35)
    return pick(random, ["0", "-0", "1.5", "1e3", "-12", "true", "false", "null", "1.0", "123456789012", `"${pick(random, STRINGS)}"`]);
  if (roll < 0.55) return `[${Array.from({ length: int(random, 0, 3) }, () => jsonText(depth + 1)).join(",")}]`;
  return objectText(depth);
}
function objectText(depth: number): string {
  const keys = ["type", "id", "msg", "a", "b", "é", "😀", "__proto__", "constructor", ""];
  return `{${Array.from({ length: int(random, 0, 3) }, () => `"${pick(random, keys)}": ${jsonText(depth + 1)}`).join(", ")}}`;
}
function streamLine(): string {
  const roll = random();
  const pad = () => pick(random, ["", "", " ", "\t", "\r", "  \u00a0", "\ufeff", "\u2028"]);
  if (roll < 0.55) return pad() + objectText(0) + pad();
  if (roll < 0.65) return pad() + pick(random, ["[1,2]", '"text"', "42", "null"]) + pad();
  if (roll < 0.78) return pad() + pick(random, ["Loading model…", "warning: x", "😀 progress", "-- banner --", "{"]) + pad();
  if (roll < 0.86) return pad();
  if (roll < 0.88) return pick(random, ['{"a":', '{"a":1,}', "{'a':1}", '{"a":1}}', '{"a":NaN}', '{"a":01}']);
  return '{"type":"x","p":"' + "y".repeat(int(random, 0, 60)) + '"}';
}
function chop(text: string): string[] {
  const chunks: string[] = [];
  let offset = 0;
  while (offset < text.length) {
    let size = pick(random, [1, 2, 3, 7, 16, 64, 1000]);
    // A chunk never splits a surrogate pair: Rust strings cannot hold half of one.
    let end = Math.min(text.length, offset + size);
    const code = text.charCodeAt(end - 1);
    if (end < text.length && code >= 0xd800 && code <= 0xdbff) end++;
    chunks.push(text.slice(offset, end));
    offset = end;
    size = 0;
  }
  return chunks;
}
const streams: unknown[] = [];
for (let index = 0; index < 1500; index++) {
  const lines = Array.from({ length: int(random, 0, 8) }, streamLine);
  const separator = () => pick(random, ["\n", "\n", "\r\n", "\n\n"]);
  let text = lines.map((line) => line + separator()).join("");
  if (chance(0.4)) text += streamLine();
  const chunks = chop(text);
  const max = pick(random, [undefined, undefined, undefined, undefined, 8, 20, 40, 64]);
  const flush = chance(0.8);
  const events: unknown[] = [];
  const reader = jsonLines.createJsonLines(
    (record: unknown) => events.push(["record", record]),
    (line: string) => events.push(["diagnostic", line]),
    max,
  );
  const errors: (string | null)[] = [];
  for (const chunk of chunks) {
    reader.push(chunk);
    errors.push(reader.error ?? null);
  }
  if (flush) reader.flush();
  streams.push({ chunks, max: max ?? null, flush, events, errors, error: reader.error ?? null, records: reader.records });
}

// ── Canonical JSON ───────────────────────────────────────────────────────────────────────
const KEYS = ["b", "a", "B", "A", "é", "e", "😀", "\uff61", "\ue000", "", " ", "10", "9", "a1", "a10", "a2", "__proto__"];
function value(depth: number): unknown {
  const roll = random();
  if (depth > 3 || roll < 0.4)
    return pick(random, [0, -0, 1.5, -7, 1e21, 1e-7, 2 ** 53, true, false, null, "", "x", "😀", 'q"uote', "\u2028", "\u007f"]);
  if (roll < 0.6) return Array.from({ length: int(random, 0, 3) }, () => value(depth + 1));
  const record: Record<string, unknown> = {};
  for (let index = int(random, 0, 4); index > 0; index--)
    Object.defineProperty(record, pick(random, KEYS), { value: value(depth + 1), enumerable: true, writable: true, configurable: true });
  return record;
}
const canonical: unknown[] = [];
for (let index = 0; index < 1000; index++) {
  const input = value(0);
  canonical.push({ input, text: approvalQueue.canonicalJson(input) });
}

// ── Workspace paths ──────────────────────────────────────────────────────────────────────
const ROOTS = ["/nonexistent-ubume-ws/project", "/nonexistent-ubume-ws/project/", "/nonexistent-ubume-ws/project/./sub/..", "/"];
const PATHS = ["", ".", "./", "a.txt", "src/main.rs", "./src/../lib.rs", "..", "../", "../sibling", "../project/x", "../projectx/y",
  "..hidden", "...", ".../x", "/nonexistent-ubume-ws/project/a", "/nonexistent-ubume-ws/project", "/nonexistent-ubume-ws/other",
  "/etc/../nonexistent-ubume-ws/project/z", "a/../../b", "a//b", "😀/é.txt", "/", "x/./y/", "C:\\x", "a\\..\\..\\b"];
const paths: unknown[] = [];
for (const workspace of ROOTS)
  for (const path of PATHS)
    paths.push({
      workspace,
      path,
      display: approvalQueue.displayWorkspacePath(path, workspace),
      outside: approvalQueue.isOutsideWorkspace(path, workspace),
    });

// ── Approval actions ─────────────────────────────────────────────────────────────────────
const ACTION_POOL = [
  { id: "allow-once", label: "Allow once", decision: "allow-once" },
  { id: "allow-for-run", label: "Allow for run", decision: "allow-for-run" },
  { id: "deny", label: "Deny", decision: "deny" },
  { id: "yes", label: "Yes", decision: "allow-once" },
  { id: "always", label: "Always", decision: "allow-for-run" },
  { id: "no", label: "No", decision: "deny" },
  { id: "cancel", label: "Cancel", decision: "deny" },
  { id: "", label: "Blank id", decision: "deny" },
  { id: "  ", label: "Space id", decision: "deny" },
  { id: "blank-label", label: " ", decision: "deny" },
  { id: "yes", label: "Duplicate", decision: "deny" },
];
const approvals: unknown[] = [];
for (let index = 0; index < 1500; index++) {
  const request: Record<string, unknown> = {
    tool: chance(0.9) ? pick(random, ["Bash", "Edit", "mcp__x"]) : pick(random, ["", "  "]),
    signature: chance(0.9) ? pick(random, ['Bash {"command":"ls"}', "sig"]) : pick(random, ["", " "]),
    paths: pick(random, [[], ["a"], ["/abs", "b"]]),
  };
  if (chance(0.6)) request.requestId = pick(random, ["req-1", "req-2", ""]);
  if (chance(0.3)) request.command = pick(random, ["ls", ""]);
  if (chance(0.5))
    request.actions = Array.from({ length: int(random, 0, 4) }, () =>
      chance(0.85) ? pick(random, ACTION_POOL.slice(0, 7)) : pick(random, ACTION_POOL.slice(7)),
    );
  if (chance(0.4)) request.allowForRun = chance(0.5);
  if (chance(0.4)) request.outsideWorkspace = chance(0.5);
  const actions = toolApproval.toolApprovalActions(request);
  const selections: unknown[] = [];
  for (const decision of ["allow-once", "allow-for-run", "deny"])
    selections.push({ result: decision, action: toolApproval.selectedToolApprovalAction(request, decision) });
  if (typeof request.requestId === "string" && request.requestId) {
    for (let count = 0; count < 4; count++) {
      const result = {
        requestId: chance(0.8) ? request.requestId : "other",
        actionId: chance(0.15) ? null : pick(random, ACTION_POOL).id,
      };
      selections.push({ result, action: toolApproval.selectedToolApprovalAction(request, result) });
    }
  }
  approvals.push({ request, actions, selections });
}

// ── Native continuation ──────────────────────────────────────────────────────────────────
const SOURCES = ["claude", "codex", "google", "vibe", "antigravity"];
const SESSION_IDS = ["abc-123", "", "-flag", "has space", "tab\tid", "del\u007f", "😀", "ok_id"];
function history(): Record<string, unknown>[] {
  return Array.from({ length: int(random, 0, 4) }, () => {
    const message: Record<string, unknown> = {
      role: pick(random, ["user", "assistant"]),
      content: pick(random, ["hi", "", "😀 reply", "line\nbreak"]),
    };
    if (chance(0.3)) message.submittedContent = pick(random, ["expanded", ""]);
    return message;
  });
}
/** The dialogue hash a native session records, as the reference computes it. */
function transcriptHash(messages: Record<string, unknown>[] | undefined): string {
  const entries = (messages ?? []).map(({ role, content, submittedContent }) => ({ role, content: submittedContent ?? content }));
  return realCrypto.createHash("sha256").update(JSON.stringify(entries)).digest("hex");
}
const continuations: unknown[] = [];
for (let index = 0; index < 600; index++) {
  const conversation = chance(0.15) ? undefined : history();
  const request: Record<string, unknown> = {
    prompt: pick(random, ["do it", "", "😀"]),
    route: { providerId: "anthropic", modelId: pick(random, ["m1", "m2"]), backendKind: "claude-code-auth" },
  };
  if (conversation) request.conversationHistory = conversation;
  const references: unknown[] = [];
  for (let count = int(random, 0, 4); count > 0; count--) {
    const reference: Record<string, unknown> = {
      source: pick(random, SOURCES),
      sessionId: chance(0.7) ? "abc-123" : pick(random, SESSION_IDS),
      modelId: chance(0.8) ? (request.route as { modelId: string }).modelId : "m3",
      throughMessageCount: chance(0.8) ? (conversation?.length ?? 0) : int(random, 0, 5),
      transcriptHash: chance(0.8) ? transcriptHash(conversation) : transcriptHash(history()),
    };
    if (chance(0.05)) delete reference.modelId;
    if (chance(0.05)) delete reference.throughMessageCount;
    if (chance(0.05)) delete reference.transcriptHash;
    references.push(reference);
  }
  if (references.length || chance(0.5)) request.nativeSessions = references;
  const source = pick(random, SOURCES);
  const sessionId = pick(random, SESSION_IDS);
  const response = pick(random, ["done", "", "😀"]);
  continuations.push({
    request,
    source,
    found: continuation.nativeContinuation(request, source) ?? null,
    sessionId,
    response,
    completed: continuation.completedNativeSession(request, source, sessionId, response),
  });
}

// ── Local connections ────────────────────────────────────────────────────────────────────
const URLS = [undefined, "", "  ", "http://localhost:1234/v1", "http://LOCALHOST:8888/", "http://127.0.0.1:8888/v1/",
  "http://127.0.0.1:8888/V1", "https://Example.COM:443/api//", "http://[::1]:8000/v1", "http://localhost:8888/v1#frag",
  "http://host/v1?x=1", "http://user:pw@localhost:9/a/b///", "localhost:8888", "not a url/", "http://localhost", "HTTP://LocalHost./v1",
  "http://xn--nxasmq6b.example/", "http://ex\u00e4mple.com/v1", "http://localhost:1234/a b/", "ftp://localhost/v1", "file:///tmp/x/"];
const KEYS_ = [undefined, "", " ", "sk-local", "key with space"];
function override(): Record<string, unknown> | undefined {
  if (chance(0.15)) return undefined;
  const local: Record<string, unknown> = {};
  if (chance(0.5)) local.localBackend = pick(random, ["lm-studio", "unsloth"]);
  if (chance(0.6)) local.baseUrl = pick(random, URLS);
  if (chance(0.5)) local.apiKey = pick(random, KEYS_);
  if (chance(0.3)) local.currentModel = pick(random, ["a", "b"]);
  if (chance(0.2)) local.pinnedModel = "p";
  if (chance(0.3)) local.enabled = chance(0.5);
  if (chance(0.2)) local.type = "openai-compatible";
  if (chance(0.4)) {
    const backends: Record<string, unknown> = {};
    for (const backend of ["lm-studio", "unsloth"]) {
      if (!chance(0.6)) continue;
      const entry: Record<string, unknown> = {};
      if (chance(0.6)) entry.baseUrl = pick(random, URLS);
      if (chance(0.5)) entry.apiKey = pick(random, KEYS_);
      if (chance(0.3)) entry.currentModel = "c";
      backends[backend] = entry;
    }
    local.backends = backends;
  }
  return JSON.parse(JSON.stringify(local));
}
const ENV_NAMES = ["UNSLOTH_STUDIO_URL", "UNSLOTH_API_KEY", "UBUME_LOCAL_BASE_URL", "OPENAI_BASE_URL", "OPENAI_API_BASE",
  "UBUME_LOCAL_API_KEY", "OPENAI_API_KEY"];
const CACHES = [
  null,
  "not json",
  "{}",
  '{"servers":{}}',
  '{"servers":{"http://127.0.0.1:8888":{"key":"cached"}}}',
  '{"servers":{"http://127.0.0.1:8888":"token","https://example.com/api":[1,2]}}',
  '{"servers":{"http://127.0.0.1:8888/v1":{"key":"wrong"}}}',
  '{"servers":null}',
  '{"servers":{"http://127.0.0.1:8888":null}}',
  '{"servers":{"http://127.0.0.1:8888":{"b":1,"a":{"z":"😀","y":1.50}}}}',
];
const home = join(root, "home");
const cachePath = join(home, ".unsloth/studio/auth/agent_api_key.json");
mkdirSync(join(home, ".unsloth/studio/auth"), { recursive: true });
const connections: unknown[] = [];
for (let index = 0; index < 1500; index++) {
  const local = override();
  const backend = pick(random, ["lm-studio", "unsloth"]);
  const env: Record<string, string> = {};
  for (const name of ENV_NAMES) if (chance(0.2)) env[name] = pick(random, ["", " ", "http://env:1/v1/", "env-key", "http://LOCALHOST:8888"]);
  const cache = pick(random, CACHES);
  if (cache === null) rmSync(cachePath, { force: true });
  else writeFileSync(cachePath, cache);
  const fullEnv = { ...env, HOME: home };
  const resolved = connection.resolveLocalConnection(local, backend, fullEnv);
  connections.push({
    local: local ?? null,
    backend,
    env,
    cache,
    resolved: JSON.parse(JSON.stringify(resolved)),
    identity: connection.localConnectionIdentity(local, backend, fullEnv),
  });
}
// Hardened address rule (appended so the seeded cases above do not shift): https anywhere, plain
// http only on loopback, no embedded credentials; otherwise the backend's own default.
const HARDENED_URLS = ["http://remote.example/v1", "https://user:pass@remote.example/v1", "https://user@remote.example/v1",
  "http://:pw@localhost:1/v1", "http://:@localhost:1/v1", "nope", "", "https://remote.example/v1", "https://remote.example/v1/",
  "http://[::1]:9000/v1", "http://[0:0:0:0:0:0:0:1]/v1", "http://[::2]/v1", "http://127.1/v1", "http://127.0.0.1/v1",
  "http://127.255.255.255:80/v1/", "http://128.0.0.1/v1", "http://LOCALHOST./v1", "http://LOCALHOST/v1", "http://localhost.evil.example/v1",
  "http://localhost@evil.example/v1", "http:\\\\localhost\\v1", "http://loc\talhost/v1", "http://%6cocalhost/v1", "http://localhost:99999/v1",
  "http://localhost:0080/v1", "  http://localhost:5/v1//  ", "HTTP://LocalHost:5/v1", "HTTPS://Remote.Example/v1", "ftp://localhost/v1",
  "ws://localhost/v1", "file:///tmp/x", "javascript:alert(1)", "http://0.0.0.0/v1", "http://2130706433/v1", "http://0x7f.1/v1",
  "https://", "http://", "//localhost/v1", "localhost:1234/v1", "http://localhost:1234/a b/", "http://127.0.0.1.evil.example/v1"];
for (const backend of ["lm-studio", "unsloth"] as const) {
  for (const baseUrl of HARDENED_URLS) {
    const local = { localBackend: backend, baseUrl };
    const fullEnv = { HOME: home };
    rmSync(cachePath, { force: true });
    connections.push({ local, backend, env: {}, cache: null, resolved: JSON.parse(JSON.stringify(connection.resolveLocalConnection(local, backend, fullEnv))),
      identity: connection.localConnectionIdentity(local, backend, fullEnv) });
  }
  for (const [name, value] of [["UBUME_LOCAL_BASE_URL", "http://remote.example/v1"], ["OPENAI_BASE_URL", "https://u:p@x.example/v1"],
    ["OPENAI_API_BASE", "http://127.0.0.2:9/v1/"], ["UNSLOTH_STUDIO_URL", "http://remote.example"], ["UNSLOTH_STUDIO_URL", "https://remote.example"],
    ["OPENAI_API_KEY", "sk-prod-secret"], ["UBUME_LOCAL_API_KEY", "local-key"], ["UNSLOTH_API_KEY", "u-key"]] as const) {
    const env = { [name]: value, OPENAI_API_KEY: "sk-prod-secret" } as Record<string, string>;
    const fullEnv = { ...env, HOME: home };
    rmSync(cachePath, { force: true });
    connections.push({ local: null, backend, env, cache: null, resolved: JSON.parse(JSON.stringify(connection.resolveLocalConnection(null, backend, fullEnv))),
      identity: connection.localConnectionIdentity(null, backend, fullEnv) });
  }
}
const canonicalUrls = [...URLS.filter((url) => url !== undefined), " http://localhost:1/x/ ", "http://LOCALHOST:80/", "https://a/b/c/",
  "http://a/%7e/", "http://a:0099/", "http://a/b/../c", "  "].map((url) => ({ url, canonical: connection.canonicalLocalUrl(url) }));

writeGolden("core", "provider_base_streams.json", {
  runtime: runtimeInfo(),
  streams,
  canonical,
  paths,
  approvals,
  continuations,
  connections,
  canonicalUrls,
});

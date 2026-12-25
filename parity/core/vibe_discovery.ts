/**
 * Goldens for Mistral API discovery: `.env` parsing over a seeded hostile corpus, the API
 * model inventory normaliser, connection resolution over generated configuration trees, and
 * live discovery against a stand-in `fetch` (no network). Paths are written relative to each
 * case's folder so the Rust side can rebuild the same trees.
 */
import { mkdirSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { parseEnv } from "node:util";
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const root = isolate();
process.env.VIBE_EXECUTABLE = join(root, "missing-executable");
for (const key of ["MISTRAL_API_KEY", "MISTRAL_BASE_URL", "CUSTOM_KEY", "VIBE_ACTIVE_MODEL", "VIBE_MODELS"])
  delete process.env[key];

const discovery = await load("src/core/providerRuntime/mistralDiscovery.ts");
const random = rng(20261209);
const chance = (probability: number) => random() < probability;

// ── .env parsing ─────────────────────────────────────────────────────────────────────────
const ENV_PIECES = [
  "A", "KEY", "key_2", "a.b", "x-y", "export", "export ", "export\t", "__proto__", "constructor",
  "=", "=", ":", ": ", ":\t", " ", "\t", "\v", "\f", "\r", "\n", "\r\n", "#", " # c", "\\", "\\n",
  "\\r", "\\t", "\"", "'", "`", "value", "va lue", "é", "😀", " ", " ", "﻿", "$X",
  "${A}", "=x=y", "1", "",
];
const envCases: { text: string; parsed: Record<string, string> }[] = [];
function envText(): string {
  if (chance(0.5)) {
    const lines: string[] = [];
    for (let index = int(random, 0, 5); index > 0; index--) {
      const quote = pick(random, ["", "", "\"", "'", "`"]);
      const key = pick(random, ["A", "KEY", "key_2", "a.b", "x-y", "MISTRAL_API_KEY", "1", "__proto__", "k k"]);
      const value = Array.from({ length: int(random, 0, 4) }, () => pick(random, ENV_PIECES)).join("");
      const close = chance(0.85) ? quote : "";
      lines.push(
        `${pick(random, ["", "", "export ", " ", "\t"])}${key}${pick(random, ["=", "=", " = ", ": ", ":"])}${quote}${value}${close}${pick(random, ["", "", " # note", "  "])}`,
      );
    }
    return lines.join(pick(random, ["\n", "\r\n", "\r", "\n\n"]));
  }
  return Array.from({ length: int(random, 0, 14) }, () => pick(random, ENV_PIECES)).join("");
}
for (let index = 0; index < 4000; index++) {
  const text = envText();
  envCases.push({ text, parsed: { ...parseEnv(text) } });
}

// ── API inventory ────────────────────────────────────────────────────────────────────────
const IDS = ["mistral-large-latest", "mistral-large-2411", "devstral", "devstral-2512", "codestral", "x_y-z", " ", "", "m😀", "pixtral"];
function capabilityRecord(): unknown {
  if (chance(0.1)) return pick(random, [null, [], "yes", 1]);
  const record: Record<string, unknown> = {};
  for (const key of ["completion_chat", "function_calling", "vision", "reasoning"]) {
    if (chance(0.7)) record[key] = key === "completion_chat" && chance(0.8) ? true : pick(random, [true, false, null, 1, "true"]);
  }
  return record;
}
function apiItem(): unknown {
  if (chance(0.06)) return pick(random, [null, 1, "x", [], [1]]);
  const item: Record<string, unknown> = {};
  if (chance(0.95)) item.id = chance(0.9) ? pick(random, IDS) : pick(random, [1, null, true]);
  if (chance(0.9)) item.capabilities = capabilityRecord();
  if (chance(0.15)) item.archived = pick(random, [true, false, "true"]);
  if (chance(0.5)) item.name = pick(random, ["mistral-large", "Devstral_small", "a-b_c d", "ñandú-x", 7, "élan-é", ""]);
  if (chance(0.4)) item.aliases = pick(random, [[], ["a"], ["mistral-large-latest", 3, null, "x"], "a", null]);
  if (chance(0.4)) item.max_context_length = pick(random, [0, -1, 131072, 32000, "128000", null, 1e9]);
  if (chance(0.2)) item.extra = { nested: [1, "two"] };
  return item;
}
const modelCases: { body: unknown; models?: unknown; error?: string }[] = [];
for (let index = 0; index < 1500; index++) {
  const items = Array.from({ length: int(random, 0, 6) }, apiItem);
  const body = chance(0.1)
    ? pick(random, [null, "x", 4, {}, { data: "x" }, { data: null }])
    : chance(0.5)
      ? items
      : { object: "list", data: items };
  try {
    modelCases.push({ body, models: discovery.parseMistralModels(body) });
  } catch (error) {
    modelCases.push({ body, error: (error as Error).message });
  }
}

// ── Connection resolution ────────────────────────────────────────────────────────────────
type Tree = Record<string, string>;
function tomlConfig(): string {
  const parts: string[] = [];
  if (chance(0.3)) parts.push(`active_model = "${pick(random, ["devstral", "x"])}"`);
  if (chance(0.6)) {
    parts.push("[[providers]]");
    parts.push(`name = "${pick(random, ["mistral", "mistral", "other"])}"`);
    if (chance(0.6)) parts.push(`api_base = "${pick(random, ["https://proxy.example/v1", "https://proxy.example/", "http://h/v1///", "http://h", ""])}"`);
    if (chance(0.5)) parts.push(`api_key_env_var = "${pick(random, ["CUSTOM_KEY", "MISTRAL_API_KEY", ""])}"`);
  }
  if (chance(0.5)) {
    parts.push("[[models]]");
    parts.push(`name = "${pick(random, ["devstral-2512", "mistral-large-latest"])}"`);
    parts.push(`alias = "${pick(random, ["devstral", "large"])}"`);
    parts.push(`provider = "${pick(random, ["mistral", "llamacpp"])}"`);
    if (chance(0.5)) parts.push(`thinking = "${pick(random, ["off", "high"])}"`);
  }
  if (chance(0.08)) parts.push("this is = = not toml [");
  return `${parts.join("\n")}\n`;
}
function dotenv(): string {
  return pick(random, [
    "MISTRAL_API_KEY=file-key\n",
    "CUSTOM_KEY='custom file key'\n",
    "export MISTRAL_API_KEY=\"quoted\" # c\n",
    "OTHER=1\n",
    "MISTRAL_API_KEY=\n",
    "",
  ]);
}
const connectionCases: unknown[] = [];
const caseRoot = join(root, "connection");
for (let index = 0; index < 300; index++) {
  const base = join(caseRoot, `c${index}`);
  rmSync(base, { recursive: true, force: true });
  const tree: Tree = {};
  const customHome = chance(0.4);
  const vibeHome = customHome ? "custom-vibe" : "home/.vibe";
  if (chance(0.6)) tree[`${vibeHome}/config.toml`] = tomlConfig();
  if (chance(0.5)) tree[`${vibeHome}/.env`] = dotenv();
  if (chance(0.6)) tree["project/.vibe/config.toml"] = tomlConfig();
  if (chance(0.4)) tree["project/.vibe/.env"] = dotenv();
  for (const [path, text] of Object.entries(tree)) {
    mkdirSync(join(base, path, ".."), { recursive: true });
    writeFileSync(join(base, path), text);
  }
  mkdirSync(join(base, "project/src/deep"), { recursive: true });
  mkdirSync(join(base, "home"), { recursive: true });
  const env: Record<string, string> = {};
  if (customHome) env.VIBE_HOME = chance(0.9) ? join(base, vibeHome) : "";
  if (chance(0.3)) env.MISTRAL_API_KEY = pick(random, ["env-key", ""]);
  if (chance(0.2)) env.CUSTOM_KEY = "env-custom";
  if (chance(0.25)) env.MISTRAL_BASE_URL = pick(random, ["https://env.example", "https://env.example/v1/", ""]);
  const config = chance(0.3)
    ? { ...(chance(0.6) ? { baseUrl: pick(random, ["https://cfg.example//", "", "https://cfg.example/v1"]) } : {}), ...(chance(0.5) ? { apiKey: pick(random, ["cfg-key", ""]) } : {}) }
    : undefined;
  const cwd = pick(random, ["project", "project/src/deep", "home"]);
  process.env.HOME = join(base, "home");
  process.env.USERPROFILE = join(base, "home");
  const connection = discovery.resolveMistralConnection(join(base, cwd), config, env);
  connectionCases.push({
    tree,
    env: Object.fromEntries(Object.entries(env).map(([key, value]) => [key, value.split(base).join("<root>")])),
    config: config ?? null,
    cwd,
    connection,
  });
}
process.env.HOME = join(root, "home");
process.env.USERPROFILE = join(root, "home");

// ── Live discovery with a stand-in fetch ─────────────────────────────────────────────────
const fetchCases: unknown[] = [];
for (let index = 0; index < 250; index++) {
  const base = join(root, "fetch", `f${index}`);
  mkdirSync(join(base, "project"), { recursive: true });
  const vibeHome = join(base, "vibe");
  mkdirSync(vibeHome, { recursive: true });
  const configText = chance(0.6)
    ? `[[models]]\nname = "${pick(random, IDS)}"\nalias = "${pick(random, ["fast", "big"])}"\nprovider = "${pick(random, ["mistral", "other"])}"\n[[models]]\nname = "devstral"\nalias = "dev"\nprovider = "mistral"\n`
    : "";
  writeFileSync(join(vibeHome, "config.toml"), configText);
  process.env.VIBE_HOME = vibeHome;
  const hasKey = chance(0.85);
  if (hasKey) process.env.MISTRAL_API_KEY = "sk-secret-value";
  else delete process.env.MISTRAL_API_KEY;
  const status = pick(random, [200, 200, 200, 401, 403, 429, 500]);
  const retryAfter = pick(random, [null, "", "abc", "10", "-3", "1e3", " 7 ", "0x10", "Infinity", "1000", "0"]);
  const kind = pick(random, ["json", "json", "json", "invalid", "throw"]);
  const items = Array.from({ length: int(random, 0, 4) }, apiItem);
  const bodyText = kind === "invalid" ? "{not json" : JSON.stringify(chance(0.5) ? { data: items } : items);
  const seen: unknown[] = [];
  const fetchImpl = async (url: string, init: { headers: Record<string, string> }) => {
    seen.push({ url, authorization: init.headers.Authorization === "Bearer sk-secret-value" ? "Bearer <key>" : init.headers.Authorization });
    if (kind === "throw") throw new Error("network down sk-secret-value");
    const headers = new Headers();
    if (retryAfter !== null) headers.set("retry-after", retryAfter);
    return new Response(bodyText, { status, headers });
  };
  const result = await discovery.fetchMistralModels({ cwd: join(base, "project"), fetchImpl });
  fetchCases.push({ configText, hasKey, status, retryAfter, kind, bodyText, seen, result });
}
delete process.env.MISTRAL_API_KEY;

writeGolden("core", "vibe_discovery.json", {
  runtime: runtimeInfo(),
  envCases,
  modelCases,
  connectionCases,
  fetchCases,
});

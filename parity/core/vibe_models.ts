/**
 * Goldens for Vibe's model configuration and turn setup: effective-configuration parsing,
 * configured models from `VIBE_MODELS` merged with API models, detection and discovery over
 * generated configuration trees, the child environment for a routed model, agent arguments,
 * todo steps, approval prompts and permission outcomes, `vibe-acp` lookup, and finding the
 * session a headless run created. Paths are written relative to each case folder.
 */
import { mkdirSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

process.env.TZ = "UTC";
if (new Date(2020, 0, 1).getTimezoneOffset() !== 0) throw new Error("TZ=UTC did not apply");
const root = isolate();
process.env.VIBE_EXECUTABLE = join(root, "missing-executable");
for (const key of ["MISTRAL_API_KEY", "MISTRAL_BASE_URL", "VIBE_ACTIVE_MODEL", "VIBE_MODELS", "VIBE_ACP_EXECUTABLE"])
  delete process.env[key];

const vibe = await load("src/core/providerRuntime/mistralVibe.ts");
const acp = await load("src/core/providerRuntime/vibeAcp.ts");
const discovery = await load("src/core/providerRuntime/mistralDiscovery.ts");
const runtimeConfig = await load("src/config/runtimeConfig.ts");

const random = rng(20261210);
const chance = (probability: number) => random() < probability;
const rel = (base: string, value: unknown) => JSON.parse(JSON.stringify(value).split(base).join("<root>"));

// ── Model entries and effective configuration ────────────────────────────────────────────
const NAMES = ["devstral-2512", "mistral-large-latest", "mistral-large-2411", "codestral", "local-qwen", " pad ", "", "m😀"];
function entry(): unknown {
  if (chance(0.06)) return pick(random, [null, 3, "x", [], [1, 2]]);
  const record: Record<string, unknown> = {};
  if (chance(0.93)) record.name = chance(0.9) ? pick(random, NAMES) : pick(random, [5, null]);
  if (chance(0.6)) record.alias = pick(random, ["dev", "large", " big ", "", "devstral-2512", 7]);
  if (chance(0.6)) record.provider = pick(random, ["mistral", "mistral", "llamacpp", "openrouter", " ", 1]);
  if (chance(0.3)) record.display_name = pick(random, ["Devstral 2", " ", "Large", null]);
  if (chance(0.4)) record.thinking = pick(random, ["off", "high", "low", "", 3]);
  if (chance(0.4)) record.thinking_levels = pick(random, [["off", "low", "high"], [], ["high", 2, null], "x"]);
  if (chance(0.3)) record.supports_images = pick(random, [true, false, "yes"]);
  if (chance(0.3)) record.max_context_length = pick(random, [0, -5, 131072, 256000, "1000", 1e7]);
  if (chance(0.2)) record.temperature = pick(random, [0.2, 1]);
  if (chance(0.1)) record["2"] = "numeric key";
  return record;
}
const effectiveCases: unknown[] = [];
for (let index = 0; index < 450; index++) {
  const payload = chance(0.05)
    ? pick(random, [null, [], "x", { models: "x" }, {}])
    : {
        models: Array.from({ length: int(random, 0, 5) }, entry),
        ...(chance(0.7) ? { active_model: pick(random, ["dev", "large", "", "Vibe default", "devstral-2512", "nope", 4]) } : {}),
        ...(chance(0.6) ? { default_label: pick(random, ["devstral-2512", "", 9]) } : {}),
      };
  try {
    effectiveCases.push({ payload, result: vibe.parseVibeEffectiveModels(payload) });
  } catch (error) {
    effectiveCases.push({ payload, error: (error as Error).message });
  }
}

// ── Configured models merged with API models ─────────────────────────────────────────────
const API_IDS = ["mistral-large-latest", "mistral-large-2411", "devstral-2512", "devstral-latest", "vibe-cli-latest", "codestral", "codestral-2501", "magistral"];
function apiItem(): Record<string, unknown> {
  const id = pick(random, API_IDS);
  return {
    id,
    name: chance(0.5) ? id : undefined,
    capabilities: {
      completion_chat: true,
      function_calling: pick(random, [true, false, undefined]),
      vision: pick(random, [true, false, undefined]),
      reasoning: pick(random, [true, false, undefined]),
    },
    aliases: chance(0.6) ? Array.from({ length: int(random, 0, 3) }, () => pick(random, API_IDS)) : undefined,
    max_context_length: pick(random, [undefined, 131072, 32000]),
  };
}
const emptyDir = join(root, "empty");
mkdirSync(join(emptyDir, "vibe"), { recursive: true });
mkdirSync(join(emptyDir, "home"), { recursive: true });
function configuredFrom(text: string) {
  return vibe.listVibeConfiguredModels({
    cwd: emptyDir,
    env: { VIBE_MODELS: text, VIBE_HOME: join(emptyDir, "vibe") },
    homeDirectory: join(emptyDir, "home"),
  });
}
const mergeCases: unknown[] = [];
for (let index = 0; index < 300; index++) {
  const configuredEntries = Array.from({ length: int(random, 0, 4) }, () => {
    const record = entry();
    if (record && typeof record === "object" && !Array.isArray(record) && chance(0.6)) {
      (record as Record<string, unknown>).name = pick(random, API_IDS);
      (record as Record<string, unknown>).provider = "mistral";
    }
    return record;
  });
  const vibeModels = chance(0.05) ? pick(random, ["not json", "{}", "[1"]) : JSON.stringify(configuredEntries);
  const apiBody = Array.from({ length: int(random, 0, 5) }, apiItem);
  const configured = configuredFrom(vibeModels);
  const api = discovery.parseMistralModels(apiBody);
  mergeCases.push({ vibeModels, apiBody, configured, merged: vibe.mergeMistralVibeModels(configured.models, api) });
}

// ── Detection, listing and discovery over configuration trees ────────────────────────────
function vibeToml(): string {
  const lines: string[] = [];
  if (chance(0.6)) lines.push(`active_model = "${pick(random, ["dev", "large", "devstral-2512", "missing", " ", ""])}"`);
  for (let count = int(random, 0, 3); count > 0; count--) {
    lines.push("[[models]]");
    lines.push(`name = "${pick(random, NAMES.filter(Boolean))}"`);
    if (chance(0.7)) lines.push(`alias = "${pick(random, ["dev", "large", "local"])}"`);
    if (chance(0.7)) lines.push(`provider = "${pick(random, ["mistral", "llamacpp", "custom"])}"`);
    if (chance(0.3)) lines.push(`thinking = "high"`);
  }
  if (chance(0.06)) lines.push("[broken");
  return `${lines.join("\n")}\n`;
}
const treeCases: unknown[] = [];
for (let index = 0; index < 250; index++) {
  const base = join(root, "trees", `t${index}`);
  const tree: Record<string, string> = {};
  const customHome = chance(0.3);
  const vibeHome = customHome ? "custom-home" : "home/.vibe";
  if (chance(0.7)) tree[`${vibeHome}/config.toml`] = vibeToml();
  if (chance(0.5)) tree["work/.vibe/config.toml"] = vibeToml();
  if (chance(0.2)) tree["work/sub/.vibe/config.toml"] = vibeToml();
  for (const [path, text] of Object.entries(tree)) {
    mkdirSync(join(base, path, ".."), { recursive: true });
    writeFileSync(join(base, path), text);
  }
  for (const dir of ["home", "work/sub/deep"]) mkdirSync(join(base, dir), { recursive: true });
  const env: Record<string, string> = {};
  if (customHome) env.VIBE_HOME = chance(0.9) ? join(base, vibeHome) : " ";
  if (chance(0.15)) env.VIBE_ACTIVE_MODEL = pick(random, ["env-model", " ", "large"]);
  if (chance(0.25)) env.VIBE_MODELS = pick(random, [JSON.stringify([entry(), entry()]), "[oops", JSON.stringify([{ name: "env-only", alias: "envy", provider: "mistral" }])]);
  const cwd = pick(random, ["work", "work/sub/deep", "home"]);
  const home = join(base, "home");
  const detected = vibe.detectVibeActiveModel({ cwd: join(base, cwd), env, homeDirectory: home });
  const listed = vibe.listVibeConfiguredModels({ cwd: join(base, cwd), env, homeDirectory: home });
  const saved = { ...process.env };
  for (const key of ["VIBE_HOME", "VIBE_ACTIVE_MODEL", "VIBE_MODELS"]) delete process.env[key];
  Object.assign(process.env, env, { HOME: home, USERPROFILE: home });
  const discovered = vibe.discoverMistralVibeModels(join(base, cwd));
  for (const key of Object.keys(process.env)) if (!(key in saved)) delete process.env[key];
  Object.assign(process.env, saved);
  treeCases.push(rel(base, { tree, env, cwd, detected, listed, discovered }));
}

// ── Spawn environment ────────────────────────────────────────────────────────────────────
const runtime = runtimeConfig.resolveRuntimeConfig(runtimeConfig.DEFAULT_RUNTIME_CONFIG);
const spawnCases: unknown[] = [];
for (let index = 0; index < 400; index++) {
  const base = join(root, "spawn", `s${index}`);
  const vibeHome = join(base, "vibe");
  mkdirSync(join(base, "work"), { recursive: true });
  mkdirSync(vibeHome, { recursive: true });
  const configText = chance(0.7) ? vibeToml() + (chance(0.4) ? `[[providers]]\nname = "mistral"\napi_base = "https://proxy.example/v1/"\napi_key_env_var = "${pick(random, ["MISTRAL_API_KEY", "CUSTOM_KEY"])}"\n` : "") : "";
  writeFileSync(join(vibeHome, "config.toml"), configText);
  const env: Record<string, string> = { VIBE_HOME: vibeHome, PATH: "/usr/bin" };
  if (chance(0.5)) env.MISTRAL_API_KEY = "sk-env-key";
  if (chance(0.2)) env.CUSTOM_KEY = "sk-custom-key";
  if (chance(0.1)) env.VIBE_MODELS = "stale";
  const configured = configuredFrom(JSON.stringify(Array.from({ length: int(random, 0, 3) }, entry)));
  const api = discovery.parseMistralModels(Array.from({ length: int(random, 0, 3) }, apiItem));
  const merged = vibe.mergeMistralVibeModels(configured.models, api);
  const pool = [...configured.models, ...api, ...merged];
  const descriptor = chance(0.25) || pool.length === 0
    ? undefined
    : chance(0.1)
      ? { ...pick(random, pool), available: pick(random, [false, true]), mistralExecutionClass: pick(random, ["unsupported", "native-vibe"]) }
      : pick(random, pool);
  const modelId = chance(0.8) && descriptor
    ? pick(random, [descriptor.modelId, descriptor.modelId, ` ${descriptor.modelId} `, ...((descriptor.raw?.variantIds as string[] | undefined) ?? [])])
    : pick(random, ["dev", "large", "Vibe default", "", "  ", "unknown-model", "devstral-2512"]);
  const reasoning = pick(random, [undefined, undefined, "", "none", "high", "low", "off", "bogus"]);
  const providerConfig = chance(0.3)
    ? { ...(chance(0.6) ? { baseUrl: pick(random, ["https://cfg.example", ""]) } : {}), ...(chance(0.5) ? { apiKey: pick(random, ["sk-cfg-key", ""]) } : {}) }
    : undefined;
  const request = {
    prompt: "hi",
    route: { providerId: "mistral", modelId, backendKind: "mistral-vibe-cli-auth", ...(reasoning !== undefined ? { reasoning } : {}) },
    runtime,
    workspaceRoot: join(base, "work"),
    ...(descriptor ? { modelDescriptor: descriptor } : {}),
    ...(providerConfig ? { providerConfig } : {}),
  };
  const saved = { ...process.env };
  Object.assign(process.env, env, { HOME: join(base, "home"), USERPROFILE: join(base, "home") });
  const built = vibe.buildVibeSpawnEnv(request, env);
  // The reference ends a run for a level its list does not have; Ubume starts it. What the
  // reference builds with no level picked is what the rest of that run is compared with.
  const unpicked = built.error?.startsWith("Unsupported Mistral reasoning setting")
    ? vibe.buildVibeSpawnEnv({ ...request, route: { ...request.route, reasoning: undefined } }, env)
    : undefined;
  for (const key of Object.keys(process.env)) if (!(key in saved)) delete process.env[key];
  Object.assign(process.env, saved);
  const { runtime: _runtime, ...partial } = request;
  spawnCases.push(rel(base, { configText, env, request: partial, built, ...(unpicked ? { unpicked } : {}) }));
}

// ── Agent arguments, plan composition and todo steps ─────────────────────────────────────
const agentCases: unknown[] = [];
for (const mode of ["suggest", "auto-edit", "full-auto"]) {
  for (const runIntent of [undefined, "normal", "plan", "approved-execution"]) {
    const request = { runIntent, runtime: { ...runtime, mode } };
    agentCases.push({
      mode,
      runIntent: runIntent ?? null,
      readOnly: vibe.isVibeReadOnlyTurn(request),
      agent: vibe.vibeAgentFor(request),
      args: vibe.buildVibeAgentArgs(request),
      legacy: vibe.buildVibeAgentArgs(request, true),
    });
  }
}
function todoEntries(): unknown {
  if (chance(0.08)) return pick(random, [null, "x", {}, 3]);
  return Array.from({ length: int(random, 0, 5) }, () =>
    chance(0.1)
      ? pick(random, [null, "text", 4, []])
      : {
          ...(chance(0.9) ? { content: pick(random, ["Read files", "  Write tests  ", "", "   ", 5, "Ship 😀"]) } : {}),
          ...(chance(0.8) ? { status: pick(random, ["pending", "in_progress", "completed", "cancelled", null, 7, true]) } : {}),
        },
  );
}
const planCases: unknown[] = [];
for (let index = 0; index < 400; index++) {
  const entries = todoEntries();
  const steps = acp.vibePlanSteps(entries);
  const prose = pick(random, ["", "  ", "## Plan\n\nDo it.", " text \n"]);
  planCases.push({ entries, steps, formatted: acp.formatVibePlanSteps(steps), prose, composed: vibe.composeVibePlan(steps, prose) });
}

// ── Approval prompts and permission outcomes ─────────────────────────────────────────────
const OPTION_KINDS = ["allow_once", "reject_once", "allow_always", "reject_always", "allow_always_session", "other"];
function permissionOptions(): { optionId: string; kind: string; name?: string }[] {
  return Array.from({ length: int(random, 0, 4) }, () => ({
    optionId: pick(random, ["a", "b", "c", "once", "always"]),
    kind: pick(random, OPTION_KINDS),
    ...(chance(0.5) ? { name: pick(random, ["Allow", "", "Reject this", "Always"]) } : {}),
  }));
}
const approvalCases: unknown[] = [];
for (let index = 0; index < 700; index++) {
  const workspace = pick(random, ["/ws/project", "/ws/project/", "/"]);
  const kind = pick(random, [undefined, "execute", "edit", "delete", "move", "read", "fetch", "other"]);
  const command = pick(random, ["ls -la", "", "rm -rf build", "echo 😀", undefined]);
  const input = chance(0.15)
    ? pick(random, [undefined, null, "str", [1]])
    : {
        ...(command !== undefined && chance(0.8) ? { command } : {}),
        ...(chance(0.4) ? { path: pick(random, ["src/a.ts", "/ws/project/src/a.ts", "../outside.txt", "/etc/hosts", ""]) } : {}),
        ...(chance(0.2) ? { file_path: pick(random, ["src/a.ts", "b.md", "/tmp/x"]) } : {}),
        ...(chance(0.3) ? { timeout: 30, "1": "one", z: [1, { b: 2, a: 1 }] } : {}),
      };
  const title = pick(random, [undefined, "", "  ", "bash: ls -la", "Run ls -la", "ls -la", "bash:  rm -rf build", "Edit file", `${"long ".repeat(30)}`, "rm -rf build", 42, { t: 1 }]);
  const toolCall = {
    toolCallId: pick(random, ["call-1", "c2", "permission-7"]),
    ...(title !== undefined ? { title } : {}),
    ...(kind !== undefined ? { kind } : {}),
    ...(input !== undefined ? { rawInput: input } : {}),
    ...(chance(0.5)
      ? { locations: pick(random, [[{ path: "/ws/project/src/a.ts" }, { path: "src/a.ts" }, { line: 3 }, { path: "" }], "x", [{ path: "/elsewhere/z" }], []]) }
      : {}),
    startedAt: 1,
  };
  const options = permissionOptions();
  let request: unknown;
  let error = false;
  try {
    request = acp.toVibeApprovalRequest(toolCall, workspace, options);
  } catch {
    error = true;
  }
  approvalCases.push({
    toolCall,
    workspace,
    options,
    request: request ?? null,
    error,
    allow: acp.vibePermissionOutcome(options, true),
    deny: acp.vibePermissionOutcome(options, false),
  });
}

// ── vibe-acp lookup ──────────────────────────────────────────────────────────────────────
const acpCases: unknown[] = [];
for (let index = 0; index < 60; index++) {
  const base = join(root, "acp", `a${index}`);
  mkdirSync(join(base, "bin"), { recursive: true });
  mkdirSync(join(base, "tool/bin"), { recursive: true });
  const files: string[] = [];
  const links: [string, string][] = [];
  const touch = (path: string) => {
    writeFileSync(join(base, path), "#!/bin/sh\n");
    files.push(path);
  };
  const layout = pick(random, ["beside", "target", "link-only", "none", "both"]);
  if (layout === "beside" || layout === "both") touch("bin/vibe-acp");
  if (layout === "target" || layout === "both") touch("tool/bin/vibe-acp");
  touch("tool/bin/vibe");
  if (layout !== "none" && chance(0.7)) {
    symlinkSync(join(base, "tool/bin/vibe"), join(base, "bin/vibe"));
    links.push(["bin/vibe", "tool/bin/vibe"]);
  } else touch("bin/vibe");
  const env: Record<string, string> = {};
  const override = pick(random, [null, null, "bin/vibe-acp", "missing-acp", " "]);
  if (override !== null) env.VIBE_ACP_EXECUTABLE = override.trim() ? join(base, override) : override;
  const executable = pick(random, [join(base, "bin/vibe"), "vibe", join(base, "missing/vibe")]);
  acpCases.push(rel(base, { files, links, env, executable, resolved: acp.resolveVibeAcpExecutable(executable, env) }));
}

// ── Finding the session a run created ────────────────────────────────────────────────────
const sessionCases: unknown[] = [];
const START_TIMES = ["2030-01-01T00:00:10Z", "2030-01-01T00:00:00", "2030-01-01T00:00:04.999Z", "2029-12-31T23:59:50Z", "2030-01-01T02:00:10+02:00", "2030-01-01", "garbage", ""];
for (let index = 0; index < 200; index++) {
  const base = join(root, "sessions", `s${index}`);
  const home = join(base, "home");
  const vibeHome = join(base, "vibe");
  mkdirSync(home, { recursive: true });
  mkdirSync(join(base, "work"), { recursive: true });
  const configText = chance(0.2) ? `[session_logging]\nsave_dir = "${pick(random, ["custom", "~/saved", join(base, "abs")])}"\n` : "";
  mkdirSync(vibeHome, { recursive: true });
  if (configText) writeFileSync(join(vibeHome, "config.toml"), configText);
  const sessionDir = configText.includes("custom")
    ? join(vibeHome, "custom")
    : configText.includes("~/saved")
      ? join(home, "saved")
      : configText
        ? join(base, "abs")
        : join(vibeHome, "logs", "session");
  const prompt = "Fix the bug";
  const response = pick(random, ["Done.", "First\n\nSecond", ""]);
  const sessions: Record<string, string> = {};
  for (let count = int(random, 0, 3); count > 0; count--) {
    const folder = `session_${int(random, 1, 9)}`;
    const meta = chance(0.1)
      ? pick(random, ["{oops", "null", "[]", "{}"])
      : JSON.stringify({
          ...(chance(0.95) ? { session_id: pick(random, ["sess-a", "sess-b", 4]) } : {}),
          ...(chance(0.95) ? { start_time: pick(random, START_TIMES) } : {}),
          ...(chance(0.95) ? { environment: pick(random, [{ working_directory: join(base, "work") }, { working_directory: join(base, "other") }, null, "x"]) } : {}),
        });
    sessions[`${folder}/meta.json`] = meta;
    if (chance(0.85)) {
      const messages = [
        { role: "user", content: "old prompt" },
        { role: "assistant", content: "old answer" },
        { role: "user", content: pick(random, [prompt, [{ type: "text", text: prompt }], "Other prompt"]) },
        ...(response
          ? response.split("\n\n").map((part) => ({ role: "assistant", content: chance(0.3) ? [part] : part }))
          : []),
        ...(chance(0.2) ? [{ role: "tool", content: "x" }] : []),
      ];
      let text = messages.map((message) => JSON.stringify(message)).join("\n");
      if (chance(0.05)) text += "\nnot json";
      if (chance(0.05)) text = `null\n${text}`;
      if (chance(0.05)) text += "\nnull";
      sessions[`${folder}/messages.jsonl`] = text;
    }
  }
  for (const [path, text] of Object.entries(sessions)) {
    mkdirSync(join(sessionDir, path, ".."), { recursive: true });
    writeFileSync(join(sessionDir, path), text);
  }
  const options = {
    workspaceRoot: join(base, "work"),
    sinceMs: Date.parse("2030-01-01T00:00:05Z"),
    ...(chance(0.7) ? { prompt, response: pick(random, [response, "different"]) } : {}),
    env: { VIBE_HOME: vibeHome },
    homeDirectory: home,
  };
  const found = await vibe.findLatestVibeSession(options);
  sessionCases.push(
    rel(base, {
      configText,
      sessionDir,
      sessions,
      options: { ...options, env: undefined, homeDirectory: undefined },
      found,
    }),
  );
}


// The raw JSON text of what the catalog publishes for a listing (`modelCatalog.ts`: every entry
// becomes `{ ...model, providerId, verifiedAt }`), which is what `ubume models` prints and the
// model cache keeps. Appended after the original goldens; the Rust side compares the text.
const PUBLISHED_AT = 1797768629252;
const published = (models: Record<string, unknown>[], providerId: string) =>
  JSON.stringify(models.map((model) => ({ ...model, providerId, verifiedAt: PUBLISHED_AT })));
// The Vibe listing as the model catalog publishes it after `refreshModels` (`mistralVibe.ts`
// adds `complete`; the catalog then adds the refresh state and the time).
const listings = effectiveCases
  .filter((entry: Record<string, unknown>) => "result" in entry)
  .map((entry: Record<string, unknown>) => {
    const result = { ...(entry.result as Record<string, unknown>), complete: true } as Record<string, unknown>;
    const models = result.models as Record<string, unknown>[];
    return {
      payload: entry.payload,
      text: JSON.stringify({
        ...result,
        freshness: "verified",
        refreshState: models.length ? "refreshed" : "empty",
        verifiedAt: PUBLISHED_AT,
        models: models.map((model) => ({ ...model, providerId: "mistral", verifiedAt: PUBLISHED_AT })),
      }),
    };
  });

writeGolden("core", "vibe_models.json", {
  runtime: runtimeInfo(),
  effectiveCases,
  mergeCases,
  treeCases,
  spawnCases,
  agentCases,
  planCases,
  approvalCases,
  acpCases,
  sessionCases,
  listings,
});

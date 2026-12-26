/**
 * Goldens for the harness profile: every profile patch variant byte for byte, and the files
 * `ensureProfile` writes in an isolated app-data folder, including migration of a legacy
 * profile home from either legacy location and reuse of an existing home.
 */
import { mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join, relative } from "node:path";
import { isolate, load, runtimeInfo, writeGolden } from "../lib.ts";

const root = isolate();

const profile = await load("src/core/providerRuntime/localHarness/profile.ts");
const appData = await load("src/core/workspace/appData.ts");

const BRIDGE = "/opt/ubume/bin/ubume-local-harness-bridge.js";
const realBridge = profile.bridgePath();
const yamlBridge = profile.yamlString(realBridge);
/** The text with the reference's own bridge path replaced by a fixed one. */
const portable = (text: string) => text.split(yamlBridge).join(profile.yamlString(BRIDGE));

const patches = [];
for (const supportsVision of [false, true]) {
  for (const reasoning of [false, true]) {
    for (const protocol of ["openai-completions", "anthropic-messages"]) {
      for (const tools of [true, false]) {
        patches.push({
          supportsVision,
          reasoning,
          protocol,
          tools,
          patch: portable(profile.profilePatch(supportsVision, reasoning, protocol, tools)),
        });
      }
    }
  }
}
patches.push({
  supportsVision: false,
  reasoning: false,
  protocol: null,
  tools: true,
  patch: portable(profile.profilePatch(false)),
});

const yaml = ["", "plain", "it's", "''", "a'b'c", "/path/with space/x.js", "C:\\Users\\x\\bridge.js", "日本'語", 'a"b', "line\nbreak", "tab\there", "back\\slash", "\u2028sep", "\u0000nul", "😀 emoji", "#comment", "key: value", "- item"].map(
  (value) => ({ value, quoted: profile.yamlString(value) }),
);

/** Every file under `dir`, as `[path relative to the isolate root, contents]`, sorted. */
function files(dir: string): Array<[string, string]> {
  const out: Array<[string, string]> = [];
  const walk = (current: string) => {
    for (const name of readdirSync(current).sort()) {
      const path = join(current, name);
      if (statSync(path).isDirectory()) walk(path);
      else out.push([relative(root, path).split("\\").join("/"), portable(readFileSync(path, "utf8"))]);
    }
  };
  walk(dir);
  return out.sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
}

function config(overrides: Record<string, unknown>) {
  return {
    baseUrl: "http://127.0.0.1:8080/v1",
    apiKey: "test-key",
    model: "Qwen",
    contextWindow: 32_768,
    maxTokens: 4_096,
    supportsVision: false,
    streaming: true,
    tools: true,
    reasoningEffort: null,
    ...overrides,
  };
}

const LEGACY_HOME = "local-harness/v-0.1.2-rc.1";
const scenarios = [];
const cases: Array<{ name: string; workspace: string; config: Record<string, unknown>; legacy?: string }> = [
  { name: "fresh", workspace: "/workspace/fresh", config: config({}) },
  { name: "vision and effort", workspace: "/workspace/vision", config: config({ supportsVision: true, reasoningEffort: "high" }) },
  { name: "anthropic chat", workspace: "/workspace/anthropic", config: config({ protocol: "anthropic-messages", tools: false }) },
  { name: "rewrite", workspace: "/workspace/fresh", config: config({ tools: false }) },
  { name: "legacy workspace data", workspace: "/workspace/legacy-a", config: config({}), legacy: "data" },
  { name: "legacy codexa data", workspace: "/workspace/legacy-b", config: config({ supportsVision: true }), legacy: "legacy-data" },
  { name: "existing home keeps its files", workspace: "/workspace/legacy-a", config: config({}), legacy: "data" },
];
for (const scenario of cases) {
  if (scenario.legacy) {
    const legacyHome = join(root, scenario.legacy, "workspaces", appData.workspaceStorageKey(scenario.workspace), LEGACY_HOME);
    mkdirSync(join(legacyHome, "sessions", "s-1"), { recursive: true });
    writeFileSync(join(legacyHome, "sessions", "s-1", "state.json"), `{"from":"${scenario.legacy}"}\n`);
    writeFileSync(join(legacyHome, "note.txt"), `legacy ${scenario.name}`);
  }
  const home = profile.ensureProfile(scenario.workspace, scenario.config);
  scenarios.push({
    ...scenario,
    home: relative(root, home).split("\\").join("/"),
    files: files(root),
  });
}
rmSync(join(root, "data"), { recursive: true, force: true });

writeGolden("core", "local_harness_profile.json", {
  runtime: runtimeInfo(),
  bridge: BRIDGE,
  patches,
  yaml,
  scenarios,
});

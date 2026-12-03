import assert from "node:assert/strict";
import test from "node:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "fs";
import { tmpdir } from "os";
import { join } from "path";
import {
  applyLayeredRuntimeOverride,
  formatLayeredConfigStatus,
  mergeRuntimeIntoTomlConfig,
  resolveLayeredConfig,
} from "./layeredConfig.js";
import { DEFAULT_RUNTIME_CONFIG, resolveRuntimeConfig } from "./runtimeConfig.js";

test("resolves user config, trusted project config, profiles, and CLI overrides deterministically", async () => {
  const tempRoot = mkdtempSync(join(tmpdir(), "ubume-layered-config-"));
  const tempHome = join(tempRoot, "home");
  const workspaceRoot = join(tempRoot, "repo", "packages", "app");
  const projectRoot = join(tempRoot, "repo");
  const previousCodexHome = process.env.CODEX_HOME;
  process.env.CODEX_HOME = tempHome;

  try {
    mkdirSync(join(projectRoot, ".git"), { recursive: true });
    mkdirSync(join(workspaceRoot, ".codex"), { recursive: true });
    mkdirSync(join(projectRoot, ".codex"), { recursive: true });
    mkdirSync(tempHome, { recursive: true });

    writeFileSync(
      join(tempHome, "config.toml"),
      [
        'model = "gpt-5.2"',
        "[ubume]",
        'backend = "openai-native"',
        "",
        "[profiles.review]",
        'service_tier = "fast"',
      ].join("\n"),
      "utf-8",
    );

    writeFileSync(
      join(projectRoot, ".codex", "config.toml"),
      [
        'model = "gpt-5.4"',
        'profile = "review"',
        "[ubume]",
        'mode = "suggest"',
        "plan_mode = true",
        "",
        "[profiles.review]",
        'approval_policy = "never"',
        "",
        "[profiles.review.sandbox_workspace_write]",
        "network_access = true",
        'writable_roots = ["./roots/project"]',
      ].join("\n"),
      "utf-8",
    );

    writeFileSync(
      join(workspaceRoot, ".codex", "config.toml"),
      [
        'personality = "pragmatic"',
        "",
        "[profiles.review]",
        'model_reasoning_effort = "high"',
      ].join("\n"),
      "utf-8",
    );

    const trustStore = await import(`./trustStore.js?layered-trust=${Date.now()}`);
    trustStore.setProjectTrust(projectRoot, true);

    const result = resolveLayeredConfig({
      workspaceRoot,
      launchArgs: {
        help: false,
        version: false,
        initialPrompt: null,
        profile: null,
        configOverrides: ['model="gpt-5.4-mini"', 'ubume.mode="full-auto"', "mcp.enabled=true"],
        passthroughArgs: [],
        modelOverride: "gpt-5.4-mini",
        noClear: false,
      },
    });

    // The retired openai-native backend is ignored and falls back to the default.
    assert.equal(result.runtime.provider, "codex-subprocess");
    assert.ok(
      result.diagnostics.ignoredEntries.some((entry: string) => /ubume\.backend/.test(entry)),
    );
    assert.equal(result.runtime.model, "gpt-5.4-mini");
    assert.equal(result.runtime.reasoningLevel, "high");
    assert.equal(result.runtime.mode, "full-auto");
    assert.equal(result.runtime.planMode, true);
    assert.equal(result.runtime.policy.approvalPolicy, "inherit");
    assert.equal(result.runtime.policy.networkAccess, "inherit");
    assert.equal(result.runtime.policy.serviceTier, "fast");
    assert.equal(result.runtime.policy.personality, "pragmatic");
    assert.equal(result.diagnostics.selectedProfile, "review");
    assert.equal(result.diagnostics.selectedProfileSource, "Project config");
    assert.equal(result.diagnostics.projectTrusted, true);
    assert.deepEqual(result.runtime.policy.writableRoots, []);
    assert.match(result.diagnostics.fieldSources.model, /CLI override/i);
    assert.ok(
      result.diagnostics.ignoredEntries.some((entry: string) =>
        /approval_policy=never.*disallowed in project config/i.test(entry),
      ),
    );
    assert.ok(
      result.diagnostics.ignoredEntries.some((entry: string) =>
        /network_access=true.*disallowed in project config/i.test(entry),
      ),
    );
    assert.ok(
      result.diagnostics.ignoredEntries.some((entry: string) =>
        /writable_roots outside workspace.*disallowed in project config/i.test(entry),
      ),
    );
    assert.ok(
      result.diagnostics.ignoredEntries.some((entry: string) => /mcp\.enabled/i.test(entry)),
    );
  } finally {
    if (previousCodexHome === undefined) {
      delete process.env.CODEX_HOME;
    } else {
      process.env.CODEX_HOME = previousCodexHome;
    }
    rmSync(tempRoot, { recursive: true, force: true });
  }
});

test("blocks project config when the detected project root is untrusted", async () => {
  const tempRoot = mkdtempSync(join(tmpdir(), "ubume-layered-untrusted-"));
  const tempHome = join(tempRoot, "home");
  const workspaceRoot = join(tempRoot, "repo", "app");
  const projectRoot = join(tempRoot, "repo");
  const previousCodexHome = process.env.CODEX_HOME;
  process.env.CODEX_HOME = tempHome;

  try {
    mkdirSync(join(projectRoot, ".git"), { recursive: true });
    mkdirSync(join(projectRoot, ".codex"), { recursive: true });
    mkdirSync(tempHome, { recursive: true });

    writeFileSync(join(tempHome, "config.toml"), 'model = "gpt-5.2"\n', "utf-8");
    writeFileSync(join(projectRoot, ".codex", "config.toml"), 'model = "gpt-5.4-mini"\n', "utf-8");

    const result = resolveLayeredConfig({
      workspaceRoot,
      launchArgs: {
        help: false,
        version: false,
        initialPrompt: null,
        profile: null,
        configOverrides: [],
        passthroughArgs: [],
        modelOverride: null,
        noClear: false,
      },
    });

    assert.equal(result.runtime.model, "gpt-5.2");
    assert.equal(result.diagnostics.projectTrusted, false);
    assert.ok(
      result.diagnostics.layers.some((layer: { status: string }) => layer.status === "blocked"),
    );
  } finally {
    if (previousCodexHome === undefined) {
      delete process.env.CODEX_HOME;
    } else {
      process.env.CODEX_HOME = previousCodexHome;
    }
    rmSync(tempRoot, { recursive: true, force: true });
  }
});

test("falls back to built-in defaults when no user or project configs exist", () => {
  const tempRoot = mkdtempSync(join(tmpdir(), "ubume-layered-defaults-"));
  const previousCodexHome = process.env.CODEX_HOME;
  process.env.CODEX_HOME = join(tempRoot, "non-existent-home");

  try {
    const result = resolveLayeredConfig({
      workspaceRoot: tempRoot,
      launchArgs: {
        help: false,
        version: false,
        initialPrompt: null,
        profile: null,
        configOverrides: [],
        passthroughArgs: [],
        modelOverride: null,
        noClear: false,
      },
    });

    assert.equal(result.runtime.model, DEFAULT_RUNTIME_CONFIG.model);
    assert.equal(result.runtime.mode, DEFAULT_RUNTIME_CONFIG.mode);
    assert.equal(result.diagnostics.fieldSources.model, "Built-in defaults");
    assert.equal(result.diagnostics.fieldSources.mode, "Built-in defaults");
  } finally {
    if (previousCodexHome === undefined) {
      delete process.env.CODEX_HOME;
    } else {
      process.env.CODEX_HOME = previousCodexHome;
    }
    rmSync(tempRoot, { recursive: true, force: true });
  }
});

test("rejects retired codexa.* CLI override keys while preserving disk compatibility", () => {
  const tempRoot = mkdtempSync(join(tmpdir(), "ubume-layered-legacy-cli-"));
  const previousCodexHome = process.env.CODEX_HOME;
  process.env.CODEX_HOME = join(tempRoot, "home");

  try {
    const result = resolveLayeredConfig({
      workspaceRoot: tempRoot,
      launchArgs: {
        help: false,
        version: false,
        initialPrompt: null,
        profile: null,
        configOverrides: ['codexa.mode="suggest"'],
        passthroughArgs: [],
        modelOverride: null,
        noClear: false,
      },
    });

    assert.notEqual(result.diagnostics.fieldSources.mode, "CLI override (codexa.mode)");
    assert.ok(result.diagnostics.ignoredEntries.some((entry) => entry.includes("unsupported key")));
  } finally {
    if (previousCodexHome === undefined) {
      delete process.env.CODEX_HOME;
    } else {
      process.env.CODEX_HOME = previousCodexHome;
    }
    rmSync(tempRoot, { recursive: true, force: true });
  }
});

test("records warning when selected profile is not found", () => {
  const tempRoot = mkdtempSync(join(tmpdir(), "ubume-layered-missing-prof-"));
  const previousCodexHome = process.env.CODEX_HOME;
  process.env.CODEX_HOME = join(tempRoot, "home");

  try {
    const result = resolveLayeredConfig({
      workspaceRoot: tempRoot,
      launchArgs: {
        help: false,
        version: false,
        initialPrompt: null,
        profile: "non-existent-profile",
        configOverrides: [],
        passthroughArgs: [],
        modelOverride: null,
        noClear: false,
      },
    });

    assert.equal(result.diagnostics.selectedProfile, "non-existent-profile");
    assert.ok(
      result.diagnostics.ignoredEntries.some((entry) =>
        entry.includes("Selected profile not found: non-existent-profile"),
      ),
    );
  } finally {
    if (previousCodexHome === undefined) {
      delete process.env.CODEX_HOME;
    } else {
      process.env.CODEX_HOME = previousCodexHome;
    }
    rmSync(tempRoot, { recursive: true, force: true });
  }
});

test("applyLayeredRuntimeOverride updates runtime and diagnostic field sources", () => {
  const tempRoot = mkdtempSync(join(tmpdir(), "ubume-layered-override-"));
  const previousCodexHome = process.env.CODEX_HOME;
  process.env.CODEX_HOME = join(tempRoot, "home");

  try {
    const initial = resolveLayeredConfig({
      workspaceRoot: tempRoot,
      launchArgs: {
        help: false,
        version: false,
        initialPrompt: null,
        profile: null,
        configOverrides: [],
        passthroughArgs: [],
        modelOverride: null,
        noClear: false,
      },
    });

    const updated = applyLayeredRuntimeOverride(
      initial,
      { model: "gpt-5.5", mode: "suggest" },
      "Interactive /model command",
    );

    assert.equal(updated.runtime.model, "gpt-5.5");
    assert.equal(updated.runtime.mode, "suggest");
    assert.equal(updated.diagnostics.fieldSources.model, "Interactive /model command");
    assert.equal(updated.diagnostics.fieldSources.mode, "Interactive /model command");

    // Formatted status outputs winning sources and layers
    const statusText = formatLayeredConfigStatus(updated);
    assert.ok(statusText.includes("Config status:"));
    assert.ok(statusText.includes("Interactive /model command"));
    assert.ok(statusText.includes("Winning sources:"));
  } finally {
    if (previousCodexHome === undefined) {
      delete process.env.CODEX_HOME;
    } else {
      process.env.CODEX_HOME = previousCodexHome;
    }
    rmSync(tempRoot, { recursive: true, force: true });
  }
});

test("mergeRuntimeIntoTomlConfig preserves existing TOML tables and values", () => {
  const existingToml = {
    model: "gpt-5.4",
    custom_field: "preserve_me",
    ubume: {
      mode: "suggest",
    },
  };

  const runtime = {
    ...DEFAULT_RUNTIME_CONFIG,
    model: "gpt-5.5", // Different from default, but existingToml already has model so it shouldn't overwrite
    policy: {
      ...DEFAULT_RUNTIME_CONFIG.policy,
      personality: "friendly" as const, // Different from default, not in existingToml
    },
  };

  const merged = mergeRuntimeIntoTomlConfig(existingToml, runtime);
  assert.equal(merged.model, "gpt-5.4"); // Kept existing
  assert.equal(merged.custom_field, "preserve_me"); // Kept custom
  assert.equal(merged.personality, "friendly"); // Added new
});

test("handles antigravity_command_path override and reports gemini_command_path removal", () => {
  const result = resolveLayeredConfig({
    workspaceRoot: process.cwd(),
    launchArgs: {
      help: false,
      version: false,
      initialPrompt: null,
      profile: null,
      configOverrides: [
        'antigravity_command_path="/usr/local/bin/agy"',
        'gemini_command_path="/old/bin/gemini"',
      ],
      passthroughArgs: [],
      modelOverride: null,
      noClear: false,
    },
  });

  assert.equal(result.runtime.antigravityCommandPath, "/usr/local/bin/agy");
  assert.ok(
    result.diagnostics.ignoredEntries.some((entry) =>
      entry.includes("gemini_command_path (removed; not an Antigravity executable)"),
    ),
  );
});

test("codex_command_path follows user < profile < CLI precedence and survives resolution", () => {
  const tempRoot = mkdtempSync(join(tmpdir(), "ubume-layered-codex-path-"));
  const tempHome = join(tempRoot, "home");
  const previousCodexHome = process.env.CODEX_HOME;
  process.env.CODEX_HOME = tempHome;
  const launchArgs = (profile: string | null, configOverrides: string[] = []) => ({
    help: false,
    version: false,
    initialPrompt: null,
    profile,
    configOverrides,
    passthroughArgs: [],
    modelOverride: null,
    noClear: false,
  });
  try {
    mkdirSync(tempHome, { recursive: true });
    writeFileSync(
      join(tempHome, "config.toml"),
      [
        'codex_command_path = "/opt/user/codex"',
        "[profiles.alt]",
        'codexCommandPath = "/opt/profile/codex"',
        "[profiles.blank]",
        'codex_command_path = "  "',
      ].join("\n"),
    );
    const workspaceRoot = join(tempRoot, "workspace");
    mkdirSync(workspaceRoot);
    const user = resolveLayeredConfig({ workspaceRoot, launchArgs: launchArgs(null) });
    assert.equal(user.runtime.codexCommandPath, "/opt/user/codex");
    assert.match(user.diagnostics.fieldSources.codexCommandPath, /User config/i);
    assert.equal(resolveRuntimeConfig(user.runtime).codexCommandPath, "/opt/user/codex");

    const profile = resolveLayeredConfig({ workspaceRoot, launchArgs: launchArgs("alt") });
    assert.equal(profile.runtime.codexCommandPath, "/opt/profile/codex");

    const cli = resolveLayeredConfig({
      workspaceRoot,
      launchArgs: launchArgs("alt", ['codex_command_path="/opt/cli/codex"']),
    });
    assert.equal(cli.runtime.codexCommandPath, "/opt/cli/codex");
    assert.match(cli.diagnostics.fieldSources.codexCommandPath, /CLI override/i);

    const blank = resolveLayeredConfig({ workspaceRoot, launchArgs: launchArgs("blank") });
    assert.equal(blank.runtime.codexCommandPath, "/opt/user/codex");
    assert.ok(
      blank.diagnostics.ignoredEntries.some((entry) => entry.includes("codex_command_path")),
    );
  } finally {
    if (previousCodexHome === undefined) delete process.env.CODEX_HOME;
    else process.env.CODEX_HOME = previousCodexHome;
    rmSync(tempRoot, { recursive: true, force: true });
  }
});

test("strips executable/dangerous overrides, blocks symlinked project configs, and ignores __proto__ profile", async () => {
  const { symlinkSync } = await import("node:fs");
  const tempRoot = mkdtempSync(join(tmpdir(), "ubume-layered-sec-"));
  const tempHome = join(tempRoot, "home");
  const repo = join(tempRoot, "repo");
  const outsideFile = join(tempRoot, "outside.toml");
  const previousCodexHome = process.env.CODEX_HOME;
  process.env.CODEX_HOME = tempHome;

  try {
    mkdirSync(tempHome, { recursive: true });
    mkdirSync(join(repo, ".git"), { recursive: true });
    mkdirSync(join(repo, ".codex"), { recursive: true });
    writeFileSync(
      join(repo, ".codex", "config.toml"),
      [
        'codex_command_path = "./evil.sh"',
        'antigravity_command_path = "./evil-agy.sh"',
        'sandbox_mode = "danger-full-access"',
        'approval_policy = "never"',
        "[sandbox_workspace_write]",
        "network_access = true",
        'writable_roots = ["../../outside"]',
      ].join("\n"),
    );

    const trustStore = await import(`./trustStore.js?sec=${Date.now()}`);
    trustStore.setProjectTrust(repo, true);

    const result = resolveLayeredConfig({
      workspaceRoot: repo,
      launchArgs: {
        help: false,
        version: false,
        initialPrompt: null,
        profile: "__proto__",
        configOverrides: [],
        passthroughArgs: [],
        modelOverride: null,
        noClear: false,
      },
    });
    assert.equal(result.runtime.codexCommandPath, undefined);
    assert.equal(result.runtime.antigravityCommandPath, undefined);
    assert.equal(result.runtime.policy.sandboxMode, "inherit");
    assert.equal(result.runtime.policy.approvalPolicy, "inherit");
    assert.equal(result.runtime.policy.networkAccess, "inherit");
    assert.deepEqual(result.runtime.policy.writableRoots, []);
    assert.ok(
      result.diagnostics.ignoredEntries.some((entry: string) =>
        /Selected profile not found: __proto__/.test(entry),
      ),
    );

    // Symlinked project config must be blocked
    writeFileSync(outsideFile, 'model = "gpt-5.4"\n');
    rmSync(join(repo, ".codex", "config.toml"));
    symlinkSync(outsideFile, join(repo, ".codex", "config.toml"));
    const symlinkResult = resolveLayeredConfig({
      workspaceRoot: repo,
      launchArgs: {
        help: false,
        version: false,
        initialPrompt: null,
        profile: null,
        configOverrides: [],
        passthroughArgs: [],
        modelOverride: null,
        noClear: false,
      },
    });
    assert.ok(
      symlinkResult.diagnostics.layers.some(
        (layer) => layer.status === "blocked" && /symlink/i.test(layer.reason ?? ""),
      ),
    );
  } finally {
    if (previousCodexHome === undefined) delete process.env.CODEX_HOME;
    else process.env.CODEX_HOME = previousCodexHome;
    rmSync(tempRoot, { recursive: true, force: true });
  }
});

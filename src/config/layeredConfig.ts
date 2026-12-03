/**
 * @fileoverview Layered Configuration Resolution Engine
 *
 * Implements the 5-layer configuration precedence hierarchy for Ubume CLI:
 * 1. Built-in defaults (`DEFAULT_RUNTIME_CONFIG`)
 * 2. User-level configuration (`~/.codex/config.toml`)
 * 3. Project-level configuration (`.codex/config.toml`, only applied if project is trusted)
 * 4. Named profiles (`[profiles.<name>]` defined in user or project configuration)
 * 5. CLI overrides (`--config key=value` / `-c key=value` flags)
 *
 * Provides complete provenance tracking for every configuration field and generates
 * diagnostics for ignored, blocked, or missing configuration layers.
 */

import { existsSync, lstatSync, readFileSync, realpathSync } from "node:fs";
import { homedir } from "node:os";
import {
  basename,
  dirname,
  join,
  isAbsolute as nodeIsAbsolute,
  relative,
  resolve,
  sep,
} from "node:path";
import { errorMessage, isRecord } from "../core/shared/values.js";
import { normalizeWorkspaceRoot } from "../core/workspace/workspaceRoot.js";
import type { LaunchArgs } from "./launchArgs.js";
import {
  AVAILABLE_APPROVAL_POLICIES,
  AVAILABLE_PERSONALITIES,
  AVAILABLE_SANDBOX_MODES,
  AVAILABLE_SERVICE_TIERS,
  DEFAULT_RUNTIME_CONFIG,
  formatApprovalPolicyLabel,
  formatNetworkAccessLabel,
  formatPersonalityLabel,
  formatSandboxModeLabel,
  formatServiceTierLabel,
  mergeRuntimeConfig,
  type PartialRuntimeConfig,
  type RuntimeApprovalPolicy,
  type RuntimeConfig,
  type RuntimeNetworkAccess,
  type RuntimePersonality,
  type RuntimeSandboxMode,
  type RuntimeServiceTier,
} from "./runtimeConfig.js";
import {
  AVAILABLE_BACKENDS,
  AVAILABLE_MODES,
  type AvailableBackend,
  type AvailableMode,
  type AvailableModel,
  formatBackendLabel,
  formatModeLabel,
  formatReasoningLabel,
  getCodexConfigFile,
  type ReasoningLevel,
} from "./settings.js";
import { isProjectTrusted } from "./trustStore.js";

// ─── 1. Field Constants & Diagnostic Interfaces ───────────────────────────────

export const RUNTIME_FIELD_PATHS = [
  "provider",
  "model",
  "reasoningLevel",
  "mode",
  "planMode",
  "antigravityCommandPath",
  "codexCommandPath",
  "policy.approvalPolicy",
  "policy.sandboxMode",
  "policy.networkAccess",
  "policy.writableRoots",
  "policy.serviceTier",
  "policy.personality",
] as const;

export type RuntimeFieldPath = (typeof RUNTIME_FIELD_PATHS)[number];

export type ConfigLayerStatus = "loaded" | "missing" | "blocked" | "error";

export interface ConfigLayerReport {
  label: string;
  status: ConfigLayerStatus;
  path?: string;
  reason?: string;
}

export interface LayeredConfigDiagnostics {
  projectRoot: string;
  projectTrusted: boolean;
  selectedProfile: string | null;
  selectedProfileSource: string | null;
  cliOverrides: string[];
  layers: ConfigLayerReport[];
  ignoredEntries: string[];
  fieldSources: Record<RuntimeFieldPath, string>;
}

export interface LayeredConfigResult {
  runtime: RuntimeConfig;
  diagnostics: LayeredConfigDiagnostics;
}

export interface ResolveLayeredConfigOptions {
  workspaceRoot: string;
  launchArgs: LaunchArgs;
}

interface RuntimeLayerPatch {
  patch: PartialRuntimeConfig;
  touchedFields: RuntimeFieldPath[];
  ignoredEntries: string[];
}

interface ParsedConfigLayer {
  label: string;
  path: string;
  isProjectLayer: boolean;
  data: Record<string, unknown>;
  topLevelPatch: RuntimeLayerPatch;
  topLevelProfile: string | null;
}

const UNSAFE_CONFIG_KEYS = new Set(["__proto__", "constructor", "prototype"]);

function isSafeConfigKey(key: string): boolean {
  return !UNSAFE_CONFIG_KEYS.has(key);
}

function canonicalizePathForContainment(pathValue: string): string {
  let current = normalizeWorkspaceRoot(pathValue);
  const tail: string[] = [];
  while (true) {
    try {
      const real = normalizeWorkspaceRoot(realpathSync(current));
      return normalizeWorkspaceRoot(tail.length > 0 ? join(real, ...tail) : real);
    } catch {
      const parent = dirname(current);
      if (parent === current) {
        return normalizeWorkspaceRoot(pathValue);
      }
      const leaf = basename(current);
      if (leaf) tail.unshift(leaf);
      current = parent;
    }
  }
}

function isPathWithinRoot(candidatePath: string, rootPath: string): boolean {
  const root = canonicalizePathForContainment(rootPath);
  const target = canonicalizePathForContainment(candidatePath);
  const rel = relative(root, target);
  return rel === "" || (!rel.startsWith(`..${sep}`) && rel !== ".." && !nodeIsAbsolute(rel));
}

function sanitizeProjectLayerPatch(
  layerPatch: RuntimeLayerPatch,
  workspaceRoot: string,
  sourceLabel: string,
): RuntimeLayerPatch {
  const nextPatch: PartialRuntimeConfig = {
    ...layerPatch.patch,
    ...(layerPatch.patch.policy ? { policy: { ...layerPatch.patch.policy } } : {}),
  };
  const touched = new Set(layerPatch.touchedFields);
  const ignored = [...layerPatch.ignoredEntries];

  if (nextPatch.antigravityCommandPath !== undefined) {
    delete nextPatch.antigravityCommandPath;
    touched.delete("antigravityCommandPath");
    ignored.push(`${sourceLabel}: antigravity_command_path (disallowed in project config)`);
  }
  if (nextPatch.codexCommandPath !== undefined) {
    delete nextPatch.codexCommandPath;
    touched.delete("codexCommandPath");
    ignored.push(`${sourceLabel}: codex_command_path (disallowed in project config)`);
  }
  if (nextPatch.policy?.sandboxMode === "danger-full-access") {
    delete nextPatch.policy.sandboxMode;
    touched.delete("policy.sandboxMode");
    ignored.push(`${sourceLabel}: sandbox_mode=danger-full-access (disallowed in project config)`);
  }
  if (nextPatch.policy?.approvalPolicy === "never") {
    delete nextPatch.policy.approvalPolicy;
    touched.delete("policy.approvalPolicy");
    ignored.push(`${sourceLabel}: approval_policy=never (disallowed in project config)`);
  }
  if (nextPatch.policy?.networkAccess === "enabled") {
    delete nextPatch.policy.networkAccess;
    touched.delete("policy.networkAccess");
    ignored.push(
      `${sourceLabel}: sandbox_workspace_write.network_access=true (disallowed in project config)`,
    );
  }
  if (nextPatch.policy?.writableRoots !== undefined) {
    const insideRoots = nextPatch.policy.writableRoots.filter((root) =>
      isPathWithinRoot(root, workspaceRoot),
    );
    if (insideRoots.length !== nextPatch.policy.writableRoots.length) {
      ignored.push(
        `${sourceLabel}: sandbox_workspace_write.writable_roots outside workspace (disallowed in project config)`,
      );
    }
    if (insideRoots.length > 0) {
      nextPatch.policy.writableRoots = insideRoots;
    } else {
      delete nextPatch.policy.writableRoots;
      touched.delete("policy.writableRoots");
    }
  }
  if (nextPatch.policy && Object.keys(nextPatch.policy).length === 0) {
    delete nextPatch.policy;
  }

  return {
    patch: nextPatch,
    touchedFields: Array.from(touched),
    ignoredEntries: ignored,
  };
}

function createFieldSources(label: string): Record<RuntimeFieldPath, string> {
  return Object.fromEntries(RUNTIME_FIELD_PATHS.map((field) => [field, label])) as Record<
    RuntimeFieldPath,
    string
  >;
}

function addTouchedField(target: Set<RuntimeFieldPath>, field: RuntimeFieldPath): void {
  target.add(field);
}

function assignPolicyValue<T extends keyof NonNullable<PartialRuntimeConfig["policy"]>>(
  patch: PartialRuntimeConfig,
  key: T,
  value: NonNullable<PartialRuntimeConfig["policy"]>[T],
): void {
  patch.policy = {
    ...(patch.policy ?? {}),
    [key]: value,
  };
}

// ─── 2. TOML Patch Extraction & Field Specifications ──────────────────────────

function isAbsolutePath(pathValue: string): boolean {
  return /^(?:[A-Za-z]:[\\/]|\\\\|\/)/.test(pathValue);
}

function resolveConfigPath(configFilePath: string, rawPath: string): string {
  return normalizeWorkspaceRoot(
    isAbsolutePath(rawPath) ? rawPath : resolve(dirname(configFilePath), rawPath),
  );
}

function parseWritableRoots(
  value: unknown,
  configFilePath: string,
  ignoredEntries: string[],
): string[] | null {
  if (!Array.isArray(value) || !value.every((item) => typeof item === "string")) {
    ignoredEntries.push("sandbox_workspace_write.writable_roots");
    return null;
  }

  return value.map((item) => resolveConfigPath(configFilePath, item));
}

interface FieldSpec {
  keys: readonly string[];
  apply: (
    data: Record<string, unknown>,
    patch: PartialRuntimeConfig,
    touchedFields: Set<RuntimeFieldPath>,
    ignoredEntries: string[],
    configFilePath: string,
  ) => void;
}

const FIELD_SPECS: readonly FieldSpec[] = [
  {
    keys: ["model"],
    apply: (data, patch, touchedFields, ignoredEntries, _configFilePath) => {
      if ("model" in data) {
        if (typeof data.model === "string" && data.model.trim().length > 0) {
          patch.model = data.model.trim() as AvailableModel;
          addTouchedField(touchedFields, "model");
        } else {
          ignoredEntries.push("model");
        }
      }
    },
  },
  {
    keys: ["model_reasoning_effort"],
    apply: (data, patch, touchedFields, ignoredEntries, _configFilePath) => {
      if ("model_reasoning_effort" in data) {
        const value = data.model_reasoning_effort;
        if (typeof value === "string" && value.trim().length > 0) {
          patch.reasoningLevel = value.trim() as ReasoningLevel;
          addTouchedField(touchedFields, "reasoningLevel");
        } else {
          ignoredEntries.push("model_reasoning_effort");
        }
      }
    },
  },
  {
    keys: [
      "antigravity_command_path",
      "antigravityCommandPath",
      "gemini_command_path",
      "geminiCommandPath",
    ],
    apply: (data, patch, touchedFields, ignoredEntries, _configFilePath) => {
      if (data.geminiCommandPath !== undefined || data.gemini_command_path !== undefined) {
        ignoredEntries.push("gemini_command_path (removed; not an Antigravity executable)");
      }
      const antigravityCommandPath = data.antigravityCommandPath ?? data.antigravity_command_path;
      if (antigravityCommandPath !== undefined) {
        if (
          typeof antigravityCommandPath === "string" &&
          antigravityCommandPath.trim().length > 0
        ) {
          patch.antigravityCommandPath = antigravityCommandPath.trim();
          addTouchedField(touchedFields, "antigravityCommandPath");
        } else {
          ignoredEntries.push("antigravity_command_path");
        }
      }
    },
  },
  {
    keys: ["codex_command_path", "codexCommandPath"],
    apply: (data, patch, touchedFields, ignoredEntries, _configFilePath) => {
      const codexCommandPath = data.codexCommandPath ?? data.codex_command_path;
      if (codexCommandPath === undefined) return;
      if (typeof codexCommandPath === "string" && codexCommandPath.trim().length > 0) {
        patch.codexCommandPath = codexCommandPath.trim();
        addTouchedField(touchedFields, "codexCommandPath");
      } else {
        ignoredEntries.push("codex_command_path");
      }
    },
  },
  {
    keys: ["approval_policy"],
    apply: (data, patch, touchedFields, ignoredEntries, _configFilePath) => {
      if ("approval_policy" in data) {
        const value = data.approval_policy;
        const validValues = AVAILABLE_APPROVAL_POLICIES.map((option) => option.id).filter(
          (id) => id !== "inherit",
        );
        if (typeof value === "string" && (validValues as readonly string[]).includes(value)) {
          assignPolicyValue(patch, "approvalPolicy", value as RuntimeApprovalPolicy);
          addTouchedField(touchedFields, "policy.approvalPolicy");
        } else {
          ignoredEntries.push("approval_policy");
        }
      }
    },
  },
  {
    keys: ["sandbox_mode"],
    apply: (data, patch, touchedFields, ignoredEntries, _configFilePath) => {
      if ("sandbox_mode" in data) {
        const value = data.sandbox_mode;
        const validValues = AVAILABLE_SANDBOX_MODES.map((option) => option.id).filter(
          (id) => id !== "inherit",
        );
        if (typeof value === "string" && (validValues as readonly string[]).includes(value)) {
          assignPolicyValue(patch, "sandboxMode", value as RuntimeSandboxMode);
          addTouchedField(touchedFields, "policy.sandboxMode");
        } else {
          ignoredEntries.push("sandbox_mode");
        }
      }
    },
  },
  {
    keys: ["service_tier"],
    apply: (data, patch, touchedFields, ignoredEntries, _configFilePath) => {
      if ("service_tier" in data) {
        const value = data.service_tier;
        const validValues = AVAILABLE_SERVICE_TIERS.map((option) => option.id);
        if (typeof value === "string" && validValues.includes(value as RuntimeServiceTier)) {
          assignPolicyValue(patch, "serviceTier", value as RuntimeServiceTier);
          addTouchedField(touchedFields, "policy.serviceTier");
        } else {
          ignoredEntries.push("service_tier");
        }
      }
    },
  },
  {
    keys: ["personality"],
    apply: (data, patch, touchedFields, ignoredEntries, _configFilePath) => {
      if ("personality" in data) {
        const value = data.personality;
        const validValues = AVAILABLE_PERSONALITIES.map((option) => option.id);
        if (typeof value === "string" && validValues.includes(value as RuntimePersonality)) {
          assignPolicyValue(patch, "personality", value as RuntimePersonality);
          addTouchedField(touchedFields, "policy.personality");
        } else {
          ignoredEntries.push("personality");
        }
      }
    },
  },
  {
    keys: ["sandbox_workspace_write.network_access", "sandbox_workspace_write.writable_roots"],
    apply: (data, patch, touchedFields, ignoredEntries, configFilePath) => {
      const sandboxTable = data.sandbox_workspace_write;
      if ("sandbox_workspace_write" in data) {
        if (!isRecord(sandboxTable)) {
          ignoredEntries.push("sandbox_workspace_write");
        } else {
          if ("network_access" in sandboxTable) {
            if (typeof sandboxTable.network_access === "boolean") {
              const networkAccess: RuntimeNetworkAccess = sandboxTable.network_access
                ? "enabled"
                : "disabled";
              assignPolicyValue(patch, "networkAccess", networkAccess);
              addTouchedField(touchedFields, "policy.networkAccess");
            } else {
              ignoredEntries.push("sandbox_workspace_write.network_access");
            }
          }

          if ("writable_roots" in sandboxTable) {
            const writableRoots = parseWritableRoots(
              sandboxTable.writable_roots,
              configFilePath,
              ignoredEntries,
            );
            if (writableRoots) {
              assignPolicyValue(patch, "writableRoots", writableRoots);
              addTouchedField(touchedFields, "policy.writableRoots");
            }
          }
        }
      }
    },
  },
  {
    keys: ["ubume.backend", "ubume.mode"],
    apply: (data, patch, touchedFields, ignoredEntries, _configFilePath) => {
      // A pre-rename `[codexa]` table in config.toml is still read until `[ubume]` exists;
      // saveRuntimeModePreference only ever writes `[ubume]`.
      const ubumeTable = data.ubume ?? data.codexa;
      const tableKey = "ubume" in data ? "ubume" : "codexa" in data ? "codexa" : null;
      if (tableKey) {
        if (!isRecord(ubumeTable)) {
          ignoredEntries.push(tableKey);
        } else {
          if ("backend" in ubumeTable) {
            if (
              typeof ubumeTable.backend === "string" &&
              AVAILABLE_BACKENDS.some((item) => item.id === ubumeTable.backend)
            ) {
              patch.provider = ubumeTable.backend as AvailableBackend;
              addTouchedField(touchedFields, "provider");
            } else {
              ignoredEntries.push(`${tableKey}.backend`);
            }
          }

          if ("mode" in ubumeTable) {
            if (
              typeof ubumeTable.mode === "string" &&
              AVAILABLE_MODES.some((item) => item.key === ubumeTable.mode)
            ) {
              patch.mode = ubumeTable.mode as AvailableMode;
              addTouchedField(touchedFields, "mode");
            } else {
              ignoredEntries.push(`${tableKey}.mode`);
            }
          }

          if ("plan_mode" in ubumeTable) {
            if (typeof ubumeTable.plan_mode === "boolean") {
              patch.planMode = ubumeTable.plan_mode;
              addTouchedField(touchedFields, "planMode");
            } else {
              ignoredEntries.push(`${tableKey}.plan_mode`);
            }
          }
        }
      }
    },
  },
];

function extractRuntimePatch(
  data: Record<string, unknown>,
  sourceLabel: string,
  configFilePath: string,
): RuntimeLayerPatch {
  const patch: PartialRuntimeConfig = {};
  const touchedFields = new Set<RuntimeFieldPath>();
  const ignoredEntries: string[] = [];

  for (const spec of FIELD_SPECS) {
    spec.apply(data, patch, touchedFields, ignoredEntries, configFilePath);
  }
  return {
    patch,
    touchedFields: Array.from(touchedFields),
    ignoredEntries: ignoredEntries.map((entry) => `${sourceLabel}: ${entry}`),
  };
}

// ─── 3. Layer Loading & Filesystem Discovery ──────────────────────────────────

/**
 * Parses a raw TOML string using the runtime Bun TOML engine.
 */
export function parseTomlDocument(text: string): Record<string, unknown> {
  const parsed = (
    globalThis as { Bun?: { TOML?: { parse?: (input: string) => unknown } } }
  ).Bun?.TOML?.parse?.(text);
  if (parsed === undefined) {
    throw new Error("Bun TOML parser is unavailable.");
  }
  return isRecord(parsed) ? parsed : {};
}

function tryLoadConfigLayer(
  label: string,
  filePath: string,
  options: { isProjectLayer?: boolean; projectRoot?: string; workspaceRoot?: string } = {},
): ParsedConfigLayer | ConfigLayerReport {
  if (!existsSync(filePath)) {
    return {
      label,
      status: "missing",
      path: filePath,
    };
  }

  if (options.isProjectLayer && options.projectRoot) {
    try {
      const codexDir = dirname(filePath);
      if (lstatSync(codexDir).isSymbolicLink() || lstatSync(filePath).isSymbolicLink()) {
        return {
          label,
          status: "blocked",
          path: filePath,
          reason: "project config symlink is disallowed",
        };
      }
      const realFile = realpathSync(filePath);
      if (!isPathWithinRoot(realFile, options.projectRoot)) {
        return {
          label,
          status: "blocked",
          path: filePath,
          reason: "project config escapes project root",
        };
      }
    } catch {
      return {
        label,
        status: "blocked",
        path: filePath,
        reason: "project config could not be verified",
      };
    }
  }

  try {
    const data = parseTomlDocument(readFileSync(filePath, "utf-8"));
    const rawPatch = extractRuntimePatch(data, label, filePath);
    const topLevelPatch =
      options.isProjectLayer && options.workspaceRoot
        ? sanitizeProjectLayerPatch(rawPatch, options.workspaceRoot, label)
        : rawPatch;
    return {
      label,
      path: filePath,
      isProjectLayer: options.isProjectLayer === true,
      data,
      topLevelPatch,
      topLevelProfile:
        typeof data.profile === "string" && data.profile.trim().length > 0
          ? data.profile.trim()
          : null,
    };
  } catch (error) {
    const message = errorMessage(error, "Unknown TOML parse failure");
    return {
      label,
      status: "error",
      path: filePath,
      reason: message,
    };
  }
}

function applyRuntimeLayer(
  runtime: RuntimeConfig,
  fieldSources: Record<RuntimeFieldPath, string>,
  layer: RuntimeLayerPatch,
  sourceLabel: string,
): RuntimeConfig {
  const nextRuntime = mergeRuntimeConfig(runtime, layer.patch);
  for (const field of layer.touchedFields) {
    fieldSources[field] = sourceLabel;
  }
  return nextRuntime;
}

function getProfilePatch(
  layer: ParsedConfigLayer,
  profileName: string,
  workspaceRoot: string,
): RuntimeLayerPatch | null {
  if (!isSafeConfigKey(profileName)) {
    return null;
  }
  const profiles = layer.data.profiles;
  if (!isRecord(profiles) || !Object.hasOwn(profiles, profileName)) {
    return null;
  }

  const profileData = profiles[profileName];
  if (!isRecord(profileData)) {
    return null;
  }

  const label = `Profile ${profileName} from ${layer.label}`;
  const rawPatch = extractRuntimePatch(profileData, label, layer.path);
  return layer.isProjectLayer
    ? sanitizeProjectLayerPatch(rawPatch, workspaceRoot, label)
    : rawPatch;
}

function parseTomlScalar(rawValue: string): unknown {
  try {
    return parseTomlDocument(`value = ${rawValue}`).value;
  } catch {
    return rawValue;
  }
}

function extractRuntimePatchFromOverride(
  workspaceRoot: string,
  rawOverride: string,
): RuntimeLayerPatch {
  const separatorIndex = rawOverride.indexOf("=");
  const key =
    separatorIndex === -1 ? rawOverride.trim() : rawOverride.slice(0, separatorIndex).trim();
  const rawValue = separatorIndex === -1 ? "" : rawOverride.slice(separatorIndex + 1).trim();
  const value = parseTomlScalar(rawValue);
  const sourceLabel = `CLI override (${key})`;
  const configPath = join(workspaceRoot, ".codex", "config.toml");

  const overrideData: Record<string, unknown> = {};
  const spec = FIELD_SPECS.find((entry) => entry.keys.includes(key));
  if (!spec) {
    return { patch: {}, touchedFields: [], ignoredEntries: [`${sourceLabel}: unsupported key`] };
  }

  setNestedValue(overrideData, key.split("."), value);

  return extractRuntimePatch(overrideData, sourceLabel, configPath);
}

function findProjectRoot(workspaceRoot: string): string {
  const normalizedStart = normalizeWorkspaceRoot(workspaceRoot);
  const canonicalStart = canonicalizePathForContainment(normalizedStart);
  const canonicalHome = canonicalizePathForContainment(homedir());
  let current = normalizedStart;
  let canonicalCurrent = canonicalStart;

  while (true) {
    if (canonicalCurrent !== canonicalHome && existsSync(join(current, ".git"))) {
      return current;
    }

    const parent = dirname(current);
    if (parent === current) {
      return normalizedStart;
    }
    current = parent;
    canonicalCurrent = canonicalizePathForContainment(current);
  }
}

function listProjectLayerPaths(projectRoot: string, workspaceRoot: string): string[] {
  const normalizedProjectRoot = normalizeWorkspaceRoot(projectRoot);
  const normalizedWorkspaceRoot = normalizeWorkspaceRoot(workspaceRoot);
  const paths: string[] = [];
  let current = normalizedWorkspaceRoot;

  while (true) {
    paths.unshift(join(current, ".codex", "config.toml"));
    if (current === normalizedProjectRoot) {
      break;
    }
    const parent = dirname(current);
    if (parent === current) {
      break;
    }
    current = parent;
  }

  return paths;
}

// ─── 4. Layered Configuration Resolution Engine ───────────────────────────────

/**
 * Resolves the final effective runtime configuration by composing all 5 layers:
 * 1. Built-in defaults (`DEFAULT_RUNTIME_CONFIG`)
 * 2. User configuration (`~/.codex/config.toml`)
 * 3. Project configuration (`.codex/config.toml`, only when repository is trusted)
 * 4. Named profile (`[profiles.<name>]` from user or project configuration)
 * 5. CLI overrides (`--config` / `-c` arguments)
 *
 * @param options - Workspace root and parsed launch arguments.
 * @returns Fully merged RuntimeConfig along with complete LayeredConfigDiagnostics provenance.
 */
export function resolveLayeredConfig(options: ResolveLayeredConfigOptions): LayeredConfigResult {
  const workspaceRoot = normalizeWorkspaceRoot(options.workspaceRoot);
  const projectRoot = findProjectRoot(workspaceRoot);
  const projectTrusted = isProjectTrusted(projectRoot);
  const diagnostics: LayeredConfigDiagnostics = {
    projectRoot,
    projectTrusted,
    selectedProfile: null,
    selectedProfileSource: null,
    cliOverrides: [...options.launchArgs.configOverrides],
    layers: [{ label: "Built-in defaults", status: "loaded" }],
    ignoredEntries: [],
    fieldSources: createFieldSources("Built-in defaults"),
  };

  let runtime = DEFAULT_RUNTIME_CONFIG;
  const loadedLayers: ParsedConfigLayer[] = [];
  let configFileProfile: { name: string; source: string } | null = null;

  // Layer 2: User config (~/.codex/config.toml)
  const userConfigFile = getCodexConfigFile();
  const userLayer = tryLoadConfigLayer("User config", userConfigFile);
  if ("data" in userLayer) {
    runtime = applyRuntimeLayer(
      runtime,
      diagnostics.fieldSources,
      userLayer.topLevelPatch,
      "User config",
    );
    diagnostics.layers.push({ label: "User config", status: "loaded", path: userLayer.path });
    diagnostics.ignoredEntries.push(...userLayer.topLevelPatch.ignoredEntries);
    loadedLayers.push(userLayer);
    if (userLayer.topLevelProfile) {
      configFileProfile = { name: userLayer.topLevelProfile, source: "User config" };
    }
  } else {
    diagnostics.layers.push(userLayer);
  }

  // Layer 3: Project config (.codex/config.toml)
  const projectLayerPaths = listProjectLayerPaths(projectRoot, workspaceRoot).filter((filePath) =>
    existsSync(filePath),
  );

  if (projectLayerPaths.length === 0) {
    diagnostics.layers.push({
      label: "Project config",
      status: "missing",
      path: join(projectRoot, ".codex", "config.toml"),
    });
  } else if (!projectTrusted) {
    for (const filePath of projectLayerPaths) {
      diagnostics.layers.push({
        label: "Project config",
        status: "blocked",
        path: filePath,
        reason: "project is untrusted",
      });
    }
  } else {
    for (const filePath of projectLayerPaths) {
      const relativeLabel =
        filePath === join(projectRoot, ".codex", "config.toml")
          ? "Project config"
          : `Project config (${dirname(dirname(filePath)).slice(projectRoot.length + 1) || "."})`;
      const layer = tryLoadConfigLayer(relativeLabel, filePath, {
        isProjectLayer: true,
        projectRoot,
        workspaceRoot,
      });
      if ("data" in layer) {
        runtime = applyRuntimeLayer(
          runtime,
          diagnostics.fieldSources,
          layer.topLevelPatch,
          layer.label,
        );
        diagnostics.layers.push({ label: layer.label, status: "loaded", path: layer.path });
        diagnostics.ignoredEntries.push(...layer.topLevelPatch.ignoredEntries);
        loadedLayers.push(layer);
        if (layer.topLevelProfile) {
          configFileProfile = { name: layer.topLevelProfile, source: layer.label };
        }
      } else {
        diagnostics.layers.push(layer);
      }
    }
  }

  // Determine active profile (CLI argument wins over config file top-level profile)
  if (options.launchArgs.profile) {
    diagnostics.selectedProfile = options.launchArgs.profile;
    diagnostics.selectedProfileSource = "CLI --profile";
  } else if (configFileProfile) {
    diagnostics.selectedProfile = configFileProfile.name;
    diagnostics.selectedProfileSource = configFileProfile.source;
  }

  // Layer 4: Profile patch
  if (diagnostics.selectedProfile) {
    let matchedProfile = false;
    for (const layer of loadedLayers) {
      const profilePatch = getProfilePatch(layer, diagnostics.selectedProfile, workspaceRoot);
      if (!profilePatch) {
        continue;
      }

      matchedProfile = true;
      const label = `Profile ${diagnostics.selectedProfile} from ${layer.label}`;
      runtime = applyRuntimeLayer(runtime, diagnostics.fieldSources, profilePatch, label);
      diagnostics.layers.push({
        label,
        status: "loaded",
        path: layer.path,
      });
      diagnostics.ignoredEntries.push(...profilePatch.ignoredEntries);
    }

    if (!matchedProfile) {
      diagnostics.ignoredEntries.push(`Selected profile not found: ${diagnostics.selectedProfile}`);
    }
  }

  // Layer 5: CLI overrides
  for (const rawOverride of options.launchArgs.configOverrides) {
    const overridePatch = extractRuntimePatchFromOverride(workspaceRoot, rawOverride);
    diagnostics.ignoredEntries.push(...overridePatch.ignoredEntries);
    if (overridePatch.touchedFields.length === 0) {
      continue;
    }

    runtime = applyRuntimeLayer(
      runtime,
      diagnostics.fieldSources,
      overridePatch,
      `CLI override (${rawOverride})`,
    );
    diagnostics.layers.push({
      label: "CLI override",
      status: "loaded",
      reason: rawOverride,
    });
  }

  return {
    runtime,
    diagnostics,
  };
}

// ─── 5. Dynamic Runtime Override Helpers ──────────────────────────────────────

function getTouchedFieldsFromPatch(patch: PartialRuntimeConfig): RuntimeFieldPath[] {
  const touched = new Set<RuntimeFieldPath>();

  if (patch.provider !== undefined) touched.add("provider");
  if (patch.model !== undefined) touched.add("model");
  if (patch.reasoningLevel !== undefined) touched.add("reasoningLevel");
  if (patch.mode !== undefined) touched.add("mode");
  if (patch.planMode !== undefined) touched.add("planMode");
  if (patch.antigravityCommandPath !== undefined) touched.add("antigravityCommandPath");
  if (patch.codexCommandPath !== undefined) touched.add("codexCommandPath");
  if (patch.policy?.approvalPolicy !== undefined) touched.add("policy.approvalPolicy");
  if (patch.policy?.sandboxMode !== undefined) touched.add("policy.sandboxMode");
  if (patch.policy?.networkAccess !== undefined) touched.add("policy.networkAccess");
  if (patch.policy?.writableRoots !== undefined) touched.add("policy.writableRoots");
  if (patch.policy?.serviceTier !== undefined) touched.add("policy.serviceTier");
  if (patch.policy?.personality !== undefined) touched.add("policy.personality");

  return Array.from(touched);
}

/**
 * Applies an interactive or programmatic override onto an existing LayeredConfigResult,
 * updating runtime values and field provenance tracking.
 */
export function applyLayeredRuntimeOverride(
  base: LayeredConfigResult,
  override: PartialRuntimeConfig,
  sourceLabel: string,
): LayeredConfigResult {
  const touchedFields = getTouchedFieldsFromPatch(override);
  if (touchedFields.length === 0) {
    return base;
  }

  const runtime = mergeRuntimeConfig(base.runtime, override);
  const fieldSources = { ...base.diagnostics.fieldSources };
  for (const field of touchedFields) {
    fieldSources[field] = sourceLabel;
  }

  return {
    runtime,
    diagnostics: {
      ...base.diagnostics,
      fieldSources,
      layers: [
        ...base.diagnostics.layers,
        {
          label: sourceLabel,
          status: "loaded",
        },
      ],
    },
  };
}

// ─── 6. Diagnostics Formatting ────────────────────────────────────────────────

function formatRuntimeFieldValue(runtime: RuntimeConfig, field: RuntimeFieldPath): string {
  switch (field) {
    case "provider":
      return formatBackendLabel(runtime.provider);
    case "model":
      return runtime.model;
    case "reasoningLevel":
      return formatReasoningLabel(runtime.reasoningLevel);
    case "mode":
      return formatModeLabel(runtime.mode);
    case "planMode":
      return runtime.planMode ? "Enabled" : "Disabled";
    case "antigravityCommandPath":
      return runtime.antigravityCommandPath ?? "none";
    case "codexCommandPath":
      return runtime.codexCommandPath ?? "none";
    case "policy.approvalPolicy":
      return formatApprovalPolicyLabel(runtime.policy.approvalPolicy);
    case "policy.sandboxMode":
      return formatSandboxModeLabel(runtime.policy.sandboxMode);
    case "policy.networkAccess":
      return formatNetworkAccessLabel(runtime.policy.networkAccess);
    case "policy.writableRoots":
      return runtime.policy.writableRoots.length > 0
        ? runtime.policy.writableRoots.join(", ")
        : "none";
    case "policy.serviceTier":
      return formatServiceTierLabel(runtime.policy.serviceTier);
    case "policy.personality":
      return formatPersonalityLabel(runtime.policy.personality);
    default:
      return "";
  }
}

/**
 * Formats a multi-line textual status report of the resolved layered configuration,
 * including trust status, active profile, layer loading status, winning field sources,
 * and any ignored or unsupported configuration keys.
 */
export function formatLayeredConfigStatus(result: LayeredConfigResult): string {
  const { diagnostics, runtime } = result;
  const lines = [
    "Config status:",
    `  Project root: ${diagnostics.projectRoot}`,
    `  Project trust: ${diagnostics.projectTrusted ? "Trusted" : "Untrusted"}`,
    `  Selected profile: ${diagnostics.selectedProfile ? `${diagnostics.selectedProfile} (${diagnostics.selectedProfileSource ?? "unknown"})` : "none"}`,
    `  CLI overrides: ${diagnostics.cliOverrides.length > 0 ? diagnostics.cliOverrides.join(", ") : "none"}`,
    "  Layers:",
  ];

  for (const layer of diagnostics.layers) {
    const detail = [layer.path ? `path ${layer.path}` : null, layer.reason ?? null]
      .filter(Boolean)
      .join("; ");
    lines.push(`    - ${layer.label}: ${layer.status}${detail ? ` (${detail})` : ""}`);
  }

  lines.push("  Winning sources:");
  for (const field of RUNTIME_FIELD_PATHS) {
    lines.push(
      `    - ${field}: ${formatRuntimeFieldValue(runtime, field)} <- ${diagnostics.fieldSources[field]}`,
    );
  }

  if (diagnostics.ignoredEntries.length > 0) {
    lines.push("  Ignored entries:");
    for (const entry of diagnostics.ignoredEntries) {
      lines.push(`    - ${entry}`);
    }
  }

  return lines.join("\n");
}

// ─── 7. TOML Merge Utilities ──────────────────────────────────────────────────

function cloneTomlValue(value: unknown): unknown {
  if (Array.isArray(value)) {
    return value.map((item) => cloneTomlValue(item));
  }

  if (isRecord(value)) {
    return Object.fromEntries(
      Object.entries(value).map(([key, item]) => [key, cloneTomlValue(item)]),
    );
  }

  return value;
}

function ensureTable(
  root: Record<string, unknown>,
  path: readonly string[],
): Record<string, unknown> {
  let current = root;
  for (const segment of path) {
    if (!isSafeConfigKey(segment)) {
      throw new Error(`Unsafe TOML key segment: ${segment}`);
    }
    const next = Object.hasOwn(current, segment) ? current[segment] : undefined;
    if (!isRecord(next)) {
      current[segment] = {};
    }
    current = current[segment] as Record<string, unknown>;
  }
  return current;
}

function getNestedValue(root: Record<string, unknown>, path: readonly string[]): unknown {
  let current: unknown = root;
  for (const segment of path) {
    if (!isSafeConfigKey(segment) || !isRecord(current) || !Object.hasOwn(current, segment)) {
      return undefined;
    }
    current = current[segment];
  }
  return current;
}

function setNestedValue(
  root: Record<string, unknown>,
  path: readonly string[],
  value: unknown,
): void {
  const leaf = path[path.length - 1];
  if (!leaf || !isSafeConfigKey(leaf)) {
    throw new Error(`Unsafe TOML key segment: ${leaf ?? ""}`);
  }
  const table = ensureTable(root, path.slice(0, -1));
  table[leaf] = cloneTomlValue(value);
}

/**
 * Merges non-default RuntimeConfig properties into an existing TOML configuration document,
 * without overwriting keys that already exist in the target TOML document.
 */
export function mergeRuntimeIntoTomlConfig(
  currentData: Record<string, unknown>,
  runtime: RuntimeConfig,
): Record<string, unknown> {
  const nextData = cloneTomlValue(currentData) as Record<string, unknown>;
  const defaultRuntime = DEFAULT_RUNTIME_CONFIG;
  const entries: Array<{ path: string[]; value: unknown; shouldWrite: boolean }> = [
    { path: ["model"], value: runtime.model, shouldWrite: runtime.model !== defaultRuntime.model },
    {
      path: ["model_reasoning_effort"],
      value: runtime.reasoningLevel,
      shouldWrite: runtime.reasoningLevel !== defaultRuntime.reasoningLevel,
    },
    {
      path: ["approval_policy"],
      value: runtime.policy.approvalPolicy,
      shouldWrite: runtime.policy.approvalPolicy !== defaultRuntime.policy.approvalPolicy,
    },
    {
      path: ["sandbox_mode"],
      value: runtime.policy.sandboxMode,
      shouldWrite: runtime.policy.sandboxMode !== defaultRuntime.policy.sandboxMode,
    },
    {
      path: ["sandbox_workspace_write", "network_access"],
      value: runtime.policy.networkAccess === "enabled",
      shouldWrite: runtime.policy.networkAccess !== defaultRuntime.policy.networkAccess,
    },
    {
      path: ["sandbox_workspace_write", "writable_roots"],
      value: runtime.policy.writableRoots,
      shouldWrite: runtime.policy.writableRoots.length > 0,
    },
    {
      path: ["service_tier"],
      value: runtime.policy.serviceTier,
      shouldWrite: runtime.policy.serviceTier !== defaultRuntime.policy.serviceTier,
    },
    {
      path: ["personality"],
      value: runtime.policy.personality,
      shouldWrite: runtime.policy.personality !== defaultRuntime.policy.personality,
    },
    {
      path: ["ubume", "backend"],
      value: runtime.provider,
      shouldWrite: runtime.provider !== defaultRuntime.provider,
    },
    {
      path: ["ubume", "mode"],
      value: runtime.mode,
      shouldWrite: runtime.mode !== defaultRuntime.mode,
    },
    {
      path: ["ubume", "plan_mode"],
      value: runtime.planMode,
      shouldWrite: runtime.planMode !== defaultRuntime.planMode,
    },
  ];

  for (const entry of entries) {
    if (!entry.shouldWrite) {
      continue;
    }

    if (getNestedValue(nextData, entry.path) !== undefined) {
      continue;
    }

    setNestedValue(nextData, entry.path, entry.value);
  }

  return nextData;
}

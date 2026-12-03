/**
 * Builds the exact Codex CLI exec argument vector from effective runtime configuration and
 * launch context.
 */

import { isAbsolute, resolve } from "node:path";
import type { ResolvedRuntimeConfig } from "../../config/runtimeConfig.js";
import { isSafeNativeSessionId } from "../externalSessions/types.js";
import type { ProviderChatRequest, ProviderImageAttachment } from "../providerRuntime/types.js";
import type { CodexCliCapabilities } from "./codexCapabilities.js";

export interface BuildCodexExecArgsOptions {
  runtime: ResolvedRuntimeConfig;
  cwd: string;
  structuredOutput?: boolean;
  imageAttachments?: readonly ProviderImageAttachment[];
  nativeSessionId?: string;
  runIntent?: ProviderChatRequest["runIntent"];
}

export type CodexLaunchStrategy = "direct-flags" | "config-overrides" | "full-auto" | "fail";

export type BuildCodexExecArgsResult =
  | { ok: true; args: string[]; strategy: Exclude<CodexLaunchStrategy, "fail"> }
  | { ok: false; error: string; strategy: "fail" };

const CONTROL_CHAR_PATTERN = /[\u0000-\u001f\u007f]/;
const SAFE_REASONING_PATTERN = /^[A-Za-z0-9_-]+$/;

function sanitizeWorkingDirectory(
  cwd: string,
): { ok: true; cwd: string } | { ok: false; error: string } {
  if (!cwd || CONTROL_CHAR_PATTERN.test(cwd)) {
    return { ok: false, error: "Invalid workspace directory path (contains control characters)." };
  }
  return { ok: true, cwd };
}

function safeImageArgPath(imagePath: string, cwd: string): string | null {
  if (!imagePath || CONTROL_CHAR_PATTERN.test(imagePath)) return null;
  return isAbsolute(imagePath) ? imagePath : resolve(cwd, imagePath);
}

function isFullAutoRuntime(runtime: ResolvedRuntimeConfig): boolean {
  return (
    runtime.policy.approvalPolicy === "never" && runtime.policy.sandboxMode === "danger-full-access"
  );
}

function buildCapabilitySummary(capabilities: CodexCliCapabilities): string {
  const supported: string[] = [];

  if (capabilities.askForApproval) supported.push("--ask-for-approval");
  if (capabilities.sandbox) supported.push("--sandbox");
  if (capabilities.config) supported.push("--config/-c");
  if (capabilities.fullAuto) supported.push("--full-auto");

  return supported.length > 0 ? supported.join(", ") : "none";
}

function buildRuntimeFailureMessage(
  runtime: ResolvedRuntimeConfig,
  capabilities: CodexCliCapabilities,
): string {
  return [
    "Installed Codex CLI cannot safely apply the requested runtime configuration.",
    `Requested approval policy: ${runtime.policy.approvalPolicy}.`,
    `Requested sandbox mode: ${runtime.policy.sandboxMode}.`,
    `Detected launch controls: ${buildCapabilitySummary(capabilities)}.`,
    "Update Codex or choose a runtime configuration that your installed CLI can represent.",
  ].join("\n");
}

function buildRuntimePolicyArgs(
  runtime: ResolvedRuntimeConfig,
  capabilities: CodexCliCapabilities,
): BuildCodexExecArgsResult {
  const args: string[] = [];
  const missingDirectApproval = !capabilities.askForApproval;
  const missingDirectSandbox = !capabilities.sandbox;
  const runtimePolicy = runtime.policy;

  if (!missingDirectApproval && !missingDirectSandbox) {
    args.push("--ask-for-approval", runtimePolicy.approvalPolicy);
    args.push("--sandbox", runtimePolicy.sandboxMode);
    return { ok: true, args, strategy: "direct-flags" };
  }

  if (isFullAutoRuntime(runtime) && capabilities.fullAuto) {
    args.push("--full-auto");
    return { ok: true, args, strategy: "full-auto" };
  }

  if (capabilities.config) {
    if (capabilities.askForApproval) {
      args.push("--ask-for-approval", runtimePolicy.approvalPolicy);
    } else {
      args.push("-c", `approval_policy=${runtimePolicy.approvalPolicy}`);
    }

    if (capabilities.sandbox) {
      args.push("--sandbox", runtimePolicy.sandboxMode);
    } else {
      args.push("-c", `sandbox_mode=${runtimePolicy.sandboxMode}`);
    }

    return { ok: true, args, strategy: "config-overrides" };
  }

  return {
    ok: false,
    strategy: "fail",
    error: buildRuntimeFailureMessage(runtime, capabilities),
  };
}

/**
 * Builds argv without spawning. Returns an error when detected CLI controls cannot represent the
 * requested reasoning, attachments or runtime policy.
 */
export function buildCodexExecArgs(
  options: BuildCodexExecArgsOptions,
  capabilities: CodexCliCapabilities,
): BuildCodexExecArgsResult {
  const runtime: ResolvedRuntimeConfig =
    options.runIntent === "plan"
      ? {
          ...options.runtime,
          mode: "suggest",
          policy: {
            ...options.runtime.policy,
            sandboxMode: "read-only",
            approvalPolicy: "untrusted",
          },
        }
      : options.runtime;
  const cwdResult = sanitizeWorkingDirectory(options.cwd);
  if (!cwdResult.ok) {
    return { ok: false, error: cwdResult.error, strategy: "fail" };
  }
  if (!runtime.model || runtime.model.startsWith("-") || CONTROL_CHAR_PATTERN.test(runtime.model)) {
    return { ok: false, error: "Invalid Codex model identifier.", strategy: "fail" };
  }
  if (!SAFE_REASONING_PATTERN.test(runtime.reasoningLevel)) {
    return { ok: false, error: "Invalid Codex reasoning effort.", strategy: "fail" };
  }
  const safeImages: string[] = [];
  for (const attachment of options.imageAttachments ?? []) {
    const safePath = safeImageArgPath(attachment.path, cwdResult.cwd);
    if (!safePath) {
      return { ok: false, error: "Invalid image attachment path.", strategy: "fail" };
    }
    safeImages.push(safePath);
  }
  if (options.nativeSessionId && !isSafeNativeSessionId(options.nativeSessionId))
    return { ok: false, error: "Invalid native session identifier.", strategy: "fail" };
  if (
    options.nativeSessionId &&
    capabilities.resume &&
    (!options.imageAttachments?.length || capabilities.resume.image)
  ) {
    const args = ["exec", "resume"];
    if (options.structuredOutput ?? true) args.push(capabilities.resume.jsonFlag);
    if (capabilities.resume.skipGit) args.push("--skip-git-repo-check");
    args.push("--model", runtime.model);
    const config = (key: string, value: unknown) =>
      args.push("--config", `${key}=${JSON.stringify(value)}`);
    config("approval_policy", runtime.policy.approvalPolicy);
    config("sandbox_mode", runtime.policy.sandboxMode);
    config("model_reasoning_effort", runtime.reasoningLevel);
    config("sandbox_workspace_write.writable_roots", runtime.policy.writableRoots);
    if (runtime.policy.networkAccess)
      config("sandbox_workspace_write.network_access", runtime.policy.networkAccess);
    if (runtime.policy.serviceTier !== "flex") config("service_tier", runtime.policy.serviceTier);
    if (runtime.policy.personality !== "none") config("personality", runtime.policy.personality);
    for (const imagePath of safeImages) args.push("--image", imagePath);
    args.push(options.nativeSessionId, "-");
    return { ok: true, args, strategy: "config-overrides" };
  }
  const args: string[] = ["exec"];

  if ((options.imageAttachments?.length ?? 0) > 0 && capabilities.image === false) {
    return {
      ok: false,
      strategy: "fail",
      error:
        "Installed Codex CLI does not support image attachments. Update Codex or remove the image from the prompt.",
    };
  }

  if (options.structuredOutput ?? true) {
    args.push("--experimental-json");
  }

  args.push("--skip-git-repo-check", "--cd", cwdResult.cwd, "--model", runtime.model);

  if (!capabilities.config) {
    return {
      ok: false,
      strategy: "fail",
      error: [
        `Installed Codex CLI cannot safely apply the selected reasoning level "${runtime.reasoningLevel}".`,
        `Detected launch controls: ${buildCapabilitySummary(capabilities)}.`,
        "This Codex version does not support --config / -c overrides.",
      ].join("\n"),
    };
  }

  args.push("--config", `model_reasoning_effort=${JSON.stringify(runtime.reasoningLevel)}`);

  const policyArgs = buildRuntimePolicyArgs(runtime, capabilities);
  if (!policyArgs.ok) {
    return policyArgs;
  }

  args.push(...policyArgs.args);

  for (const imagePath of safeImages) {
    args.push("--image", imagePath);
  }

  if (runtime.policy.networkAccess) {
    args.push(
      "--config",
      `sandbox_workspace_write.network_access=${JSON.stringify(runtime.policy.networkAccess)}`,
    );
  }

  if (runtime.policy.writableRoots.length > 0) {
    args.push(
      "--config",
      `sandbox_workspace_write.writable_roots=${JSON.stringify(runtime.policy.writableRoots)}`,
    );
  }

  if (runtime.policy.serviceTier !== "flex") {
    args.push("--config", `service_tier=${runtime.policy.serviceTier}`);
  }

  if (runtime.policy.personality !== "none") {
    args.push("--config", `personality=${runtime.policy.personality}`);
  }

  args.push("-");
  return { ok: true, args, strategy: policyArgs.strategy };
}

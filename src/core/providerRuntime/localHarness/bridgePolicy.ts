/**
 * Pure decisions for non-browser Harness tools using workspace guards and runtime policy. The
 * process owner performs scratch creation and interactive approval; this module has no
 * filesystem writes.
 */

import { browserDescription, isBrowserTool } from "../../../../bin/ubume-local-browser-tools.js";
import { isRecord } from "../../shared/values.js";
import { mentionsScratchDir } from "../../workspace/scratchDir.js";
import {
  getShellWorkspaceGuardMessage,
  isDangerousShellCommand,
} from "../../workspace/workspaceGuard.js";
import { canonicalJson, isOutsideWorkspace } from "../providerApprovalQueue.js";
import type { ProviderChatRequest } from "../types.js";
import { resolveHarnessSandboxMode } from "./config.js";

/** Treats malformed tool arguments as an empty record before policy inspection. */
export function normalizedArgs(value: unknown): Record<string, unknown> {
  return isRecord(value) ? value : {};
}

/**
 * Builds the tool description used in activity/approval displays, including browser
 * descriptions.
 */
export function commandFrom(tool: string, args: Record<string, unknown>): string {
  if (isBrowserTool(tool))
    return typeof args.description === "string" ? args.description : browserDescription(tool, args);
  if ((tool === "bash" || tool === "pwsh") && typeof args.command === "string") return args.command;
  if (typeof args.path === "string") return `${tool} ${args.path}`;
  if (typeof args.file_path === "string") return `${tool} ${args.file_path}`;
  return tool;
}

const POLICY_PATH_KEYS = [
  "path",
  "file_path",
  "old_path",
  "new_path",
  "cwd",
  "workdir",
  "directory",
  "target",
  "dest",
  "destination",
  "src",
  "source",
] as const;

const READ_ONLY_HARNESS_TOOLS = new Set([
  "read",
  "read_image",
  "glob",
  "grep",
  "get_goal",
  "job_output",
  "job_list",
  "list_subagent_models",
  "list_agents",
  "ask_user_question",
]);

/** Extracts explicit nonempty path fields recognized by the Harness policy bridge. */
export function pathsFrom(args: Record<string, unknown>): string[] {
  return POLICY_PATH_KEYS.map((key) => args[key]).filter(
    (value): value is string => typeof value === "string" && value.trim().length > 0,
  );
}

/** Identifies tools that are not on the verified read-only allowlist. */
export function isMutatingTool(tool: string): boolean {
  return !READ_ONLY_HARNESS_TOOLS.has(tool);
}

function isPathInsideAllowedWorkspaceRoots(
  candidatePath: string,
  workspaceRoot: string,
  writableRoots: readonly string[],
): boolean {
  if (!isOutsideWorkspace(candidatePath, workspaceRoot)) return true;
  return writableRoots.some((root) => !isOutsideWorkspace(candidatePath, root));
}

export interface ToolPolicyDecision {
  kind: "allow" | "deny" | "ask";
  reason?: string;
}

/** Pure tool-policy decision; scratch creation and approval UI remain with the process owner. */
export function decideToolPolicy(
  tool: string,
  args: Record<string, unknown>,
  request: ProviderChatRequest,
  approvals: ReadonlySet<string>,
): { decision: ToolPolicyDecision; ensureScratch: boolean } {
  const result = (decision: ToolPolicyDecision, ensureScratch = false) => ({
    decision,
    ensureScratch,
  });
  const paths = pathsFrom(args);
  for (const candidatePath of paths) {
    if (
      !isPathInsideAllowedWorkspaceRoots(
        candidatePath,
        request.workspaceRoot,
        request.runtime.policy.writableRoots,
      )
    )
      return result({
        kind: "deny",
        reason: `Path is outside the active workspace: ${candidatePath}`,
      });
  }
  if (!isMutatingTool(tool)) return result({ kind: "allow" });
  if (resolveHarnessSandboxMode(request) === "read-only")
    return result({ kind: "deny", reason: "Ubume's current runtime policy is read-only." });
  const command = typeof args.command === "string" ? args.command : "";
  if (command && isDangerousShellCommand(command))
    return result({ kind: "deny", reason: "Shell command blocked as dangerous." });
  if (command) {
    const guard = getShellWorkspaceGuardMessage(
      command,
      request.workspaceRoot,
      request.runtime.policy.writableRoots,
    );
    if (guard) return result({ kind: "deny", reason: guard });
  }
  const ensureScratch = [command, ...paths].some(mentionsScratchDir);
  const signature = `${tool}:${canonicalJson(args)}`;
  if (approvals.has(signature)) return result({ kind: "allow" }, ensureScratch);
  return result(
    request.runtime.policy.approvalPolicy !== "never"
      ? { kind: "ask", reason: `Allow ${commandFrom(tool, args)}?` }
      : { kind: "allow" },
    ensureScratch,
  );
}

import { lstatSync, readFileSync, realpathSync } from "fs";
import { join, sep } from "path";
import { errorMessage } from "../shared/values.js";

export interface ProjectInstructions {
  path: string;
  content: string;
}

export type ProjectInstructionsLoadResult =
  | { status: "loaded"; instructions: ProjectInstructions }
  | { status: "missing" }
  | { status: "error"; path: string; message: string };

const PROJECT_INSTRUCTION_CANDIDATES = ["AGENTS.md", join(".codex", "AGENTS.md")] as const;
const MAX_PROJECT_INSTRUCTIONS_BYTES = 256 * 1024;

function isInsideRoot(rootRealPath: string, candidateRealPath: string): boolean {
  return (
    candidateRealPath === rootRealPath ||
    candidateRealPath.startsWith(
      rootRealPath.endsWith(sep) ? rootRealPath : `${rootRealPath}${sep}`,
    )
  );
}

/**
 * Reads the first nonempty root AGENTS.md or .codex/AGENTS.md; distinguishes missing
 * instructions from a read error without throwing.
 */
export function loadProjectInstructions(workspaceRoot: string): ProjectInstructionsLoadResult {
  let firstError: Extract<ProjectInstructionsLoadResult, { status: "error" }> | null = null;
  let rootRealPath: string;
  try {
    rootRealPath = realpathSync(workspaceRoot);
  } catch (error) {
    return {
      status: "error",
      path: workspaceRoot,
      message: errorMessage(error),
    };
  }

  for (const relativePath of PROJECT_INSTRUCTION_CANDIDATES) {
    const candidatePath = join(workspaceRoot, relativePath);
    try {
      const segments = relativePath.split(/[\\/]/).filter(Boolean);
      let current = workspaceRoot;
      let missing = false;
      for (let i = 0; i < segments.length; i++) {
        current = join(current, segments[i]!);
        let st;
        try {
          st = lstatSync(current);
        } catch (error) {
          if ((error as NodeJS.ErrnoException).code === "ENOENT") {
            missing = true;
            break;
          }
          throw error;
        }
        if (st.isSymbolicLink()) {
          throw new Error("Project instruction path cannot be a symlink.");
        }
        const isLast = i === segments.length - 1;
        if (!isLast && !st.isDirectory()) {
          throw new Error("Project instruction parent path is not a directory.");
        }
        if (isLast) {
          if (!st.isFile()) {
            throw new Error("Project instruction path must be a regular file.");
          }
          if (st.size > MAX_PROJECT_INSTRUCTIONS_BYTES) {
            throw new Error(
              `Project instruction file exceeds maximum size (${MAX_PROJECT_INSTRUCTIONS_BYTES} bytes).`,
            );
          }
        }
      }
      if (missing) {
        continue;
      }

      const resolvedCandidate = realpathSync(candidatePath);
      if (!isInsideRoot(rootRealPath, resolvedCandidate)) {
        throw new Error("Project instruction path resolves outside the workspace.");
      }

      const content = readFileSync(resolvedCandidate, "utf8").trim();
      if (!content) {
        continue;
      }
      return {
        status: "loaded",
        instructions: {
          path: candidatePath,
          content,
        },
      };
    } catch (error) {
      firstError ??= {
        status: "error",
        path: candidatePath,
        message: errorMessage(error),
      };
    }
  }

  if (firstError) {
    return firstError;
  }

  return { status: "missing" };
}

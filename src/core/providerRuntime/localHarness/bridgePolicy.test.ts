import { expect, test } from "bun:test";
import { TEST_RUNTIME } from "../../../test/runtimeTestUtils.js";
import { canonicalJson } from "../providerApprovalQueue.js";
import type { ProviderChatRequest } from "../types.js";
import { decideToolPolicy } from "./bridgePolicy.js";

test("Local exact-action grants never authorize different content at the same path", () => {
  const request: ProviderChatRequest = {
    prompt: "test",
    workspaceRoot: process.cwd(),
    runtime: {
      ...TEST_RUNTIME,
      policy: {
        ...TEST_RUNTIME.policy,
        approvalPolicy: "on-request",
        sandboxMode: "workspace-write",
      },
    },
    route: { providerId: "local", modelId: "test", backendKind: "local-openai-compatible" },
  };
  const original = { path: "example.txt", content: "approved" };
  const approvals = new Set([`write:${canonicalJson(original)}`]);
  expect(decideToolPolicy("write", original, request, approvals).decision.kind).toBe("allow");
  expect(
    decideToolPolicy("write", { ...original, content: "different" }, request, approvals).decision
      .kind,
  ).toBe("ask");
});

test("Local policy is fail-closed: unlisted tools, untrusted policy, planMode, and out-of-workspace reads", () => {
  const baseRequest: ProviderChatRequest = {
    prompt: "test",
    workspaceRoot: process.cwd(),
    runtime: {
      ...TEST_RUNTIME,
      policy: {
        ...TEST_RUNTIME.policy,
        approvalPolicy: "untrusted",
        sandboxMode: "workspace-write",
      },
    },
    route: { providerId: "local", modelId: "test", backendKind: "local-openai-compatible" },
  };
  const empty = new Set<string>();

  // Approval policy "untrusted" must require interactive approval, not auto-allow
  expect(decideToolPolicy("write", { path: "a.txt" }, baseRequest, empty).decision.kind).toBe(
    "ask",
  );
  // Unlisted tools must be treated as mutating (fail closed)
  expect(decideToolPolicy("subagent", { prompt: "hi" }, baseRequest, empty).decision.kind).toBe(
    "ask",
  );
  expect(
    decideToolPolicy("web_fetch", { url: "https://example.com" }, baseRequest, empty).decision.kind,
  ).toBe("ask");
  // Read-only tools are allowed inside workspace, denied outside workspace
  expect(decideToolPolicy("read", { path: "package.json" }, baseRequest, empty).decision.kind).toBe(
    "allow",
  );
  expect(decideToolPolicy("read", { path: "/etc/passwd" }, baseRequest, empty).decision.kind).toBe(
    "deny",
  );
  // planMode: true must deny mutating tools even if sandboxMode is workspace-write
  const planRequest: ProviderChatRequest = {
    ...baseRequest,
    runtime: { ...baseRequest.runtime, planMode: true },
  };
  expect(decideToolPolicy("bash", { command: "echo hi" }, planRequest, empty).decision.kind).toBe(
    "deny",
  );
  expect(decideToolPolicy("subagent", { prompt: "hi" }, planRequest, empty).decision.kind).toBe(
    "deny",
  );
});

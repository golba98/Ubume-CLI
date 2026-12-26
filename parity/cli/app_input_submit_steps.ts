/**
 * Goldens for `app/input/submitSteps.ts`: which submissions bypass the slash-command parser
 * (`matchDirectCommand`), and what each one does to the composer and the workbench. The
 * context is a recorder. The codexa branches that need a conversation or a native model are
 * covered by the unit tests, not here.
 *
 * Run: bun parity/cli/app_input_submit_steps.ts
 */
import { isolate, load, runtimeInfo, writeGolden } from "../lib.ts";

isolate();
const steps = await load("src/app/input/submitSteps.ts");

const VALUES = [
  "/codexa", "/codexa ", "/codexa settings", "/codexa  unload ", "/codexa replay", "/codexa nope", "/codexafoo",
  "/perf", "/perf ", "/perf now", "/queue", "/transcript", "/diff", "/rewind", "/queue x", "/Queue",
  "/send-now", "/send-now ", "/resume abc", "/resume  abc  ", "/resume ", "/resume", "/resumeabc",
  "/model x", "hello", "", "!ls", "/", "? help", "/codexa\tsettings", "/resume 日本語 😀",
];

function run(value: string, provider: string | undefined) {
  const calls: unknown[][] = [];
  const rec = (name: string) => (...args: unknown[]) => {
    calls.push([name, ...args]);
    return Promise.resolve();
  };
  const ctx: Record<string, unknown> = {
    busy: false,
    activeRouteProvider: provider ? { id: provider } : undefined,
    activeConversationRef: { current: null },
    appendEvent: (type: string, title: string, content: string) => calls.push(["appendEvent", type, title, content]),
    dispatchSession: (action: { type: string; value?: string }) => calls.push(["dispatchSession", action.type, action.value]),
  };
  for (const name of ["resetComposer", "openWorkbench", "handleSendNow", "resumeConversation", "openSettingsPanel", "startPromptRun"]) {
    ctx[name] = rec(name);
  }
  const action = steps.matchDirectCommand(ctx, value, {});
  if (!action) return { matched: false, calls };
  const result = action();
  return { matched: true, calls, result };
}

const cases = [];
for (const value of VALUES) {
  for (const provider of [undefined, "openai", "codexa-native"]) {
    const { matched, calls } = run(value, provider);
    // Only the synchronous part of an action is recorded; `unload` waits for the native model.
    cases.push({ value, provider: provider ?? null, matched, calls });
  }
}
writeGolden("cli", "app_input_submit_steps.json", { runtime: runtimeInfo(), cases });

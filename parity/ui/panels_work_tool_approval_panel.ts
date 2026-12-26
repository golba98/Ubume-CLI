/**
 * Goldens for `ToolApprovalPanel.tsx` (and its input hook): the real component rendered by
 * the reference's Ink inside the layout contexts AppShell gives the `tool-approval` screen,
 * for every request kind and action menu, eight themes and the terminal sizes on both sides
 * of each layout boundary; plus key sequences with the frame and the selections after each.
 */
import { drive, h, hostile, panelContexts, SIZES, type Step, THEMES, themeFor, withContexts } from "./panel_lib.ts";
import { oracle, rng, runtimeInfo, writeGolden } from "../lib.ts";

const { ToolApprovalPanel } = await import(oracle("src/ui/panels/ToolApprovalPanel.tsx"));
const { toolApprovalRequestId } = await import(oracle("src/core/providers/toolApproval.ts"));

/**
 * A request without an id is given a random one on first use. Selections carrying that id
 * are recorded with the placeholder `(assigned)` so the golden stays the same run to run.
 */
function recordSelection(request: Record<string, unknown>, log: unknown[]) {
  const assigned = request.requestId ? null : toolApprovalRequestId(request);
  return (selection: { requestId: string; actionId: string | null }) =>
    log.push(assigned && selection.requestId === assigned ? { ...selection, requestId: "(assigned)" } : selection);
}

const random = rng(0x7a9);
const command = {
  requestId: "request-a",
  tool: "Bash",
  signature: "Bash:x",
  paths: [],
  provider: "Claude Code",
  kind: "command",
  description: "Recheck biome distribution after threshold change",
  command:
    "cp \"/home/k9-vortex/Development/1-JavaScript/23-Ubume Minecraft tester/2-Claude/src/worldgen.js\" /tmp/vox-test/src/ && cd /tmp/vox-test && node dist.mjs 2>&1 | sed -n '5,14p'",
  workspace: "/home/me/project",
  reason: "Command is not read-only",
};
const native = (count: number) =>
  Array.from({ length: count }, (_, i) => ({ id: `native-${100 + i}`, label: `Native choice ${i + 1}`, decision: i === count - 1 && count > 1 ? "deny" : "allow-once" }));

const REQUESTS: [string, Record<string, unknown>][] = [
  ["command", command],
  ["native-1", { ...command, actions: native(1) }],
  ["native-2", { ...command, actions: native(2) }],
  ["native-3", { ...command, actions: native(3) }],
  ["native-6", { ...command, actions: native(6) }],
  ["native-12", { ...command, actions: native(12) }],
  ["no-run-scope", { ...command, allowForRun: false }],
  ["outside-workspace", { ...command, kind: "file", tool: "Edit", command: undefined, paths: ["/etc/hosts", "/home/me/My Documents/雪/file name.txt"], outsideWorkspace: true }],
  ["empty-actions", { ...command, actions: [] }],
  ["duplicate-actions", { ...command, actions: [{ id: "duplicate", label: "One", decision: "allow-once" }, { id: "duplicate", label: "Two", decision: "deny" }] }],
  ["long-evidence", { ...command, command: "雪👩🏽‍💻é".repeat(200) + " FINAL_ARGUMENT", description: "description\nsecond line", workspace: undefined, reason: undefined }],
  ["long-label", { ...command, actions: [{ id: "long", decision: "allow-once", label: "Detailed native scope ".repeat(50) + "EXACT_SCOPE_END" }, { id: "no", decision: "deny", label: "Deny" }] }],
  ["local-tool", { tool: "write_file", signature: "write_file:{}", paths: ["src/a b.ts"], details: '{"path":"src/a b.ts","content":"x"}', restriction: "Writes are limited to the workspace." }],
  ["run-shell", { tool: "run_shell", signature: "run_shell:ls", paths: [], command: "ls -la\tC:\\Program Files\r\n\x1b[31mred\x1b[0m", provider: "gemini ß" }],
  ["hostile", { ...command, provider: hostile(random, 3), description: hostile(random, 6), command: hostile(random, 8), details: hostile(random, 4), workspace: "/tmp/日本 語", restriction: hostile(random, 2) }],
  ["invalid", { tool: " ", signature: "", paths: [], provider: "" }],
];

const cases: unknown[] = [];
let index = 0;
function element(theme: string, request: Record<string, unknown>, cols: number, rows: number, withContext: boolean, log: unknown[]) {
  const contexts = withContext ? panelContexts(cols, rows, "tool-approval", true) : null;
  const panel = h(ToolApprovalPanel, { focusId: "tool-approval", request, onSelect: recordSelection(request, log) });
  return { contexts, columns: contexts?.contentWidth ?? cols, element: withContexts(theme, contexts, panel) };
}

async function record(name: string, request: Record<string, unknown>, theme: string, cols: number, rows: number, withContext: boolean, steps: (log: unknown[]) => Step[]) {
  const log: unknown[] = [];
  const built = element(theme, request, cols, rows, withContext, log);
  const result = await drive(built.element, built.columns, rows, steps(log), log);
  cases.push({ name, theme, cols, rows, columns: built.columns, activePanelLayout: built.contexts?.activePanelLayout ?? null, request, ...result });
  index++;
}

const none = () => [];
const ESC = "\x1b";
const navigation = (): Step[] => [
  { write: "j" }, { write: "\x1b[B" }, { write: "j" }, { write: "k" }, { write: "\x1b[A" }, { write: "\t" },
  { write: "\x1b[6~" }, { write: "\x1b[6~" }, { write: "\x1b[F" }, { write: "\x1b[5~" }, { write: "\x1b[H" },
  { write: "\x1b[B\x1b[B" }, { write: "jj" }, { write: "9" }, { write: "\x0a" }, { write: "\r" }, { write: "\r" }, { write: "1" },
];

for (const [name, request] of REQUESTS) {
  for (const [cols, rows] of SIZES) {
    await record(name, request, themeFor(index), cols, rows, true, none);
  }
}
for (const theme of THEMES) await record("command", command, theme, 100, 22, true, none);
for (const [name, request] of REQUESTS) {
  await record(name, request, themeFor(index), 60, 16, true, navigation);
  await record(name, request, themeFor(index), 100, 22, false, navigation);
}
for (const digit of ["1", "2", "3", "4"]) await record(`digit-${digit}`, command, "mono", 80, 24, true, () => [{ write: digit }, { write: "\r" }]);
await record("escape", command, "mono", 80, 24, true, () => [{ write: ESC, wait: 60 }, { write: "\r" }]);
await record("return-burst", command, "mono", 100, 22, true, () => [{ write: "\r\r" }]);
await record("ctrl-meta", command, "mono", 100, 22, true, () => [{ write: "\x1b1" }, { write: "\x02" }, { write: "\x1b[1;5B" }, { write: "\r" }]);

// Resizing keeps the selection and never answers; a new request starts over.
{
  const log: unknown[] = [];
  const first = element("mono", command, 100, 22, true, log);
  const resize = (request: Record<string, unknown>, cols: number, rows: number) => {
    const built = element("mono", request, cols, rows, true, log);
    return { element: built.element, columns: built.columns, rows, props: { request, cols, rows, columns: built.columns, activePanelLayout: built.contexts?.activePanelLayout } };
  };
  const steps: Step[] = [
    { write: "j" },
    { rerender: resize(command, 60, 16) },
    { rerender: resize(command, 160, 40) },
    { rerender: resize(command, 80, 24) },
    { rerender: resize(command, 100, 22) },
    { rerender: resize({ ...command, requestId: "request-b" }, 100, 22) },
    { write: "j" },
    { rerender: resize(command, 100, 22) },
    { write: ESC, wait: 60 },
  ];
  const result = await drive(first.element, first.columns, 22, steps, log);
  cases.push({ name: "resize", theme: "mono", cols: 100, rows: 22, columns: first.columns, activePanelLayout: first.contexts?.activePanelLayout, request: command, ...result });
}

// The panel boxes AppShell gives the prompt at the sizes the colocated tests use.
const testLayouts = [[60, 16], [80, 24], [100, 22], [120, 30], [160, 40]].map(([cols, rows]) => {
  const contexts = panelContexts(cols!, rows!, "tool-approval", true);
  return { cols, rows, columns: contexts.contentWidth, activePanelLayout: contexts.activePanelLayout };
});

writeGolden("ui", "panels_work_tool_approval_panel.json", { runtime: runtimeInfo(), testLayouts, cases });

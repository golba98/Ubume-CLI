/**
 * Goldens for `toolApprovalLayout.ts`: the visible-escape rewrite, the lossless wrap and the
 * evidence rows of generated approval requests, at every width from 1 to 160.
 */
import { hostile } from "./panel_lib.ts";
import { int, oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const layout = await import(oracle("src/ui/panels/toolApprovalLayout.ts"));

const random = rng(0x7a11);
const chance = (p: number) => random() < p;
const maybe = <T>(p: number, make: () => T): T | undefined => (chance(p) ? make() : undefined);

const COMMAND =
  "cp \"/home/k9-vortex/Development/1-JavaScript/23-Ubume Minecraft tester/2-Claude/src/worldgen.js\" /tmp/vox-test/src/ && cd /tmp/vox-test && node dist.mjs 2>&1 | sed -n '5,14p'";

function request(): Record<string, unknown> {
  const r: Record<string, unknown> = {
    tool: pick(random, ["Bash", "Edit", "run_shell", "write_file", "mcp__server__tool", "雪 tool"]),
    signature: "sig",
    paths: Array.from({ length: pick(random, [0, 0, 1, 2, 3]) }, () =>
      pick(random, ["/home/me/project/a b.ts", "C:\\Users\\me\\プロジェクト\\x.rs", hostile(random, 2)]),
    ),
  };
  const set = (key: string, value: unknown) => {
    if (value !== undefined) r[key] = value;
  };
  set("provider", maybe(0.7, () => pick(random, ["Claude Code", "Gemini", "", "Local · LM Studio", hostile(random, 2)])));
  set("kind", maybe(0.8, () => pick(random, ["command", "file", "tool"])));
  set("description", maybe(0.7, () => pick(random, ["", "Recheck biome distribution", "description\nsecond line", hostile(random)])));
  set("command", maybe(0.6, () => pick(random, [COMMAND, "", "ls", hostile(random, 6), "雪👩🏽‍💻é".repeat(int(random, 1, 60)) + " FINAL"])));
  set("details", maybe(0.4, () => pick(random, ["{}", "", '{"file_path":"/tmp/a b"}', hostile(random)])));
  set("workspace", maybe(0.5, () => pick(random, ["/home/me/project", "", "/tmp/日本 語"])));
  set("reason", maybe(0.4, () => pick(random, ["Command is not read-only", "", hostile(random, 2)])));
  set("outsideWorkspace", maybe(0.3, () => chance(0.5)));
  set("restriction", maybe(0.3, () => pick(random, ["Network access is blocked.", "", hostile(random, 2)])));
  return r;
}

const texts: string[] = [
  "", "a\n\nb", "\x1b[31mCOMMAND\t\r\x1b[0m", COMMAND, "雪👩🏽‍💻é".repeat(30),
  'cp "雪👩🏽‍💻é long  quoted path" && ' + "x".repeat(200) + " | sed -n '5,14p'",
];
for (let i = 0; i < 120; i++) texts.push(hostile(random, 8));

const wraps = texts.map((text) => {
  const widths = [1, 2, 3, 4, 10, 54, 76, 96, ...Array.from({ length: 10 }, () => int(random, 1, 160))];
  return {
    text,
    visible: layout.visibleApprovalText(text),
    wraps: widths.map((width) => ({ width, rows: layout.wrapApprovalText(text, width) })),
  };
});

const requests = Array.from({ length: 160 }, () => request());
const evidence = requests.map((req, index) => {
  const widths =
    index < 12
      ? Array.from({ length: 160 }, (_, w) => w + 1)
      : [1, 2, 20, 40, 60, 95, 156, ...Array.from({ length: 8 }, () => int(random, 1, 160))];
  return { request: req, rows: widths.map((width) => ({ width, rows: layout.approvalEvidenceRows(req, width) })) };
});

// Hardening cases (BiDi and zero-width characters shown as escapes), drawn without the seeded
// generator so the seeded cases above do not shift. The reference's control-character note
// relies on a shared global regex, so each request is checked once at one width: the first check
// is the one that is not affected by earlier ones.
const HARD_TEXTS = [
  "cat \u202Etxt.exe\u200B", "\u061c\u200b\u200c\u200e\u200f", "\u202a\u202b\u202c\u202d\u202e", "\u2060\u2061\u2064\u2065\u2066\u2067\u2068\u2069",
  "\ufeffbom", "a\u200db", "a\u202fb\u00a0c\u206ad", "\u0080\u009f\u00a0", "tab\there\u2028line", "雪\u200b👩🏽‍💻\u202e",
];
const hardWraps = HARD_TEXTS.map((text) => ({
  text,
  visible: layout.visibleApprovalText(text),
  wraps: [1, 2, 5, 20, 76].map((width) => ({ width, rows: layout.wrapApprovalText(text, width) })),
}));
const hardEvidence = HARD_TEXTS.concat(["ls -la", "", "a\u2065b"]).map((command) => {
  const req = { tool: "Bash", signature: "s", paths: [], kind: "command", command };
  return { request: req, rows: [{ width: 60, rows: layout.approvalEvidenceRows(req, 60) }] };
});

writeGolden("ui", "panels_work_tool_approval_layout.json", { runtime: runtimeInfo(), wraps, evidence, hardWraps, hardEvidence });

/**
 * Goldens for `session/transcriptExport.ts`: `buildTranscriptExport` over generated timelines
 * (replies repeated, missing and orphaned, turns out of time order, repeated turn ids, composer
 * chips with invisible ids, wide and combining text), and the notice the copy hook appends for
 * every clipboard outcome. The hook is run through React's server renderer with the clipboard
 * module replaced, so nothing is ever copied.
 */
import { mock } from "bun:test";
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";
import { text } from "./session_model_corpus.ts";

isolate();
const random = rng(2026_12_17_05);
const { createElement } = await import(oracle("node_modules/react/index.js"));
const { renderToStaticMarkup } = await import(oracle("node_modules/react-dom/server.node.js"));

let nextResult: unknown = { ok: true, method: "pbcopy" };
const copied: string[] = [];
mock.module(oracle("src/core/shared/clipboard.ts"), () => ({
  copyToClipboard: async (value: string) => {
    copied.push(value);
    return nextResult;
  },
}));
const exporter = await import(oracle("src/session/transcriptExport.ts"));

const CHIPS = [
  "[Pasted Content 22,704 chars]⁣︁︇︉︀⁣",
  "[Image #1]⁣︀⁣",
  "⁣⁣",
  "⁣︅",
  "a⁣︊⁣b",
  "⁣︀︁",
];
const REPLIES = ["", "  ", "Résumé 👩🏽‍💻\n  é and \u{10eeee}̅̅\n\tdone", "漢字 テスト", "\u001b[31mred\u001b[0m", "line\r\nbreak\r\n"];

function prompt(): string {
  const parts = [text(random)];
  if (random() < 0.4) parts.push(pick(random, CHIPS));
  if (random() < 0.3) parts.push(text(random));
  return parts.join(pick(random, ["", " ", "\n"]));
}

const builds: unknown[] = [];
for (let index = 0; index < 500; index += 1) {
  const events: Record<string, unknown>[] = [];
  let id = 0;
  let turn = int(random, 0, 5);
  for (let position = 0, count = int(random, 0, 8); position < count; position += 1) {
    const roll = random();
    const createdAt = random() < 0.2 ? pick(random, [0, -1, 1.5, 5, 5]) : int(random, 0, 1000);
    if (roll < 0.35) {
      turn += random() < 0.2 ? 0 : 1;
      events.push({ id: (id += 1), type: "user", createdAt, prompt: prompt(), turnId: turn });
    } else if (roll < 0.7) {
      const content = random() < 0.5 ? pick(random, REPLIES) : `${text(random)}${random() < 0.3 ? pick(random, CHIPS) : ""}`;
      events.push({ id: (id += 1), type: "assistant", createdAt, content, contentChunks: [], turnId: random() < 0.15 ? int(random, 0, 5) : turn });
    } else if (roll < 0.85) {
      events.push({ id: (id += 1), type: pick(random, ["system", "error"]), createdAt, title: text(random), content: text(random) });
    } else {
      events.push({ id: (id += 1), type: "shell", createdAt, command: "ls", lines: [], stderrLines: [], status: "completed", exitCode: 0, durationMs: 1 });
    }
  }
  builds.push({ events, out: exporter.buildTranscriptExport(events) });
}

const OUTCOMES: unknown[] = [
  { ok: true, method: "pbcopy" },
  { ok: true, method: "wl-copy" },
  { ok: true, method: "xclip" },
  { ok: true, method: "xsel" },
  { ok: true, method: "clip" },
  { ok: true, method: "osc52" },
  { ok: false, reason: "pbcopy failed" },
  { ok: false, reason: "no Wayland or X11 display; no terminal attached for OSC 52" },
  { ok: false, reason: "" },
];
const notices: unknown[] = [];
for (const outcome of OUTCOMES) {
  for (const turns of [1, 2, 3, 11]) {
    const events: Record<string, unknown>[] = [];
    for (let turn = 1; turn <= turns; turn += 1) {
      events.push({ id: turn * 2, type: "user", createdAt: turn, prompt: `prompt ${turn}`, turnId: turn });
      events.push({ id: turn * 2 + 1, type: "assistant", createdAt: turn, content: `reply ${turn}`, contentChunks: [], turnId: turn });
    }
    nextResult = outcome;
    copied.length = 0;
    const appended: unknown[] = [];
    let handleCopy: (() => Promise<void>) | undefined;
    function Probe() {
      handleCopy = exporter.useTranscriptExport(events, (type: string, title: string, content: string) => appended.push({ type, title, content })).handleCopy;
      return null;
    }
    renderToStaticMarkup(createElement(Probe));
    await handleCopy!();
    notices.push({ turns, outcome, copied: copied.length ? copied[0] : null, appended });
  }
}
// Nothing to copy: the hook stays quiet.
{
  let handleCopy: (() => Promise<void>) | undefined;
  const appended: unknown[] = [];
  copied.length = 0;
  function Quiet() {
    handleCopy = exporter.useTranscriptExport([], (type: string, title: string, content: string) => appended.push({ type, title, content })).handleCopy;
    return null;
  }
  renderToStaticMarkup(createElement(Quiet));
  await handleCopy!();
  notices.push({ turns: 0, outcome: null, copied: copied.length ? copied[0] : null, appended });
}

writeGolden("core", "session_catalog_export.json", { builds, notices });

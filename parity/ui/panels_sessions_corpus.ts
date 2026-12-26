/**
 * Session corpora shared by the resume picker and viewer scripts: saved conversations,
 * native sessions, and the catalogs built from them with the reference's own
 * `conversationSummary` and `mergeSessionSummaries`.
 */
import { hostile } from "./panel_lib.ts";
import { at, DAY, HOUR, MINUTE } from "./panels_sessions_lib.ts";
import { oracle } from "../lib.ts";

// biome-ignore lint/suspicious/noExplicitAny: reference modules are untyped here.
type Any = any;

const catalog: Any = await import(oracle("src/session/sessionCatalog.ts"));

export interface Catalog { sessions: Any[]; errors: string[] }

let counter = 0;
/** A saved conversation entry; `over` overrides any field. */
export function conv(over: Record<string, unknown> = {}): Any {
  counter++;
  return {
    version: 1, id: `chat_${counter}`, title: `Conversation ${counter}`,
    createdAt: at(-3 * DAY), updatedAt: at(-2 * HOUR), providerId: "openai", modelId: "gpt-5.5",
    backendKind: null, messageCount: 4 + counter, ...over,
  };
}

// The reference seeds its chip ids from the clock; a fixed counter keeps the corpus the same on
// every run. The id is encoded as the reference does (each digit as a variation selector).
let chipId = 1_000_000;
const chip = (label: string) => {
  const id = String(chipId++).split("").map((digit) => String.fromCharCode(0xfe00 + Number(digit))).join("");
  return `${label}\u2063${id}\u2063`;
};

/** Conversations covering every provider, backend, import source and date shape. */
export function conversations(random: () => number): Any[] {
  return [
    conv({ title: "Fix provider picker", lastActivityAt: at(-5 * HOUR), workspaceRoot: "/work/app", storageWorkspaceKey: "aaaaaaaaaaaaaaaa" }),
    conv({ title: "Refactor the session catalog", providerId: "anthropic", modelId: "claude-opus-5-5", updatedAt: at(-20 * HOUR), importedFrom: { source: "google", sessionId: "g1" } }),
    conv({ title: "Old import", providerId: "anthropic", modelId: "sonnet", updatedAt: at(-3 * DAY), importedFrom: { source: "antigravity", sessionId: "g2" } }),
    conv({ title: "Weird import", providerId: "anthropic", modelId: "sonnet", updatedAt: at(-9 * DAY), importedFrom: { source: "mystery", sessionId: "g3" } }),
    conv({ title: "Antigravity chat", providerId: "antigravity", modelId: "gemini-3", updatedAt: at(-30 * MINUTE) }),
    conv({ title: "Mistral chat", providerId: "mistral", modelId: "devstral", updatedAt: at(-40 * DAY) }),
    conv({ title: "LM Studio chat", providerId: "local", modelId: "qwen3-coder", localBackend: "lm-studio", backendKind: "local-openai-compatible", updatedAt: at(-1 * HOUR) }),
    conv({ title: "Unsloth chat", providerId: "local", modelId: "qwen3-coder", localBackend: "unsloth", backendKind: "local-openai-compatible", updatedAt: at(-26 * HOUR) }),
    conv({ title: "Other local model", providerId: "local", modelId: "llama-4", localBackend: "unsloth", updatedAt: at(-50 * HOUR) }),
    conv({ title: "No provider recorded", providerId: undefined, updatedAt: "not a date" }),
    conv({ title: `${chip("[Pasted Content 22,703 chars]")} · café ❤️`, updatedAt: at(-4 * DAY), providerId: "local", modelId: "Ornith-1.5-35B-A3B-Q4_K_M" }),
    conv({ title: `${chip("[Image: photo.png]")} look at this`, updatedAt: at(-2 * DAY) }),
    conv({ title: "雪の日本語タイトル 😀 wide title that is much too long to fit anywhere on one line at all", updatedAt: at(-6 * DAY) }),
    conv({ title: hostile(random, 4), updatedAt: at(-7 * DAY), modelId: hostile(random, 2) }),
    conv({ title: "x".repeat(300), updatedAt: at(-8 * DAY) }),
    conv({ title: "Midnight edge", updatedAt: "2026-09-29T23:59:59.000Z" }),
    conv({ title: "Date only", updatedAt: "2026-09-30" }),
  ];
}

const KEY = "aaaaaaaaaaaaaaaa";
/** The catalog entry of a conversation in workspace `root`. */
export function summary(entry: Any, root: string | null = "/work/app", key = KEY): Any {
  return catalog.conversationSummary(entry, root, key);
}

export function nativeSessions(random: () => number): Any[] {
  return [
    { source: "claude", id: "here-1", title: "Fix flaky test", cwd: "/work/app", updatedAt: at(-1 * HOUR), model: "claude-opus-5-5" },
    { source: "claude", id: "far-2", title: "Movie app subtitles", cwd: "/work/movies", updatedAt: at(-2 * HOUR) },
    { source: "codex", id: "cx-1", title: "Port the parser", cwd: "/work/app", updatedAt: at(-27 * HOUR), model: "gpt-5.5-codex" },
    { source: "codex", id: "cx-2", title: "Folder with trailing slash", cwd: "/work/some/where/", updatedAt: at(-5 * DAY) },
    { source: "google", id: "gg-1", title: "Gemini session", cwd: "/work/app", updatedAt: at(-3 * HOUR), model: "gemini-3-pro" },
    { source: "antigravity", id: "ag-1", title: "Antigravity session", cwd: "/work/app", updatedAt: at(-6 * HOUR) },
    { source: "vibe", id: "vb-1", title: "Vibe session", cwd: "/work/app", updatedAt: at(-70 * DAY), model: "devstral-2" },
    { source: "vibe", id: "vb-2", title: "No folder", cwd: null, updatedAt: at(-1 * DAY) },
    { source: "claude", id: "cl-3", title: hostile(random, 3), cwd: "/work/ホーム/アプリ", updatedAt: at(-4 * HOUR), model: "claude-haiku" },
    { source: "claude", id: "cl-4", title: "Bad time", cwd: "/work/app", updatedAt: "not a date" },
  ];
}

/** The conversations, native sessions and the catalogs built from them, by name. */
export function corpus(random: () => number) {
  const convs = conversations(random);
  const natives = nativeSessions(random);
  return { convs, natives, catalogs: catalogsOf(random, convs, natives) };
}

/** Catalogs by name, built the way the reference builds them. */
function catalogsOf(random: () => number, convs: Any[], natives: Any[]): Record<string, Catalog> {
  const here = convs.slice(0, 9).map((entry) => summary(entry));
  const elsewhere = convs.slice(9).map((entry, i) => summary(entry, i % 2 ? "/work/movies" : null, i % 2 ? "bbbbbbbbbbbbbbbb" : "cccccccccccccccc"));
  const merge = (list: Any[], native: Any[]) => catalog.mergeSessionSummaries(list, native);
  const many = Array.from({ length: 70 }, (_, i) =>
    i % 3 === 0
      ? summary(conv({ title: `Saved chat ${i} ${"word ".repeat(i % 9)}`, updatedAt: at(-i * HOUR), providerId: ["openai", "anthropic", "local", "google", "mistral"][i % 5] }))
      : null).filter(Boolean);
  const manyNative = Array.from({ length: 50 }, (_, i) => ({ source: ["claude", "codex", "google", "vibe"][i % 4], id: `n${i}`, title: `Native ${i}`, cwd: `/work/p${i % 7}`, updatedAt: at(-i * 2 * HOUR - 5), model: i % 2 ? `model-${i % 5}` : undefined }));
  const localOnly = [
    conv({ title: "LM chat", localBackend: "lm-studio", modelId: "shared-model", providerId: "local", updatedAt: at(-1 * HOUR) }),
    conv({ title: "Unsloth chat", localBackend: "unsloth", modelId: "shared-model", providerId: "local", updatedAt: at(-2 * HOUR) }),
    conv({ title: "Other model", localBackend: "unsloth", modelId: "other", providerId: "local", updatedAt: at(-3 * HOUR) }),
    conv({ title: "Zeta model", localBackend: "lm-studio", modelId: "zeta", providerId: "local", updatedAt: at(-4 * HOUR) }),
    conv({ title: "Alpha model", localBackend: "lm-studio", modelId: "Alpha", providerId: "local", updatedAt: at(-5 * HOUR) }),
  ].map((entry) => summary(entry));
  const codexa = [
    conv({ title: "Native engine chat", providerId: "codexa-native", modelId: "tiny", updatedAt: at(-1 * HOUR) }),
    conv({ title: "CuPy chat", providerId: "codexa-cupy", modelId: "tiny", updatedAt: at(-2 * HOUR) }),
    conv({ title: "Plain chat", updatedAt: at(-3 * HOUR) }),
  ].map((entry) => summary(entry));
  return {
    mixed: { sessions: merge(here, natives.filter((n) => n.cwd === "/work/app" || n.cwd === null)), errors: [] },
    "mixed-all": { sessions: merge([...here, ...elsewhere], natives), errors: [] },
    warn: { sessions: merge(here.slice(0, 3), natives.slice(0, 3)), errors: ["vibe: store locked", "second error"] },
    "warn-empty-text": { sessions: [], errors: ["vibe: store locked"] },
    empty: { sessions: [], errors: [] },
    long: { sessions: merge(many, manyNative), errors: [] },
    local: { sessions: localOnly, errors: [] },
    codexa: { sessions: codexa, errors: [] },
    "natives-only": { sessions: merge([], natives), errors: [] },
  };
}


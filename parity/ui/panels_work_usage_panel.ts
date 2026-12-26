/**
 * Goldens for `UsagePanel.tsx`: the real component rendered by the reference's Ink inside the
 * layout contexts AppShell gives it, for every usage view state, eight themes and the
 * terminal sizes on both sides of each layout boundary; plus key sequences with the frame
 * and the callbacks after each key.
 */
import { drive, h, hostile, panelContexts, SIZES, type Step, THEMES, themeFor, withContexts } from "./panel_lib.ts";
import { oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const { UsagePanel } = await import(oracle("src/ui/panels/UsagePanel.tsx"));

const random = rng(0x0a5e);
const NOW = Date.parse("2026-10-09T12:00:00Z");
const HOUR = 3_600_000;
const DAY = 86_400_000;
const ZONES: [string, number][] = [["UTC", 0], ["Asia/Kolkata", 330], ["America/Phoenix", -420]];

const claudeLimits = [
  { id: "five", label: "Session limit (5-hour)", unit: "percent", usedPercent: 62, remainingPercent: 38, resetsAt: NOW + 2 * HOUR + 15 * 60_000, state: "ok" },
  { id: "week", label: "Weekly limit (all models)", unit: "percent", usedPercent: 35, remainingPercent: 65, resetsAt: NOW + 2 * DAY, state: "ok" },
];

function snapshot(overrides: Record<string, unknown> = {}) {
  return {
    providerId: "anthropic",
    providerLabel: "Claude Code",
    scopeKey: "claude",
    account: { label: "dev@example.com", plan: "Pro", authMethod: "claude.ai" },
    billingMode: "subscription",
    status: "available",
    retrievedAt: NOW - 1000,
    freshness: "live",
    source: "Claude Code SDK control request get_usage (experimental)",
    limits: claudeLimits,
    facts: [{ id: "extra", label: "Extra usage", value: "Off", tone: "muted" }],
    links: [{ label: "Usage", url: "https://claude.ai/settings/usage" }],
    ...overrides,
  };
}

function view(overrides: Record<string, unknown> = {}) {
  return { scopeKey: "claude", snapshot: snapshot(), origin: "live", inFlight: false, nextRefreshAt: 0, ...overrides };
}

const groups = ["Gemini Models", "Claude and GPT models", "Image models", "Agent models"];
const VIEWS: [string, Record<string, unknown>, number][] = [
  ["claude", view(), 0],
  ["claude-cooldown-cached", view({ origin: "cached" }), NOW + 12_000],
  ["claude-long-cooldown", view(), NOW + 5 * 60_000],
  ["refreshing", view({ inFlight: true }), 0],
  ["loading", view({ snapshot: null, origin: null, inFlight: true }), 0],
  ["empty", view({ snapshot: null, origin: null }), 0],
  ["stale-error", view({ origin: "stale", lastError: "HTTP 429 Too Many Requests from the usage endpoint" }), NOW + 9_000],
  ["codex", view({ snapshot: snapshot({ providerId: "openai", providerLabel: "Codex", account: { label: "me@example.com", plan: "Plus" }, source: "codex app-server", limits: [
    { id: "p", label: "5h limit", unit: "percent", usedPercent: 91, resetsAt: NOW + 3 * HOUR },
    { id: "s", label: "Weekly limit", unit: "percent", usedPercent: 100, state: "exhausted", resetsAt: NOW + 4 * DAY },
  ], facts: [{ id: "c", label: "Credits", value: "$4.20", tone: "warning" }], links: undefined }) }), 0],
  ["google-groups", view({ snapshot: snapshot({ providerId: "google", providerLabel: "Google (Antigravity)", account: { authMethod: "Antigravity CLI sign-in" },
    description: "Within each group, models share a weekly limit and a 5-hour limit. Quota is consumed proportionally to the cost of the tokens.",
    limits: groups.flatMap((group, index) => [
      { id: `${index}w`, label: "Weekly Limit", group, unit: "percent", usedPercent: 10.8 * (index + 1), resetsAt: NOW + 6 * DAY + HOUR },
      { id: `${index}h`, label: "Five Hour Limit", group, unit: "percent", usedPercent: index === 1 ? 100 : 0, state: index === 1 ? "exhausted" : "ok", resetsAt: NOW + 2 * HOUR + 15 * 60_000 },
    ]).concat([{ id: "n", label: "Weekly Limit", group: "Claude and GPT models", unit: "percent", note: "Quota unavailable." } as never]),
    facts: [{ id: "credits", label: "G1 credits remaining", value: "0" }] }) }), 0],
  ["local", view({ snapshot: snapshot({ providerLabel: "Local · LM Studio", billingMode: "local", freshness: "observed", account: undefined,
    limits: [{ id: "ctx", label: "Context window (last request)", unit: "tokens", used: 8192, total: 32768, usedPercent: 25 }],
    facts: [{ id: "q", label: "Account quota", value: "N/A — local inference", tone: "muted" }], links: undefined }) }), 0],
  ["unsupported", view({ snapshot: snapshot({ providerLabel: "Mistral Vibe", billingMode: "unknown", status: "unsupported", limits: [], account: undefined,
    facts: [{ id: "f", label: "Vibe subscription budget", value: "Unavailable" }], message: "Mistral Vibe does not expose subscription usage." }) }), 0],
  ["auth-required", view({ snapshot: snapshot({ status: "authentication_required", limits: [], facts: [], message: "Run claude login, then press R." }) }), 0],
  ["unavailable", view({ snapshot: snapshot({ status: "temporarily_unavailable", limits: [], message: "The usage endpoint did not answer in time." }), origin: "stale", lastError: "timeout" }), 0],
  ["partial", view({ snapshot: snapshot({ status: "partial", message: "Weekly limits are hidden for team accounts." }) }), 0],
  ["wide-text", view({ snapshot: snapshot({ providerLabel: "雪 Provider 👩🏽‍💻 with a very long name that will not fit anywhere at all",
    account: { label: "日本語のアカウント@example.com", plan: "プロ" },
    limits: [{ id: "a", label: "週間の上限 😀 (all models, a much longer label)", unit: "percent", usedPercent: 47.5, resetsAt: NOW + 30 * DAY }],
    facts: [{ id: "x", label: "Path", value: "/home/me/My Projects/雪/a very long path with spaces/that keeps going/file.txt" }],
    message: hostile(random, 6) }) }), 0],
];

const cases: unknown[] = [];
let index = 0;
async function record(name: string, v: Record<string, unknown>, refreshAvailableAt: number, theme: string, cols: number, rows: number, withContext: boolean, steps: Step[]) {
  const [zone, offset] = pick(random, ZONES);
  const contexts = withContext ? panelContexts(cols, rows, "usage-panel", false) : null;
  const columns = contexts?.contentWidth ?? cols;
  const log: unknown[] = [];
  const element = withContexts(theme, contexts,
    h(UsagePanel, {
      focusId: "usage-panel", view: v, refreshAvailableAt, now: () => NOW, timeZone: zone,
      onRefresh: () => log.push("refresh"), onClose: () => log.push("close"),
    }));
  const result = await drive(element, columns, rows, steps, log);
  cases.push({ name, theme, cols, rows, columns, panelLayout: contexts?.panelLayout ?? null, view: v, refreshAvailableAt, now: NOW, zone, offset, ...result });
  index++;
}

const DOWN = "\x1b[B", UP = "\x1b[A", PGDN = "\x1b[6~", PGUP = "\x1b[5~";
const scrollSteps: Step[] = [
  { write: DOWN }, { write: DOWN }, { write: "j" }, { write: PGDN }, { write: PGDN }, { write: DOWN.repeat(3) },
  { write: UP }, { write: "k" }, { write: PGUP }, { write: "r" }, { write: "R" }, { write: "x" }, { write: "q" },
  { write: "\x1b", wait: 60 }, { write: "j" },
];

for (const [name, v, refresh] of VIEWS) {
  for (const [cols, rows] of SIZES) {
    await record(name, v, refresh, themeFor(index), cols, rows, true, (cols === 60 && rows === 20) || (cols === 40 && rows === 12) || (cols === 100 && rows === 22) ? scrollSteps : []);
  }
}
for (const theme of THEMES) await record("claude", VIEWS[0]![1], 0, theme, 100, 22, true, []);
// Outside the shell the panel falls back to a 76-column, 20-row budget.
for (const [name, v, refresh] of VIEWS.slice(0, 9)) await record(name, v, refresh, themeFor(index), 80, 24, false, scrollSteps);

writeGolden("ui", "panels_work_usage_panel.json", { runtime: runtimeInfo(), cases });

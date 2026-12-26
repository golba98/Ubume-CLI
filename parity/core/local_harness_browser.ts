/**
 * Goldens for the browser tool surface the local harness admits: argument validation over a
 * seeded hostile corpus, display descriptions, display-safe URLs, the URL admission policy,
 * loopback detection, desktop-display detection and the capability branches that need no
 * installed browser.
 */
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

isolate();

const tools = await load("bin/ubume-local-browser-tools.js");
const browser = await load("src/core/computerUse/browser.ts");
const capability = await load("src/core/computerUse/capability.ts");

const random = rng(77_2026_1209);
const chance = (probability: number) => random() < probability;

const TOOLS = [...Object.keys(tools.browserSpecs), "browser_unknown", "bash", "", "browser_", "hasOwnProperty"];
const KEYS = [
  "url", "mode", "timeoutMs", "element", "role", "name", "text", "selector", "index", "append", "sensitive", "key",
  "values", "by", "direction", "pixels", "loadState", "delayMs", "unexpected", "description",
];

const URLS = [
  "http://localhost:3000", "http://127.0.0.1:5173", "http://[::1]:8080", "https://example.com/a?b=c#d",
  "http://user:pass@localhost:3000", "file:///etc/passwd", "javascript:alert(1)", "not a URL", "",
  "https://localhost.evil.invalid", "HTTP://LOCALHOST:80/x", "http://127.1.2.3/", "http://127.0.0.256/",
  "http://0x7f.0.0.1/", "https://github.com", "http://localhost", "ws://localhost:1", "http://[::1]",
  "https://:pw@host/", "http://exämple.com/ü?q=1", "http://localhost:3000/path with space", "  http://localhost:3000  ",
  "http://127.0.0.1.nip.io/", "http://LOCALHOST./", "http://[0:0:0:0:0:0:0:1]/",
  "ftp://127.0.0.1:21/", "http://user:pass@127.0.0.1:3000/", "http://user@127.0.0.1:3000/", "http://:@localhost/",
  "http://127.0.0.1:3000/", "https://[::1]:443/x", "http://localhost:3000/", "wss://localhost/",
];

// Negative zero is left out: JSON carries it as 0, so the golden could not record the input.
function value(key: string): unknown {
  if (chance(0.25)) {
    return pick(random, [
      null, true, false, 0, -1, 1.5, 7, 100, 101, 30_000, 30_001, 5_000, 5_001, 10_000, 10_001, 1e21, "", " ",
      "x".repeat(2_049), "x".repeat(16_385), [], ["one"], [1], {}, "e0", "e01",
    ]);
  }
  switch (key) {
    case "url":
      return pick(random, URLS);
    case "mode":
      return pick(random, ["auto", "headed", "headless", "other"]);
    case "timeoutMs":
    case "delayMs":
      return pick(random, [1, 1000, 5000, 30_000, 0, 2.5]);
    case "element":
      return pick(random, ["e1", "e7", "e10", "e0", "x1", "e1 ", "E1"]);
    case "role":
      return pick(random, ["button", "link", "textbox"]);
    case "name":
      return pick(random, ["Submit", "Email", "日本"]);
    case "text":
      return pick(random, ["Ready", "", "private-password", "😀 secret", "line\nbreak"]);
    case "selector":
      return pick(random, ["button", "#id .x", "   "]);
    case "index":
      return pick(random, [1, 2, 100, 0, 1.5]);
    case "append":
    case "sensitive":
      return chance(0.8);
    case "key":
      return pick(random, [
        "Enter", "Control+A", "Shift+Tab", "ControlOrMeta+Shift+ArrowDown", "F12", "F13", "not a key", "a", "Space",
        "Control+", "Meta+F1", "Enter\n",
      ]);
    case "values":
      return pick(random, [["one"], ["one", "two"], [], ["x".repeat(2_049)], [5], Array.from({ length: 101 }, () => "v")]);
    case "by":
      return pick(random, ["value", "label", "text"]);
    case "direction":
      return pick(random, ["up", "down", "top", "bottom", "left"]);
    case "pixels":
      return pick(random, [1, 500, 10_000, 10_001, 0]);
    case "loadState":
      return pick(random, ["load", "domcontentloaded", "networkidle", "idle"]);
    case "description":
      return "Typed description";
    default:
      return "surprise";
  }
}

function args(tool: string): Record<string, unknown> {
  const spec = (tools.browserSpecs as Record<string, Record<string, unknown>>)[tool];
  const declared = spec ? Object.keys(spec) : KEYS;
  const out: Record<string, unknown> = {};
  for (let i = int(random, 0, 3); i > 0; i -= 1) {
    const key = chance(0.9) ? pick(random, declared.length ? declared : KEYS) : pick(random, KEYS);
    out[key] = value(key);
  }
  return out;
}

const validations = [];
for (let i = 0; i < 2_500; i += 1) {
  const tool = chance(0.95) ? pick(random, Object.keys(tools.browserSpecs)) : pick(random, TOOLS);
  const given = args(tool);
  let result: unknown;
  try {
    tools.validateBrowserArguments(tool, given);
    result = { ok: true };
  } catch (error) {
    result = { ok: false, code: (error as { code?: string }).code, message: (error as Error).message };
  }
  const entry: Record<string, unknown> = { tool, args: given, result, isBrowserTool: tools.isBrowserTool(tool) };
  if (tool.startsWith("browser_")) entry.description = tools.browserDescription(tool, given);
  validations.push(entry);
}

const urls = [];
for (const url of URLS) {
  const entry: Record<string, unknown> = {
    url,
    loopback: browser.isLoopbackUrl(url),
    safe: tools.safeBrowserUrl(url),
  };
  for (const network of [false, true]) {
    try {
      entry[network ? "withNetwork" : "withoutNetwork"] = { ok: true, href: browser.browserUrl(url, network) };
    } catch (error) {
      entry[network ? "withNetwork" : "withoutNetwork"] = {
        ok: false,
        code: (error as { code?: string }).code,
        message: (error as Error).message,
      };
    }
  }
  urls.push(entry);
}

const displays = [];
const DISPLAY_KEYS = ["CI", "SSH_CONNECTION", "SSH_TTY", "WAYLAND_DISPLAY", "DISPLAY"];
for (let i = 0; i < 200; i += 1) {
  const env: Record<string, string> = {};
  for (const key of DISPLAY_KEYS) if (chance(0.3)) env[key] = pick(random, ["", "1", ":0", "wayland-0"]);
  const platform = pick(random, ["linux", "darwin", "win32", "freebsd"]);
  displays.push({ env, platform, display: capability.hasDesktopDisplay(env, platform) });
}

const capabilities = [];
for (const env of [
  { UBUME_BROWSER_MODE: "invalid" },
  { UBUME_BROWSER_MODE: "" },
  { UBUME_BROWSER_MODE: "HEADED" },
  { UBUME_BROWSER_ENABLED: "0" },
  { UBUME_BROWSER_ENABLED: "false", UBUME_BROWSER_MODE: "headless" },
  { UBUME_BROWSER_ENABLED: "false", UBUME_BROWSER_MODE: "headed", DISPLAY: ":0" },
  { UBUME_BROWSER_MODE: "nope", UBUME_BROWSER_ENABLED: "0", WAYLAND_DISPLAY: "w", CI: "1" },
]) {
  for (const platform of ["linux", "darwin", "win32"]) {
    const saved = Object.getOwnPropertyDescriptor(process, "platform");
    Object.defineProperty(process, "platform", { value: platform });
    try {
      capabilities.push({ env, platform, capability: capability.resolveBrowserCapability(env) });
    } finally {
      if (saved) Object.defineProperty(process, "platform", saved);
    }
  }
}

writeGolden("core", "local_harness_browser.json", {
  runtime: runtimeInfo(),
  tools: Object.keys(tools.browserSpecs),
  interactions: [...tools.browserInteractions],
  validations,
  urls,
  displays,
  capabilities,
});

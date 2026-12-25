/**
 * Goldens for `core/version/updateCheck.ts`: version normalizing, labels, SemVer validity and
 * precedence over a seeded corpus with hostile strings; the dist-tags URL override; the startup
 * gate; `checkForUpdates` against registry payloads of every shape (and failures); the update
 * instructions text; and cache validity at fixed instants.
 *
 * `Date.now` is pinned so every `checkedAt` is a known value. Numbers that can be `NaN` or
 * infinite are recorded with `String(n)`.
 */
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";

isolate();
const NOW = 1_765_000_000_000;
Date.now = () => NOW;
const update = await import(oracle("src/core/version/updateCheck.ts"));
const settings = await import(oracle("src/config/settings.ts"));

const random = rng(20_261_208);

const HAND_VERSIONS = [
  "", "v", "vv1.0.0", "1", "1.0", "1.0.0", "v1.0.0", "V1.0.0", " 1.0.0", "1.0.0 ", "1.0.0\n", "01.002.0003", "1.0.0-", "1.0.0-alpha",
  "1.0.0-alpha.1", "1.0.0-alpha.beta", "1.0.0-beta", "1.0.0-beta.2", "1.0.0-beta.11", "1.0.0-rc.1", "1.0.0-rc.1.", "1.0.0-rc..1",
  "1.0.0+build", "1.0.0-rc.1+build", "1.0.0-01", "1.0.0-0", "1.0.0-00", "0.1.9", "0.1.10", "0.1.11", "0.1.18", "0.1.2-rc.9",
  "0.1.2-rc.10", "1.0.2-beta.1", "1.0.10", "1.0.9", "1.0.0.0", "1.0.0.1", "1..0", ".1.0", "1.0.", "-1.0.0", "+1.0.0", "1.-1.0",
  "1.+1.0", " 1. 2. 3", "1.0x10.0", "1e3.0.0", "1.0.0-é", "1.0.0-日本", "1.0.0-😀", "1.0.0-～", "1.0.0-\u{1f600}",
  "1.0.0-a-b", "1.0.0--", "1.0.0-a_b", "1.0.0- ", " 1.0.0", "﻿1.0.0", "1.0.0 ",
  "99999999999999999999999.0.0", `${"1".repeat(400)}.0.0`, `1.0.0-${"9".repeat(400)}`, `1.0.0-${"9".repeat(25)}`,
  "9007199254740993.0.0", "1.0.0-9007199254740993", "not-a-version", "latest", "banana", "1.0.0-alpha.1.2.3.4.5",
  "v0.0.1-beta.1", "１.０.０", "1.0.0-ALPHA", "1.0.0-Alpha", "1.0.0-alpha.Z", "1.0.0-alpha.a", "\t", "  ",
];

const ALPHABET = ["0", "1", "2", "9", "10", ".", ".", "-", "v", "a", "b", "rc", "alpha", "beta", "_", "+", " ", "x", "Z", "é", "😀", "00"];

function randomVersion(): string {
  const shape = int(random, 0, 3);
  if (shape === 0) {
    let text = "";
    const length = int(random, 0, 10);
    for (let i = 0; i < length; i++) text += pick(random, ALPHABET);
    return text;
  }
  const prefix = random() < 0.2 ? "v" : "";
  const parts = [int(random, 0, 12), int(random, 0, 12), int(random, 0, 12)].join(".");
  if (shape === 1) return `${prefix}${parts}`;
  const ids = Array.from({ length: int(random, 1, 4) }, () =>
    random() < 0.5 ? String(int(random, 0, 12)) : pick(random, ["alpha", "beta", "rc", "a", "b", "z", "A", "x1", "1x", "0", "01"]),
  );
  return `${prefix}${parts}-${ids.join(".")}`;
}

const versions = [...HAND_VERSIONS, ...Array.from({ length: 400 }, randomVersion)];

const single = versions.map((version) => ({
  version,
  normalized: update.normalizeVersion(version),
  label: update.formatVersionLabel(version),
  valid: update.isValidSemver(version),
}));

const pairs: Array<{ a: string; b: string; compare: string; newer: boolean }> = [];
for (let i = 0; i < 6000; i++) {
  const a = pick(random, versions);
  const b = random() < 0.15 ? a : pick(random, versions);
  pairs.push({ a, b, compare: String(update.compareSemver(a, b)), newer: update.isNewerVersion(a, b) });
}
for (const a of HAND_VERSIONS) {
  for (const b of ["1.0.0", "1.0.0-rc.1", "0.1.9", "v1.0.0", ""]) {
    pairs.push({ a, b, compare: String(update.compareSemver(a, b)), newer: update.isNewerVersion(a, b) });
  }
}

const sorted = [
  ["0.1.11", "0.1.9", "0.1.10"],
  ["1.0.0", "1.0.0-rc.1", "1.0.0-beta.11", "1.0.0-beta.2", "1.0.0-beta", "1.0.0-alpha.beta", "1.0.0-alpha.1", "1.0.0-alpha"],
].map((list) => ({ input: list, output: [...list].sort(update.compareSemver) }));

const URL_VALUES = [
  undefined, "", "   ", "http://127.0.0.1:4873/dist-tags", "https://mirror.example/dist-tags", "  https://mirror.example/x  ",
  "HTTP://UPPER.example/", "HtTpS://mixed.example/", "file:///etc/passwd", "ftp://x", "http:/x", "http//x", "https:", "http://",
  "\thttp://tab.example\n", " http://nbsp.example", "﻿https://bom.example", "ｈttp://wide.example", "javascript:alert(1)",
  "https://ſ.example", "httpſ://long-s.example",
  // Hardening cases: plain http only on loopback hosts, no credentials, normalized output.
  "http://evil.example.com/dist-tags", "http://localhost:4873/x", "http://LOCALHOST/x", "http://[::1]:4873/dist-tags", "http://::1/x", "http://127.0.0.1.evil.example/x",
  "https://user:pass@mirror.example/x", "https://user@mirror.example/x", "http://user:pass@127.0.0.1/x", "HTTPS://MIRROR.EXAMPLE:443/a/../b?x=1#f", "https://mirror.example/a b",
  "http://127.0.0.2/x", "http://0.0.0.0/x", "https://", "https://[::1]/x", "http://localhost./x", "http://localhost:99999/x",
];
const urls = URL_VALUES.map((value) => {
  const env: Record<string, string> = {};
  if (value !== undefined) env.UBUME_UPDATE_DIST_TAGS_URL = value;
  return { value: value ?? null, url: update.resolveDistTagsUrl(env) };
});

const CHANNELS = [undefined, "", "local-dev", " local-dev ", "LOCAL-DEV", "published", "beta", "local-dev\n"];
const startup = CHANNELS.flatMap((channel) =>
  [true, false].map((enabled) => {
    const env: Record<string, string> = {};
    if (channel !== undefined) env.UBUME_CHANNEL = channel;
    return { channel: channel ?? null, enabled, run: update.shouldRunStartupUpdateCheck(env, enabled) };
  }),
);

type Payload = { value: unknown } | { throw: string } | { throwValue: unknown };
const PAYLOADS: Payload[] = [
  { value: { latest: "1.0.3" } }, { value: { latest: "v1.0.3" } }, { value: { latest: " 1.0.3 " } }, { value: { latest: "1.0.3\n" } },
  { value: { latest: "" } }, { value: { latest: "   " } }, { value: { latest: 103 } }, { value: { latest: null } }, { value: { latest: true } },
  { value: { latest: ["1.0.3"] } }, { value: { latest: { v: "1" } } }, { value: {} }, { value: null }, { value: "0.1.11" }, { value: ["0.1.11"] },
  { value: 42 }, { value: true }, { value: { latest: "not-a-version" } }, { value: { latest: "1.0" } }, { value: { latest: "0.1.11" } },
  { value: { latest: "0.1.9" } }, { value: { latest: "1.0.0-rc.1" } }, { value: { latest: "1.0.0" } }, { value: { latest: "v v1.0.0" } },
  { value: { latest: "vv1.0.0" } }, { value: { latest: "1.0.0-日本" } }, { value: { latest: " 1.0.4 " } },
  { value: { latest: "1.0.4", next: "1.0.5-rc.1" } }, { value: { next: "1.0.5" } }, { value: { LATEST: "1.0.5" } },
  { value: { latest: "99999999999999999999999.0.0" } }, { value: { latest: "1.0.0-x" } },
  { throw: "network unavailable" }, { throw: "The operation was aborted." }, { throw: "npm registry returned HTTP 503" }, { throw: "" },
  { throwValue: "a string" }, { throwValue: 42 }, { throwValue: null },
  // Hardening cases: hostile registry text never reaches the result unsanitized.
  { value: { latest: "not-a-semver\u001b[31m" } }, { value: { latest: "x".repeat(200) } }, { value: { latest: "bad\u202eversion\u200f" } },
  { value: { latest: "\u001b]0;title\u0007x" } }, { value: { latest: "日本".repeat(60) } }, { value: { latest: "a\tb\r\nc" } },
  { throw: "fail\u001b[2Jed\u202e" }, { throw: "\u001b]0;pwn\u0007network" }, { throw: "a\tb\r\nc" },
];
const CURRENT = [undefined, "1.0.2", "v1.0.2", "1.0.3", "1.0.4", "0.1.9", "1.0.0-rc.1", "1.0.0", "", "nope", " 1.0.2", "vv1.0.2", "1.0.10"];

const checks: unknown[] = [];
for (const payload of PAYLOADS) {
  for (const currentVersion of CURRENT) {
    for (const enabled of [undefined, true, false]) {
      if (enabled === false && currentVersion !== "1.0.2" && currentVersion !== undefined) continue;
      const seenUrls: string[] = [];
      const overrides: Record<string, unknown> = {
        fetchNpmMetadataFn: async (url: string) => {
          seenUrls.push(url);
          if ("throw" in payload) throw new Error(payload.throw);
          if ("throwValue" in payload) throw payload.throwValue;
          return payload.value;
        },
      };
      if (currentVersion !== undefined) overrides.currentVersion = currentVersion;
      const result = await update.checkForUpdates(enabled === undefined ? {} : { enabled }, overrides);
      checks.push({ payload, currentVersion: currentVersion ?? null, enabled: enabled ?? null, urls: seenUrls, result });
    }
  }
}

// The registry URL the check asks follows the environment.
const urlChecks: unknown[] = [];
for (const value of URL_VALUES) {
  if (value === undefined) delete process.env.UBUME_UPDATE_DIST_TAGS_URL;
  else process.env.UBUME_UPDATE_DIST_TAGS_URL = value;
  let seen = "";
  await update.checkForUpdates({}, { currentVersion: "1.0.0", fetchNpmMetadataFn: async (url: string) => ((seen = url), { latest: "1.0.0" }) });
  urlChecks.push({ value: value ?? null, url: seen });
}
delete process.env.UBUME_UPDATE_DIST_TAGS_URL;

const STATUSES = ["up-to-date", "update-available", "unknown", "error"];
const instructionResults: unknown[] = [null];
for (const check of checks as Array<{ result: unknown }>) instructionResults.push(check.result);
for (let i = 0; i < 200; i++) {
  const result: Record<string, unknown> = {
    status: pick(random, STATUSES),
    currentVersion: pick(random, ["1.0.1", "", "v1.0.1", "0.1.18", "日本"]),
    latestVersion: pick(random, [null, "1.0.2", "", "v1.0.2", " 1.0.2 ", "  ", "x"]),
    checkedAt: NOW,
  };
  const error = pick(random, [undefined, "Connection timed out", "", "multi\nline"]);
  if (error !== undefined) result.errorMessage = error;
  instructionResults.push(result);
}
const COMMANDS = [undefined, "bun add -g ubume@latest", "", "pnpm add -g ubume@latest"];
const instructions = instructionResults.flatMap((result, index) =>
  COMMANDS.filter((_, c) => c === 0 || index % 7 === c).map((command) => ({
    result,
    command: command ?? null,
    text: command === undefined ? update.formatUpdateInstructions(result) : update.formatUpdateInstructions(result, command),
  })),
);

const cacheValidity: unknown[] = [];
const CACHE_VERSIONS = ["1.0.2", "v1.0.2", "1.0.1", "", "vv1.0.2"];
for (let i = 0; i < 600; i++) {
  const cache = {
    lastChecked: pick(random, [NOW, NOW - 1, NOW - 30 * 60_000, NOW - 6 * 3_600_000, NOW - 6 * 3_600_000 + 1, NOW - 7 * 3_600_000, NOW + 5000, 0, NOW - 0.5]),
    currentVersion: pick(random, CACHE_VERSIONS),
    latestVersion: pick(random, [null, "1.0.2"]),
    updateAvailable: random() < 0.5,
  };
  const interval = pick(random, [6, 0, 1, 0.5, 24, -1, 1e-9, 1 / 3]);
  const running = pick(random, [undefined, "1.0.2", "v1.0.2", "1.0.1", ""]);
  const now = pick(random, [NOW, NOW + 1]);
  Date.now = () => now;
  cacheValidity.push({
    cache,
    interval,
    running: running ?? null,
    now,
    valid: running === undefined ? update.isCacheValid(cache, interval) : update.isCacheValid(cache, interval, running),
    forRunning: update.isCacheForRunningVersion(cache, running ?? "1.0.2"),
  });
}
Date.now = () => NOW;

writeGolden("core", "version_update_check.json", {
  constants: {
    appVersion: settings.APP_VERSION,
    npmPackage: update.UBUME_NPM_PACKAGE,
    distTagsUrl: update.UBUME_NPM_DIST_TAGS_URL,
    distTagsUrlEnv: update.UBUME_UPDATE_DIST_TAGS_URL_ENV,
    updateCommand: update.UBUME_UPDATE_COMMAND,
    localDevStatus: update.formatLocalDevUpdateStatus(),
    now: NOW,
  },
  single,
  pairs,
  sorted,
  urls,
  startup,
  checks,
  urlChecks,
  instructions,
  cacheValidity,
});

/**
 * Goldens for the update-check cache file of `core/version/updateCheck.ts`: what
 * `loadUpdateCheckCache` reads from the current and pre-rename files in many states (missing,
 * valid, malformed, wrong types, a folder in the way, invalid UTF-8), for the default path,
 * the default path passed explicitly, and another path; and the exact text
 * `saveUpdateCheckCache` writes.
 *
 * Numbers beyond a double and unpaired surrogate escapes are left out: the Rust JSON reader
 * rejects or drops them by design (DIVERGENCES.md 4 and 5).
 */
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { isolate, oracle, writeGolden } from "../lib.ts";

const root = isolate();
const update = await import(oracle("src/core/version/updateCheck.ts"));

type FileState = null | { dir: true } | { text: string } | { hex: string };

const STATES: FileState[] = [
  null,
  { dir: true },
  { text: "" },
  { text: "NOT JSON" },
  { text: "null" },
  { text: "[]" },
  { text: "42" },
  { text: '"text"' },
  { text: "{}" },
  { text: '{"lastChecked":1765000000000,"currentVersion":"0.1.18","latestVersion":"0.1.19","updateAvailable":true}' },
  { text: '{\n  "lastChecked": 1765000000000,\n  "currentVersion": "0.1.18",\n  "latestVersion": null,\n  "updateAvailable": false\n}' },
  { text: '{"lastChecked":"1765000000000","currentVersion":"0.1.18"}' },
  { text: '{"lastChecked":1,"currentVersion":18}' },
  { text: '{"lastChecked":1.5,"currentVersion":""}' },
  { text: '{"lastChecked":-0,"currentVersion":"v1","latestVersion":7,"updateAvailable":"true"}' },
  { text: '{"lastChecked":1e21,"currentVersion":"x","updateAvailable":1}' },
  { text: '{"lastChecked":5,"currentVersion":"x","latestVersion":["1"],"updateAvailable":true,"extra":{}}' },
  { text: '{"lastChecked":5,"currentVersion":"a","currentVersion":"b"}' },
  { text: '{"lastChecked":5,"currentVersion":"\\u65e5\\u672c \\ud83d\\ude00"}' },
  { text: '﻿{"lastChecked":5,"currentVersion":"bom"}' },
  { text: '  {"lastChecked":5,"currentVersion":"ws"}  \n' },
  { text: '{"lastChecked":5,"currentVersion":"x"} trailing' },
  { text: '{"lastChecked":5,"currentVersion":"x",}' },
  { text: '{"lastChecked":null,"currentVersion":"x"}' },
  { hex: "7b226c617374436865636b6564223a352c2263757272656e7456657273696f6e223a2272e9227d" },
  { hex: "7b226c617374436865636b6564223a352c2263757272656e7456657273696f6e223a22f09f98227d" },
  // Hardening cases: versions must be valid SemVer; a leading v is dropped.
  { text: '{"lastChecked":5,"currentVersion":"v0.1.18","latestVersion":"v0.1.19","updateAvailable":true}' },
  { text: '{"lastChecked":5,"currentVersion":"0.1.18","latestVersion":"not-semver","updateAvailable":true}' },
  { text: '{"lastChecked":5,"currentVersion":"0.1.18","latestVersion":"0.1.19\\u001b[31m","updateAvailable":true}' },
  { text: '{"lastChecked":5,"currentVersion":"0.1.18","updateAvailable":true}' },
  { text: '{"lastChecked":5,"currentVersion":"0.1.18","latestVersion":null,"updateAvailable":true}' },
  { text: '{"lastChecked":5,"currentVersion":"0.1.18\\u001b[31m","latestVersion":"0.1.19"}' },
  { text: '{"lastChecked":5,"currentVersion":"1.0.0-rc.1","latestVersion":"1.0.0","updateAvailable":true}' },
  { text: '{"lastChecked":5,"currentVersion":"vv1.0.0","latestVersion":"1.0.0"}' },
  { text: '{"lastChecked":5,"currentVersion":"0.1.18\\n","latestVersion":"0.1.19","updateAvailable":true}' },
  { text: '{"lastChecked":5,"currentVersion":" 0.1.18","latestVersion":"0.1.19 ","updateAvailable":true}' },
  { text: '{"lastChecked":5,"currentVersion":"0.1.18","latestVersion":"0.1.19","updateAvailable":"true"}' },
];

function writeState(path: string, state: FileState): void {
  if (state === null) return;
  if ("dir" in state) mkdirSync(path, { recursive: true });
  else if ("text" in state) writeFileSync(path, state.text);
  else writeFileSync(path, Buffer.from(state.hex, "hex"));
}

const SHORT: FileState[] = [null, STATES[1]!, STATES[3]!, STATES[9]!, STATES[10]!];
const load: unknown[] = [];
const combos: Array<[FileState, FileState, FileState, string]> = [];
for (const state of STATES) {
  combos.push([state, null, null, "default"]);
  combos.push([null, state, null, "default"]);
  combos.push([null, null, state, "other"]);
}
for (const current of SHORT) {
  for (const legacy of SHORT) {
    for (const path of ["default", "explicit-default", "other"]) combos.push([current, legacy, current, path]);
  }
}

for (const [current, legacy, other, path] of combos) {
  const home = mkdtempSync(join(root, "home-"));
  process.env.HOME = home;
  process.env.USERPROFILE = home;
  writeState(join(home, ".ubume-update-check.json"), current);
  writeState(join(home, ".codexa-update-check.json"), legacy);
  writeState(join(home, "other-cache.json"), other);
  const result =
    path === "default"
      ? update.loadUpdateCheckCache()
      : path === "explicit-default"
        ? update.loadUpdateCheckCache(join(home, ".ubume-update-check.json"))
        : update.loadUpdateCheckCache(join(home, "other-cache.json"));
  load.push({ current, legacy, other, path, result });
}

const CACHES = [
  { lastChecked: 1765000000000, currentVersion: "0.1.18", latestVersion: "0.1.19", updateAvailable: true },
  { lastChecked: 1765000000000, currentVersion: "0.1.18", latestVersion: null, updateAvailable: false },
  { lastChecked: 0, currentVersion: "", latestVersion: "", updateAvailable: false },
  { lastChecked: 1.5, currentVersion: "v1.0.0", latestVersion: "1.0.0-rc.1", updateAvailable: true },
  { lastChecked: 1e21, currentVersion: "x", latestVersion: null, updateAvailable: false },
  { lastChecked: 123456789.125, currentVersion: "日本 😀", latestVersion: 'quote" back\\ slash', updateAvailable: false },
  { lastChecked: -5, currentVersion: "line\nbreak\ttab\u0001", latestVersion: "  ", updateAvailable: true },
];
const save = CACHES.map((cache) => {
  const path = join(mkdtempSync(join(root, "save-")), "nested", "cache.json");
  update.saveUpdateCheckCache(cache, path);
  return { cache, text: readFileSync(path, "utf8") };
});

writeGolden("core", "version_update_cache.json", { load, save });

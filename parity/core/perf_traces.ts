/**
 * Goldens for `ubume_core::perf`: the diagnostic files the reference writes for every opt-in
 * channel (input, Local stream, update check, model state, render, startup, stream, resize and
 * profiler), replayed from a seeded list of calls under random flag sets.
 *
 * The clock, process id, `performance` and `process.hrtime` are pinned so whole lines compare:
 * wall time is `wall0 + elapsed`, `performance.timeOrigin` is `origin`, `performance.now()` is
 * `elapsed` and `hrtime` is `mono0 + elapsed` in nanoseconds; the calls advance `elapsed` in
 * whole milliseconds. Each scenario runs fresh copies of the modules that read the environment
 * when they load, in a folder of its own written as `{S}`. The React hooks run under a stand-in
 * dispatcher that keeps refs per instance and runs effects when told to; a watched value equal
 * to the previous render's is passed as the same object, as a memoized value would be.
 */
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";

const root = isolate();
const baseEnv = { ...process.env };

// ─── Pinned time and process id ──────────────────────────────────────────────

let wall0 = 0;
let elapsed = 0;
let origin = 0;
let mono0 = 0n;
Object.defineProperty(process, "pid", { value: 4242, configurable: true });
Object.defineProperty(performance, "timeOrigin", { get: () => origin, configurable: true });
performance.now = () => elapsed;
process.hrtime.bigint = () => mono0 + BigInt(elapsed) * 1_000_000n;
const RealDate = Date;
class PinnedDate extends RealDate {
  // biome-ignore lint/suspicious/noExplicitAny: forwards Date's overloads.
  constructor(...args: any[]) {
    if (args.length === 0) super(wall0 + elapsed);
    else super(...(args as []));
  }
  static override now(): number {
    return wall0 + elapsed;
  }
}
globalThis.Date = PinnedDate as unknown as DateConstructor;

// ─── Stand-in React dispatcher ───────────────────────────────────────────────

const React = (await import(oracle("node_modules/react/index.js"))).default;
const internals = React.__CLIENT_INTERNALS_DO_NOT_USE_OR_WARN_USERS_THEY_CANNOT_UPGRADE;
type Instance = { refs: { current: unknown }[]; cursor: number; effects: (() => unknown)[]; cleanups: unknown[] };
let current: Instance | null = null;
internals.H = {
  useRef(initial: unknown) {
    const instance = current as Instance;
    const slot = instance.cursor++;
    instance.refs[slot] ??= { current: initial };
    return instance.refs[slot];
  },
  useEffect(effect: () => unknown) {
    (current as Instance).effects.push(effect);
  },
};

// ─── Corpus ──────────────────────────────────────────────────────────────────

const random = rng(20261208);
const chance = (p: number) => random() < p;

const KEYS = [
  "a", "value", "status", "raw", "content", "reasoning_text", "Prompt", "ARGUMENTS", "analysis",
  "rawText", "RAW", "Kontent", "ſraw", "ıprompt", "model", "choices", "delta", "finish_reason",
  "ts", "seq", "event", "pid", "kind", "sessionId", "count", "component", "reason", "run", "t",
  "monoNs", "stage", "generation", "invalidValues", "watched", "0", "7", "42", "4294967295",
  "4294967294", "-1", "01", "1.5", "__proto__", "é", "emoji😀", "toString", "", "key", "type",
];
const STRINGS = [
  "", " ", "hello", "private response", "secret text", "é", "é", "😀", "👩‍👩‍👧", "中文字符",
  "tab\there", "line\nbreak", "cr\r\nlf", 'quote " back \\ slash', "\u0000\u0001\u001f\u007f",
  "  ", "﻿bom", "⟦3⟧", "⟦12⟧ and ⟦7⟧", "\x1b[2J", "a".repeat(200),
];

function randomString(): string {
  if (chance(0.6)) return pick(random, STRINGS);
  const parts = [];
  for (let i = int(random, 0, 6); i > 0; i -= 1) parts.push(pick(random, STRINGS));
  return parts.join(pick(random, ["", " ", "-"]));
}

function randomNumber(): number {
  return pick(random, [
    0, 1, -1, 7, 42, 0.5, 2.5, -3.25, 1e21, 1e-7, 123456789.125, 2 ** 53, -(2 ** 31), 1 / 3,
    int(random, -1000, 100000), random() * 1000,
  ]);
}

function randomValue(depth: number): unknown {
  const roll = random();
  if (roll < 0.35) return randomString();
  if (roll < 0.6) return randomNumber();
  if (roll < 0.7) return chance(0.5);
  if (roll < 0.76) return null;
  if (depth >= 3) return randomString();
  if (roll < 0.88) return Array.from({ length: int(random, 0, 4) }, () => randomValue(depth + 1));
  return randomObject(depth + 1, 4);
}

function randomObject(depth: number, most: number): Record<string, unknown> {
  const entries: [string, unknown][] = [];
  for (let i = int(random, 0, most); i > 0; i -= 1) {
    const key = chance(0.04) ? "__proto__" : pick(random, KEYS.filter((k) => k !== "__proto__"));
    entries.push([key, randomValue(depth)]);
  }
  return Object.fromEntries(entries);
}

/** The value a JSON round trip gives: what both sides read from the golden. */
const viaJson = <T>(value: T): T => JSON.parse(JSON.stringify(value));

function randomDetails(): Record<string, unknown> {
  return viaJson(randomObject(0, 5));
}

function randomName(): string {
  return pick(random, ["Timeline", "Composer", "Header", "Status", "Root", "App", "ActionRow", "123", "名前", ""]);
}

const STAGES = ["emit", "handler", "normalize", "schedule", "flush", "reduce", "commit", "ink"];

function tokenText(): string {
  const parts: string[] = [];
  for (let i = int(random, 0, 5); i > 0; i -= 1) {
    parts.push(
      pick(random, [
        `⟦${int(random, 0, 40)}⟧`, "⟦", "⟧", "text ", "⟦x⟧", "⟦007⟧", "⟦⟧", `⟦${"9".repeat(int(random, 16, 400))}⟧`,
        "⟦٣⟧", "⟦1⟦2⟧⟧", "😀", "\n",
      ]),
    );
  }
  return parts.join("");
}

const TERMINAL_PIECES = [
  "\x1b[2J", "\x1b[3J", "\x1b[H", "\x1bc", "\x1b[?1049h", "\x1b[?1049l", "\x1b]0;", "\x1b]2;title\x07",
  "\x1b[?2004h", "\x1b[?2004l", "\x1b[?1000h", "\x1b[?1000l", "\x1b[?1002h", "\x1b[?1003l", "\x1b[?1006h",
  "\x1b[?1015l", "\x1b[?1015", "\x1b[2", "plain", "😀", "é", "\n",
];

function terminalChunk(): string {
  return Array.from({ length: int(random, 0, 5) }, () => pick(random, TERMINAL_PIECES)).join("");
}

function layoutNumber(): number | string | null {
  return pick(random, [0, 1, -1, 80, 24, 120, 0.5, -0.5, "NaN", "Infinity", "-Infinity", "-0", null, 1e21]);
}

function decodeLayoutNumber(value: number | string | null): number | undefined {
  if (value === null) return undefined;
  return typeof value === "string" ? Number(value) : value;
}

// ─── Scenarios ───────────────────────────────────────────────────────────────

type Flags = Record<string, string>;

function pathValue(name: string): string {
  return pick(random, [`{S}/${name}`, `{S}/${name}`, `{S}/nested/deeper/${name}`, `  {S}/${name} `, "", "  "]);
}

function randomFlags(): Flags {
  const flags: Flags = {};
  const on = (name: string, p: number) => {
    if (chance(p)) flags[name] = chance(0.85) ? "1" : pick(random, ["0", "true", "", " 1"]);
  };
  const file = (name: string, p: number, fileName: string, trimmed = true) => {
    if (!chance(p)) return;
    flags[name] = trimmed ? pathValue(fileName) : pick(random, [`{S}/${fileName}`, ""]);
  };
  on("UBUME_DEBUG_INPUT", 0.4);
  file("UBUME_DEBUG_INPUT_LOG", 0.5, "input.log", false);
  on("UBUME_DEBUG_LOCAL_STREAM", 0.4);
  file("UBUME_DEBUG_LOCAL_STREAM_FILE", 0.5, "local.jsonl");
  on("UBUME_DEBUG_LOCAL_STREAM_CONTENT", 0.3);
  on("UBUME_DEBUG_UPDATE_CHECK", 0.35);
  file("UBUME_DEBUG_UPDATE_CHECK_FILE", 0.5, "update.jsonl");
  on("UBUME_RENDER_DEBUG", 0.3);
  on("UBUME_DEBUG_MODEL_STATE", 0.2);
  file("UBUME_DEBUG_MODEL_STATE_LOG", 0.3, "model.log");
  file("UBUME_RENDER_DEBUG_FILE", 0.5, "render.log");
  on("UBUME_DEBUG_RENDER", 0.15);
  on("UBUME_TERMINAL_TRACE", 0.1);
  on("UBUME_DEBUG_RENDER_TRACE", 0.15);
  on("UBUME_DEBUG_LIFECYCLE", 0.2);
  on("UBUME_DEBUG_FLICKER", 0.2);
  on("UBUME_DEBUG_PLAIN_ACTIONS", 0.15);
  if (chance(0.35)) flags.UBUME_STARTUP_TRACE = pathValue("startup.jsonl");
  if (chance(0.35)) flags.UBUME_BENCH_TRACE = chance(0.2) ? (flags.UBUME_STARTUP_TRACE ?? "{S}/bench.jsonl") : pathValue("bench.jsonl");
  if (chance(0.3)) flags.UBUME_BENCH_RUN_ID = pick(random, ["", "bench-7", "run with space", "é"]);
  if (chance(0.3)) flags.UBUME_RESIZE_TRACE = pathValue("resize.jsonl");
  on("UBUME_PERF", 0.35);
  return flags;
}

/** Paths that cannot be written: a folder in the way. Writes must fail silently. */
function blockedFlags(flags: Flags): void {
  if (!chance(0.06)) return;
  const name = pick(random, [
    "UBUME_DEBUG_INPUT_LOG", "UBUME_DEBUG_LOCAL_STREAM_FILE", "UBUME_RENDER_DEBUG_FILE", "UBUME_STARTUP_TRACE",
    "UBUME_BENCH_TRACE", "UBUME_RESIZE_TRACE",
  ]);
  flags[name] = "{S}/home";
}

function randomOp(flags: Flags, instances: number[]): Record<string, unknown> {
  const pool: [number, () => Record<string, unknown>][] = [
    [3, () => ({ op: "advance", ms: pick(random, [0, 1, 2, 5, 17, 250, 1000, 86_400_000]) })],
    [flags.UBUME_DEBUG_INPUT ? 4 : 1, () => ({ op: "input", event: randomName(), details: randomDetails() })],
    [flags.UBUME_DEBUG_LOCAL_STREAM ? 5 : 1, () => ({ op: "local", event: pick(random, ["chunk", "request", "done", ""]), details: randomDetails() })],
    [flags.UBUME_DEBUG_UPDATE_CHECK ? 4 : 1, () => ({ op: "update", event: pick(random, ["start", "result", "error"]), details: randomDetails() })],
    [2, () => ({ op: "model", event: pick(random, ["catalog", "select"]), details: randomDetails() })],
    [1, () => ({ op: "renderConfigure" })],
    [3, () => ({ op: "render", component: randomName(), reason: chance(0.2) ? null : pick(random, ["mount", "unit", "parent", ""]), fields: randomDetails() })],
    [2, () => ({ op: "lifecycleEvent", component: randomName(), event: pick(random, ["mount", "unmount", "blankFrame", "custom"]), fields: randomDetails() })],
    [2, () => ({ op: "blankFrame", component: randomName(), fields: randomDetails() })],
    [2, () => ({
      op: "layoutValidity", component: randomName(),
      fields: Array.from({ length: int(random, 0, 4) }, () => [pick(random, ["cols", "rows", "rawCols", "rawRows", "viewportRows", "event", "count", "0"]), layoutNumber()]),
    })],
    [2, () => ({ op: "stateTransition", fields: randomDetails() })],
    [3, () => ({ op: "event", channel: pick(random, ["terminal", "layout", "model", "scheduler", "", "1"]), event: pick(random, ["clear", "alias", "frameWriteFailed"]), fields: randomDetails() })],
    [1, () => ({ op: "eventLazy", channel: "terminal", event: "inkLogWrite", fields: randomDetails() })],
    [1, () => ({ op: "schedulerFlush", fields: randomDetails() })],
    [1, () => ({ op: "statusTick", fields: randomDetails() })],
    [1, () => ({ op: "timelineUpdate", fields: randomDetails() })],
    [2, () => ({ op: "lifecycleTransition", fields: randomDetails() })],
    [2, () => ({ op: "flicker", event: pick(random, ["viewportSlice", "statusTick", "measurementUpdate"]), fields: randomDetails() })],
    [2, () => ({ op: "terminalWrite", stream: pick(random, ["stdout", "stderr"]), source: pick(random, ["unit", "terminalTitle:x", ""]), chunk: terminalChunk() })],
    [1, () => ({ op: "terminalWriteBytes", stream: "stdout", source: "bytes", bytes: Array.from({ length: int(random, 0, 12) }, () => pick(random, [0x1b, 0x5b, 0x32, 0x4a, 0x41, 0xc3, 0xa9, 0xff, 0xe2, 0x82, 0xf0, 0x9f])) })],
    [1, () => ({ op: "terminalClear", source: pick(random, ["clear", "resize"]), fields: randomDetails() })],
    [1, () => ({ op: "renderCounts" })],
    [1, () => ({ op: "flags" })],
    [2, () => {
      const instance = chance(0.6) && instances.length > 0 ? pick(random, instances) : instances.push(instances.length) - 1;
      return { op: pick(random, ["watchRender", "watchFlicker"]), instance, name: randomName(), watched: watchedValues() };
    }],
    [1, () => ({ op: "lifecycleHook", instance: int(random, 0, 3), component: randomName(), fields: randomDetails() })],
    [1, () => ({ op: "lifecycleCleanup", instance: int(random, 0, 3) })],
    [flags.UBUME_STARTUP_TRACE ? 4 : 1, () => ({ op: "startupMark", stage: pick(random, ["start-app", "settings-loaded", "render-start", "first-frame-write"]), detail: chance(0.4) ? null : randomDetails() })],
    [flags.UBUME_STARTUP_TRACE ? 2 : 1, () => ({ op: "startupMarkOnce", stage: pick(random, ["composer-focused", "auth-probe-start", "app-state-init"]), detail: chance(0.5) ? null : randomDetails() })],
    [1, () => ({ op: "startupMarkProcessStart" })],
    [flags.UBUME_BENCH_TRACE ? 5 : 1, () => ({ op: "streamMark", stage: pick(random, STAGES), text: chance(0.1) ? null : tokenText() })],
    [1, () => ({ op: "beginStreamTrace" })],
    [flags.UBUME_BENCH_TRACE ? 2 : 1, () => ({ op: "inkOutputGenerated" })],
    [flags.UBUME_BENCH_TRACE ? 3 : 1, () => ({ op: "frameTokens", frame: tokenText() })],
    [1, () => ({ op: "benchFlush" })],
    [flags.UBUME_RESIZE_TRACE ? 5 : 1, () => ({ op: "resize", stage: pick(random, ["notification", "dimensions", "reactCommit", "write", "inkOutput"]), fields: chance(0.3) ? null : randomDetails() })],
    [1, () => ({ op: "resizeGeneration" })],
    [1, () => ({ op: "resizeFlush" })],
    [flags.UBUME_PERF ? 2 : 1, () => ({ op: "perfStart", runId: pick(random, ["1", "42", "run é", ""]) })],
    [flags.UBUME_PERF ? 4 : 1, () => ({ op: "perfMark", label: pick(random, ["submit", "dispatch_start", "provider_run_start", "spawn_done", "first_chunk", "first_render", "last_chunk", "response_cb_start", "snapshot_start", "snapshot_end", "finalize_start", "finalize_done", "exec_resolve_start", "exec_resolve_end", "custom", "3"]) })],
    [flags.UBUME_PERF ? 2 : 1, () => ({ op: "perfInc", counter: pick(random, ["chunks", "flushes", "progress_updates", "other", "9"]), by: chance(0.6) ? null : randomNumber() })],
    [flags.UBUME_PERF ? 2 : 1, () => ({ op: "perfAccumulate", key: pick(random, ["sanitize_ms", "other"]), ms: randomNumber() })],
    [flags.UBUME_PERF ? 2 : 1, () => ({ op: "perfMeta", key: pick(random, ["status", "reasoning", "content_length", "fast_cleanup", "5", "__proto__"]), value: viaJson(randomValue(1)) ?? null })],
    [flags.UBUME_PERF ? 1 : 0.3, () => ({ op: "perfPersist" })],
    [flags.UBUME_PERF ? 1 : 0.3, () => ({ op: "perfSummary" })],
  ];
  const total = pool.reduce((sum, [weight]) => sum + weight, 0);
  let roll = random() * total;
  for (const [weight, make] of pool) {
    roll -= weight;
    if (roll < 0) return make();
  }
  return (pool[0] as [number, () => Record<string, unknown>])[1]();
}

function watchedValues(): Record<string, unknown> {
  const entries: [string, unknown][] = [];
  for (let i = int(random, 0, 4); i > 0; i -= 1) {
    const key = pick(random, ["cols", "rows", "events", "status", "theme", "label", "node", "5", "__proto__"]);
    const roll = random();
    let value: unknown;
    if (roll < 0.25) value = int(random, 0, 3);
    else if (roll < 0.4) value = pick(random, ["dark", "light", "x".repeat(int(random, 150, 170)), "é".repeat(170), ""]);
    else if (roll < 0.5) value = chance(0.5);
    else if (roll < 0.55) value = null;
    else if (roll < 0.65) value = Array.from({ length: int(random, 0, 3) }, () => int(random, 0, 2));
    else if (roll < 0.72) value = { $$typeof: "react.element", type: pick(random, ["Box", 3, null]) };
    else if (roll < 0.8) value = { kind: pick(random, ["assistant", 1]), key: "k" };
    else if (roll < 0.88) value = { key: pick(random, ["row-1", 2]) };
    else value = Object.fromEntries(Array.from({ length: int(random, 0, 10) }, (_, i) => [pick(random, ["b", "a", "9", "10", `k${i}`]), i]));
    entries.push([key, value]);
  }
  return viaJson(Object.fromEntries(entries));
}

// ─── Running a scenario ──────────────────────────────────────────────────────

function substitute(value: string, dir: string): string {
  return value.split("{S}").join(dir);
}

function listFiles(dir: string): Record<string, string> {
  const files: Record<string, string> = {};
  const walk = (folder: string) => {
    for (const name of readdirSync(folder).sort()) {
      const path = join(folder, name);
      if (statSync(path).isDirectory()) walk(path);
      else files[relative(dir, path)] = readFileSync(path, "utf8");
    }
  };
  walk(dir);
  return files;
}

const FLAG_NAMES = [
  "UBUME_DEBUG_INPUT", "UBUME_DEBUG_INPUT_LOG", "UBUME_DEBUG_LOCAL_STREAM", "UBUME_DEBUG_LOCAL_STREAM_FILE",
  "UBUME_DEBUG_LOCAL_STREAM_CONTENT", "UBUME_DEBUG_UPDATE_CHECK", "UBUME_DEBUG_UPDATE_CHECK_FILE", "UBUME_RENDER_DEBUG",
  "UBUME_DEBUG_MODEL_STATE", "UBUME_DEBUG_MODEL_STATE_LOG", "UBUME_RENDER_DEBUG_FILE", "UBUME_DEBUG_RENDER",
  "UBUME_TERMINAL_TRACE", "UBUME_DEBUG_RENDER_TRACE", "UBUME_DEBUG_LIFECYCLE", "UBUME_DEBUG_FLICKER",
  "UBUME_DEBUG_PLAIN_ACTIONS", "UBUME_STARTUP_TRACE", "UBUME_BENCH_TRACE", "UBUME_BENCH_RUN_ID", "UBUME_RESIZE_TRACE",
  "UBUME_PERF",
];

const { mkdirSync } = await import("node:fs");
const scenarios: unknown[] = [];
const COUNT = 220;

for (let index = 0; index < COUNT; index += 1) {
  const dir = join(root, `s${index}`);
  mkdirSync(join(dir, "home"), { recursive: true });
  const flags = randomFlags();
  blockedFlags(flags);
  const dataDirSet = chance(0.85);
  const clockStart = {
    wall0: int(random, 0, 2_000_000) * 1_000_000 + int(random, 0, 999),
    origin: int(random, 0, 2_000_000) * 1_000_000 + pick(random, [0, 0.5, 0.125, 0.3, 0.987654]),
    mono0: String(BigInt(int(random, 0, 1_000_000_000)) * 1_000_000n + BigInt(int(random, 0, 999_999))),
  };

  // The environment both sides see.
  const env: Record<string, string> = {
    HOME: "{S}/home",
    USERPROFILE: "{S}/home",
    ...(dataDirSet ? { UBUME_DATA_DIR: "{S}/data" } : {}),
    ...flags,
  };
  for (const name of FLAG_NAMES) delete process.env[name];
  Object.assign(process.env, baseEnv);
  delete process.env.UBUME_DATA_DIR;
  for (const [name, value] of Object.entries(env)) process.env[name] = substitute(value, dir);

  wall0 = clockStart.wall0;
  origin = clockStart.origin;
  mono0 = BigInt(clockStart.mono0);
  elapsed = 0;

  const tag = `?scenario=${index}`;
  const debugLog = await import(oracle(`src/core/perf/debugLog.ts${tag}`));
  const renderDebug = await import(oracle(`src/core/perf/renderDebug.ts${tag}`));
  const benchTrace = await import(oracle(`src/core/perf/benchTrace.ts${tag}`));
  const resizeTrace = await import(oracle(`src/core/perf/resizeTrace.ts${tag}`));
  const profiler = await import(oracle(`src/core/perf/profiler.ts${tag}`));

  // Everything from here to reading the files is synchronous, so no timer of these modules
  // can fire in between.
  const instances: number[] = [];
  const hooks = new Map<string, Instance>();
  const hook = (id: string): Instance => {
    let instance = hooks.get(id);
    if (!instance) {
      instance = { refs: [], cursor: 0, effects: [], cleanups: [] };
      hooks.set(id, instance);
    }
    instance.cursor = 0;
    return instance;
  };
  const previousWatched = new Map<string, Record<string, unknown>>();

  const ops: unknown[] = [];
  const opCount = int(random, 5, 40);
  for (let step = 0; step < opCount; step += 1) {
    const op = randomOp(flags, instances);
    let result: unknown;
    switch (op.op) {
      case "advance":
        elapsed += op.ms as number;
        break;
      case "input":
        debugLog.traceInputDebug(op.event, op.details);
        break;
      case "local":
        debugLog.traceLocalStream(op.event, op.details);
        break;
      case "update":
        debugLog.traceUpdateCheck(op.event, op.details);
        break;
      case "model":
        debugLog.traceModelStateDebug(op.event, op.details);
        break;
      case "renderConfigure":
        renderDebug.configureRenderDebug(process.env);
        break;
      case "render":
        if (op.reason === null) renderDebug.traceRender(op.component, undefined, op.fields);
        else renderDebug.traceRender(op.component, op.reason, op.fields);
        break;
      case "lifecycleEvent":
        renderDebug.traceLifecycleEvent(op.component, op.event, op.fields);
        break;
      case "blankFrame":
        renderDebug.traceBlankFrame(op.component, op.fields);
        break;
      case "layoutValidity": {
        const fields = Object.fromEntries(
          (op.fields as [string, number | string | null][]).map(([key, value]) => [key, decodeLayoutNumber(value)]),
        );
        renderDebug.traceLayoutValidity(op.component, fields);
        break;
      }
      case "stateTransition":
        renderDebug.traceStateTransition(op.fields);
        break;
      case "event":
        renderDebug.traceEvent(op.channel, op.event, op.fields);
        break;
      case "eventLazy":
        renderDebug.traceEventLazy(op.channel, op.event, () => op.fields);
        break;
      case "schedulerFlush":
        renderDebug.traceSchedulerFlush(op.fields);
        break;
      case "statusTick":
        renderDebug.traceStatusTick(op.fields);
        break;
      case "timelineUpdate":
        renderDebug.traceTimelineUpdate(op.fields);
        break;
      case "lifecycleTransition":
        renderDebug.traceLifecycleTransition(op.fields);
        break;
      case "flicker":
        renderDebug.traceFlickerEvent(op.event, op.fields);
        break;
      case "terminalWrite":
        renderDebug.traceTerminalWrite(op.stream, op.source, op.chunk);
        break;
      case "terminalWriteBytes":
        renderDebug.traceTerminalWrite(op.stream, op.source, new Uint8Array(op.bytes as number[]));
        break;
      case "terminalClear":
        renderDebug.traceTerminalClear(op.source, op.fields);
        break;
      case "renderCounts":
        result = renderDebug.dumpRenderCounts();
        break;
      case "flags":
        result = {
          renderDebug: renderDebug.isRenderDebugEnabled(),
          plainActions: renderDebug.isPlainActionsDebugEnabled(),
          renderLogPath: renderDebug.getRenderDebugLogPath().split(dir).join("{S}"),
          streamTrace: benchTrace.streamTraceEnabled,
          resizeTrace: resizeTrace.resizeTraceEnabled,
        };
        break;
      case "watchRender":
      case "watchFlicker": {
        const id = `${op.op}:${op.instance}`;
        const previous = previousWatched.get(id);
        const watched: Record<string, unknown> = {};
        for (const [key, value] of Object.entries(op.watched as Record<string, unknown>)) {
          const before = previous && Object.hasOwn(previous, key) ? previous[key] : undefined;
          const same = before !== undefined && JSON.stringify(before) === JSON.stringify(value);
          Object.defineProperty(watched, key, { value: same ? before : value, enumerable: true, writable: true, configurable: true });
        }
        current = hook(id);
        if (op.op === "watchRender") renderDebug.useRenderDebug(op.name, watched);
        else renderDebug.useFlickerDebug(op.name, watched);
        current = null;
        previousWatched.set(id, watched);
        break;
      }
      case "lifecycleHook": {
        const instance = hook(`lifecycle:${op.instance}`);
        if (instance.effects.length === 0) {
          current = instance;
          renderDebug.useLifecycleDebug(op.component, op.fields);
          current = null;
          instance.cleanups.push((instance.effects[0] as () => unknown)());
        }
        break;
      }
      case "lifecycleCleanup": {
        const instance = hooks.get(`lifecycle:${op.instance}`);
        if (instance && instance.cleanups.length > 0) {
          (instance.cleanups.pop() as () => void)();
          hooks.delete(`lifecycle:${op.instance}`);
        }
        break;
      }
      case "startupMark":
        if (op.detail === null) benchTrace.startupMark(op.stage);
        else benchTrace.startupMark(op.stage, op.detail);
        break;
      case "startupMarkOnce":
        if (op.detail === null) benchTrace.startupMarkOnce(op.stage);
        else benchTrace.startupMarkOnce(op.stage, op.detail);
        break;
      case "startupMarkProcessStart":
        benchTrace.startupMarkProcessStart();
        break;
      case "streamMark":
        benchTrace.streamMark(op.stage, op.text ?? undefined);
        break;
      case "beginStreamTrace":
        benchTrace.beginStreamTrace();
        break;
      case "inkOutputGenerated":
        benchTrace.traceInkOutputGenerated();
        break;
      case "frameTokens":
        benchTrace.traceFrameTokens(op.frame);
        break;
      case "benchFlush":
        benchTrace.flushBenchTrace();
        break;
      case "resize":
        if (op.fields === null) resizeTrace.traceResize(op.stage);
        else resizeTrace.traceResize(op.stage, op.fields);
        break;
      case "resizeGeneration":
        result = resizeTrace.getResizeGeneration();
        break;
      case "resizeFlush":
        resizeTrace.flushResizeTrace();
        break;
      case "perfStart":
        profiler.startSession(op.runId);
        break;
      case "perfMark":
        profiler.mark(op.label);
        break;
      case "perfInc":
        if (op.by === null) profiler.inc(op.counter);
        else profiler.inc(op.counter, op.by);
        break;
      case "perfAccumulate":
        profiler.accumulate(op.key, op.ms);
        break;
      case "perfMeta":
        profiler.setMeta(op.key, op.value);
        break;
      case "perfPersist": {
        const session = profiler.getSession();
        if (session) profiler.persistSession(session);
        result = session !== null;
        break;
      }
      case "perfSummary": {
        const session = profiler.getSession();
        result = session ? profiler.buildSummary(session) : null;
        break;
      }
      default:
        throw new Error(`unknown op ${op.op}`);
    }
    ops.push(result === undefined ? op : { ...op, result });
  }
  benchTrace.flushBenchTrace();
  resizeTrace.flushResizeTrace();
  const files = listFiles(dir);
  scenarios.push({ env, clock: clockStart, ops, files });
}

writeGolden("core", "perf_traces.json", { pid: 4242, scenarios });
process.exit(0);

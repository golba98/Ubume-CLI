/**
 * Key-sequence goldens for the composer: the real memoized `BottomComposer` mounted under the
 * reference's Ink inside a small owner that keeps the draft and the history as `src/app` does
 * (`SET_INPUT`, `HISTORY_UP`/`HISTORY_DOWN`, a submit that clears the draft), driven by
 * generated sequences of terminal reads: single keys, several keys in one read, every
 * shortcut of the keymap in legacy and kitty encodings, bracketed and unbracketed pastes split
 * at random places, mouse reports, Escape alone and followed by other keys, Ctrl+R searches,
 * Ctrl+X chords, file and command suggestion lists, undo and kill/yank.
 *
 * Time is virtual: `setTimeout`, `setInterval` and `Date.now` are replaced by a clock the
 * script moves by hand, so every timer the reference sets (Ink's Escape flush, the paste burst
 * settle, the raw-signal holds, the file-list debounce, the run timer, the status animation)
 * fires at an exact instant and the goldens do not depend on how fast this machine is. The
 * only real wait is for the file listing (a real `git ls-files` and directory walk) after its
 * debounce fired.
 *
 * After every step the golden records the frame, the draft, the cursor and the callbacks the
 * composer made, in order.
 */
import { mkdirSync, mkdtempSync, realpathSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { int, oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { assertWellFormed, PINNED_NOW } from "./input_model_corpus.ts";

// ── Virtual clock (installed before any reference module reads the time) ─────────────────────
const real = {
  setTimeout: globalThis.setTimeout,
  clearTimeout: globalThis.clearTimeout,
  setInterval: globalThis.setInterval,
  clearInterval: globalThis.clearInterval,
  setImmediate: globalThis.setImmediate,
};
let virtualNow = 0;
Date.now = () => PINNED_NOW + virtualNow;

interface Timer {
  id: number;
  due: number;
  seq: number;
  fn: (...args: unknown[]) => void;
  args: unknown[];
  every: number | null;
  delay: number;
  active: boolean;
}
const timers = new Map<number, Timer>();
let timerIds = 0;
let timerSeq = 0;
let onTimerFired: ((timer: Timer) => void) | null = null;

function handleFor(timer: Timer) {
  const handle = {
    ref: () => handle,
    unref: () => handle,
    hasRef: () => true,
    refresh: () => {
      timer.due = virtualNow + timer.delay;
      timer.seq = ++timerSeq;
      return handle;
    },
    close: () => {
      timers.delete(timer.id);
    },
    [Symbol.toPrimitive]: () => timer.id,
    __timer: timer,
  };
  return handle;
}

function schedule(fn: (...args: unknown[]) => void, ms: unknown, args: unknown[], every: boolean) {
  const raw = Number(ms);
  const delay = Number.isFinite(raw) && raw >= 1 ? Math.floor(raw) : 1;
  const timer: Timer = {
    id: ++timerIds,
    due: virtualNow + delay,
    seq: ++timerSeq,
    fn,
    args,
    every: every ? delay : null,
    delay,
    active: true,
  };
  timers.set(timer.id, timer);
  return handleFor(timer);
}

function cancel(handle: unknown) {
  const timer = (handle as { __timer?: Timer } | undefined)?.__timer;
  if (timer) {
    timer.active = false;
    timers.delete(timer.id);
  } else if (typeof handle === "number") {
    timers.delete(handle);
  }
}

function installClock() {
  // biome-ignore lint/suspicious/noExplicitAny: replacing the globals.
  const g = globalThis as any;
  g.setTimeout = (fn: (...a: unknown[]) => void, ms?: number, ...args: unknown[]) => schedule(fn, ms, args, false);
  g.setInterval = (fn: (...a: unknown[]) => void, ms?: number, ...args: unknown[]) => schedule(fn, ms, args, true);
  g.clearTimeout = cancel;
  g.clearInterval = cancel;
}
function uninstallClock() {
  // biome-ignore lint/suspicious/noExplicitAny: restoring the globals.
  const g = globalThis as any;
  g.setTimeout = real.setTimeout;
  g.setInterval = real.setInterval;
  g.clearTimeout = real.clearTimeout;
  g.clearInterval = real.clearInterval;
}

const immediate = () => new Promise<void>((resolve) => real.setImmediate(resolve));
const realSleep = (ms: number) => new Promise<void>((resolve) => real.setTimeout(resolve, ms));

// ── The reference ────────────────────────────────────────────────────────────────────────────
const { h, ink, React, THEMES } = await import("./panel_lib.ts");
const composerModule = await import(oracle("src/ui/chrome/BottomComposer.tsx"));
const terminalModule = await import(oracle("src/test/terminal.tsx"));
const layoutModule = await import(oracle("src/ui/layout.ts"));
const themeModule = await import(oracle("src/ui/theme.tsx"));
const sanitizeModule = await import(oracle("src/core/terminal/terminalSanitize.ts"));
const workspaceFiles = await import(oracle("src/core/workspace/workspaceFiles.ts"));

const random = rng(Number(process.env.COMPOSER_KEY_SEED ?? 0xc0_9e75));
const chance = (p: number) => random() < p;

// ── The workspace the `@` completion lists ───────────────────────────────────────────────────
const fixture = realpathSync(mkdtempSync(join(tmpdir(), "ubume-composer-files-")));
const FILES = [
  "README.md", "package.json", "tsconfig.json", "src/index.tsx", "src/app/App.tsx", "src/app/state/useRunRefs.ts",
  "src/ui/chrome/BottomComposer.tsx", "src/ui/chrome/composer/composerModel.ts", "src/ui/chrome/composer/useComposerInput.ts",
  "src/ui/input/inputBuffer.ts", "src/core/shared/text.ts", "docs/guide.md", "docs/architecture/overview.md",
  "日本語/ファイル.md", "a.ts", "ab.ts", "abc.ts", "scripts/build.mjs", "scripts/dev/run.ts", "tests/unit/input.test.ts",
];
for (const file of FILES) {
  const path = join(fixture, file);
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, "x\n");
}
const workspaceList: string[] = await workspaceFiles.listWorkspaceFiles(fixture);

// ── The key vocabulary ───────────────────────────────────────────────────────────────────────
const ESC = "\x1b";
const ctrl = (letter: string) => String.fromCharCode(letter.charCodeAt(0) - 96);
const kitty = (letter: string, modifier: number) => `${ESC}[${letter.charCodeAt(0)};${modifier}u`;
const LETTERS = "abcdefghijklmnopqrstuvwxyz";

const SHORTCUT_LETTERS = "abcefgklnopqrstuvwxy";
const SHORTCUTS: string[] = [];
for (const letter of SHORTCUT_LETTERS) {
  SHORTCUTS.push(ctrl(letter), kitty(letter, 5));
}
SHORTCUTS.push("\x1f", `${ESC}[95;5u`, `${ESC}[45;5u`, "\n", `${ESC}[106;5u`);
const META: string[] = [];
for (const letter of "bfpdxy") META.push(`${ESC}${letter}`, kitty(letter, 3));

const ARROWS = {
  up: [`${ESC}[A`, `${ESC}OA`, `${ESC}[1;1A`, `${ESC}[1;2A`, `${ESC}[1;5A`, `${ESC}[1;3A`],
  down: [`${ESC}[B`, `${ESC}OB`, `${ESC}[1;5B`, `${ESC}[1;2B`],
  right: [`${ESC}[C`, `${ESC}OC`, `${ESC}[1;5C`, `${ESC}[1;3C`, `${ESC}[1;2C`],
  left: [`${ESC}[D`, `${ESC}OD`, `${ESC}[1;5D`, `${ESC}[1;3D`, `${ESC}[1;2D`],
};
const HOMEEND = [`${ESC}[H`, `${ESC}[F`, `${ESC}[1~`, `${ESC}[4~`, `${ESC}[7~`, `${ESC}[8~`, `${ESC}OH`, `${ESC}OF`, `${ESC}[1;5H`, `${ESC}[1;5F`];
const ENTER = ["\r", "\r", "\r", `${ESC}[13u`, `${ESC}[13;2u`, `${ESC}[13;5u`, `${ESC}\r`, `${ESC}[27;2;13~`, `${ESC}[27;5;13~`, `${ESC}[13;3u`];
const DELETES = ["\x7f", "\x7f", "\x08", `${ESC}\x7f`, `${ESC}[3~`, `${ESC}[3;5~`, `${ESC}[3;2~`, `${ESC}[127u`, `${ESC}[127;5u`, `${ESC}[8u`];
const TABS = ["\t", `${ESC}[Z`, `${ESC}[1;2Z`, `${ESC}[9;2u`, `${ESC}[27;2;9~`, `${ESC}[9u`];
const PROVIDER = [`${ESC}\x10`, `${ESC}[112;7u`, `${ESC}[112;8u`, `${ESC}[112;3u`];
const MODEL = [`${ESC}[109;5u`, "\x0f", `${ESC}p`, "\r\x0d"];
const PAGES = [`${ESC}[5~`, `${ESC}[6~`, `${ESC}[2~`, `${ESC}[E`, `${ESC}[P`, `${ESC}OP`, `${ESC}[15~`, `${ESC}[1;5P`];
const MOUSE = [
  `${ESC}[<0;12;4M`, `${ESC}[<0;12;4m`, `${ESC}[<64;5;5M`, `${ESC}[<65;80;24M`, `${ESC}[<35;1;1M`, `${ESC}[M !!`,
  `${ESC}[<0;120;40M`, `${ESC}[<2;3;7M`,
];
const BRACKET_OPEN = `${ESC}[200~`;
const BRACKET_CLOSE = `${ESC}[201~`;

const WORDS = [
  "hello", "world", "git status", "/model", "/mo", "/", "/p", "/provider", "/providers", "/clear", "/help", "@", "@s", "@src",
  "@src/ui", "@a", "@ab", "@日", "@zzz", "look at @src/app", "x", "yz", " ", "  ", "é", "é", "字", "日本語", "😀", "👩🏽‍💻", "🇯🇵",
  "tab\tstop", "a b c d e f", "foo_bar", "end.", "Q", "[Pasted Content 1,000 chars]", "[File: a.ts]", "ǅ", "ΣΑΣ", "ｆｕｌｌ",
];
const LONG_WORDS = [
  "the quick brown fox jumps over the lazy dog and keeps running through the long field ",
  "字".repeat(40), "x".repeat(150), "word ".repeat(30), "日本語のテキスト ".repeat(12), "😀".repeat(35),
];

const WAITS = [0, 0, 0, 0, 0, 0, 1, 5, 11, 12, 13, 19, 20, 21, 31, 32, 33, 63, 64, 65, 99, 100, 101, 150, 300, 599, 601, 700, 1000, 2500, 6000, 16000];
const FILE_WAITS = [0, 0, 120, 150, 300];

interface Step {
  write?: string;
  wait: number;
  props?: Record<string, unknown>;
  blocked?: boolean;
}

function typed(): string {
  return pick(random, WORDS);
}

/** One or more steps that make up one "action" of the user. */
function action(files: boolean): Step[] {
  const waits = files && chance(0.5) ? FILE_WAITS : WAITS;
  const wait = () => pick(random, waits);
  const one = (write: string, w = wait()): Step[] => [{ write, wait: w }];
  const roll = random();
  if (roll < 0.2) return one(typed());
  if (roll < 0.26) return one(typed() + pick(random, ENTER));
  if (roll < 0.33) return one(pick(random, ARROWS.left.concat(ARROWS.right)));
  if (roll < 0.38) return one(pick(random, ARROWS.up.concat(ARROWS.down)));
  if (roll < 0.41) return one(pick(random, HOMEEND));
  if (roll < 0.47) return one(pick(random, ENTER));
  if (roll < 0.53) return one(pick(random, DELETES));
  if (roll < 0.58) return one(pick(random, TABS));
  if (roll < 0.7) return one(pick(random, SHORTCUTS));
  if (roll < 0.74) return one(pick(random, META));
  if (roll < 0.77) return one(pick(random, PROVIDER.concat(MODEL)));
  if (roll < 0.79) return one(pick(random, PAGES));
  if (roll < 0.82) {
    // A mouse report, whole or split across reads.
    const report = pick(random, MOUSE);
    if (chance(0.5) || report.length < 4) return one(report);
    const cut = int(random, 1, report.length - 1);
    return [{ write: report.slice(0, cut), wait: pick(random, [0, 1, 5, 31, 33]) }, { write: report.slice(cut), wait: wait() }];
  }
  if (roll < 0.85) {
    // Escape alone, then maybe something else.
    const steps: Step[] = [{ write: ESC, wait: pick(random, [0, 19, 20, 21, 25, 60, 150]) }];
    // Ink drops the focus on Escape; Tab gives it back (the application does not).
    if (chance(0.55)) steps.push({ write: pick(random, ["\t", `${ESC}[Z`]), wait: pick(random, [0, 5, 21]) });
    if (chance(0.6)) steps.push(...action(files).slice(0, 2));
    return steps;
  }
  if (roll < 0.88) {
    // Ctrl+R search with typed letters, cycling and leaving.
    const steps: Step[] = [{ write: pick(random, [ctrl("r"), kitty("r", 5)]), wait: wait() }];
    const count = int(random, 0, 4);
    for (let i = 0; i < count; i++) {
      const roll2 = random();
      steps.push({
        write: roll2 < 0.55 ? pick(random, ["g", "i", "t", "n", "p", "e", "s", " ", "x", "é"]) : roll2 < 0.7 ? ctrl("r") : roll2 < 0.8 ? "\x7f" : roll2 < 0.9 ? "\r" : ESC,
        wait: wait(),
      });
    }
    return steps;
  }
  if (roll < 0.91) {
    // Ctrl+X chord: Ctrl+S sends, anything else disarms.
    return [{ write: ctrl("x"), wait: wait() }, { write: chance(0.5) ? ctrl("s") : pick(random, ["a", "\r", ESC, ctrl("x")]), wait: wait() }];
  }
  if (roll < 0.94) {
    // Several keys in one read.
    const count = int(random, 2, 6);
    let chunk = "";
    for (let i = 0; i < count; i++) {
      const pool = [typed(), pick(random, SHORTCUTS), pick(random, ARROWS.left), pick(random, ARROWS.right), pick(random, DELETES), pick(random, ENTER), pick(random, HOMEEND), pick(random, META), pick(random, ARROWS.up), "a", "bc"];
      chunk += pick(random, pool);
    }
    return one(chunk);
  }
  if (roll < 0.985) {
    // A paste: bracketed or not, small or large, split at random places.
    const body = chance(0.35)
      ? pick(random, LONG_WORDS).repeat(chance(0.25) ? int(random, 8, 20) : 1)
      : chance(0.5)
        ? `${typed()}\n${typed()}\r\n${typed()}`
        : typed() + typed();
    const bracketed = chance(0.6);
    const text = bracketed ? BRACKET_OPEN + body + BRACKET_CLOSE : body;
    const chars = Array.from(text);
    const pieces: string[] = [];
    const cuts = chance(0.4) ? 0 : int(random, 1, 4);
    let from = 0;
    const points = Array.from({ length: cuts }, () => int(random, 1, Math.max(1, chars.length - 1))).sort((a, b) => a - b);
    for (const point of points) {
      pieces.push(chars.slice(from, point).join(""));
      from = point;
    }
    pieces.push(chars.slice(from).join(""));
    return pieces.filter((piece) => piece.length > 0).map((piece, index, all) => ({
      write: piece,
      wait: index === all.length - 1 ? pick(random, [0, 11, 12, 13, 30, 150, 300]) : pick(random, [0, 0, 1, 5, 11, 12, 13, 20]),
    }));
  }
  return one(typed());
}

// ── The sequences ────────────────────────────────────────────────────────────────────────────
const SIZES: [number, number][] = [[100, 22], [80, 24], [120, 40], [60, 20], [40, 12], [200, 60], [20, 8], [101, 30], [139, 30], [140, 30]];
const UI_STATES = [
  { kind: "IDLE" }, { kind: "IDLE" }, { kind: "IDLE" }, { kind: "IDLE" }, { kind: "IDLE" },
  { kind: "THINKING", turnId: 1 }, { kind: "RESPONDING", turnId: 1 }, { kind: "AWAITING_USER_ACTION", turnId: 2, question: "Need Redis?" },
  { kind: "ERROR", turnId: 3, message: "Boom" }, { kind: "ANSWER_VISIBLE", turnId: 1 },
  { kind: "THINKING", turnId: 1 }, { kind: "THINKING", turnId: 1 }, { kind: "SHELL_RUNNING", shellId: 7 },
];
const HISTORIES = [
  [], [], ["git status", "npm test", "echo hi"], ["git log --oneline", "ship it 🚀", "GIT push", "ΣΑΣ", "字字", "git status", "git stash", "npm run build", "git commit"],
];
const INITIAL_DRAFTS = ["", "", "", "hello world", "line one\nline two\nline three", "/mo", "/", "@sr", "look at @", "字字字 emoji 😀 é", "x".repeat(120), "1\n2\n3\n4\n5\n6\n7\n8",
  "[Pasted Content 22,703 chars]⁣︁︂⁣ and text", "a b c d e f g"];

interface Config {
  cols: number;
  rows: number;
  theme: string;
  uiState: Record<string, unknown>;
  history: string[];
  files: boolean;
  value: string;
  cursor: number;
  queueCount: number;
  mode: string;
  model: string;
  externalCliStatus?: string;
  activeProviderId: string;
  showBusyLoader: boolean;
}

function newConfig(index: number): Config {
  const [cols, rows] = pick(random, SIZES);
  const value = pick(random, INITIAL_DRAFTS);
  const offsets = Array.from(value).reduce<number[]>((all, char) => [...all, all[all.length - 1]! + char.length], [0]);
  const uiState = pick(random, UI_STATES);
  return {
    cols,
    rows,
    theme: THEMES[index % THEMES.length]!,
    uiState,
    history: pick(random, HISTORIES),
    files: chance(0.45),
    value,
    cursor: chance(0.5) ? value.length : pick(random, offsets),
    queueCount: chance(0.15) ? int(random, 1, 3) : 0,
    mode: pick(random, ["", "auto-edit", "suggest"]),
    model: "gpt-5.4",
    externalCliStatus: chance(0.5) ? pick(random, ["idle", "starting", "ready"]) : undefined,
    activeProviderId: pick(random, ["", "openai", "anthropic", "google"]),
    showBusyLoader: chance(0.7),
  };
}

const PROP_CHANGES: Record<string, unknown>[] = [
  { uiState: { kind: "THINKING", turnId: 4 } }, { uiState: { kind: "IDLE" } }, { uiState: { kind: "RESPONDING", turnId: 4 } },
  { uiState: { kind: "AWAITING_USER_ACTION", turnId: 5, question: "Need Redis?" } }, { uiState: { kind: "ERROR", turnId: 5, message: "Boom" } },
  { queueCount: 2 }, { queueCount: 0 }, { queuePaused: true }, { permissionPending: true }, { permissionPending: false },
  { inputEnabled: false }, { inputEnabled: true }, { interruptHint: "stopping" }, { interruptHint: "confirm-exit" }, { interruptHint: null },
];

// ── Driving ──────────────────────────────────────────────────────────────────────────────────
// biome-ignore lint/suspicious/noExplicitAny: reference modules are untyped here.
type Any = any;

async function flush(terminal: Any) {
  for (let i = 0; i < 4; i++) await immediate();
  await terminal.instance.waitUntilRenderFlush();
  for (let i = 0; i < 2; i++) await immediate();
}

/** Moves the virtual clock forward by `ms`, firing timers due on the way in order. */
async function advance(terminal: Any, ms: number, state: { listed: boolean }) {
  const target = virtualNow + ms;
  for (;;) {
    let next: Timer | null = null;
    for (const timer of timers.values()) {
      if (!timer.active || timer.due > target) continue;
      if (!next || timer.due < next.due || (timer.due === next.due && timer.seq < next.seq)) next = timer;
    }
    if (!next) break;
    virtualNow = Math.max(virtualNow, next.due);
    if (next.every !== null) {
      next.due = virtualNow + next.every;
      next.seq = ++timerSeq;
    } else {
      next.active = false;
      timers.delete(next.id);
    }
    onTimerFired?.(next);
    const before = terminal.output().length;
    // biome-ignore lint/suspicious/noExplicitAny: user callbacks.
    (next.fn as any)(...next.args);
    await flush(terminal);
    if (state.listed) {
      // The file listing runs for real (git, then a directory walk): wait for the render
      // its answer causes, however long that takes on this machine.
      uninstallClock();
      let waited = 0;
      while (terminal.output().length === before && waited < 5000) {
        await realSleep(4);
        waited += 4;
      }
      if (waited >= 5000) console.log("composer_keys: file listing never answered");
      installClock();
      await flush(terminal);
      state.listed = false;
    }
  }
  virtualNow = target;
}

/** Virtual time a sequence may run, kept below the 5 s status-label change. */
const MAX_VIRTUAL_MS = 4800;
/** Wide terminals fit the longest label, so their sequences may run through the 15 s mark. */
const WIDE_VIRTUAL_MS = 40000;
let sequenceIndex = 0;
const sequences: unknown[] = [];

async function runSequence(config: Config, steps: Step[]) {
  const log: unknown[] = [];
  const blocked = { current: false };
  let setExtra: (patch: Record<string, unknown>) => void = () => undefined;
  const { Composer } = { Composer: composerModule.MemoizedBottomComposer };

  const Owner = () => {
    const [session, setSession] = React.useState({
      value: config.value, cursor: config.cursor, history: config.history, historyIndex: -1, historyDraft: null as null | { value: string; cursor: number },
    });
    const [extra, setExtraState] = React.useState<Record<string, unknown>>({});
    setExtra = (patch: Record<string, unknown>) => setExtraState((current: Record<string, unknown>) => ({ ...current, ...patch }));
    const call = (name: string) => React.useCallback((...args: unknown[]) => { log.push([name, ...args]); }, []);
    const onChangeInput = React.useCallback((value: string, nextCursor: number) => {
      log.push(["change", value, nextCursor]);
      const safe = sanitizeModule.sanitizeTerminalInput(value);
      setSession((s: Any) => ({ ...s, value: safe, cursor: Math.max(0, Math.min(Math.min(nextCursor, safe.length), safe.length)) }));
    }, []);
    const onSubmit = React.useCallback(() => {
      log.push(["submit"]);
      setSession((s: Any) => ({
        ...s,
        history: s.value.trim() ? [s.value, ...s.history.filter((entry: string) => entry !== s.value)].slice(0, 50) : s.history,
        value: "", cursor: 0, historyIndex: -1, historyDraft: null,
      }));
    }, []);
    const onHistoryUp = React.useCallback(() => {
      log.push(["history-up"]);
      setSession((s: Any) => {
        if (s.history.length === 0) return s;
        const nextIndex = Math.min(s.historyIndex + 1, s.history.length - 1);
        const nextValue = s.history[nextIndex] ?? "";
        return { ...s, historyDraft: s.historyIndex === -1 ? { value: s.value, cursor: s.cursor } : s.historyDraft, historyIndex: nextIndex, value: nextValue, cursor: nextValue.length };
      });
    }, []);
    const onHistoryDown = React.useCallback(() => {
      log.push(["history-down"]);
      setSession((s: Any) => {
        if (s.historyIndex <= 0) {
          return { ...s, historyIndex: -1, value: s.historyDraft?.value ?? "", cursor: s.historyDraft?.cursor ?? 0, historyDraft: null };
        }
        const nextIndex = s.historyIndex - 1;
        const nextValue = s.history[nextIndex] ?? "";
        return { ...s, historyIndex: nextIndex, value: nextValue, cursor: nextValue.length };
      });
    }, []);
    const onRegisterPaste = React.useCallback((label: string, content: string) => { log.push(["register-paste", label, content]); }, []);
    const onRegisterFile = React.useCallback((token: string, path: string) => { log.push(["register-file", token, path]); }, []);
    const callbacks = {
      onPasteImage: call("paste-image"), onInterrupt: call("interrupt"), onRedraw: call("redraw"), onTranscript: call("transcript"),
      onExternalEditor: call("external-editor"), onSendNow: call("send-now"), onCancel: call("cancel"),
      onOpenProviderPicker: call("provider-picker"), onOpenModelPicker: call("model-picker"), onCycleMode: call("cycle-mode"), onQuit: call("quit"),
    };
    const snapshot = layoutModule.createLayoutSnapshot(config.cols, config.rows);
    const props: Record<string, unknown> = {
      layout: snapshot,
      width: layoutModule.getContentWidth(config.cols),
      uiState: config.uiState,
      themeName: config.theme,
      mode: config.mode,
      model: config.model,
      reasoningLevel: "high",
      showContext: true,
      tokensUsed: 1200,
      activeProviderId: config.activeProviderId,
      externalCliStatus: config.externalCliStatus,
      showBusyLoader: config.showBusyLoader,
      queueCount: config.queueCount,
      workspaceRoot: config.files ? fixture : undefined,
      inputBlocked: blocked,
      value: session.value,
      cursor: session.cursor,
      history: session.history,
      onChangeInput, onSubmit, onHistoryUp, onHistoryDown, onRegisterPaste, onRegisterFile, ...callbacks,
      ...extra,
    };
    // The reference harness records what the composer was last given.
    ownerValue.value = session.value;
    ownerValue.cursor = session.cursor;
    return h(Composer, props);
  };
  const ownerValue = { value: config.value, cursor: config.cursor };

  const state = { listed: false };
  onTimerFired = (timer) => {
    if (timer.delay === 100 && timer.every === null && config.files) state.listed = true;
  };
  virtualNow = 0;
  timers.clear();
  installClock();
  const root = h(themeModule.ThemeProvider, { theme: "dark" }, h(Owner));
  const terminal = terminalModule.createTestTerminal(root, { columns: config.cols, rows: config.rows });
  await flush(terminal);
  await advance(terminal, 0, state);
  const initial = { frame: terminal.lastFrame(), value: ownerValue.value, cursor: ownerValue.cursor, calls: log.splice(0) };
  const recorded: unknown[] = [];
  for (const step of steps) {
    // The reference reuses Yoga sizes cached from an earlier, shorter status label when the
    // label grows past its box at the 5 s mark (one cell more of text, no ellipsis); the
    // Rust layout is computed afresh. Sequences stay below that mark.
    step.wait = Math.max(0, Math.min(step.wait, (config.cols >= 120 ? WIDE_VIRTUAL_MS : MAX_VIRTUAL_MS) - virtualNow));
    if (step.props) {
      setExtra(step.props);
      await flush(terminal);
    }
    if (step.blocked !== undefined) blocked.current = step.blocked;
    if (step.write !== undefined) {
      terminal.stdin.write(step.write);
      await flush(terminal);
    }
    await advance(terminal, step.wait, state);
    await flush(terminal);
    recorded.push({ ...step, frame: terminal.lastFrame(), value: ownerValue.value, cursor: ownerValue.cursor, calls: log.splice(0) });
  }
  uninstallClock();
  timers.clear();
  onTimerFired = null;
  await terminal.dispose();
  sequences.push({ index: sequenceIndex++, config: { ...config, workspaceRoot: config.files ? "<fixture>" : null }, initial, steps: recorded });
}

// ── Corpus ───────────────────────────────────────────────────────────────────────────────────
const SEQUENCES = Number(process.env.COMPOSER_KEY_SEQUENCES ?? 900);
const started = Date.now;
for (let index = 0; index < SEQUENCES; index++) {
  const config = newConfig(index);
  const steps: Step[] = [];
  const target = int(random, 5, 16);
  while (steps.length < target) {
    if (chance(0.06)) {
      steps.push({ props: pick(random, PROP_CHANGES), wait: pick(random, [0, 0, 150, 1000]) });
      continue;
    }
    if (chance(0.03)) {
      steps.push({ blocked: chance(0.5), wait: 0 });
      continue;
    }
    steps.push(...action(config.files));
  }
  await runSequence(config, steps);
  if (index % 40 === 39) console.log(`composer_keys: ${index + 1}/${SEQUENCES}`);
}
void started;

assertWellFormed(sequences);

// Split so that no golden file passes 4 MB.
const files: unknown[][] = [[]];
let size = 0;
for (const item of sequences) {
  const bytes = Buffer.byteLength(JSON.stringify(item));
  if (size + bytes > 2_500_000) {
    files.push([]);
    size = 0;
  }
  files.at(-1)!.push(item);
  size += bytes;
}
files.forEach((part, index) =>
  writeGolden("ui", `composer_keys_${index}.json`, { runtime: runtimeInfo(), epoch: PINNED_NOW, workspaceFiles: workspaceList, part: index, parts: files.length, sequences: part }),
);
console.log(`composer_keys: ${sequences.length} sequences in ${files.length} files`);
process.exit(0);

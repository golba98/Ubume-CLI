/**
 * Tracks intended terminal titles and applies/restores title sequences across lifecycle changes.
 */

import { StringDecoder } from "node:string_decoder";
import {
  APP_NAME,
  formatTerminalTitlePath,
  type TerminalTitleMode,
} from "../../config/settings.js";
import { createDebugLog } from "../perf/debugLog.js";
import * as renderDebug from "../perf/renderDebug.js";
import { resolveUbumeDebugLogPath } from "../workspace/appData.js";

const DEFAULT_TERMINAL_TITLE = APP_NAME;

// ─── Constants & diagnostics ──────────────────────────────────────────────────

const DEBUG_TERMINAL_TITLE = Boolean(process.env["UBUME_DEBUG_TERMINAL_TITLE"]);

/**
 * Longest pending (unterminated) title sequence a stream stripper carries between chunks.
 * Longer pending text cannot be a real title, so it is released as ordinary output; this
 * bounds both carryover memory and rescanning. Complete strings are scanned in linear time
 * and are never truncated.
 */
const MAX_PENDING_TITLE_SEQUENCE_LENGTH = 65536;

// Returns start match of the next ESC]0;/1;/2; or C1 0x9d 0;/1;/2; header at/after `from`, or null.
function findNextOscTitleStart(
  text: string,
  from: number,
): { index: number; headerLen: number; oscCode: number } | null {
  for (let i = from; i < text.length; i++) {
    const ch = text.charCodeAt(i);
    if (
      ch === 0x1b &&
      i + 3 < text.length &&
      text.charCodeAt(i + 1) === 0x5d &&
      (text.charCodeAt(i + 2) === 0x30 ||
        text.charCodeAt(i + 2) === 0x31 ||
        text.charCodeAt(i + 2) === 0x32) &&
      text.charCodeAt(i + 3) === 0x3b
    ) {
      return { index: i, headerLen: 4, oscCode: text.charCodeAt(i + 2) };
    }
    if (
      ch === 0x9d &&
      i + 2 < text.length &&
      (text.charCodeAt(i + 1) === 0x30 ||
        text.charCodeAt(i + 1) === 0x31 ||
        text.charCodeAt(i + 1) === 0x32) &&
      text.charCodeAt(i + 2) === 0x3b
    ) {
      return { index: i, headerLen: 3, oscCode: text.charCodeAt(i + 1) };
    }
  }
  return null;
}

// Finds the first BEL (0x07), C1 ST (0x9c), or ST (ESC \) at/after `from`.
// Returns { contentEnd: terminator-start, seqEnd: after-terminator } or null.
function findOscSequenceEnd(
  text: string,
  from: number,
): { contentEnd: number; seqEnd: number } | null {
  for (let i = from; i < text.length; i++) {
    const ch = text.charCodeAt(i);
    if (ch === 0x07 || ch === 0x9c) return { contentEnd: i, seqEnd: i + 1 };
    if (ch === 0x1b && i + 1 < text.length && text.charCodeAt(i + 1) === 0x5c)
      return { contentEnd: i, seqEnd: i + 2 };
  }
  return null;
}

// Returns the start of the first unterminated OSC 0/1/2 sequence or trailing partial opener prefix.
function findIncompleteOscTitleStart(text: string): number {
  let pos = 0;
  while (pos < text.length) {
    const start = findNextOscTitleStart(text, pos);
    if (!start) break;
    const term = findOscSequenceEnd(text, start.index + start.headerLen);
    if (term === null) return start.index;
    pos = term.seqEnd;
  }

  for (const suffixLen of [3, 2, 1]) {
    if (text.length - pos < suffixLen) continue;
    const tail = text.slice(text.length - suffixLen);
    if (
      tail === "\u001b]0" ||
      tail === "\u001b]1" ||
      tail === "\u001b]2" ||
      tail === "\u001b]" ||
      tail === "\u001b" ||
      tail === "\u009d0" ||
      tail === "\u009d1" ||
      tail === "\u009d2" ||
      tail === "\u009d"
    ) {
      return text.length - suffixLen;
    }
  }
  return -1;
}

const TERMINAL_TITLE_DEBUG_LOG_PATH =
  process.env["UBUME_TERMINAL_TITLE_DEBUG_FILE"]?.trim() ||
  process.env["UBUME_RENDER_DEBUG_FILE"]?.trim() ||
  resolveUbumeDebugLogPath();

let terminalTitleLifecycleState = "unknown";

function debugLog(msg: string): void {
  if (DEBUG_TERMINAL_TITLE) {
    writeTerminalTitleDebugRecord({ event: "debug", message: msg });
  }
}

function writeTerminalTitleDebugRecord(fields: Record<string, unknown>): void {
  if (!DEBUG_TERMINAL_TITLE) return;
  try {
    terminalTitleLog(
      JSON.stringify({
        ts: Date.now(),
        pid: process.pid,
        lifecycleState: terminalTitleLifecycleState,
        ...fields,
      }) + "\n",
    );
  } catch {
    // Diagnostics must never disturb the TUI.
  }
}

// ─── Title write helpers ──────────────────────────────────────────────────────

let lastWrittenTerminalTitle = "";
let intendedTerminalTitle = DEFAULT_TERMINAL_TITLE;

/** FOR TESTING ONLY: Reset the cached title. */
export function __resetTerminalTitleCache() {
  lastWrittenTerminalTitle = "";
  intendedTerminalTitle = DEFAULT_TERMINAL_TITLE;
}

/** Updates diagnostic lifecycle context for title writes; does not emit title sequences. */
export function setTerminalTitleLifecycleState(state: string): void {
  terminalTitleLifecycleState = state;
}

interface TerminalTitleOptions {
  force?: boolean;
  /** Optional custom write function, e.g. for testing or using a specific stdout/stderr instance. */
  write?: (chunk: string) => void;
  reason?: string;
}

function looksLikeRawWindowsPath(title: string): boolean {
  return /^[a-zA-Z]:[\\/]/.test(title.trim()) || /^\\\\/.test(title.trim());
}

/** Normalizes an absent/blank title to the established Ubume default. */
export function normalizeTerminalTitle(title: string | null | undefined): string {
  const cleanTitle = sanitizeTerminalTitle(title ?? "");
  if (!cleanTitle || looksLikeRawWindowsPath(cleanTitle)) {
    return DEFAULT_TERMINAL_TITLE;
  }
  return cleanTitle;
}

/** Records the normalized intended title and writes it through the deduplicating title writer. */
export function setIntendedTerminalTitle(
  title: string | null | undefined,
  options?: TerminalTitleOptions,
): string {
  intendedTerminalTitle = normalizeTerminalTitle(title);
  writeUbumeTerminalTitle(intendedTerminalTitle, {
    ...options,
    reason: options?.reason ?? "set-intended-title",
  });
  return intendedTerminalTitle;
}

/** Reads the cached intended title without touching the terminal. */
export function getIntendedTerminalTitle(): string {
  return intendedTerminalTitle;
}

/** Attempts to reapply the intended title through the same guarded/cached write boundary. */
export function reassertIntendedTerminalTitle(options?: TerminalTitleOptions): void {
  writeUbumeTerminalTitle(intendedTerminalTitle, {
    force: true,
    ...options,
    reason: options?.reason ?? "reassert-intended-title",
  });
}

/** Writes a sanitized Ubume title using the configured stream and cache controls. */
export function writeUbumeTerminalTitle(title: string, options?: TerminalTitleOptions) {
  const cleanTitle = normalizeTerminalTitle(title);

  if (!options?.force && cleanTitle === lastWrittenTerminalTitle) {
    debugLog(`skipped title="${cleanTitle}" reason=${options?.reason ?? "unknown"} (unchanged)`);
    return;
  }

  lastWrittenTerminalTitle = cleanTitle;

  const sequence = buildTerminalTitleSequence(cleanTitle);
  renderDebug.traceTerminalWrite(
    "stdout",
    `terminalTitle:${options?.reason ?? "unknown"}`,
    sequence,
  );
  writeTerminalTitleDebugRecord({
    event: "ubumeTitleWrite",
    title: cleanTitle,
    reason: options?.reason ?? "unknown",
    force: !!options?.force,
    bytes: Buffer.byteLength(sequence),
  });

  if (options?.write) {
    options.write(sequence);
    debugLog(
      `write(custom) title="${cleanTitle}" force=${!!options?.force} reason=${options?.reason ?? "unknown"}`,
    );
    return;
  }

  const stdoutIsTTY = Boolean(process.stdout?.isTTY);
  const stderrIsTTY = Boolean(process.stderr?.isTTY);

  debugLog(
    `writeUbumeTerminalTitle("${cleanTitle}") force=${!!options?.force} reason=${options?.reason ?? "unknown"} stdoutIsTTY=${stdoutIsTTY} stderrIsTTY=${stderrIsTTY}`,
  );

  if (stderrIsTTY) {
    process.stderr.write(sequence);
    debugLog(`write(stderr) sequence length=${sequence.length}`);
  } else if (stdoutIsTTY) {
    process.stdout.write(sequence);
    debugLog(`write(stdout) sequence length=${sequence.length}`);
  } else {
    // Fallback if neither is explicitly a TTY but we might still be in a terminal (e.g. Bun quirk)
    process.stdout.write(sequence);
    debugLog(`write(stdout-fallback) sequence length=${sequence.length} (no TTY detected)`);
  }
}

/** Compatibility entry point for the guarded Ubume title writer. */
export function setTerminalTitle(title: string, options?: TerminalTitleOptions) {
  writeUbumeTerminalTitle(title, options);
}

/**
 * Pure mapper that converts terminal title mode and workspace into a displayable string.
 */
export function computeTerminalTitle(options: {
  terminalTitleMode: "dir" | "name" | "simple";
  workspaceName?: string;
  appName?: string;
}) {
  const appName = options.appName || APP_NAME;

  if (options.terminalTitleMode === "dir") {
    return options.workspaceName || appName;
  }

  return appName;
}

// ─── Sequence stripping ───────────────────────────────────────────────────────

interface TerminalTitleSequenceTraceContext {
  source: string;
  stream: "stdout" | "stderr" | "unknown";
  origin: "ubume" | "child" | "shell" | "codex-cli" | "unknown";
  action?: "observed" | "stripped" | "allowed";
  lifecycleState?: string;
}

/**
 * Records detected OSC title sequences with source/ownership context when title diagnostics are
 * enabled.
 */
export function traceTerminalTitleSequences(
  input: Buffer | string,
  context: TerminalTitleSequenceTraceContext,
): boolean {
  const text = Buffer.isBuffer(input) ? input.toString("utf8") : input;
  if (!text) return false;

  let found = false;
  let pos = 0;

  while (pos < text.length) {
    const start = findNextOscTitleStart(text, pos);
    if (!start) break;
    const term = findOscSequenceEnd(text, start.index + start.headerLen);
    if (term === null) break; // unterminated — nothing to trace

    found = true;
    const title = text.slice(start.index + start.headerLen, term.contentEnd);
    const osc = start.oscCode === 0x32 ? "OSC 2" : start.oscCode === 0x31 ? "OSC 1" : "OSC 0";
    writeTerminalTitleDebugRecord({
      event: "terminalTitleSequence",
      source: context.source,
      stream: context.stream,
      origin: context.origin,
      action: context.action ?? "observed",
      lifecycleState: context.lifecycleState ?? terminalTitleLifecycleState,
      osc,
      title,
      containsWindowsSystem: title.toLowerCase().includes("c:\\windows\\system"),
      bytes: Buffer.byteLength(text.slice(start.index, term.seqEnd)),
    });

    pos = term.seqEnd;
  }

  return found;
}

/** Removes complete OSC title sequences from a complete string. */
export function stripTerminalTitleSequences(input: string): string {
  const text = input;
  if (!text) return "";

  let result = "";
  let pos = 0;

  while (pos < text.length) {
    const start = findNextOscTitleStart(text, pos);
    if (!start) {
      result += text.slice(pos);
      break;
    }
    result += text.slice(pos, start.index);
    const term = findOscSequenceEnd(text, start.index + start.headerLen);
    if (term === null) {
      result += text.slice(start.index);
      break;
    } // unterminated: pass through unchanged
    pos = term.seqEnd;
  }

  return result;
}

/**
 * Removes complete title sequences from one chunk; use the stateful stripper when sequences may
 * span chunks.
 */
export function stripTerminalTitleSequencesFromChunk(chunk: Buffer | string): string {
  return stripTerminalTitleSequences(Buffer.isBuffer(chunk) ? chunk.toString("utf8") : chunk);
}

// Each stripper maintains a carryover buffer so that a title escape sequence
// split across two Node `data` events is still detected and stripped correctly.
/**
 * Buffers split OSC title sequences across chunks; flush pending sequence text at EOF.
 * Buffer chunks are decoded with a streaming UTF-8 decoder, so a multibyte character split
 * across reads is reassembled instead of becoming U+FFFD.
 */
export function createTerminalTitleSequenceStripper(context: TerminalTitleSequenceTraceContext): {
  process(chunk: Buffer | string): string;
  flush(): string;
} {
  let carryover = "";
  const decoder = new StringDecoder("utf8");

  const strip = (text: string): string => {
    if (!text) return "";
    const found = traceTerminalTitleSequences(text, { ...context, action: "stripped" });
    return found ? stripTerminalTitleSequences(text) : text;
  };

  return {
    process(chunk: Buffer | string): string {
      const text = Buffer.isBuffer(chunk) ? decoder.write(chunk) : chunk;
      const input = carryover + text;
      carryover = "";

      const incompleteStart = findIncompleteOscTitleStart(input);
      if (
        incompleteStart !== -1 &&
        input.length - incompleteStart <= MAX_PENDING_TITLE_SEQUENCE_LENGTH
      ) {
        carryover = input.slice(incompleteStart);
        return strip(input.slice(0, incompleteStart));
      }

      return strip(input);
    },

    flush(): string {
      const remaining = carryover + decoder.end();
      carryover = "";
      return strip(remaining);
    },
  };
}

/** Applies title-sequence filtering/diagnostics at the shared terminal write boundary. */
export function writeGuardedTerminalOutput(
  write: (chunk: string) => boolean | void,
  chunk: Buffer | string,
  context: TerminalTitleSequenceTraceContext,
): boolean {
  const text = Buffer.isBuffer(chunk) ? chunk.toString("utf8") : chunk;
  if (context.action === "allowed") {
    return write(text) !== false;
  }
  const found = traceTerminalTitleSequences(text, { ...context, action: "stripped" });
  const safeText = found ? stripTerminalTitleSequences(text) : text;
  if (!safeText) return true;
  return write(safeText) !== false;
}

/** Replaces control characters and BiDi overrides cleanly before constructing sequences. */
export function sanitizeTerminalTitle(title: string): string {
  return title
    .replace(/\u001b/g, "")
    .replace(/[\u0000-\u001f\u007f-\u009f]/g, " ")
    .replace(/[\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/g, "")
    .trim();
}

/** Builds sanitized OSC title sequences without writing them. */
export function buildTerminalTitleSequence(title: string): string {
  const safeTitle = normalizeTerminalTitle(title);
  // \x1b]0; sets both icon name and window title.
  // \x1b]2; sets window title.
  // We use both for compatibility.
  return `\x1b]0;${safeTitle}\x07\x1b]2;${safeTitle}\x07`;
}

/** Formats the title setting's display label. */
export function formatTerminalTitleLabel(
  workspaceRoot: string,
  terminalTitleMode: TerminalTitleMode,
): string {
  return formatTerminalTitlePath(workspaceRoot, terminalTitleMode);
}

/** Resolves title text for the configured mode and workspace. */
export function deriveTerminalTitle(
  workspaceRoot: string,
  terminalTitleMode: TerminalTitleMode,
): string {
  return formatTerminalTitlePath(workspaceRoot, terminalTitleMode) || DEFAULT_TERMINAL_TITLE;
}

/** Write the title sequence to stdout to (re-)assert the window title. */
export function reassertTerminalTitle(
  title: string = DEFAULT_TERMINAL_TITLE,
  write: (chunk: string) => void = (chunk) => {
    process.stdout.write(chunk);
  },
): void {
  write(buildTerminalTitleSequence(title));
}

const terminalTitleLog = createDebugLog(() => DEBUG_TERMINAL_TITLE, TERMINAL_TITLE_DEBUG_LOG_PATH, {
  createParent: true,
});

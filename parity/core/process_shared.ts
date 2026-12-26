/**
 * Goldens for `core/shared/clipboard.ts`, `core/shared/githubDiagnostics.ts` (the pure
 * parts) and `core/terminal/externalEditor.ts` (`editorCommand`).
 *
 * Clipboard commands are fakes that answer from the case; nothing real is launched. The
 * macOS image bridge writes through a real temporary folder, whose path is replaced by
 * `<tmp>` in the golden.
 */
import { existsSync, writeFileSync } from "node:fs";
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";

const root = isolate();
process.env.TMPDIR = `${root}/tmp`;
(await import("node:fs")).mkdirSync(process.env.TMPDIR, { recursive: true });

const clipboard = await import(oracle("src/core/shared/clipboard.ts"));
const github = await import(oracle("src/core/shared/githubDiagnostics.ts"));
const editor = await import(oracle("src/core/terminal/externalEditor.ts"));

const random = rng(5252026);

// ─── OSC 52 ───────────────────────────────────────────────────────────────────

const TEXT_PIECES = ["hello", "plain ASCII 123", "Ünïcödé", "日本語", "é", "👩🏽‍💻", "🇿🇦", "\x1b[31m", "\x1b", "\r\n", "\t", "\u0000", "\u{10eeee}̅", " ", ""];
function text(): string {
  let value = "";
  const count = int(random, 0, 5);
  for (let index = 0; index < count; index += 1) value += pick(random, TEXT_PIECES);
  return value;
}
const osc52 = [];
for (let index = 0; index < 600; index += 1) {
  const value = text();
  const tmux = random() < 0.4;
  osc52.push({ text: value, tmux, sequence: clipboard.buildOsc52Sequence(value, tmux) });
}

// ─── Copying ──────────────────────────────────────────────────────────────────

const TOOLS = ["wl-copy", "xclip", "xsel", "pbcopy", "clip"];
const copies = [];
for (let index = 0; index < 500; index += 1) {
  const platform = pick(random, ["linux", "linux", "linux", "darwin", "win32", "freebsd"]);
  const env: Record<string, string> = {};
  for (const key of ["WAYLAND_DISPLAY", "DISPLAY", "TMUX"]) {
    if (random() < 0.45) env[key] = pick(random, ["wayland-0", ":0", "", "/tmp/tmux-1/default"]);
  }
  const succeeds = TOOLS.filter(() => random() < 0.3);
  const terminal = random() < 0.75;
  const size = pick(random, ["small", "small", "small", "limit", "over"]);
  const value =
    size === "small" ? text() : size === "limit" ? "a".repeat(clipboard.MAX_OSC52_TEXT_BYTES) : "é".repeat(clipboard.MAX_OSC52_TEXT_BYTES / 2 + 1);
  const calls: unknown[] = [];
  const writes: string[] = [];
  const result = await clipboard.copyToClipboard(value, {
    platform,
    env,
    spawnText: async (cmd: string, args: string[], input: string) => {
      calls.push({ cmd, args, same: input === value });
      return succeeds.includes(cmd);
    },
    writeTerminal: terminal ? (sequence: string) => writes.push(sequence) : null,
  });
  copies.push({
    platform,
    env,
    succeeds,
    terminal,
    size,
    text: size === "small" ? value : null,
    result,
    calls,
    writes: size === "small" ? writes : writes.map((write) => `<${write.length}>`),
  });
}

// ─── Reading images ───────────────────────────────────────────────────────────

const PNG = [137, 80, 78, 71, 13, 10, 26, 10];
function imageBytes(): number[] {
  const roll = random();
  if (roll < 0.15) return [];
  if (roll < 0.3) return [1, 2, 3, ...PNG];
  const body = Array.from({ length: int(random, 0, 12) }, () => int(random, 0, 255));
  return roll < 0.4 ? PNG.slice(0, int(random, 0, 7)) : [...PNG, ...body];
}

function base64Noise(bytes: number[]): string {
  let encoded = Buffer.from(bytes).toString("base64");
  const roll = random();
  if (roll < 0.2) encoded = encoded.replace(/=+$/, "");
  else if (roll < 0.3) encoded = encoded.replaceAll("+", "-").replaceAll("/", "_");
  else if (roll < 0.4) encoded = ` \r\n${encoded}\r\n `;
  else if (roll < 0.5) encoded = encoded.slice(0, 4) + pick(random, [" ", "!", "é", "\n", "=", "==", "*"]) + encoded.slice(4);
  else if (roll < 0.55) encoded = `=${encoded}`;
  else if (roll < 0.6) encoded = `${encoded}=AAAA`;
  return encoded;
}

const COMMANDS = ["powershell.exe", "pngpaste", "osascript", "wl-paste", "xclip"];
const reads = [];
for (let index = 0; index < 600; index += 1) {
  const platform = pick(random, ["win32", "darwin", "linux", "linux"]);
  const env: Record<string, string> = {};
  if (platform === "linux" && random() < 0.4) env[pick(random, ["WSL_DISTRO_NAME", "WSL_INTEROP"])] = pick(random, ["Ubuntu", ""]);
  const answers: Record<string, { fail: boolean; bytes: number[]; text: string | null }> = {};
  for (const command of COMMANDS) {
    const bytes = imageBytes();
    answers[command] = {
      fail: random() < 0.35,
      bytes,
      text: command === "powershell.exe" ? base64Noise(bytes) : null,
    };
  }
  const calls: unknown[] = [];
  let directory: string | null = null;
  const run = async (file: string, args: string[]) => {
    const shown = args.map((arg) => arg.replaceAll(process.env.TMPDIR!, "<tmp>").replace(/ubume-clipboard-[A-Za-z0-9]{6}/, "ubume-clipboard-XXXXXX"));
    calls.push({ file, args: shown });
    const answer = answers[file]!;
    if (answer.fail) throw new Error(`${file} failed`);
    if (file === "osascript") {
      const match = /POSIX file "(.*)" with write permission/.exec(args[3] ?? "");
      const path = match![1]!;
      directory = path.slice(0, path.lastIndexOf("/"));
      writeFileSync(path, Buffer.from(answer.bytes));
      return Buffer.alloc(0);
    }
    return answer.text !== null ? Buffer.from(answer.text, "utf8") : Buffer.from(answer.bytes);
  };
  let result;
  try {
    const image = await clipboard.readClipboardImage({ platform, env, run });
    result = { ok: { data: [...image.data], mediaType: image.mediaType } };
  } catch (error) {
    result = { error: (error as Error).message };
  }
  reads.push({ platform, env, answers, calls, result, cleaned: directory === null || !existsSync(directory) });
}

// ─── GitHub ───────────────────────────────────────────────────────────────────

const URLS = [
  "https://github.com/owner/repo.git",
  "https://github.com/owner/repo",
  "https://github.com/owner/repo/",
  "https://github.com/owner/repo.git/",
  "http://www.github.com/owner/repo",
  "HTTPS://GITHUB.COM/Owner/Repo.GIT",
  "https://github.com/owner/re.po",
  "https://github.com/owner/repo.git.git",
  "https://github.com/owner/repo/extra",
  "https://github.com//repo",
  "https://github.com/owner/",
  "https://gitlab.com/owner/repo.git",
  "https://github.com.evil.com/owner/repo",
  "git@github.com:owner/repo.git",
  "git@github.com:owner/repo",
  "git@github.com/owner/repo",
  "ssh://git@github.com/owner/repo.git",
  "ssh://git@github.com:owner/repo.git",
  "SSH://GIT@GITHUB.COM/o/r",
  "git@gitlab.com:owner/repo.git",
  "  https://github.com/owner/repo.git  \n",
  " git@github.com:o/r﻿",
  "https://github.com/ownér/répo",
  "https://github.com/o w/r",
  "ſsh://git@github.com/o/r",
  "https://github.com/o/r ",
  "",
  "   ",
  "not a url",
  // Credentials in the URL are masked before anything else sees it.
  "https://user:ghp_secretToken123@github.com/owner/repo.git",
  "https://ghp_tokenonly@github.com/owner/repo",
  "http://u:p@www.github.com/owner/repo/",
  "https://u:p@gitlab.com/owner/repo.git",
  "https://git@github.com/owner/repo.git",
  "HTTPS://GIT@GITHUB.COM/o/r",
  "ssh://git@github.com/owner/repo.git",
  "ssh://deploy@github.com/owner/repo.git",
  "git+ssh://git@github.com/owner/repo.git",
  "ftp://a:b@host/x ftp://c@d/e",
  "https://us er@github.com/owner/repo",
  "https://a@b@github.com/owner/repo",
  "https://@github.com/owner/repo",
  "https://github.com/owner/repo@x",
  "svn+ssh://me@host/path",
  "ſsh://me@host/path",
];
const identities = [...URLS, null, undefined].map((url) => ({
  url: url ?? null,
  identity: github.parseRepoIdentity(url) ?? null,
}));

const STATES = [];
for (const status of ["PASS", "FAIL", "PARTIAL"]) {
  for (const blocker of [null, "b", "auth error"]) STATES.push({ path: "p", status, evidence: "e", blocker, recommendedUse: false });
}
const REPOS = [null, { owner: "o", repo: "r", provider: "github", remoteUrl: "..." }, { owner: "", repo: "", provider: "other", remoteUrl: "..." }];
const flows: unknown[] = [];
for (let repo = 0; repo < REPOS.length; repo += 1) {
  for (let a = 0; a < STATES.length; a += 1) {
    for (let b = 0; b < STATES.length; b += 1) {
      for (let c = 0; c < STATES.length; c += 1) {
        for (let d = 0; d < STATES.length; d += 1) {
          flows.push([repo, a, b, c, d, github.classifyDiagnostics(REPOS[repo], STATES[a], STATES[b], STATES[c], STATES[d])]);
        }
      }
    }
  }
}

// ─── Editor commands ──────────────────────────────────────────────────────────

const EDITOR_PIECES = ["vim", "code", "--wait", " ", "  ", "\t", " ", "　", '"', "'", '"/path with spaces/editor"', "'single quoted'", "$(secret)", "a\"b\"c", "x''y", '""', "''", "é", "👩🏽‍💻", "\n", "-n"];
const editors = [];
for (let index = 0; index < 1500; index += 1) {
  let value = "";
  const count = int(random, 0, 6);
  for (let part = 0; part < count; part += 1) value += pick(random, EDITOR_PIECES);
  let result;
  try {
    result = { ok: editor.editorCommand(value) };
  } catch (error) {
    result = { error: (error as Error).message };
  }
  editors.push({ value, result });
}

writeGolden("core", "process_shared.json", {
  maxOsc52: clipboard.MAX_OSC52_TEXT_BYTES,
  osc52,
  copies,
  reads,
  identities,
  states: STATES,
  repos: REPOS,
  flows,
  editors,
});

/**
 * Goldens for `core/terminal/{logoRenderer,startupGraphics}.ts`: renderer decisions for every
 * saved choice over a corpus of capabilities, the probe's reply parsing, kitty placeholders,
 * image upload chunking, tmux passthrough, and random operation scripts against a graphics
 * channel (staging, frame preparation, inline tiles, refreshes, failures and disposal).
 *
 * Image bytes are described as `{len, seed}` and generated as `(i * 31 + seed) & 255` on both
 * sides; outputs longer than 20000 characters are recorded by length and SHA-256.
 */
import { createHash } from "node:crypto";
import { int, oracle, pick, rng, writeGolden } from "../lib.ts";

const graphics = await import(oracle("src/core/terminal/startupGraphics.ts"));
const {
  createStartupGraphicsChannel,
  effectiveLogoRenderer,
  graphicsPassthrough,
  kittyImageCommands,
  kittyPlacementCommand,
  kittyPlaceholderRow,
  logoRendererStatus,
  resolveLogoRenderer,
} = graphics;

const random = rng(20261208);
const chance = (p: number) => random() < p;

const bytes = (len: number, seed: number) => {
  const out = new Uint8Array(len);
  for (let i = 0; i < len; i++) out[i] = (i * 31 + seed) & 255;
  return out;
};
const record = (text: string) =>
  text.length <= 20000
    ? text
    : { len: text.length, sha256: createHash("sha256").update(text).digest("hex") };
const attempt = <T>(fn: () => T): { ok: T } | { err: string } => {
  try {
    return { ok: fn() };
  } catch (error) {
    return { err: `${(error as Error).name}: ${(error as Error).message}` };
  }
};

const REQUESTED = ["auto", "kitty", "iterm2", "sixel", "solid"] as const;

// ── Renderer decisions ──────────────────────────────────────────────────────────────────────
const IDENTITIES = [
  undefined,
  "",
  "WezTerm 20240203",
  "WezTerm",
  "wezterm(1)",
  "iTerm2 3.5.0",
  "iTerm2",
  "ITERM2(",
  "iTerm2x",
  " WezTerm",
  "kitty(0.47.1)",
  "WezTermé",
  "WEZTERM\t",
];
const decisions: unknown[] = [];
for (let i = 0; i < 800; i++) {
  const caps: Record<string, unknown> = {
    kitty: chance(0.5),
    unicodePlacement: chance(0.5),
    iterm2: chance(0.5),
    sixel: chance(0.5),
  };
  if (chance(0.7)) caps.cellWidth = pick(random, [0, 1, 10, 19]);
  if (chance(0.7)) caps.cellHeight = pick(random, [0, 1, 24, 43]);
  if (chance(0.6)) caps.background = pick(random, ["", "#000000", "#ff8000"]);
  const identity = pick(random, IDENTITIES);
  if (identity !== undefined) caps.identity = identity;
  if (chance(0.5)) caps.multiplexed = chance(0.5);
  if (chance(0.3)) caps.rasterFailed = chance(0.5);
  // One result per saved choice and color depth, in REQUESTED × [true, false] order.
  const results: unknown[] = [];
  for (const requested of REQUESTED)
    for (const trueColor of [true, false]) {
      const { backend, motion, reason } = resolveLogoRenderer(requested, caps, trueColor);
      results.push([
        effectiveLogoRenderer(requested, caps),
        backend,
        motion,
        reason,
        logoRendererStatus(requested, caps, trueColor),
      ]);
    }
  decisions.push({ caps, results });
}

// ── Probe replies ───────────────────────────────────────────────────────────────────────────
const FRAGMENTS = [
  "\x1b_Gi=314159;OK\x1b\\",
  "\x1b_Gi=314159;ENOENT:bad\x1b\\",
  "\x1b_Gi=31415;OK\x1b\\",
  "\x1bP>|kitty(0.47.1)\x1b\\",
  "\x1bP>|kitty(0.27.9)\x1b\\",
  "\x1bP>|KITTY(0.28)\x1b\\",
  "\x1bP>|kitty(1)\x1b\\",
  "\x1bP>|kitty(.)\x1b\\",
  "\x1bP>|kitty0.30\x1b\\",
  "\x1bP>|kitty(12.30.4)\x1b\\",
  "\x1bP>|WezTerm 20240203-110809-5046fc22\x1b\\",
  "\x1bP>|iTerm2 3.5.0\x1b\\",
  "\x1bP>|wezterm\x1b\\",
  "\x1bP>|foot(1.16.2)\x1b\\",
  "\x1bP>|\x1b\\",
  "\x1bP>|漢字 term\x1b\\",
  "\x1b[?62;4c",
  "\x1b[?62;4;22c",
  "\x1b[?4c",
  "\x1b[?62;c",
  "\x1b[?1;2c",
  "\x1b[?62;14c",
  "\x1b[6;24;10t",
  "\x1b[6;43;19t",
  "\x1b[6;0;10t",
  "\x1b[6;600;10t",
  "\x1b[6;24;300t",
  "\x1b[6;99999999999999999999;1t",
  "\x1b]1337;ReportCellSize=24.0;10.0\x07",
  "\x1b]1337;ReportCellSize=12.5;5.25;2\x07",
  "\x1b]1337;ReportCellSize=12.25;5.5;2.0\x07",
  "\x1b]1337;ReportCellSize=1.2.3;5\x07",
  "\x1b]1337;ReportCellSize=.;5\x07",
  "\x1b]1337;ReportCellSize=0.2;0.4\x07",
  "\x1b]1337;ReportCellSize=17.;.5;4\x07",
  "\x1b]1337;Capabilities=F\x07",
  "\x1b]1337;Capabilities=FT\x07",
  "\x1b]1337;Capabilities=Fa1\x07",
  "\x1b]1337;Capabilities=xF\x07",
  "\x1b]1337;Capabilities=T3F\x07",
  "\x1b]1337;Capabilities=Lr\x07",
  "\x1b]11;rgb:ffff/8080/0000\x07",
  "\x1b]11;rgb:0e0e/0e0e/1010\x1b\\",
  "\x1b]11;RGB:AB/cd/EF\x07",
  "\x1b]11;rgb:fff/000/abc\x07",
  "\x1b]11;rgb:fffff/0/0\x07",
  "\x1b]11;rgb:1/2/3\x07",
  "garbage",
  "",
  "é漢字👩🏽‍💻",
  "\x1b[?1049h",
  "kitty",
  "Kitty(0.28.0)",
  "iterm2",
  "\x1b",
];
const replies: unknown[] = [];
for (let i = 0; i < 1000; i++) {
  const tmux = chance(0.2);
  const disabled = chance(0.1);
  const channel = createStartupGraphicsChannel({
    query: (query: string, onReply: (reply: string) => void) => {
      queries.push(query);
      callback = onReply;
    },
    tmux,
    disabled,
  });
  const queries: string[] = [];
  let callback: ((reply: string) => void) | null = null;
  let notified = 0;
  channel.subscribe(() => notified++);
  const steps: unknown[] = [];
  const count = int(random, 1, 6);
  for (let step = 0; step < count; step++) {
    const kind = random();
    if (kind < 0.15) {
      const refresh = chance(0.5);
      const before = queries.length;
      channel.probe(refresh);
      steps.push({ probe: refresh, query: queries.length > before ? queries.at(-1) : null });
    } else if (kind < 0.2) {
      channel.reportRasterFailure();
      steps.push({ rasterFailure: true });
    } else if (kind < 0.23) {
      channel.dispose();
      steps.push({ dispose: true });
    } else {
      if (!callback && chance(0.8)) {
        channel.probe(false);
        steps.push({ probe: false, query: queries.at(-1) ?? null });
      }
      let reply = "";
      for (let n = int(random, 1, 3); n > 0; n--) reply += pick(random, FRAGMENTS);
      // A reply only reaches the channel through the callback its query registered.
      if (callback) callback(reply);
      steps.push({ reply, delivered: Boolean(callback) });
    }
    steps.push({ caps: { ...channel.capabilities }, notified });
  }
  replies.push({ tmux, disabled, steps });
}

// ── Placeholders, uploads and passthrough ──────────────────────────────────────────────────
const placeholders: unknown[] = [];
for (let row = 0; row <= 49; row++)
  for (const columns of [0, 1, 3, 12, 24, 32, 40, 47, 48, 49])
    placeholders.push({ row, columns, result: attempt(() => kittyPlaceholderRow(7, row, columns)) });

const uploads: unknown[] = [];
for (const len of [0, 1, 2, 3, 4, 3071, 3072, 3073, 3074, 6144, 6145, 9216, 10000, 12289]) {
  const id = int(random, 1, 0xffffff);
  const size = { columns: int(random, 1, 48), rows: int(random, 1, 48) };
  const seed = int(random, 0, 255);
  uploads.push({
    id,
    png: { len, seed },
    size,
    commands: record(kittyImageCommands(id, bytes(len, seed), size)),
    placement: kittyPlacementCommand(id, size),
  });
}
const passthrough: unknown[] = [];
for (const data of ["", "plain", "\x1b_Gtest\x1b\\", "\x1b\x1b", "a\x1bb\x1bc", "é\x1b漢"])
  for (const tmux of [true, false]) passthrough.push({ data, tmux, out: graphicsPassthrough(data, tmux) });

// ── Channel operation scripts ──────────────────────────────────────────────────────────────
const IDS = [0x000101, 0x000202, 0x123456, 7, 0xffffff, 0x010000, 13];
const SIZES = [
  { columns: 12, rows: 3 },
  { columns: 24, rows: 6 },
  { columns: 32, rows: 8 },
  { columns: 40, rows: 10 },
  { columns: 48, rows: 48 },
  { columns: 0, rows: 3 },
  { columns: 49, rows: 3 },
  { columns: 12, rows: 49 },
];
const color = (id: number) => `\x1b[38;2;${id >> 16};${(id >> 8) & 255};${id & 255}m`;
function randomFrame(): string {
  const parts: string[] = [];
  for (let n = int(random, 0, 4); n > 0; n--) {
    const k = random();
    if (k < 0.45) {
      const id = pick(random, IDS);
      const size = pick(random, SIZES.slice(0, 5));
      const row = int(random, 0, size.rows - 1);
      parts.push(color(id) + kittyPlaceholderRow(id, row, size.columns) + "\x1b[39m");
    } else if (k < 0.55) parts.push(pick(random, ["\x1b[?1049h", "\x1b[?1049l", "\x1b[2J", "\x1b[3J", "\x1b[J"]));
    else if (k < 0.65) parts.push("\u{10eeee}");
    else if (k < 0.75) parts.push(color(pick(random, IDS)));
    else parts.push(pick(random, ["ordinary Ink output\n", "  Provider\x1b[K", "é漢字👩🏽‍💻", "\n"]));
  }
  return parts.join("");
}
const scripts: unknown[] = [];
for (let i = 0; i < 500; i++) {
  const tmux = chance(0.15);
  const channel = createStartupGraphicsChannel({ query: () => {}, tmux });
  const ops: unknown[] = [];
  const count = int(random, 1, 30);
  for (let n = 0; n < count; n++) {
    const k = random();
    if (k < 0.35) {
      const id = pick(random, IDS);
      const size = chance(0.3) ? undefined : pick(random, SIZES);
      const rows = (size ?? { rows: 3 }).rows;
      const big = chance(0.02);
      const png = { len: big ? int(random, 5, 9) * 1024 * 1024 : int(random, 0, 64), seed: int(random, 0, 255) };
      let tiles: string[] | undefined;
      if (chance(0.3)) {
        const tileRows = chance(0.9) ? rows : rows + 1;
        tiles = Array.from({ length: Math.min(tileRows, 60) }, (_, row) => `<tile ${id} ${row} é>`);
      }
      const result = attempt(() => channel.stage(id, bytes(png.len, png.seed), tiles, size));
      ops.push({ op: "stage", id, png, tiles: tiles ?? null, size: size ?? null, err: "err" in result ? result.err : null });
    } else if (k < 0.65) {
      const frame = randomFrame();
      ops.push({ op: "prepare", frame, out: record(channel.prepareFrame(frame)) });
    } else if (k < 0.78) {
      const frame = randomFrame();
      ops.push({ op: "transform", frame, out: record(channel.transformFrame(frame)) });
    } else if (k < 0.88) {
      ops.push({ op: "refresh", out: channel.refreshPlacements() });
    } else if (k < 0.92) {
      channel.reportRasterFailure();
      ops.push({ op: "rasterFailure", caps: { ...channel.capabilities } });
    } else if (k < 0.95) {
      channel.reportWriteFailure();
      ops.push({ op: "writeFailure", caps: { ...channel.capabilities } });
    } else {
      ops.push({ op: "dispose", out: channel.dispose() });
    }
  }
  ops.push({ op: "dispose", out: channel.dispose() });
  scripts.push({ tmux, ops });
}

writeGolden("core", "logo_graphics.json", { decisions, replies, placeholders, uploads, passthrough, scripts });

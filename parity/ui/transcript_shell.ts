/**
 * Goldens for the main screen (`TranscriptShell`, `staticTranscriptCache`, `transcriptReflow`,
 * `useStaticTranscript`, `liveViewportWindow`): the real component is mounted in the reference's
 * Ink test terminal and driven through generated conversations (the real session reducer),
 * resizes, overlays and `/clear`. After every step the frames Ink wrote are recorded: the static
 * output appended (the rows that became scrollback) and the live output, as escape strings.
 *
 *   bun parity/ui/transcript_shell.ts
 */
import { int, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { animationClock, DEFAULT_SUMMARY, fireAnimationTimers, type RecordedFrame, type ShellProps, Shell, THEMES } from "./transcript_lib.ts";
import { Pool } from "./stream_rows_corpus.ts";
import { hostile } from "./cards_corpus.ts";
import { driveConversation, runtime, tallTurn } from "./transcript_conversation.ts";

const random: () => number = rng(20262301);
const chance = (probability: number) => random() < probability;

const SIZES: [number, number][] = [
  [100, 22], [80, 24], [120, 40], [60, 20], [40, 12], [200, 60], [20, 8], [8, 3], [7, 3],
  [100, 30], [101, 30], [139, 30], [140, 30], [140, 24], [140, 25], [140, 29], [120, 24], [120, 25], [120, 29], [120, 30],
];

const LOGO_STYLES = ["normal", "normal", "minimal", "simple"];
const MIDDLE_LINES = ["provider", "model", "provider-model", "usage", "hidden"];

function composerLines(count: number): string[] {
  return Array.from({ length: count }, (_, index) => (index === 0 ? "│ ❯ composer" : `  row ${index + 1}`));
}

function baseProps(extra: Partial<ShellProps> = {}): ShellProps {
  return {
    cols: 100, rows: 22, composer: composerLines(3), notice: null, logoStyle: "normal", middleLine: "provider",
    usageLabel: null, modelLabel: null, summary: DEFAULT_SUMMARY, theme: "dark", startupAnimation: false, visible: true,
    clearCount: 0, repaintGeneration: 0, verbose: false, workspaceRoot: "/work/space", workspaceLabel: "/work/space",
    staticEvents: [], activeEvents: [], ui: { kind: "IDLE" }, ...extra,
  };
}

function launchEvent(id: number) {
  return { id, type: "system", createdAt: 1, title: "Launch mode", content: "Ready. Type a prompt, run !shell, or use /command.\nTip: /workspace relaunch <path>" };
}

/** Props as the golden stores them: events become indexes into the file's pool. */
function encodeProps(props: ShellProps, pool: Pool) {
  const { staticEvents, activeEvents, ...rest } = props;
  return { ...rest, staticEvents: staticEvents.map((e: any) => pool.event(e)), activeEvents: activeEvents.map((e: any) => pool.event(e)) };
}

type StepRecord = { note: string; props: unknown; frames: RecordedFrame[] };

async function playCase(name: string, steps: { note: string; props: ShellProps }[], pool: Pool) {
  if (process.env.TRANSCRIPT_VERBOSE) console.error(`case ${name}`);
  const first = steps[0]!;
  const shell = new Shell(first.props);
  await shell.quiesce();
  const records: StepRecord[] = [{ note: first.note, props: encodeProps(first.props, pool), frames: shell.frames.slice() }];
  let previous = first.props;
  for (const step of steps.slice(1)) {
    if (process.env.TRANSCRIPT_VERBOSE) console.error(`  step ${step.note}`);
    const frames = await shell.update(step.props);
    records.push({ note: step.note, props: encodeProps(step.props, pool), frames });
    previous = step.props;
  }
  await shell.dispose();
  return { name, steps: records };
}

// ── Conversation sequences ─────────────────────────────────────────────────────────────────

async function sequences(file: number) {
  const pool = new Pool();
  const cases: unknown[] = [];
  for (let c = 0; c < 6; c += 1) {
    const id = file * 100 + c;
    const [cols, rows] = pick(random, SIZES);
    const theme = THEMES[id % THEMES.length]!;
    const logoStyle = pick(random, LOGO_STYLES);
    const settings = {
      logoStyle, theme, middleLine: pick(random, MIDDLE_LINES),
      usageLabel: chance(0.4) ? pick(random, ["Usage 12%", "5h 40% · 7d 12%", "漢字 usage"]) : null,
      modelLabel: chance(0.3) ? pick(random, ["gpt-5.4-mini", "Claude 4"]) : null,
      verbose: chance(0.25), workspaceRoot: chance(0.8) ? "/work/space" : null,
      summary: chance(0.9) ? DEFAULT_SUMMARY : null,
    };
    const conversation = driveConversation(random, int(random, 6, 14), (id + 1) * 10000);
    const launch = launchEvent((id + 1) * 10000 + 1);
    let current = { cols, rows };
    let visible = true;
    const steps: { note: string; props: ShellProps }[] = [];
    let composerCount = 3;
    steps.push({ note: "start", props: baseProps({ ...settings, ...current, staticEvents: [launch], activeEvents: [], composer: composerLines(3), summary: settings.summary as any }) });
    for (const step of conversation) {
      if (chance(0.35)) composerCount = int(random, 3, 12);
      if (chance(0.1)) {
        const [nextCols, nextRows] = pick(random, SIZES);
        current = { cols: nextCols, rows: nextRows };
      }
      if (chance(0.07)) visible = !visible;
      steps.push({
        note: step.note,
        props: baseProps({
          ...settings, ...current, visible, composer: composerLines(composerCount),
          notice: chance(0.12) ? pick(random, ["Theme switched to Monochrome.", "漢字 notice", "x".repeat(150), "Copied."]) : null,
          staticEvents: [launch, ...step.staticEvents], activeEvents: step.activeEvents, ui: step.ui, summary: settings.summary as any,
        }),
      });
    }
    // Always end visible so the overlay hold is released.
    if (!visible) steps.push({ note: "visible again", props: { ...steps[steps.length - 1]!.props, visible: true } });
    cases.push(await playCase(`sequence ${id} (${logoStyle}, ${cols}x${rows}, ${theme})`, steps, pool));
  }
  writeGolden("ui", `transcript_shell_sequences_${file}.json`, { runtime: runtimeInfo(), runRuntime: runtime, events: pool.events, cases });
}

// ── Resizes: idle, streaming, behind an overlay, with remount counters ────────────────────────

const RESIZE_SIZES = SIZES.filter(([cols, rows]) => rows >= 3);

async function resizes(file: number) {
  const pool = new Pool();
  const cases: unknown[] = [];
  for (let c = file * 3; c < file * 3 + 3; c += 1) {
    const kind = (["idle", "streaming", "overlay"] as const)[(c + Math.floor(c / 3)) % 3]!;
    const theme = THEMES[c % THEMES.length]!;
    const logoStyle = pick(random, LOGO_STYLES);
    // Each conversation runs forward in time: a turn never goes from finished back to
    // running. /clear starts a new conversation (new ids) as the application does.
    let conversationNumber = 0;
    const startConversation = () => {
      const conversation = driveConversation(random, 140, 700000 + c * 100000 + conversationNumber * 10000, 12);
      conversationNumber += 1;
      const idle = conversation.filter((step) => step.ui.kind === "IDLE");
      const settled = idle[idle.length - 1] ?? conversation[conversation.length - 1]!;
      const firstBusy = conversation.findIndex((step) => step.ui.kind !== "IDLE");
      return { conversation, settled, cursor: Math.max(0, firstBusy) };
    };
    let running = startConversation();
    const current = () => (kind === "streaming" ? running.conversation[Math.min(running.cursor, running.conversation.length - 1)]! : running.settled);
    const launch = launchEvent(700000 + c * 100000 + 1);
    const steps: { note: string; props: ShellProps }[] = [];
    let size: [number, number] = pick(random, RESIZE_SIZES);
    let visible = true;
    let clearCount = 0;
    let repaint = 0;
    const settings = { logoStyle, theme, middleLine: pick(random, MIDDLE_LINES), usageLabel: chance(0.3) ? "Usage 12%" : null };
    const push = (note: string) => {
      const step = current();
      steps.push({
        note,
        props: baseProps({
          ...settings, cols: size[0], rows: size[1], visible, clearCount, repaintGeneration: repaint,
          composer: composerLines(int(random, 3, 8)), staticEvents: [launch, ...step.staticEvents], activeEvents: step.activeEvents, ui: step.ui,
        }),
      });
    };
    push("start");
    for (let i = 0; i < 9; i += 1) {
      const roll = random();
      if (kind === "overlay" && i % 3 === 0) {
        visible = !visible;
        push(visible ? "overlay closes" : "overlay opens");
      } else if (roll < 0.15) {
        // /clear followed by a new conversation, in one step.
        clearCount += 1;
        running = startConversation();
        push("clear and resume");
      } else if (roll < 0.25) {
        repaint += 1;
        push("repaint");
      } else {
        size = pick(random, RESIZE_SIZES);
        running.cursor += int(random, 1, 3);
        push(`resize ${size[0]}x${size[1]}`);
      }
    }
    if (!visible) {
      visible = true;
      push("overlay closes");
    }
    cases.push(await playCase(`resizes ${kind} ${c} (${logoStyle})`, steps, pool));
  }
  writeGolden("ui", `transcript_shell_resizes_${file}.json`, { runtime: runtimeInfo(), runRuntime: runtime, events: pool.events, cases });
}

// ── Running turns far taller than the screen, at every live window height ────────────────────

async function windows() {
  const pool = new Pool();
  const cases: unknown[] = [];
  for (const kind of ["tools", "plan", "question"] as const) {
    const tall = tallTurn(random, 800000 + cases.length * 1000, kind);
    const last = tall[tall.length - 1]!;
    const launch = launchEvent(800000 + cases.length * 1000 + 999);
    for (const cols of [80, 40]) {
      const steps: { note: string; props: ShellProps }[] = [];
      // The live window is `rows - 1 - composer - 1` rows: composer 3 and rows 5..18 give 0..13.
      for (let rows = 3; rows <= 18; rows += 1) {
        // The turn moves forward through its states as the window grows.
        const step = tall[Math.min(tall.length - 1, Math.floor(((rows - 3) * tall.length) / 16))]!;
        steps.push({
          note: `rows ${rows}`,
          props: baseProps({ cols, rows, composer: composerLines(3), staticEvents: [launch, ...step.staticEvents], activeEvents: step.activeEvents, ui: step.ui, theme: "dark" }),
        });
      }
      for (const rows of [24, 40]) {
        steps.push({ note: `rows ${rows}`, props: baseProps({ cols, rows, composer: composerLines(5), notice: "Copied.", staticEvents: [launch, ...last.staticEvents], activeEvents: last.activeEvents, ui: last.ui, theme: "dark" }) });
      }
      cases.push(await playCase(`window ${kind} at ${cols} columns`, steps, pool));
    }
  }
  writeGolden("ui", "transcript_shell_windows.json", { runtime: runtimeInfo(), runRuntime: runtime, events: pool.events, cases });
}

// ── Home screens: every logo style, header line, usage label, theme and size ──────────────────

async function headers(file: number) {
  const pool = new Pool();
  const cases: unknown[] = [];
  for (let c = 0; c < 70; c += 1) {
    const [cols, rows] = pick(random, SIZES);
    const logoStyle = pick(random, ["normal", "minimal", "simple", "minimal", "simple"]);
    const theme = THEMES[c % THEMES.length]!;
    const middleLine = pick(random, MIDDLE_LINES);
    const events: any[] = [launchEvent(1)];
    if (chance(0.4)) events.push({ id: 2, type: "system", createdAt: 2, title: "Provider migrated", content: "Antigravity provider is no longer supported. Reverted to Local." });
    if (chance(0.15)) events.push({ id: 3, type: "error", createdAt: 3, title: hostile(random), content: hostile(random, 5) });
    const props = baseProps({
      cols, rows, logoStyle, theme, middleLine, staticEvents: events, composer: composerLines(int(random, 3, 12)),
      usageLabel: chance(0.5) ? pick(random, ["Usage 12%", "5h 40% · 7d 12%", "漢字 usage", "x".repeat(120)]) : null,
      modelLabel: chance(0.4) ? pick(random, ["gpt-5.4-mini", "Claude 4", "漢字モデル"]) : null,
      notice: chance(0.2) ? "Theme switched to Monochrome." : null,
      summary: chance(0.85) ? { ...DEFAULT_SUMMARY, providerLabel: pick(random, ["Local", "OpenAI Codex CLI", "Claude Code", "漢字 provider"]) } : null,
      workspaceRoot: chance(0.85) ? pick(random, ["/work/space", "/work/漢字/project", `/work/${"deep/".repeat(12)}x`]) : null,
      workspaceLabel: pick(random, ["/work/space", "space"]),
    });
    cases.push(await playCase(`home ${c} (${logoStyle}, ${middleLine}, ${cols}x${rows}, ${theme})`, [{ note: "home", props }], pool));
  }
  writeGolden("ui", `transcript_shell_headers_${file}.json`, { runtime: runtimeInfo(), runRuntime: runtime, events: pool.events, cases });
}

// ── The animated header at chosen frames ─────────────────────────────────────────────────────

async function animation() {
  const pool = new Pool();
  const cases: unknown[] = [];
  const T0 = 1_000_000;
  const plans: { cols: number; rows: number; logoStyle: string; ats: (number | null)[]; prompt?: boolean }[] = [
    { cols: 120, rows: 30, logoStyle: "minimal", ats: [40, 120, 240, 400, 480, 560, 640] },
    { cols: 120, rows: 30, logoStyle: "simple", ats: [40, 80, 200, 360, 440, 520, 800] },
    { cols: 80, rows: 24, logoStyle: "minimal", ats: [40, 160, 320, 480, 640] },
    { cols: 43, rows: 14, logoStyle: "simple", ats: [40, 120, 280, 440, 600] },
    { cols: 24, rows: 12, logoStyle: "minimal", ats: [40, 200, 400, 600] },
    { cols: 100, rows: 30, logoStyle: "minimal", ats: [40, 120, null, 240], prompt: true },
  ];
  for (const [index, plan] of plans.entries()) {
    animationClock.active = true;
    animationClock.now = T0;
    animationClock.queue.clear();
    const launch = launchEvent(1);
    const base = baseProps({ cols: plan.cols, rows: plan.rows, logoStyle: plan.logoStyle, startupAnimation: true, staticEvents: [launch], theme: THEMES[index % THEMES.length]! });
    const shell = new Shell(base);
    await shell.quiesce();
    const steps: any[] = [{ note: "mount", at: 0, props: encodeProps(base, pool), frames: shell.frames.slice() }];
    let props = base;
    for (const at of plan.ats) {
      let frames: RecordedFrame[];
      if (at === null) {
        // A prompt arrives mid-animation: the header settles on its final frame.
        props = { ...props, activeEvents: [{ id: 91, type: "user", createdAt: 5, prompt: "FIRST PROMPT", turnId: 9 }], ui: { kind: "THINKING", turnId: 9 } };
        frames = await shell.update(props);
        steps.push({ note: "prompt", at: null, props: encodeProps(props, pool), frames });
        continue;
      }
      animationClock.now = T0 + at;
      const before = shell.frames.length;
      fireAnimationTimers();
      await shell.quiesce();
      frames = shell.frames.slice(before);
      steps.push({ note: `frame at ${at} ms`, at, props: encodeProps(props, pool), frames });
    }
    await shell.dispose();
    animationClock.active = false;
    cases.push({ name: `animation ${index} (${plan.logoStyle}, ${plan.cols}x${plan.rows})`, steps });
  }
  writeGolden("ui", "transcript_shell_animation.json", { runtime: runtimeInfo(), runRuntime: runtime, events: pool.events, cases });
}

// ── Cramped terminals, clear, and the hold behind an overlay ─────────────────────────────────

async function overlay() {
  const pool = new Pool();
  const cases: unknown[] = [];
  // Cramped at mount: nothing but the message, at every size below the minimum.
  for (const [cols, rows] of [[7, 3], [8, 2], [7, 2], [1, 1], [3, 10], [6, 50], [20, 1], [8, 3], [8, 4]] as [number, number][]) {
    const props = baseProps({ cols, rows, staticEvents: [launchEvent(1)], composer: composerLines(3) });
    cases.push(await playCase(`cramped ${cols}x${rows}`, [{ note: "mount", props }], pool));
  }
  // Cramped by width after a normal screen: the width change remounts the screen.
  {
    const launch = launchEvent(1);
    const steps = [
      { note: "normal", props: baseProps({ cols: 60, rows: 22, staticEvents: [launch] }) },
      { note: "7 wide", props: baseProps({ cols: 7, rows: 22, staticEvents: [launch] }) },
      { note: "7 wide again", props: baseProps({ cols: 7, rows: 22, staticEvents: [launch], notice: "n" }) },
      { note: "normal again", props: baseProps({ cols: 60, rows: 22, staticEvents: [launch] }) },
    ];
    cases.push(await playCase("cramped by width", steps, pool));
  }
  // Hold: events change while the overlay is open, nothing is rebuilt until it closes; a
  // conversation replacement (clearCount) is not deferred.
  for (const style of ["normal", "minimal"]) {
    const conversation = driveConversation(random, 30, 900000, 3);
    const idle = conversation.filter((step) => step.ui.kind === "IDLE");
    const launch = launchEvent(900001);
    const at = (index: number) => idle[Math.min(index, idle.length - 1)]!;
    const steps: { note: string; props: ShellProps }[] = [];
    const add = (note: string, step: any, extra: Partial<ShellProps> = {}) =>
      steps.push({ note, props: baseProps({ logoStyle: style, staticEvents: [launch, ...step.staticEvents], activeEvents: step.activeEvents, ui: step.ui, ...extra }) });
    add("start", at(0));
    add("overlay opens", at(0), { visible: false });
    add("events change while hidden", at(1), { visible: false });
    add("resize while hidden", at(2), { visible: false, cols: 80, rows: 24 });
    add("overlay closes", at(2), { cols: 80, rows: 24 });
    add("overlay opens again", at(2), { visible: false, cols: 80, rows: 24 });
    // After /clear a new conversation (new ids) starts.
    const fresh = driveConversation(random, 30, 950000 + (style === "normal" ? 0 : 50000), 3).filter((step) => step.ui.kind === "IDLE");
    const next = (index: number) => fresh[Math.min(index, fresh.length - 1)]!;
    add("clear while hidden", { staticEvents: [], activeEvents: [], ui: { kind: "IDLE" } }, { visible: false, cols: 80, rows: 24, clearCount: 1 });
    add("more events while hidden", next(1), { visible: false, cols: 80, rows: 24, clearCount: 1 });
    add("overlay closes after clear", next(1), { cols: 80, rows: 24, clearCount: 1 });
    cases.push(await playCase(`hold ${style}`, steps, pool));
  }
  writeGolden("ui", "transcript_shell_overlay.json", { runtime: runtimeInfo(), runRuntime: runtime, events: pool.events, cases });
}

const which = process.argv[2] ?? "all";
if (which === "all" || which === "sequences") for (let file = 0; file < 4; file += 1) await sequences(file);
if (which === "all" || which === "resizes") for (let file = 0; file < 3; file += 1) await resizes(file);
if (which === "all" || which === "windows") await windows();
if (which === "all" || which === "headers") for (let file = 0; file < 3; file += 1) await headers(file);
if (which === "all" || which === "animation") await animation();
if (which === "all" || which === "overlay") await overlay();
process.exit(0);

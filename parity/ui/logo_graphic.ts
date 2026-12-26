/**
 * Goldens for `useStartupLogoGraphic.ts` and `useStartupGraphicsCapabilities.ts`: the real
 * hook rendered with Ink over a real startup graphics channel, driven through random
 * scenarios of rerenders (frame, saved choice, size, pause, theme, color depth), terminal
 * replies to the capability probe, and preparations resolved or rejected out of order. Each
 * step records the image id the hook returns, the probes written, the preparations requested
 * and the channel's latched failure. The rasterizer is a stand-in whose promises the script
 * settles, so the frames-ahead warming (reserved for the built-in rasterizer) stays off.
 */
import { int, isolate, load, oracle, pick, rng, writeGolden } from "../lib.ts";

isolate();
process.env.FORCE_COLOR = "0";
const React = (await import(oracle("node_modules/react/index.js"))).default;
const { Text } = await import(oracle("node_modules/ink/build/index.js"));
const { useStartupLogoGraphic } = await load("src/ui/render/useStartupLogoGraphic.ts");
const { useStartupGraphicsCapabilities } = await load("src/ui/render/useStartupGraphicsCapabilities.ts");
const { STARTUP_LOGO_FRAMES } = await load("src/ui/render/startupAnimation.ts");
const graphics = await load("src/core/terminal/startupGraphics.ts");
const { createTestTerminal } = await load("src/test/terminal.tsx");
const { settle } = await load("src/test/async.ts");
const { THEMES, ThemeProvider } = await load("src/ui/theme.tsx");

const random = rng(73113);
const chance = (p: number) => random() < p;

function fnv(text: string): string {
  let hash = 0x811c9dc5;
  for (const byte of new TextEncoder().encode(text)) {
    hash ^= byte;
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hash.toString(16).padStart(8, "0");
}

const REPLIES = [
  "\x1b_Gi=314159;OK\x1b\\",
  "\x1bP>|kitty(0.47.1)\x1b\\",
  "\x1b_Gi=314159;OK\x1b\\\x1bP>|kitty(0.47.1)\x1b\\",
  "\x1bP>|kitty(0.20.0)\x1b\\",
  "\x1bP>|WezTerm 20240203-110809-5046fc22\x1b\\",
  "\x1bP>|iTerm2 3.5.0\x1b\\",
  "\x1b[6;24;10t",
  "\x1b[6;20;9t",
  "\x1b[6;600;9t",
  "\x1b]1337;ReportCellSize=17.0;8.0;2.0\x07",
  "\x1b[?62;4;22c",
  "\x1b[?62;22c",
  "\x1b]11;rgb:1e1e/1e1e/2e2e\x07",
  "\x1b]11;rgb:ff/ff/ff\x07",
  "\x1b]1337;Capabilities=FT\x07",
  "nothing at all",
];
const REQUESTED = ["auto", "kitty", "iterm2", "sixel", "solid"];
const SIZES = [
  { columns: 12, rows: 3 },
  { columns: 16, rows: 4 },
  { columns: 20, rows: 5 },
  { columns: 32, rows: 8 },
  { columns: 13, rows: 3 },
  { columns: 400, rows: 3 },
];
const THEME_NAMES = Object.keys(THEMES);
const CUSTOM = [
  { logoPrimary: "red" },
  { logoPrimary: "#abc" },
  { bg: "#101010" },
  { text: "#FFFFFF", logoSecondary: "#000" },
  { logoSecondary: "#12345" },
];
const DEPTHS = [24, 24, 24, 24, 24, 8, 4, null];
const PRESETS = [
  "\x1b_Gi=314159;OK\x1b\\\x1bP>|kitty(0.47.1)\x1b\\",
  "\x1b_Gi=314159;OK\x1b\\\x1bP>|kitty(0.47.1)\x1b\\\x1b[6;24;10t\x1b]11;rgb:0000/0000/0000\x07",
  "\x1bP>|iTerm2 3.5.0\x1b\\\x1b]1337;ReportCellSize=17.0;8.0;2.0\x07",
  "\x1bP>|WezTerm 20240203\x1b\\\x1b[?62;4;22c\x1b[6;20;9t\x1b]11;rgb:1e1e/1e1e/2e2e\x07",
  "\x1bP>|WezTerm 20240203\x1b\\\x1b[?62;4;22c\x1b[6;20;9t",
];

type Props = {
  frame: number;
  requested: string;
  enabled: boolean;
  size: { columns: number; rows: number };
  paused: boolean;
  theme: string;
  custom: number | null;
  depth: number | null;
};

function randomProps(previous?: Props): Props {
  const base: Props = previous ?? {
    frame: STARTUP_LOGO_FRAMES.length - 1,
    requested: "auto",
    enabled: true,
    size: SIZES[0]!,
    paused: false,
    theme: "dark",
    custom: null,
    depth: 24,
  };
  const next = { ...base };
  const changes = int(random, 1, 3);
  for (let i = 0; i < changes; i++) {
    const k = random();
    if (k < 0.2) next.frame = chance(0.5) ? STARTUP_LOGO_FRAMES.length - 1 : int(random, 0, STARTUP_LOGO_FRAMES.length - 1);
    else if (k < 0.3) next.requested = pick(random, REQUESTED);
    else if (k < 0.37) next.enabled = chance(0.8);
    else if (k < 0.55) next.size = pick(random, SIZES);
    else if (k < 0.7) next.paused = chance(0.4);
    else if (k < 0.85) {
      if (chance(0.2)) {
        next.theme = "custom";
        next.custom = int(random, 0, CUSTOM.length - 1);
      } else {
        next.theme = pick(random, THEME_NAMES);
        next.custom = null;
      }
    } else next.depth = pick(random, DEPTHS);
  }
  return next;
}

type Request = {
  svg: string;
  options: { backend: string; cellWidth: number; cellHeight: number; background: string; size: { columns: number; rows: number } };
  resolve: (value: unknown) => void;
  reject: (error: unknown) => void;
  settled: boolean;
};

const scenarios: unknown[] = [];
for (let s = 0; s < 220; s++) {
  const requests: Request[] = [];
  const rasterize = (svg: string, options: Request["options"]) =>
    new Promise((resolve, reject) => {
      requests.push({ svg, options: JSON.parse(JSON.stringify(options)), resolve, reject, settled: false });
    });
  let queries = 0;
  let reply: (value: string) => void = () => {};
  const tmux = chance(0.15);
  const disabled = chance(0.08);
  const channel = graphics.createStartupGraphicsChannel({
    query: (_query: string, callback: (value: string) => void) => {
      queries++;
      reply = callback;
    },
    tmux,
    disabled,
  });
  const registered = chance(0.88);
  let id: number | null = null;
  let trueColor = false;
  function Probe({ props }: { props: Props }) {
    trueColor = useStartupGraphicsCapabilities().trueColor;
    id = useStartupLogoGraphic(
      STARTUP_LOGO_FRAMES[props.frame],
      props.requested,
      props.enabled,
      rasterize,
      props.size,
      props.paused,
    );
    return React.createElement(Text, null, String(id ?? "solid"));
  }
  const node = (props: Props) =>
    React.createElement(
      ThemeProvider,
      { theme: props.theme, customTheme: props.custom === null ? undefined : CUSTOM[props.custom] },
      React.createElement(Probe, { props }),
    );
  let props = randomProps();
  props.depth = pick(random, [24, 24, 24, 8]);
  if (chance(0.5)) props.requested = pick(random, ["kitty", "iterm2", "sixel", "sixel"]);
  const setDepth = (stdout: Record<string, unknown>, depth: number | null) => {
    if (depth === null) delete stdout.getColorDepth;
    else stdout.getColorDepth = () => depth;
  };
  const terminal = createTestTerminal(node(props));
  setDepth(terminal.stdout, props.depth);
  const unregister = registered ? graphics.registerStartupGraphicsChannel(terminal.stdout, channel) : () => {};
  let seen = 0;
  const observe = () => {
    const fresh = requests.slice(seen).map((request) => ({ svg: fnv(request.svg), options: request.options }));
    seen = requests.length;
    return { id, trueColor, queries, requests: fresh, rasterFailed: Boolean(channel.capabilities.rasterFailed) };
  };
  const steps: unknown[] = [];
  terminal.instance.rerender(node(props));
  await settle();
  steps.push({ op: "mount", props, ...observe() });
  if (chance(0.8)) {
    const text = pick(random, PRESETS);
    reply(text);
    await settle();
    steps.push({ op: "reply", text, ...observe() });
  }
  for (let n = int(random, 3, 18); n > 0; n--) {
    const k = random();
    if (k < 0.4) {
      props = randomProps(props);
      setDepth(terminal.stdout, props.depth);
      terminal.instance.rerender(node(props));
      await settle();
      steps.push({ op: "rerender", props, ...observe() });
    } else if (k < 0.55) {
      const text = chance(0.3) ? `${pick(random, REPLIES)}${pick(random, REPLIES)}` : pick(random, REPLIES);
      reply(text);
      await settle();
      steps.push({ op: "reply", text, ...observe() });
    } else {
      const open = requests.map((request, index) => [request, index] as const).filter(([request]) => !request.settled);
      if (open.length === 0) continue;
      const [request, index] = chance(0.6) ? open.at(-1)! : pick(random, open);
      request.settled = true;
      if (chance(0.15)) {
        request.reject(new Error("raster failed"));
        await settle();
        steps.push({ op: "reject", request: index, ...observe() });
      } else {
        const rows = request.options.size.rows;
        const tiles =
          request.options.backend === "kitty"
            ? undefined
            : Array.from({ length: chance(0.1) ? rows + 1 : rows }, (_, row) => `tile-${index}-${row}`);
        const result = { id: 1000 + index, png: new Uint8Array([index & 255, 7]), tiles };
        request.resolve(result);
        await settle();
        steps.push({ op: "resolve", request: index, id: result.id, tiles: tiles ?? null, ...observe() });
      }
    }
  }
  await terminal.dispose();
  // Work finishing after unmount must not stage anything.
  const late: unknown[] = [];
  for (const [index, request] of requests.entries()) {
    if (request.settled) continue;
    request.settled = true;
    const result = { id: 1000 + index, png: new Uint8Array([1]), tiles: undefined };
    request.resolve(result);
    await settle();
    const color = `\x1b[38;2;0;${(result.id >> 8) & 255};${result.id & 255}m\u{10eeee}`;
    late.push({ request: index, uploads: /a=t/.test(channel.prepareFrame(color)) });
  }
  unregister();
  channel.dispose();
  scenarios.push({ registered, tmux, disabled, steps, late });
}

writeGolden("ui", "logo_graphic.json", { scenarios });

/**
 * Renders the reference App in-process and records the overlay frame of the provider picker,
 * the provider setup prompt, the model picker, the reasoning picker and the auth panel at three
 * sizes: what `golden/cli/overlays_routing_screens.json` holds. Rust draws the same screens in
 * `tests/overlays_routing_screens.rs` from the same files (the golden carries them) and
 * compares them cell by cell.
 *
 * Each frame runs in a child process of its own with a fresh isolated home, so no discovery
 * cache or module state leaks between scenarios. Local servers are pointed at port 1 where
 * nothing listens, or at a small server of the child's own; no provider tool exists.
 */
import { spawnSync } from "node:child_process";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { EventEmitter } from "node:events";
import { PassThrough } from "node:stream";
import { tmpdir } from "node:os";
import { isolate, oracle, writeGolden } from "../lib.ts";

const ENTER = "\r";
const DOWN = "\x1b[B";
const RIGHT = "\x1b[C";
const LEFT = "\x1b[D";
const ESC = "\x1b";
const SIZES: [number, number][] = [
  [100, 30],
  [80, 24],
  [60, 20],
];

const SETTINGS = '{"ui":{"theme":"custom","customTheme":{"accent":"#112233"}}}';
const NO_SERVERS = {
  local: {
    backends: {
      "lm-studio": { baseUrl: "http://127.0.0.1:1/v1" },
      unsloth: { baseUrl: "http://127.0.0.1:1/v1" },
    },
  },
};

/** What a scenario puts on the machine before the application starts. */
interface Setup {
  /** providers.json of the workspace. `PORT` stands for the child's own server. */
  providers: unknown;
  /** Codex's own `models_cache.json`. */
  codexModels?: unknown;
  /** Ubume's `.ubume-model-cache.json`. */
  modelCache?: unknown;
  /** The ids the child's own server lists, when a scenario has one. */
  served?: string[];
  /** Run in the Rust test with the same names: files only. */
}

/** What a scenario does once the application is up: a command, then keys, then a hook. */
interface Scenario {
  name: string;
  setup: Setup;
  open: string;
  keys: string[];
  /** Calls the reference's provider action directly (the screen is not reachable by keys). */
  action?: [string, string];
}

const CLAUDE = {
  activeRoute: {
    providerId: "anthropic",
    modelId: "opus",
    backendKind: "claude-code-auth",
  },
  providers: NO_SERVERS,
};
const CODEX_ROUTE = {
  activeRoute: {
    providerId: "openai",
    modelId: "gpt-5.1-codex",
    backendKind: "codex-cli-auth",
    reasoning: "medium",
  },
  providers: NO_SERVERS,
};
const CODEX_MODELS = {
  fetched_at: "2025-11-30T00:00:00.000Z",
  models: [
    {
      slug: "gpt-5.1-codex",
      display_name: "GPT-5.1 Codex",
      description: "Coding model",
      default_reasoning_level: "medium",
      supported_reasoning_levels: [
        { effort: "low", description: "Fast" },
        { effort: "medium", description: "Balanced" },
        { effort: "high", description: "Deep" },
      ],
    },
    {
      slug: "gpt-5.1",
      display_name: "GPT-5.1",
      description: "General model",
      default_reasoning_level: "low",
      supported_reasoning_levels: [
        { effort: "minimal", description: "Minimal" },
        { effort: "low", description: "Fast" },
        { effort: "high", description: "Deep" },
      ],
    },
    { slug: "gpt-5-mini", display_name: "GPT-5 Mini", description: "Small model" },
  ],
};
const LOCAL = {
  activeRoute: {
    providerId: "local",
    modelId: "alpha",
    backendKind: "local-openai-compatible",
    localBackend: "lm-studio",
  },
  providers: {
    local: {
      localBackend: "lm-studio",
      baseUrl: "http://127.0.0.1:PORT/v1",
      backends: { unsloth: { baseUrl: "http://127.0.0.1:1/v1" } },
    },
  },
};
const LOCAL_DOWN = {
  activeRoute: {
    providerId: "local",
    modelId: "alpha",
    backendKind: "local-openai-compatible",
    localBackend: "lm-studio",
  },
  providers: NO_SERVERS,
};
const SCENARIOS: Scenario[] = [
  { name: "provider-picker", setup: { providers: CLAUDE }, open: "/providers", keys: [] },
  {
    name: "provider-picker-moved",
    setup: { providers: CLAUDE },
    open: "/providers",
    keys: [DOWN, DOWN],
  },
  {
    name: "provider-picker-native",
    setup: { providers: CLAUDE },
    open: "/providers",
    keys: [DOWN, DOWN, DOWN, DOWN, ENTER],
  },
  {
    name: "provider-picker-local",
    setup: { providers: LOCAL_DOWN },
    open: "/providers",
    keys: [DOWN, DOWN, DOWN, DOWN, DOWN, ENTER],
  },
  {
    name: "provider-picker-local-served",
    setup: { providers: LOCAL, served: ["alpha", "beta"] },
    open: "/providers",
    keys: [DOWN, DOWN, DOWN, DOWN, DOWN, ENTER, "r"],
  },
  { name: "model-picker-claude", setup: { providers: CLAUDE }, open: "/models", keys: [] },
  {
    name: "model-picker-claude-moved",
    setup: { providers: CLAUDE },
    open: "/models",
    keys: [DOWN, RIGHT],
  },
  {
    name: "model-picker-codex",
    setup: { providers: CODEX_ROUTE, codexModels: CODEX_MODELS },
    open: "/models",
    keys: [],
  },
  {
    name: "model-picker-codex-moved",
    setup: { providers: CODEX_ROUTE, codexModels: CODEX_MODELS },
    open: "/models",
    keys: [DOWN, RIGHT, RIGHT],
  },
  {
    name: "model-picker-codex-empty",
    setup: { providers: CODEX_ROUTE },
    open: "/models",
    keys: [],
  },
  {
    name: "model-picker-local",
    setup: { providers: LOCAL, served: ["alpha", "beta", "gamma"] },
    open: "/models",
    keys: [],
  },
  { name: "model-picker-local-down", setup: { providers: LOCAL_DOWN }, open: "/models", keys: [] },
  {
    name: "reasoning-picker",
    setup: { providers: CODEX_ROUTE, codexModels: CODEX_MODELS },
    open: "/reasoning",
    keys: [],
  },
  {
    name: "reasoning-picker-moved",
    setup: { providers: CODEX_ROUTE, codexModels: CODEX_MODELS },
    open: "/reasoning",
    keys: [DOWN],
  },
  { name: "auth-panel-claude", setup: { providers: CLAUDE }, open: "/auth", keys: [] },
  {
    name: "auth-panel-preference",
    setup: { providers: CODEX_ROUTE },
    open: "/auth",
    keys: ["2"],
  },
  {
    name: "provider-setup",
    setup: { providers: CLAUDE },
    open: "/providers",
    keys: [],
    action: ["openai", "launch"],
  },
  {
    name: "provider-setup-moved",
    setup: { providers: CLAUDE },
    open: "/providers",
    keys: [DOWN],
    action: ["anthropic", "launch"],
  },
];
void LEFT;
void ESC;

/** `SLOWER=3` waits three times as long, for a recording on a busy machine. */
const sleep = (ms: number) =>
  new Promise((done) => setTimeout(done, ms * Number(process.env.SLOWER ?? 1)));

function writeFile(path: string, text: string) {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, text);
}

/** The child: runs one frame and writes it to `OUT`. */
async function child(name: string, columns: number, rows: number, out: string) {
  const scenario = SCENARIOS.find((candidate) => candidate.name === name);
  if (!scenario) throw new Error(`no scenario ${name}`);
  const root = isolate();
  process.chdir(join(root, "project"));
  process.env.UBUME_CHANNEL = "local-dev";
  process.env.FORCE_COLOR = "3";
  // Where the tools would be: nowhere, and nothing on the path.
  process.env.CODEX_EXECUTABLE = "/nonexistent/codex";
  process.env.CLAUDE_EXECUTABLE = "/nonexistent/claude";
  process.env.PATH = join(root, "empty");

  let server: ReturnType<typeof Bun.serve> | undefined;
  let port = 1;
  if (scenario.setup.served) {
    const ids = scenario.setup.served;
    server = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      fetch(request) {
        if (new URL(request.url).pathname === "/v1/models") {
          return Response.json({ data: ids.map((id) => ({ id, object: "model" })) });
        }
        return new Response("not found", { status: 404 });
      },
    });
    port = server.port;
  }

  writeFile(join(root, "home", ".ubume-settings.json"), SETTINGS);
  const { getProviderWorkspaceConfigFile } = await import(
    oracle("src/core/providerLauncher/workspaceConfig.ts")
  );
  const { resolveWorkspaceRoot } = await import(oracle("src/core/workspace/workspaceRoot.ts"));
  writeFile(
    getProviderWorkspaceConfigFile(resolveWorkspaceRoot()),
    JSON.stringify(scenario.setup.providers).replaceAll("PORT", String(port)),
  );
  if (scenario.setup.codexModels !== undefined) {
    writeFile(join(root, "codex", "models_cache.json"), JSON.stringify(scenario.setup.codexModels));
  }
  if (scenario.setup.modelCache !== undefined) {
    writeFile(join(root, "home", ".ubume-model-cache.json"), JSON.stringify(scenario.setup.modelCache));
  }

  if (scenario.action) {
    // The screen the action opens has no key of its own: reach the hook's function.
    Bun.plugin({
      name: "expose-provider-action",
      setup(build) {
        build.onLoad({ filter: /useProviderRoute\.ts$/ }, async (args) => {
          const source = readFileSync(args.path, "utf8");
          const marker = "  return {\n    probeLocalBackends,";
          if (!source.includes(marker)) throw new Error("useProviderRoute changed");
          return {
            contents: source.replace(
              marker,
              `  (globalThis as any).__providerAction = handleProviderAction;\n${marker}`,
            ),
            loader: "ts",
          };
        });
      },
    });
  }

  const React = (await import(oracle("node_modules/react/index.js"))).default;
  const { render } = await import(oracle("node_modules/ink/build/index.js"));
  const { App } = await import(oracle("src/app/App.tsx"));
  const { parseLaunchArgs } = await import(oracle("src/config/launchArgs.ts"));

  const stdin = new PassThrough() as PassThrough & Record<string, unknown>;
  stdin.isTTY = true;
  stdin.setRawMode = () => {};
  stdin.ref = () => {};
  stdin.unref = () => {};
  const stdout = new EventEmitter() as EventEmitter & Record<string, unknown>;
  stdout.columns = columns;
  stdout.rows = rows;
  stdout.isTTY = true;
  const writes: string[] = [];
  stdout.write = (chunk: string) => {
    writes.push(String(chunk));
    return true;
  };
  const launchArgs = parseLaunchArgs([]).value;
  const instance = render(React.createElement(App, { launchArgs }), {
    stdin,
    stdout,
    stderr: stdout,
    debug: false,
    patchConsole: false,
    exitOnCtrlC: false,
  });
  await sleep(600);
  stdin.write(scenario.open);
  await sleep(300);
  stdin.write(ENTER);
  await sleep(500);
  for (const key of scenario.keys) {
    stdin.write(key);
    await sleep(300);
  }
  if (scenario.action) {
    (globalThis as any).__providerAction(...scenario.action);
    await sleep(800);
  }
  await sleep(300);
  const last = writes.join("");
  instance.unmount();
  await sleep(100);
  writeFileSync(out, last);
  server?.stop(true);
  process.exit(0);
}

function strip(text: string): string {
  // biome-ignore lint/suspicious/noControlCharactersInRegex: strips terminal escapes.
  return text.replace(/\x1b\[[0-9;?]*[A-Za-z]/g, "");
}

if (process.env.CHILD) {
  const [name, columns, rows, out] = process.env.CHILD.split("|");
  await child(name!, Number(columns), Number(rows), out!);
} else {
  const only = process.env.ONLY;
  const show = process.env.SHOW === "1";
  const frames: {
    name: string;
    columns: number;
    rows: number;
    setup: Setup;
    open: string;
    keys: string[];
    action: [string, string] | null;
    ansi: string;
  }[] = [];
  for (const scenario of SCENARIOS) {
    if (only && !scenario.name.startsWith(only)) continue;
    for (const [columns, rows] of SIZES) {
      const out = join(tmpdir(), `ubume-routing-${process.pid}-${scenario.name}-${columns}.out`);
      const ran = spawnSync("bun", [import.meta.path], {
        env: { ...process.env, CHILD: `${scenario.name}|${columns}|${rows}|${out}` },
        stdio: ["ignore", "inherit", "inherit"],
        timeout: 60000,
      });
      if (ran.status !== 0) throw new Error(`${scenario.name} ${columns}x${rows} failed`);
      const ansi = readFileSync(out, "utf8");
      frames.push({
        name: scenario.name,
        columns,
        rows,
        setup: scenario.setup,
        open: scenario.open,
        keys: scenario.keys,
        action: scenario.action ?? null,
        ansi,
      });
      if (show) {
        const lastFrame = strip(ansi.slice(ansi.lastIndexOf("\x1b[2K")));
        console.log(`=== ${scenario.name} ${columns}x${rows}`);
        console.log(lastFrame.split("\n").slice(-rows).join("\n"));
      }
    }
  }
  if (!only) writeGolden("cli", "overlays_routing_screens.json", { frames });
}

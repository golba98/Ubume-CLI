/**
 * Goldens for `useModelPickerModel`: what the model picker shows, from the real hook rendered
 * under the reference's Ink and React.
 *
 * Each case sets up a pending provider, an active route, saved settings, OpenAI capabilities,
 * provider errors, rejected models and (for Local) a server transaction, then reads what the
 * hook returns. The catalogs of the other providers are the built-in ones of an isolated home.
 *
 * Since the redesign a level belongs to the model it was picked for, and the level the picker
 * starts from is Ubume's own rule. So every level saved here is saved with its model, and
 * `modelPickerCurrentReasoning` is not recorded.
 *
 * For Codex (`openai`) `modelPickerCurrentModel` is not recorded either: the reference looks for
 * it in a short list built into the program, not in the list it shows. Ubume looks in the shown
 * list (tests in `reasoning_pickers.rs`). So where Codex has rejected a model this session,
 * which decides the message about the picker, that message is not recorded either.
 *
 * Ubume also lists the Claude model in use when no list names it, which the reference does not.
 * So an active Anthropic route here always names a built-in model; what Ubume adds has tests of
 * its own.
 */
import { EventEmitter } from "node:events";
import { PassThrough } from "node:stream";
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";

const root = isolate();
const workspaceRoot = `${root}/project`;

const React = (await import(oracle("node_modules/react/index.js"))).default;
const { render, Text } = await import(oracle("node_modules/ink/build/index.js"));
const { useModelPickerModel } = await import(oracle("src/app/models/useModelPickerModel.ts"));
const { SelectionCoordinator } = await import(oracle("src/core/models/selectionCoordinator.ts"));
const { providerConnectionKey } = await import(oracle("src/core/models/modelCatalog.ts"));
const { buildProviderRegistry } = await import(oracle("src/core/providerLauncher/registry.ts"));
const { discoverProviderModels } = await import(oracle("src/core/providerRuntime/registry.ts"));

const random = rng(20261217);
const providers = ["openai", "anthropic", "google", "local", "mistral"];
const backendKinds: Record<string, string> = {
  openai: "codex-cli-auth",
  anthropic: "claude-code-auth",
  google: "antigravity-cli-auth",
  local: "local-openai-compatible",
  mistral: "mistral-vibe-cli-auth",
};
const efforts = ["low", "medium", "high", "xhigh", "max"];

// The built-in model ids of every provider other than OpenAI, in an isolated home.
const builtIn: Record<string, string[]> = {};
for (const id of providers) {
  if (id === "openai") continue;
  builtIn[id] = discoverProviderModels(id, { cwd: workspaceRoot }).models.map((m: { modelId: string }) => m.modelId);
}
const openAiIds = ["gpt-5", "gpt-5-codex", "gpt-5-mini", "o3"];
const poolFor = (id: string) => [...(id === "openai" ? openAiIds : (builtIn[id] ?? [])), "unlisted-model"];

const level = (id: string) => ({ id, label: id, description: null });
function capability(model: string) {
  const supported = random() < 0.7 ? efforts.filter(() => random() < 0.6).map(level) : null;
  return {
    id: model,
    model,
    label: model.toUpperCase(),
    description: null,
    available: random() < 0.85,
    hidden: random() < 0.15,
    isDefault: false,
    defaultReasoningLevel: supported?.length && random() < 0.7 ? supported[0].id : null,
    supportedReasoningLevels: supported,
    reasoningLevelCount: supported ? supported.length : null,
    source: "runtime",
    raw: null,
  };
}

function scenario() {
  const activeProvider = pick(random, providers);
  const pending = random() < 0.55 ? pick(random, providers) : null;
  const backend = pick(random, ["lm-studio", "unsloth"]);
  const activeRoute: Record<string, unknown> = {
    providerId: activeProvider,
    modelId: pick(random, poolFor(activeProvider)),
    backendKind: backendKinds[activeProvider],
  };
  if (activeProvider === "local") activeRoute.localBackend = backend;
  const settings: Record<string, Record<string, unknown>> = {};
  for (const id of providers) {
    if (random() < 0.5) continue;
    const entry: Record<string, unknown> = {};
    if (random() < 0.7) entry.currentModel = pick(random, poolFor(id));
    if (random() < 0.6) {
      entry.models = Object.fromEntries(
        poolFor(id)
          .filter(() => random() < 0.4)
          .map((model) => [model, { reasoningPreference: pick(random, efforts) }]),
      );
    }
    const itsLevel = (entry.models as Record<string, { reasoningPreference: string }> | undefined)?.[entry.currentModel as string];
    if (itsLevel) entry.currentReasoning = itsLevel.reasoningPreference;
    if (id === "local") {
      entry.localBackend = pick(random, ["lm-studio", "unsloth"]);
      if (random() < 0.6) entry.backends = { unsloth: { currentModel: "unsloth-saved", models: { "unsloth-saved": { reasoningPreference: "low" } } } };
    }
    settings[id] = entry;
  }
  const config = { activeRoute, providers: settings };
  let capabilities: unknown = null;
  const roll = random();
  if (roll < 0.35) {
    capabilities = {
      status: "ready",
      source: "runtime",
      models: openAiIds.filter(() => random() < 0.8).map(capability),
      discoveredAt: 1,
      executable: null,
      error: null,
    };
  } else if (roll < 0.6) {
    capabilities = {
      status: "fallback",
      source: "fallback",
      models: openAiIds.filter(() => random() < 0.5).map(capability),
      discoveredAt: 1,
      executable: null,
      error: random() < 0.5 ? "Codex is offline" : null,
    };
  }
  const errors: Record<string, string> = {};
  for (const id of providers) if (random() < 0.2) errors[id] = `${id} could not list models.`;
  const rejected: { providerId: string; model: string }[] = [];
  for (let i = int(random, 0, 2); i > 0; i--) {
    const providerId = pick(random, providers);
    rejected.push({ providerId, model: pick(random, poolFor(providerId)) });
  }
  let local: Record<string, unknown> | null = null;
  if (random() < 0.45) {
    const localBackend = pick(random, ["lm-studio", "unsloth"]);
    const phase = pick(random, ["checking", "picking", "failed", "validating"]);
    const hasDiscovery = random() < 0.6;
    local = {
      backend: localBackend,
      config: random() < 0.6 ? { localBackend, currentModel: "candidate-saved", models: { "candidate-model": { reasoningPreference: "max" } } } : {},
      phase,
      message: random() < 0.5 ? "The server said no." : null,
      discovery: hasDiscovery
        ? {
            providerId: "local",
            status: pick(random, ["ready", "not-configured"]),
            backendKind: "local-openai-compatible",
            models: ["candidate-model", "candidate-saved", "other"].filter(() => random() < 0.7).map((m) => ({ id: m, modelId: m, label: m, ...(random() < 0.3 ? { available: false } : {}) })),
            ...(random() < 0.4 ? { message: "Discovery note." } : {}),
          }
        : null,
    };
  }
  return {
    pending,
    config,
    model: pick(random, poolFor(activeProvider)),
    reasoningLevel: pick(random, efforts),
    capabilities,
    errors,
    rejected,
    local,
  };
}

function streams() {
  const stdin = new PassThrough() as PassThrough & { isTTY: boolean; setRawMode: () => void; ref: () => void; unref: () => void };
  stdin.isTTY = true;
  stdin.setRawMode = () => {};
  stdin.ref = () => {};
  stdin.unref = () => {};
  const stdout = new EventEmitter() as EventEmitter & { columns: number; rows: number; isTTY: boolean; write: (chunk: string) => boolean };
  stdout.columns = 80;
  stdout.rows = 24;
  stdout.isTTY = true;
  stdout.write = () => true;
  return { stdin, stdout };
}

const settle = (ms = 0) => new Promise<void>((resolve) => setTimeout(resolve, ms));
let result: unknown = null;

function Harness(props: { context: Record<string, unknown> }) {
  result = useModelPickerModel(props.context);
  return React.createElement(Text, null, "picker");
}

const cases = [];
for (let index = 0; index < 400; index++) {
  const input = scenario();
  // After the scenario is drawn, so that every other case stays as it was.
  const active = input.config.activeRoute as { providerId: string; modelId: string };
  if (active.providerId === "anthropic" && !builtIn.anthropic!.includes(active.modelId)) {
    active.modelId = builtIn.anthropic![0]!;
  }
  const coordinator = new SelectionCoordinator();
  const route = input.config.activeRoute as { providerId: string; localBackend?: string };
  const connectionOf = (providerId: string) =>
    providerConnectionKey(providerId, {
      cwd: workspaceRoot,
      config: input.config,
      routeLocalBackend: route.providerId === providerId ? route.localBackend : undefined,
    });
  if (input.local) {
    const local = input.local as { backend: string; config: object; phase: string; message: string | null; discovery: object | null };
    const transition = coordinator.beginLocal(local.backend, "candidate-connection", local.config);
    coordinator.updateLocal(transition, {
      phase: local.phase,
      ...(local.message ? { message: local.message } : {}),
      ...(local.discovery ? { discovery: local.discovery } : {}),
    });
  }
  const connectionFor = (providerId: string) =>
    providerId === "local" && input.local ? "candidate-connection" : connectionOf(providerId);
  for (const { providerId, model } of input.rejected) {
    // The hook looks the evidence up under the candidate's connection for Local, else by key.
    coordinator.reject(connectionOf(providerId), model, { kind: "model-unavailable", message: "gone", retryable: false });
    if (providerId === "local" && input.local) {
      coordinator.reject(connectionFor(providerId), model, { kind: "model-unavailable", message: "gone", retryable: false });
    }
  }
  const providerRegistry = buildProviderRegistry({
    activeModel: input.model,
    workspaceRoot,
    workspaceConfig: input.config,
    diagnostics: {},
    routeErrors: {},
  });
  const context = {
    selectionCoordinator: coordinator,
    pendingRouteProviderId: input.pending,
    providerWorkspaceConfig: input.config,
    registryNonce: 0,
    workspaceRoot,
    providerModelErrors: input.errors,
    activeProviderRoute: input.config.activeRoute,
    model: input.model,
    reasoningLevel: input.reasoningLevel,
    modelCapabilities: input.capabilities,
    providerRegistry,
    selectionVersion: 0,
  };
  const { stdin, stdout } = streams();
  const app = render(React.createElement(Harness, { context }), { stdin, stdout, exitOnCtrlC: false, patchConsole: false });
  await settle();
  app.unmount();
  await settle();
  const { modelPickerCurrentReasoning: _, ...output } = JSON.parse(JSON.stringify(result));
  if ((input.pending ?? route.providerId) === "openai") {
    delete output.modelPickerCurrentModel;
    if (input.rejected.some((entry) => entry.providerId === "openai")) delete output.modelPickerEmptyMessage;
  }
  cases.push({ input, output });
}

writeGolden("cli", "app_models_picker.json", { cases });
process.exit(0);

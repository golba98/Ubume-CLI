/**
 * Records what the harness's subagent packages say: the five tools, the answers, refusals and
 * notices, descriptor checks and the listing. `crates/ubume-agent/tests/subagents.rs` replays
 * it.
 */
import { int, pick, rng, writeGolden } from "../lib.ts";
import { dsh, internals, url } from "./context_lib.ts";

const subagent = await dsh("dsh-subagent");
const delegateTool = await dsh("dsh-tool-subagent");
const controlTool = await dsh("dsh-tool-subagent-control");
const listTool = await import(
  url("dsh-tool-subagent-control").slice(1, -1).replace("index.js", "types/list-agents.js")
);
const { createUserMessage, boundContextSummary } = await dsh("dsh-llm");

const random = rng(20261222);
const signal = new AbortController().signal;

// The tools as a model is offered them, and the section of the system prompt.
const tools: Record<string, any> = {};
let section = "";
function plugin(extra: Record<string, unknown>) {
  return {
    tools: {
      register: (tool: any) => ((tools[tool.name] = tool), () => {}),
      get: (name: string) => tools[name],
    },
    on: () => {},
    get: (name: string) => extra[name],
    logger: { info: () => {}, warn: () => {} },
    sessionProjections: { register: () => {} },
    systemPrompt: {
      section: (given: any) => (section = given.text({ scope: undefined })),
      getSectionOrder: () => 0,
    },
    ...extra,
  };
}

let providerResult: any;
let startFailure: (() => never) | undefined;
let job: any;
const runs = {
  getProvider: (name: string) => ({
    name,
    inheritsParentContext: name === "fork",
    capabilities: { depthLimit: true, agentOptions: true },
    prepareContinuable: name === "spawn" ? () => ({}) : undefined,
  }),
  start: async (_name: string, _request: unknown) => {
    startFailure?.();
    return { id: "run", result: Promise.resolve(providerResult), dispose: async () => {} };
  },
  startContinuable: async () => ({ childId: "child-id", messageId: "m" }),
};
const jobs = { start: (spec: any) => ((job = spec.run()), "subagent-1") };
const delegating = plugin({ subagents: runs, jobs });
delegateTool.apply(delegating, delegateTool.Config({ provider: "spawn", toolName: "subagent", backgroundMode: "continuable" }));
delegateTool.apply(delegating, delegateTool.Config({ provider: "fork", toolName: "subagent_fork", backgroundMode: "one-shot" }));
controlTool.apply(plugin({ subagents: {} }));
listTool.apply(plugin({ subagents: {}, agents: {} }));
const schemas = Object.values(tools).map((tool: any) => ({
  name: tool.name,
  description: tool.description,
  parameters: tool.parameters,
}));

const rendered = async (name: string, args: unknown, agent: unknown) => {
  const tool = tools[name];
  const value = await tool.execute(args, { agent, signal });
  return tool.output.render(args, value)[0].text;
};
const parent = { id: "parent", options: {}, session: { requestHeader: () => undefined } };
const started = [
  await rendered("subagent", { description: "d", prompt: "p" }, parent),
  await rendered("subagent_fork", { description: "d", prompt: "p", run_in_background: true }, parent),
];

// What a waited-for child answers, and how the job of another ends.
const outputs = [
  [],
  [{ type: "text", text: "" }],
  [{ type: "text", text: "done" }],
  [{ type: "text", text: "one " }, { type: "reasoning", text: "no" }, { type: "text", text: "two\n" }],
];
const results = [];
for (const stopReason of ["completed", "aborted", "error", "max-tokens", "refusal"]) {
  for (const output of outputs) {
    providerResult = { stopReason, output };
    let text: string | undefined;
    let error: string | undefined;
    try {
      text = await rendered("subagent_fork", { description: "d", prompt: "p" }, parent);
    } catch (thrown: any) {
      error = thrown.message;
    }
    await rendered("subagent_fork", { description: "d", prompt: "p", run_in_background: true }, parent);
    results.push({ stopReason, output, text, error, job: await job.done });
  }
}
startFailure = () => {
  subagent.resolveChildDepth({ options: {}, session: { header: { delegationDepth: 3 } } }, 3);
  throw new Error("unreachable");
};
await rendered("subagent_fork", { description: "d", prompt: "p", run_in_background: true }, parent);
const tooDeep = await job.done;

// The manager's refusals and messages, from the real class.
const continuation = await internals(
  "dsh-subagent",
  "function disposalOf(activation)",
  "//#endregion\n//#region lib/types/list-children.js",
  ["SubagentContinuationManager", "continuableInitialPrompt", "agentMessage", "settlementSummary"],
  `import { SubagentError } from ${url("dsh-subagent")};
   import { createUserMessage, boundContextSummary, contentHasImage, errorChain } from ${url("dsh-llm")};`,
);
const { SubagentContinuationManager: Manager } = continuation;
const strip = ({ id, ...message }: any) => message;

const agent = (id: string, parentSession?: string) => {
  const got: any[] = [];
  return {
    id,
    status: "idle",
    session: { header: { parentSession } },
    got,
    followup: (message: any) => got.push(["followup", strip(message)]),
    steer: (message: any) => got.push(["steer", strip(message)]),
    inject: (message: any) => got.push(["inject", strip(message)]),
    cancel: () => {},
  };
};
const manager = (live: any[], activations: any[] = []) => {
  const made = Object.create(Manager.prototype);
  made.ctx = {
    agents: { get: (id: string) => live.find((each) => each.id === id) },
    get: () => undefined,
    logger: { warn: () => {} },
  };
  made.activations = new Map(activations.map((each) => [each.childId, each]));
  made.closingScopes = new Map();
  made.locks = { run: async (_id: string, work: any) => work() };
  made.draining = false;
  return made;
};
const refusal = async (work: () => unknown) => {
  try {
    await work();
    return null;
  } catch (error: any) {
    return { message: error.message, code: error.code ?? null };
  }
};
const root = agent("root");
const child = agent("child", "root");
const other = agent("other", "root");
const activation = (of: any, ancestry: any[] = []) => ({
  childId: of.id,
  parentSession: of.session.header.parentSession,
  handle: { agent: of },
  ancestry: new WeakSet([of, ...ancestry]),
  ownedChildren: new Set(),
  accepted: new Set(),
  announced: true,
  disposal: undefined,
  poke: Promise.withResolvers(),
});
const content = [{ type: "text", text: "hi" }];
const send = (on: any, from: any, to: string) => () => on.sendMessage(from, to, content, { signal });
const draining = manager([root]);
draining.draining = true;
const refusals = {
  staleSender: await refusal(send(manager([]), root, "child")),
  draining: await refusal(send(draining, root, "child")),
  notContinuable: await refusal(send(manager([root, child]), child, "root")),
  notParent: await refusal(async () => manager([root]).authorizeLineage(root, "child", "someone")),
  noExactParent: await refusal(async () => manager([]).authorizeLineage(root, "child", "root")),
  interruptStale: await refusal(() => manager([]).interrupt("child", { kind: "ancestor", agent: root })),
  interruptSelf: await refusal(() => manager([root]).interrupt("root", { kind: "ancestor", agent: root })),
  interruptOther: await refusal(() =>
    manager([root, other], [activation(child, [root])]).interrupt("child", { kind: "ancestor", agent: other }),
  ),
  interruptUnknown: await refusal(() => manager([root]).interrupt("gone", { kind: "ancestor", agent: root })),
  noParent: await refusal(send(manager([child], [activation(child, [root])]), child, "root")),
};

const messages: Record<string, unknown> = {};
{
  const to = agent("root");
  const on = manager([to, child], [activation(child, [to])]);
  await on.sendMessage(child, "root", content, { signal });
  messages.toParent = to.got[0];
}
{
  const to = agent("child", "root");
  const on = manager([root, to], [activation(to, [root])]);
  await on.sendMessage(root, "child", content, { signal });
  messages.toChild = to.got[0];
}
const settled = [];
for (const stopReason of ["completed", "aborted", "max-tokens", "refusal", "error"]) {
  for (const output of [undefined, outputs[2], outputs[3]]) {
    for (const [status, closing] of [["idle", false], ["running", false], ["idle", true]] as const) {
      const id = pick(random, ["c", "11111111-1111-4111-8111-111111111111", "long-".repeat(30), "é漢👍".repeat(14)]);
      const to = agent("root");
      to.status = status;
      const on = manager([to]);
      on.draining = closing;
      on.notifySettlement({ childId: id, parentSession: "root", announced: true }, { stopReason, ...(output ? { output } : {}) });
      settled.push({ id, stopReason, output: output ?? null, status, closing, sent: to.got[0] });
    }
  }
}
const prompts = ["parent", "11111111-1111-4111-8111-111111111111", 'a"b\\c\n\u0007é'].map((id) => ({
  id,
  text: continuation.continuableInitialPrompt(id, [])[0].text,
}));

// What a descriptor must look like.
const values = [undefined, "x", "", 1, 3, null, true, [], {}, "one-shot", "continuable"];
const keys = ["version", "mode", "provider", "label", "agentProvider", "agentModel", "agentReasoningEffort", "extra"];
const descriptors = [];
for (let index = 0; index < 1200; index += 1) {
  const data: any = {
    version: pick(random, [3, 3, 3, 3, 3, 3, 2, "3"]),
    mode: pick(random, ["continuable", "continuable", "continuable", "one-shot", "x"]),
    provider: pick(random, ["spawn", "spawn", "spawn", "spawn", "spawn", 1]),
    label: pick(random, ["l", "l", "l", "l", ""]),
    agentProvider: "p",
    agentModel: "m",
  };
  for (let change = int(random, 0, 2); change > 0; change -= 1) {
    const key = pick(random, keys);
    const value = pick(random, values);
    if (value === undefined) delete data[key];
    else data[key] = value;
  }
  const payload = random() < 0.03 ? pick(random, [null, 1, "x", []]) : data;
  let folded: any;
  let error: string | undefined;
  try {
    folded = subagent.foldSubagentDescriptor([{ type: "subagent/descriptor", data: payload }]) ?? null;
  } catch (thrown: any) {
    error = thrown.message;
  }
  descriptors.push({ data: payload, folded, error });
}

// The listing of seeded trees of sessions.
const listings = [];
for (let round = 0; round < 120; round += 1) {
  const sessions = [{ id: "root", parent: null as string | null, createdAt: 0, label: null as string | null }];
  for (let count = int(random, 0, 12); count > 0; count -= 1) {
    const id = `${pick(random, ["a", "B", "b", "_", "-", "é", "z", "10", "9"])}-${count}`;
    sessions.push({
      id,
      parent: pick(random, sessions).id,
      createdAt: int(random, 1, 3),
      label: random() < 0.7 ? pick(random, ["look", "two words", "漢字 — 👍", ""]) : null,
    });
  }
  const statuses = Object.fromEntries(sessions.map(({ id }) => [id, pick(random, ["running", "idle", "ready"])]));
  const headers = new Map(
    sessions.map((each) => [
      each.id,
      { id: each.id, createdAt: each.createdAt, ...(each.parent ? { parentSession: each.parent, origin: "subagent" } : {}) },
    ]),
  );
  const fake = {
    get: (name: string) =>
      ({
        sessionProjections: {
          snapshot: (live: any) => {
            const { label } = sessions.find((each) => each.id === live.header.id)!;
            const identity = label === null ? { mode: "one-shot", seq: 0 } : { mode: "continuable", label, seq: 0 };
            return { values: { subagent: identity } };
          },
        },
        sessions: { get: (id: string) => ({ header: headers.get(id), isOwnSeq: () => true }) },
        sessionQuery: { listSessions: async () => [...headers.values()].map((header) => ({ header })) },
      })[name],
  };
  const lister = plugin({
    agents: {
      get: (id: string) => (statuses[id] === "ready" ? undefined : { status: statuses[id] }),
    },
    subagents: {
      listChildren: (id: string) => subagent.SubagentRuntime.prototype.listChildren.call({ ctx: fake }, id),
      listDescendants: (id: string) => subagent.SubagentRuntime.prototype.listDescendants.call({ ctx: fake }, id),
    },
  });
  listTool.apply(lister);
  const from = random() < 0.8 ? "root" : pick(random, sessions).id;
  const text: Record<string, string> = {};
  for (const scope of ["children", "descendants"]) {
    text[scope] = await rendered("list_agents", { scope }, { id: from });
  }
  listings.push({ sessions: sessions.slice(1), statuses, from, ...text });
}

writeGolden("agent", "subagents.json", {
  schemas,
  section,
  started,
  results,
  tooDeep,
  refusals,
  messages,
  settled,
  prompts,
  descriptors,
  listings,
});

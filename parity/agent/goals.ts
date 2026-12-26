/**
 * Records what the harness's own goal service and goal tools do: seeded sequences of turns,
 * tool calls and driver changes on one session, the fold of hand-damaged logs, the round
 * prompt and the tools' definitions. `crates/ubume-agent/tests/goals.rs` replays them.
 */
import { load, pick, rng, int, writeGolden } from "../lib.ts";

const dsh = (name: string) => load(`node_modules/@deepseek-ai/${name}/lib/index.js`);
const { Context, Service } = await load("node_modules/@deepseek-ai/cordis/lib/index.js");
const goalModule = await dsh("dsh-goal");
const toolGoal = await dsh("dsh-tool-goal");
const { renderGoalRoundPrompt } = await dsh("dsh-goal-round-driver");

let now = 1_800_000_000_000;
Date.now = () => now;

// biome-ignore lint/suspicious/noExplicitAny: untyped harness objects.
type Any = any;

let projection: Any;
const sections: string[] = [];
const tools = new Map<string, Any>();
const states = new Map<string, Any>();
let current: Any;
let root = true;

/** The folded state of a session, built entry by entry as the registry does. */
function goalState(session: Any) {
  let state = projection.init();
  for (const event of session.events) state = projection.apply(state, event);
  return state;
}

class Agents extends Service {
  constructor(ctx: unknown) {
    super(ctx, "agents");
  }
  get(id: string) {
    return current?.id === id ? current : undefined;
  }
  roots() {
    return root ? [current] : [];
  }
  currentInitiator() {
    return current;
  }
}
class Projections extends Service {
  constructor(ctx: unknown) {
    super(ctx, "sessionProjections");
  }
  register(definition: Any) {
    projection = definition;
  }
  stateOf(session: Any, key: string) {
    if (key === "goal") return goalState(session);
    let openTurnStartSeq: number | null = null;
    for (const event of session.events) {
      if (event.type === "turn/start") openTurnStartSeq = event.seq;
      if (event.type === "turn/end") openTurnStartSeq = null;
    }
    return { openTurnStartSeq };
  }
}
class Tools extends Service {
  constructor(ctx: unknown) {
    super(ctx, "tools");
  }
  register(tool: Any) {
    tools.set(tool.name, tool);
  }
}
class SystemPrompt extends Service {
  constructor(ctx: unknown) {
    super(ctx, "systemPrompt");
  }
  getSectionOrder() {
    return 0;
  }
  section(section: Any) {
    sections.push(section.text);
  }
}

const ctx = new Context();
for (const service of [Agents, Projections, Tools, SystemPrompt]) await ctx.plugin(service);
await ctx.plugin(goalModule.GoalService, {});
await ctx.plugin(toolGoal, {});
await new Promise((resolve) => setTimeout(resolve, 50));
const goals = ctx.get("goals");
if (!goals || tools.size !== 3) throw new Error("the goal plugins did not start");

function newSession(id: string) {
  const session: Any = {
    id,
    events: [] as Any[],
    get seq() {
      return session.events.length;
    },
    append(type: string, data: unknown) {
      const event = { type, data: structuredClone(data), seq: session.events.length, time: now };
      session.events.push(event);
      ctx.emit("session/event", session, event);
      return event;
    },
    snapshotEvents: () => [...session.events],
  };
  return session;
}

const describe = (error: Any) => ({
  message: error.message,
  ...(error.code === undefined ? {} : { name: error.name, code: error.code }),
});

const OBJECTIVES = [
  "ship it",
  "  make every test pass\n",
  "",
  "   ",
  '\u00a0quote " \\ \n tab\t \u2028 \u0001 done\u00a0',
  "漢字 and é and 👩‍👩‍👧‍👦 ".repeat(8),
  `${"x".repeat(108)}😀 the pair sits on the cut`,
  `${"y".repeat(109)}😀 and here`,
  "z".repeat(3000),
];
const CAPS = [undefined, undefined, undefined, undefined, undefined, undefined, undefined, 0, 1, 2, 3, 4, -1, 2.5, 256, 9007199254740992, 1e300];
const REASONS = [undefined, "", "   ", "the disk is full", '  "quoted" reason\n ', "r".repeat(400)];
const ACTIONS = ["edit", "pause", "resume", "complete", "blocked"];

/** A scenario: the steps with what each of them appended and answered. */
async function scenario(seed: number, wrapup?: { objective: string; reason?: string }) {
  const random = rng(seed);
  const session = newSession(`s${seed}`);
  current = { id: session.id, session, status: "running" };
  root = random() > 0.12;
  const agent = current;
  now = 1_800_000_000_000;
  const steps: Any[] = [];
  const ids: string[] = [];
  const goalNow = () => goalState(session).current;

  const add = (type: string, data: unknown) => {
    session.append(type, data);
    steps.push({ append: [type, data] });
  };
  let turn = 0;
  const openTurn = (kind: string) => {
    if (turn > 0) add("turn/end", { turn, reason: { kind: "completed" } });
    turn += 1;
    add("turn/start", { turn });
    const goal = goalNow();
    const said = (source: unknown) =>
      add("user/message", { content: [{ type: "text", text: "hi" }], source, role: "user", id: `m${steps.length}` });
    if (kind === "round" && goal?.goal.phase === "active" && goal.roundsStarted < goal.goal.maxGoalRounds) {
      said({ kind: "goal", goalId: goal.goal.id, revision: goal.goal.revision, round: goal.roundsStarted + 1 });
    } else if (kind === "user") said({ kind: "user" });
    else if (kind === "plugin") said({ kind: "plugin", plugin: "x" });
  };

  const args = (tool: string) => {
    const goal = goalNow();
    if (tool === "create_goal") {
      const cap = pick(random, CAPS);
      return { objective: random() < 0.6 ? "ship it" : pick(random, OBJECTIVES), ...(cap === undefined ? {} : { max_goal_rounds: cap }) };
    }
    if (tool === "get_goal") return {};
    const id = goal?.goal.id ?? "goal-none";
    const revision = goal?.goal.revision ?? 1;
    const action = pick(random, ACTIONS);
    const result: Any = {
      goal_id: random() < 0.95 ? id : pick(random, ["", ` ${id}`, `${id}\n`, "goal-other"]),
      revision: random() < 0.93 ? revision : pick(random, [0, -1, 1.5, revision + 1, revision - 1, 1e300]),
      action,
    };
    // Mostly the fields that fit the action, so that changes happen.
    const stray = random() < 0.08;
    if ((action === "edit" && random() < 0.6) || stray) result.objective = pick(random, [...OBJECTIVES, ""]);
    if ((action === "edit" && random() < 0.6) || stray) {
      const cap = pick(random, CAPS);
      if (cap !== undefined) result.max_goal_rounds = cap;
    }
    if (action === "blocked" || stray) {
      const reason = pick(random, REASONS);
      if (reason !== undefined) result.blocked_reason = reason;
    }
    return result;
  };

  const record = async (step: Any, run: () => unknown) => {
    const before = session.events.length;
    const contexts: Any[] = [];
    try {
      step.ok = await run();
    } catch (error) {
      step.error = describe(error);
    }
    step.changes = session.events.slice(before).map((event: Any) => event.data);
    step.contexts = contexts;
    steps.push(step);
  };

  const call = async (tool: string, fixed?: unknown) => {
    const step: Any = { call: tool, args: fixed ?? args(tool), now, root };
    const contexts: Any[] = [];
    await record(step, async () => {
      const definition = tools.get(tool);
      const exec = {
        agent,
        deferContext: (message: Any) => contexts.push({ ...message, id: undefined }),
      };
      const value = await definition.execute(structuredClone(step.args), exec);
      return definition.output.render(step.args, value)[0].text;
    });
    step.contexts = contexts;
  };

  openTurn("user");
  // A goal that ends inside one of its own rounds, so that the closing message is asked for.
  if (wrapup) {
    root = true;
    await call("create_goal", { objective: wrapup.objective });
    for (const rounds of [1, 2, 3]) {
      openTurn("round");
      if (rounds < 3) continue;
      const found = goalNow().goal;
      const action = wrapup.reason === undefined ? "complete" : "blocked";
      await call("update_goal", { goal_id: found.id, revision: found.revision, action, ...(wrapup.reason === undefined ? {} : { blocked_reason: wrapup.reason }) });
      ids.push(found.id);
    }
  }
  for (let index = 0; index < (wrapup ? 0 : 80); index += 1) {
    now += pick(random, [1, 5, 1000, -200]);
    const choice = random();
    if (choice < 0.24) openTurn(pick(random, ["user", "user", "user", "user", "round", "round", "round", "round", "plugin", "none"]));
    else if (choice < 0.25) add("turn/end", { turn, reason: { kind: "completed" } });
    else if (choice < 0.3) {
      ctx.emit("agent/session-start", { agent });
      steps.push({ resumed: true });
    } else if (choice < 0.32) {
      goals.disarm(agent);
      steps.push({ disarm: true });
    } else if (choice < 0.37) {
      const goal = goalNow()?.goal;
      const ref = { id: goal?.id ?? "goal-none", revision: goal?.revision ?? 1 };
      if (random() < 0.5) await record({ pause: ref, now }, () => void goals.pause(agent, ref));
      else {
        const reason = { code: pick(random, ["round-limit", "queue-failed", "prompt-rejected"]), message: pick(random, ["Goal reached its configured limit of 3 rounds.", "  spaced  ", "  "]) };
        await record({ block: ref, reason, now }, () => void goals.block(agent, ref, reason));
      }
    } else {
      const has = goalNow() !== null;
      await call(random() < (has ? 0.08 : 0.55) ? "create_goal" : random() < 0.1 ? "get_goal" : "update_goal");
    }
    for (const event of session.events) {
      if (event.type === "goal/change" && !ids.includes(event.data.goal.id)) ids.push(event.data.goal.id);
    }
  }
  let text = JSON.stringify(steps);
  ids.forEach((id, index) => {
    text = text.replaceAll(id, `goal-${index + 1}`);
  });
  return JSON.parse(text);
}

const scenarios: Any[] = [];
for (let seed = 1; seed <= 70; seed += 1) scenarios.push(await scenario(seed));
for (const [index, objective] of OBJECTIVES.filter((text) => text.trim()).entries()) {
  scenarios.push(await scenario(1000 + index * 2, { objective }));
  scenarios.push(await scenario(1001 + index * 2, { objective, reason: REASONS.filter((text) => text?.trim())[index % 3] }));
}

// Logs that break a rule, and a few that do not.
const goal = { id: "goal-1", revision: 1, objective: "o", phase: "active", maxGoalRounds: 3 };
const create = { kind: "goal/change", version: 1, operation: "create", goal, roundsStarted: 0, createdAt: 10, updatedAt: 10 };
const next = (operation: string, changes: object, extra: object = {}) => ({
  ...create, operation, goal: { ...goal, revision: 2, ...changes }, updatedAt: 11, ...extra,
});
const round = (values: object) => ["user/message", { source: { kind: "goal", goalId: "goal-1", revision: 1, round: 1, ...values } }];
const change = (data: unknown) => ["goal/change", data];
const logs: Any[] = [];
const damaged: unknown[] = [
  5, null, [], {}, { kind: "other" },
  ...[undefined, 2, "1", null, true, {}, [1, null]].map((version) => ({ ...create, version })),
  ...[undefined, "other", 3].map((operation) => ({ ...create, operation })),
  { ...create, extra: 1 }, { ...create, createdAt: undefined },
  ...["createdAt", "updatedAt", "roundsStarted"].flatMap((key) => [-1, 1.5, "1", 9007199254740992].map((value) => ({ ...create, [key]: value }))),
  { ...create, updatedAt: 9 },
  ...[null, 3, []].map((value) => ({ ...create, goal: value })),
  ...[{ id: "" }, { id: 1 }, { objective: "" }, { objective: " o" }, { objective: 1 }, { phase: "x" }, { phase: "blocked" }, { extra: 1 }, { revision: 0 }, { revision: 1.5 }, { maxGoalRounds: 0 }, { maxGoalRounds: "3" }, { phase: "paused" }, { revision: 2 }].map((changes) => ({ ...create, goal: { ...goal, ...changes } })),
  ...[1, { code: "a" }, { code: "A", message: "m" }, { code: "a-", message: "m" }, { code: "1a", message: "m" }, { code: "a", message: " m" }, { code: "a", message: "" }, { code: "a", message: "m", x: 1 }, { code: "a1-2b", message: "m" }].map((blockedReason) => ({ ...create, goal: { ...goal, phase: "blocked", blockedReason } })),
  { ...create, roundsStarted: 1 },
  { kind: "goal/change", version: 1, operation: "clear", cleared: { id: "goal-1", revision: 2 }, clearedAt: 12 },
];
for (const data of damaged) logs.push([change(data)]);
const clear = (cleared: unknown, clearedAt: unknown = 12, extra: object = {}) =>
  change({ kind: "goal/change", version: 1, operation: "clear", cleared, clearedAt, ...extra });
const afterCreate: unknown[] = [
  change(create),
  change({ ...create, goal: { ...goal, id: "goal-2" } }),
  change(next("edit", { objective: "p", maxGoalRounds: 9 })),
  change(next("edit", { phase: "paused" })),
  change(next("edit", { id: "goal-2" })),
  change(next("edit", { revision: 3 })),
  change(next("edit", {}, { createdAt: 9 })),
  change(next("edit", {}, { updatedAt: 9, createdAt: 9 })),
  change(next("edit", {}, { roundsStarted: 1 })),
  change(next("pause", { phase: "paused" })),
  change(next("pause", { phase: "paused", objective: "p" })),
  change(next("pause", { phase: "active" })),
  change(next("resume", { phase: "active" })),
  change(next("resume", { phase: "paused" })),
  change(next("complete", { phase: "complete" })),
  change(next("complete", { phase: "active" })),
  change(next("block", { phase: "blocked", blockedReason: { code: "a", message: "m" } })),
  change(next("block", { phase: "active" })),
  round({}), round({ round: 2 }), round({ revision: 2 }), round({ goalId: "goal-2" }), round({ goalId: "" }),
  round({ goalId: 1 }), round({ revision: 0 }), round({ round: 1.5 }), round({ round: 0 }),
  ["user/message", { source: { kind: "user" } }],
  clear({ id: "goal-1", revision: 2 }), clear({ id: "goal-1", revision: 3 }), clear({ id: "goal-1", revision: 2 }, 9),
  clear({ id: "", revision: 2 }), clear({ id: "goal-1" }), clear({ id: "goal-1", revision: 0 }),
  clear({ id: "goal-1", revision: 2 }, -1), clear({ id: "goal-1", revision: 2 }, 12, { x: 1 }),
];
for (const entry of afterCreate) logs.push([change(create), entry]);
logs.push([round({})], [change(next("edit", {}))], [clear({ id: "goal-1", revision: 2 })]);
logs.push([change(create), change(next("complete", { phase: "complete" })), change({ ...create, goal: { ...goal, id: "goal-2" } })]);
logs.push([change(create), change(next("complete", { phase: "complete" })), change(create)]);
logs.push([change(create), clear({ id: "goal-1", revision: 2 }), change(create)]);
logs.push([change(create), round({}), round({ round: 2 }), round({ round: 3 }), round({ round: 4 })]);

const folds = logs.map((entries: Any[]) => {
  // Through the text form, as a log on disk is.
  const events = JSON.parse(JSON.stringify(entries)).map(([type, data]: Any, seq: number) => ({ type, data, seq }));
  let state = projection.init();
  for (const event of events) state = projection.apply(state, event);
  return {
    events: events.map((event: Any) => [event.type, event.data]),
    ...(state.failure !== null ? { error: state.failure } : { goal: state.current }),
  };
});

const prompts = OBJECTIVES.map((objective, index) => ({
  objective,
  round: index + 1,
  max: 256,
  text: renderGoalRoundPrompt({ objective, maxGoalRounds: 256 }, index + 1)[0].text,
}));

writeGolden("agent", "goals.json", {
  tools: [...tools.values()].map((tool) => ({ name: tool.name, description: tool.description, parameters: tool.parameters })),
  section: sections[0],
  prompts,
  folds,
  scenarios,
});
process.exit(0);

/**
 * Records the schemas, answers and refusals of the harness's `todo_write` and `exit_plan_mode`
 * tools. `crates/ubume-agent/tests/todo_plan.rs` replays them.
 */
import { writeGolden } from "../lib.ts";
import { Context, Service, dsh } from "./context_lib.ts";

const todo = await dsh("dsh-tool-todo");
const planMode = await dsh("dsh-plan-mode");
const questions = await dsh("dsh-user-questions");

const registered = new Map<string, any>();
const tools = { register: (definition: any) => registered.set(definition.name, definition) };
todo.apply({ tools, sessionProjections: { register() {} } }, { allowParallelInProgress: true });

let active = false;
let agent: any;
class Tools extends Service {
  constructor(ctx: unknown) { super(ctx, "tools"); }
  register(definition: any) { tools.register(definition); }
}
class SystemPrompt extends Service {
  constructor(ctx: unknown) { super(ctx, "systemPrompt"); }
  section() {}
  getSectionOrder() { return 0; }
}
class Projections extends Service {
  constructor(ctx: unknown) { super(ctx, "sessionProjections"); }
  register() {}
  stateOf() { return { active }; }
}
class Agents extends Service {
  constructor(ctx: unknown) { super(ctx, "agents"); }
  get() { return agent; }
  roots() { return [agent]; }
}
const ctx = new Context();
await ctx.plugin(Tools);
await ctx.plugin(SystemPrompt);
await ctx.plugin(Projections);
await ctx.plugin(Agents);
await ctx.plugin(questions.default);
await ctx.plugin(planMode.default, { section: "Plan." });
agent = { id: "a", session: {}, ctx };

const schemas = ["todo_write", "exit_plan_mode"].map((name) => {
  const { description, parameters } = registered.get(name);
  return { name, description, parameters };
});

async function run(name: string, args: unknown, appended: unknown[]) {
  const definition = registered.get(name);
  const exec = { agent: { ...agent, session: { append: (kind: string, data: unknown) => appended.push([kind, data]) } }, signal: new AbortController().signal };
  if (name === "exit_plan_mode") {
    agent = { id: "a", session: exec.agent.session };
    exec.agent = agent;
  }
  try {
    const value = await definition.execute(args, exec);
    return { text: definition.output.render(args, value)[0].text, error: false };
  } catch (error) {
    return { text: `Error: ${(error as Error).message}`, error: true };
  }
}

const item = (content: string, status = "pending") => ({ content, status });
const lists = [
  [],
  [item("one")],
  [item("one", "in_progress"), item("two", "in_progress"), item("three", "completed"), item("four")],
  [item("  padded \n\t"), item("\ufeff\u00a0wide\u3000", "completed")],
  [item("\u0085kept\u0085"), item("\u200bkept")],
  [item("")],
  [item("   \u2028 ")],
  [item("a"), item(" a ")],
  [item('say "x"\\\n\u0007é👍'), item('say "x"\\\n\u0007é👍', "completed")],
  [item("first"), item(""), item("first")],
  [item("A"), item("a")],
];
const todos = [];
for (const list of lists) {
  const appended: unknown[] = [];
  const result = await run("todo_write", { todos: list }, appended);
  todos.push({ todos: list, ...result, appended });
}

const plans = [];
for (const on of [false, true]) {
  for (const plan of ["# Plan", "  # Plan  \n", "#\nPlan", "#\u00a0Plan", "#\u0085Plan", "## Plan", "#Plan", "#", "# ", "Plan", "", "text\n# Plan", "\ufeff# Plan"]) {
    active = on;
    plans.push({ active: on, plan, ...(await run("exit_plan_mode", { plan }, [])) });
  }
}

writeGolden("agent", "todo_plan.json", { schemas, todos, plans });

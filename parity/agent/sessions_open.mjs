/**
 * The reference's side of the live tests in `crates/ubume-agent/tests/sessions_live.rs`.
 *
 *   node sessions_open.mjs <reference> <root> open <id>...   what it restores of each session
 *   node sessions_open.mjs <reference> <root> write          writes sessions, then restores them
 */
import { reference, restore } from "./sessions_lib.mjs";

const [folder, root, command, ...ids] = process.argv.slice(2);
const ref = await reference(folder);

if (command === "write") {
  const persistence = await ref.open(root);
  const meta = { version: 0, id: "from-reference", createdAt: 1000, cwd: "/work/project", isSeeded: false, delegationDepth: 0 };
  await persistence.create(meta);
  const at = (type, seq, data, extra = {}) => ({ type, seq, time: 2000 + seq, data, ...extra });
  const piece = (seq, text) => at("assistant/chunk", seq, { turn: 1, step: 1, chunk: { type: "text-delta", index: 0, text } });
  await persistence.append(meta.id, [
    at("turn/start", 0, { turn: 1 }),
    at("user/message", 1, { content: [{ type: "text", text: "hi 👋" }], source: { kind: "user" }, role: "user", id: "u" }, { surfaceOp: "append" }),
    at("step/start", 2, { turn: 1, step: 1 }),
  ]);
  await persistence.append(meta.id, ["a", "b", "c", "d"].map((text, index) => piece(3 + index, text)));
  await persistence.append(meta.id, [
    at("assistant/message", 7, { turn: 1, step: 1, message: { role: "assistant", content: [{ type: "text", text: "abcd" }], source: { kind: "model", provider: "p", model: "m" }, id: "a" } }, { sourceEventSeqs: [3, 4, 5, 6], surfaceOp: "append" }),
  ]);
  ids.push(meta.id);
}

const restored = {};
for (const id of ids) restored[id] = await restore(ref, root, id);
process.stdout.write(JSON.stringify(restored));

/**
 * Checks that the reference reads what the Rust port writes. It writes no golden: it runs the
 * ignored Rust tests in `crates/ubume-core/tests/workspace_store_interop.rs` against a fresh
 * folder and then, with the reference's own code, checks that:
 *
 * - a conversation Rust saved loads with the record Rust meant, lists, and saving it again
 *   at the same time writes the same bytes;
 * - a lease left by an exited Rust process does not block the conversation;
 * - an interrupted restore Rust left behind blocks the workspace and rolls back;
 * - a plan Rust saved reads back;
 * - while the reference holds a lease, Rust refuses it;
 * - and while a running Rust process holds one, the reference refuses it, until it is let go.
 *
 * Run from the repository root: `bun parity/core/workspace_store_interop.ts`.
 * Exits non-zero on the first mismatch.
 */
import { execFileSync, spawn } from "node:child_process";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { setSystemTime } from "bun:test";
import { isolate, load, REPO } from "../lib.ts";

// Cargo and rustup need the real home; everything the reference touches uses the isolated one.
const toolEnv = { ...process.env };
const dir = isolate();
const { ConversationStore } = await load("src/core/workspace/conversationStore.ts");
const { CheckpointStore, pendingFileRecoveries } = await load("src/core/workspace/checkpoints.ts");
const { readPlan } = await load("src/core/workspace/planStorage.ts");
const { parseWorkbench } = await load("src/session/workbenchSnapshot.ts");
const { deepStrictEqual, strictEqual, ok } = await import("node:assert/strict");

// The full workbench of the workbench goldens.
const golden = JSON.parse(readFileSync(join(REPO, "golden/core/workspace_store_workbench.json"), "utf8"));
writeFileSync(join(dir, "workbench.json"), JSON.stringify(JSON.parse(golden.cases[0].input).session));

const cargoArgs = (test: string) => ["test", "--locked", "-p", "ubume-core", "--test", "workspace_store_interop", "--", "--ignored", "--exact", test];
const cargoOptions = {
  cwd: REPO,
  env: { ...toolEnv, RUSTUP_AUTO_INSTALL: "0", UBUME_INTEROP_DIR: dir },
  stdio: ["ignore", "ignore", "inherit"] as ["ignore", "ignore", "inherit"],
};
const cargo = (test: string) => execFileSync("cargo", cargoArgs(test), cargoOptions);
cargo("write_files_for_the_reference");
const manifest = JSON.parse(readFileSync(join(dir, "manifest.json"), "utf8"));
const workspace: string = manifest.workspace;
const now = new Date(manifest.now);

// The conversation.
const conversations = new ConversationStore(workspace, { ownership: true, now: () => now });
const snapshotPath = join(conversations.rootDir, manifest.conversation, "snapshot.json");
const written = readFileSync(snapshotPath, "utf8");
const record = conversations.load(manifest.conversation);
ok(record, "the reference loads the conversation Rust saved");
deepStrictEqual(JSON.parse(JSON.stringify(record)), manifest.expected);
ok(parseWorkbench(record.session), "the workbench is valid for the reference");
deepStrictEqual(
  conversations
    .list()
    .map((entry: { id: string }) => entry.id)
    .sort(),
  [manifest.conversation, manifest.abandoned].sort(),
);
conversations.save(record);
strictEqual(readFileSync(snapshotPath, "utf8"), written, "saving it again writes the same bytes");

// The lease the exited Rust process left.
conversations.acquire(manifest.abandoned);
conversations.release();

// The interrupted restore.
deepStrictEqual(await pendingFileRecoveries(workspace), ["chat_interop"]);
const checkpoints = new CheckpointStore(workspace, "chat_interop");
strictEqual(await checkpoints.recover(), true);
deepStrictEqual(await pendingFileRecoveries(workspace), []);
strictEqual(readFileSync(join(workspace, "a.ts"), "utf8"), "a after\n");
strictEqual(existsSync(join(workspace, "b.ts")), false);
strictEqual(readFileSync(join(workspace, "c.ts"), "utf8"), "c created\n");
deepStrictEqual(JSON.parse(JSON.stringify(await checkpoints.capture())), manifest.after);

// The plan.
strictEqual(readPlan(manifest.plan), "# Plan\n\n- step é\r\n");
setSystemTime(now);
const { savePlan } = await load("src/core/workspace/planStorage.ts");
// The name ends in a random part, which differs between the two runs.
const unrandom = (name: string) => name.replace(/-[0-9a-f]{8}\.md$/, ".md");
strictEqual(
  unrandom(savePlan("# Plan\n\n- step é\r\n", workspace)),
  unrandom(manifest.plan),
  "the same name for the same time",
);
setSystemTime();

// A lease the reference holds.
const holder = new ConversationStore(workspace, { ownership: true, now: () => now });
holder.acquire("chat_held");
cargo("report_a_lease_held_by_the_reference");
const lease = JSON.parse(readFileSync(join(dir, "lease.json"), "utf8"));
holder.release();
strictEqual(lease.acquired, false, "Rust refuses a lease the reference holds");

// A lease a running Rust process holds.
const rust = spawn("cargo", cargoArgs("hold_a_lease_until_told"), cargoOptions);
const ended = new Promise<number | null>((resolve) => rust.once("close", resolve));
while (!existsSync(join(dir, "holding"))) {
  strictEqual(rust.exitCode, null, "the Rust process holds the lease");
  await Bun.sleep(50);
}
const other = new ConversationStore(workspace, { ownership: true, now: () => now });
let refusal = "";
try {
  other.acquire("chat_busy");
} catch (error) {
  refusal = (error as Error).message;
}
writeFileSync(join(dir, "let-go"), "");
strictEqual(await ended, 0, "the Rust process ends well");
// Each names the process that holds the lease.
const words = (message: string) => message.replace(/^chat_\w+/, "<chat>").replace(/process \d+/, "process <pid>");
strictEqual(words(refusal), words(lease.message), "both refuse in the same words");
other.acquire("chat_busy");
other.release();
console.log(`interop: the reference reads what Rust writes; each refuses a lease the other holds (${refusal})`);

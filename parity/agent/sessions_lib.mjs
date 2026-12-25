/** The reference's session store, driven under Node as the harness runs it. */
import { createHash } from "node:crypto";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

export async function reference(folder) {
  const load = (path) => import(pathToFileURL(join(folder, "node_modules/@deepseek-ai", path)).href);
  const { Context } = await load("cordis/lib/index.js");
  const session = await load("dsh-session/lib/index.js");
  const Persistence = (await load("dsh-session-persistence-jsonl/lib/index.js")).default;
  /** A store with nothing cached, as a new process has. */
  const open = async (root) => {
    const ctx = new Context();
    await ctx.plugin(session.default);
    await ctx.plugin(Persistence, { root });
    return ctx.sessionPersistence;
  };
  return { open, session };
}

/** An entry with its fields in one order, so both implementations give one text. */
export function canonical(event) {
  const { type, seq, time, data, sourceEventSeqs, surfaceOp, ignorable } = event;
  return { type, seq, time, data, sourceEventSeqs, surfaceOp, ignorable };
}

/** What opening a session gives: the restored entries and the model's view, or the refusal. */
export async function restore({ open, session }, root, id) {
  try {
    const persistence = await open(root);
    const loaded = await persistence.load(id);
    const { nodes } = session.foldSurface(loaded.events);
    const surface = [];
    for (const seq of nodes) {
      const event = loaded.events[seq];
      const message = session.deriveEventMessage(event);
      if (message) surface.push({ seq, sources: event.sourceEventSeqs ?? [], message });
    }
    const { isSeeded, ...header } = loaded.meta;
    if (isSeeded) header.seedLength = loaded.inheritedEventCount;
    return { header, events: loaded.events.map(canonical), nodes: [...nodes], surface };
  } catch (error) {
    const kind =
      error.name === "SessionPersistenceNotFoundError"
        ? "NotFound"
        : error.name === "SessionFormatUnsupportedError"
          ? "Unsupported"
          : "Failed";
    return { error: { kind, message: error.message.replaceAll(root, "$ROOT") } };
  }
}

export const sha256 = (text) => createHash("sha256").update(text).digest("hex");

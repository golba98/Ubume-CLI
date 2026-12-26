/**
 * Goldens for `timeline/measure/caches.ts`: long random sequences of lookups in the streaming
 * block cache (least recently used, 200 entries), the frozen row group cache (least recently
 * used, 1,200 entries) and the static row cache (never evicts), with nested builds and resets.
 * Every build returns one row whose key names the build (`<key>#<n>`), so a lookup's result
 * says which earlier build it was served from. After each operation the two sizes the
 * reference exposes are recorded.
 */
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

isolate();
const caches = await load("src/ui/timeline/measure/caches.ts");

const random = rng(20261219);
let builds = 0;
const built = (key: string) => [{ key: `${key}#${builds++}`, spans: [] }];

type Op = { cache: string; key?: string; nested?: string; result?: string; streaming: number; static: number };

function lookup(cache: string, key: string, nested: string | undefined): string {
  const build = () => {
    if (nested !== undefined) caches.getCachedStreamingBlockRows(nested, () => built(nested));
    return built(key);
  };
  const rows =
    cache === "stream"
      ? caches.getCachedStreamingBlockRows(key, build)
      : cache === "frozen"
        ? caches.getCachedFrozenRows(key, build)
        : caches.getStaticRows(key, build, { itemKey: key, itemType: "turn", innerWidth: 80 });
  return rows[0].key;
}

const sessions: { ops: Op[] }[] = [];
for (let session = 0; session < 6; session += 1) {
  caches.resetTimelineMeasureCaches();
  const ops: Op[] = [];
  const streamPool = int(random, 210, 400);
  const frozenPool = int(random, 2500, 4000);
  // Alternate sessions lean on one cache so both reach their limits between resets.
  const streamShare = session % 2 === 0 ? 0.7 : 0.15;
  const frozenShare = session % 2 === 0 ? 0.2 : 0.75;
  const recent: Record<string, string[]> = { stream: [], frozen: [], static: [] };
  for (let i = 0; i < (session % 2 === 0 ? 3500 : 6000); i += 1) {
    const roll = random();
    if (roll < 0.0003) {
      caches.resetTimelineMeasureCaches();
      ops.push({ cache: "reset", streaming: caches.__getStreamingBlockRowCacheSizeForTests(), static: caches.__getStaticRowCacheSizeForTests() });
      continue;
    }
    const cache = roll < streamShare ? "stream" : roll < streamShare + frozenShare ? "frozen" : "static";
    const pool = cache === "stream" ? streamPool : cache === "frozen" ? frozenPool : 60;
    const history = recent[cache]!;
    const key =
      history.length && random() < 0.35 ? pick(random, history) : `${cache}-${int(random, 0, pool - 1)}`;
    history.push(key);
    if (history.length > 40) history.shift();
    const nested = random() < 0.08 ? `stream-${int(random, 0, streamPool - 1)}` : undefined;
    const result = lookup(cache, key, nested);
    const op: Op = {
      cache,
      key,
      result,
      streaming: caches.__getStreamingBlockRowCacheSizeForTests(),
      static: caches.__getStaticRowCacheSizeForTests(),
    };
    if (nested !== undefined) op.nested = nested;
    ops.push(op);
  }
  sessions.push({ ops });
}

writeGolden("ui", "cards_caches.json", { runtime: runtimeInfo(), sessions });

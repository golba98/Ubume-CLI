/**
 * Goldens for `ubume_ui::render::markdown_cache`: random get/set/clear sequences against small
 * caches, recording every lookup result and, after each operation, which keys are still held.
 */
import { int, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const { MarkdownCache } = await load("src/ui/render/markdownCache.ts");
const random = rng(77120826);

type Op =
  | { op: "get"; key: string; result: number | null }
  | { op: "set"; key: string; value: number; cost: number | null }
  | { op: "clear" };

const keys = ["a", "b", "c", "d", "e", "f", "g", "h", "longer key", "漢字", "👩🏽‍💻", "", "x".repeat(12)];
const sessions = Array.from({ length: 400 }, () => {
  const maxEntries = int(random, 0, 8);
  const maxCharacters = int(random, 0, 40);
  const cache = new MarkdownCache(maxEntries, maxCharacters);
  const ops: Op[] = [];
  const held: string[][] = [];
  for (let i = 0; i < int(random, 5, 120); i += 1) {
    const roll = random();
    if (roll < 0.45) {
      const key = pick(random, keys);
      const value = cache.get(key);
      ops.push({ op: "get", key, result: value === undefined ? null : value });
    } else if (roll < 0.98) {
      const key = pick(random, keys);
      const value = int(random, 0, 1000);
      const cost = random() < 0.4 ? null : int(random, 0, 25);
      if (cost === null) cache.set(key, value);
      else cache.set(key, value, cost);
      ops.push({ op: "set", key, value, cost });
    } else {
      cache.clear();
      ops.push({ op: "clear" });
    }
    // Peek at the contents without touching the reference bits.
    // biome-ignore lint/suspicious/noExplicitAny: private field of the reference class.
    held.push([...(cache as any).entries.keys()]);
  }
  return { maxEntries, maxCharacters, ops, held };
});

writeGolden("ui", "markdown_cache.json", { runtime: runtimeInfo(), sessions });

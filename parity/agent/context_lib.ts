/**
 * Shared by the context recorders: access to the harness's modules and a compact form for the
 * long texts of the goldens.
 */
import { mkdtempSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { load, oracle } from "../lib.ts";

export const dsh = (name: string) => load(`node_modules/@deepseek-ai/${name}/lib/index.js`);
export const { Context, Service } = await load("node_modules/@deepseek-ai/cordis/lib/index.js");

/**
 * Loads declarations a package does not export, by cutting them out of its built file into a
 * module of their own.
 */
export async function internals(pkg: string, from: string, to: string, names: string[], imports = ""): Promise<any> {
  const source = readFileSync(oracle(`node_modules/@deepseek-ai/${pkg}/lib/index.js`), "utf8");
  const start = source.indexOf(from);
  const end = source.indexOf(to, start);
  if (start < 0 || end < 0) throw new Error(`${pkg} no longer has ${from}`);
  const file = join(realpathSync(mkdtempSync(join(tmpdir(), "ubume-context-"))), "part.mjs");
  writeFileSync(file, `${imports}\n${source.slice(start, end)}\nexport { ${names.join(", ")} };\n`);
  return await import(file);
}

/** The absolute URL of a harness package, for the `imports` of [`internals`]. */
export const url = (name: string) => JSON.stringify(oracle(`node_modules/@deepseek-ai/${name}/lib/index.js`));

/** Lone surrogates are dropped, as `ubume_json` drops them when it reads. */
const wellFormed = (text: string) => text.replace(/\p{Surrogate}/gu, "");

/** A long text as literal pieces and repeated units: `{"$z": ["lit", ["unit", 40]]}`. */
function packText(text: string): unknown {
  if (text.length < 200) return text;
  const points = Array.from(text);
  const parts: unknown[] = [];
  let literal = "";
  for (let at = 0; at < points.length; ) {
    let best = { period: 0, count: 0 };
    for (let period = 1; period <= 48 && at + period * 2 <= points.length; period += 1) {
      let length = period;
      while (at + length < points.length && points[at + length] === points[at + length - period]) length += 1;
      const count = Math.floor(length / period);
      if (count > 1 && count * period > best.count * best.period) best = { period, count };
    }
    if (best.period * best.count >= 100) {
      if (literal) parts.push(literal);
      literal = "";
      parts.push([points.slice(at, at + best.period).join(""), best.count]);
      at += best.period * best.count;
    } else {
      literal += points[at];
      at += 1;
    }
  }
  if (literal) parts.push(literal);
  return { $z: parts };
}

export function pack(value: unknown): unknown {
  if (typeof value === "string") return packText(wellFormed(value));
  if (Array.isArray(value)) return value.map(pack);
  if (value !== null && typeof value === "object") {
    return Object.fromEntries(
      Object.entries(value).filter(([, v]) => v !== undefined).map(([k, v]) => [wellFormed(k), pack(v)]),
    );
  }
  return value;
}

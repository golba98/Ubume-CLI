// Writes THIRD-PARTY-NOTICES.txt: the licenses of everything compiled into the program.
//
//   node npm/notices.mjs <output file>
//
// The Rust libraries come from `cargo metadata`, for every system in `npm/targets.json`; the
// libraries whose code was translated come from `npm/licenses`.

import { execFileSync } from "node:child_process";
import { readFileSync, readdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

const here = (...names) => join(import.meta.dirname, ...names);
const text = (file) => readFileSync(file, "utf8").replace(/\r\n/g, "\n").trim();

/** A license text kept in this folder. Anything else that ended up in the file is refused. */
function kept(...names) {
  const body = text(here("licenses", ...names));
  if (!/permission|redistribution/i.test(body)) throw new Error(`${names.join("/")} is not a license text`);
  return body;
}

/** The libraries linked into `ubume` for `target`, without build tools and test helpers. */
function linked(target) {
  const metadata = JSON.parse(execFileSync(
    "cargo",
    ["metadata", "--format-version", "1", "--locked", "--filter-platform", target],
    { cwd: here(".."), maxBuffer: 1 << 28, encoding: "utf8" },
  ));
  const packages = new Map(metadata.packages.map((entry) => [entry.id, entry]));
  const nodes = new Map(metadata.resolve.nodes.map((node) => [node.id, node]));
  const found = new Set();
  const queue = metadata.packages.filter((entry) => entry.name === "ubume-cli").map((entry) => entry.id);
  while (queue.length) {
    const id = queue.pop();
    if (found.has(id)) continue;
    found.add(id);
    for (const dependency of nodes.get(id).deps) {
      if (dependency.dep_kinds.some(({ kind }) => kind === null)) queue.push(dependency.pkg);
    }
  }
  return [...found].map((id) => packages.get(id)).filter((entry) => entry.source);
}

const LICENSE_FILE = /^(licen[cs]e|copying|copyright|notice|unlicense)/i;
const MIT = kept("MIT.txt");

/** The license texts shipped with a library, or the standard one when it ships none. */
function licenseTexts(entry) {
  const folder = dirname(entry.manifest_path);
  const files = readdirSync(folder, { withFileTypes: true })
    .filter((file) => file.isFile() && LICENSE_FILE.test(file.name))
    .map((file) => file.name)
    .sort();
  if (files.length) return files.map((file) => text(join(folder, file)));
  if (!/\bMIT\b/.test(entry.license ?? "")) throw new Error(`${entry.name}: no license text`);
  const holders = entry.authors.length ? entry.authors.join(", ") : `the authors of ${entry.name}`;
  return [`Copyright (c) ${holders.replace(/ <[^>]*>/g, "")}\n\n${MIT}`];
}

const libraries = new Map();
for (const { target } of JSON.parse(text(here("targets.json")))) {
  for (const entry of linked(target)) libraries.set(`${entry.name} ${entry.version}`, entry);
}

/** License text to the libraries under it: most texts are shared by many of them. */
const sections = new Map();
const add = (body, name) => sections.set(body, [...(sections.get(body) ?? []), name]);
for (const [name, entry] of [...libraries].sort(([a], [b]) => (a < b ? -1 : 1))) {
  for (const body of licenseTexts(entry)) add(body, `${name} (${entry.license})`);
}
for (const file of readdirSync(here("licenses", "ported")).sort()) {
  // `<name>@<version>.txt`, with `+` for the slash of a scoped name.
  const [, name, version] = /^(.+)@(.+)\.txt$/.exec(file);
  add(kept("ported", file), `${name.replace("+", "/")} ${version} (translated)`);
}
add(`Copyright (c) The Rust Project Contributors\n\n${MIT}`, "The Rust standard library (MIT OR Apache-2.0)");
add(kept("musl.txt"), "musl, in the Linux programs (MIT)");
add(kept("quickjs.txt"), "QuickJS, which runs the scripts of workflows (MIT)");

const line = "=".repeat(80);
const parts = [
  "Ubume includes the software listed here, under the licenses that follow.",
  `Part of the startup logo's drawing code was translated from the cairo graphics library and is
used under the Mozilla Public License 1.1. Its source is in licenses/cairo/stroke.rs and the
license in licenses/cairo/MPL-1.1.txt.`,
  `SQLite, which is also included, is in the public domain.`,
  ...[...sections].map(([body, names]) => `${line}\n${names.join("\n")}\n${line}\n\n${body}`),
];
writeFileSync(process.argv[2], `${parts.join("\n\n")}\n`);
console.log(`${libraries.size} Rust libraries, ${sections.size} license texts`);

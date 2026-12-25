// Assembles the npm package and packs it.
//
//   node npm/build.mjs <folder with the builds> <output folder> [--partial]
//
// The folder with the builds holds `<folder>/<program>` for every entry of `npm/targets.json`.
// `--partial` accepts missing ones, for trying the package on one system. Nothing is published.

import { execFileSync } from "node:child_process";
import {
  chmodSync, copyFileSync, cpSync, existsSync, mkdirSync, openSync, readFileSync, readSync, closeSync,
  rmSync, statSync, writeFileSync,
} from "node:fs";
import { join, resolve } from "node:path";

const [buildsArgument, outputArgument, ...flags] = process.argv.slice(2);
if (!outputArgument) throw new Error("usage: node npm/build.mjs <builds> <output> [--partial]");
const builds = resolve(buildsArgument);
const output = resolve(outputArgument);
const partial = flags.includes("--partial");
const root = resolve(import.meta.dirname, "..");
const json = (file) => JSON.parse(readFileSync(file, "utf8"));

const version = /^\[workspace\.package\][^[]*?^version = "([^"]+)"/ms.exec(readFileSync(join(root, "Cargo.toml"), "utf8"))?.[1];
if (!version) throw new Error("no version in Cargo.toml");

/** Which system a program was built for, from its header. */
function systemOf(file) {
  const bytes = Buffer.alloc(4096);
  const handle = openSync(file, "r");
  readSync(handle, bytes);
  closeSync(handle);
  if (bytes.readUInt32LE(0) === 0xfeedfacf) {
    return `darwin-${{ 0x0100000c: "arm64", 0x01000007: "x64" }[bytes.readUInt32LE(4)]}`;
  }
  if (bytes.readUInt32BE(0) === 0x7f454c46) {
    return `linux-${{ 0xb7: "arm64", 0x3e: "x64" }[bytes.readUInt16LE(18)]}`;
  }
  if (bytes.toString("latin1", 0, 2) === "MZ") {
    const header = bytes.readUInt32LE(0x3c);
    return `win32-${{ 0x8664: "x64", 0xaa64: "arm64" }[bytes.readUInt16LE(header + 4)]}`;
  }
  return "unknown";
}

const folder = join(output, "package");
rmSync(folder, { recursive: true, force: true });
mkdirSync(folder, { recursive: true });

const manifest = { ...json(join(root, "npm", "package.json")), version };
writeFileSync(join(folder, "package.json"), `${JSON.stringify(manifest, null, 2)}\n`);
cpSync(join(root, "npm", "bin"), join(folder, "bin"), { recursive: true });
copyFileSync(join(root, "LICENSE"), join(folder, "LICENSE"));

mkdirSync(join(folder, "licenses"));
cpSync(join(root, "npm", "licenses", "cairo"), join(folder, "licenses", "cairo"), { recursive: true });
copyFileSync(
  join(root, "crates", "ubume-ui", "src", "render", "startup_logo_raster", "stroke.rs"),
  join(folder, "licenses", "cairo", "stroke.rs"),
);
execFileSync(process.execPath, [join(root, "npm", "notices.mjs"), join(folder, "THIRD-PARTY-NOTICES.txt")], { stdio: "inherit" });

for (const { folder: system, program } of json(join(root, "npm", "targets.json"))) {
  const source = join(builds, system, program);
  if (!existsSync(source)) {
    if (!partial) throw new Error(`missing build: ${source}`);
    console.log(`left out: ${system}`);
    continue;
  }
  if (systemOf(source) !== system) throw new Error(`${source} is a program for ${systemOf(source)}`);
  const target = join(folder, "vendor", system, program);
  mkdirSync(join(folder, "vendor", system), { recursive: true });
  copyFileSync(source, target);
  chmodSync(target, 0o755);
  console.log(`${system}: ${(statSync(target).size / 1e6).toFixed(1)} MB`);
}

const npm = process.platform === "win32" ? "npm.cmd" : "npm";
const [packed] = JSON.parse(execFileSync(
  npm,
  ["pack", "--json", "--ignore-scripts", "--pack-destination", output, folder],
  { encoding: "utf8", shell: process.platform === "win32", stdio: ["ignore", "pipe", "inherit"] },
));
console.log(`${join(output, packed.filename)}: ${packed.entryCount} files, ${(packed.size / 1e6).toFixed(1)} MB packed, ${(packed.unpackedSize / 1e6).toFixed(1)} MB unpacked`);

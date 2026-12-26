/**
 * Records what the harness's `read_image` answers, run through its tool runtime with its own
 * attachment store. `crates/ubume-agent/tests/read_image.rs` replays it.
 */
import * as fs from "node:fs";
import { join } from "node:path";
import { deflateSync } from "node:zlib";
import { load, writeGolden } from "../lib.ts";

const base = fs.realpathSync(fs.mkdtempSync(join(fs.realpathSync("/var/tmp"), "ubume-read-image-")));
const ws = join(base, "ws");
const home = join(base, "home");
for (const folder of [ws, home]) fs.mkdirSync(folder, { recursive: true });

const dsh = (name: string) => load(`node_modules/@deepseek-ai/${name}/lib/index.js`);
const { Context, Service } = await load("node_modules/@deepseek-ai/cordis/lib/index.js");
const sharp = (await load("node_modules/sharp/dist/index.mjs")).default;
let vision = true;

class Policy extends Service {
  defaultMode = "workspace-write";
  constructor(ctx: unknown) {
    super(ctx, "sandboxPolicy");
  }
  resolve() {
    return { mode: "workspace-write", workspaceRoot: ws };
  }
}
class Approval extends Service {
  constructor(ctx: unknown) {
    super(ctx, "approval");
  }
  async request() {
    return "allowed-once";
  }
}
class Llm extends Service {
  constructor(ctx: unknown) {
    super(ctx, "llm");
  }
  async resolveModelInfo() {
    return { inputModalities: vision ? ["text", "image"] : ["text"] };
  }
}

const ctx = new Context();
const sandboxed = (await dsh("dsh-fs-sandbox")).default;
const policyPlugin = await dsh("dsh-fs-observation-policy");
const toolFs = await dsh("dsh-tool-fs");
const attachments = (await dsh("dsh-attachment-local")).default;
for (const [plugin, config] of [
  [Policy],
  [Approval],
  [Llm],
  [(await dsh("dsh-system-prompt")).default],
  [(await dsh("dsh-tools")).default],
  [(await dsh("dsh-subprocess-local")).default],
  [sandboxed, { cwd: ws }],
  [policyPlugin],
  [attachments, attachments.Config({ dshHome: home })],
  [toolFs, toolFs.Config({})],
] as [unknown, object?][]) {
  await ctx.plugin(plugin, config);
}
await new Promise((done) => setTimeout(done, 200));

const schema = ctx.tools
  .schemas()
  .filter((each: { name: string }) => each.name === "read_image")
  .map(({ name, description, parameters }: Record<string, unknown>) => ({ name, description, parameters }))[0];
if (!schema) throw new Error("read_image is missing");

function crc(bytes: Buffer): number {
  let value = 0xffffffff;
  for (const byte of bytes) {
    value ^= byte;
    for (let bit = 0; bit < 8; bit += 1) value = value & 1 ? 0xedb88320 ^ (value >>> 1) : value >>> 1;
  }
  return (value ^ 0xffffffff) >>> 0;
}
const u32 = (value: number) => {
  const out = Buffer.alloc(4);
  out.writeUInt32BE(value);
  return out;
};
const chunk = (type: string, body: Buffer = Buffer.alloc(0)) => {
  const named = Buffer.concat([Buffer.from(type), body]);
  return Buffer.concat([u32(body.length), named, u32(crc(named))]);
};
/** A black PNG; with `broken`, one whose pixels do not fill it. */
const png = (width: number, height: number, depth = 8, broken = false) =>
  Buffer.concat([
    Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
    chunk("IHDR", Buffer.concat([u32(width), u32(height), Buffer.from([depth, 2, 0, 0, 0])])),
    chunk("IDAT", deflateSync(Buffer.alloc(broken ? 16 : (width * 3 * (depth / 8) + 1) * height))),
    chunk("IEND"),
  ]);
const gradient = (width: number, height: number) => {
  const data = Buffer.alloc(width * height * 3);
  for (let at = 0; at < width * height; at += 1) {
    data[at * 3] = Math.round(((at % width) * 255) / width);
    data[at * 3 + 1] = Math.round((Math.floor(at / width) * 255) / height);
  }
  return sharp(data, { raw: { width, height, channels: 3 } });
};
const jpeg = await gradient(24, 16).jpeg().toBuffer();
const webp = await gradient(24, 16).webp().toBuffer();
const gif = Buffer.from("R0lGODlhAQABAIAAAP///wAAACH5BAEAAAAALAAAAAABAAEAAAICRAEAOw==", "base64");

interface Case {
  name: string;
  path: string;
  files?: Record<string, Buffer>;
  folders?: string[];
  vision?: boolean;
}
const cases: Case[] = [];
const add = (name: string, path: string, more: Partial<Case> = {}) => cases.push({ name, path, ...more });
const one = (name: string, file: string, data: Buffer) => add(name, file, { files: { [file]: data } });

add("an empty path", "  ");
add("an extension that is no picture", "a.bmp", { files: { "a.bmp": png(4, 4) } });
add("an extension in capitals that is no picture", "a.TXT");
add("a model without vision", "a.png", { files: { "a.png": png(4, 4) }, vision: false });
add("a model without vision and no file", "missing.png", { vision: false });
add("a missing file", "missing.png");
add("a folder", "folder.png", { folders: ["folder.png"] });
one("a png", "a.png", png(4, 3));
one("a jpeg", "photo.jpg", jpeg);
one("a jpeg with the long extension", "photo.JPEG", jpeg);
one("a webp", "b.webp", webp);
one("a gif", "c.gif", gif);
for (const [kind, data] of [["png", png(4, 3)], ["jpeg", jpeg], ["webp", webp], ["gif", gif]] as const) {
  one(`a ${kind} without an extension`, `${kind}-file`, data);
}
one("a file without an extension that is no picture", "notes", Buffer.from("hello"));
one("a picture extension on text", "notes.png", Buffer.from("hello"));
one("an empty picture", "empty.png", Buffer.alloc(0));
one("an empty file without an extension", "empty", Buffer.alloc(0));
one("the wrong extension", "wrong.png", jpeg);
one("a broken picture without an extension", "broken", png(64, 64, 8, true));
one("a broken picture", "broken.png", png(64, 64, 8, true));
one("a signature that lies", "lies", Buffer.concat([Buffer.from([0xff, 0xd8, 0xff]), Buffer.from("junk")]));
one("too wide", "wide.png", png(8193, 1));
one("too many pixels", "many.png", png(8001, 8001, 8, true));
add("over the byte limit", "heavy.png", { files: { "heavy.png": Buffer.concat([png(4, 4), Buffer.alloc(20 * 1024 * 1024)]) } });
one("a 16 bit picture is converted", "deep.png", png(6, 4, 16));
one("a large picture is scaled", "large.png", png(3000, 2000));
one("a picture scaled by another factor each way", "long.png", png(5001, 1001));
one("a name with spaces and marks", "my é picture (1).png", png(4, 3));
add("a path in a folder", "sub/in.png", { files: { "sub/in.png": png(5, 4) } });
add("a path that climbs", "sub/../up.png", { files: { "up.png": png(5, 4) }, folders: ["sub"] });
add("an absolute path", "${ws}/abs.png", { files: { "abs.png": png(5, 4) } });

const marked = (text: string) => text.replaceAll(ws, "${ws}");
const recorded = [];
for (const each of cases) {
  fs.rmSync(ws, { recursive: true, force: true });
  fs.mkdirSync(ws, { recursive: true });
  for (const folder of each.folders ?? []) fs.mkdirSync(join(ws, folder), { recursive: true });
  for (const [name, data] of Object.entries(each.files ?? {})) {
    fs.mkdirSync(join(ws, name, ".."), { recursive: true });
    fs.writeFileSync(join(ws, name), data);
  }
  vision = each.vision ?? true;
  const session = { id: "s", header: { cwd: ws, id: "s" }, requestHeader: () => undefined };
  const result = await ctx.tools.execute({
    callId: "c1",
    name: "read_image",
    arguments: { file_path: each.path.replaceAll("${ws}", ws) },
    agent: { session, options: { provider: "p", model: "local-model" } },
    signal: new AbortController().signal,
  });
  const [text, image] = result.content as [{ text: string }, { attachment: object } | undefined];
  // A file that ends in zeros is written as its start and their count.
  const files = Object.fromEntries(
    Object.entries(each.files ?? {}).map(([name, data]) => {
      let end = data.length;
      while (end > 0 && data[end - 1] === 0) end -= 1;
      return [name, { base64: data.subarray(0, end).toString("base64"), zeros: data.length - end }];
    }),
  );
  recorded.push({
    ...each,
    files,
    got: {
      text: marked(text.text),
      ...(result.isError ? { isError: true } : {}),
      ...(result.error?.info ? { info: result.error.info } : {}),
      ...(image ? { attachment: image.attachment } : {}),
    },
  });
}
fs.rmSync(base, { recursive: true, force: true });
console.log(recorded.map((each) => `${each.name}: ${each.got.text.split("\n").slice(0, 5).join(" | ")}`).join("\n"));
writeGolden("agent", "read_image.json", { schema, cases: recorded });
process.exit(0);

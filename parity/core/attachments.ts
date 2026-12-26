/**
 * Records what the harness's attachment store does with a few hundred small pictures: the
 * reference it returns or the error it gives, the file it stores when that differs from what
 * came in, and the version it derives for a model request.
 * `crates/ubume-core/tests/attachments.rs` replays them.
 */
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { deflateSync } from "node:zlib";
import { load, writeGolden } from "../lib.ts";

const store = await load("node_modules/@deepseek-ai/dsh-attachment-local/lib/index.js");
const sharp = (await load("node_modules/sharp/dist/index.mjs")).default;

const root = mkdtempSync(join(tmpdir(), "ubume-attachments-"));
const folder = join(root, "attachments", "v1");

// ─── Building pictures ────────────────────────────────────────────────────────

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
const SIGNATURE = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]);
const CHANNELS: Record<number, number> = { 0: 1, 2: 3, 3: 1, 4: 2, 6: 4 };

/** A PNG whose samples rise across and down it. */
function png(width: number, height: number, depth = 8, color = 2, extra: Buffer[] = [], after: Buffer[] = []): Buffer {
  const header = Buffer.concat([u32(width), u32(height), Buffer.from([depth, color, 0, 0, 0])]);
  const channels = CHANNELS[color] as number;
  const stride = Math.ceil((width * channels * depth) / 8);
  const raw = Buffer.alloc((stride + 1) * height);
  for (let y = 0; y < height; y += 1) {
    for (let x = 0; x < width; x += 1) {
      for (let c = 0; c < channels; c += 1) {
        const level = [x / Math.max(1, width - 1), y / Math.max(1, height - 1), 0.4, 0.3 + (0.7 * x) / width][
          color === 4 && c === 1 ? 3 : c
        ] as number;
        const row = y * (stride + 1) + 1;
        if (depth === 16) raw.writeUInt16BE(Math.round(level * 65535), row + (x * channels + c) * 2);
        else if (depth === 8) raw[row + x * channels + c] = color === 3 ? (x + y) % 4 : Math.round(level * 255);
        else {
          const bit = x * depth;
          const value = color === 3 ? (x + y) % Math.min(4, 1 << depth) : Math.round(level * ((1 << depth) - 1));
          raw[row + (bit >> 3)]! |= value << (8 - depth - (bit % 8));
        }
      }
    }
  }
  const palette =
    color === 3 ? [chunk("PLTE", Buffer.from([250, 10, 10, 10, 250, 10, 10, 10, 250, 128, 128, 128].slice(0, depth === 1 ? 6 : 12)))] : [];
  // A palette stands before what refers to it.
  return Buffer.concat([SIGNATURE, chunk("IHDR", header), ...palette, ...extra, chunk("IDAT", deflateSync(raw)), ...after, chunk("IEND")]);
}
/** A PNG that is only a header, for pictures too large to hold. */
const hugePng = (width: number, height: number) =>
  Buffer.concat([
    SIGNATURE,
    chunk("IHDR", Buffer.concat([u32(width), u32(height), Buffer.from([8, 2, 0, 0, 0])])),
    chunk("IDAT", deflateSync(Buffer.alloc(64))),
    chunk("IEND"),
  ]);

/** A TIFF block holding the given IFD entries: tag, type, count, value. */
function exif(entries: [number, number, number, number][], little = false): Buffer {
  const two = (value: number) => (little ? [value & 255, value >> 8] : [value >> 8, value & 255]);
  const four = (value: number) =>
    little ? [...two(value & 0xffff), ...two(value >>> 16)] : [...two(value >>> 16), ...two(value & 0xffff)];
  const out = [...Buffer.from(little ? "II" : "MM"), ...two(42), ...four(8), ...two(entries.length)];
  for (const [tag, type, count, value] of entries) {
    out.push(...two(tag), ...two(type), ...four(count));
    if (type === 3 && count === 1) out.push(...two(value), 0, 0);
    else out.push(...four(value));
  }
  out.push(...four(0));
  return Buffer.from(out);
}
const turned = (value: number, little = false) => exif([[0x112, 3, 1, value]], little);

const segment = (marker: number, body: Buffer) =>
  Buffer.concat([Buffer.from([0xff, marker, (body.length + 2) >> 8, (body.length + 2) & 255]), body]);
const withSegments = (jpeg: Buffer, ...segments: Buffer[]) =>
  Buffer.concat([jpeg.subarray(0, 2), ...segments, jpeg.subarray(2)]);
const exifSegment = (tiff: Buffer) => segment(0xe1, Buffer.concat([Buffer.from("Exif\0\0"), tiff]));

const little32 = (value: number) => {
  const out = Buffer.alloc(4);
  out.writeUInt32LE(value);
  return out;
};
const webpChunk = (type: string, body: Buffer) =>
  Buffer.concat([Buffer.from(type), little32(body.length), body, Buffer.alloc(body.length & 1)]);
const riff = (chunks: Buffer[]) => {
  const body = Buffer.concat([Buffer.from("WEBP"), ...chunks]);
  return Buffer.concat([Buffer.from("RIFF"), little32(body.length), body]);
};
const vp8x = (flags: number, width: number, height: number) =>
  webpChunk("VP8X", Buffer.from([flags, 0, 0, 0, width - 1, 0, 0, height - 1, 0, 0]));

interface Frame {
  width?: number;
  height?: number;
  left?: number;
  top?: number;
  transparent?: number;
}
/** A GIF with a four colour table, written without compression tricks: a clear code before every pixel. */
function gif(screen: [number, number], frames: Frame[], extensions: Buffer[] = []): Buffer {
  const out = [
    Buffer.from("GIF89a"),
    Buffer.from([screen[0], 0, screen[1], 0, 0x81, 0, 0]),
    Buffer.from([250, 10, 10, 10, 250, 10, 10, 10, 250, 128, 128, 128]),
    ...extensions,
  ];
  for (const frame of frames) {
    const { width = screen[0], height = screen[1], left = 0, top = 0 } = frame;
    if (frame.transparent !== undefined) out.push(Buffer.from([0x21, 0xf9, 4, 1, 0, 0, frame.transparent, 0]));
    out.push(Buffer.from([0x2c, left, 0, top, 0, width, 0, height, 0, 0]));
    const codes: number[] = [];
    for (let y = 0; y < height; y += 1) for (let x = 0; x < width; x += 1) codes.push(4, ((x >> 2) + (y >> 2)) % 4);
    codes.push(5);
    let held = 0;
    let bits = 0;
    const bytes: number[] = [];
    for (const code of codes) {
      held |= code << bits;
      bits += 3;
      while (bits >= 8) {
        bytes.push(held & 255);
        held >>= 8;
        bits -= 8;
      }
    }
    if (bits) bytes.push(held & 255);
    out.push(Buffer.from([2]));
    for (let at = 0; at < bytes.length; at += 255) {
      const part = bytes.slice(at, at + 255);
      out.push(Buffer.from([part.length, ...part]));
    }
    out.push(Buffer.from([0]));
  }
  out.push(Buffer.from([0x3b]));
  return Buffer.concat(out);
}

/** A smooth picture from sharp, in any of the formats. */
function raw(width: number, height: number, channels: 3 | 4) {
  const data = Buffer.alloc(width * height * channels);
  for (let y = 0; y < height; y += 1) {
    for (let x = 0; x < width; x += 1) {
      const at = (y * width + x) * channels;
      data[at] = Math.round((x * 255) / Math.max(1, width - 1));
      data[at + 1] = Math.round((y * 255) / Math.max(1, height - 1));
      data[at + 2] = 90;
      if (channels === 4) data[at + 3] = Math.round(60 + (x * 195) / Math.max(1, width - 1));
    }
  }
  return sharp(data, { raw: { width, height, channels } });
}

const MEDIA = { png: "image/png", jpeg: "image/jpeg", webp: "image/webp", gif: "image/gif" } as const;

// ─── Cases ────────────────────────────────────────────────────────────────────

interface Case {
  name: string;
  data: Buffer;
  mediaType: string;
  fileName?: string;
  limits?: Record<string, number>;
}
const cases: Case[] = [];
const add = (name: string, data: Buffer, mediaType: string, more: Partial<Case> = {}) =>
  cases.push({ name, data, mediaType, ...more });

for (const [depth, color] of [[1, 0], [2, 0], [4, 0], [8, 0], [16, 0], [8, 4], [16, 4], [8, 2], [16, 2], [8, 6], [16, 6], [1, 3], [4, 3], [8, 3]] as const) {
  add(`png depth ${depth} colour ${color}`, png(12, 8, depth, color), MEDIA.png);
}
add("png grey with transparency", png(12, 8, 8, 0, [chunk("tRNS", Buffer.from([0, 0]))]), MEDIA.png);
add("png rgb with transparency", png(12, 8, 8, 2, [chunk("tRNS", Buffer.from([0, 0, 0, 0, 0, 102]))]), MEDIA.png);
add("png palette with transparency", png(12, 8, 8, 3, [chunk("tRNS", Buffer.from([10, 200]))]), MEDIA.png);
add("png palette with too much transparency", png(12, 8, 8, 3, [chunk("tRNS", Buffer.alloc(9))]), MEDIA.png);
add("png interlaced", await raw(12, 8, 3).png({ progressive: true }).toBuffer(), MEDIA.png);
const iccOf = async (bytes: Buffer) => (await sharp(bytes).metadata()).icc as Buffer;
const p3 = await iccOf(await raw(8, 8, 3).withIccProfile("p3").jpeg().toBuffer());
const iccChunk = (icc: Buffer) => chunk("iCCP", Buffer.concat([Buffer.from("a\0\0"), deflateSync(icc)]));
const noSignature = Buffer.from(p3);
noSignature.write("XXXX", 36);
const extras: [string, Buffer[]][] = [
  ["a text chunk", [chunk("tEXt", Buffer.from("Comment\0hello"))]],
  ["an empty text", [chunk("tEXt", Buffer.from("K\0"))]],
  ["a text without a keyword end", [chunk("tEXt", Buffer.from("K"))]],
  ["a compressed text", [chunk("zTXt", Buffer.concat([Buffer.from("Comment\0\0"), deflateSync("hello there")]))]],
  ["an international text", [chunk("iTXt", Buffer.from("K\0\0\0\0\0hi"))]],
  ["xmp", [chunk("iTXt", Buffer.from("XML:com.adobe.xmp\0\0\0\0\0<x/>"))]],
  ["a resolution", [chunk("pHYs", Buffer.from([0, 0, 11, 19, 0, 0, 11, 19, 1]))]],
  ["a gamma", [chunk("gAMA", Buffer.from([0, 0, 177, 143]))]],
  ["an sRGB mark", [chunk("sRGB", Buffer.from([0]))]],
  ["a time", [chunk("tIME", Buffer.from([7, 230, 1, 1, 0, 0, 0]))]],
  ["a background", [chunk("bKGD", Buffer.alloc(6))]],
  ["an animation control", [chunk("acTL", Buffer.from([0, 0, 0, 2, 0, 0, 0, 0]))]],
  ["a private chunk", [chunk("abCd", Buffer.from("x"))]],
  ["a broken profile", [iccChunk(Buffer.from("junkjunk"))]],
  ["a long broken profile", [iccChunk(Buffer.alloc(500, 7))]],
  ["a profile without its signature", [iccChunk(noSignature)]],
  ["a colour profile", [iccChunk(p3)]],
  ["exif that is junk", [chunk("eXIf", Buffer.from("junk"))]],
  ["exif with a prefix", [chunk("eXIf", Buffer.concat([Buffer.from("Exif\0\0"), turned(6)]))]],
  ["exif without an orientation", [chunk("eXIf", exif([[0x10f, 3, 1, 6]]))]],
];
for (const [name, extra] of extras) add(`png with ${name}`, png(12, 8, 8, 2, extra), MEDIA.png);
add("png with a text after the pixels", png(12, 8, 8, 2, [], [chunk("tEXt", Buffer.from("K\0v"))]), MEDIA.png);
add("png with exif after the pixels", png(12, 8, 8, 2, [], [chunk("eXIf", turned(6))]), MEDIA.png);
add("png rgba with a colour profile", png(12, 8, 8, 6, [iccChunk(p3)]), MEDIA.png);
add("png 16 bit with a colour profile", png(12, 8, 16, 2, [iccChunk(p3)]), MEDIA.png);
add("png grey with a colour profile for rgb", png(12, 8, 8, 0, [iccChunk(p3)]), MEDIA.png);
for (const value of [0, 1, 2, 3, 4, 5, 6, 7, 8, 9]) {
  add(`png orientation ${value}`, png(12, 8, 8, 2, [chunk("eXIf", turned(value))]), MEDIA.png);
}

const jpeg = await raw(16, 10, 3).jpeg({ quality: 90 }).toBuffer();
add("jpeg", jpeg, MEDIA.jpeg);
add("jpeg progressive", await raw(16, 10, 3).jpeg({ progressive: true }).toBuffer(), MEDIA.jpeg);
add("jpeg without subsampling", await raw(16, 10, 3).jpeg({ chromaSubsampling: "4:4:4" }).toBuffer(), MEDIA.jpeg);
add("jpeg grey", await raw(16, 10, 3).toColourspace("b-w").jpeg().toBuffer(), MEDIA.jpeg);
add("jpeg cmyk", await raw(16, 10, 3).toColourspace("cmyk").jpeg().toBuffer(), MEDIA.jpeg);
const segments: [string, Buffer][] = [
  ["a comment", segment(0xfe, Buffer.from("hello"))],
  ["junk exif", segment(0xe1, Buffer.from("Exif\0\0junk"))],
  ["another first application block", segment(0xe1, Buffer.from("zzz"))],
  ["xmp", segment(0xe1, Buffer.from("http://ns.adobe.com/xap/1.0/\0<x/>"))],
  ["iptc", segment(0xed, Buffer.from("Photoshop 3.0\x008BIM\x04\x04\0\0\0\0\0\x02\x1c\x02"))],
  ["another thirteenth block", segment(0xed, Buffer.from("foo"))],
  ["a broken profile", segment(0xe2, Buffer.from("ICC_PROFILE\0\x01\x01junk"))],
  ["an adobe block", segment(0xee, Buffer.from("Adobe\0\x64\0\0\0\0\x01"))],
  ["exif without an orientation", exifSegment(exif([[0x10f, 3, 1, 6]]))],
];
for (const [name, extra] of segments) add(`jpeg with ${name}`, withSegments(jpeg, extra), MEDIA.jpeg);
add("jpeg with a colour profile", await raw(16, 10, 3).withIccProfile("p3").jpeg().toBuffer(), MEDIA.jpeg);
add("jpeg with two orientations", withSegments(jpeg, exifSegment(turned(3)), exifSegment(turned(6))), MEDIA.jpeg);
add("jpeg with bytes after its end", Buffer.concat([jpeg, Buffer.from("garbage")]), MEDIA.jpeg);
for (const value of [0, 1, 2, 3, 4, 5, 6, 7, 8, 9]) {
  add(`jpeg orientation ${value}`, withSegments(jpeg, exifSegment(turned(value, value % 2 === 0))), MEDIA.jpeg);
}

add("webp lossy", await raw(16, 10, 3).webp().toBuffer(), MEDIA.webp);
add("webp lossless", await raw(16, 10, 3).webp({ lossless: true }).toBuffer(), MEDIA.webp);
add("webp with transparency", await raw(16, 10, 4).webp().toBuffer(), MEDIA.webp);
add("webp lossless with transparency", await raw(16, 10, 4).webp({ lossless: true }).toBuffer(), MEDIA.webp);
add("webp with a colour profile", await raw(16, 10, 3).withIccProfile("p3").webp().toBuffer(), MEDIA.webp);
const vp8 = (await raw(16, 10, 3).webp().toBuffer()).subarray(12);
add("webp extended", riff([vp8x(0, 16, 10), vp8]), MEDIA.webp);
add("webp extended with a transparency flag", riff([vp8x(16, 16, 10), vp8]), MEDIA.webp);
add("webp extended with a wrong canvas", riff([vp8x(0, 20, 10), vp8]), MEDIA.webp);
add("webp flagged as animated without frames", riff([vp8x(2, 16, 10), vp8]), MEDIA.webp);
add("webp with exif", riff([vp8x(8, 16, 10), vp8, webpChunk("EXIF", turned(1))]), MEDIA.webp);
add("webp with exif that is not flagged", riff([vp8x(0, 16, 10), vp8, webpChunk("EXIF", turned(6))]), MEDIA.webp);
add("webp with prefixed exif", riff([vp8x(8, 16, 10), vp8, webpChunk("EXIF", Buffer.concat([Buffer.from("Exif\0\0"), turned(6)]))]), MEDIA.webp);
add("webp with xmp", riff([vp8x(4, 16, 10), vp8, webpChunk("XMP ", Buffer.from("<x/>"))]), MEDIA.webp);
add("webp with a broken profile", riff([vp8x(32, 16, 10), webpChunk("ICCP", Buffer.from("junk")), vp8]), MEDIA.webp);
add("webp with an unknown chunk", riff([vp8x(0, 16, 10), vp8, webpChunk("ABCD", Buffer.from("x"))]), MEDIA.webp);
add("webp with bytes after its end", Buffer.concat([riff([vp8]), Buffer.from("xx")]), MEDIA.webp);
const frame = () => webpChunk("ANMF", Buffer.concat([Buffer.from([0, 0, 0, 0, 0, 0, 15, 0, 0, 9, 0, 0, 100, 0, 0, 0]), vp8]));
add("webp animation of one frame", riff([vp8x(2, 16, 10), webpChunk("ANIM", Buffer.alloc(6)), frame()]), MEDIA.webp);
add("webp animation of two frames", riff([vp8x(2, 16, 10), webpChunk("ANIM", Buffer.alloc(6)), frame(), frame()]), MEDIA.webp);
for (const value of [1, 2, 3, 4, 5, 6, 7, 8]) {
  add(`webp orientation ${value}`, riff([vp8x(8, 16, 10), vp8, webpChunk("EXIF", turned(value))]), MEDIA.webp);
}

add("gif", gif([16, 12], [{}]), MEDIA.gif);
add("gif 87a", Buffer.concat([Buffer.from("GIF87a"), gif([16, 12], [{}]).subarray(6)]), MEDIA.gif);
add("gif animated", gif([16, 12], [{}, {}]), MEDIA.gif);
add("gif transparent", gif([16, 12], [{ transparent: 1 }]), MEDIA.gif);
add("gif with an unused transparent colour", gif([16, 12], [{ transparent: 7 }]), MEDIA.gif);
add("gif transparent in its second frame", gif([16, 12], [{}, { transparent: 1 }]), MEDIA.gif);
add("gif with a small transparent frame", gif([16, 12], [{ width: 8, height: 8, left: 4, top: 2, transparent: 7 }]), MEDIA.gif);
add("gif with a frame larger than its screen", gif([8, 8], [{ width: 16, height: 12 }]), MEDIA.gif);
add("gif with no screen size", gif([0, 0], [{ width: 16, height: 12 }]), MEDIA.gif);
add("gif with a comment", gif([16, 12], [{}], [Buffer.from([0x21, 0xfe, 2, 104, 105, 0])]), MEDIA.gif);
add("gif without frames", gif([16, 12], []), MEDIA.gif);

// Names.
for (const fileName of ["a.png", "/x/y/b.png", "C:\\z\\c.png", "  d \n\t.png\u007f ", "", " / ", "é👍.png", `${"n".repeat(254)}👍z`]) {
  add(`named ${JSON.stringify(fileName)}`, png(4, 4), MEDIA.png, { fileName });
}

// Wrong types, and what is not a picture.
for (const [name, data] of [["png", png(12, 8)], ["jpeg", jpeg], ["gif", gif([16, 12], [{}])]] as const) {
  add(`${name} declared as webp`, data, MEDIA.webp);
}
add("empty", Buffer.alloc(0), MEDIA.png);
add("text", Buffer.from("hello, this is not a picture"), MEDIA.png);
add("svg", Buffer.from('<svg width="3" height="3" xmlns="http://www.w3.org/2000/svg"/>'), MEDIA.png);
add("tiff", await raw(8, 8, 3).tiff().toBuffer(), MEDIA.png);

// Limits.
add("over the byte limit", png(12, 8), MEDIA.png, { limits: { maxImageBytes: 40 } });
add("at the byte limit", png(12, 8), MEDIA.png, { limits: { maxImageBytes: png(12, 8).length } });
add("empty under a byte limit of nothing", Buffer.alloc(0), MEDIA.png, { limits: { maxImageBytes: 0 } });
add("junk over the byte limit", Buffer.alloc(50, 1), MEDIA.png, { limits: { maxImageBytes: 40 } });
add("too many pixels", hugePng(8001, 8001), MEDIA.png);
add("too many pixels and too wide", hugePng(100000, 100000), MEDIA.png);
add("too wide", hugePng(8193, 1), MEDIA.png);
add("too tall", png(1, 8193, 8, 0), MEDIA.png);
add("too wide and the wrong type", hugePng(9000, 2), MEDIA.jpeg);
add("broken pixels and the wrong type", hugePng(64, 64), MEDIA.jpeg);
add("broken pixels", hugePng(64, 64), MEDIA.png);
add("no width", hugePng(0, 5), MEDIA.png);
add("too many pixels by a small limit", png(12, 8), MEDIA.png, { limits: { maxImagePixels: 95 } });
add("too large a side by a small limit", png(12, 8), MEDIA.png, { limits: { maxImageDimension: 11 } });
add("turned within a side limit", png(12, 8, 8, 2, [chunk("eXIf", turned(6))]), MEDIA.png, { limits: { maxImageDimension: 12 } });

// Cut files.
const whole: [string, Buffer, string][] = [
  ["png", png(12, 8), MEDIA.png],
  ["jpeg", jpeg, MEDIA.jpeg],
  ["progressive jpeg", await raw(16, 10, 3).jpeg({ progressive: true }).toBuffer(), MEDIA.jpeg],
  ["gif", gif([16, 12], [{}, {}]), MEDIA.gif],
  ["webp", await raw(16, 10, 3).webp().toBuffer(), MEDIA.webp],
  ["lossless webp", await raw(16, 10, 4).webp({ lossless: true }).toBuffer(), MEDIA.webp],
];
for (const [name, data, mediaType] of whole) {
  const at = new Set([1, 4, 8, 12, 13, 20, 33, 41, 45, data.length >> 1, (data.length * 3) >> 2]);
  for (let back = 1; back <= 16; back += 1) at.add(data.length - back);
  for (const cut of [...at].filter((cut) => cut > 0 && cut < data.length).sort((a, b) => a - b)) {
    add(`${name} cut to ${cut}`, data.subarray(0, cut), mediaType);
  }
}

// Scaling, with small limits so that the pictures stay small.
const small = { normalizedImageMaxPixels: 600 };
const sizes: [number, number][] = [[100, 37], [101, 67], [64, 48], [48, 64], [90, 7], [7, 90], [75, 75], [64, 43], [43, 64], [200, 30]];
for (const [width, height] of sizes) {
  add(`scaled png ${width}x${height}`, await raw(width, height, 3).png().toBuffer(), MEDIA.png, { limits: small });
  add(`scaled jpeg ${width}x${height}`, await raw(width, height, 3).jpeg().toBuffer(), MEDIA.jpeg, { limits: small });
  add(`scaled webp ${width}x${height}`, await raw(width, height, 3).webp().toBuffer(), MEDIA.webp, { limits: small });
}
for (const [width, height] of [[640, 427], [427, 640], [300, 100], [255, 171]] as const) {
  add(`much scaled jpeg ${width}x${height}`, await raw(width, height, 3).jpeg().toBuffer(), MEDIA.jpeg, { limits: small });
  add(`much scaled turned jpeg ${width}x${height}`, withSegments(await raw(width, height, 3).jpeg().toBuffer(), exifSegment(turned(6))), MEDIA.jpeg, { limits: small });
}
add("scaled with transparency", await raw(80, 60, 4).png().toBuffer(), MEDIA.png, { limits: small });
add("scaled 16 bit", png(80, 60, 16, 2), MEDIA.png, { limits: small });
add("scaled grey", png(80, 60, 8, 0), MEDIA.png, { limits: small });
add("scaled gif", gif([80, 60], [{}]), MEDIA.gif, { limits: small });
add("scaled by the long side", await raw(90, 20, 3).png().toBuffer(), MEDIA.png, { limits: { normalizedImageMaxDimension: 33 } });
add("scaled by both", await raw(120, 40, 3).png().toBuffer(), MEDIA.png, { limits: { ...small, normalizedImageMaxDimension: 25 } });
add("too many bytes for every quality", await raw(64, 48, 3).png().toBuffer(), MEDIA.png, { limits: { normalizedImageMaxBytes: 10 } });
add("too many bytes as it came", await raw(64, 48, 3).png({ compressionLevel: 0 }).toBuffer(), MEDIA.png, { limits: { normalizedImageMaxBytes: 4000 } });

// ─── Recording ────────────────────────────────────────────────────────────────

const DEFAULTS = {
  maxImageBytes: store.DEFAULT_MAX_IMAGE_BYTES,
  maxImagePixels: store.DEFAULT_MAX_IMAGE_PIXELS,
  maxImageDimension: store.DEFAULT_MAX_IMAGE_DIMENSION,
  normalizedImageMaxPixels: store.DEFAULT_NORMALIZED_IMAGE_MAX_PIXELS,
  normalizedImageMaxDimension: store.DEFAULT_NORMALIZED_IMAGE_MAX_DIMENSION,
  normalizedImageMaxBytes: store.DEFAULT_NORMALIZED_IMAGE_MAX_BYTES,
};
const objectPath = (id: string) => join(folder, "objects", id.slice(7, 9), id.slice(7));

const recorded = [];
for (const { name, data, mediaType, fileName, limits: over } of cases) {
  const limits = { ...DEFAULTS, ...over };
  const entry: Record<string, unknown> = { name, data: data.toString("base64"), mediaType };
  if (fileName !== undefined) entry.fileName = fileName;
  if (over) entry.limits = over;
  try {
    const ref = await store.saveImageFile(
      folder,
      { data: new Uint8Array(data), mediaType, name: fileName },
      { maxImageBytes: limits.maxImageBytes, maxImagePixels: limits.maxImagePixels, maxImageDimension: limits.maxImageDimension },
      { maxPixels: limits.normalizedImageMaxPixels, maxDimension: limits.normalizedImageMaxDimension, maxBytes: limits.normalizedImageMaxBytes },
    );
    // A name cut inside a character keeps half of it, which a Rust string cannot hold
    // (DIVERGENCES.md 4): it is recorded without that half.
    entry.ref = ref.name === undefined ? ref : { ...ref, name: ref.name.replace(/\p{Surrogate}/gu, "") };
    const stored = readFileSync(objectPath(ref.attachmentId));
    if (!stored.equals(data)) entry.stored = stored.toString("base64");
  } catch (error) {
    entry.error = (error as Error).message;
  }
  recorded.push(entry);
}

// Versions for a model request.
const requests = [];
for (const [name, data, mediaType, maxPixels, maxBytes] of [
  ["a small picture goes as it is", png(12, 8), MEDIA.png, 4194304, 1048576],
  ["a large picture is scaled", await raw(100, 70, 3).png().toBuffer(), MEDIA.png, 900, 1048576],
  ["a heavy picture is encoded again", await raw(64, 48, 3).png({ compressionLevel: 0 }).toBuffer(), MEDIA.png, 4194304, 3000],
  ["transparency stays", await raw(100, 70, 4).png().toBuffer(), MEDIA.png, 900, 1048576],
  ["a jpeg is scaled", await raw(640, 427, 3).jpeg().toBuffer(), MEDIA.jpeg, 600, 1048576],
  ["no quality is small enough", await raw(64, 48, 3).jpeg().toBuffer(), MEDIA.jpeg, 4194304, 10],
] as const) {
  const ref = await store.saveImageFile(folder, { data: new Uint8Array(data), mediaType }, { maxImageBytes: 1e9, maxImagePixels: 1e9, maxImageDimension: 1e5 }, { maxPixels: 4194304, maxDimension: 8192, maxBytes: 4194304 });
  const image = await store.readImageFile(folder, ref);
  const version = await store.readRequestImageFile(folder, image, { maxPixels, maxBytes });
  requests.push({
    name,
    ref,
    object: Buffer.from(image.data).toString("base64"),
    maxPixels,
    maxBytes,
    variantId: version.variantId,
    mediaType: version.mediaType,
    width: version.width,
    height: version.height,
    unchanged: Buffer.from(version.data).equals(Buffer.from(image.data)),
    data: Buffer.from(version.data).toString("base64"),
  });
}

rmSync(root, { recursive: true, force: true });
console.log(`${recorded.length} pictures, ${recorded.filter((c) => c.error).length} refused, ${recorded.filter((c) => c.stored).length} changed`);
writeGolden("core", "attachments.json", { cases: recorded, requests });

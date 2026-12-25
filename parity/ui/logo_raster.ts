/**
 * Goldens for `startupLogoRaster.ts`: the pixels sharp produces for the developer mark (every
 * animation frame, every theme's colors, many cell metrics and logo sizes), the sixel tiles of
 * the real pipeline byte for byte, the flattened tiles they encode, the sixel encoder on
 * synthetic images, the iTerm2 tile escapes (decoded back to pixels) and the region errors.
 *
 * Pixels are recorded as an FNV-1a hash of the RGBA bytes plus the opaque and partial pixel
 * counts, which keeps the golden small; PNG bytes themselves depend on the zlib build and are
 * compared decoded.
 */
import { int, isolate, load, oracle, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

isolate();
const sharp = (await import(oracle("node_modules/sharp/dist/index.mjs"))).default;
const { image2sixel } = await import(oracle("node_modules/sixel/lib/index.js"));
const { startupLogoSvg } = await load("src/ui/render/startupLogoAsset.ts");
const { STARTUP_LOGO_FRAMES } = await load("src/ui/render/startupAnimation.ts");
const { rasterizeStartupLogo } = await load("src/ui/render/startupLogoRaster.ts");
const { THEMES } = await load("src/ui/theme.tsx");

const random = rng(61027);

function fnv(bytes: Uint8Array): string {
  let hash = 0x811c9dc5;
  for (const byte of bytes) {
    hash ^= byte;
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hash.toString(16).padStart(8, "0");
}

function summary(rgba: Uint8Array) {
  let opaque = 0;
  let partial = 0;
  for (let i = 3; i < rgba.length; i += 4) {
    if (rgba[i] === 255) opaque++;
    else if (rgba[i]! > 0) partial++;
  }
  return { hash: fnv(rgba), opaque, partial };
}

const themeNames = Object.keys(THEMES);
const colorsOf = (name: string) => ({
  primary: THEMES[name].logoPrimary,
  secondary: THEMES[name].logoSecondary,
  highlight: THEMES[name].text,
});
const EXTRA_COLORS = [
  { primary: "#ffffff", secondary: "#aaaaaa", highlight: "#ffffff" },
  { primary: "#f00", secondary: "#0f0", highlight: "#00f" },
  { primary: "#123456", secondary: "#fedcba", highlight: "#808080" },
  { primary: "#000000", secondary: "#000000", highlight: "#000000" },
];
const SIZES = [
  [12, 3],
  [16, 4],
  [20, 5],
  [24, 6],
  [28, 7],
  [32, 8],
  [36, 9],
  [40, 10],
  [13, 3],
  [12, 4],
  [44, 11],
];

async function sharpPixels(svg: string, width: number, height: number) {
  const png = await sharp(Buffer.from(svg), { density: 288 })
    .resize(width, height, { fit: "contain", background: "#00000000" })
    .png()
    .toBuffer();
  const { data, info } = await sharp(png).ensureAlpha().raw().toBuffer({ resolveWithObject: true });
  if (info.width !== width || info.height !== height) throw new Error("unexpected size");
  return { png, rgba: new Uint8Array(data) };
}

// ── Pixels ─────────────────────────────────────────────────────────────────────────────────
type PixelCase = { svg: string; width: number; height: number; hash: string; opaque: number; partial: number };
const pixels: PixelCase[] = [];
const addPixels = async (svg: string, width: number, height: number) => {
  const { rgba } = await sharpPixels(svg, width, height);
  pixels.push({ svg, width, height, ...summary(rgba) });
};
// Every frame and theme at the default metrics and the base region.
for (const frame of STARTUP_LOGO_FRAMES)
  for (const name of themeNames) await addPixels(startupLogoSvg(frame.pose, colorsOf(name), frame.impact), 120, 72);
// The reference tests' regions.
const testSvg = startupLogoSvg({ left: 0, right: 0 }, EXTRA_COLORS[0]);
for (const [width, height] of [
  [228, 129],
  [96, 60],
  [640, 384],
  [800, 480],
  [320, 192],
])
  await addPixels(testSvg, width!, height!);
// Random frames, colors, cell metrics and sizes.
for (let n = 0; n < 260; n++) {
  const frame = pick(random, STARTUP_LOGO_FRAMES) as { pose: unknown; impact: boolean };
  const colors = random() < 0.7 ? colorsOf(pick(random, themeNames)) : pick(random, EXTRA_COLORS);
  const [columns, rows] = pick(random, SIZES) as [number, number];
  const cellWidth = int(random, 4, 22);
  const cellHeight = int(random, 9, 48);
  if (cellWidth * columns * cellHeight * rows > 700_000) continue;
  await addPixels(startupLogoSvg(frame.pose, colors, frame.impact), cellWidth * columns, cellHeight * rows);
}
// Small and extreme regions.
for (const [width, height] of [
  [1, 1],
  [2, 1],
  [1, 2],
  [3, 7],
  [12, 3],
  [24, 6],
  [37, 5],
  [5, 37],
  [119, 72],
  [121, 73],
  [480, 288],
  [1000, 40],
  [40, 600],
])
  await addPixels(startupLogoSvg({ left: 3.5, right: 7.25 }, EXTRA_COLORS[2], false), width!, height!);

// ── Sixel tiles of the real pipeline ──────────────────────────────────────────────────────
type SixelCase = {
  svg: string;
  cellWidth: number;
  cellHeight: number;
  columns: number;
  rows: number;
  background: string;
  flattened: string[];
  tiles: string[];
};
const sixelTiles: SixelCase[] = [];
const SIXEL_CASES: [number, number, number, number][] = [
  [19, 43, 12, 3],
  [10, 24, 12, 3],
  [8, 20, 12, 3],
  [10, 24, 16, 4],
  [9, 18, 20, 5],
  [7, 15, 12, 3],
  [11, 23, 12, 3],
  [12, 26, 24, 6],
];
for (const [index, [cellWidth, cellHeight, columns, rows]] of SIXEL_CASES.entries()) {
  const frame = STARTUP_LOGO_FRAMES[(index * 5) % STARTUP_LOGO_FRAMES.length];
  const name = themeNames[index % themeNames.length]!;
  const svg = startupLogoSvg(frame.pose, colorsOf(name), frame.impact);
  const background = index % 3 === 0 ? "#000000" : index % 3 === 1 ? THEMES[name].bg : "#1e1e2e";
  const options = { backend: "sixel", cellWidth, cellHeight, background, size: { columns, rows } };
  const raster = await rasterizeStartupLogo(svg, options);
  const width = cellWidth * columns;
  const flattened: string[] = [];
  for (let row = 0; row < rows; row++) {
    const rgba = await sharp(raster.png)
      .extract({ left: 0, top: row * cellHeight, width, height: cellHeight })
      .flatten({ background })
      .ensureAlpha()
      .raw()
      .toBuffer();
    flattened.push(fnv(new Uint8Array(rgba)));
  }
  sixelTiles.push({ svg, cellWidth, cellHeight, columns, rows, background, flattened, tiles: raster.tiles });
}

// ── The sixel encoder on synthetic images ─────────────────────────────────────────────────
type EncoderCase = { width: number; height: number; rgba: string; sixel: string };
const encoder: EncoderCase[] = [];
for (let n = 0; n < 60; n++) {
  const width = int(random, 1, 48);
  const height = int(random, 1, 20);
  const kind = n % 6;
  const palette = Array.from({ length: int(random, 1, 40) }, () => [
    int(random, 0, 255),
    int(random, 0, 255),
    int(random, 0, 255),
  ]);
  const data = new Uint8Array(width * height * 4);
  for (let i = 0; i < width * height; i++) {
    const x = i % width;
    const y = Math.floor(i / width);
    let rgb: number[];
    if (kind === 0) rgb = [int(random, 0, 255), int(random, 0, 255), int(random, 0, 255)];
    else if (kind === 1) rgb = pick(random, palette)!;
    else if (kind === 2) rgb = [Math.round((x / width) * 255), Math.round((y / height) * 255), 128];
    else if (kind === 3) rgb = palette[0]!;
    else if (kind === 4) rgb = palette[Math.floor(x / 4) % palette.length]!;
    else rgb = pick(random, palette)!;
    const alpha = kind === 5 ? pick(random, [0, 0, 255, 255, 128, 37]) : 255;
    data.set([rgb[0]!, rgb[1]!, rgb[2]!, alpha], i * 4);
  }
  const sixel = image2sixel(Uint8Array.from(data), width, height, 32, 1);
  encoder.push({ width, height, rgba: Buffer.from(data).toString("base64"), sixel });
}

// ── iTerm2 tiles ───────────────────────────────────────────────────────────────────────────
type ItermCase = {
  svg: string;
  cellWidth: number;
  cellHeight: number;
  columns: number;
  rows: number;
  headers: string[];
  tiles: { width: number; height: number; hash: string }[];
};
const iterm: ItermCase[] = [];
for (const [index, [cellWidth, cellHeight, columns, rows]] of [
  [19, 43, 12, 3],
  [10, 24, 32, 8],
  [8, 17, 16, 4],
].entries()) {
  const frame = STARTUP_LOGO_FRAMES[index * 6];
  const svg = startupLogoSvg(frame.pose, colorsOf(themeNames[index]!), frame.impact);
  const raster = await rasterizeStartupLogo(svg, {
    backend: "iterm2",
    cellWidth,
    cellHeight,
    background: "#000000",
    size: { columns, rows },
  });
  const headers: string[] = [];
  const tiles: ItermCase["tiles"] = [];
  for (const tile of raster.tiles as string[]) {
    const colon = tile.indexOf(":");
    headers.push(tile.slice(0, colon + 1));
    const png = Buffer.from(tile.slice(colon + 1, -1), "base64");
    const { data, info } = await sharp(png).ensureAlpha().raw().toBuffer({ resolveWithObject: true });
    tiles.push({ width: info.width, height: info.height, hash: fnv(new Uint8Array(data)) });
  }
  iterm.push({ svg, cellWidth: cellWidth!, cellHeight: cellHeight!, columns: columns!, rows: rows!, headers, tiles });
}

// ── Region errors ─────────────────────────────────────────────────────────────────────────
const errors: { cellWidth: number; cellHeight: number; columns: number; rows: number; name: string; message: string }[] = [];
for (const [cellWidth, cellHeight, columns, rows] of [
  [0, 512, 40, 10],
  [256, 512, 40, 10],
  [10.01, 512, 40, 10],
  [10, 24.5, 12, 3],
  [-10, 24, 12, 3],
  [4096, 2048, 1, 1],
  [4097, 2048, 1, 1],
  [Number.NaN, 24, 12, 3],
  [Number.POSITIVE_INFINITY, 24, 12, 3],
  [10.5, 24, 12, 3],
]) {
  try {
    await rasterizeStartupLogo(testSvg, {
      backend: "kitty",
      cellWidth,
      cellHeight,
      background: "#000000",
      size: { columns, rows },
    });
    errors.push({ cellWidth: cellWidth!, cellHeight: cellHeight!, columns: columns!, rows: rows!, name: "", message: "" });
  } catch (error) {
    const failure = error as Error;
    errors.push({
      cellWidth: Number.isFinite(cellWidth) ? cellWidth! : (String(cellWidth) as unknown as number),
      cellHeight: cellHeight!,
      columns: columns!,
      rows: rows!,
      name: failure.name,
      message: failure.message,
    });
  }
}

writeGolden("ui", "logo_raster.json", {
  runtime: { ...runtimeInfo(), sharp: sharp.versions },
  pixels,
  sixelTiles,
  encoder,
  iterm,
  errors,
});

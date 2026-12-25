/**
 * Goldens for `ubume_ui::input::pasted_content`: chip labels and tokens, expansion through the
 * registries, chip spans and atomic cursor movement and deletion at every offset, validation
 * before sending, and image attachment selection.
 */
import { load, rng, runtimeInfo, writeGolden } from "../lib.ts";
import { allOffsets, assertWellFormed, FRAGMENTS, int, pick, pinClock, randomText } from "./input_model_corpus.ts";

pinClock();
const pasted = await load("src/ui/input/pastedContent.ts");

const random = rng(77_2026);
const chance = (probability: number) => random() < probability;

// ── Labels and the large-paste threshold ───────────────────────────────────────────────────
const labelValues = [
  "", "x", "x".repeat(999), "x".repeat(1000), "😀".repeat(999), "😀".repeat(1000), "é".repeat(500),
  "a\r\nb", "字".repeat(1234), "👩‍💻".repeat(334), "y".repeat(1_234_567),
  ...Array.from({ length: 60 }, () => randomText(random, int(random, 0, 400))),
];
const labels = labelValues.map((value) => ({
  length: Array.from(value).length,
  sample: value.length > 2000 ? null : value,
  label: pasted.createPastedContentLabel(value),
  large: pasted.isLargePaste(value),
}));

// ── Tokens from the pinned counter ─────────────────────────────────────────────────────────
const tokenLabels = ["[Pasted Content 1,000 chars]", "[File: src/a.ts]", "[Image: a.png]", "", "plain", "[File: 字.txt]"];
const tokens = Array.from({ length: 40 }, (_, index) => {
  const kind = index % 3;
  if (kind === 0) {
    const label = pick(random, tokenLabels);
    return { kind: "atomic", input: label, token: pasted.createAtomicContentToken(label) };
  }
  if (kind === 1) {
    const value = randomText(random, int(random, 0, 300));
    return { kind: "paste", input: value, token: pasted.createPastedContentToken(value) };
  }
  const name = pick(random, ["a.png", "clipboard-image.png", "字.png", "x y.png"]);
  return {
    kind: "image",
    input: name,
    token: pasted.createImageAttachmentToken({ path: `/tmp/${name}`, name, mediaType: "image/png", bytes: 1 }),
  };
});

// ── Chip-bearing values ────────────────────────────────────────────────────────────────────
const chipPool = [
  ...tokens.map((entry) => entry.token),
  "[Pasted Content 1,000 chars]", "[Pasted Content 22,703 chars]", "[Image: a.png]", "[File: x]", "[Image: a]b]",
  "[File: a\nb]", "[Image: ]", "[Pasted Content , chars]", "[Pasted Content 1,000 chars]⁣⁣",
  "[Pasted Content 1,000 chars]⁣︊⁣", "[File: ⁣︀⁣]", "[Image: [nested]]",
  "[Pasted Content 1,000 chars]⁣︀", "[[File: a]]", "[File: 😀]⁣︅︅⁣",
];
const valueFragments = [...FRAGMENTS, ...chipPool, ...chipPool];
const values = [
  "", "a[Pasted Content 1,000 chars]b", `before [Image: clipboard-image.png]⁣︁⁣ after`,
  ...Array.from({ length: 450 }, () => randomText(random, int(random, 1, 8), valueFragments)),
];

const spans = values.slice(0, 170).map((value) => {
  const offsets = [...allOffsets(value), value.length + 2];
  return {
    value,
    offsets,
    span: offsets.map((offset) => pasted.findPastedContentSpan(value, offset)),
    left: offsets.map((offset) => pasted.moveAcrossPastedContent(value, offset, "left")),
    right: offsets.map((offset) => pasted.moveAcrossPastedContent(value, offset, "right")),
    backward: offsets.map((offset) => pasted.deleteAdjacentPastedContent(value, offset, "backward")),
    forward: offsets.map((offset) => pasted.deleteAdjacentPastedContent(value, offset, "forward")),
  };
});

const registries = values.map((value) => {
  const matches = [...value.matchAll(/(?:\[Pasted Content [\d,]+ chars\]|\[(?:Image|File): [^\]\n]+\])(?:⁣[︀-︉]+⁣)?/g)].map(
    (match) => match[0],
  );
  const pastes: [string, string[]][] = [];
  const images: [string, string][] = [];
  const files: [string, string][] = [];
  for (const token of new Set(matches)) {
    if (!chance(0.8)) continue;
    if (token.startsWith("[Image:")) images.push([token, `${token.slice(8, 20)}.png`]);
    else if (token.startsWith("[File:")) files.push([token, "content"]);
    else
      pastes.push([
        token,
        Array.from({ length: int(random, 0, 3) }, () => randomText(random, int(random, 0, 4))),
      ]);
  }
  if (chance(0.2)) pastes.push(["[Pasted Content 9 chars]", ["unused"]]);
  const pasteMap = new Map(pastes);
  const imageMap = new Map(images.map(([token, name]) => [token, { path: `/tmp/${name}`, name, mediaType: "image/png", bytes: 7 }]));
  const fileMap = new Map(files);
  let error: string | null = null;
  try {
    pasted.assertAttachedContent(value, pasteMap, imageMap, fileMap);
  } catch (caught) {
    error = (caught as Error).message;
  }
  return {
    value,
    pastes,
    images,
    files,
    expanded: pasted.expandPastedContent(value, pasteMap),
    error,
    selected: pasted.selectImageAttachments(value, imageMap).map((attachment: { name: string }) => attachment.name),
  };
});

const golden = { runtime: runtimeInfo(), labels, tokens, spans, registries };
assertWellFormed(golden);
writeGolden("ui", "input_model_pasted.json", golden);

/**
 * Goldens for the Codexa route configuration: generation presets and validation, option
 * validation, path resolution with the model registry on disk, native and CuPy model
 * discovery, the complete-history filter, model labels, and the engine's `JSON.parse`
 * results and error messages (which reach the user through the registry and both worker
 * protocols).
 *
 * Every case runs in its own folder under the isolated root; the folder is written as
 * `<ROOT>` and the isolated home as `<HOME>` in the goldens.
 *
 * Inputs a Rust string cannot hold are left out of the corpus: lone surrogates (in strings,
 * in spread string keys and in the engine's error for a non-BMP first character), and
 * `-0`, `NaN` and infinities, which JSON cannot carry.
 */
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { int, isolate, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const ROOT = isolate();
const HOME = process.env.HOME!;
const config = await load("src/core/providerRuntime/codexaNativeConfig.ts");
const native = await load("src/core/providerRuntime/codexaNative.ts");

const random = rng(20261209);
const chance = (probability: number) => random() < probability;
const ABSENT = { absent: true };
const wrap = (value: unknown) => (value === undefined ? ABSENT : { value });
const outcome = (run: () => unknown) => {
  try {
    return { ok: run() ?? null };
  } catch (error) {
    return { error: (error as Error).message };
  }
};

// ─── Generation and option validation ──────────────────────────────────────────────────

const GENERATION_KEYS = [
  "preset", "max_new_tokens", "do_sample", "temperature", "top_p", "top_k", "repetition_penalty", "seed",
];
const EXTRA_KEYS = ["extra", "0", "7", "10", "__proto__", "constructor", "Seed", "top-k", "", "é"];
const NUMBERS = [
  0, 1, 2, 42, 127, 128, 2047, 2048, 2049, -1, -42, 0.5, 0.7, 0.9, 1.5, 1e-9, 1, 1.0000001, 16384, 16385,
  2147483647, 2147483648, 1e21, 1e300, -1e300, 4.2e1, 3.14159, 12.345, 100,
];
const STRINGS = ["evaluation", "conversation", "custom", "Evaluation", "", " ", "42", "true", "cuda", "abc", "é中"];
function scalar(): unknown {
  switch (int(random, 0, 5)) {
    case 0:
    case 1:
      return pick(random, NUMBERS);
    case 2:
      return pick(random, STRINGS);
    case 3:
      return chance(0.5);
    case 4:
      return null;
    default:
      return pick(random, [[], [1], {}, { a: 1 }, ["x", null]]);
  }
}
function generationValue(key: string): unknown {
  if (chance(0.3)) return scalar();
  switch (key) {
    case "preset":
      return pick(random, ["evaluation", "conversation", "custom", "other"]);
    case "max_new_tokens":
      return pick(random, [1, 64, 128, 2047, 2048, 0, 1.5, 512]);
    case "do_sample":
      return chance(0.5);
    case "temperature":
      return pick(random, [0.7, 0.1, 1, 2, 0, -0.5, 1e-9]);
    case "top_p":
      return pick(random, [0.9, 1, 0.5, 0, 1.0001, 0.0001]);
    case "top_k":
      return pick(random, [null, 1, 40, 16384, 16385, 0, 2.5]);
    case "repetition_penalty":
      return pick(random, [1, 1.1, 0.9, 0, -1]);
    default:
      return pick(random, [42, 0, 2147483647, 2147483648, -1, 7.5]);
  }
}
function generationRecord(): Record<string, unknown> {
  const record: Record<string, unknown> = {};
  const count = int(random, 0, 6);
  for (let index = 0; index < count; index++) {
    const key = chance(0.85) ? pick(random, GENERATION_KEYS) : pick(random, EXTRA_KEYS);
    Object.defineProperty(record, key, {
      value: generationValue(key),
      enumerable: true,
      configurable: true,
      writable: true,
    });
  }
  return record;
}
function generationInput(): unknown {
  if (chance(0.08)) return pick(random, [undefined, null, "abc", "", [1, 2], [], 5, true, "évaluation"]);
  return generationRecord();
}
const generation = [];
for (let index = 0; index < 900; index++) {
  const input = generationInput();
  // JSON round trip: the Rust side reads the same value from the golden.
  const value = input === undefined ? undefined : JSON.parse(JSON.stringify(input));
  generation.push({ input: wrap(value), result: outcome(() => config.validateCodexaGeneration(value)) });
}

const OPTION_STRINGS = [
  "/models/root", "relative/root", "", "   ", "\t", "　", "﻿", "a\u0000b", "python3", " padded ", "é中🌍",
];
function optionsRecord(): Record<string, unknown> {
  const record: Record<string, unknown> = {};
  for (const field of ["modelRoot", "python", "registry", "systemPrompt"]) {
    if (chance(0.3)) record[field] = chance(0.8) ? pick(random, OPTION_STRINGS) : scalar();
  }
  if (chance(0.35)) record.device = chance(0.7) ? pick(random, ["cuda", "cpu", "gpu", "CPU", ""]) : scalar();
  for (const field of ["startupTimeoutMs", "generationTimeoutMs"]) {
    if (chance(0.3))
      record[field] = chance(0.8) ? pick(random, [1000, 999, 180000, 180001, 5000, 1500.5, 0, -1]) : scalar();
  }
  if (chance(0.3)) record.generation = generationInput() ?? {};
  if (chance(0.1)) record.unknown = scalar();
  return record;
}
const options = [];
for (let index = 0; index < 700; index++) {
  const input = chance(0.04) ? pick(random, [null, "abc", [1], 7, false]) : optionsRecord();
  const value = JSON.parse(JSON.stringify(input));
  options.push({ input: wrap(value), result: outcome(() => config.validateCodexaOptions(value)) });
}

// ─── Path resolution, registry and discovery ───────────────────────────────────────────

interface FileSpec {
  path: string;
  text?: string;
  bytes?: number[];
  dir?: boolean;
}
const TOKENIZER_SHA = config.CODEXA_TOKENIZER_SHA256 as string;
const MODELS = config.CODEXA_MODELS as { id: string; label: string; sha256: string }[];

const MALFORMED = [
  "", " ", "not json", "{", "}", "[", "]", '{"a":', '{"a" 1}', "{a:1}", "{'a':1}", "[1,]", '{"a":1,}', "tru",
  "true x", "nul", '"abc', '"a\\x"', '"a\u0001"', "01", "-", "1.", "1e", "+1", "NaN", "[1 2]", '{"a":1 "b":2}',
  "é", "{,}", ":", '"\\', "1 2", '{"a":1}}', "[]]", '{"a":-}', '{"a":.5}', '{"a":1e+}', '{"a":Infinity}', ";",
  "(1)", "=", "[1;]", ".", "$", "_a", '"\\u1', '"\\u12345"', '"\\uzzzz"', '"\\u12"}', "[1}", '{"a"}', "[1,",
  '{"a":1,', "1.5e+", "-a", "2.", '"\\U0041"', " ", "1 ", "中", "\u0000", "nulls", "truex", "\v1",
  "\f1", "!", "#", "%", "*", "/", "<", "?", "@", "\\", "`", "|", "~", "ÿ", "\u0080", "aé b", '{"a":1 "b',
  "[1 é]", '"\\u123"', '"\\u1234', '"\\u{41}"', "1e400", '"\\/\\b\\f\\n\\r\\t"', "﻿{}",
];

function registryText(kind: string, models: string[]): string | number[] {
  const entry = (id: string, override: Record<string, unknown> = {}) => {
    const model = MODELS.find((item) => item.id === id)!;
    return { path: `${id}.pt`, sha256: model.sha256, ...override };
  };
  const base = (extra: Record<string, unknown> = {}) => ({
    format: "codexa-native-registry-v1",
    tokenizer: "tok.json",
    tokenizer_sha256: TOKENIZER_SHA,
    models: Object.fromEntries(models.map((id) => [id, entry(id)])),
    ...extra,
  });
  switch (kind) {
    case "valid":
      return JSON.stringify(base());
    case "absolute-tokenizer":
      return JSON.stringify(base({ tokenizer: "<ROOT>/abs/tok.json" }));
    case "dotted":
      return JSON.stringify(
        base({
          tokenizer: "../sibling/./tok.json",
          models: Object.fromEntries(models.map((id) => [id, entry(id, { path: `ckpt/../${id}.pt` })])),
        }),
      );
    case "empty-tokenizer":
      return JSON.stringify(base({ tokenizer: "" }));
    case "wrong-format":
      return JSON.stringify(base({ format: "codexa-native-registry-v2" }));
    case "wrong-tokenizer-sha":
      return JSON.stringify(base({ tokenizer_sha256: "00" }));
    case "tokenizer-number":
      return JSON.stringify(base({ tokenizer: 5 }));
    case "mismatch": {
      const all = MODELS.map((model) => model.id);
      const bad = pick(random, all);
      return JSON.stringify(
        base({
          models: Object.fromEntries(
            all.map((id) => [id, id === bad ? entry(id, pick(random, [{ sha256: "bad" }, { path: 7 }, { path: null }])) : entry(id)]),
          ),
        }),
      );
    }
    case "odd-items":
      return JSON.stringify(
        base({
          models: Object.fromEntries(
            MODELS.map((model) => [model.id, pick(random, [0, "", false, null, entry(model.id), "x", true, [], 3])]),
          ),
        }),
      );
    case "models-odd":
      return JSON.stringify(base({ models: pick(random, ["abc", [1, 2], null, 5, true]) }));
    case "null":
      return "null";
    case "array":
      return "[1,2]";
    case "number":
      return "42";
    case "string":
      return '"registry"';
    case "bom":
      return `﻿${JSON.stringify(base())}`;
    case "invalid-utf8": {
      const text = Buffer.from(JSON.stringify(base()), "utf8");
      return [...text.subarray(0, 20), 0xff, 0xed, 0xa0, 0x80, ...text.subarray(20)];
    }
    case "invalid-utf8-in-string": {
      const text = JSON.stringify(base({ tokenizer: "tok-X.json" }));
      const at = text.indexOf("X");
      const bytes = [...Buffer.from(text, "utf8")];
      bytes.splice(at, 1, 0xc3, 0x28, 0xf0, 0x9f);
      return bytes;
    }
    case "extra-keys":
      return JSON.stringify({ ...base(), "1": 1, nested: { deep: [1, { x: null }] } });
    default:
      return pick(random, MALFORMED);
  }
}

const REGISTRY_KINDS = [
  "valid", "valid", "valid", "absolute-tokenizer", "dotted", "empty-tokenizer", "wrong-format",
  "wrong-tokenizer-sha", "tokenizer-number", "mismatch", "odd-items", "models-odd", "null", "array", "number",
  "string", "bom", "invalid-utf8", "invalid-utf8-in-string", "extra-keys", "malformed", "malformed", "malformed",
];

function substitute<T>(value: T, root: string): T {
  return JSON.parse(JSON.stringify(value).replaceAll("<ROOT>", root)) as T;
}
/** Machine paths out: the home folder, the case folder, and the folder holding the cases. */
function normalize(value: unknown, root: string): unknown {
  return JSON.parse(
    JSON.stringify(value)
      .replaceAll(HOME, "<HOME>")
      .replaceAll(root, "<ROOT>")
      .replaceAll(join(ROOT, "cases"), "<CASES>"),
  );
}
function writeFiles(root: string, files: FileSpec[]): void {
  for (const file of files) {
    const path = join(root, file.path);
    if (file.dir) {
      mkdirSync(path, { recursive: true });
      continue;
    }
    mkdirSync(join(path, ".."), { recursive: true });
    if (file.bytes) writeFileSync(path, Buffer.from(file.bytes));
    else writeFileSync(path, (file.text ?? "fixture").replaceAll("<ROOT>", root));
  }
}

const resolve = [];
for (let index = 0; index < 260; index++) {
  const root = join(ROOT, "cases", `native-${index}`);
  mkdirSync(root, { recursive: true });
  const files: FileSpec[] = [];
  const env: Record<string, string> = {};
  let rootRel = ".";
  const placement = int(random, 0, 9);
  if (placement <= 5) env.CODEXA_NATIVE_MODEL_ROOT = chance(0.9) ? "<ROOT>" : "  <ROOT>  ";
  let opts: Record<string, unknown> | undefined;
  if (placement === 6) opts = { modelRoot: chance(0.5) ? "<ROOT>" : " <ROOT> " };
  if (placement === 7) {
    opts = { modelRoot: "sub" };
    rootRel = "sub";
  }
  // placement 8 and 9: default root under the home folder, so the registry is missing.
  const modelDir = rootRel === "." ? "" : `${rootRel}/`;
  let registryPath = `${modelDir}artifacts.codexa-native.local.json`;
  if (chance(0.15)) {
    registryPath = "custom/reg.json";
    if (chance(0.5)) env.CODEXA_NATIVE_REGISTRY = "<ROOT>/custom/reg.json";
    else opts = { ...(opts ?? {}), registry: "custom/reg.json" };
  }
  if (chance(0.15)) env.CODEXA_NATIVE_DEVICE = pick(random, ["cpu", "cuda", "gpu", "", " cpu", "CPU"]);
  if (chance(0.15)) opts = { ...(opts ?? {}), device: pick(random, ["cpu", "cuda", "tpu"]) };
  if (chance(0.15)) env.CODEXA_NATIVE_PYTHON = pick(random, ["<ROOT>/py", "python3", "  "]);
  if (chance(0.1)) opts = { ...(opts ?? {}), python: pick(random, ["<ROOT>/py", "", "py\u0000"]) };
  if (chance(0.08)) opts = { ...(opts ?? {}), ...optionsRecord() };
  if (chance(0.04)) opts = pick(random, [null, "abc"]) as never;

  const kind = pick(random, REGISTRY_KINDS);
  const present = MODELS.filter(() => chance(0.75)).map((model) => model.id);
  const registryState = int(random, 0, 12);
  if (registryState === 0) files.push({ path: registryPath, dir: true });
  else if (registryState !== 1) {
    const text = registryText(kind, kind === "valid" || kind === "dotted" ? present : MODELS.map((m) => m.id));
    files.push(typeof text === "string" ? { path: registryPath, text } : { path: registryPath, bytes: text });
  }
  // Runtime files and checkpoints, each present by chance.
  if (chance(0.8)) files.push({ path: `${modelDir}.venv/bin/python` });
  if (chance(0.85)) files.push({ path: `${modelDir}scripts/native_chat_bridge.py` });
  if (chance(0.85)) files.push({ path: `${modelDir}tok.json` });
  if (chance(0.3)) files.push({ path: "abs/tok.json" });
  for (const model of MODELS) {
    if (chance(0.8)) files.push({ path: `${modelDir}${model.id}.pt` });
    if (chance(0.8)) files.push({ path: `${modelDir}${model.id}.pt.sha256` });
  }
  if (env.CODEXA_NATIVE_PYTHON === "<ROOT>/py" || opts?.python === "<ROOT>/py") files.push({ path: "py" });

  writeFiles(root, files);
  process.chdir(root);
  const realEnv = substitute(env, root);
  const realOptions = opts === undefined ? undefined : substitute(opts, root);
  const resolved = config.resolveCodexaNativeConfig(realEnv, realOptions);
  const dev = native.discoverCodexaNativeModels(resolved, { ...realEnv, UBUME_CHANNEL: "local-dev" });
  const published = native.discoverCodexaNativeModels(resolved, realEnv);
  resolve.push({
    env,
    options: wrap(opts),
    files,
    config: normalize(resolved, root),
    discovery: normalize(dev, root),
    published: normalize(published, root),
  });
}
// Hardening (appended, so the seeded cases above keep their places): registry paths must stay
// inside the model root, and the Python setting must be a plain executable.
const HOSTILE: { name: string; tokenizer?: unknown; path?: string; python?: string }[] = [
  { name: "tokenizer-parent", tokenizer: "../outside/tok.json" },
  { name: "tokenizer-parent-deep", tokenizer: "a/../../outside/tok.json" },
  { name: "tokenizer-absolute", tokenizer: "<ROOT>/elsewhere/tok.json" },
  { name: "tokenizer-root-itself", tokenizer: "." },
  { name: "tokenizer-empty", tokenizer: "" },
  { name: "tokenizer-dots-inside", tokenizer: "a/../tok.json" },
  { name: "tokenizer-dotdot-name", tokenizer: "..tok.json" },
  { name: "tokenizer-backslash", tokenizer: "..\\outside\\tok.json" },
  { name: "tokenizer-trailing-slash", tokenizer: "sub/" },
  { name: "checkpoint-parent", path: "../outside.pt" },
  { name: "checkpoint-absolute", path: "<ROOT>/elsewhere/model.pt" },
  { name: "checkpoint-nested", path: "ckpt/inner/model.pt" },
  { name: "checkpoint-root-itself", path: "." },
  { name: "python-semicolon", python: "/bin/python;rm" },
  { name: "python-dollar", python: "/bin/$python" },
  { name: "python-quote", python: '"/bin/python"' },
  { name: "python-pipe", python: "/bin/py|thon" },
  { name: "python-newline", python: "/bin/py\nthon" },
  { name: "python-bare", python: "python3" },
  { name: "python-spaces-arguments", python: "python3 -c evil" },
];
for (const [offset, item] of HOSTILE.entries()) {
  const root = join(ROOT, "cases", `native-hostile-${offset}`);
  mkdirSync(root, { recursive: true });
  const entry = (id: string) => {
    const model = MODELS.find((candidate) => candidate.id === id)!;
    return { path: item.path ?? `${id}.pt`, sha256: model.sha256 };
  };
  const registry = JSON.stringify({
    format: "codexa-native-registry-v1",
    tokenizer: item.tokenizer ?? "tok.json",
    tokenizer_sha256: TOKENIZER_SHA,
    models: Object.fromEntries(MODELS.slice(0, 2).map((model) => [model.id, entry(model.id)])),
  });
  const files: FileSpec[] = [
    { path: "artifacts.codexa-native.local.json", text: registry },
    { path: ".venv/bin/python" },
    { path: "scripts/native_chat_bridge.py" },
    { path: "tok.json" },
  ];
  for (const model of MODELS) files.push({ path: `${model.id}.pt` }, { path: `${model.id}.pt.sha256` });
  const env: Record<string, string> = { CODEXA_NATIVE_MODEL_ROOT: "<ROOT>" };
  if (item.python !== undefined) env.CODEXA_NATIVE_PYTHON = item.python;
  writeFiles(root, files);
  process.chdir(root);
  const realEnv = substitute(env, root);
  const resolved = config.resolveCodexaNativeConfig(realEnv, undefined);
  const dev = native.discoverCodexaNativeModels(resolved, { ...realEnv, UBUME_CHANNEL: "local-dev" });
  const published = native.discoverCodexaNativeModels(resolved, realEnv);
  resolve.push({
    env,
    options: wrap(undefined),
    files,
    config: normalize(resolved, root),
    discovery: normalize(dev, root),
    published: normalize(published, root),
  });
}
process.chdir(ROOT);

const cupy = [];
for (let index = 0; index < 80; index++) {
  const root = join(ROOT, "cases", `cupy-${index}`);
  mkdirSync(root, { recursive: true });
  const env: Record<string, string> = {};
  if (chance(0.8)) env.CODEXA_CUPY_MODEL_ROOT = chance(0.9) ? "<ROOT>" : " <ROOT> ";
  if (chance(0.3)) env.CODEXA_CUPY_PYTHON = pick(random, ["<ROOT>/bin/python", "python3", "/missing/python", " "]);
  if (chance(0.3)) env.CODEXA_CUPY_CHECKPOINT = pick(random, ["<ROOT>/ck.npz", "rel/ck.npz", ""]);
  if (chance(0.3)) env.CODEXA_CUPY_TOKENIZER = pick(random, ["<ROOT>/tk.json", "tk.json"]);
  if (chance(0.3)) env.CODEXA_CUPY_DEVICE = pick(random, ["cpu", " cuda:1 ", ""]);
  const files: FileSpec[] = [];
  for (const path of [
    "scripts/codexa_cupy_bridge.py",
    "runs/pretraining/pretrain_250m_fineweb_followup_10m/target_final.npz",
    "data/tokenized/general-fineweb-10m-v1/tokenizer.json",
    "bin/python",
    "ck.npz",
    "rel/ck.npz",
    "tk.json",
    "tk.json",
  ]) {
    if (chance(0.75)) files.push({ path });
  }
  writeFiles(root, files);
  process.chdir(root);
  const saved = { ...process.env };
  for (const key of Object.keys(process.env)) if (key.startsWith("CODEXA_CUPY_")) delete process.env[key];
  Object.assign(process.env, substitute(env, root));
  const dev = native.discoverCodexaCupyModels(undefined, { UBUME_CHANNEL: "local-dev" });
  const published = native.discoverCodexaCupyModels(undefined, {});
  for (const key of Object.keys(process.env)) if (!(key in saved)) delete process.env[key];
  Object.assign(process.env, saved);
  cupy.push({ env, files, discovery: normalize(dev, root), published: normalize(published, root) });
}
process.chdir(ROOT);

// ─── The engine's JSON.parse ──────────────────────────────────────────────────────────────

const ALPHABET = [
  "{", "}", "[", "]", ":", ",", '"', "\\", " ", "\t", "\n", "\r", "0", "1", "9", "-", "+", ".", "e", "E", "t",
  "r", "u", "f", "a", "l", "s", "n", "'", "/", "(", ")", "=", ";", "$", "_", "x", "é", "中", "\u0001", "\u007f",
  "\\u", "\\u00e9", "\\n", "true", "false", "null", '"k"', "12.5", "1e5", " ", "🌍",
];
function randomValue(depth: number): unknown {
  switch (int(random, 0, depth > 2 ? 3 : 5)) {
    case 0:
      return pick(random, [0, 1, -2.5, 1e21, 3.25e-7, 123456789]);
    case 1:
      return pick(random, ["", "a", "é中🌍", "line\nbreak", 'q"uote', "back\\slash", "\u0001"]);
    case 2:
      return pick(random, [true, false, null]);
    case 3:
      return pick(random, [[], {}]);
    case 4:
      return Array.from({ length: int(random, 0, 3) }, () => randomValue(depth + 1));
    default:
      return Object.fromEntries(
        Array.from({ length: int(random, 0, 3) }, () => [pick(random, ["a", "b", "2", "10", "é", ""]), randomValue(depth + 1)]),
      );
  }
}
function mutate(text: string): string {
  const units = [...text];
  const edits = int(random, 1, 3);
  for (let edit = 0; edit < edits; edit++) {
    const at = int(random, 0, units.length);
    switch (int(random, 0, 3)) {
      case 0:
        units.splice(at, 1);
        break;
      case 1:
        units.splice(at, 0, pick(random, ALPHABET));
        break;
      case 2:
        units.length = Math.min(units.length, at);
        break;
      default:
        units.splice(at, 0, ...units.slice(at, at + int(random, 1, 4)));
    }
  }
  return units.join("");
}
const LONE = /[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/;
function holdsLoneSurrogate(value: unknown): boolean {
  if (typeof value === "string") return LONE.test(value);
  if (Array.isArray(value)) return value.some(holdsLoneSurrogate);
  if (value && typeof value === "object")
    return Object.entries(value).some(([key, item]) => LONE.test(key) || holdsLoneSurrogate(item));
  return false;
}
const json = [];
const texts: string[] = [...MALFORMED];
for (let index = 0; index < 2500; index++) {
  const valid = JSON.stringify(randomValue(0), null, chance(0.2) ? 1 : undefined);
  texts.push(chance(0.25) ? valid : mutate(valid));
}
for (let index = 0; index < 400; index++) {
  texts.push(Array.from({ length: int(random, 1, 8) }, () => pick(random, ALPHABET)).join(""));
}
for (const text of texts) {
  let entry: Record<string, unknown>;
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
    entry = { text, ok: JSON.stringify(parsed) };
  } catch (error) {
    entry = { text, error: (error as Error).message };
  }
  // Values and messages holding a lone surrogate cannot be held in a Rust string.
  if (holdsLoneSurrogate(parsed) || holdsLoneSurrogate(entry.error)) continue;
  json.push(entry);
}

// ─── Presets, labels and history ───────────────────────────────────────────────────────

const presets = ["evaluation", "conversation", "custom"].map((preset) => ({
  preset,
  generation: config.codexaPreset(preset),
}));
const labels = [...MODELS.map((model) => model.id), "codexa-unknown", "", "codexa-934m"].map((id) => ({
  id,
  label: config.codexaModelLabel(id),
}));
const history = [];
const CONTENTS = ["question", "answer", "", "  ", "\t\n", "raw answer  ", "é中🌍", "　", "﻿x"];
for (let index = 0; index < 300; index++) {
  const messages = Array.from({ length: int(random, 0, 7) }, () => ({
    role: chance(0.5) ? "user" : "assistant",
    content: pick(random, CONTENTS),
  }));
  history.push({ messages, result: native.nativeCompleteHistory(messages) });
}

writeGolden("core", "codexa_native_config.json", {
  runtime: runtimeInfo(),
  generation,
  options,
  resolve,
  cupy,
  json,
  presets,
  labels,
  history,
  defaults: {
    modelRoot: normalize(config.DEFAULT_CODEXA_NATIVE_MODEL_ROOT, ROOT),
    tokenizerSha256: TOKENIZER_SHA,
    models: MODELS,
  },
});

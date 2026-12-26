/**
 * Goldens for `config/trustStore.ts`: sequences of trust checks and changes against a fresh
 * Codex home whose trust files start in many states (missing, valid, corrupt, legacy only,
 * a folder in the way). After every step the result and the exact bytes of both trust
 * files are recorded, so the Rust port must read and write them the same way.
 *
 * The working directory is pinned to `/usr/bin`, which relative roots resolve against.
 */
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { int, isolate, oracle, pick, rng, writeGolden } from "../lib.ts";

const root = isolate();
process.chdir("/usr/bin");
const trustStore = await import(oracle("src/config/trustStore.ts"));

const random = rng(13_082_026);

const ROOTS = [
  "/parity/repo", "/parity/repo/", "/parity/repo//", "  /parity/repo  ", "/parity/Repo", "/parity/other",
  "/parity/a b/c", "/parity/日本", "/parity/emoji😀", "relative/proj", "./proj", "..", "/", "", "   ",
  "C:\\Work\\Repo", "C:\\Work\\Repo\\", "c:/work/repo", "\\\\server\\share\\x", "/parity/x\ny", "/parity/./y/../z",
];

type FileState = null | { dir: true } | { text: string } | { hex: string };

const INITIAL: FileState[] = [
  null,
  null,
  { dir: true },
  { text: "" },
  { text: "NOT_VALID_JSON{{{" },
  { text: "null" },
  { text: "[]" },
  { text: "{}" },
  { text: "42" },
  { text: '"text"' },
  { text: '{"trustedProjectRoots":"/parity/repo"}' },
  { text: '{"trustedProjectRoots":["/parity/repo"]}' },
  { text: '{"trustedProjectRoots":["/parity/repo","/parity/repo/"," /parity/repo ","",1,null,{"x":1},"   ","/parity/other"]}\n' },
  { text: '{\n  "trustedProjectRoots": [\n    "/parity/repo"\n  ]\n}' },
  { text: '{"other":1,"trustedProjectRoots":["relative/proj","C:\\\\Work\\\\Repo\\\\","\\\\\\\\server\\\\share\\\\x\\\\"]}' },
  { text: '\ufeff{"trustedProjectRoots":["/parity/repo"]}' },
  { text: '{"trustedProjectRoots":["/parity/repo"],"trustedProjectRoots":["/parity/other"]}' },
  { text: '{"trustedProjectRoots":["/parity/\\u65e5\\u672c","/parity/emoji\\ud83d\\ude00"]}' },
  { text: '  {"trustedProjectRoots" : [ "/parity/repo" ] }  \n\n' },
  { text: '{"trustedProjectRoots":["/parity/repo"]} trailing' },
  { hex: "7b227472757374656450726f6a656374526f6f7473223a5b222f7061726974792f72e9706f225d7d" },
];

function writeState(path: string, state: FileState): void {
  if (state === null) return;
  if ("dir" in state) mkdirSync(path, { recursive: true });
  else if ("text" in state) writeFileSync(path, state.text);
  else writeFileSync(path, Buffer.from(state.hex, "hex"));
}

function readState(path: string): FileState {
  if (!existsSync(path)) return null;
  if (statSync(path).isDirectory()) return { dir: true };
  const bytes = readFileSync(path);
  try {
    return { text: new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes) };
  } catch {
    return { hex: bytes.toString("hex") };
  }
}

const cases = [];
for (let index = 0; index < 500; index += 1) {
  const codexHome = mkdtempSync(join(root, "codex-"));
  process.env.CODEX_HOME = codexHome;
  const ubumeFile = join(codexHome, "ubume-trust.json");
  const legacyFile = join(codexHome, "codexa-trust.json");
  const initial = { ubume: pick(random, INITIAL), legacy: pick(random, INITIAL) };
  writeState(ubumeFile, initial.ubume);
  writeState(legacyFile, initial.legacy);

  const steps = [];
  for (let step = int(random, 1, 6); step > 0; step -= 1) {
    const projectRoot = pick(random, ROOTS);
    const roll = random();
    let op: Record<string, unknown>;
    if (roll < 0.45) {
      op = { op: "check", root: projectRoot, result: trustStore.isProjectTrusted(projectRoot) };
    } else {
      const trusted = roll < 0.8;
      trustStore.setProjectTrust(projectRoot, trusted);
      op = { op: "set", root: projectRoot, trusted };
    }
    steps.push({ ...op, ubume: readState(ubumeFile), legacy: readState(legacyFile) });
  }
  cases.push({ initial, steps });
  rmSync(codexHome, { recursive: true, force: true });
}

// Appended after the seeded cases: stores written before roots were canonicalized (aliases,
// mixed case, a path through `..`), and checks that must still find them.
const LEGACY_STORES = [
  '{"trustedProjectRoots":["/parity/Repo","/PARITY/repo","/parity/repo/"]}',
  '{"trustedProjectRoots":["/usr/bin/../bin","/USR/BIN","/usr/./bin/"]}',
  '{"trustedProjectRoots":["C:\\\\Work\\\\Repo","c:/work/repo","/tmp/../tmp"]}',
  '{"trustedProjectRoots":["/Parity/日本","/PARITY/EMOJI😀","/İstanbul","/ΑΣ"]}',
];
const EXTRA_ROOTS = ["/parity/repo", "/parity/Repo", "/PARITY/REPO", "/usr/bin", "/usr/BIN/", "/usr/bin/../bin", "c:/work/repo", "C:\\Work\\Repo", "/parity/日本", "/PARITY/日本", "/İstanbul", "/ΑΣ", "/ας"];
for (const text of LEGACY_STORES) {
  const codexHome = mkdtempSync(join(root, "codex-"));
  process.env.CODEX_HOME = codexHome;
  const ubumeFile = join(codexHome, "ubume-trust.json");
  const legacyFile = join(codexHome, "codexa-trust.json");
  const initial = { ubume: { text }, legacy: null as FileState };
  writeState(ubumeFile, initial.ubume);
  const steps = [];
  for (const projectRoot of EXTRA_ROOTS) {
    steps.push({ op: "check", root: projectRoot, result: trustStore.isProjectTrusted(projectRoot), ubume: readState(ubumeFile), legacy: readState(legacyFile) });
  }
  trustStore.setProjectTrust("/usr/BIN", false);
  steps.push({ op: "set", root: "/usr/BIN", trusted: false, ubume: readState(ubumeFile), legacy: readState(legacyFile) });
  trustStore.setProjectTrust("/Parity/New", true);
  steps.push({ op: "set", root: "/Parity/New", trusted: true, ubume: readState(ubumeFile), legacy: readState(legacyFile) });
  cases.push({ initial, steps });
  rmSync(codexHome, { recursive: true, force: true });
}
writeGolden("core", "config_layers_trust_store.json", { cwd: process.cwd(), cases });

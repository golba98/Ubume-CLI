/**
 * Goldens for the first answer of `locateSavedWorkspace` in `useResumeFlows.ts`: the folder a
 * user names for a chat whose own folder is gone. The reference resolves it with
 * `realpathSync(normalizeWorkspaceRoot(value))` and then asks `statSync(..).isDirectory()`; the
 * outcome is either the resolved folder or the message of the error the user is shown.
 *
 * The script builds a small tree under the isolated folder (`<base>`), runs the same two calls
 * as the hook with the real `normalizeWorkspaceRoot`, and records every outcome. The Rust test
 * builds the same tree and drives `locate_saved_workspace`.
 */
import { chmodSync, mkdirSync, realpathSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { isolate, oracle, writeGolden } from "../lib.ts";

const base = isolate();
process.chdir(join(base, "project"));
const { normalizeWorkspaceRoot } = await import(oracle("src/core/workspace/workspaceRoot.ts"));
const { errorMessage } = await import(oracle("src/core/shared/values.ts"));

type Entry =
  | { kind: "dir"; path: string }
  | { kind: "file"; path: string; text: string }
  | { kind: "link"; path: string; target: string }
  | { kind: "sealed"; path: string };

const tree: Entry[] = [
  { kind: "dir", path: "tree/plain" },
  { kind: "dir", path: "tree/with space" },
  { kind: "dir", path: "tree/ünï cödé 日本" },
  { kind: "file", path: "tree/file.txt", text: "x" },
  { kind: "link", path: "tree/link-to-plain", target: "<base>/tree/plain" },
  { kind: "link", path: "tree/link-to-file", target: "<base>/tree/file.txt" },
  { kind: "link", path: "tree/broken", target: "<base>/tree/nowhere" },
  { kind: "link", path: "tree/loop", target: "<base>/tree/loop" },
  { kind: "sealed", path: "tree/sealed" },
];

const place = (text: string) => text.replaceAll("<base>", base);
const scrub = (text: string) => text.replaceAll(base, "<base>");

for (const entry of tree) {
  const path = join(base, entry.path);
  switch (entry.kind) {
    case "dir":
      mkdirSync(path, { recursive: true });
      break;
    case "file":
      mkdirSync(join(path, ".."), { recursive: true });
      writeFileSync(path, entry.text);
      break;
    case "link":
      mkdirSync(join(path, ".."), { recursive: true });
      symlinkSync(place(entry.target), path);
      break;
    case "sealed":
      mkdirSync(join(path, "inside"), { recursive: true });
      chmodSync(path, 0o000);
      break;
  }
}

const values = [
  "<base>/tree/plain",
  "<base>/tree/plain/",
  "<base>/tree/plain//",
  "  <base>/tree/plain  ",
  "\t<base>/tree/plain\n",
  "<base>/tree/with space",
  "<base>/tree/ünï cödé 日本",
  "<base>/tree/plain/..",
  "<base>/tree/plain/../with space",
  "<base>/tree/./plain",
  "<base>/tree/link-to-plain",
  "<base>/tree/link-to-file",
  "<base>/tree/file.txt",
  "<base>/tree/file.txt/",
  "<base>/tree/file.txt/inside",
  "<base>/tree/missing",
  "<base>/tree/missing/deeper/still",
  "<base>/tree/broken",
  "<base>/tree/loop",
  "<base>/tree/sealed",
  "<base>/tree/sealed/inside",
  "<base>/tree/pl\nain",
  "<base>/tree/pl\0ain",
  "tree/plain",
  "../tree/plain",
  "../tree/missing",
  ".",
  "..",
  "",
  "   ",
  "/",
  "//",
  "/definitely/not/here",
  "<base>/project",
];

const cases = values.map((value) => {
  const asked = place(value);
  try {
    const folder = realpathSync(normalizeWorkspaceRoot(asked));
    if (!statSync(folder).isDirectory()) throw new Error("Select an existing directory.");
    return { value, outcome: "folder", text: scrub(folder) };
  } catch (error) {
    return { value, outcome: "error", text: scrub(errorMessage(error)) };
  }
});

chmodSync(join(base, "tree/sealed"), 0o755);
writeGolden("cli", "gaps_conversation_locate.json", { tree, cases });

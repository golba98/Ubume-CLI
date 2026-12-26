/**
 * Goldens for `core/workspace/workspaceGuard.ts`: diagnostic path cleanup, dependency path
 * detection, workspace containment, path extraction from prompts and shell commands, the guard
 * messages and the dangerous-command check, over a seeded corpus of hostile text.
 *
 * The guard is pure, but resolving a relative or `~/` path reads the working directory, so the
 * script pins it to `/usr/bin`; the Rust replay uses the same directory on a Linux host.
 */
import { int, oracle, pick, rng, writeGolden } from "../lib.ts";

process.chdir("/usr/bin");
const guard = await import(oracle("src/core/workspace/workspaceGuard.ts"));
const { normalizeWorkspaceRoot } = await import(oracle("src/core/workspace/workspaceRoot.ts"));

const random = rng(20261208);

const words = [
  "Edit", "edit", "Please", "update", "Read", "read", "the", "file", "at", "was", "were", "old",
  "legacy", "for example", "such as", "used to", "previously", "endpoint", "routes", "API", "url",
  "https", "webhooks", "GET", "POST", "PATCH", "get", "DELETE", "Create", "recreate", "write",
  "rewrite", "show", "Showcase", "type", "cat", "cp", "mv", "ls", "run", "Run", "install", "cd",
  "Set-Location", "pushd", "sudo", "rm", "-rf", "-fr", "-r", "of=", "dd", "if=a", "mkfs.ext4",
  "chmod", "-R", "777", "shutdown", "reboot", "poweroff", "doas", "and", "then", "&&", "||", ";",
  "|", "&", "(", ")", "[", "]", "{", "}", ",", "=", ":", ".", "!", "?", "é", "日本", "😀", "K",
  "ſudo", "İstanbul", "ΣΑΣ", "\u00a0", "\u2028", "\u2029", "\ufeff", "\u0085", "\t", "\r\n", "\n",
  "\r", "\0", "\u001b[31m", "historical", "deprecated", "outdated", "formerly", "originally",
  "copy", "Copy", "patch", "store", "dump", "deploy", "wasn't", "older", "api.py", "README.md",
  "version", "v1", "webhook", "URLs", "Routes", "OPTIONS", "HEAD", "PUT",
];

const fragments = ["a", "b c", "proj", "é", "日本", "😀", "x.y", "src", "main.rs", "lib.rs", "..", ".", "ubume", "A", "Users", "Example", "OneDrive", "node_modules", "target", ".cargo", "registry", "git", "checkouts", "index.crates.io-123", "not-index.crates.io-9", ".pnpm-store", ".npm", ".cache", "Target", "NODE_MODULES", "{ig-user-id}", ":id", "{a,b}", "{_x}", "media?fields=id", "accounts?limit=10", "q?x", "file.rs:10:5", "file.rs:7", "x:1:2:3", "out.txt;", "notes.txt.", "dir)", "dir]", "dir}", "a'b", "a\"b", "a`b", "a<b", "a|b", "ω", "K"];

function segment(): string {
  return pick(random, fragments);
}

function randomPath(): string {
  const kind = int(random, 0, 13);
  const count = int(random, 1, 5);
  const parts = Array.from({ length: count }, segment);
  switch (kind) {
    case 0:
      return `/${parts.join("/")}`;
    case 1:
      return `~/${parts.join("/")}`;
    case 2:
      return `${pick(random, ["C", "c", "D", "z"])}:${pick(random, ["\\", "/"])}${parts.join(pick(random, ["\\", "/"]))}`;
    case 3:
      return `\\\\${parts.join("\\")}`;
    case 4:
      return `${pick(random, ["./", "../", ".\\", "..\\"])}${parts.join(pick(random, ["/", "\\"]))}`;
    case 5:
      return `${parts.join("/")}/${pick(random, ["main", "lib", "x"])}.rs${pick(random, ["", ":49", ":49:22", ":0:0", ":a"])}`;
    case 6:
      return `/home/user/.cargo/registry/src/${pick(random, ["index.crates.io-123", "not-index.crates.io-1", "index.crates.io-"])}/${parts.join("/")}.rs:${int(random, 0, 200)}:${int(random, 0, 20)}`;
    case 7:
      return `/home/user/.cargo/git/checkouts/${parts.join("/")}`;
    case 8:
      return pick(random, ["/home/user/project", "/home/user/project/src/main.rs", "C:\\Users\\Example\\OneDrive\\Desktop\\3-Python\\Programs\\2-Personal\\20-Tester\\src\\main.py", "c:\\users\\example\\onedrive\\desktop\\3-python\\programs\\2-personal\\20-tester\\x", "/home/user/insta_bot/bot.py", "/etc/passwd", "/etc/{passwd,shadow}", "/{ig-user-id}/media?fields=id,media_type", "/users/:id/posts", "/v1/accounts?limit=10", "/me/accounts", "C:\\msys2.org\\mingw64\\bin", "/home/user/project/../other", "/home/user/project/./src//x/", "C:\\Users\\Example\\Desktop\\Allowed Root\\notes.txt", "/srv/allowed/x", "/srv/allowedx/y"]);
    case 9:
      return `${parts.join("/")}`;
    case 10:
      return `/${parts.join("/")}${pick(random, [":10:5", ":10", ":", "::", ":10:", ".", ")", ";"])}`;
    case 11:
      return `${pick(random, ["C:", "c:", "\\\\?\\C:", "\\\\.\\pipe"])}\\${parts.join("\\")}`;
    case 12:
      return `/${parts.join("/")}/`;
    default:
      return `${pick(random, ["\\\\server\\share", "\\\\server/share", "//server/share"])}\\${parts.join("\\")}`;
  }
}

function quoted(text: string): string {
  const roll = random();
  if (roll < 0.15) return `"${text}"`;
  if (roll < 0.22) return `'${text}'`;
  if (roll < 0.28) return `\`${text}\``;
  if (roll < 0.31) return `"${text}'`;
  if (roll < 0.34) return `(${text})`;
  if (roll < 0.37) return `[${text}]`;
  if (roll < 0.4) return `${text}.`;
  if (roll < 0.42) return `${text},`;
  if (roll < 0.44) return `=${text}`;
  return text;
}

function randomText(): string {
  const count = int(random, 0, 14);
  const out: string[] = [];
  for (let index = 0; index < count; index += 1) {
    out.push(random() < 0.4 ? quoted(randomPath()) : pick(random, words));
  }
  const separators = [" ", " ", " ", "  ", "\n", ". ", "; ", ", ", "", "\t"];
  let text = "";
  for (const token of out) text += token + pick(random, separators);
  return random() < 0.5 ? text.trim() : text;
}

const posixRoots = ["/home/user/project", "/home/user/insta_bot", "/", "/home/user/project/", "/home/user/project//", "/Home/User/Project", "/home/user/project/../project", "relative/root", "", "  /home/user/project  ", "~/project", "/home/日本/é", "/srv"];
const windowsRoots = [
  "C:/Users/Example/OneDrive/Desktop/3-Python/Programs/2-Personal/20-Tester",
  "C:\\Users\\Example\\OneDrive\\Desktop\\3-Python\\Programs\\2-Personal\\20-Tester",
  "c:\\users\\example",
  "C:\\",
  "C:/",
  "D:\\work\\",
  "\\\\server\\share\\proj",
  "\\\\server\\share",
  "C:\\Users\\Example\\..\\Other",
];
const allowedChoices = ["C:\\Users\\Example\\Desktop\\Allowed Root", "/srv/allowed", "/srv/allowed/", "relative/allowed", "", "~/allowed", "\\\\server\\share\\other", "C:/Users/Example/OneDrive/Desktop/3-Python/Programs/2-Personal/20-Tester", "/home/user/project", "/etc", "c:\\USERS\\example\\desktop\\allowed root"];

function randomRoot(): string {
  return random() < 0.55 ? pick(random, posixRoots) : pick(random, windowsRoots);
}

function randomAllowed(): string[] {
  const count = random() < 0.5 ? 0 : int(random, 1, 3);
  return Array.from({ length: count }, () => pick(random, allowedChoices));
}

function attempt<T>(run: () => T): T | { error: string } {
  try {
    return run();
  } catch (error) {
    return { error: String((error as Error).message) };
  }
}

// Fixed cases from the reference tests and the corners of each pattern.
const fixedTexts = [
  "Please update C:\\Users\\Example\\OneDrive\\Desktop\\3-Python\\Programs\\2-Personal\\20-Tester\\src\\main.py",
  "Please edit C:\\Users\\Example\\Desktop\\Other\\notes.txt",
  'Use "C:\\Users\\Example\\Desktop\\Other Folder\\notes file.txt" instead',
  "Edit ..\\outside.txt",
  "error[E0308]\n  --> src/main.rs:49:22",
  "error[E0308]\n  --> /home/user/project/src/main.rs:49:22",
  "/home/user/.cargo/registry/src/index.crates.io-123/iced_widget/src/container.rs:109:12\n  --> src/main.rs:49:22",
  "Call /{ig-user-id}/media?fields=id,media_type,timestamp to list posts.",
  "Add a handler for /users/:id/posts in api.py.",
  "The client hits /v1/accounts?limit=10 for paging.",
  "Document the GET /me/accounts endpoint in README.md.",
  "Show /etc/{passwd,shadow}",
  "Create /etc/ubume.conf with the token.",
  "Run `cp config.json /etc/insta_bot/config.json` after setup.",
  "DELETE /etc/passwd",
  "Previously we stored tokens elsewhere; now write them to /home/other/tokens.txt.",
  "/home/other/notes.txt",
  "The old config was kept in /home/other/app.toml.\nCopy settings into /home/other/app.toml too.",
  "The legacy file was ../outside.txt",
  "The legacy file was ..\\outside.txt",
  "The old venv was built against C:\\Python39\\Scripts\\python.exe; recreate it in ./venv.",
  '"\\\\a"b\\c\\d" and \'\\\\x\'y\\z\\w\'',
  '"C:\\a"b"',
  "'./x' \"../y\" `./z`",
  "\"/a/b\" '/c/d' `/e/f` \"~/g\"",
  "x=/a/b,(/c/d)[/e/f]{/g/h}",
  "/a/b/c.rs:1:2:3",
  "a/b/c.rs:1:2:3 a\\b.rs a/b.RS",
  "cd ..",
  "Set-Location ..",
  "pushd ..",
  "echo cd",
  "x;cd /tmp",
  "x && CD /tmp",
  "x || cdx",
  "rm -rf build",
  "sudo apt install x",
  "dd if=a of=/dev/sda",
  "mkfs.ext4 /dev/sdb",
  "ls -la",
  "rm notes.txt",
  "git status",
  "chmod 644 file",
  ":(){ :|:& };:",
  "echo > /dev/nvme0",
  "chmod -R 777 /",
  "dd if=a\u2028of=b",
  "dd if=a\rof=b",
  "dd if=a of=b",
  "ſudo ls",
  "rm -R/x",
  "RM -RF x",
  "rm -frx",
  "rm -f",
  "rm -r_",
  "rm\u00a0-rf",
  "rm\u0085-rf",
  "rm\ufeff-rf",
  "",
  "   ",
  "Edit /a/b. Then /c/d! Or /e/f? Maybe /g/h;",
  "GET\u00a0/x/y",
  "see `GET /x/y` docs",
  "The api at /x/{id}",
  "an example /x/y such as",
  "/x/y.\nwrite",
  "write it: \"/home/other/a b.txt\"",
];

const cases: unknown[] = [];
for (let index = 0; index < 3000; index += 1) {
  const text = index < fixedTexts.length ? (fixedTexts[index] as string) : randomText();
  const root = index < fixedTexts.length ? pick(random, [posixRoots[0], posixRoots[1], windowsRoots[0]]) as string : randomRoot();
  const allowed = randomAllowed();
  cases.push({
    text,
    root,
    allowed,
    normalizedRoot: attempt(() => normalizeWorkspaceRoot(root)),
    references: attempt(() => guard.extractExplicitPathReferences(text)),
    shell: attempt(() => guard.findOutsideWorkspacePaths(text, root, allowed, { context: "shell" })),
    prompt: attempt(() => guard.findOutsideWorkspacePaths(text, root, allowed, { context: "prompt" })),
    promptMessage: attempt(() => guard.getPromptWorkspaceGuardMessage(text, root, allowed)),
    shellMessage: attempt(() => guard.getShellWorkspaceGuardMessage(text, root, allowed)),
    navigation: guard.containsDirectoryNavigationCommand(text),
    dangerous: guard.isDangerousShellCommand(text),
  });
}

// Strict shell checking made the golden larger than the 4 MB limit: keep the first 2700 seeded
// cases (the generator still runs all 3000 so the path corpus below does not shift).
cases.length = 2700;

// Hardening cases, appended after the seeded corpus so the corpus above does not shift.
const hardeningTexts = [
  "cat /tmp/node_modules/secret.txt",
  "read /home/user/project/node_modules/../../etc/passwd",
  "cat /home/user/project/node_modules/pkg/index.js",
  "ls /home/user/.cargo/registry/src/index.crates.io-123/x/src/lib.rs",
  "rm -rfv /tmp/something",
  "rm --recursive /tmp/something",
  "rm --recursive-x /tmp/x",
  "rm -v -R /tmp/x",
  "rm -v /tmp/x -r",
  "rm /tmp/a;-r",
  "rm -vf x",
  "rm\u00a0--recursive x",
  "RM --RECURSIVE x",
  "rm -fr\nx",
  "rm -ab-r x",
  "rm x -r\n",
  "rm -r",
];
for (const text of hardeningTexts) {
  for (const root of ["/home/user/project", windowsRoots[0] as string]) {
    const allowed: string[] = [];
    cases.push({
      text,
      root,
      allowed,
      normalizedRoot: attempt(() => normalizeWorkspaceRoot(root)),
      references: attempt(() => guard.extractExplicitPathReferences(text)),
      shell: attempt(() => guard.findOutsideWorkspacePaths(text, root, allowed, { context: "shell" })),
      prompt: attempt(() => guard.findOutsideWorkspacePaths(text, root, allowed, { context: "prompt" })),
      promptMessage: attempt(() => guard.getPromptWorkspaceGuardMessage(text, root, allowed)),
      shellMessage: attempt(() => guard.getShellWorkspaceGuardMessage(text, root, allowed)),
      navigation: guard.containsDirectoryNavigationCommand(text),
      dangerous: guard.isDangerousShellCommand(text),
    });
  }
}

const pathCases: unknown[] = [];
const fixedPaths = [
  "/home/user/project/src/main.rs:10:5",
  "/home/user/project/src/main.rs:10",
  "src/main.rs:22:9",
  "C:\\Users\\me\\project\\src\\main.rs:12:5",
  "C:12:5",
  "C:\\12:5",
  "a:1:2:3",
  ":1",
  "",
  "x:١٢",
  "/home/user/.cargo/registry/src/not-index.crates.io-123/iced_widget/src/container.rs:109:12",
  "/home/user/.cargo/registry/src/index.crates.io-123/iced_widget/src/container.rs",
  "/home/user/.cargo/git/checkouts/example-123/src/lib.rs",
  "/home/user/project/node_modules/pkg/index.js",
  "registry/src/index.crates.io-x",
  "registry\\src\\index.crates.io-x\\a\\b",
  "git/checkouts",
  "a/",
  "/",
  "src\\main.py",
  "  'src/main.py'  ",
  "\"C:\\x\"",
  "`~/x`",
  ".\\next",
  "..",
  "TARGET/x",
  "x/.Cargo/Registry",
  "x/.cargo/git/x",
];
for (let index = 0; index < 3000; index += 1) {
  const path = index < fixedPaths.length ? (fixedPaths[index] as string) : random() < 0.8 ? randomPath() : quoted(randomPath());
  const root = randomRoot();
  const allowed = randomAllowed();
  pathCases.push({
    path,
    root,
    allowed,
    diagnostic: guard.normalizeDiagnosticPath(path),
    skipped: guard.isSkippedExternalDependencyPath(path),
    formatted: guard.formatSkippedDependencyPath(path),
    resolved: attempt(() => guard.resolveWorkspacePath(path, root)),
    inside: attempt(() => guard.isPathInsideWorkspace(path, root)),
    insideAllowed: attempt(() => guard.isPathInsideAllowedRoots(path, root, allowed)),
  });
}

for (const path of ["node_modules/../../etc/passwd", "a/node_modules/../b", "x/../node_modules", "x/./target/y", "node_modules/..", "a\\node_modules\\..\\..\\b", "/a/target/../../b", "//node_modules//", "", ".", "../node_modules/x", "/home/user/.cargo/registry/../x", "/home/user/.cargo/git/checkouts/../../x"]) {
  const root = "/home/user/project";
  const allowed: string[] = [];
  pathCases.push({
    path,
    root,
    allowed,
    diagnostic: guard.normalizeDiagnosticPath(path),
    skipped: guard.isSkippedExternalDependencyPath(path),
    formatted: guard.formatSkippedDependencyPath(path),
    resolved: attempt(() => guard.resolveWorkspacePath(path, root)),
    inside: attempt(() => guard.isPathInsideWorkspace(path, root)),
    insideAllowed: attempt(() => guard.isPathInsideAllowedRoots(path, root, allowed)),
  });
}

writeGolden("core", "workspace_base_guard.json", { cwd: process.cwd(), cases, pathCases });

/**
 * Goldens for `ubume_core::path`: `path.posix` and `path.win32` of the runtime the reference
 * runs on, over fixed edge cases and seeded corpora, plus the reference's `isWindowsStylePath`.
 *
 * `resolve` and `relative` read the process's current directory. Each case records the
 * directory it stands for and passes it explicitly, so the goldens do not depend on where
 * this script runs:
 *
 * - posix: `resolve(cwd, ...parts)`.
 * - win32: the same, with every drive root listed ahead of a cwd that names a drive or a
 *   share. A drive-relative part (`D:notes`) on a drive the cwd is not on then resolves
 *   against that drive's root, which is what a Windows host does when it has no per-drive
 *   `=D:` variable. A cwd without a drive (`\work`) is passed alone.
 * - `relative(from, to)` is called on the two paths resolved this way.
 */
import { posix, win32 } from "node:path";
import { int, load, pick, rng, runtimeInfo, writeGolden } from "../lib.ts";

const { isWindowsStylePath } = await load("src/core/workspace/workspaceRoot.ts");

type Random = () => number;
type Api = typeof posix;
type Parts = [root: string, dir: string, base: string, ext: string, name: string];

const NAMES = [
  "a", "b", "c", "x", "ab", "abc", "abcd", "foo", "bar", "baz", "foobar", "src", "lib", "node_modules",
  "file.txt", "index.test.tsx", "archive.tar.gz", "README", "Makefile", "a.b", "a.b.c.d", "name.", "name..", "a..b",
  ".bashrc", ".git", ".a.", "..hidden", ".env.local", "...", "....", ". .", ".x", "x.", ".txt", "..txt",
  " ", "a b", " lead", "trail ", "two  spaces", "tab\there", "line\nbreak",
  "ünïcödé", "Ünïcödé", "ÜNÏCÖDÉ", "日本語", "ファイル.txt", "файл.txt", "ФАЙЛ.TXT", "é", "É", "éa", "Éa", "ß", "ẞ",
  "ΑΣ", "ας", "İstanbul", "i̇stanbul", "K", "k", "e\u0301", "€", "😀", "😀.png", "👨‍👩‍👧.jpg", "🇯🇵", "a😀b.é",
  "UPPER", "upper", "MiXeD", "mixed", "FILE.TXT", "File.Txt", "FOO", "Foo", "BAR",
  "x:y", ":", "a:", ":a", "C:", "c:", "D:", "C:x", "1:", "con", "CON:", "com1:", "nul:", "PRN", "aux.txt",
  "-", "~", "$HOME", "%APPDATA%", "*", "?", "[x]", "a,b", "a;b", "a=b", "#", "@", "'", '"q"',
  "back\\slash", "a\\b\\c", "\\",
];
const EXTENSIONS = ["", "", ".txt", "txt", ".", "..", ".tar.gz", "tar.gz", ".é", "😀", ".d.ts", " ", ".x.", "/", "\\"];

function segment(random: Random): string {
  const roll = random();
  if (roll < 0.16) return "..";
  if (roll < 0.24) return ".";
  if (roll < 0.27) return "";
  return pick(random, NAMES);
}

/** A path built from a root, segments joined by the flavor's separator spellings, and an ending. */
function buildPath(random: Random, roots: readonly string[], separators: readonly string[], maxSegments = 6): string {
  let out = pick(random, roots);
  const count = int(random, 0, maxSegments);
  for (let index = 0; index < count; index += 1) {
    if (index > 0) out += pick(random, separators);
    out += segment(random);
  }
  if (random() < 0.3) out += pick(random, separators);
  return out;
}

const POSIX_ROOTS = ["", "", "", "", "/", "/", "/", "//", "///", "./", "../", "~/", "/./", "/../"];
const POSIX_SEPARATORS = ["/", "/", "/", "/", "/", "//", "///"];
const posixPath = (random: Random, maxSegments?: number) => buildPath(random, POSIX_ROOTS, POSIX_SEPARATORS, maxSegments);

const WIN32_ROOTS = [
  "", "", "", "", "", "\\", "\\", "/", ".\\", "..\\", "./", "../", "~\\",
  "C:", "C:\\", "C:\\", "C:/", "c:", "c:\\", "c:/", "D:", "D:\\", "d:\\", "d:", "Z:/", "z:", "E:\\\\", "C:\\/", "C:.", "C:..",
  "\\\\server\\share", "\\\\server\\share\\", "//server/share/", "\\\\SERVER\\Share\\", "\\\\server\\other\\",
  "\\\\other\\share\\", "\\\\server\\\\share\\", "\\/server/share/", "\\\\server\\share name\\", "\\\\192.168.0.1\\c$\\",
  "\\\\sérvér\\partagé\\", "\\\\SÉRVÉR\\PARTAGÉ\\", "\\\\日本\\共有\\",
  "\\\\?\\C:\\", "\\\\?\\c:\\", "\\\\?\\UNC\\server\\share\\", "\\\\.\\pipe\\", "\\\\.\\C:\\", "\\\\.\\PhysicalDrive0",
  "\\\\?\\", "\\\\.\\", "\\\\?", "\\\\.", "//./", "//?/C:/",
  "\\\\server", "\\\\server\\", "\\\\", "\\\\\\", "\\\\\\server\\share\\", "//", "///",
  // Not drives: the characters around the two ASCII letter ranges, a digit, a non-ASCII letter.
  "1:", "1:\\", "é:\\", "CC:\\", ":\\", "@:\\", "[:\\", "`:/", "{:\\",
];
const WIN32_SEPARATORS = ["\\", "\\", "\\", "\\", "/", "/", "\\\\", "//", "\\/", "/\\", "\\\\\\"];
const win32Path = (random: Random, maxSegments?: number) => buildPath(random, WIN32_ROOTS, WIN32_SEPARATORS, maxSegments);

const POSIX_CWDS = [
  "/", "/work/dir", "/home/üser/proj ect", "/a/b/c/d/e", "/tmp", "//double", "/trailing/", "/dots/./x/../y", "/日本語/😀",
  "/foo", "/foo/bar", "/ab", "/home/user/project",
];
/** Current directories that name a drive or a share. */
const WIN32_DEVICE_CWDS = [
  "C:\\", "C:\\work\\dir", "c:\\Work\\Dir", "D:\\", "D:\\data\\proj ect", "d:\\data", "Z:\\ünï\\😀", "C:\\a\\b\\c\\d\\e",
  "C:/mixed/slashes", "C:\\trailing\\", "C:\\foo", "C:\\foo\\bar", "C:\\ab",
  "\\\\server\\share", "\\\\server\\share\\dir\\sub", "\\\\SERVER\\Share\\Dir", "\\\\?\\C:\\work", "\\\\.\\pipe\\x",
];
/** Current directories without a drive, as a POSIX host supplies them. */
const WIN32_ROOTED_CWDS = ["\\work\\dir", "/home/user/project", "\\", "/", "\\ab", "\\foo\\bar"];
const WIN32_CWDS = [...WIN32_DEVICE_CWDS, ...WIN32_DEVICE_CWDS, ...WIN32_ROOTED_CWDS];

const DRIVE_ROOTS = Array.from("ABCDEFGHIJKLMNOPQRSTUVWXYZ", (letter) => `${letter}:\\`);

/** A relative cwd would let the directory this script runs in leak into a golden. */
function absolute(api: Api, cwd: string): string {
  if (!api.isAbsolute(cwd)) throw new Error(`the current directory of a case must be absolute: ${cwd}`);
  return cwd;
}
/** Whether an absolute win32 path names a drive or a share: its resolved root is more than a separator. */
const namesDevice = (cwd: string) => win32.parse(win32.resolve(cwd)).root.length > 1;
const posixResolve = (cwd: string, parts: string[]) => posix.resolve(absolute(posix, cwd), ...parts);
const win32Resolve = (cwd: string, parts: string[]) =>
  namesDevice(absolute(win32, cwd)) ? win32.resolve(...DRIVE_ROOTS, cwd, ...parts) : win32.resolve(cwd, ...parts);

const POSIX_FIXED = [
  "", ".", "..", "/", "//", "///", "./", "../", "/.", "/..", "/../", "/./", "a", "a/", "/a", "/a/", "//a", "///a", "//a//",
  "a/b", "a//b", "/a/b", "/a//b", "/a/b/", "a/b/c/../../d", "../../x", "/../../x", "./a/./b/.", "a/..", "a/../", "a/../..",
  "/foo/bar/baz/asdf/quux/..", "/foo/bar//baz/asdf/quux/..", "/home/user/dir/file.txt", "/home/user/dir/",
  "file", "file.", "file..", ".file", "..file", ".file.", "file.ext", "file.tar.gz", "/x/.bashrc", "/x/..", "/x/...", "x/.a.b",
  "x/y.z/", "x/y.z//", "x/.//", "x/..//", "aaa/bbb", "/aaa/bbb", "aaa/bbb/", "aaa\\bbb", "C:\\foo\\bar", "C:/foo/bar",
  "\\\\server\\share\\x", " ", " / ", "/ /", "a b/c d.e f", "😀/é/日本語.txt", "é", "/é", "é/", "ab", "/ab", "/abc",
];
const WIN32_FIXED = [
  "", ".", "..", "\\", "/", "\\\\", "//", "\\\\\\", ".\\", "..\\", "\\.", "\\..", "\\..\\", "a", "a\\", "\\a", "\\a\\", "a/b",
  "a\\b", "a\\\\b", "a/\\b", "C:", "c:", "C:\\", "C:/", "C:\\\\", "C:.", "C:..", "C:foo", "C:foo\\bar", "C:\\foo", "C:\\foo\\",
  "C:\\foo\\bar\\..\\baz", "C:..\\..\\x", "C:\\..\\..\\x", "C:/foo/bar", "c:\\FOO\\Bar.TXT", "C:\\path\\dir\\file.txt",
  "C:\\temp\\\\foo\\bar\\..\\", "C:////temp\\\\/\\/\\/foo/bar", "D:x", "Z:\\", "1:\\x", "é:\\x", "CC:\\x", ":\\x", "@:\\x", "[:\\x",
  "\\\\server\\share", "\\\\server\\share\\", "\\\\server\\share\\x", "\\\\server\\share\\x\\", "\\\\server\\share\\x\\..\\..\\..",
  "//server/share", "//server/share/x", "\\\\server", "\\\\server\\", "\\\\server\\\\", "\\\\server\\\\share", "\\\\\\server\\share",
  "\\\\?\\C:\\x", "\\\\?\\C:\\x\\..\\y", "\\\\?\\UNC\\server\\share\\x", "\\\\.\\pipe", "\\\\.\\pipe\\", "\\\\.\\pipe\\name",
  "\\\\.\\C:\\x", "\\\\?\\", "\\\\.\\", "\\\\?", "\\\\.", "//./x", "//?/C:/x",
  "file", "file.", "file..", ".file", "..file", "file.ext", "file.tar.gz", "C:.file", "C:..file", "C:file.ext", "C:\\x\\.bashrc",
  "x\\y.z\\", "x\\y.z\\\\", "x:y", "x:y.z", "a:b\\c", "foo:bar", "foo:\\bar", "CON:", "CON:foo", "a\\CON:", "COM1:..\\foo",
  "\\\\?\\COM1:x", "a\\..\\C:\\x", "a/../C:", "./C:foo", "x/../:", " ", " \\ ", "C:\\a b\\c d.e f", "C:\\😀\\é\\日本語.txt",
  "\\é", "\\ab", "\\abc", "\\abcd", "\\éa",
];

const longTail = "/deep".repeat(1100);
const POSIX_LONG = [
  `/root${longTail}/file.tar.gz`,
  `${"seg/".repeat(700)}${"../".repeat(690)}leaf.txt/`,
  `/${"ünï😀/".repeat(260)}..//last.é`,
];
const WIN32_LONG = [
  `C:\\root${longTail.replaceAll("/", "\\")}\\file.tar.gz`,
  `${"seg\\".repeat(700)}${"../".repeat(690)}leaf.txt\\`,
  `\\\\server\\share\\${"ünï😀\\".repeat(260)}..//last.é`,
];

/** Fails on a string a Rust `&str` cannot hold, so every case is replayable. */
function wellFormed<T>(value: T): T {
  const visit = (item: unknown): void => {
    if (typeof item === "string") {
      if (!item.isWellFormed()) throw new Error(`lone surrogate in ${JSON.stringify(item)}`);
    } else if (typeof item === "object" && item !== null) {
      Object.values(item).forEach(visit);
    }
  };
  visit(value);
  return value;
}

/** Suffixes aimed at one path: its own tail, its extension, longer strings ending in its name. */
function suffixFor(api: Api, random: Random, path: string): string {
  const base = api.basename(path);
  const scalars = Array.from(base);
  switch (int(random, 0, 11)) {
    case 0:
      return api.extname(path);
    case 1:
      return base;
    case 2:
    case 3:
      return scalars.slice(int(random, 0, scalars.length)).join("");
    case 4:
      return pick(random, ["x", "aaaa", "é", "😀", "long-prefix-", "€€"]) + base;
    case 5:
      return path;
    case 6:
      return `${path}x`;
    case 7:
      return pick(random, [api.sep, "/"]) + base;
    case 8:
      return base + pick(random, [api.sep, "/", "x"]);
    case 9:
      return pick(random, EXTENSIONS);
    case 10:
      return "";
    default:
      return pick(random, NAMES);
  }
}

/**
 * Paths and suffixes whose lengths compare differently in bytes and in UTF-16 units: a
 * suffix that ends with the name but is longer by a varying amount of junk.
 */
function suffixLengthCases(api: Api): [string, string, string][] {
  const cases: [string, string, string][] = [];
  for (const dir of ["", "a", "€", "éé", "😀", "日本語"]) {
    for (const base of ["c", "file.txt", "é", "😀b"]) {
      for (const ending of ["", api.sep, api.sep + api.sep]) {
        for (const junk of ["a", "é", "€", "😀"]) {
          for (let repeat = 0; repeat <= 6; repeat += 1) {
            const path = (dir === "" ? "" : dir + api.sep) + base + ending;
            const suffix = junk.repeat(repeat) + base;
            cases.push([path, suffix, api.basename(path, suffix)]);
          }
        }
      }
    }
  }
  for (const path of ["/", "//", "///", "////", "\\", "\\\\", "\\\\\\", "C:", "C:\\", "C:\\\\", "C:/", "c:"]) {
    for (const suffix of ["a", "aa", "aaa", "é", "éé", "€", "😀", "/", "\\", ":", "C:", "C:\\"]) {
      cases.push([path, suffix, api.basename(path, suffix)]);
    }
  }
  return cases;
}

const flipCase = (text: string) =>
  Array.from(text, (scalar) => (scalar === scalar.toUpperCase() ? scalar.toLowerCase() : scalar.toUpperCase())).join("");

interface FlavorSetup {
  api: Api;
  seed: number;
  fixed: readonly string[];
  long: readonly string[];
  cwds: readonly string[];
  roots: readonly string[];
  separators: readonly string[];
  path: (random: Random, maxSegments?: number) => string;
  resolve: (cwd: string, parts: string[]) => string;
  /** Whether name comparison ignores case, which decides how related paths are varied. */
  caseInsensitive: boolean;
  fixedJoins: string[][];
  fixedResolves: [cwd: string, parts: string[]][];
  fixedRelatives: [cwd: string, from: string, to: string][];
  /** Current directories under which every pairing of `SHORT_NAMES` is made relative. */
  shortCwds: readonly string[];
}

/** Names whose common prefixes are one, two and three bytes long, some ending inside a scalar. */
const SHORT_NAMES = ["", "a", "ab", "AB", "abc", "abcd", "abé", "ab€x", "é", "éa", "É", "x:", "ab/c", "abc/d"];

function dump(setup: FlavorSetup) {
  const { api } = setup;
  const random = rng(setup.seed);
  const path = () => setup.path(random);

  const paths = [...setup.fixed, ...Array.from({ length: 5000 }, path), ...setup.long];
  const parsed = paths.map((item) => api.parse(item));
  const parts = (value: ReturnType<Api["parse"]>): Parts => [value.root, value.dir, value.base, value.ext, value.name];

  const basenameSuffix: [string, string, string][] = [
    ...suffixLengthCases(api),
    ...Array.from({ length: 3200 }, (): [string, string, string] => {
      const item = path();
      const suffix = suffixFor(api, random, item);
      return [item, suffix, api.basename(item, suffix)];
    }),
  ];

  const partList = (max: number) =>
    Array.from({ length: int(random, 0, max) }, () => (random() < 0.12 ? "" : setup.path(random, 3)));
  const joins = [...setup.fixedJoins, ...Array.from({ length: 3200 }, () => partList(5)), [setup.long[1] as string, "..", "x"]];
  const join = joins.map((list): [string[], string] => [list, api.join(...list)]);

  const resolves: [string, string[]][] = [
    ...setup.fixedResolves,
    ...setup.cwds.map((cwd): [string, string[]] => [cwd, []]),
    ...setup.cwds.map((cwd): [string, string[]] => [cwd, [""]]),
    ...setup.cwds.map((cwd): [string, string[]] => [cwd, ["."]]),
    ...Array.from({ length: 3200 }, (): [string, string[]] => [pick(random, setup.cwds), partList(4)]),
    [setup.cwds[1] as string, [setup.long[1] as string, "..", "x"]],
  ];
  const resolve = resolves.map(([cwd, list]): [string, string[], string] => [cwd, list, setup.resolve(cwd, list)]);

  // Pairs that share a root and some leading segments, so common prefixes of every shape occur.
  const related = (): [string, string] => {
    const separator = () => pick(random, setup.separators);
    const segments = (max: number) => Array.from({ length: int(random, 0, max) }, () => segment(random));
    const assemble = (root: string, list: string[]) => list.reduce((out, item, index) => out + (index > 0 ? separator() : "") + item, root);
    const root = pick(random, setup.roots);
    const shared = segments(4);
    const vary = (text: string) => (setup.caseInsensitive && random() < 0.35 ? flipCase(text) : text);
    const from = assemble(root, [...shared, ...segments(3)]);
    const otherRoot = random() < 0.12 ? pick(random, setup.roots) : vary(root);
    const to = assemble(otherRoot, [...shared.map(vary), ...segments(3)]) + (random() < 0.2 ? separator() : "");
    return [from, to];
  };
  const relatives: [string, string, string][] = [
    ...setup.fixedRelatives,
    ...setup.shortCwds.flatMap((cwd) =>
      SHORT_NAMES.flatMap((from) => SHORT_NAMES.map((to): [string, string, string] => [cwd, from, to])),
    ),
    ...Array.from({ length: 2600 }, (): [string, string, string] => [pick(random, setup.cwds), ...related()]),
    ...Array.from({ length: 1400 }, (): [string, string, string] => [pick(random, setup.cwds), path(), path()]),
    [setup.cwds[1] as string, setup.long[0] as string, `${setup.long[0]}${api.sep}..${api.sep}..${api.sep}sibling`],
  ];
  const relative = relatives.map(([cwd, from, to]): [string, string, string, string] => [
    cwd,
    from,
    to,
    api.relative(setup.resolve(cwd, [from]), setup.resolve(cwd, [to])),
  ]);

  const field = (choices: () => string) => (random() < 0.4 ? "" : choices());
  const formats: Parts[] = [
    ...Array.from({ length: 1500 }, () => parts(pick(random, parsed))),
    ...Array.from({ length: 1500 }, (): Parts => {
      const root = field(() => pick(random, setup.roots));
      return [
        root,
        field(() => (random() < 0.3 ? root : path())),
        field(() => pick(random, NAMES)),
        field(() => pick(random, EXTENSIONS)),
        field(() => pick(random, NAMES)),
      ];
    }),
  ];
  const format = formats.map((value): [Parts, string] => [
    value,
    api.format({ root: value[0], dir: value[1], base: value[2], ext: value[3], name: value[4] }),
  ]);

  return wellFormed({
    sep: api.sep,
    delimiter: api.delimiter,
    paths,
    normalize: paths.map((item) => api.normalize(item)),
    dirname: paths.map((item) => api.dirname(item)),
    basename: paths.map((item) => api.basename(item)),
    extname: paths.map((item) => api.extname(item)),
    isAbsolute: paths.map((item) => api.isAbsolute(item)),
    parse: parsed.map(parts),
    basenameSuffix,
    join,
    resolve,
    relative,
    format,
  });
}

const posixGolden = dump({
  api: posix,
  seed: 20261208,
  fixed: POSIX_FIXED,
  long: POSIX_LONG,
  cwds: POSIX_CWDS,
  roots: POSIX_ROOTS,
  separators: POSIX_SEPARATORS,
  path: posixPath,
  resolve: posixResolve,
  caseInsensitive: false,
  fixedJoins: [
    [], [""], ["", ""], ["."], ["/"], ["a"], ["a", "b"], ["/a", "/b"], ["a/", "/b/"], ["", "a"], ["a", ""], ["a", "..", "..", "b"],
    ["/foo", "bar", "baz/asdf", "quux", ".."], ["//a", "b"], ["", "/a"], [" ", "a"], ["a", "../../.."], ["/", "..", "x"],
  ],
  fixedResolves: [
    ["/work", ["/foo/bar", "./baz"]], ["/work", ["/foo/bar", "/tmp/file/"]], ["/work", ["wwwroot", "static_files/png/", "../gif/image.gif"]],
    ["/work", ["a", "/b", "c"]], ["/work", ["..", "..", ".."]], ["/work", ["", "", ""]], ["/work", ["./"]], ["/work/", ["x/"]],
    ["/", [".."]], ["/a/b", ["../../../c"]], ["/work", ["//x", "y"]], ["/work", ["~", "x"]], ["/work", ["C:\\x"]],
  ],
  shortCwds: ["/", "/ab"],
  fixedRelatives: [
    ["/work", "", ""], ["/work", "", "a"], ["/work", "a", ""], ["/work", "a", "a"], ["/work", ".", ".."], ["/work", "..", "."],
    ["/", "/data/orandea/test/aaa", "/data/orandea/impl/bbb"], ["/", "/foo/bar", "/foo/bar/baz"], ["/", "/foo/bar/baz", "/foo/bar"],
    ["/", "/", "/foo"], ["/", "/foo/bar", "/"], ["/", "/foo", "/foobar"], ["/", "/foobar", "/foo"], ["/", "/foo/bar", "/foo/barbaz"],
    ["/", "/a/é", "/a/éa"], ["/", "/é", "/éa"], ["/", "/ab", "/abc"], ["/", "/abcd", "/ab"], ["/", "/😀/x", "/😀/y"], ["/", "/a", "/A"],
    ["/work/dir", "x/y", "../z"], ["/work/dir", "/", "/"], ["/work/dir", "/work/dir", "."], ["/work/dir", "a/", "a"],
  ],
});

const win32Golden = dump({
  api: win32,
  seed: 80216202,
  fixed: WIN32_FIXED,
  long: WIN32_LONG,
  cwds: WIN32_CWDS,
  roots: WIN32_ROOTS,
  separators: WIN32_SEPARATORS,
  path: win32Path,
  resolve: win32Resolve,
  caseInsensitive: true,
  fixedJoins: [
    [], [""], ["", ""], ["."], ["\\"], ["/"], ["a"], ["a", "b"], ["\\a", "\\b"], ["a/", "/b/"], ["", "a"], ["a", ""],
    ["//server", "share"], ["//server", "share", "x"], ["\\\\server\\share", "..", "x"], ["\\\\", "server", "share"], ["//", "a"],
    ["///server", "share"], ["\\", "\\server", "share"], ["", "//server", "share"], ["//server/", "/share"], ["/", "/", "a"],
    ["C:", "foo"], ["C:\\", "foo"], ["C:", "\\foo"], ["C:foo", "..", ".."], ["c:", "D:\\x"], ["a", "C:\\x"], ["a", "..", "C:\\x"],
    ["a", "CON:b"], ["a/b", "nul:..", "c"], ["\\\\?\\C:", "x"], ["\\\\.\\pipe", "name"], ["//?", "C:", "x"],
  ],
  fixedResolves: [
    ["C:\\work", ["C:\\foo\\bar", ".\\baz"]], ["C:\\work", ["\\foo\\bar", "D:\\tmp\\file\\"]], ["C:\\work", ["wwwroot", "static/png/", "../gif/image.gif"]],
    ["C:\\work", ["a", "D:b"]], ["C:\\work", ["D:b", "a"]], ["C:\\work", ["c:b"]], ["c:\\work", ["C:b"]], ["C:\\work", ["D:"]], ["C:\\work", ["D:", "E:", "x"]],
    ["C:\\work", ["D:a", "d:b", "D:\\c", "d:e"]], ["C:\\work", ["\\x", "D:y"]], ["C:\\work", ["D:y", "\\x"]], ["C:\\work", ["\\\\server\\share", "D:y"]],
    ["C:\\work", ["\\\\server\\share\\a", "..\\..\\..\\b"]], ["C:\\work", ["\\\\server\\share", "\\x"]], ["C:\\work", ["//server/share", "x", "//other/share"]],
    ["C:\\work", ["\\\\.\\pipe"]], ["C:\\work", ["\\\\?\\C:\\x\\..\\y"]], ["C:\\work", ["//server"]], ["C:\\work", ["//server//"]], ["C:\\work", ["//./"]],
    ["\\\\server\\share\\dir", ["D:x"]], ["\\\\server\\share\\dir", ["d:x\\..\\..\\y"]], ["\\\\server\\share\\dir", ["\\x"]], ["\\\\server\\share\\dir", [".."]],
    ["\\work\\dir", ["D:x"]], ["\\work\\dir", ["x"]], ["\\work\\dir", ["\\x"]], ["/home/user/project", ["C:x", "y"]], ["/", ["D:"]],
    ...Array.from("AaMmQqZz", (letter): [string, string[]] => ["C:\\work\\dir", [`${letter}:x`, "y"]]),
    ...Array.from("AaCcZz", (letter): [string, string[]] => ["c:\\Work", [`${letter}:`]]),
  ],
  shortCwds: ["\\", "/", "C:\\", "\\\\server\\share", "\\ab"],
  fixedRelatives: [
    ["C:\\work", "", ""], ["C:\\work", "", "a"], ["C:\\work", "a", ""], ["C:\\work", "a", "A"], ["C:\\work", ".", ".."],
    ["C:\\", "C:\\orandea\\test\\aaa", "C:\\orandea\\impl\\bbb"], ["C:\\", "C:\\foo\\bar", "C:\\foo\\bar\\baz"],
    ["C:\\", "C:\\foo\\bar\\baz", "C:\\foo\\bar"], ["C:\\", "C:\\", "C:\\foo"], ["C:\\", "C:\\foo\\bar", "C:\\"], ["C:\\", "C:\\", "c:\\"],
    ["C:\\", "C:\\foo", "C:\\foobar"], ["C:\\", "C:\\foobar", "C:\\foo"], ["C:\\", "C:\\FOO\\a", "c:\\foo\\B"], ["C:\\", "C:\\a\\b", "D:\\a\\b"],
    ["C:\\", "C:\\É\\a", "C:\\é\\b"], ["C:\\", "C:\\İ\\a", "C:\\i̇\\b"], ["C:\\", "C:\\K\\a", "C:\\k\\b"], ["C:\\", "C:\\ΑΣ\\a", "C:\\ας\\b"],
    ["C:\\", "C:\\ẞ\\a", "C:\\ß\\b"], ["C:\\", "C:\\ФАЙЛ\\a", "C:\\файл\\b"], ["C:\\", "C:\\😀\\x", "C:\\😀\\y"],
    ["C:\\", "\\\\server\\share\\a", "\\\\server\\share\\b"], ["C:\\", "\\\\server\\share\\a", "\\\\server\\other\\b"],
    ["C:\\", "\\\\server\\share", "\\\\SERVER\\SHARE\\x"], ["C:\\", "\\\\server\\share\\x", "\\\\server\\share"],
    ["C:\\", "\\\\server\\share\\x", "C:\\x"], ["C:\\", "C:\\x", "\\\\server\\share\\x"], ["C:\\", "\\\\.\\pipe\\a", "\\\\.\\pipe\\b"],
    ["C:\\work", "D:x", "D:y"], ["C:\\work", "D:x", "x"], ["C:\\work", "c:x", "C:y"], ["\\\\server\\share\\dir", "D:x", "x"],
    ["\\", "\\ab", "\\abc"], ["\\", "\\abc", "\\ab"], ["\\", "\\abcd", "\\ab"], ["\\", "\\é", "\\éa"], ["\\", "\\éa", "\\é"],
    ["\\", "\\ab", "\\AB\\c"], ["\\", "\\a", "\\b"], ["/home/user/project", "src", "D:lib"], ["\\work\\dir", "a/b", "..\\c"],
  ],
});

const stylePaths = [
  ...new Set([
    ...POSIX_FIXED, ...WIN32_FIXED, ...WIN32_ROOTS, ...POSIX_ROOTS, ...WIN32_CWDS, ...POSIX_CWDS,
    "C:x", "c:/", "z:\\", "Z:/x", "A:\\", "a:/", "@:\\", "[:/", "`:\\", "{:/", "0:\\", "C::\\", " C:\\", "\\\\", "\\\\x", "\\/x", "/\\x",
    ...win32Golden.paths.slice(WIN32_FIXED.length, WIN32_FIXED.length + 1500),
    ...posixGolden.paths.slice(POSIX_FIXED.length, POSIX_FIXED.length + 500),
  ]),
];

writeGolden("core", "path.json", {
  runtime: runtimeInfo(),
  posix: posixGolden,
  win32: win32Golden,
  windowsStyle: stylePaths.map((item): [string, boolean] => [item, isWindowsStylePath(item)]),
});

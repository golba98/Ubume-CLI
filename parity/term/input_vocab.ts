/**
 * Shared vocabulary of real terminal input sequences for the `input_*` parity scripts, plus the
 * handler mapping Ink's `useInput` applies to each parsed keypress.
 *
 * `mapInput` is a copy of `handleData` in `ink/build/hooks/use-input.js` (the hook cannot be
 * called outside React). `parity/term/input_parser.ts` checks the copy against a real Ink
 * render before it writes any golden.
 */
import { int, load, pick } from "../lib.ts";

const keypressModule = await load("node_modules/ink/build/parse-keypress.js");
// biome-ignore lint/suspicious/noExplicitAny: untyped reference module.
export const parseKeypress: (s: string) => any = keypressModule.default;
export const nonAlphanumericKeys: string[] = keypressModule.nonAlphanumericKeys;

/** The `(input, key)` pair Ink's `useInput` passes to a handler for one emitted string. */
export function mapInput(data: string): { input: string; key: Record<string, unknown> } {
  const keypress = parseKeypress(data);
  const key = {
    upArrow: keypress.name === "up",
    downArrow: keypress.name === "down",
    leftArrow: keypress.name === "left",
    rightArrow: keypress.name === "right",
    pageDown: keypress.name === "pagedown",
    pageUp: keypress.name === "pageup",
    home: keypress.name === "home",
    end: keypress.name === "end",
    return: keypress.name === "return",
    escape: keypress.name === "escape",
    ctrl: keypress.ctrl,
    shift: keypress.shift,
    tab: keypress.name === "tab",
    backspace: keypress.name === "backspace",
    delete: keypress.name === "delete",
    meta: keypress.meta,
    super: keypress.super ?? false,
    hyper: keypress.hyper ?? false,
    capsLock: keypress.capsLock ?? false,
    numLock: keypress.numLock ?? false,
    eventType: keypress.eventType,
  };
  let input: string;
  if (keypress.isKittyProtocol) {
    if (keypress.isPrintable) {
      input = keypress.text ?? keypress.name;
    } else if (keypress.ctrl && keypress.name.length === 1) {
      input = keypress.name;
    } else {
      input = "";
    }
  } else if (keypress.ctrl) {
    input = keypress.name ?? "";
  } else {
    input = keypress.sequence;
  }
  if (!keypress.isKittyProtocol && nonAlphanumericKeys.includes(keypress.name)) {
    input = "";
  }
  if (input.startsWith("\u001B")) {
    input = input.slice(1);
  }
  if (input.length === 1 && /[A-Z]/.test(input)) {
    key.shift = true;
  }
  return { input, key };
}

const KEY_FLAGS = [
  "upArrow",
  "downArrow",
  "leftArrow",
  "rightArrow",
  "pageDown",
  "pageUp",
  "home",
  "end",
  "return",
  "escape",
  "ctrl",
  "shift",
  "tab",
  "backspace",
  "delete",
  "meta",
  "super",
  "hyper",
  "capsLock",
  "numLock",
] as const;

/** Compact form of a handler call: input, the names of the true flags, and the event type. */
export function compactInput(data: string): [string, string, string | null] {
  const { input, key } = mapInput(data);
  for (const name of Object.keys(key)) {
    if (name !== "eventType" && !(KEY_FLAGS as readonly string[]).includes(name)) {
      throw new Error(`unexpected key field ${name}`);
    }
  }
  const flags = KEY_FLAGS.filter((name) => key[name] === true).join(" ");
  for (const name of KEY_FLAGS) {
    if (typeof key[name] !== "boolean") throw new Error(`non-boolean ${name} for ${JSON.stringify(data)}`);
  }
  return [input, flags, (key.eventType as string | undefined) ?? null];
}

const ESC = "\u001b";
const letters = "ABCDEFHPQRSZabcde";

/** Kitty CSI-u codepoints worth covering: specials, letters, function and media keys, edges. */
const kittyCodepoints = [
  0, 1, 3, 8, 9, 13, 26, 27, 31, 32, 48, 57, 65, 90, 97, 99, 105, 109, 112, 122, 126, 127, 128, 160, 196, 223, 233, 304,
  931, 960, 1046, 8364, 12354, 55295, 55296, 57343, 57344, 57358, 57359, 57360, 57363, 57376, 57398, 57399, 57414,
  57427, 57428, 57440, 57441, 57447, 57452, 57453, 57454, 57455, 65535, 65536, 128512, 1114111, 1114112, 4294967296,
  99999999999999999999,
];

function kittyKey(random: () => number): string {
  const cp = random() < 0.15 ? int(random, 0, 0x10ffff) : pick(random, kittyCodepoints);
  const cpText = typeof cp === "number" && cp > 1e15 ? "99999999999999999999" : String(cp);
  const shape = random();
  if (shape < 0.2) return `${ESC}[${cpText}u`;
  const mods = random() < 0.8 ? int(random, 1, 16) : pick(random, [0, 129, 255, 256, 4294967297, 999999999999]);
  let text = `${ESC}[${cpText};${mods}`;
  if (random() < 0.4) text += `:${pick(random, [1, 2, 3, 0, 4, 33])}`;
  if (random() < 0.25) {
    const parts = Array.from({ length: int(random, 1, 3) }, () =>
      pick(random, ["97", "65", "233", "128512", "", "1114112", "55296", "0", "32"]),
    );
    text += `;${parts.join(":")}`;
  }
  return `${text}u`;
}

function legacyKey(random: () => number): string {
  const shape = random();
  if (shape < 0.25) return `${ESC}[${pick(random, ["A", "B", "C", "D", "E", "F", "H", "P", "Q", "R", "S", "Z"])}`;
  if (shape < 0.4) return `${ESC}O${pick(random, ["A", "B", "C", "D", "E", "F", "H", "P", "Q", "R", "S", "a", "b", "c", "d", "e"])}`;
  if (shape < 0.6) {
    const n = pick(random, [1, 2, 3, 4, 5, 6, 7, 8, 11, 12, 13, 14, 15, 17, 18, 19, 20, 21, 23, 24, 25, 29, 200, 201]);
    const mod = random() < 0.5 ? `;${int(random, 1, 16)}` : "";
    return `${ESC}[${n}${mod}${pick(random, ["~", "~", "^", "$"])}`;
  }
  if (shape < 0.75) return `${ESC}[1;${int(random, 1, 16)}${pick(random, letters.split(""))}`;
  if (shape < 0.85) {
    const n = pick(random, [1, 2, 3, 5, 6, 11, 15, 24, 7, 9]);
    return `${ESC}[${n};${int(random, 1, 9)}:${int(random, 1, 3)}${pick(random, ["A", "B", "C", "D", "H", "F", "P", "~", "~"])}`;
  }
  if (shape < 0.9) return `${ESC}[[${pick(random, ["A", "B", "C", "D", "E", "5~", "6~"])}`;
  return `${ESC}[${pick(random, ["a", "b", "c", "d", "e", "2$", "3$", "5$", "6$", "7$", "8$", "2^", "3^", "5^", "6^", "7^", "8^"])}`;
}

const pasteBodies = [
  "",
  "hello",
  "line one\nline two\r\nthree",
  "tab\there",
  "emoji 😀 中文 é",
  `with ${ESC}[A escape inside`,
  `${ESC}`,
  "\u007f\u007f",
  "x".repeat(300),
  `${ESC}[200~nested`,
  "trailing\r",
];

const replies = [
  `${ESC}[12;40R`,
  `${ESC}[1;1R`,
  `${ESC}[?62;4c`,
  `${ESC}[?1;2c`,
  `${ESC}[?64;1;2;4;6;17;18;21;22c`,
  `${ESC}[?1u`,
  `${ESC}[?31u`,
  `${ESC}[?0u`,
  `${ESC}P>|kitty(0.35.2)${ESC}\\`,
  `${ESC}P>|WezTerm 20240203${ESC}\\`,
  `${ESC}_Gi=314159;OK${ESC}\\`,
  `${ESC}_Gi=314159;ENOTSUPPORTED:x${ESC}\\`,
  `${ESC}_Gi=999;OK${ESC}\\`,
  `${ESC}]11;rgb:ffff/ffff/ffff${ESC}\\`,
  `${ESC}]11;rgb:1e1e/1e1e/2e2e\u0007`,
  `${ESC}[6;24;12t`,
  `${ESC}[6;2~`,
  `${ESC}]1337;ReportCellSize=20;9;2\u0007`,
  `${ESC}]1337;Capabilities=FSM${ESC}\\`,
];

const textPieces = [
  "a",
  "Z",
  "q",
  "7",
  " ",
  "hello world",
  "é",
  "中",
  "😀",
  "👩‍💻",
  "é",
  "​",
  "~",
  "[",
  "O",
  "\r",
  "\n",
  "\t",
  "\r\n",
  "\u007f",
  "\u007f\u007f\u007f",
  "\b",
  "\b\b",
  "\u0000",
  "\u0003",
  "\u0001",
  "\u001a",
  "\u001c",
  "\u001f",
  "abc\u007fdef",
];

/** One real-world sequence as a JS string, or raw bytes for input that is not valid UTF-8. */
export function vocabItem(random: () => number): string | number[] {
  const r = random();
  if (r < 0.14) return legacyKey(random);
  if (r < 0.28) return kittyKey(random);
  if (r < 0.38) return pick(random, textPieces);
  if (r < 0.45) {
    const next = pick(random, ["a", "Z", "0", "x", ".", "é", "😀", "\r", "\u007f", "\b", " ", ESC, "[", "O", "\u0001", "\t"]);
    return `${ESC}${next}`;
  }
  if (r < 0.5) return `${ESC}[200~${pick(random, pasteBodies)}${ESC}[201~`;
  if (r < 0.53) return random() < 0.5 ? `${ESC}[200~` : `${ESC}[201~`;
  if (r < 0.6) {
    const b = int(random, 0, 70);
    return `${ESC}[<${b};${int(random, 1, 300)};${int(random, 1, 120)}${pick(random, ["M", "m"])}`;
  }
  if (r < 0.63) {
    // Legacy X10 mouse report: three raw bytes, which are not UTF-8 past column 95.
    return [27, 91, 77, int(random, 32, 255), int(random, 32, 255), int(random, 32, 255)];
  }
  if (r < 0.66) return pick(random, [`${ESC}[I`, `${ESC}[O`]);
  if (r < 0.74) return pick(random, replies);
  if (r < 0.79) return pick(random, [ESC, `${ESC}${ESC}`, `${ESC}[`, `${ESC}O`, `${ESC}${ESC}[`, `${ESC}[1;5`, `${ESC}[?`, `${ESC}P`, `${ESC}]`, `${ESC}_`]);
  if (r < 0.84) {
    // Invalid or truncated UTF-8.
    return pick(random, [[0xff], [0xc0], [0x80], [0xe2, 0x82], [0xf0, 0x9f, 0x98], [0xed, 0xa0, 0x80], [0xf5, 0x80], [0xc3], [0xe0, 0x80, 0x80], [0xf8, 0x41]]);
  }
  if (r < 0.9) return `${ESC}${ESC}${legacyKey(random).slice(1)}`;
  if (r < 0.95) {
    const len = int(random, 1, 8);
    const alphabet = `${ESC}[;0123456789~uABCDO<Mm:?\u007f\r`;
    return Array.from({ length: len }, () => alphabet[int(random, 0, alphabet.length - 1)]).join("");
  }
  return `${ESC}[${pick(random, ["2", "1;2", "1;5", "0", "999"])}${pick(random, ["~", "A", "u", "Z", "c", "R", "t", "q", "@", "`"])}`;
}

export function toBytes(item: string | number[]): number[] {
  return typeof item === "string" ? [...Buffer.from(item, "utf8")] : item;
}

export { ESC };

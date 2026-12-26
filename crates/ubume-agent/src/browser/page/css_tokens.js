// Follows Playwright's CSS tokenizer (CC0, by way of
// https://github.com/microsoft/playwright). It loops rather than matching whole strings with a
// pattern: a `content` value can be tens of millions of characters long.

const isDigit = (c) => c >= "0" && c <= "9";
const isNameStart = (c) => c >= "a" && c <= "z" || c >= "A" && c <= "Z" || c === "_" || c >= "\x80";
const isName = (c) => isNameStart(c) || isDigit(c) || c === "-";

// A token is `{ type, value }`. Punctuation has itself as type.
function tokenizeCSS(source) {
  const text = source.replace(/\r\n|[\r\f]/g, "\n").replace(/\0/g, "\ufffd");
  const tokens = [];
  let at = 0;
  const take = (pattern) => {
    pattern.lastIndex = at;
    const match = pattern.exec(text);
    if (match)
      at = pattern.lastIndex;
    return match?.[0];
  };
  const isEscape = (i) => text[i] === "\\" && text[i + 1] !== "\n";
  const startsIdent = (i) => text[i] === "-"
    ? isNameStart(text.charAt(i + 1)) || text[i + 1] === "-" || isEscape(i + 1)
    : isNameStart(text.charAt(i)) || isEscape(i);
  // What a backslash stands for, read from the character after it.
  const escape = () => {
    const hex = take(/[0-9a-fA-F]{1,6}/y);
    if (hex) {
      take(/[ \t\n]/y);
      const code = parseInt(hex, 16);
      return String.fromCodePoint(code > 0x10ffff ? 0xfffd : code);
    }
    return at < text.length ? text[at++] : "\ufffd";
  };
  const name = () => {
    let result = "";
    for (;;) {
      if (isName(text.charAt(at))) {
        result += text[at++];
      } else if (isEscape(at)) {
        at++;
        result += escape();
      } else {
        return result;
      }
    }
  };
  const string = (quote) => {
    const parts = [];
    for (;;) {
      parts.push(take(/[^"'\\\n]+/y) || "");
      const c = text.charAt(at);
      // A line break ends an unclosed string, which CSS rejects. The end of input does not.
      if (c === "\n")
        return { type: "badstring" };
      at++;
      if (c === quote || !c)
        return { type: "string", value: parts.join("") };
      if (c !== "\\")
        parts.push(c);
      else if (text[at] === "\n")
        at++;
      else if (at < text.length)
        parts.push(escape());
    }
  };
  const identLike = () => {
    const value = name();
    if (text[at] !== "(")
      return { type: "ident", value };
    at++;
    if (value.toLowerCase() !== "url" || /^[ \t\n]*["']/.test(text.slice(at, at + 64)))
      return { type: "function", value };
    // An unquoted url(...) is refused wherever it turns up; only its end matters.
    while (at < text.length && text[at] !== ")")
      at += text[at] === "\\" ? 2 : 1;
    at++;
    return { type: "url" };
  };

  const token = () => {
    const c = text[at];
    if (take(/[ \t\n]+/y))
      return { type: "ws" };
    if (c === '"' || c === "'") {
      at++;
      return string(c);
    }
    const number = take(/[+-]?(?:\d*\.)?\d+(?:[eE][+-]?\d+)?/y);
    if (number) {
      if (startsIdent(at))
        return { type: "dimension", repr: number, value: name() };
      if (take(/%/y))
        return { type: "percentage" };
      return { type: "number", repr: number, value: Number(number) };
    }
    if (take(/<!--|-->/y))
      return { type: "cdo" };
    if (startsIdent(at))
      return identLike();
    if (c === "#" && (isName(text.charAt(at + 1)) || isEscape(at + 1))) {
      const id = startsIdent(++at);
      return { type: "hash", id, value: name() };
    }
    if (c === "@" && startsIdent(at + 1)) {
      at++;
      return { type: "at", value: name() };
    }
    const match = take(/[$*^|~]=|\|\|/y);
    if (match)
      return { type: match };
    at++;
    return ":,;[](){}".includes(c) ? { type: c } : { type: "delim", value: c };
  };

  while (at < text.length) {
    if (text.startsWith("/*", at)) {
      const end = text.indexOf("*/", at + 2);
      at = end === -1 ? text.length : end + 2;
    } else {
      tokens.push(token());
    }
  }
  return tokens;
}

function cssEscapeText(value, plain, other) {
  let result = "";
  for (let i = 0; i < value.length; i++) {
    const code = value.charCodeAt(i);
    if (!code)
      throw new Error("Invalid character: the input contains U+0000.");
    result += plain(code, i) ? value[i] : other(code, value[i]);
  }
  return result;
}

const isPlainName = (code) => code >= 128 || code === 45 || isName(String.fromCharCode(code));
const hexEscape = (code) => "\\" + code.toString(16) + " ";
const escapeIdent = (value) => cssEscapeText(value,
  (code, i) => isPlainName(code) && !(isDigit(value[i]) && (i === 0 || i === 1 && value[0] === "-")),
  (code, char) => code < 32 || code === 127 || isDigit(char) ? hexEscape(code) : "\\" + char);

// The text a token stands for. Playwright hands the browser CSS rebuilt from its tokens, not
// the text as written: a comment or an escape cannot change what the rebuilt text means.
function cssSource(token) {
  switch (token.type) {
    case "ws": return " ";
    case "ident": return escapeIdent(token.value);
    case "function": return escapeIdent(token.value) + "(";
    case "hash": return "#" + (token.id ? escapeIdent(token.value) : cssEscapeText(token.value, isPlainName, hexEscape));
    case "string": return '"' + cssEscapeText(token.value, (code) => code > 31 && code !== 127 && code !== 34 && code !== 92,
      (code, char) => code === 34 || code === 92 ? "\\" + char : hexEscape(code)) + '"';
    case "number": return token.repr;
    case "dimension": return token.repr + escapeIdent(token.value).replace(/^[eE](?=-|\d)/, "\\65 ");
    case "delim": return token.value === "\\" ? "\\\n" : token.value;
    default: return token.type;
  }
}

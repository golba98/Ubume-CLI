/**
 * Goldens for secret redaction (`src/headless/redact.ts`).
 *
 * - `texts`: generated text holding every secret shape the reference knows (values of
 *   secret-named environment variables, extra secrets, URL credentials, secret query
 *   parameters) at every position, mixed with terminal escapes, line breaks, unicode spaces
 *   and wide characters, each with the environment and extra secrets it was redacted with.
 * - `values`: JSON values with secret-looking field names at any depth.
 * - `providers`: `providerSecrets` over generated provider configurations.
 *
 * Every secret-named variable of this process is removed first, and each case's variables are
 * set in name order (Bun lists new variables in the order they are set), so the reference
 * sees exactly the environment the golden records, in the order the Rust side iterates it.
 */
import { int, load, pick, rng, writeGolden } from "../lib.ts";

const { redact, providerSecrets } = await load("src/headless/redact.ts");

const SECRET_ENV_NAME = /(?:KEY|TOKEN|PASSWORD|SECRET|CREDENTIAL)/i;
for (const name of Object.keys(process.env)) {
  if (SECRET_ENV_NAME.test(name)) delete process.env[name];
}

const random = rng(0x7ed_ac7);

const envNames = [
  "UBUME_TEST_API_KEY",
  "OPENAI_API_KEY",
  "GITHUB_TOKEN",
  "db_password",
  "My_Secret",
  "AWS_CREDENTIALS",
  "MONKEY_BUSINESS",
  "TOKENIZER_PATH",
  "credential_helper",
  "SeCrEt",
  "KEY_KELVIN",
  "ſECRET_LONG_S",
  "PLAIN_VALUE",
  "HOME_DIR_X",
  "PATHLIKE",
];
const secretValues = [
  "abc",
  "abcd",
  "sk-live-value",
  "sk-live-value-longer",
  "value",
  "😀",
  "😀😀",
  "é1",
  "éé1",
  "ab😀",
  "p@ss:word/x",
  "a.b*c+d?",
  "$1$&",
  "[redacted]",
  "redacted",
  "  spaced  ",
  "tab\there",
  "line\r\nbreak",
  "\u001b[31mred",
  "宽字符宽",
  "token=abc",
  "x".repeat(64),
  "",
  "    ",
];
const words = [
  "key",
  "and",
  "the",
  "value",
  " ",
  "  ",
  "\n",
  "\r\n",
  "\r",
  "\t",
  " ",
  " ",
  "﻿",
  "　",
  "\u0085",
  "é",
  "é",
  "😀",
  "宽",
  "\u001b[32m",
  "\u001b[0m",
  "\u001b]0;title\u0007",
  "\u001bM",
  "\u009b",
  "\u0000",
  "\u007f",
  "/",
  "@",
  ":",
  "?",
  "&",
  "=",
  "http://",
  "HTTPS://",
  "ftp://",
  "https://user:pw@host/x",
  "http://u:p@host",
  "http://a:b:c@d@e/",
  "http://no-credentials.example/",
  "http://user@host",
  "https://u:p @x",
  "https://u:p﻿@x",
  "?api_key=1",
  "&API-KEY=zz",
  "?apikey=v&other=2",
  "&token=t0k",
  "?Token=",
  "&secret=s e",
  "?password=p&q=1",
  "?passwd=no",
  "&access_token=x",
];

function text(secrets: string[]): string {
  const parts: string[] = [];
  const count = int(random, 0, 14);
  for (let index = 0; index < count; index += 1) {
    parts.push(random() < 0.3 && secrets.length ? pick(random, secrets) : pick(random, words));
  }
  return parts.join(random() < 0.5 ? "" : pick(random, [" ", "", "/", "\n"]));
}

interface TextCase {
  env: [string, string][];
  extra: string[];
  text: string;
  output: string;
}

function withEnv<T>(env: [string, string][], run: () => T): T {
  for (const [name, value] of env) process.env[name] = value;
  try {
    return run();
  } finally {
    for (const [name] of env) delete process.env[name];
  }
}

const texts: TextCase[] = [];
const handWritten: [string, [string, string][], string[]][] = [
  ["key sk-live-value and abc", [["UBUME_TEST_API_KEY", "sk-live-value"], ["UBUME_TEST_TOKEN", "abc"]], []],
  ["\u001b[31mhttp://u:p@host/x?api_key=1&other=2\u001b[0m", [], []],
  ["", [], ["secret-one"]],
  ["secret-one secret-one-two", [], ["secret-one", "secret-one-two"]],
  ["secret-one secret-one-two", [], ["secret-one-two", "secret-one"]],
  ["abcdef", [], ["abcd", "cdef"]],
  ["abcdef", [], ["cdef", "abcd"]],
  ["a [redacted] b", [], ["[redacted]"]],
  ["redacted", [], ["redacted", "[redacted]"]],
  ["😀😀 and 😀", [], ["😀😀", "😀"]],
  ["HTTP://A:B@C and hTtPs://x:y@z", [], []],
  ["?API_KEY=1&Secret=2&PASSWORD=3&token=4", [], []],
  ["http://ſ:x@y", [], []],
];
for (const [input, env, extra] of handWritten) {
  const sorted = [...env].sort(([left], [right]) => (left < right ? -1 : left > right ? 1 : 0));
  texts.push({ env: sorted, extra, text: input, output: withEnv(sorted, () => redact(input, extra)) });
}
for (let index = 0; index < 4000; index += 1) {
  const names = [...new Set(Array.from({ length: int(random, 0, 4) }, () => pick(random, envNames)))].sort();
  const env = names.map((name): [string, string] => [name, pick(random, secretValues)]);
  const extra = Array.from({ length: int(random, 0, 3) }, () => pick(random, secretValues));
  const secrets = [...env.map(([, value]) => value), ...extra];
  const input = text(secrets);
  texts.push({ env, extra, text: input, output: withEnv(env, () => redact(input, extra)) });
}
// Appended after the seeded corpus so that earlier cases keep their place: the hardened shapes.
const hardenedTexts: [string, [string, string][], string[]][] = [
  ["prefix-only and prefix-only-longer-suffix", [], ["prefix-only", "prefix-only-longer-suffix"]],
  ["prefix-only and prefix-only-longer-suffix", [], ["prefix-only-longer-suffix", "prefix-only"]],
  ["abcdefgh", [["A_TOKEN", "abcd"], ["B_TOKEN", "abcdefgh"]], []],
  ["abcdefgh", [["A_TOKEN", "abcdefgh"], ["B_TOKEN", "abcd"]], ["abcd"]],
  ["😀😀x 😀", [], ["😀", "😀😀x"]],
  ["Authorization: Bearer abcdef123456\n-----BEGIN PRIVATE KEY-----\nSECRET\n-----END PRIVATE KEY-----", [], []],
  ["-----BEGIN RSA PRIVATE KEY-----\nabc", [], []],
  ["-----BEGIN OPENSSH PRIVATE KEY-----\na\r\nb\n-----END OPENSSH PRIVATE KEY----- and -----BEGIN EC PRIVATE KEY-----x-----END EC PRIVATE KEY-----", [], []],
  ["-----begin private key-----x-----end private key-----", [], []],
  ["basic   dXNlcjpwYXNz and TOKEN abc and token abcdef and Bearerabcdefgh and xBearer abcdefgh", [], []],
  ["Bearer\u00a0abcdefgh Bearer\u2003abcdefgh Bearer\u0085abcdefgh BEARER a.b~c+d/e=f-g", [], []],
  ["token sk-ant-abcdefghijklmnop sk-proj-abcdefghijkl sk-live-abcdefghijkl sk-test-abcdefghijkl sk-abcdefghijkl sk-short", [], []],
  ["ghp_0123456789abcdefABCD gho_0123456789abcdefABCD ghx_0123456789abcdefABCD ghp_short", [], []],
  ["github_pat_0123456789abcdefghijk AIzaSyA0123456789abcdefghij AKIAABCDEFGHIJKLMNOP ASIAABCDEFGHIJKLMNOP AKIAabcdefghijklmnop", [], []],
  ["xoxb-0123456789-abc xoxa-0123456789 xoxz-0123456789 -sk-abcdefghijklmnop_ sk-abcdefghijklmnop-", [], []],
  ["éghp_0123456789abcdefABCD ghp_0123456789abcdefABCDé 日sk-abcdefghijklmnop", [], []],
  ["postgres://u:p@host/db https://token@github.com/a/b ssh://git@github.com/a/b GIT+SSH://git@github.com/a/b ssh://deploy@host/a git://git@host/a ssh://gitx@host/a", [], []],
  ["ftp://a@b mailto://x@y http://u:p@h:80/x HTTPS://A@B 1http://a@b h+t-t.p://a@b", [], []],
  ["https://a b@c ssh://git @host://x@y http://@x http://a@", [], []],
  ["https://h/p?key=1&sig=2&Signature=3&access_token=4&refresh_token=5&auth=6&x-amz-credential=7&x-amz-signature=8&keep=9#frag", [], []],
  ["?token=abc#frag ?auth=x&AUTH=y ?authx=z ?api-key=q&API_KEY=w", [], []],
  ["http://ſ:x@y ssh://\u212a@h", [], []],
];
for (const [input, env, extra] of hardenedTexts) {
  const sorted = [...env].sort(([left], [right]) => (left < right ? -1 : left > right ? 1 : 0));
  texts.push({ env: sorted, extra, text: input, output: withEnv(sorted, () => redact(input, extra)) });
}

// ─── Values ───────────────────────────────────────────────────────────────────

const fieldNames = [
  "apiKey",
  "api_key",
  "API-KEY",
  "apikey",
  "authorization",
  "Authorization",
  "cookie",
  "set-cookie",
  "password",
  "passwordHint",
  "secret",
  "clientSecret",
  "credential",
  "credentials",
  "accessToken",
  "refresh_token",
  "auth-token",
  "authToken",
  "token",
  "Token",
  "tokens",
  "tokenCount",
  "Key",
  "name",
  "url",
  "1",
  "10",
  "2",
  "-1",
  "01",
  "",
];

function value(depth: number, secrets: string[]): unknown {
  const roll = random();
  if (depth > 3 || roll < 0.35) {
    return pick(random, [
      () => text(secrets),
      () => int(random, -5, 5) / 2,
      () => random() < 0.5,
      () => null,
      () => pick(random, secrets.length ? secrets : ["x"]),
    ])();
  }
  if (roll < 0.6) return Array.from({ length: int(random, 0, 4) }, () => value(depth + 1, secrets));
  const object: Record<string, unknown> = {};
  for (let index = int(random, 0, 5); index > 0; index -= 1) {
    object[pick(random, fieldNames)] = value(depth + 1, secrets);
  }
  return object;
}

const values: { env: [string, string][]; extra: string[]; value: string; output: string }[] = [];
const handValues: unknown[] = [
  { nested: [{ authorization: "Bearer abc", refresh_token: "r", token: "t", name: "kept" }], tokens: 5 },
  42,
  null,
  true,
  "plain",
  [],
  {},
  { "2": "b", "1": "a", z: "c" },
  { apiKey: { deep: "kept?" }, list: [{ password: [1, 2] }] },
];
for (const item of handValues) {
  values.push({ env: [], extra: [], value: JSON.stringify(item), output: JSON.stringify(redact(item)) });
}
for (let index = 0; index < 1500; index += 1) {
  const names = [...new Set(Array.from({ length: int(random, 0, 3) }, () => pick(random, envNames)))].sort();
  const env = names.map((name): [string, string] => [name, pick(random, secretValues)]);
  const extra = Array.from({ length: int(random, 0, 2) }, () => pick(random, secretValues));
  const item = value(0, [...env.map(([, val]) => val), ...extra]);
  values.push({
    env,
    extra,
    value: JSON.stringify(item),
    output: JSON.stringify(withEnv(env, () => redact(item, extra))),
  });
}

for (const item of [
  { "set-cookie": "a", bearerToken: "b", id_token: "c", idToken: "d", private_key: "e", privateKey: "f", "client-secret": "g", clientSecret: "h", kept: "i" },
  { cookies: 1, tokenId: "x", ids: "y", bearer: "z", "private-keys": "w", privatekey: "v" },
  { list: [{ "Set-Cookie": "x" }, "Bearer abcdef123456", "ghp_0123456789abcdefABCD"] },
]) {
  values.push({ env: [], extra: [], value: JSON.stringify(item), output: JSON.stringify(redact(item)) });
}

// ─── Provider secrets ─────────────────────────────────────────────────────────

const providerIds = ["openai", "anthropic", "google", "mistral", "local", "codexa-native"];
const keys = [undefined, "", "k", "local-key", "lm-private", "unsloth-private", "😀"];
const providers: { config: string; secrets: string[] }[] = [];
const handConfigs: unknown[] = [
  { providers: { local: { apiKey: "local-key" }, mistral: {}, anthropic: { apiKey: "" } } },
  {},
  { providers: { local: { backends: { "lm-studio": { apiKey: "lm-private" }, unsloth: { apiKey: "unsloth-private" } } } } },
];
for (const config of handConfigs) {
  providers.push({ config: JSON.stringify(config), secrets: providerSecrets(config) });
}
for (let index = 0; index < 400; index += 1) {
  const config: Record<string, unknown> = {};
  if (random() < 0.9) {
    const entries: Record<string, unknown> = {};
    for (const id of providerIds) {
      if (random() < 0.5) continue;
      const provider: Record<string, unknown> = {};
      const apiKey = pick(random, keys);
      if (apiKey !== undefined) provider.apiKey = apiKey;
      if (random() < 0.4) {
        const backends: Record<string, unknown> = {};
        for (const backend of random() < 0.5 ? ["lm-studio", "unsloth"] : ["unsloth", "lm-studio"]) {
          if (random() < 0.3) continue;
          const key = pick(random, keys);
          backends[backend] = key === undefined ? {} : { apiKey: key };
        }
        provider.backends = backends;
      }
      entries[id] = provider;
    }
    config.providers = entries;
  }
  providers.push({ config: JSON.stringify(config), secrets: providerSecrets(config) });
}

const hardenedConfigs: unknown[] = [
  {
    providers: { local: { apiKey: "local-key" } },
    legacyProviderData: {
      oldGoogle: { apiKey: "legacy-secret-123" },
      list: [{ token: "abcd" }, { token: "abc" }],
      name: "visible-name",
      nested: { deeper: { password: ["pw-one", "pw-two", 5, null, ["pw-three"]] } },
      "2": { secret: "numeric-first" },
      "1": { secret: "numeric-zero" },
      cookie: "cookie-value",
      "set-cookie": ["a-cookie", "b-cookie"],
    },
  },
  { providers: { local: { apiKey: "same-key" } }, legacyProviderData: { a: { apiKey: "same-key" } } },
  { legacyProviderData: {} },
  { legacyProviderData: { token: "" , apiKey: "😀😀", other: { apiKey: "😀" } } },
];
for (const config of hardenedConfigs) {
  providers.push({ config: JSON.stringify(config), secrets: providerSecrets(config) });
}

writeGolden("core", "headless_base_redact.json", { texts, values, providers });

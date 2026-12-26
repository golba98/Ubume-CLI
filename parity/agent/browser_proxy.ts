/**
 * Records what the reference's browser proxy answers to raw bytes, and what reaches the server
 * behind it. It runs under Node, as in production: the proxy's limits are those of Node's HTTP
 * parser. `crates/ubume-agent/tests/browser_proxy.rs` sends the same bytes to the port.
 *
 * In the recorded bytes (latin1 text) `{P}` is the proxy's port, `{U}` the port of the server,
 * `{C}` a port nothing listens on, `{AUTH}` the right credentials, `{WRONG}` wrong ones of the
 * same length and `{SHORT}` wrong ones of another length.
 */
import { spawnSync } from "node:child_process";
import { oracle, writeGolden } from "../lib.ts";

type Upstream = {
  /** What the server writes, once it has read `after`. */
  respond?: string;
  after?: string;
  end?: boolean;
  /** Writes each piece it reads back, after `echo:`. */
  echo?: boolean;
};
type Case = {
  name: string;
  /** Which addresses the predicate admits. */
  allow?: "any" | "none" | "loopback";
  /** Written to the proxy one after another, a moment apart. */
  send: string[];
  upstream?: Upstream;
  /** The client closes its sending side after the last piece. */
  halfClose?: boolean;
};

const authed = "Proxy-Authorization: Basic {AUTH}\r\n";
const host = "Host: 127.0.0.1:{U}\r\n";
const get = (target: string, headers = host + authed) => `GET ${target} HTTP/1.1\r\n${headers}\r\n`;
const base = "http://127.0.0.1:{U}";
const reply = (head: string, body = "") => `HTTP/1.1 ${head}\r\n\r\n${body}`;
const ok = reply("200 OK\r\nContent-Length: 2", "ok");
const served: Upstream = { respond: ok };

const cases: Case[] = [];
const add = (name: string, send: string | string[], extra: Partial<Case> = {}) =>
  cases.push({ name, send: typeof send === "string" ? [send] : send, ...extra });
const serve = (name: string, send: string | string[], extra: Partial<Case> = {}) =>
  add(name, send, { upstream: served, ...extra });

// Credentials, checked before anything else.
const connect = (target: string, headers = authed) => `CONNECT ${target} HTTP/1.1\r\nHost: ${target}\r\n${headers}\r\n`;
const upgrade = (target: string, headers = authed, more = "") =>
  `GET ${target} HTTP/1.1\r\nHost: 127.0.0.1:{U}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n${headers}${more}\r\n`;
for (const [kind, request] of [
  ["request", (h: string) => get(`${base}/`, host + h)],
  ["tunnel", (h: string) => connect("127.0.0.1:{U}", h)],
  ["upgrade", (h: string) => upgrade(`${base}/`, h)],
] as const) {
  serve(`${kind} without credentials`, request(""));
  serve(`${kind} with a wrong password of the same length`, request("Proxy-Authorization: Basic {WRONG}\r\n"));
  serve(`${kind} with a wrong password of another length`, request("Proxy-Authorization: Basic {SHORT}\r\n"));
  serve(`${kind} with another scheme`, request("Proxy-Authorization: Bearer {AUTH}\r\n"));
  serve(`${kind} with a lower case scheme`, request("Proxy-Authorization: basic {AUTH}\r\n"));
  serve(`${kind} with two credential headers, the wrong one first`, request("Proxy-Authorization: Basic {WRONG}\r\n" + authed));
}
serve("spaces around the token are trimmed", get(`${base}/`, `${host}Proxy-Authorization: Basic    {AUTH}   \r\n`));
serve("two credential headers, the right one first", get(`${base}/`, `${host}${authed}Proxy-Authorization: Basic {WRONG}\r\n`));
serve("credentials are checked before the address", get("/relative", host));

// Addresses.
const targets: [string, string, Case["allow"]?][] = [
  ["a relative target", "/relative"],
  ["a star target", "*"],
  ["a port above the range", "http://127.0.0.1:65536/"],
  ["an empty host", "http:///"],
  ["port zero", "http://127.0.0.1:0/"],
  ["another protocol", "https://127.0.0.1:{U}/"],
  ["a socket address in a plain request", "ws://127.0.0.1:{U}/"],
  ["a host read as a scheme", "localhost:{U}"],
  ["a user in the address", "http://user@127.0.0.1:{U}/"],
  ["a password in the address", "http://:secret@127.0.0.1:{U}/"],
  ["an address the predicate refuses", `${base}/`, "none"],
  ["a private address", "http://10.0.0.1/"],
  ["another private address", "http://172.31.255.254:8080/"],
  ["a home network address", "http://192.168.1.1/"],
  ["a shared address", "http://100.64.0.1/"],
  ["the metadata address", "http://169.254.169.254/latest/meta-data/"],
  ["the unspecified address", "http://0.0.0.0:{U}/"],
  ["the unspecified IPv6 address", "http://[::]:{U}/"],
  ["a unique local address", "http://[fd00:ec2::254]/"],
  ["a link local address", "http://[fe80::1]/"],
  ["a mapped private address", "http://[::ffff:10.0.0.1]/"],
  ["a mapped metadata address", "http://[::ffff:a9fe:a9fe]/"],
  ["a private address written as a number", "http://167772161/"],
  ["the proxy's own port", "http://127.0.0.1:{P}/"],
  ["the proxy's own port by name", "http://localhost:{P}/"],
  ["the proxy's own port over IPv6", "http://[::1]:{P}/"],
  ["the proxy's own port, mapped", "http://[::ffff:127.0.0.1]:{P}/"],
];
for (const [name, target, allow] of targets) serve(name, get(target), { allow });
for (const target of [
  "http://2130706433:{U}/a",
  "http://0x7f.0.0.1:{U}/a",
  "http://127.1:{U}/a",
  "HTTP://127.0.0.1:{U}/a",
  `${base}/a/../b/./c`,
  `${base}/a%2e%2e/b%20c?q=%zz&r=a+b`,
  `${base}/path?`,
  `${base}/path?#frag`,
  `${base}/a#frag`,
  `${base}\\windows\\path`,
  `http://127.0.0.1:{U}`,
  `${base}/"quoted"<angle>{brace}|pipe^\`tick`,
  `http://@127.0.0.1:{U}/`,
  `http://:@127.0.0.1:{U}/`,
]) serve(`the address is rewritten: ${target}`, get(target), { allow: "loopback" });

// What is sent on.
serve(
  "headers are lower cased, merged and stripped",
  get(`${base}/x`, `HOST: elsewhere.invalid\r\n${authed}Proxy-Connection: keep-alive\r\nX-One: 1\r\nx-one: 2\r\nCookie: a=1\r\nCOOKIE: b=2\r\nUser-Agent: first\r\nUser-Agent: second\r\nContent-Type: a/b\r\nContent-Type: c/d\r\nSet-Cookie: s=1\r\nSet-Cookie: t=2\r\nProxy-Other: kept\r\nX-Empty:\r\nX-Tabbed:\t a\tb \t\r\nX-High: caf\u00e9\r\n`),
);
serve("a kept connection header is sent on", get(`${base}/`, `${host}${authed}Connection: keep-alive\r\n`));
serve("a close header is obeyed", get(`${base}/`, `${host}${authed}Connection: close\r\n`));
serve("no host header", get(`${base}/`, authed));
serve("two host headers", get(`${base}/`, `${host}Host: other.invalid\r\n${authed}`));
const post = (headers: string, body: string, method = "POST") => `${method} ${base}/p HTTP/1.1\r\n${host}${authed}${headers}\r\n${body}`;
serve("a body with a length", post("Content-Length: 5\r\n", "hello"), { upstream: { respond: ok, after: "hello" } });
serve("a body in pieces", [post("Content-Length: 10\r\n", "hello"), "world"], { upstream: { respond: ok, after: "world" } });
serve("a chunked body", post("Transfer-Encoding: chunked\r\n", "5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n"), { upstream: { respond: ok, after: "0\r\n\r\n" } });
serve("a chunked body in capitals", post("Transfer-Encoding: CHUNKED\r\n", "A\r\n0123456789\r\n0\r\n\r\n"), { upstream: { respond: ok, after: "0\r\n\r\n" } });
serve("a chunked body with trailers", post("Transfer-Encoding: chunked\r\n", "1\r\na\r\n0\r\nX-Trailer: 1\r\n\r\n"), { upstream: { respond: ok, after: "0\r\n\r\n" } });
serve("a post without a body", post("", ""));
serve("a delete without a body", post("", "", "DELETE"));
serve("an empty body", post("Content-Length: 0\r\n", ""));
serve("an options request", post("", "", "OPTIONS"));
serve("a head request", post("", "", "HEAD"), { upstream: { respond: reply("200 OK\r\nContent-Length: 42") } });
serve("a continue is answered", [post("Content-Length: 3\r\nExpect: 100-continue\r\n", ""), "abc"], { upstream: { respond: ok, after: "abc" } });
serve("an unknown expectation", post("Content-Length: 0\r\nExpect: 200-maybe\r\n", ""));

// What comes back.
const response = (name: string, respond: string, extra: Upstream = {}) =>
  add(`response: ${name}`, get(`${base}/r`), { upstream: { respond, ...extra } });
response("a length", reply("200 Fine then\r\nContent-Length: 5\r\nX-A: 1\r\nX-A: 2\r\nSet-Cookie: a=1\r\nSet-Cookie: b=2\r\nContent-Type: text/plain\r\nDate: Mon, 01 Jan 2001 00:00:00 GMT", "hello"));
response("chunked", reply("200 OK\r\nTransfer-Encoding: chunked", "2\r\nhi\r\n0\r\n\r\n"));
response("until the server closes", reply("200 OK", "all of it"), { end: true });
response("a closing connection", reply("200 OK\r\nConnection: close\r\nContent-Length: 2", "ok"), { end: true });
response("a kept connection", reply("200 OK\r\nConnection: keep-alive\r\nContent-Length: 2", "ok"));
response("no content", reply("204 No Content\r\nX-A: 1"));
response("not modified", reply("304 Not Modified\r\nContent-Length: 10"));
response("a redirect", reply("302 Found\r\nLocation: http://10.0.0.1/\r\nContent-Length: 0"));
response("an unknown status", reply("299 Whatever\r\nContent-Length: 0"));
response("a server error", reply("503 Busy\r\nContent-Length: 4", "busy"));
response("a continue first", reply("100 Continue") + ok);
response("two lengths", reply("200 OK\r\nContent-Length: 1\r\nContent-Length: 2", "ok"), { end: true });
response("a length and chunks", reply("200 OK\r\nContent-Length: 2\r\nTransfer-Encoding: chunked", "0\r\n\r\n"), { end: true });
response("a folded header", reply("200 OK\r\nX-A: 1\r\n folded\r\nContent-Length: 0"), { end: true });
response("a space before the colon", reply("200 OK\r\nContent-Length : 0"), { end: true });
response("not HTTP", "nonsense\r\n\r\n", { end: true });
response("nothing at all", "", { end: true });
response("half a head", "HTTP/1.1 200 OK\r\nContent-", { end: true });
response("headers too long", reply(`200 OK\r\nX-Long: ${"a".repeat(17000)}\r\nContent-Length: 0`), { end: true });
response("less than the length", reply("200 OK\r\nContent-Length: 10", "abc"), { end: true });
response("a chunk cut short", reply("200 OK\r\nTransfer-Encoding: chunked", "5\r\nab"), { end: true });
response("a blank after a chunk size", reply("200 OK\r\nTransfer-Encoding: chunked", "2 \r\nhi\r\n0\r\n\r\n"), { end: true });
response("a bad chunk size", reply("200 OK\r\nTransfer-Encoding: chunked", "zz\r\n"), { end: true });
add("a server that cannot be reached", get("http://127.0.0.1:{C}/"));

// Requests two programs could read in two ways, and others a parser refuses.
const bad = (name: string, send: string) => add(`hostile: ${name}`, send, { upstream: served });
bad("two different lengths", post("Content-Length: 1\r\nContent-Length: 2\r\n", "ab"));
bad("the same length twice", post("Content-Length: 2\r\nContent-Length: 2\r\n", "ab"));
bad("a list of lengths", post("Content-Length: 2, 2\r\n", "ab"));
bad("a signed length", post("Content-Length: +2\r\n", "ab"));
bad("a length that is not a number", post("Content-Length: 0x2\r\n", "ab"));
bad("an empty length", post("Content-Length:\r\n", ""));
bad("a length too large for a number", post("Content-Length: 99999999999999999999999\r\n", ""));
bad("a length and chunks", post("Content-Length: 5\r\nTransfer-Encoding: chunked\r\n", "0\r\n\r\n"));
bad("chunks and then a length", post("Transfer-Encoding: chunked\r\nContent-Length: 5\r\n", "0\r\n\r\n"));
bad("an encoding before chunked", post("Transfer-Encoding: gzip, chunked\r\n", "0\r\n\r\n"));
bad("an encoding after chunked", post("Transfer-Encoding: chunked, gzip\r\n", "0\r\n\r\n"));
bad("another encoding", post("Transfer-Encoding: gzip\r\n", "0\r\n\r\n"));
bad("chunked named twice", post("Transfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n", "0\r\n\r\n"));
bad("a chunk size that is not hex", post("Transfer-Encoding: chunked\r\n", "g\r\nx\r\n0\r\n\r\n"));
bad("an empty chunk size", post("Transfer-Encoding: chunked\r\n", "\r\n\r\n"));
bad("a chunk size too large", post("Transfer-Encoding: chunked\r\n", "10000000000000000\r\n"));
bad("a chunk longer than its size", post("Transfer-Encoding: chunked\r\n", "1\r\nab\r\n0\r\n\r\n"));
bad("a chunk ended by a line feed", post("Transfer-Encoding: chunked\r\n", "1\na\n0\n\n"));
bad("a blank after a chunk size", post("Transfer-Encoding: chunked\r\n", "1 \r\na\r\n0\r\n\r\n"));
bad("a tab after a chunk size", post("Transfer-Encoding: chunked\r\n", "1\t\r\na\r\n0\r\n\r\n"));
bad("a blank after the last chunk size", post("Transfer-Encoding: chunked\r\n", "0 \r\n\r\n"));
bad("a chunk extension", post("Transfer-Encoding: chunked\r\n", "1;a=b\r\na\r\n0\r\n\r\n"));
bad("an obsolete folded line", get(`${base}/`, `${host}${authed}X-A: 1\r\n continued\r\n`));
bad("a space before the colon", get(`${base}/`, `${host}${authed}X-A : 1\r\n`));
bad("a space before the length's colon", post("Content-Length : 2\r\n", "ab"));
bad("a space in a name", get(`${base}/`, `${host}${authed}X A: 1\r\n`));
bad("an empty name", get(`${base}/`, `${host}${authed}: 1\r\n`));
bad("a line without a colon", get(`${base}/`, `${host}${authed}nonsense\r\n`));
bad("lines ended by line feeds", `GET ${base}/ HTTP/1.1\nHost: 127.0.0.1:{U}\nProxy-Authorization: Basic {AUTH}\n\n`);
bad("one line feed", get(`${base}/`, `${host}${authed}X-A: 1\nX-B: 2\r\n`));
bad("a carriage return in a value", get(`${base}/`, `${host}${authed}X-A: 1\rX-B: 2\r\n`));
bad("a NUL in a value", get(`${base}/`, `${host}${authed}X-A: a\u0000b\r\n`));
bad("a control character in a value", get(`${base}/`, `${host}${authed}X-A: a\u0001b\r\n`));
bad("a tab in the target", get(`${base}/a\tb`));
bad("a NUL in the target", get(`${base}/a\u0000b`));
bad("a high byte in the target", get(`${base}/caf\u00e9`));
bad("a space in the target", get(`${base}/a b`));
bad("two spaces after the method", `GET  ${base}/ HTTP/1.1\r\n${host}${authed}\r\n`);
bad("two at signs together", get("http://a@@127.0.0.1:{U}/"));
bad("an unknown method", `FETCH ${base}/ HTTP/1.1\r\n${host}${authed}\r\n`);
bad("a method in lower case", `get ${base}/ HTTP/1.1\r\n${host}${authed}\r\n`);
bad("version 1.0", `GET ${base}/ HTTP/1.0\r\n${host}${authed}\r\n`);
bad("version 2.0", `GET ${base}/ HTTP/2.0\r\n${host}${authed}\r\n`);
bad("no version", `GET ${base}/\r\n\r\n`);
bad("empty lines first", `\r\n\r\n${get(`${base}/`)}`);
bad("headers of 20000 bytes", get(`${base}/`, `${host}${authed}X-Long: ${"a".repeat(20000)}\r\n`));
bad("very many headers", get(`${base}/`, `${host}${authed}${"a: 1\r\n".repeat(1500)}`));
// Node counts the target, the names and the values, and stops at 16384.
for (const [name, total] of [["just inside the header limit", 16300], ["just past the header limit", 16500]] as const) {
  serve(name, get(`${base}/`, `${host}${authed}X-Long: ${"a".repeat(total - 140)}\r\n`));
}

// Several requests on one connection.
serve("two requests on one connection", [get(`${base}/1`), get(`${base}/2`)]);
serve("two requests in one piece", get(`${base}/1`) + get(`${base}/2`));
serve("a request after a refusal", [get("http://10.0.0.1/"), get(`${base}/2`)]);
serve("a request after a refused one with a body", [`POST http://10.0.0.1/ HTTP/1.1\r\n${host}${authed}Content-Length: 4\r\n\r\nbody`, get(`${base}/2`)]);
serve("a request after missing credentials", [get(`${base}/1`, host), get(`${base}/2`)]);

// Tunnels.
const tunnel = (name: string, send: string | string[], extra: Partial<Case> = {}) =>
  add(`tunnel: ${name}`, send, { upstream: { echo: true }, ...extra });
tunnel("bytes go both ways", [connect("127.0.0.1:{U}"), "one", "two"]);
tunnel("bytes sent with the request", connect("127.0.0.1:{U}") + "early");
tunnel("the client stops sending", [connect("127.0.0.1:{U}"), "last"], { halfClose: true });
tunnel("the server closes", [connect("127.0.0.1:{U}"), "x"], { upstream: { respond: "bye", after: "", end: true } });
tunnel("the path of the target is judged", connect("127.0.0.1:{U}/a?b"), { allow: "none" });
tunnel("no port means 443", connect("127.0.0.1"), { allow: "none" });
tunnel("port 80 is judged without a port", connect("127.0.0.1:80"), { allow: "none" });
tunnel("an unreadable target", connect("["));
tunnel("a port above the range", connect("127.0.0.1:65536"));
tunnel("port zero", connect("127.0.0.1:0"));
tunnel("a user in the target", connect("user@127.0.0.1:{U}"));
tunnel("an address the predicate refuses", connect("127.0.0.1:{U}"), { allow: "none" });
tunnel("a private address", connect("10.0.0.1:443"));
tunnel("the metadata address", connect("169.254.169.254:80"));
tunnel("the proxy's own port", connect("127.0.0.1:{P}"));
tunnel("a server that cannot be reached", connect("127.0.0.1:{C}"));
tunnel("a body announced", connect("127.0.0.1:{U}", `${authed}Content-Length: 3\r\n`) + "abc");
tunnel("chunks announced", connect("127.0.0.1:{U}", `${authed}Transfer-Encoding: chunked\r\n`) + "0\r\n\r\n");

// Upgrades.
const socket = (name: string, send: string | string[], extra: Partial<Case> = {}) =>
  add(`upgrade: ${name}`, send, {
    upstream: { respond: "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n", echo: true },
    ...extra,
  });
socket("an http address", [upgrade(`${base}/s?t=1`, authed, "Proxy-Connection: x\r\nProxy-Other: y\r\nX-A: 1\r\nX-A: 2\r\n"), "frame"]);
socket("a socket address", [upgrade("ws://127.0.0.1:{U}/s"), "frame"], { allow: "loopback" });
socket("a secure socket address", upgrade("wss://127.0.0.1:{U}/s"), { allow: "loopback" });
socket("the host header is the client's", upgrade(`${base}/s`).replace("Host: 127.0.0.1:{U}", "Host: other.invalid"));
socket("bytes sent with the request", upgrade(`${base}/s`) + "early");
socket("a relative target", upgrade("/s"));
socket("another protocol", upgrade("ftp://127.0.0.1:{U}/s"));
socket("a user in the address", upgrade("ws://user@127.0.0.1:{U}/s"));
socket("an address the predicate refuses", upgrade("ws://127.0.0.1:{U}/s"), { allow: "none" });
socket("a private address", upgrade("ws://10.0.0.1/s"));
socket("a server that cannot be reached", upgrade("ws://127.0.0.1:{C}/s"));
socket("a body announced", upgrade(`${base}/s`, authed, "Content-Length: 3\r\n") + "abc");
socket("an upgrade header alone is a plain request", `GET ${base}/s HTTP/1.1\r\n${host}${authed}Upgrade: websocket\r\n\r\n`, { upstream: served });
socket("a connection header alone is a plain request", `GET ${base}/s HTTP/1.1\r\n${host}${authed}Connection: upgrade\r\n\r\n`, { upstream: served });

const names = new Set<string>();
for (const each of cases) {
  if (names.has(each.name)) throw new Error(`twice: ${each.name}`);
  names.add(each.name);
}

const driver = `
import net from "node:net";
const { createBrowserProxy } = await import(process.argv[1]);
const { isLoopbackUrl } = await import(process.argv[2]);
const chunks = [];
for await (const chunk of process.stdin) chunks.push(chunk);
const cases = JSON.parse(Buffer.concat(chunks).toString("utf8"));
const listen = (server) => new Promise((done) => server.listen(0, "127.0.0.1", () => done(server.address().port)));
const pause = (ms) => new Promise((done) => setTimeout(done, ms));
const closedPort = await (async () => { const s = net.createServer(); const p = await listen(s); await new Promise((d) => s.close(d)); return p; })();
async function run(test) {
  const asked = [];
  const allow = test.allow ?? "any";
  const proxy = await createBrowserProxy((url) => {
    asked.push(url);
    return allow === "any" || (allow === "loopback" && isLoopbackUrl(url));
  });
  const P = Number(new URL(proxy.url).port);
  const received = [];
  const sockets = [];
  const server = net.createServer({ allowHalfOpen: true }, (socket) => {
    sockets.push(socket);
    const index = received.push("") - 1;
    let answered = false;
    socket.on("error", () => {});
    const script = test.upstream ?? {};
    const answer = () => {
      if (answered || script.respond === undefined) return;
      if (!received[index].includes(script.after ?? "\\r\\n\\r\\n")) return;
      answered = true;
      socket.write(script.respond, "latin1");
      if (script.end) socket.end();
    };
    if (script.after === "") answer();
    socket.on("data", (data) => {
      received[index] += data.toString("latin1");
      const wasAnswered = answered;
      answer();
      let fresh = data.toString("latin1");
      if (script.respond !== undefined && !wasAnswered) {
        // What follows the head is echoed however the two were split on the way.
        const mark = script.after ?? "\\r\\n\\r\\n";
        const at = received[index].indexOf(mark);
        fresh = at < 0 ? "" : received[index].slice(at + mark.length);
      }
      if (script.echo && fresh) socket.write("echo:" + fresh, "latin1");
    });
    socket.on("end", () => socket.end());
  });
  const U = await listen(server);
  const token = (user, pass) => Buffer.from(user + ":" + pass).toString("base64");
  const auth = token(proxy.username, proxy.password);
  const fill = (text) => text
    .replaceAll("{AUTH}", auth)
    .replaceAll("{WRONG}", token(proxy.username, proxy.password.replace(/.$/, (c) => (c === "0" ? "1" : "0"))))
    .replaceAll("{SHORT}", token(proxy.username, "x"))
    .replaceAll("{P}", String(P)).replaceAll("{U}", String(U)).replaceAll("{C}", String(closedPort));
  const unfill = (text) => text
    .replaceAll(auth, "{AUTH}")
    .replaceAll(String(P), "{P}").replaceAll(String(U), "{U}").replaceAll(String(closedPort), "{C}")
    .replace(/^Date: (?!Mon, 01 Jan 2001).*$/gm, "Date: {DATE}");
  let got = "";
  let closed = false;
  let last = Date.now();
  const client = net.connect({ port: P, host: "127.0.0.1", allowHalfOpen: true });
  client.on("data", (data) => { got += data.toString("latin1"); last = Date.now(); });
  client.on("end", () => { closed = true; });
  client.on("error", () => { closed = true; });
  client.on("close", () => { closed = true; });
  await new Promise((done) => client.once("connect", done));
  for (const piece of test.send) {
    if (!closed) client.write(fill(piece), "latin1");
    await pause(120);
  }
  if (test.halfClose) client.end();
  last = Date.now();
  while (!closed && Date.now() - last < 350) await pause(20);
  await pause(50);
  const result = { got: unfill(got), closed, upstream: received.map(unfill), asked: asked.map(unfill) };
  client.destroy();
  for (const socket of sockets) socket.destroy();
  await proxy.close();
  await new Promise((done) => server.close(done));
  return result;
}
const results = [];
for (const test of cases) results.push(await run(test));
process.stdout.write(JSON.stringify(results));
process.exit(0);
`;

const ran = spawnSync(
  "node",
  ["--input-type=module", "-e", driver, oracle("bin/ubume-browser-proxy.js"), oracle("bin/ubume-browser-url.js")],
  { input: JSON.stringify(cases), maxBuffer: 1 << 26, encoding: "utf8" },
);
if (ran.status !== 0) throw new Error(ran.stderr);
const results = JSON.parse(ran.stdout);
writeGolden(
  "agent",
  "browser_proxy.json",
  cases.map((each, index) => ({ ...each, expect: results[index] })),
);

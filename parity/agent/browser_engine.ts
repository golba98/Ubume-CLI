/**
 * Records what Playwright does for the steps the engine's tests replay: the launch arguments, the
 * result of every step and the requests the site saw. The "site" is a proxy that serves a few
 * made-up hosts itself. `crates/ubume-agent/tests/browser_engine.rs` serves the same pages from
 * the golden and runs the same steps.
 *
 * Needs a Chromium in UBUME_TEST_CHROMIUM, the same one the tests drive.
 */
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { load, writeGolden } from "../lib.ts";

const executablePath = process.env.UBUME_TEST_CHROMIUM;
if (!executablePath) throw new Error("Set UBUME_TEST_CHROMIUM.");
const { chromium } = await load("node_modules/playwright-core/index.mjs");

type Page = { status?: number; headers?: Record<string, string>; body?: string; delay?: number };
const html = (body: string, head = ""): Page => ({ body: `<!doctype html><html><head><meta charset=utf-8>${head}</head><body>${body}</body></html>` });
const script = (body: string): Page => ({ headers: { "content-type": "text/javascript" }, body });
const to = (location: string, status = 302): Page => ({ status, headers: { location } });

const KEY_LOG = `<script>
  window.log = [];
  for (const type of ["keydown", "keypress", "input", "keyup"])
    addEventListener(type, (e) => log.push(type === "input"
      ? [type, e.inputType, e.data]
      : [type, e.key, e.code, e.keyCode, e.location, e.shiftKey, e.ctrlKey, e.altKey, e.metaKey, e.isTrusted]), true);
</script>`;

const site: Record<string, Page> = {
  "http://site.test/": html(`<h1>Home</h1><a href="/second">Second page</a> <a href="#part">Part</a> <p id=part>part</p>`, "<title>Home</title>"),
  "http://site.test/second": html(`<h1>Second</h1>`, "<title>Second</title>"),
  "http://site.test/third": html(`<h1>Third</h1>`, "<title>Third</title>"),
  "http://site.test/hop": to("/second"),
  "http://site.test/hops": to("/hop", 301),
  "http://site.test/away": to("http://other.test/plain"),
  "http://site.test/to-denied": to("http://denied.test/"),
  "http://site.test/missing": { status: 404, headers: { "content-type": "text/html" }, body: "<title>Gone</title>not here" },
  "http://site.test/nothing": { status: 204 },
  "http://site.test/file": { headers: { "content-type": "application/octet-stream", "content-disposition": "attachment; filename=a.bin" }, body: "data" },
  "http://site.test/slow": { ...html("slow"), delay: 4000 },
  "http://site.test/slow-image": html(`<title>Slow image</title><p>text</p><img src="/image-never">`),
  "http://site.test/image-never": { delay: 4000, headers: { "content-type": "image/png" } },
  "http://site.test/later-fetch": html(`<title>Later</title><script>setTimeout(() => fetch('/second').then(() => document.title = 'Fetched'), 200)</script>`),
  "http://site.test/clicks": html(`
    <button id=plain onclick="out.textContent += 'plain;'">Plain</button>
    <button id=late-enable disabled onclick="out.textContent += 'enabled;'">Later enabled</button>
    <div style="position:relative;height:30px"><button id=covered onclick="out.textContent += 'covered;'">Covered</button>
      <div id=cover style="position:absolute;inset:0;background:#000"></div></div>
    <div style="position:relative;height:30px"><button id=always onclick="out.textContent += 'always;'">Always covered</button>
      <div style="position:absolute;inset:0"></div></div>
    <style>@keyframes slide { from { margin-left: 300px } to { margin-left: 0 } }</style>
    <button id=moving style="animation: slide .5s linear" onclick="out.textContent += 'moving;'">Moving</button>
    <div id=holder></div>
    <button id=hidden style="display:none">Hidden</button>
    <button class=twin>Twin</button><button class=twin>Twin</button>
    <button id=ask onclick="alert('a'); out.textContent += 'asked:' + confirm('b') + ':' + prompt('c') + ';'">Ask</button>
    <div style="height:2000px"></div>
    <button id=below onclick="out.textContent += 'below;'">Below</button>
    <p id=out></p>
    <script>
      setTimeout(() => document.querySelector('#late-enable').disabled = false, 300);
      setTimeout(() => cover.remove(), 300);
      setTimeout(() => holder.innerHTML = '<button id=late onclick="out.textContent += \\'late;\\'">Late</button>', 300);
    </script>`),
  "http://site.test/links": html(`
    <a id=go href="/second">go</a>
    <a id=slow-go href="/third" onclick="event.preventDefault(); setTimeout(() => location = '/third', 0)">script go</a>
    <a id=nothing href="/nothing">nothing</a>
    <a id=file href="/file">file</a>
    <a id=denied href="http://denied.test/">denied</a>
    <form action="/posted" method=post><input name=q value=v><button id=send>Send</button></form>`),
  "http://site.test/posted": html(`<h1>Posted</h1>`, "<title>Posted</title>"),
  "http://site.test/keys": html(`<input id=field><textarea id=area></textarea><div id=edit contenteditable>old</div>
    <input id=number type=number><input id=date type=date><input id=ro readonly value=fixed><input id=box type=checkbox>
    <form onsubmit="window.sent = true; return false"><input id=submit></form>${KEY_LOG}`),
  "http://site.test/select": html(`<select id=one><option value=a>Alpha</option><option value=b>  Beta   two </option><option value=c disabled>Gamma</option></select>
    <select id=many multiple><option value=1>One</option><option value=2>Two</option><option value=3>Three</option></select>
    <script>window.log = []; for (const e of ['input','change']) addEventListener(e, (event) => log.push([e, event.target.id, [...event.target.selectedOptions].map(o => o.value)]), true)</script>`),
  "http://site.test/frames": html(`<h1>Outer</h1>
    <iframe title=same src="/inner" width=300 height=100></iframe>
    <iframe title=cross src="http://other.test/inner" width=300 height=100 style="border:5px solid;padding:7px"></iframe>`, "<title>Frames</title>"),
  "http://site.test/inner": html(`<button onclick="this.textContent='Clicked here'">Press</button><input aria-label=Name>`),
  "http://other.test/inner": html(`<button onclick="this.textContent='Clicked there'">Push</button><input aria-label=Other><iframe title=deep src="http://site.test/deep" width=100 height=40></iframe>`),
  "http://site.test/deep": html(`<a href="#x">Deep link</a>`),
  "http://other.test/plain": html(`<title>Other</title>plain`),
  "http://site.test/opener": html(`<button id=open onclick="window.open('/closer')">open</button>`),
  "http://site.test/closer": html(`<button id=a onclick="window.close()">close</button>`),
  "http://site.test/popups": html(`<a id=blank href="/second" target=_blank>new tab</a>
    <button id=open onclick="window.open('/third', '_blank', 'width=300,height=200')">open</button>
    <button id=bad onclick="window.open('http://denied.test/popup')">bad</button>`),
  "http://site.test/workers": html(`<p id=out></p><script>
    const done = [];
    const say = (what) => { done.push(what); out.textContent = done.sort().join(' '); };
    const worker = new Worker('/worker.js'); worker.onmessage = (e) => say(e.data);
    const shared = new SharedWorker('/shared.js'); shared.port.onmessage = (e) => say(e.data);
    navigator.serviceWorker?.register('/service.js').then((r) => say('service:' + typeof r));
  </script>`),
  "http://site.test/worker.js": script(`
    const get = (url) => fetch(url).then(() => 'got', () => 'refused');
    get('/from-worker').then((a) => postMessage('worker:' + a));
    get('http://denied.test/from-worker').then((a) => postMessage('worker-denied:' + a));
    const nested = new Worker('/nested.js'); nested.onmessage = (e) => postMessage(e.data);`),
  "http://site.test/nested.js": script(`fetch('http://denied.test/from-nested').then(() => postMessage('nested-denied:got'), () => postMessage('nested-denied:refused'));`),
  "http://site.test/shared.js": script(`
    onconnect = (event) => { const port = event.ports[0];
      fetch('/from-shared').then(() => port.postMessage('shared:got'), () => port.postMessage('shared:refused'));
      fetch('http://denied.test/from-shared').then(() => port.postMessage('shared-denied:got'), () => port.postMessage('shared-denied:refused'));
    };`),
  "http://site.test/from-worker": { body: "ok" },
  "http://site.test/from-shared": { body: "ok" },
  "http://site.test/cors": html(`<p id=out></p><script>
    fetch('http://other.test/api', { method: 'PUT', headers: { 'x-custom': '1' } }).then((r) => r.text()).then((t) => out.textContent = t, () => out.textContent = 'failed');
  </script>`),
  "http://other.test/api": { headers: { "access-control-allow-origin": "*", "content-type": "text/plain" }, body: "api" },
  "http://site.test/secret": { status: 401, headers: { "www-authenticate": 'Basic realm="site"', "content-type": "text/html" }, body: "<title>Login</title>please log in" },
  "http://site.test/env": html(`env`),
  "http://site.test/svg-frame": html(`<button>b</button><iframe src="/pic.svg"></iframe>`),
  "http://site.test/pic.svg": { headers: { "content-type": "image/svg+xml" }, body: '<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"/>' },
  "http://site.test/empty-frame": html(`<p>x</p><iframe></iframe>`),
  "http://site.test/busy-later": html(`<script>setTimeout(() => { const f = document.createElement('iframe'); f.src = '/busy-frame'; f.onload = () => document.title = 'framed'; document.body.append(f); }, 1200)</script>`),
  "http://site.test/busy-frame": html(`<script>fetch('/slow-4')</script>`),
  "http://site.test/slow-4": { ...html("slow"), delay: 4000 },
  "http://site.test/replaces": html(`<script>for (let i = 0; i < 100; i++) history.replaceState(null, '', '#' + i)</script>`),
  "http://site.test/drawn": html(`<style>body { margin: 0 } input { border: 0; width: 100px; height: 20px; background: rgb(255,0,0); position: absolute; left: 10px; top: 10px }
    iframe { position: absolute; border: 0; width: 200px; height: 60px }</style>
    <input type=password>
    <iframe style="left:0;top:100px"></iframe>
    <iframe id=filled style="left:0;top:300px"></iframe>
    <iframe style="left:0;top:400px" src="/leaving"></iframe>
    <script>filled.contentDocument.body.innerHTML = '<input type=password style="border:0;width:100px;height:20px;background:rgb(255,0,0);position:absolute;left:10px;top:10px">'</script>`),
  "http://site.test/leaving": html(`<style>body { margin: 0 }</style><input type=password style="border:0;width:100px;height:20px;background:rgb(255,0,0);position:absolute;left:10px;top:10px"><script>setTimeout(() => location = '/never', 200)</script>`),
  "http://site.test/unloaded": html(`<input type=password><iframe src="/never"></iframe>`),
  "http://site.test/never": { ...html("never"), delay: 9000 },
  "http://localhost/worker-page": html(`secure`),
  "http://localhost/sw.js": script(``),
  "http://site.test/plain-frames": html(`<iframe src="http://other.test/flat" width=300 height=100></iframe>`),
  "http://other.test/flat": html(`<button onclick="this.textContent='Clicked there'">Push</button>`),
  "http://site.test/unload": html(`<button onclick="this.textContent='touched'">Touch</button><script>onbeforeunload = (e) => { e.preventDefault(); return 'stay'; };</script>`),
  "http://site.test/replaced": html(`<div id=holder></div><p id=out></p><script>
    let turns = 0;
    const draw = () => { holder.innerHTML = '<button id=fresh onclick="out.textContent += 1">Fresh</button>'; };
    draw();
    const timer = setInterval(() => { draw(); if (++turns === 30) clearInterval(timer); }, 10);
  </script>`),
  "http://site.test/shots": html(`
    <style>body { margin: 0; background: rgb(0, 128, 0) } div { position: absolute }
      @keyframes away { from { left: 0 } to { left: 400px } }</style>
    <div id=box style="left:10.5px;top:20.25px;width:100.5px;height:50.5px;background:rgb(0,0,255)"></div>
    <div class=secret style="left:200px;top:20px;width:80px;height:30px;background:rgb(255,0,0)"></div>
    <div class=secret style="left:200px;top:80px;width:80px;height:30px;background:rgb(255,0,0)"></div>
    <div style="top:120px;width:50px;height:50px;background:rgb(255,255,0);animation:away 1s linear forwards"></div>
    <iframe src="http://other.test/secret-frame" style="position:absolute;left:600px;top:20px;width:200px;height:100px;border:0"></iframe>
    <div id=low style="left:0;top:1500px;width:60px;height:40px;background:rgb(0,255,255)"></div>
    <div id=tall style="left:0;top:1600px;width:40px;height:900px;background:rgb(128,0,0)"></div>`),
  "http://other.test/secret-frame": html(`<style>body { margin: 0; background: rgb(255,255,255) }</style><div id=key style="width:60px;height:20px;background:rgb(255,0,0)"></div>`),
};

type Step = [string, ...unknown[]];
const css = (selector: string) => ({ css: selector });
// Every key name the browser tool allows, and some with modifiers.
const KEYS = [
  ..."abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789",
  "Enter", "Escape", "Tab", "Backspace", "Delete", "Space", "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Home", "End", "PageUp", "PageDown", "Insert",
  ...Array.from({ length: 12 }, (_, at) => `F${at + 1}`),
  "Shift+A", "Shift+a", "Shift+7", "Control+A", "Control+a", "Meta+A", "Alt+x", "Shift+Enter", "Control+Shift+ArrowLeft", "ControlOrMeta+A", "Shift+Tab", "Control+Home",
];

const scenarios: Record<string, Step[]> = {
  navigation: [
    ["goto", "http://site.test/"], ["url"], ["title"],
    ["goto", "http://site.test/hops"], ["url"],
    ["goto", "http://site.test/away"], ["url"],
    ["goto", "http://site.test/missing"], ["title"],
    ["goto", "http://denied.test/"], ["url"],
    ["goto", "http://site.test/to-denied"], ["url"],
    ["goto", "http://site.test/nothing"], ["url"],
    ["goto", "http://site.test/file"], ["url"],
    ["goto", "about:blank"], ["url"],
    ["goto", "data:text/html,<title>inline</title>x"], ["title"],
  ],
  history: [
    ["goto", "http://site.test/"], ["back"], ["url"], ["back"], ["url"], ["forward"], ["url"], ["forward"],
    ["goto", "http://site.test/second"], ["goto", "http://site.test/third"],
    ["back"], ["url"], ["back"], ["url"], ["forward"], ["url"], ["reload"], ["url"], ["title"],
    ["goto", "http://site.test/#part"], ["url"], ["goto", "http://site.test/#other"], ["url"], ["back"], ["url"],
  ],
  waiting: [
    ["goto", "http://site.test/slow", 700], ["url"],
    ["goto", "http://site.test/slow-image"], ["load", "domcontentloaded"], ["load", "load", 500],
    ["goto", "http://site.test/later-fetch"], ["load", "networkidle"], ["title"],
  ],
  clicks: [
    ["goto", "http://site.test/clicks"],
    ["click", css("#plain")], ["click", css("#late-enable")], ["click", css("#covered")], ["click", css("#always"), 1500],
    ["click", css("#moving")], ["click", css("#late")], ["click", css("#hidden"), 700], ["click", css(".twin"), 700],
    ["click", css("#absent"), 700], ["count", css(".twin")], ["click", css("#ask")], ["click", css("#below")],
    ["click", { role: "button", name: "Plain" }], ["click", { text: "Plain" }],
    ["text", css("#out")], ["attribute", css("#plain"), "onclick"], ["visible", css("#late"), 700], ["visible", css("#hidden"), 700],
  ],
  links: [
    ["goto", "http://site.test/links"], ["click", css("#go")], ["url"], ["title"], ["back"],
    ["click", css("#slow-go")], ["wait", "location.pathname === '/third'"], ["url"], ["back"],
    ["click", css("#nothing")], ["url"], ["click", css("#file")], ["url"],
    ["click", css("#send")], ["url"], ["title"], ["back"],
    ["click", css("#denied")], ["url"],
  ],
  typing: [
    ["goto", "http://site.test/keys"],
    ["fill", css("#field"), "héllo wörld 😀"], ["value", "#field"], ["fill", css("#field"), ""], ["value", "#field"],
    ["fill", css("#area"), "two\nlines"], ["value", "#area"],
    ["fill", css("#edit"), "new"], ["text", css("#edit")],
    ["fill", css("#number"), "42"], ["value", "#number"], ["fill", css("#date"), "2024-05-06"], ["value", "#date"],
    ["fill", css("#ro"), "x", 700], ["fill", css("#box"), "x", 700], ["fill", css("#number"), "abc", 700],
    ["eval", "log.length = 0"],
    ["type", css("#field"), "aB 1!é😀\t+-_=~\n"], ["value", "#field"], ["eval", "log.splice(0)"],
    ...KEYS.flatMap((key): Step[] => [
      ["fill", css("#area"), "one two"], ["eval", "log.length = 0"], ["press", css("#area"), key], ["eval", "log.splice(0)"], ["value", "#area"],
    ]),
    ["press", css("#submit"), "Enter"], ["eval", "window.sent === true"],
    ["focus", "#field"], ["pagepress", "q"], ["value", "#field"],
  ],
  select: [
    ["goto", "http://site.test/select"],
    ["select", css("#one"), [{ value: "b" }]], ["select", css("#one"), [{ label: "Alpha" }]], ["select", css("#one"), [{ label: "Beta two" }]],
    ["select", css("#one"), [{ value: "c" }], 700], ["select", css("#one"), [{ value: "z" }], 700],
    ["select", css("#many"), [{ value: "1" }, { value: "3" }]], ["eval", "log"],
    ["select", css("body"), [{ value: "1" }], 700],
  ],
  frames: [
    ["goto", "http://site.test/frames"], ["load", "load"], ["snapshot", css("body"), 8], ["snapshot", css("body"), 1],
    ["frameclick", 1, { role: "button", name: "Press" }], ["frameclick", 2, { role: "button", name: "Push" }],
    ["framefill", 2, { role: "textbox", name: "Other" }, "typed there"], ["frameclick", 3, { text: "Deep link" }],
    ["frameurls"], ["snapshot", css("body"), 8],
  ],
  popups: [
    ["goto", "http://site.test/popups"],
    ["click", css("#blank")], ["pages", 2],
    ["click", css("#open")], ["pages", 3],
  ],
  selfClose: [
    ["goto", "http://site.test/opener"], ["click", css("#open")], ["pages", 2], ["closerclick", css("#a"), 5000],
    ["click", css("#open")], ["pages", 2], ["closerpress", css("#a"), "Enter"],
  ],
  deniedPopup: [
    ["goto", "http://site.test/popups"], ["click", css("#bad")], ["pages", 2],
  ],
  workers: [
    ["goto", "http://site.test/workers"], ["wait", "out.textContent.split(' ').length >= 5"], ["text", css("#out")],
  ],
  cors: [
    ["goto", "http://site.test/cors"], ["wait", "out.textContent !== ''"], ["text", css("#out")],
  ],
  siteLogin: [
    ["goto", "http://site.test/secret"], ["title"],
  ],
  siteLoginLater: [
    ["goto", "http://site.test/"], ["goto", "http://site.test/secret"], ["title"],
  ],
  plainFrames: [
    ["goto", "http://site.test/plain-frames"], ["load", "load"], ["frameclick", 1, { role: "button", name: "Push" }],
  ],
  unload: [
    ["goto", "http://site.test/unload"], ["click", css("button")], ["goto", "http://site.test/second", 1500], ["url"], ["text", css("button")],
  ],
  replaced: [
    ["goto", "http://site.test/replaced"], ["click", css("#fresh")], ["text", css("#out")],
  ],
  screenshots: [
    ["goto", "http://site.test/shots"], ["load", "load"],
    ["shot", null, [], [[5, 5], [60, 45], [210, 30], [210, 90], [405, 140], [620, 30]]],
    ["shot", null, [[css(".secret")]], [[60, 45], [199, 30], [201, 21], [279, 49], [281, 30], [210, 90], [620, 30]]],
    ["shot", null, [[css("#key"), 1]], [[620, 30], [670, 30], [210, 30]]],
    ["shot", null, [], [[210, 30], [620, 30]]],
    ["shot", css("#box"), [], [[0, 0], [50, 25], [100, 50]]],
    ["shot", css("#low"), [], [[0, 0], [30, 20]]],
    ["shot", css("#tall"), [], [[0, 0], [20, 450], [20, 899]]],
    ["eval", "[scrollY, document.getAnimations().length]"],
  ],
  frameWithoutBody: [
    ["goto", "http://site.test/svg-frame"], ["load", "load"], ["snapshot", css("body"), 8], ["snapshot", css("#absent"), 8],
  ],
  emptyFrame: [
    ["goto", "http://site.test/empty-frame"], ["load", "networkidle", 5000],
  ],
  busyChild: [
    ["goto", "http://site.test/busy-later"], ["load", "networkidle"], ["wait", "document.title === 'framed'"], ["load", "networkidle", 1500],
  ],
  manyReplaces: [
    ["goto", "http://site.test/replaces", 5000], ["url"], ["reload", 5000], ["url"],
    ["goto", "http://site.test/second", 5000], ["back", 5000], ["url"],
  ],
  drawnFrames: [
    ["goto", "http://site.test/drawn"], ["sleep", 800],
    ["shotall", [[60, 20], [60, 120], [60, 320], [60, 420]]],
  ],
  frameNeverLoads: [
    ["goto", "http://site.test/unloaded"], ["sleep", 500], ["shotmain", [[60, 20]]], ["shotall", [[60, 20]]],
  ],
  serviceWorker: [
    ["goto", "http://localhost/worker-page"], ["eval", "isSecureContext"],
    ["eval", "navigator.serviceWorker.register('/sw.js').then((r) => typeof r)"],
    ["eval", "navigator.serviceWorker.getRegistrations().then((list) => list.length)"],
  ],
  environment: [
    ["goto", "http://site.test/env"],
    ["eval", "[innerWidth, innerHeight, outerWidth, screen.width, devicePixelRatio, document.hasFocus(), navigator.webdriver]"],
    ["eval", "['(prefers-color-scheme: dark)', '(prefers-reduced-motion: reduce)', '(hover: hover)', '(pointer: fine)'].map(q => matchMedia(q).matches)"],
    ["eval", "navigator.serviceWorker === undefined"],
  ],
};

// ---- the site ---------------------------------------------------------------

const seen: string[] = [];
let proxyLogins = 0;
const server = createServer((request, response) => {
  const url = request.url ?? "";
  const login = "Basic " + Buffer.from("user:pass").toString("base64");
  if (request.headers["proxy-authorization"] !== login) {
    proxyLogins += 1;
    response.writeHead(407, { "proxy-authenticate": 'Basic realm="proxy"', "content-length": "0", connection: "close" });
    response.end();
    return;
  }
  const authorization = request.headers.authorization ? " authorization=" + request.headers.authorization : "";
  seen.push(`${request.method} ${url}${authorization}`);
  if (url.startsWith("http://denied.test/")) {
    response.writeHead(403, { connection: "close" });
    response.end();
    return;
  }
  const page = site[url.split("#")[0] as string] ?? { status: 404, body: "" };
  setTimeout(() => {
    response.writeHead(page.status ?? 200, { "content-type": "text/html; charset=utf-8", "cache-control": "no-store", connection: "close", ...page.headers });
    response.end(page.status === 204 ? undefined : (page.body ?? ""));
  }, page.delay ?? 0);
});
server.on("connect", (_request, socket) => socket.end("HTTP/1.1 403 Forbidden\r\nconnection: close\r\n\r\n"));
await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
const address = server.address() as { port: number };

// ---- the launch arguments ----------------------------------------------------

async function recordedArgs(): Promise<string[]> {
  const folder = mkdtempSync(join(tmpdir(), "ubume-args-"));
  const out = join(folder, "args");
  const fake = join(folder, "chromium");
  writeFileSync(fake, `#!/bin/sh\nprintf '%s\\n' "$@" > '${out}'\nexit 1\n`);
  chmodSync(fake, 0o755);
  await chromium
    .launchServer({ executablePath: fake, headless: true, chromiumSandbox: true, host: "127.0.0.1", args: ["--force-webrtc-ip-handling-policy=disable_non_proxied_udp"] })
    .catch(() => {});
  const args = readFileSync(out, "utf8").split("\n").filter(Boolean);
  rmSync(folder, { recursive: true, force: true });
  return args.map((arg) => (arg.startsWith("--user-data-dir=") ? "--user-data-dir=PROFILE" : arg));
}

// ---- Playwright's run ----------------------------------------------------------

const code = (error: Error) => {
  if (error.name === "TimeoutError") return "timeout";
  return /net::ERR_[A-Z_]+|Download is starting|strict mode violation/.exec(error.message)?.[0] ?? "failed";
};

/** The picture's size and the colours at these points, read back in the page. */
const PIXELS = async ({ data, points }: { data: string; points: number[][] }) => {
  const image = new Image();
  image.src = "data:image/png;base64," + data;
  await image.decode();
  const canvas = document.createElement("canvas");
  canvas.width = image.width;
  canvas.height = image.height;
  const paint = canvas.getContext("2d") as CanvasRenderingContext2D;
  paint.drawImage(image, 0, 0);
  return { size: [image.width, image.height], pixels: points.map(([x, y]) => [...paint.getImageData(x as number, y as number, 1, 1).data].slice(0, 3)) };
};

// biome-ignore lint/suspicious/noExplicitAny: Playwright is untyped here.
async function run(context: any, page: any, step: Step): Promise<unknown> {
  const [op, first, second, third] = step as [string, any, any, any];
  const limit = (given: unknown) => ({ timeout: (given as number) ?? 10000 });
  const find = (frame: any, target: any) =>
    target.role ? frame.getByRole(target.role, { name: target.name, exact: true })
    : target.text ? frame.getByText(target.text, { exact: true })
    : frame.locator("css=" + target.css);
  const waitUntil = "domcontentloaded";
  switch (op) {
    case "shot": {
      const mask = (second as [{ css: string }, number?][]).map(([target, frame]) => find(frame ? page.frames()[frame] : page, target));
      const options = { mask, animations: "disabled", scale: "css", type: "png", ...limit(undefined) };
      const picture: Buffer = await (first ? find(page, first) : page).screenshot(options);
      return page.evaluate(PIXELS, { data: picture.toString("base64"), points: third });
    }
    case "sleep": await new Promise((r) => setTimeout(r, first)); return null;
    case "shotmain":
    case "shotall": {
      const mask = page.frames().slice(0, op === "shotmain" ? 1 : undefined).map((frame: any) => frame.locator('input[type="password"]'));
      const picture: Buffer = await page.screenshot({ mask, animations: "disabled", scale: "css", type: "png", timeout: 5000 });
      return page.evaluate(PIXELS, { data: picture.toString("base64"), points: first });
    }
    case "goto": await page.goto(first, { waitUntil, ...limit(second) }); return null;
    case "back": await page.goBack({ waitUntil, ...limit(first) }); return null;
    case "forward": await page.goForward({ waitUntil, ...limit(first) }); return null;
    case "reload": await page.reload({ waitUntil, ...limit(first) }); return null;
    case "load": await page.waitForLoadState(first, limit(second)); return null;
    case "url": return page.url();
    case "title": return page.title();
    case "click": await find(page, first).click(limit(second)); return null;
    case "count": return find(page, first).count();
    case "text": return find(page, first).innerText(limit(second));
    case "attribute": return find(page, first).getAttribute(second, limit(third));
    case "visible": await find(page, first).waitFor({ state: "visible", ...limit(second) }); return null;
    case "fill": await find(page, first).fill(second, limit(third)); return null;
    case "type": await find(page, first).pressSequentially(second, limit(third)); return null;
    case "press": await find(page, first).press(second, limit(third)); return null;
    case "pagepress": await page.keyboard.press(first); return null;
    case "focus": await page.locator("css=" + first).evaluate((el: HTMLElement) => { el.focus(); (el as HTMLInputElement).value = ""; }); return null;
    case "value": return page.locator("css=" + first).evaluate((el: HTMLInputElement) => el.value);
    case "select": await find(page, first).selectOption(second, limit(third)); return null;
    case "eval": return (await page.evaluate(first)) ?? null;
    case "wait": {
      for (let i = 0; i < 500 && !(await page.evaluate(first).catch(() => false)); i++) await new Promise((r) => setTimeout(r, 20));
      return null;
    }
    case "snapshot": return find(page, first).ariaSnapshotJSON({ mode: "ai", depth: second, timeout: 10000 });
    case "frameclick": await find(page.frames()[first], second).click(limit(third)); return find(page.frames()[first], { css: "button, a" }).first().innerText();
    case "framefill": await find(page.frames()[first], second).fill(third); return find(page.frames()[first], second).evaluate((el: HTMLInputElement) => el.value);
    case "frameurls": return page.frames().map((frame: any) => frame.url());
    case "closerclick":
    case "closerpress": {
      const popup = context.pages()[1];
      const gone = popup.waitForEvent("close");
      if (op === "closerclick") await find(popup, first).click(limit(second));
      else await find(popup, first).press(second);
      await gone;
      return context.pages().length;
    }
    case "pages": {
      for (let i = 0; i < 250 && context.pages().length < first; i++) await new Promise((r) => setTimeout(r, 20));
      await new Promise((r) => setTimeout(r, 300));
      const out = [];
      for (const other of context.pages()) out.push([other.url(), await other.evaluate(() => [innerWidth, innerHeight])]);
      return out;
    }
  }
  throw new Error("unknown step " + op);
}

const args = await recordedArgs();
const browser = await chromium.launch({ executablePath, headless: true, chromiumSandbox: true });
const results: Record<string, unknown> = {};
for (const [name, steps] of Object.entries(scenarios)) {
  seen.length = 0;
  const context = await browser.newContext({
    viewport: { width: 1280, height: 720 },
    acceptDownloads: false,
    serviceWorkers: "block",
    proxy: { server: `http://127.0.0.1:${address.port}`, username: "user", password: "pass", bypass: "<-loopback>" },
  });
  // As the backend routes: nothing but the allowed hosts. ariaSnapshotJSON is its only extra.
  await context.route("**/*", (route: any) => (new URL(route.request().url()).hostname === "denied.test" ? route.abort("blockedbyclient") : route.continue()));
  context.on("page", (p: any) => p.on("dialog", (d: any) => d.dismiss().catch(() => {})));
  const page = await context.newPage();
  const outcomes = [];
  for (const step of steps) {
    try {
      outcomes.push({ ok: await run(context, page, step) });
    } catch (error) {
      outcomes.push({ error: code(error as Error) });
    }
  }
  await context.close();
  results[name] = { steps, outcomes, requests: [...seen].sort() };
  console.log(name, "done");
}
// A crash of a frame that runs in a process of its own.
let frameCrashCrashesThePage = false;
{
  const context = await browser.newContext({ proxy: { server: `http://127.0.0.1:${address.port}`, username: "user", password: "pass", bypass: "<-loopback>" } });
  const page = await context.newPage();
  page.on("crash", () => { frameCrashCrashesThePage = true; });
  await page.goto("http://site.test/plain-frames");
  const session = await context.newCDPSession(page.frames()[1]);
  void session.send("Page.crash").catch(() => {});
  for (let i = 0; i < 150 && !frameCrashCrashesThePage; i++) await new Promise((r) => setTimeout(r, 20));
  await context.close().catch(() => {});
}
await browser.close();
server.closeAllConnections();
server.close();

writeGolden("agent", "browser_engine.json", { version: browser.version(), args, site, scenarios: results, frameCrashCrashesThePage });
process.exit(0);

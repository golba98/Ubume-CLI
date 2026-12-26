/**
 * Records what the reference's browser backend answers to a long run of tool calls against a
 * loopback site, and what `new URL` makes of hostile links.
 * `crates/ubume-agent/tests/browser_manager.rs` serves the same site, makes the same calls of
 * the native manager and compares.
 *
 * Needs a Chromium in UBUME_TEST_CHROMIUM, the same one the tests drive. Ports and paths are
 * written as `{site}`, `{other}`, `{dead}` and `{home}`.
 */
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { isolate, load, oracle, pick, rng, int, writeGolden } from "../lib.ts";

const executablePath = process.env.UBUME_TEST_CHROMIUM;
if (!executablePath) throw new Error("Set UBUME_TEST_CHROMIUM.");
isolate();
const { BrowserManager } = await load("bin/ubume-browser-backend.js");

type Page = { status?: number; headers?: Record<string, string>; body: string };
const html = (title: string, body: string): Page => ({
  body: `<!doctype html><html><head><meta charset=utf-8><title>${title}</title></head><body>${body}</body></html>`,
});
const to = (location: string): Page => ({ status: 302, headers: { location }, body: "" });

const { fixtureHtml } = await load("src/test/fixtures/browserPage.ts");

const site: Record<string, Page> = {
  "/": { body: fixtureHtml },
  "/second": html("Second", "<h1>Second page</h1>"),
  "/redirect": to("/"),
  "/external": to("https://example.invalid/"),
  "/external-plain": to("http://example.invalid/"),
  "/away": html(
    "Away",
    `<a href="http://example.invalid/link?token=abc">External link</a>
     <button onclick="location='http://example.invalid/script'">Script away</button>
     <button onclick="location='/external-plain'">Redirect away</button>
     <form action="http://example.invalid/post" method=post><button>Post away</button></form>
     <button onclick="window.open('http://example.invalid/popup')">Popup away</button>
     <p id=out></p><button onclick="const x=new XMLHttpRequest();x.open('GET','http://example.invalid/f',false);try{x.send();out.textContent=x.status<400?'fetched':'refused'}catch{out.textContent='refused'}">Fetch away</button>`,
  ),
  "/frames": html(
    "Frames",
    `<h2>Outer</h2><iframe title=near src="/inner" width=400 height=150></iframe>
     <iframe title=far src="{other}/inner-far" width=400 height=150></iframe>
     <iframe title=blocked src="http://example.invalid/frame" width=300 height=100></iframe>`,
  ),
  "/inner": html("Inner", `<button onclick="this.textContent='Near done'">Near</button><input aria-label="Near field" value="near private"><input type=password aria-label="Near password">`),
  "/inner-far": html("Far", `<button onclick="this.textContent='Far done'">Far</button><input aria-label="Far field" value="far private"><input type=password aria-label="Far password">`),
  "/many": html("Many", Array.from({ length: 150 }, (_, i) => `<button>Button ${i}</button>`).join("")),
  "/long": html("Long " + "t".repeat(700), Array.from({ length: 300 }, (_, i) => `<p>paragraph ${i} ${"word ".repeat(12)}</p>`).join("")),
  "/wide": html(
    "Wide",
    Array.from({ length: 99 }, (_, i) => `<a href="/second/${"p".repeat(200)}${i}?q=1#f">${"n".repeat(300)}${i} 漢字😀</a>`).join(""),
  ),
  "/deep": html("Deep", "<div role=group aria-label=l>".repeat(14) + "<button>Bottom</button><span>deep text</span>" + "</div>".repeat(14)),
  "/states": html(
    "States",
    `<h1>One</h1><h3>Three</h3>
     <input type=checkbox checked aria-label=On><input type=checkbox aria-label=Off><div role=checkbox aria-checked=mixed aria-label=Mixed></div>
     <button disabled>Disabled</button><button aria-expanded=true>Open</button><button aria-expanded=false>Shut</button><button aria-pressed=true>Pressed</button>
     <div role=tablist><div role=tab aria-selected=true>Tab one</div><div role=tab aria-selected=false>Tab two</div></div>
     <select aria-label=Pick><optgroup label=G><option>Aa</option><option selected>Bb</option></optgroup></select>
     <div style="cursor:pointer" onclick="this.textContent='Hit'">Clickable div</div>
     <a href="second?x=1#y">relative</a> <a href="../../second">up</a> <a href="//localhost:1/p">scheme relative</a>
     <a href="http://user:pw@example.invalid/secret?k=v">creds</a> <a href="mailto:a@b.c?subject=s">mail</a> <a href="javascript:void(0)">script</a>
     <a href="data:text/plain,${"z".repeat(100)}">data</a> <a href="">empty</a> <a href="#frag">frag</a> <a href="  /second\n  ">spaced</a>
     <input placeholder="Search here"><textarea aria-label=Area>area private</textarea>
     <label>Wrapped <input value="wrapped private"></label>
     <div contenteditable=true>bare editable private</div>
     <div contenteditable=true role=textbox>role editable private</div>
     <ul><li>first</li><li>second</li></ul><table><tr><th>Head</th></tr><tr><td>Cell</td></tr></table>
     <img alt="A picture" src="/nothing.png"><div aria-hidden=true>not for readers</div>
     <p>Line one<br>Line two\ttabbed</p>`,
  ),
  "/secrets": html(
    "Secrets",
    `<input aria-label=Plain id=plain oninput="echo(this)"><input aria-label=Token name="API_Token" oninput="echo(this)">
     <input aria-label=Card autocomplete="cc-number" oninput="echo(this)"><input aria-label=Once autocomplete="one-time-code" oninput="echo(this)">
     <input aria-label=New autocomplete="new-password" oninput="echo(this)"><input type=password aria-label=Secret oninput="echo(this)">
     <p id=out></p><a id=link href="/second">echo link</a><button id=btn>echo button</button>
     <script>function echo(field) { const v = field.value; document.title = 'Title ' + v; out.textContent = 'Echo ' + v;
       link.href = '/second/' + v; link.textContent = 'link ' + v; btn.setAttribute('aria-label', 'button ' + v); history.replaceState(null, '', '/secrets/' + v); }</script>`,
  ),
  "/dialogs": html("Dialogs", `<button onclick="alert('a'); out.textContent = 'asked:' + confirm('b') + ':' + prompt('c')">Ask</button><p id=out></p>`),
  // After a pause: whether the answer to a click shows a window it opens at once is luck.
  "/popup": html("Opener", `<button onclick="setTimeout(() => window.open('/popped'), 700)">Open popup</button>`),
  "/popped": html("Popped", `<button onclick="setTimeout(() => window.close(), 700)">Close me</button>`),
  "/form": html(
    "Form",
    `<form action="/second" method=get><input aria-label=Q name=q><button>Go</button></form>
     <input aria-label=Fixed readonly value=v><select aria-label=Many multiple><option value=1>One</option><option value=2>Two</option></select>
     <div id=scroller style="height:100px;overflow:auto" aria-label=Scroller role=region><div style="height:900px">inside</div></div>
     <button onclick="setTimeout(()=>document.body.append('arrived'),200)">Later</button>`,
  ),
  // The 8000th unit of the visible text is the first half of an emoji.
  "/split": html("Split", `<p>a${"😀".repeat(5000)}</p><button>after</button>`),
  "/no-body": { headers: { "content-type": "text/plain" }, body: "just text" },
  "/closed-word": { status: 204, body: "" },
};

const serve: Parameters<typeof createServer>[1] = (request, response) => {
  const path = (request.url ?? "/").split("?")[0]!;
  const page = site[path] ?? (path.startsWith("/secrets/") || path.startsWith("/second/") ? site["/second"]! : undefined);
  if (!page) {
    response.writeHead(404, { "content-type": "text/html" });
    response.end("<title>Missing</title>missing");
    return;
  }
  response.writeHead(page.status ?? 200, { "content-type": "text/html; charset=utf-8", "cache-control": "no-store", ...page.headers });
  response.end(page.body.replaceAll("{other}", other));
};
// `localhost` may resolve to either address, so the site answers on both.
const server = createServer(serve!);
await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
const port = (server.address() as { port: number }).port;
const server6 = createServer(serve!);
await new Promise<void>((done) => server6.listen(port, "::1", done));
const base = `http://127.0.0.1:${port}`;
const other = `http://localhost:${port}`;
// A port nothing listens on.
const spare = createServer();
await new Promise<void>((done) => spare.listen(0, "127.0.0.1", done));
const dead = `http://127.0.0.1:${(spare.address() as { port: number }).port}`;
await new Promise((done) => spare.close(done));

type Step = { tool?: string; args?: Record<string, unknown>; approval?: Record<string, unknown>; typing?: boolean; network?: boolean; session?: string };
const t = (tool: string, args: Record<string, unknown> = {}, more: Partial<Step> = {}): Step => ({ tool: `browser_${tool}`, args, ...more });
const approve = (args: Record<string, unknown>, typing = false): Step => ({ approval: args, typing });
const open = (path: string) => t("navigate", { url: `{site}${path}` });
const role = (role: string, name: string) => ({ role, name });

const steps: Step[] = [
  t("inspect"), t("click", { text: "x" }), approve({}),
  t("open", { url: "invalid" }), t("open", { url: "ftp://127.0.0.1/" }), t("open", { url: "http://a:b@127.0.0.1/" }),
  t("open", { url: "http://example.invalid/" }), t("open", { url: "file:///etc/passwd" }),
  t("open", { url: "{site}/", nope: 1 }), t("click"), t("wait", { text: "a", selector: "b" }),
  t("open", { url: "{site}/" }),
  t("inspect"), t("inspect"),
  approve({ element: "{ref:Click me}" }), approve({}), approve({ element: "e999" }), approve({ selector: "#email" }, true),
  approve({ role: "button", name: "Submit" }), approve({ text: "Duplicate" }), approve({ text: "Ready" }),
  t("click", { element: "{ref:Click me}" }),
  t("inspect"),
  t("type", { ...role("textbox", "Email"), text: "tester" }),
  t("type", { element: "{ref:Email}", text: "@local.test", append: true }),
  approve({ text: "typed", element: "{ref:Email}" }, true), approve({}),
  t("select", { ...role("combobox", "Choice"), values: ["Two"], by: "label" }),
  t("press", { element: "{ref:Email}", key: "Enter" }),
  t("inspect"),
  t("type", { element: "{ref:Password}", text: "fixture-secret-password" }),
  approve({ element: "{ref:Password}" }),
  t("inspect"),
  t("scroll", { direction: "bottom" }), t("scroll", { direction: "up", pixels: 300 }), t("scroll", { direction: "down" }), t("scroll", { direction: "top" }),
  t("screenshot"), t("screenshot", { element: "{ref:Click me}" }), t("screenshot", { selector: "h1" }),
  t("click", { text: "Duplicate" }), t("click", { text: "Duplicate", index: 2 }), t("click", { text: "Duplicate", index: 3 }),
  t("click", { text: "Not present" }), t("click", { element: "e999" }), t("click", { selector: "#nothing" }),
  t("click", { selector: "[[" }), t("click", role("button", "Nobody")),
  t("wait", { selector: "#missing", timeoutMs: 300 }), t("wait", { text: "Submitted tester@local.test", timeoutMs: 5000 }),
  t("wait", { selector: "button", timeoutMs: 300 }), t("wait", { element: "{ref:Click me}" }), t("wait", { element: "e999" }),
  t("wait", { loadState: "load" }), t("wait", { loadState: "domcontentloaded" }), t("wait", { loadState: "networkidle" }), t("wait", { delayMs: 50 }),
  t("type", { selector: "h1", text: "no", timeoutMs: 500 }), t("select", { ...role("combobox", "Choice"), values: ["Three"], timeoutMs: 500 }),
  t("press", { key: "Tab" }), t("press", { key: "Shift+Tab" }),
  t("inspect", { selector: "form" }), t("click", { element: "{ref:Click me}", timeoutMs: 1000 }), t("inspect", { selector: "form" }),
  t("inspect", { element: "{ref:Email}" }), t("inspect", role("button", "Submit")), t("inspect", { text: "Bottom content" }),
  t("inspect"),
  t("click", { element: "{ref:Replace me}" }), t("click", { element: "{old:Replace me}" }), approve({ element: "{old:Replace me}" }),
  t("inspect"),
  open("/second"), t("click", { element: "{old:Click me}" }), t("back"), t("forward"), t("reload"), t("forward"),
  open("/redirect"), open("/external"), t("inspect"), open("/external-plain"), t("inspect"),
  t("navigate", { url: "http://example.invalid/" }), t("navigate", { url: "not a url" }),
  t("navigate", { url: "{dead}/" }), t("inspect"),
  open("/away"), t("click", { text: "External link" }), t("inspect"),
  open("/away"), t("click", { text: "Script away" }), t("inspect"),
  open("/away"), t("click", { text: "Redirect away" }), t("inspect"),
  open("/away"), t("click", { text: "Post away" }), t("inspect"),
  open("/away"), t("click", { text: "Fetch away" }), t("wait", { text: "refused" }),
  open("/frames"), t("wait", { loadState: "load" }), t("inspect"),
  t("click", role("button", "Near")), t("screenshot"),
  t("inspect", { selector: "iframe[title=near]" }),
  open("/many"), t("inspect"), t("inspect", { selector: "body" }),
  open("/long"), t("inspect"),
  open("/wide"), t("inspect"),
  open("/deep"), t("inspect"),
  open("/states"), t("inspect"), t("click", { text: "Clickable div" }),
  approve({ text: "relative" }), approve({ selector: "textarea" }, true), approve({ selector: "textarea", name: "Notes area" }),
  open("/secrets"),
  t("type", { ...role("textbox", "Plain"), text: "hunter-plain", sensitive: true }),
  t("type", { ...role("textbox", "Token"), text: "hunter-token" }),
  t("type", { ...role("textbox", "Card"), text: "4111111111111111" }),
  t("type", { ...role("textbox", "Once"), text: "123123" }),
  t("type", { ...role("textbox", "New"), text: "hunter-new" }),
  t("type", { selector: "input[type=password]", text: "hunter-secret" }),
  t("inspect"), t("screenshot"),
  t("click", { text: "not hunter-secret here" }),
  open("/dialogs"), t("click", { text: "Ask" }),
  open("/popup"), t("click", { text: "Open popup" }), t("wait", { delayMs: 2000 }), t("wait", { text: "Close me" }),
  t("click", { text: "Close me" }), t("wait", { delayMs: 2000 }), t("inspect"),
  open("/form"), t("type", { ...role("textbox", "Q"), text: "abc" }), t("press", { ...role("textbox", "Q"), key: "Enter" }), t("back"),
  t("select", { ...role("listbox", "Many"), values: ["1", "2"] }), t("type", { ...role("textbox", "Fixed"), text: "x", timeoutMs: 300 }),
  t("scroll", { ...role("region", "Scroller"), direction: "bottom" }), t("click", { text: "Later" }), t("wait", { text: "arrived" }),
  open("/no-body"), t("inspect"),
  open("/missing-page"), t("inspect"),
  open("/split"), t("inspect"),
  t("open", { mode: "headed" }), t("open", { mode: "auto" }), t("open", { url: "{site}/second" }),
  t("close"), t("close"), t("inspect"), t("open"), t("open", { mode: "headless" }), t("open", { url: "{other}/second" }),
  t("inspect", {}, { session: "second" }), t("open", {}, { session: "second" }), t("close"), t("inspect", {}, { session: "second" }),
];

const home = mkdtempSync(join(tmpdir(), "ubume-manager-record-"));
const manager = new BrowserManager({ kind: "browser", mode: "headless", headedSupported: false, status: "available", executablePath, reason: "" });

const mask = (text: string) =>
  text.replaceAll(base, "{site}").replaceAll(other, "{other}").replaceAll(dead, "{dead}")
    .replaceAll(`127.0.0.1:${port}`, "{host}").replaceAll(home, "{home}");

// The elements of the last answer that had any, and the references seen before.
const latest = new Map<string, string>();
const older = new Map<string, string>();
const record: unknown[] = [];
let calls = 0;
for (const step of steps) {
  const session = step.session ?? "first";
  const real = JSON.parse(
    JSON.stringify(step.args ?? step.approval, (_, value) => {
      if (typeof value !== "string") return value;
      return value
        .replace(/\{ref:(.*)\}/, (_, name) => latest.get(name) ?? "e998")
        .replace(/\{old:(.*)\}/, (_, name) => older.get(name) ?? "e998")
        .replaceAll("{site}", base).replaceAll("{other}", other).replaceAll("{dead}", dead);
    }),
  );
  let answer: any;
  if (step.tool) {
    const timeout = new AbortController();
    answer = await manager.execute(
      { sessionId: session, callId: String(++calls), tool: step.tool, arguments: real },
      { dshHome: home, networkAccess: step.network === true, signal: timeout.signal },
    );
    if (answer.ok && answer.value.elements) {
      for (const [name, id] of latest) older.set(name, id);
      latest.clear();
      for (const element of answer.value.elements) if (element.element) latest.set(element.name, element.element);
    }
    if (answer.ok && answer.value.image) {
      answer.value.image.attachmentId = "{id}";
      answer.value.image.bytes = 0;
      answer.value.artifactPath = "{path}";
    }
  } else {
    try {
      answer = await manager.approvalState(session, real, step.typing === true, new AbortController().signal);
    } catch {
      answer = { refused: true };
    }
    if (answer.identity) answer.identity = mask(answer.identity);
  }
  // A Rust string cannot hold half an emoji (DIVERGENCES.md, entry 4).
  const whole = JSON.stringify(answer, (_, value) => (typeof value === "string" ? value.replace(/\p{Surrogate}/gu, "") : value));
  record.push({ ...step, answer: JSON.parse(mask(whole)) });
  process.stdout.write(`${record.length} ${step.tool ?? "approval"} ${JSON.stringify(answer).slice(0, 150)}\n`);
}
await manager.shutdown();
for (const each of [server, server6]) {
  each.closeAllConnections();
  each.close();
}
rmSync(home, { recursive: true, force: true });

// Links as the element list shows them. Asked of Node, which the reference runs under: Bun's
// `URL` reads some of them differently.
const random = rng(20261222);
const pieces = [
  "", "/", "//", "\\", "\\\\", ".", "..", "./", "../", "%2e", "%2E%2e", "a", "b c", "é", "漢", "😀", "?", "#", "&", "=", ":", "@", "[", "]",
  "http:", "https:", "HTTP:", "ftp:", "file:", "mailto:", "data:", "about:", "javascript:", "ws:", "x-y+z.1:", "1:", "localhost", "127.0.0.1", "[::1]", ":80", ":8080", " ", "\t", "\n", "%", "%zz", "xn--", "A.EXAMPLE",
];
const bases = [
  "http://127.0.0.1:4000/", "http://127.0.0.1:4000/a/b/c?d=1#e", "https://example.invalid/dir/", "http://localhost/x", "about:blank",
  "chrome-error://chromewebdata/", "data:text/html,x", "http://[::1]:5/p/q",
];
const asked = Array.from({ length: 4000 }, () => {
  const page = pick(random, bases);
  return [page, Array.from({ length: int(random, 0, 6) }, () => pick(random, pieces)).join("")];
});
const reader = `
  import { readFileSync } from "node:fs";
  const { safeBrowserUrl } = await import(${JSON.stringify(pathToFileURL(oracle("bin/ubume-local-browser-tools.js")).href)});
  console.log(JSON.stringify(JSON.parse(readFileSync(0, "utf8")).map(([page, href]) => {
    try { return [page, href, safeBrowserUrl(new URL(href, page).href)]; } catch { return [page, href, null]; }
  })));`;
const node = spawnSync("node", ["--input-type=module", "-e", reader], { input: JSON.stringify(asked), encoding: "utf8", maxBuffer: 1 << 26 });
if (node.status !== 0) throw new Error(node.stderr);
const links: [string, string, string | null][] = JSON.parse(node.stdout);

writeGolden("agent", "browser_manager.json", { site, steps: record, links });

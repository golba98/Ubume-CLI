// Holds `crates/ubume-agent/src/browser/page` against Playwright's injected script, in the
// Chromium of UBUME_TEST_CHROMIUM, headless, on pages served from loopback.
//
//   bun parity/agent/browser_page.ts            records the goldens from Playwright
//   bun parity/agent/browser_page.ts --check    runs the pages with page.js too and compares
//   ... --only <part of a page name>            a few pages, without writing goldens
//
// `record` is one sequence of calls, made through Playwright or through page.js. A replay has
// to keep that order for each fresh load: element references are numbered as they are first
// seen. Screenshots are compared by --check only; their pixels depend on the machine.
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { inflateSync } from "node:zlib";
import { load, REPO, writeGolden } from "../lib.ts";
import { randomPage } from "./browser_page_random.ts";

const CHECK = process.argv.includes("--check");
const ONLY = process.argv.includes("--only") ? process.argv[process.argv.indexOf("--only") + 1] : undefined;
const RANDOM_PAGES = 320;
const PAGES = join(REPO, "golden/agent/browser_pages");
const SOURCE_DIR = join(REPO, "crates/ubume-agent/src/browser/page");

const executablePath = process.env.UBUME_TEST_CHROMIUM;
if (!executablePath) throw new Error("Set UBUME_TEST_CHROMIUM to a Chromium executable.");

// The same join as `mod.rs` makes, read from its list.
function pageSource(): string {
  const module = readFileSync(join(SOURCE_DIR, "mod.rs"), "utf8");
  const files = [...module.matchAll(/include_str!\("([^"]+)"\)/g)].map((m) => readFileSync(join(SOURCE_DIR, m[1] as string), "utf8"));
  return `(options) => {\n${files.join("")}}`;
}
const SOURCE = pageSource();

const { chromium } = await load("node_modules/playwright/index.mjs");

const server = Bun.serve({
  hostname: "127.0.0.1",
  port: 0,
  fetch(request) {
    const name = decodeURIComponent(new URL(request.url).pathname.slice(1));
    const random = /^random-(\d+)\.html$/.exec(name);
    let body: string;
    if (random) body = randomPage(Number(random[1]));
    else if (/^[\w-]+\.html$/.test(name)) body = readFileSync(join(PAGES, name), "utf8");
    else return new Response("", { status: 404 });
    return new Response(body, { headers: { "content-type": "text/html; charset=utf-8" } });
  },
});

// ---------------------------------------------------------------------------
// Functions that run in the page. They are the same for both sides.

// A path that names one element, through shadow roots. A form can have controls named like
// DOM properties, so they are read from the prototypes.
const DESCRIBE = `function describe(element) {
  const read = (proto, name, of) => Object.getOwnPropertyDescriptor(proto, name).get.call(of);
  const path = [];
  for (let node = element; node && read(Node.prototype, "nodeType", node) === 1;) {
    const parent = read(Node.prototype, "parentNode", node);
    let index = 0;
    for (let before = node; before = read(Node.prototype, "previousSibling", before);) index++;
    path.unshift(read(Node.prototype, "nodeName", node).toLowerCase() + ":" + index);
    if (parent && read(Node.prototype, "nodeType", parent) === 11) { path.unshift("#shadow"); node = parent.host; }
    else node = parent;
  }
  return path.join("/");
}`;

// A plain loop: a page may have replaced the array methods of its own world.
const DESCRIBE_ALL = `(elements) => { ${DESCRIBE}; const out = []; for (const e of elements) out.push(describe(e)); return out; }`;

// What a page looks like after an action, and the texts worth asking for.
const DUMP = `(() => {
  ${DESCRIBE}
  const elements = [];
  const walk = (root) => { const all = root === document ? Document.prototype.querySelectorAll : DocumentFragment.prototype.querySelectorAll;
    for (const e of all.call(root, "*")) {
      elements.push(e);
      const shadow = e instanceof Element ? Object.getOwnPropertyDescriptor(Element.prototype, "shadowRoot").get.call(e) : null;
      if (shadow) walk(shadow);
    } };
  walk(document);
  let active = document.activeElement;
  while (active && active.shadowRoot && active.shadowRoot.activeElement) active = active.shadowRoot.activeElement;
  const attribute = (e, name) => Element.prototype.getAttribute.call(e, name);
  const content = (e) => Object.getOwnPropertyDescriptor(Node.prototype, "textContent").get.call(e);
  const fields = [];
  for (const e of elements) {
    if (e instanceof HTMLInputElement) fields.push([describe(e), e.value, e.checked, attribute(e, "style")]);
    else if (e instanceof HTMLTextAreaElement) fields.push([describe(e), e.value, attribute(e, "style")]);
    else if (e instanceof HTMLSelectElement) fields.push([describe(e), [...e.options].map((o) => o.selected)]);
    else if (e instanceof Element && Element.prototype.hasAttribute.call(e, "contenteditable")) fields.push([describe(e), content(e), attribute(e, "style")]);
  }
  const texts = [];
  for (const e of elements) {
    if (Element.prototype.closest.call(e, "head,script,style")) continue;
    const text = (content(e) || "").replace(/[\\u200b\\u00ad]/g, "").trim().replace(/\\s+/g, " ");
    if (text && text.length < 80 && !texts.includes(text)) texts.push(text);
  }
  return {
    log: document.documentElement.getAttribute("data-log"),
    active: active ? describe(active) : null,
    selected: String(getSelection()),
    range: active && typeof active.selectionStart === "number" ? [active.selectionStart, active.selectionEnd] : null,
    fields,
    texts,
    probe: document.getElementById("probe")?.textContent ?? "{}",
  };
})()`;

// ---------------------------------------------------------------------------

type Json = any;
type Session = { page: Json; context: Json; cdp: Json; seqs: Map<string, number> };

async function open(browser: Json, name: string): Promise<Session> {
  const context = await browser.newContext({ viewport: { width: 1280, height: 720 } });
  const page = await context.newPage();
  const cdp = await context.newCDPSession(page);
  // Frames are numbered in the order they attach, as Playwright numbers them.
  const seqs = new Map<string, number>();
  let next = 1;
  await cdp.send("Page.enable");
  await cdp.send("DOM.enable");
  cdp.on("Page.frameAttached", (event: Json) => seqs.set(event.frameId, next++));
  await page.goto(`http://127.0.0.1:${server.port}/${name}.html`, { waitUntil: "load" });
  await page.waitForTimeout(30);
  return { page, context, cdp, seqs };
}

type Frame = { id: string; world?: number; script?: string };

async function frameList(session: Session): Promise<Frame[]> {
  const { frameTree } = await session.cdp.send("Page.getFrameTree");
  const out: Frame[] = [];
  const walk = (tree: Json) => {
    out.push({ id: tree.frame.id });
    (tree.childFrames ?? []).forEach(walk);
  };
  walk(frameTree);
  // `page.frames()` lists them in the order they attached.
  return out.sort((a, b) => (session.seqs.get(a.id) ?? 0) - (session.seqs.get(b.id) ?? 0));
}

async function isolatedWorld(session: Session, frameId: string): Promise<number> {
  const { executionContextId } = await session.cdp.send("Page.createIsolatedWorld", { frameId, worldName: "check" });
  return executionContextId;
}

async function evaluateIn(session: Session, contextId: number, expression: string, byValue = true): Promise<Json> {
  const { result, exceptionDetails } = await session.cdp.send("Runtime.evaluate", { expression, contextId, returnByValue: byValue, awaitPromise: true });
  if (exceptionDetails) throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.text);
  return byValue ? result.value : result.objectId;
}

async function dumps(session: Session): Promise<Json[]> {
  const out = [];
  for (const frame of await frameList(session)) out.push(await evaluateIn(session, await isolatedWorld(session, frame.id), DUMP));
  return out;
}

// ---------------------------------------------------------------------------
// The two sides

type Selector = { css?: string; role?: string; name?: string; text?: string; ariaRef?: string };
type Action = [string, string, ...Json[]];

interface Driver {
  snapshot(frame: number, element: number | null, depth: number | undefined): Promise<Json>;
  query(frame: number, selector: Selector): Promise<Json>;
  states(frame: number, element: number): Promise<Json>;
  act(action: Action): Promise<Json>;
  screenshot(masks: string[]): Promise<Buffer>;
}

const ACTION_TIMEOUT = 700;
const firstLine = (error: unknown) => String((error as Error).message ?? error).split("\n")[0] as string;

function playwright(session: Session): Driver {
  const frame = (index: number) => session.page.frames()[index];
  const locator = (index: number, selector: Selector) =>
    selector.css !== undefined ? frame(index).locator(`css=${selector.css}`)
    : selector.role !== undefined ? frame(index).getByRole(selector.role, { name: selector.name, exact: true })
    : selector.text !== undefined ? frame(index).getByText(selector.text, { exact: true })
    : frame(index).locator(`aria-ref=${selector.ariaRef}`);
  return {
    async snapshot(index, element, depth) {
      const root = element === null ? frame(index).locator("body") : frame(index).locator("css=*").nth(element);
      try {
        return await root.ariaSnapshotJSON({ mode: "ai", depth, timeout: 3000 });
      } catch {
        return "error";
      }
    },
    async query(index, selector) {
      try {
        const found = locator(index, selector);
        const one = (0, eval)(`(element) => { ${DESCRIBE}; return describe(element); }`);
        // `evaluateAll` looks from the page's own world, which has taken no snapshot and which a
        // hostile page can break; counting and resolving one look from the utility world.
        if (selector.ariaRef === undefined) {
          try {
            return await found.evaluateAll((0, eval)(DESCRIBE_ALL));
          } catch {
            // Falls through to one element at a time.
          }
        }
        const out = [];
        for (let i = 0, count = await found.count(); i < count; i += 1) out.push(await found.nth(i).evaluate(one, undefined, { timeout: 3000 }));
        return out;
      } catch (error) {
        if (process.env.DEBUG_PW) console.error(selector, firstLine(error));
        return "error";
      }
    },
    async states(index, element) {
      const one = frame(index).locator("css=*").nth(element);
      const out = [];
      for (const method of ["isVisible", "isEnabled", "isEditable", "isChecked"]) {
        try {
          out.push(await one[method]({ timeout: 3000 }));
        } catch (error) {
          if (process.env.DEBUG_PW) console.error(method, element, (error as Error).message.slice(0, 600));
          out.push("error");
        }
      }
      return out;
    },
    async act([kind, css, argument, index]) {
      const target = frame(index ?? 0).locator(`css=${css}`);
      const options = { timeout: ACTION_TIMEOUT };
      try {
        if (kind === "click") await target.click(options);
        else if (kind === "hover") await target.hover(options);
        else if (kind === "fill") await target.fill(argument, options);
        else if (kind === "select") return { values: await target.selectOption(argument, options) };
        else if (kind === "selectText") await target.selectText(options);
        else if (kind === "focus") await target.focus(options);
        else if (kind === "type") await target.pressSequentially(argument, options);
        else if (kind === "press") await target.press(argument, options);
        return "done";
      } catch (error) {
        const message = (error as Error).message;
        const covered = /- (.*) intercepts pointer events/.exec(message);
        if (covered) return { covered: covered[1] };
        return (error as Error).name === "TimeoutError" ? "timeout" : "error";
      }
    },
    screenshot(masks) {
      const mask = session.page.frames().flatMap((f: Json) => masks.map((css) => f.locator(`css=${css}`)));
      return session.page.screenshot({ type: "png", scale: "css", animations: "disabled", mask });
    },
  };
}

async function pageScript(session: Session): Promise<Driver> {
  const { cdp } = session;
  const frames = await frameList(session);

  // The script object of one frame, made on first use as the engine makes it.
  const script = async (frame: Frame) => {
    if (!frame.script) {
      frame.world = await isolatedWorld(session, frame.id);
      frame.script = await evaluateIn(session, frame.world, `(${SOURCE})(${JSON.stringify({ frame: session.seqs.get(frame.id) ?? 0 })})`, false);
    }
    return frame.script as string;
  };
  const call = async (objectId: string, fn: string, args: Json[] = [], byValue = true) => {
    const { result, exceptionDetails } = await cdp.send("Runtime.callFunctionOn", {
      objectId,
      functionDeclaration: fn,
      arguments: args.map((arg) => (arg && arg.objectId ? { objectId: arg.objectId } : { value: arg })),
      returnByValue: byValue,
      awaitPromise: true,
    });
    if (exceptionDetails) throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.text);
    return byValue ? result.value : result;
  };
  const run = async (frame: Frame, fn: string, args: Json[] = [], byValue = true) => call(await script(frame), fn, args, byValue);

  const element = async (frame: Frame, css: string, index = 0) => {
    const found = await run(frame, `function(css, i) { return this.query({ css })[i]; }`, [css, index], false);
    if (!found.objectId) throw new Error(`no element ${css} ${index}`);
    return { objectId: found.objectId as string };
  };
  const childFrame = async (objectId: string) => {
    const { node } = await cdp.send("DOM.describeNode", { objectId });
    return frames.find((f) => f.id === node.frameId);
  };

  // Playwright's server merges the frames inside a snapshot this way.
  const merged = async (frame: Frame, root: { objectId: string }, depth: number | undefined): Promise<Json> => {
    const taken = await run(frame, `function(node, depth) { return this.ariaSnapshotJSON(node, { mode: "ai", depth }); }`, [root, depth]);
    const rendered = taken.iframeRefs.filter((ref: string) => ref in taken.iframeDepths);
    const children = new Map<string, Json>();
    for (const ref of rendered) {
      const childDepth = depth ? depth - taken.iframeDepths[ref] - 1 : undefined;
      try {
        const iframe = await run(frame, `function(ariaRef) { return this.query({ ariaRef })[0]; }`, [ref], false);
        const child = (await childFrame(iframe.objectId)) as Frame;
        children.set(ref, await merged(child, await element(child, "body,frameset"), childDepth));
      } catch {
        children.set(ref, []);
      }
    }
    const merge = (node: Json) => {
      if (typeof node === "string") return;
      if (node.role === "iframe" && typeof node.ref === "string") {
        if (children.get(node.ref)?.length) node.children = children.get(node.ref);
        return;
      }
      (node.children || []).forEach(merge);
    };
    taken.json.forEach(merge);
    return taken.json;
  };

  const key = async (type: string, name: string, extra: Json = {}) => cdp.send("Input.dispatchKeyEvent", { type, key: name, ...extra });
  const press = async (name: string) => {
    const known: Record<string, Json> = {
      Enter: { code: "Enter", windowsVirtualKeyCode: 13, text: "\r" },
      Space: { code: "Space", windowsVirtualKeyCode: 32, text: " " },
      Tab: { code: "Tab", windowsVirtualKeyCode: 9 },
      Delete: { code: "Delete", windowsVirtualKeyCode: 46 },
    };
    const extra = known[name] ?? { text: name };
    const label = name === "Space" ? " " : name;
    await key(extra.text ? "keyDown" : "rawKeyDown", label, extra);
    await key("keyUp", label, { ...extra, text: undefined });
  };

  const mouse = (type: string, x: number, y: number, more: Json = {}) => cdp.send("Input.dispatchMouseEvent", { type, x, y, ...more });

  // Checks, then retries until the deadline, as Playwright's server does.
  const retry = async (attempt: () => Promise<Json>) => {
    const end = Date.now() + ACTION_TIMEOUT;
    let covered: Json;
    for (;;) {
      const result = await attempt();
      if (result?.covered) covered ??= result;
      else if (result !== undefined) return result;
      if (Date.now() > end) return covered ?? "timeout";
      await Bun.sleep(60);
    }
  };

  const pointer = async (frame: Frame, index: number, target: { objectId: string }, kind: "click" | "hover") => {
    const states = kind === "click" ? ["visible", "enabled", "stable"] : ["visible", "stable"];
    if (await run(frame, `function(node, states) { return this.checkElementStates(node, states); }`, [target, states])) return;
    try {
      await cdp.send("DOM.scrollIntoViewIfNeeded", target);
    } catch {
      return;
    }
    const { quads } = await cdp.send("DOM.getContentQuads", target);
    if (!quads.length) return;
    const quad = quads[0];
    const middle = (from: number) => Math.round(((quad[from] + quad[from + 2] + quad[from + 4] + quad[from + 6]) / 4) * 100) / 100;
    const point = { x: middle(0), y: middle(1) };
    let inside = point;
    if (index > 0) {
      // One frame deep: hit the <iframe> from outside, then the element from inside.
      const top = frames[0] as Frame;
      const found = await run(top, `function() { return this.query({ css: "iframe" })[0]; }`, [], false);
      const outer = { objectId: found.objectId };
      const box = await call(outer.objectId, `function() { const b = this.getBoundingClientRect(); return { x: b.x, y: b.y }; }`);
      const style = await run(top, `function(iframe) { return this.describeIFrameStyle(iframe); }`, [outer]);
      inside = { x: point.x - box.x - style.left, y: point.y - box.y - style.top };
      const seen = await run(top, `function(point, node) { return this.expectHitTarget(point, node); }`, [point, outer]);
      if (seen !== "done") return { covered: seen.hitTargetDescription };
    }
    const handle = await run(frame, `function(node, action, point) { return this.setupHitTargetInterceptor(node, action, point, false); }`, [target, kind === "click" ? "mouse" : "hover", inside], false);
    if (handle.type === "string") return handle.value.startsWith("error:") ? undefined : { covered: handle.value };
    await mouse("mouseMoved", point.x, point.y);
    if (kind === "click") {
      await mouse("mousePressed", point.x, point.y, { button: "left", buttons: 1, clickCount: 1 });
      await mouse("mouseReleased", point.x, point.y, { button: "left", clickCount: 1 });
    }
    const hit = await call(handle.objectId, `function() { return this.stop(); }`);
    return hit === "done" ? "done" : { covered: hit.hitTargetDescription };
  };

  return {
    async snapshot(index, at, depth) {
      const frame = frames[index] as Frame;
      try {
        return await merged(frame, await element(frame, at === null ? "body" : "*", at ?? 0), depth);
      } catch (error) {
        if (at !== null) console.error(firstLine(error));
        return "error";
      }
    },
    async query(index, selector) {
      try {
        return await run(frames[index] as Frame, `function(selector) { ${DESCRIBE}; return this.query(selector).map(describe); }`, [selector]);
      } catch {
        return "error";
      }
    },
    async states(index, at) {
      const frame = frames[index] as Frame;
      const target = await element(frame, "*", at);
      const out = [];
      for (const state of ["visible", "enabled", "editable", "checked"]) {
        try {
          const result = await run(frame, `function(node, state) { return this.elementState(node, state); }`, [target, state]);
          out.push(result.received === "error:notconnected" ? "error" : result.matches);
        } catch {
          out.push("error");
        }
      }
      return out;
    },
    async act([kind, css, argument, index]) {
      const frame = frames[index ?? 0] as Frame;
      const method = (fn: string, ...args: Json[]) => run(frame, fn, args);
      try {
        return await retry(async () => {
          const target = await element(frame, css);
          if (kind === "click" || kind === "hover") return pointer(frame, index ?? 0, target, kind);
          const ready = async (states: string[]) => !(await method(`function(node, states) { return this.checkElementStates(node, states); }`, target, states));
          if (kind === "fill") {
            if (!(await ready(["visible", "enabled", "editable"]))) return;
            const result = await method(`function(node, value) { return this.fill(node, value); }`, target, argument);
            if (result === "needsinput") {
              if (argument) await cdp.send("Input.insertText", { text: argument });
              else await press("Delete");
            }
            return "done";
          }
          if (kind === "select") {
            if (!(await ready(["visible", "enabled"]))) return;
            const result = await method(`function(node, wanted) { return this.selectOptions(node, wanted); }`, target, argument);
            return typeof result === "string" ? undefined : { values: result };
          }
          if (kind === "selectText") {
            if (!(await ready(["visible"]))) return;
            await method(`function(node) { return this.selectText(node); }`, target);
            return "done";
          }
          await method(`function(node, reset) { return this.focusNode(node, reset); }`, target, kind !== "focus");
          if (kind === "type") for (const char of argument) await press(char);
          if (kind === "press") await press(argument);
          return "done";
        });
      } catch {
        return "error";
      }
    },
    async screenshot(masks) {
      for (const frame of frames) await run(frame, `function() { this.freezeAnimations(); return document.fonts.ready.then(() => true); }`);
      for (const frame of frames) {
        for (const css of masks) await run(frame, `function(css) { this.maskElements(this.query({ css }), "#F0F"); }`, [css]);
      }
      const { data } = await cdp.send("Page.captureScreenshot", { format: "png", captureBeyondViewport: false });
      for (const frame of frames) await run(frame, `function() { this.unmask(); this.thawAnimations(); }`);
      return Buffer.from(data, "base64");
    },
  };
}

// ---------------------------------------------------------------------------
// The record of one page

const BASE_CSS = ["*", "div span", "body > *", ":not(div) > span", "button, a, input", "li:has(a), div:has(button)"];

async function record(browser: Json, name: string, make: (s: Session) => Driver | Promise<Driver>, limits: { queries: number }) {
  let session = await open(browser, name);
  let driver = await make(session);
  const first = await dumps(session);
  const probe = JSON.parse(first[0]?.probe ?? "{}") as { css?: string[]; act?: Action[]; shot?: string[] };
  const out: Json = { page: name, frames: [] };
  for (const [index, dump] of first.entries()) {
    const frame: Json = { full: await driver.snapshot(index, null, undefined), depth8: await driver.snapshot(index, null, 8) };
    const refs = [...new Set(JSON.stringify(frame.full).match(/"ref":"(?:f\d+)?e\d+"/g) ?? [])].map((m) => m.slice(7, -1));
    const all = (await driver.query(index, { css: "*" })) as string[];
    // A frame's own references only: those of the frames inside it are asked there.
    const prefix = refs[0]?.replace(/e\d+$/, "") ?? "";
    frame.refs = [];
    for (const ref of refs.filter((r) => r.replace(/e\d+$/, "") === prefix).slice(0, 60)) frame.refs.push([ref, await driver.query(index, { ariaRef: ref })]);

    const pairs = new Map<string, [string, string]>();
    const collect = (node: Json) => {
      if (typeof node !== "object" || !node) return;
      if (node.role && node.role !== "text" && node.role !== "iframe") pairs.set(JSON.stringify([node.role, node.name ?? ""]), [node.role, node.name ?? ""]);
      (node.children ?? []).forEach(collect);
    };
    (Array.isArray(frame.full) ? frame.full : []).forEach(collect);

    frame.elements = [];
    for (let at = 0; at < all.length; at += 1) {
      if (/(^|\/)(head|meta|title|style|script):/.test(all[at] as string)) continue;
      const snap = await driver.snapshot(index, at, 1);
      (Array.isArray(snap) ? snap : []).forEach(collect);
      frame.elements.push({ at: all[at], snap, states: await driver.states(index, at) });
    }

    frame.queries = [];
    const ask = async (selector: Selector) => frame.queries.push([selector, await driver.query(index, selector)]);
    for (const css of [...BASE_CSS, ...(index === 0 ? (probe.css ?? []) : [])]) await ask({ css });
    for (const [role, wanted] of [...pairs.values()].slice(0, limits.queries)) await ask({ role, name: wanted });
    for (const role of ["button", "link", "textbox", "generic", "heading", "listitem"]) await ask({ role, name: "" });
    for (const text of (dump.texts as string[]).slice(0, limits.queries)) await ask({ text });
    out.frames.push(frame);
  }
  await session.context.close();

  if (probe.act) {
    out.actions = [];
    for (const action of probe.act) {
      // Each action starts from a fresh load.
      session = await open(browser, name);
      driver = await make(session);
      const result = await driver.act(action);
      await session.page.waitForTimeout(20);
      const after = (await dumps(session)).map(({ texts: _texts, probe: _probe, ...state }) => state);
      out.actions.push({ action, result, after });
      await session.context.close();
    }
  }
  if (name === "frame-clicks") {
    out.actions = [];
    for (const action of [["click", "#in", null, 1], ["fill", "#f", "in a frame", 1]] as Action[]) {
      session = await open(browser, name);
      driver = await make(session);
      const result = await driver.act(action);
      const after = (await dumps(session)).map(({ texts: _texts, probe: _probe, ...state }) => state);
      out.actions.push({ action, result, after });
      await session.context.close();
    }
  }
  if (CHECK && probe.shot) {
    session = await open(browser, name);
    driver = await make(session);
    out.shot = pixels(await driver.screenshot(probe.shot));
    out.afterShot = (await dumps(session)).map((dump) => dump.fields);
    await session.context.close();
  }
  return out;
}

// The pixels of a Chromium PNG (8 bits, RGB or RGBA, no interlace), as a hash per row.
function pixels(png: Buffer): string[] {
  const width = png.readUInt32BE(16);
  const channels = png[25] === 6 ? 4 : 3;
  const chunks: Buffer[] = [];
  for (let at = 8; at < png.length; at += png.readUInt32BE(at) + 12) {
    if (png.toString("latin1", at + 4, at + 8) === "IDAT") chunks.push(png.subarray(at + 8, at + 8 + png.readUInt32BE(at)));
  }
  const data = inflateSync(Buffer.concat(chunks));
  const stride = width * channels;
  let above = Buffer.alloc(stride);
  const rows: string[] = [];
  for (let at = 0; at < data.length; at += stride + 1) {
    const filter = data[at] as number;
    const row = Buffer.from(data.subarray(at + 1, at + 1 + stride));
    for (let x = 0; x < stride; x += 1) {
      const a = x >= channels ? (row[x - channels] as number) : 0;
      const b = above[x] as number;
      const c = x >= channels ? (above[x - channels] as number) : 0;
      let add = 0;
      if (filter === 1) add = a;
      else if (filter === 2) add = b;
      else if (filter === 3) add = (a + b) >> 1;
      else if (filter === 4) {
        const p = a + b - c;
        const [da, db, dc] = [Math.abs(p - a), Math.abs(p - b), Math.abs(p - c)];
        add = da <= db && da <= dc ? a : db <= dc ? b : c;
      }
      row[x] = ((row[x] as number) + add) & 255;
    }
    above = row;
    rows.push(Bun.hash(row).toString(36));
  }
  return rows;
}

// Where two records first differ, or undefined.
function difference(ours: Json, theirs: Json, path: string): string | undefined {
  if (JSON.stringify(ours) === JSON.stringify(theirs)) return;
  if (ours && theirs && typeof ours === "object" && typeof theirs === "object") {
    for (const key of new Set([...Object.keys(theirs), ...Object.keys(ours)])) {
      const found = difference(ours[key], theirs[key], `${path}.${key}`);
      if (found) return found;
    }
  }
  return `${path}\n  Playwright: ${JSON.stringify(theirs)?.slice(0, 1500)}\n  page.js:    ${JSON.stringify(ours)?.slice(0, 1500)}`;
}

// ---------------------------------------------------------------------------

const written = readdirSync(PAGES).filter((f) => f.endsWith(".html")).map((f) => f.slice(0, -5)).sort();
const names = [...written, ...Array.from({ length: RANDOM_PAGES }, (_, i) => `random-${i}`)].filter((n) => !ONLY || n.includes(ONLY));
const browser = await chromium.launch({ executablePath, headless: true });
const golden: Json[] = [];
const randomGolden: Json[] = [];
let failed = false;
try {
  let done = 0;
  for (const name of names) {
    const random = name.startsWith("random-");
    const limits = { queries: random ? 8 : 40 };
    const theirs = await record(browser, name, playwright, limits);
    if (CHECK) {
      const ours = await record(browser, name, pageScript, limits);
      const found = difference(ours, theirs, name);
      if (found) {
        console.error(found);
        failed = true;
        break;
      }
    }
    delete theirs.shot;
    delete theirs.afterShot;
    if (random) randomGolden.push({ html: randomPage(Number(name.slice(7))), ...theirs });
    else golden.push(theirs);
    done += 1;
    if (done % 25 === 0) console.log(`${done}/${names.length}`);
  }
  if (!failed) console.log(`${done} pages${CHECK ? ", no difference" : ""}`);
} finally {
  await browser.close();
  server.stop(true);
}
if (failed) process.exit(1);
if (!CHECK && !ONLY) {
  writeGolden("agent", "browser_page.json", golden);
  writeGolden("agent", "browser_page_random.json", randomGolden);
}

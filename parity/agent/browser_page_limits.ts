// What the goldens cannot hold: a page too large to record, and the time a selector takes.
// Generates the pages, asks Playwright and page.js, and exits 1 on a failure. Writes nothing.
//
//   UBUME_TEST_CHROMIUM=... bun parity/agent/browser_page_limits.ts
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { load, REPO } from "../lib.ts";

const executablePath = process.env.UBUME_TEST_CHROMIUM;
if (!executablePath) throw new Error("Set UBUME_TEST_CHROMIUM to a Chromium executable.");

const SOURCE_DIR = join(REPO, "crates/ubume-agent/src/browser/page");
const files = [...readFileSync(join(SOURCE_DIR, "mod.rs"), "utf8").matchAll(/include_str!\("([^"]+)"\)/g)];
const SOURCE = `(options) => {\n${files.map((m) => readFileSync(join(SOURCE_DIR, m[1] as string), "utf8")).join("")}}`;

const { chromium } = await load("node_modules/playwright/index.mjs");
const browser = await chromium.launch({ executablePath, headless: true });
let failures = 0;
const check = (what: string, ok: boolean, detail: string) => {
  console.log(`${ok ? "ok  " : "FAIL"} ${what}: ${detail}`);
  if (!ok) failures += 1;
};

async function fresh(build: string) {
  const page = await browser.newPage();
  await page.setContent("<!doctype html><body>");
  await page.evaluate(build);
  await page.evaluate(`window.script = (${SOURCE})({ frame: 0 })`);
  return page;
}

try {
  // A pseudo-element's content of thirty million characters, made in the page.
  {
    const page = await fresh(`(() => {
      const style = document.head.appendChild(document.createElement("style"));
      style.textContent = 'button::before { content: "' + "a".repeat(30_000_000) + '" }';
      document.body.innerHTML = "<button>b</button>";
    })()`);
    const lengths = (json: unknown) => JSON.stringify((json as { name?: string; text?: string }[]).map((n) => [n.name?.length, n.text?.length]));
    let ours: string;
    try {
      ours = lengths(await page.evaluate("script.ariaSnapshotJSON(document.body).json"));
    } catch (error) {
      ours = String((error as Error).message).split("\n")[0] as string;
    }
    const theirs = lengths(await page.locator("body").ariaSnapshotJSON({ mode: "ai", timeout: 60_000 }));
    check("30,000,000 characters of content", ours === theirs, `page.js ${ours}, Playwright ${theirs}`);
    await page.close();
  }

  // Selectors that ask the same question over and over.
  const slow: [string, string, string][] = [
    ["layout selector on 3000 divs", `document.body.innerHTML = "<button>b</button>" + "<div>d</div>".repeat(3000)`, "div:near(button)"],
    ["mixed combinators on deep nesting", `document.body.innerHTML = "<div>".repeat(150) + "</div>".repeat(150)`, "p > div div > div div > div div"],
  ];
  for (const [what, build, css] of slow) {
    const page = await fresh(build);
    const timed = async (run: () => Promise<number>) => {
      const start = performance.now();
      const count = await run();
      return { count, ms: Math.round(performance.now() - start) };
    };
    const theirs = await timed(() => page.locator(`css=${css}`).count());
    const ours = await timed(() => page.evaluate((css: string) => (window as any).script.query({ css }).length, css));
    check(what, ours.count === theirs.count && ours.ms < theirs.ms * 4 + 150, `page.js ${ours.count} in ${ours.ms} ms, Playwright ${theirs.count} in ${theirs.ms} ms`);
    await page.close();
  }
} finally {
  await browser.close();
}
process.exit(failures ? 1 : 0);

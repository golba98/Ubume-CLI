// Installs a packed Ubume the way `ubume update` does and tries it.
//
//   node npm/smoke.mjs <package.tgz>
//
// Everything happens in a temporary folder. No provider is called: the local agent talks to a
// server in this script. The package needs no other package and, once installed, no Node: only
// its launcher is a script.

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, symlinkSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { delimiter, dirname, join, resolve } from "node:path";

const tarball = resolve(process.argv[2] ?? "");
const windows = process.platform === "win32";
const root = realpathSync(mkdtempSync(join(tmpdir(), "ubume-smoke-")));
const at = (...names) => join(root, ...names);
for (const name of ["home", "data", "plans", "codex", "claude", "gemini", "vibe", "work", "bin", "prefix"]) mkdirSync(at(name));
const bin = windows ? at("prefix") : at("prefix", "bin");
const packageFolder = windows ? at("prefix", "node_modules", "ubume") : at("prefix", "lib", "node_modules", "ubume");
// Only Node itself is made reachable: its folder can hold provider tools.
if (!windows) symlinkSync(process.execPath, at("bin", "node"));

const system = windows
  ? Object.fromEntries(["SystemRoot", "SystemDrive", "ComSpec", "PATHEXT", "windir", "NUMBER_OF_PROCESSORS", "PROCESSOR_ARCHITECTURE"].map((name) => [name, process.env[name] ?? ""]))
  : {};
const env = {
  ...system,
  PATH: windows
    ? [bin, dirname(process.execPath), join(process.env.SystemRoot, "System32"), process.env.SystemRoot].join(delimiter)
    : [bin, at("bin"), "/usr/bin", "/bin"].join(delimiter),
  HOME: at("home"),
  USERPROFILE: at("home"),
  APPDATA: at("home", "AppData", "Roaming"),
  LOCALAPPDATA: at("home", "AppData", "Local"),
  TMPDIR: root,
  TEMP: root,
  TMP: root,
  TERM: "xterm-256color",
  UBUME_DATA_DIR: at("data"),
  UBUME_PLAN_DIR: at("plans"),
  CODEX_HOME: at("codex"),
  CLAUDE_CONFIG_DIR: at("claude"),
  GEMINI_CLI_HOME: at("gemini"),
  VIBE_HOME: at("vibe"),
  UBUME_BROWSER_ENABLED: "0",
  UBUME_UPDATE_DIST_TAGS_URL: "http://127.0.0.1:9/",
  NO_PROXY: "127.0.0.1,localhost,::1",
};

/** Starts a program and collects what it writes. */
function start(program, args, options = {}) {
  const child = spawn(program, args, { env, cwd: at("work"), stdio: ["ignore", "pipe", "pipe"], ...options });
  const output = { stdout: "", stderr: "" };
  child.stdout.on("data", (chunk) => { output.stdout += chunk; });
  child.stderr.on("data", (chunk) => { output.stderr += chunk; });
  const ended = new Promise((done, failed) => {
    child.on("error", failed);
    child.on("close", (code, signal) => done({ code, signal, ...output }));
  });
  return { child, ended };
}
const entry = join(packageFolder, "bin", "ubume.js");
const ubume = (...args) => start(process.execPath, [entry, ...args]);
/** The command npm put on the path, which users type. */
const command = (...args) => windows
  ? start(`"${join(bin, "ubume.cmd")}"`, args, { shell: true })
  : start(join(bin, "ubume"), args);

function install() {
  const args = ["install", "-g", "--prefix", at("prefix"), tarball, "--prefer-online", "--legacy-peer-deps", "--no-audit", "--no-fund"];
  return start(windows ? "npm.cmd" : "npm", windows ? args.map((arg) => `"${arg}"`) : args, { env: process.env, shell: windows });
}

let release = () => {};
let waiting = () => {};
const asked = new Promise((done) => { waiting = done; });
const server = createServer((request, response) => {
  const json = (value) => response.writeHead(200, { "Content-Type": "application/json" }).end(JSON.stringify(value));
  let body = "";
  request.on("data", (chunk) => { body += chunk; });
  request.on("end", async () => {
    if (request.url.startsWith("/api/v1/")) {
      return json({ models: [{ type: "llm", key: "fixture", capabilities: { trained_for_tool_use: false }, loaded_instances: [{ id: "fixture", config: { context_length: 32768 } }] }] });
    }
    if (request.url.endsWith("/models")) return json({ data: [{ id: "fixture" }] });
    if (!request.url.endsWith("/chat/completions")) return response.writeHead(404).end();
    if (body.includes("wait for the update")) {
      waiting();
      await new Promise((done) => { release = done; });
    }
    response.writeHead(200, { "Content-Type": "text/event-stream" });
    response.write('data: {"choices":[{"delta":{"content":"The package works"},"finish_reason":null}]}\n\n');
    response.end('data: {"choices":[{"delta":{},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n');
  });
});

async function check(name, run) {
  const from = performance.now();
  await run();
  console.log(`ok   ${name} (${Math.round(performance.now() - from)} ms)`);
}
const answered = (result) => {
  assert.equal(result.code, 0, `${result.stdout}\n${result.stderr}`);
  assert.equal(JSON.parse(result.stdout).data.text.trim(), "The package works");
};
const ask = (prompt) => ubume("exec", "--json", "--provider", "local", "--model", "fixture", "--prompt", prompt);

const limit = setTimeout(() => { console.error("The smoke test took more than 15 minutes."); process.exit(1); }, 900_000);
try {
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  env.UBUME_LOCAL_BASE_URL = `http://127.0.0.1:${server.address().port}/v1`;

  await check("npm installs the package", async () => {
    const result = await install().ended;
    assert.equal(result.code, 0, `${result.stdout}\n${result.stderr}`);
  });
  let version;
  await check("the installed command reports its version", async () => {
    const result = await command("--version").ended;
    assert.equal(result.code, 0, result.stderr);
    version = result.stdout.trim();
    assert.match(version, /\d+\.\d+\.\d+/);
    assert.equal(version, JSON.parse(readFileSync(join(packageFolder, "package.json"), "utf8")).version);
    assert.equal(result.stderr, "");
  });
  await check("a wrong folder ends with code 2", async () => {
    const result = await command("--cwd", at("missing"), "status").ended;
    assert.equal(result.code, 2, `${result.stdout}\n${result.stderr}`);
    assert.match(result.stderr, /Invalid --cwd/);
  });
  await check("the status command answers as JSON", async () => {
    const result = await command("status", "--json").ended;
    assert.equal(JSON.parse(result.stdout).ok, true, `${result.stdout}\n${result.stderr}`);
  });
  if (!windows) {
    await check("an older Node, which cannot hand over, starts it too", async () => {
      const without = ["--import", "data:text/javascript,delete process.execve", entry];
      const shown = await start(process.execPath, [...without, "--version"]).ended;
      assert.equal(shown.stdout.trim(), version);
      const wrong = await start(process.execPath, [...without, "--cwd", at("missing"), "status"]).ended;
      assert.equal(wrong.code, 2);
    });
  }
  await check("the local agent answers", async () => answered(await ask("Hi").ended));
  await check("the program itself needs neither Node nor other packages", async () => {
    assert.equal(existsSync(join(packageFolder, "node_modules")), false);
    const vendor = join(packageFolder, "vendor");
    const system = `${process.platform}-${process.arch}`;
    const folder = readdirSync(vendor).find((name) => name === system) ?? "win32-x64";
    const program = join(vendor, folder, windows ? "ubume.exe" : "ubume");
    const alone = { ...env, PATH: windows ? join(process.env.SystemRoot, "System32") : at("empty") };
    if (!windows) mkdirSync(at("empty"));
    answered(await start(program, ["exec", "--json", "--provider", "local", "--model", "fixture", "--prompt", "Hi"], { env: alone }).ended);
  });
  await check("the package can be updated while Ubume runs", async () => {
    const running = ask("wait for the update");
    await Promise.race([asked, running.ended.then((result) => assert.fail(`ended early: ${result.stdout}\n${result.stderr}`))]);
    const result = await install().ended;
    release();
    const finished = await running.ended;
    assert.equal(result.code, 0, `${result.stdout}\n${result.stderr}`);
    answered(finished);
    assert.equal((await command("--version").ended).stdout.trim(), version);
  });
  console.log(`${version} works on ${process.platform}-${process.arch}`);
} finally {
  clearTimeout(limit);
  release();
  server.closeAllConnections();
  server.close();
  rmSync(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 500 });
}

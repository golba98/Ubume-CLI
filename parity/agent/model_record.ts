/**
 * Runs the reference's model stack for the cases `model.ts` writes on standard input, and prints
 * what it sent and which chunks it handed over. It runs under Node, as the harness does, so that
 * transport errors read as they do there.
 */
import { readFileSync } from "node:fs";
import { createServer } from "node:http";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

const input = JSON.parse(readFileSync(0, "utf8"));
const load = (path: string) => import(pathToFileURL(join(input.oracle, path)).href);
const { Context } = await load("node_modules/@deepseek-ai/cordis/lib/index.js");
const llm = await load("node_modules/@deepseek-ai/dsh-llm/lib/index.js");
const piAi = await load("node_modules/@deepseek-ai/dsh-llm-pi-ai/lib/index.js");
const policy = await load("bin/ubume-local-llm-policy.js");

/** The headers a model server acts on. The product's name differs by design. */
const HEADERS = ["authorization", "x-api-key", "anthropic-version", "anthropic-beta",
  "anthropic-dangerous-direct-browser-access", "x-app", "content-type", "accept"];

// The case being answered. One runs at a time.
let current: any;
let sent: any;
let requestSeen: () => void = () => {};
const sleep = (ms: number) => new Promise((done) => setTimeout(done, ms));

const server = createServer((request, response) => {
  const chunks: Buffer[] = [];
  request.on("data", (chunk) => chunks.push(chunk));
  request.on("end", async () => {
    sent = {
      path: request.url,
      headers: Object.fromEntries(HEADERS.flatMap((name) =>
        request.headers[name] === undefined ? [] : [[name, request.headers[name]]])),
      body: Buffer.concat(chunks).toString("utf8"),
    };
    requestSeen();
    const answer = current.answer;
    if (answer.ending === "silent") return;
    if (answer.ending === "hangup") return response.destroy();
    response.writeHead(answer.status, { "content-type": answer.contentType, connection: "close" });
    response.flushHeaders();
    const filler = Array.from({ length: answer.filler ?? 0 }, () => Buffer.alloc(1024 * 1024 - 1, "x").toString("base64"));
    for (const piece of [...answer.pieces, ...filler]) {
      response.write(Buffer.from(piece, "base64"));
      await sleep(answer.gap ?? 4);
    }
    if (answer.ending === "drop") response.destroy();
    else if (answer.ending !== "stall") response.end();
  });
});
await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
const origin = `http://127.0.0.1:${(server.address() as any).port}`;

const contexts = new Map<string, any>();
async function contextFor(config: any) {
  const key = JSON.stringify(config);
  const known = contexts.get(key);
  if (known) return known;
  const ctx = new Context();
  await ctx.plugin(llm.LlmRuntime);
  const attachments = {
    imageHostPath: () => undefined,
    readImageRequest: async (ref: any) => {
      const image = current.images[ref.attachmentId];
      const data = Buffer.from(image.data, "base64");
      return { data, bytes: data.length, mediaType: image.mediaType, width: image.width, height: image.height };
    },
  };
  ctx.provide("attachments", attachments);
  const baseURL = origin + config.path;
  const openai = config.protocol === "openai-completions";
  const inputs = config.vision ? ["text", "image"] : ["text"];
  await ctx.plugin(piAi, { providers: { "ubume-local": {
    displayName: "Ubume Local",
    apiKeyEnv: "UBUME_DSH_API_KEY",
    api: config.protocol,
    baseURL,
    ...(openai ? { compat: { supportsDeveloperRole: false, maxTokensField: "max_tokens" } } : {}),
    defaultContextWindow: config.contextWindow,
    defaultMaxTokens: config.maxTokens,
    defaultInput: inputs,
    ...(config.reasoningEffort ? { reasoning: config.reasoningEffort } : {}),
    streamIdleTimeoutMs: 300000,
    models: [{
      id: config.model, name: config.model, contextWindow: config.contextWindow,
      maxTokens: config.maxTokens, input: inputs,
      ...(config.reasoningEffort ? {
        reasoningEfforts: { low: "low", medium: "medium", high: "high" },
        ...(openai ? { compat: { thinkingFormat: "openai" } } : {}),
      } : {}),
    }],
  } } });
  ctx.on("llm/stream", (options: any, next: any) => policy.guardLocalStream(options, next, {
    streaming: config.streaming, tools: config.tools, baseUrl: baseURL, apiKey: config.apiKey,
    contextWindow: config.contextWindow, maxTokens: config.maxTokens,
  }));
  contexts.set(key, ctx);
  return ctx;
}

const results = [];
for (const testCase of input.cases) {
  current = testCase;
  sent = undefined;
  const { config, request, cancel } = testCase;
  process.env.UBUME_DSH_API_KEY = config.apiKey;
  const ctx = await contextFor(config);
  const chunks: unknown[] = [];
  const controller = new AbortController();
  requestSeen = () => { if (cancel === "before-headers") setTimeout(() => controller.abort(), 20); };
  if (cancel === "start") controller.abort();
  try {
    const prepared = await ctx.llm.prepareCall({
      provider: "ubume-local", model: config.model,
      ...(request.maxTokens === undefined ? {} : { maxTokens: request.maxTokens }),
    });
    const resolved = request.purpose === "compaction"
      ? { provider: "ubume-local", model: config.model, maxTokens: request.maxTokens, purpose: "compaction" }
      : prepared.config;
    const options = {
      ...resolved,
      messages: request.messages,
      ...(request.system === undefined ? {} : { system: request.system }),
      ...(request.tools.length ? { tools: request.tools } : {}),
      sessionId: "session",
      signal: controller.signal,
    };
    const stream = request.purpose === "compaction" ? ctx.llm.stream(options) : prepared.stream(options);
    for await (const chunk of stream) {
      chunks.push(chunk);
      if (typeof cancel === "number" && chunks.length === cancel) controller.abort();
      if (cancel === "end" && (chunk as any).type === "finish") controller.abort();
    }
  } catch (error) {
    chunks.push({ type: "thrown", message: String((error as Error)?.message ?? error) });
  }
  results.push({ sent: sent ?? null, chunks });
}
server.closeAllConnections();
server.close();
process.stdout.write(JSON.stringify({ origin, results }), () => process.exit(0));

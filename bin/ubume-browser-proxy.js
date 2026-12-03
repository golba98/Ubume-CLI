/**
 * Loopback-only HTTP proxy that sits between Chromium and the network.
 *
 * Why a proxy at all: Chromium routes *every* HTTP(S)/WebSocket request through
 * this server, including requests reached by redirects. Playwright's page
 * routing alone skips some redirect hops, which would leave holes in the
 * network policy.
 *
 * Security invariants (do not weaken):
 *   - The proxy listens on 127.0.0.1 only and Chromium's proxy bypass list is
 *     `<-loopback>`, so loopback sites stay direct and everything else must
 *     come through here.
 *   - Every forwarded URL is checked with the caller-supplied `allowed`
 *     predicate (network access OR loopback). Denials are 403 for both plain
 *     requests and CONNECT/upgrade tunnels.
 *   - Proxy-authorization/proxy-connection headers are stripped; tunnel
 *     requests with embedded credentials are refused.
 *   - Every socket is tracked and destroyed on close so `close()` cannot leak
 *     an open connection.
 */

import { randomBytes, timingSafeEqual } from "node:crypto";
import { lookup } from "node:dns/promises";
import { createServer, request as httpRequest } from "node:http";
import { connect, isIP } from "node:net";
import { isLoopbackIp, isLoopbackUrl, isPrivateOrMetadataIp } from "./ubume-browser-url.js";

const UPSTREAM_TIMEOUT_MS = 30_000;
const HEADER_TOKEN_RE = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;

function constantTimeEquals(a, b) {
  const bufA = Buffer.from(a, "utf8");
  const bufB = Buffer.from(b, "utf8");
  if (bufA.length !== bufB.length) return false;
  return timingSafeEqual(bufA, bufB);
}

function isAuthorizedProxyRequest(request, expectedToken) {
  const raw = request.headers["proxy-authorization"];
  if (typeof raw !== "string" || !raw.startsWith("Basic ")) return false;
  return constantTimeEquals(raw.slice(6).trim(), expectedToken);
}

/** Strips hop-by-hop proxy headers before forwarding an upstream request. */
function sanitizedRequestHeaders(request) {
  const headers = { ...request.headers };
  delete headers["proxy-authorization"];
  delete headers["proxy-connection"];
  return headers;
}

function parsePort(url, defaultPort) {
  const port = url.port ? Number(url.port) : defaultPort;
  return Number.isInteger(port) && port >= 1 && port <= 65535 ? port : null;
}

/**
 * Resolves the target host once and enforces SSRF / DNS-rebinding / self-loop rules.
 * Returns `{ address, family }` on success, or `null` when denied.
 */
async function resolvePermittedUpstream(url, port, proxyPort) {
  const rawHost = url.hostname.replace(/^\[|\]$/g, "");
  if (!rawHost) return null;
  const hostIsLoopback = isLoopbackUrl(url.href);
  if (port === proxyPort && (hostIsLoopback || isLoopbackIp(rawHost))) return null;

  let records;
  if (isIP(rawHost)) {
    records = [{ address: rawHost, family: isIP(rawHost) }];
  } else {
    try {
      records = await lookup(rawHost, { all: true });
    } catch {
      return null;
    }
  }
  if (!Array.isArray(records) || records.length === 0) return null;

  for (const entry of records) {
    if (port === proxyPort && isLoopbackIp(entry.address)) return null;
    if (!hostIsLoopback && (isLoopbackIp(entry.address) || isPrivateOrMetadataIp(entry.address))) {
      return null;
    }
  }
  return records[0];
}

/**
 * Handles one plain HTTP request: authenticate proxy, admit URL, resolve DNS once,
 * forward upstream with sanitized headers, and destroy the upstream socket on close.
 */
async function handleHttpRequest(request, response, allowed, expectedToken, proxyPort) {
  if (!isAuthorizedProxyRequest(request, expectedToken)) {
    response.writeHead(407, { "Proxy-Authenticate": 'Basic realm="ubume-browser"' });
    response.end("Proxy authentication required.");
    return;
  }
  let url;
  try { url = new URL(request.url); } catch { response.writeHead(400); response.end(); return; }
  const port = parsePort(url, 80);
  if (url.protocol !== "http:" || url.username || url.password || port === null || !allowed(url.href)) {
    response.writeHead(403);
    response.end("Browser network access denied.");
    return;
  }
  const resolved = await resolvePermittedUpstream(url, port, proxyPort);
  if (!resolved) {
    response.writeHead(403);
    response.end("Browser network access denied.");
    return;
  }
  const headers = sanitizedRequestHeaders(request);
  headers.host = url.host;
  const upstream = httpRequest(
    {
      host: resolved.address,
      family: resolved.family,
      port,
      path: `${url.pathname}${url.search}`,
      method: request.method,
      headers,
      agent: false,
    },
    (result) => {
      response.writeHead(result.statusCode ?? 502, result.headers);
      result.pipe(response);
    },
  );
  upstream.setTimeout(UPSTREAM_TIMEOUT_MS, () => upstream.destroy());
  upstream.on("error", () => {
    if (!response.headersSent) response.writeHead(502);
    response.end("Local browser server unavailable.");
  });
  request.on("aborted", () => upstream.destroy());
  response.on("close", () => upstream.destroy());
  request.pipe(upstream);
}

function hasCrLf(value) {
  return /[\r\n\0]/.test(String(value));
}

/**
 * Handles one tunnel: an HTTPS CONNECT or a WebSocket upgrade. Authenticates the proxy,
 * admits only policy-allowed URLs without embedded credentials, blocks SSRF/rebinding/CRLF,
 * and pipes sockets together until close/error.
 */
async function handleTunnel(request, client, head, websocket, allowed, sockets, expectedToken, proxyPort) {
  if (!isAuthorizedProxyRequest(request, expectedToken)) {
    client.end("HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"ubume-browser\"\r\nConnection: close\r\n\r\n");
    return;
  }
  let url;
  try { url = new URL(websocket ? request.url : `http://${request.url}`); } catch { client.destroy(); return; }
  const validProtocol = websocket ? ["ws:", "wss:", "http:", "https:"].includes(url.protocol) : url.protocol === "http:";
  const defaultPort = websocket ? (url.protocol === "wss:" || url.protocol === "https:" ? 443 : 80) : 443;
  const port = parsePort(url, defaultPort);
  if (!validProtocol || !allowed(url.href) || url.username || url.password || port === null) {
    client.end("HTTP/1.1 403 Forbidden\r\nConnection: close\r\n\r\n");
    return;
  }
  if (websocket) {
    if (hasCrLf(request.method) || hasCrLf(url.pathname) || hasCrLf(url.search)) {
      client.destroy();
      return;
    }
    for (const [key, value] of Object.entries(request.headers)) {
      if (!HEADER_TOKEN_RE.test(key) || (Array.isArray(value) ? value.some(hasCrLf) : hasCrLf(value))) {
        client.destroy();
        return;
      }
    }
  }
  const resolved = await resolvePermittedUpstream(url, port, proxyPort);
  if (!resolved) {
    client.end("HTTP/1.1 403 Forbidden\r\nConnection: close\r\n\r\n");
    return;
  }
  if (client.destroyed) return;
  const upstream = connect({ host: resolved.address, family: resolved.family, port });
  sockets.add(upstream);
  upstream.on("close", () => sockets.delete(upstream));
  upstream.setTimeout(UPSTREAM_TIMEOUT_MS, () => upstream.destroy());
  upstream.on("error", () => client.destroy());
  client.on("error", () => upstream.destroy());
  client.on("close", () => upstream.destroy());
  upstream.once("connect", () => {
    if (websocket) {
      const headers = Object.entries(request.headers)
        .filter(([key]) => !key.startsWith("proxy-"))
        .map(([key, value]) => `${key}: ${Array.isArray(value) ? value.join(", ") : value}`)
        .join("\r\n");
      upstream.write(`${request.method} ${url.pathname}${url.search} HTTP/1.1\r\n${headers}\r\n\r\n`);
    } else {
      client.write("HTTP/1.1 200 Connection Established\r\n\r\n");
    }
    if (head.length) upstream.write(head);
    client.pipe(upstream);
    upstream.pipe(client);
  });
}

/**
 * Starts the authenticated proxy on an ephemeral loopback port. Returns
 * `{ url, username, password, close }`; `close()` destroys every tracked socket
 * (open tunnels included) and then closes the server.
 */
export async function createBrowserProxy(allowed) {
  const username = randomBytes(16).toString("hex");
  const password = randomBytes(16).toString("hex");
  const expectedToken = Buffer.from(`${username}:${password}`, "utf8").toString("base64");
  const sockets = new Set();
  let proxyPort = 0;
  const server = createServer((request, response) => {
    void handleHttpRequest(request, response, allowed, expectedToken, proxyPort);
  });
  server.on("connection", (socket) => {
    sockets.add(socket);
    socket.on("close", () => sockets.delete(socket));
  });
  server.on("connect", (request, socket, head) => {
    void handleTunnel(request, socket, head, false, allowed, sockets, expectedToken, proxyPort);
  });
  server.on("upgrade", (request, socket, head) => {
    void handleTunnel(request, socket, head, true, allowed, sockets, expectedToken, proxyPort);
  });
  server.on("clientError", (_error, socket) => socket.destroy());
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  proxyPort = server.address().port;
  return {
    url: `http://127.0.0.1:${proxyPort}`,
    username,
    password,
    close: async () => {
      for (const socket of sockets) socket.destroy();
      await new Promise((resolve) => server.close(resolve));
    },
  };
}

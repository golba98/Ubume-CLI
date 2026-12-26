/**
 * Shared pieces of the Local runtime parity scripts: a raw loopback HTTP server that answers
 * from a per-step script and records every request the reference sends, and the helpers that
 * replace the server's port in recorded text so goldens do not depend on it.
 *
 * Requests go over the network, as in the app, because the runtime's `fetch` reads an empty or
 * byte-order-marked body differently from a `Response` built in memory.
 */
import { createHmac } from "node:crypto";
import { type Server, type Socket, createServer } from "node:net";

/** One scripted answer. `drop` sends the head and part of the body, then closes the socket. */
export interface Reply {
  status: number;
  body?: string;
  contentType?: string;
  location?: string;
  mode?: "complete" | "drop";
}

/** How the identity endpoint answers: a proof computed from the request's nonce, or not. */
export interface IdentityReply {
  identity: "valid" | "wrong" | "upper" | "short" | "missing" | "number";
  status?: number;
  secretHex: string;
}

export type Route = Reply | IdentityReply | (Reply | IdentityReply)[];

/** A request the server saw: method, `http://<host header><path>`, and the Authorization header. */
export interface Recorded {
  method: string;
  url: string;
  authorization: string | null;
}

function reason(status: number): string {
  return (
    {
      200: "OK",
      201: "Created",
      204: "No Content",
      301: "Moved Permanently",
      302: "Found",
      307: "Temporary Redirect",
      400: "Bad Request",
      401: "Unauthorized",
      403: "Forbidden",
      404: "Not Found",
      405: "Method Not Allowed",
      429: "Too Many Requests",
      500: "Internal Server Error",
      501: "Not Implemented",
      502: "Bad Gateway",
      503: "Service Unavailable",
    } as Record<number, string>
  )[status] ?? "Status";
}

function hmacProof(secretHex: string, nonce: Buffer, port: string): string {
  return createHmac("sha256", Buffer.from(secretHex, "hex"))
    .update(Buffer.concat([nonce, Buffer.from(`|127.0.0.1|${port}`)]))
    .digest("hex");
}

function identityBody(reply: IdentityReply, nonce: Buffer, port: string): string {
  const proof = hmacProof(reply.secretHex, nonce, port);
  switch (reply.identity) {
    case "valid":
      return JSON.stringify({ proof });
    case "upper":
      return JSON.stringify({ proof: proof.toUpperCase() });
    case "wrong":
      return JSON.stringify({ proof: "ab".repeat(32) });
    case "short":
      return JSON.stringify({ proof: proof.slice(0, 62) });
    case "missing":
      return JSON.stringify({ other: proof });
    case "number":
      return JSON.stringify({ proof: 7 });
  }
}

/** Decodes the identity nonce as the reference sends it: base64 with `-` and `_`, padded. */
function decodeNonce(value: string): Buffer | null {
  const standard = value.replace(/-/g, "+").replace(/_/g, "/");
  if (!/^[A-Za-z0-9+/]{43}=$/.test(standard)) return null;
  const bytes = Buffer.from(standard, "base64");
  return bytes.length === 32 ? bytes : null;
}

export interface FakeServer {
  port: number;
  closedPort: number;
  setRoutes(routes: Record<string, Route>): void;
  take(): Recorded[];
  close(): Promise<void>;
}

/** Starts the scripted server on every loopback address, and finds a port nothing listens on. */
export async function startServer(): Promise<FakeServer> {
  let routes: Record<string, Route> = {};
  const served = new Map<string, number>();
  let recorded: Recorded[] = [];
  const sockets = new Set<Socket>();
  const server: Server = createServer((socket) => {
    sockets.add(socket);
    socket.on("close", () => sockets.delete(socket));
    let buffer = Buffer.alloc(0);
    socket.on("data", (data) => {
      buffer = Buffer.concat([buffer, data]);
      const end = buffer.indexOf("\r\n\r\n");
      if (end < 0) return;
      const head = buffer.subarray(0, end).toString("latin1");
      buffer = Buffer.alloc(0);
      const [first, ...lines] = head.split("\r\n");
      const [method, target] = (first ?? "").split(" ");
      const headers = new Map<string, string>();
      for (const line of lines) {
        const colon = line.indexOf(":");
        if (colon > 0) headers.set(line.slice(0, colon).trim().toLowerCase(), line.slice(colon + 1).trim());
      }
      const url = new URL(target ?? "/", "http://placeholder");
      const nonceText = url.searchParams.get("nonce");
      const nonce = nonceText === null ? null : decodeNonce(nonceText);
      const shownPath =
        nonceText !== null && nonce ? `${url.pathname}?nonce=<NONCE>` : (target ?? "");
      recorded.push({
        method: method ?? "",
        url: `http://${headers.get("host") ?? ""}${shownPath}`,
        authorization: headers.get("authorization") ?? null,
      });
      const key = url.pathname;
      const route = routes[key];
      const count = served.get(key) ?? 0;
      served.set(key, count + 1);
      const chosen = Array.isArray(route) ? route[Math.min(count, route.length - 1)] : route;
      let reply: Reply;
      if (!chosen) reply = { status: 404 };
      else if ("identity" in chosen) {
        const port = String((socket.address() as { port: number }).port);
        reply = {
          status: chosen.status ?? 200,
          contentType: "application/json",
          body: nonce ? identityBody(chosen, nonce, port) : "{}",
        };
      } else reply = chosen;
      const body = Buffer.from(reply.body ?? "", "utf8");
      let text = `HTTP/1.1 ${reply.status} ${reason(reply.status)}\r\nConnection: close\r\n`;
      if (reply.contentType) text += `Content-Type: ${reply.contentType}\r\n`;
      if (reply.location) text += `Location: ${reply.location}\r\n`;
      if (reply.mode === "drop") {
        text += `Content-Length: ${body.length + 64}\r\n\r\n`;
        socket.write(Buffer.concat([Buffer.from(text, "latin1"), body]), () => socket.destroy());
        return;
      }
      text += `Content-Length: ${body.length}\r\n\r\n`;
      socket.end(Buffer.concat([Buffer.from(text, "latin1"), body]));
    });
    socket.on("error", () => {});
  });
  await new Promise<void>((resolve) => server.listen(0, "::", resolve));
  const port = (server.address() as { port: number }).port;
  const probe = createServer();
  await new Promise<void>((resolve) => probe.listen(0, "127.0.0.1", resolve));
  const closedPort = (probe.address() as { port: number }).port;
  await new Promise<void>((resolve) => probe.close(() => resolve()));
  return {
    port,
    closedPort,
    setRoutes(next) {
      routes = next;
      served.clear();
    },
    take() {
      const taken = recorded;
      recorded = [];
      return taken;
    },
    close: () =>
      new Promise<void>((resolve) => {
        for (const socket of sockets) socket.destroy();
        server.close(() => resolve());
      }),
  };
}

/** Puts `{PORT}` and `{CLOSED}` back in place of the real port numbers, everywhere in a value. */
export function unport<T>(value: T, server: FakeServer): T {
  const text = JSON.stringify(value);
  if (text === undefined) return value;
  const replaced = text
    .replaceAll(`:${server.port}`, ":{PORT}")
    .replaceAll(`:${server.closedPort}`, ":{CLOSED}")
    .replaceAll(`|${server.port}`, "|{PORT}");
  return JSON.parse(replaced) as T;
}

/** Fills `{PORT}` and `{CLOSED}` in with the real port numbers, everywhere in a value. */
export function report<T>(value: T, server: FakeServer): T {
  const text = JSON.stringify(value);
  if (text === undefined) return value;
  return JSON.parse(
    text.replaceAll("{PORT}", String(server.port)).replaceAll("{CLOSED}", String(server.closedPort)),
  ) as T;
}

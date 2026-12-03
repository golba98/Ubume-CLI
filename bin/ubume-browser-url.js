/**
 * URL admission policy for the browser tools.
 *
 * Every URL a model wants to open passes through `browserUrl` before any
 * browser interaction happens. The rules are security invariants, not advice:
 *
 *   1. Only absolute HTTP(S) URLs are accepted — no other schemes, no relative
 *      references, no embedded credentials (user:pass@host).
 *   2. Without network access, only loopback destinations are allowed
 *      (localhost, [::1], 127.0.0.0/8). Everything else is denied with
 *      BROWSER_NETWORK_DENIED before a browser process is involved.
 *
 * `isLoopbackUrl` is also reused at runtime: the proxy, page routing and the
 * post-action redirect check all re-verify loopback on every request, because
 * a navigation can redirect anywhere.
 */

export class BrowserToolError extends Error {
  code;
  constructor(code, message) {
    super(message);
    this.code = code;
  }
}

function fail(code, message) {
  throw new BrowserToolError(code, message);
}

/** True only for HTTP(S)/WS(S) loopback URLs without embedded credentials. */
export function isLoopbackUrl(value) {
  try {
    const parsed = new URL(value);
    if (!["http:", "https:", "ws:", "wss:"].includes(parsed.protocol)) return false;
    if (parsed.username || parsed.password) return false;
    const host = parsed.hostname.toLowerCase();
    return host === "localhost" || host === "[::1]" || /^127\.(?:\d{1,3}\.){2}\d{1,3}$/.test(host);
  } catch {
    return false;
  }
}

function parseIpv4Octets(ip) {
  const parts = ip.split(".");
  if (parts.length !== 4) return null;
  const octets = parts.map((part) => (/^\d{1,3}$/.test(part) ? Number(part) : -1));
  return octets.every((n) => n >= 0 && n <= 255) ? octets : null;
}

function extractMappedIpv4(ip) {
  const lower = ip.toLowerCase();
  if (!lower.startsWith("::ffff:")) return null;
  const rest = lower.slice(7);
  const dotted = parseIpv4Octets(rest);
  if (dotted) return dotted;
  const hexMatch = /^([0-9a-f]{1,4}):([0-9a-f]{1,4})$/.exec(rest);
  if (!hexMatch) return null;
  const hi = parseInt(hexMatch[1], 16);
  const lo = parseInt(hexMatch[2], 16);
  return [(hi >> 8) & 0xff, hi & 0xff, (lo >> 8) & 0xff, lo & 0xff];
}

/** True when `ip` is a loopback address (127.0.0.0/8, ::1, or IPv4-mapped ::ffff:127.x.x.x). */
export function isLoopbackIp(ip) {
  const lower = String(ip ?? "").trim().toLowerCase().replace(/^\[|\]$/g, "");
  if (lower === "::1" || lower === "0:0:0:0:0:0:0:1") return true;
  const v4 = parseIpv4Octets(lower) ?? extractMappedIpv4(lower);
  return v4 !== null && v4[0] === 127;
}

/**
 * True when `ip` belongs to private (RFC1918), link-local/metadata (169.254/16, fe80::/10,
 * fd00:ec2::254), CGNAT (100.64/10), unspecified (0/8, ::), or ULA (fc00::/7) ranges.
 */
export function isPrivateOrMetadataIp(ip) {
  const lower = String(ip ?? "").trim().toLowerCase().replace(/^\[|\]$/g, "");
  if (!lower) return true;
  const v4 = parseIpv4Octets(lower) ?? extractMappedIpv4(lower);
  if (v4) {
    const [a, b] = v4;
    if (a === 0) return true; // 0.0.0.0/8
    if (a === 10) return true; // 10.0.0.0/8
    if (a === 100 && b >= 64 && b <= 127) return true; // 100.64.0.0/10
    if (a === 127) return true; // 127.0.0.0/8
    if (a === 169 && b === 254) return true; // 169.254.0.0/16 (cloud metadata)
    if (a === 172 && b >= 16 && b <= 31) return true; // 172.16.0.0/12
    if (a === 192 && b === 168) return true; // 192.168.0.0/16
    return false;
  }
  const zoneStripped = lower.split("%")[0];
  if (zoneStripped === "::" || zoneStripped === "::1" || zoneStripped === "0:0:0:0:0:0:0:0") return true;
  const firstSegment = parseInt(zoneStripped.split(":")[0] || "0", 16);
  if (!Number.isNaN(firstSegment)) {
    if ((firstSegment & 0xfe00) === 0xfc00) return true; // fc00::/7 ULA (includes fd00:ec2::254)
    if ((firstSegment & 0xffc0) === 0xfe80) return true; // fe80::/10 link-local
  }
  return false;
}

/**
 * Validates and normalizes an HTTP(S) URL the model wants to visit.
 * Returns the href string; throws BrowserToolError (BROWSER_INVALID_URL /
 * BROWSER_NETWORK_DENIED) when the URL is not admissible.
 */
export function browserUrl(value, networkAccess) {
  let url;
  try {
    url = new URL(String(value));
  } catch {
    return fail("BROWSER_INVALID_URL", "Provide an absolute HTTP(S) URL, for example http://localhost:3000.");
  }
  if (!["http:", "https:"].includes(url.protocol) || url.username || url.password)
    fail("BROWSER_INVALID_URL", "Only HTTP(S) URLs without embedded credentials are accepted.");
  if (!networkAccess && !isLoopbackUrl(url.href))
    fail("BROWSER_NETWORK_DENIED", "External browser access is disabled. Enable Ubume network access; localhost remains available.");
  return url.href;
}

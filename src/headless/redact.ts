/**
 * Secret redaction for everything the headless commands print.
 *
 * Every JSON envelope, human-readable result and redirected stderr stream passes through
 * {@link redact} before it reaches the terminal, so configuration dumps and provider
 * diagnostics can be pasted into bug reports safely.
 */
import type { ProviderWorkspaceConfig } from "../core/providerLauncher/types.js";
import { sanitizeTerminalOutput } from "../core/terminal/terminalSanitize.js";

const SECRET_ENV_NAME = /(?:KEY|TOKEN|PASSWORD|SECRET|CREDENTIAL)/i;
const SECRET_FIELD_NAME =
  /api[_-]?key|authorization|set-cookie|cookie|password|secret|credential|(?:access|refresh|auth|bearer|id)[_-]?token|private[_-]?key|client[_-]?secret|^token$/i;
const URL_CREDENTIALS = /([a-z][a-z0-9+.-]*:\/\/)([^/\s@]+)@/gi;
const BEARER_AUTH_HEADER = /(\b(?:Bearer|Basic|Token)\s+)[A-Za-z0-9._~+/=-]{6,}/gi;
const PEM_PRIVATE_KEY =
  /-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----/g;
const KNOWN_API_KEY_PREFIX =
  /\b(?:sk-(?:proj-|ant-|live-|test-)?[A-Za-z0-9_-]{12,}|gh[pousr]_[A-Za-z0-9]{16,}|github_pat_[A-Za-z0-9_]{20,}|AIza[0-9A-Za-z_-]{20,}|AKIA[0-9A-Z]{16}|ASIA[0-9A-Z]{16}|xox[baprs]-[0-9A-Za-z-]{10,})\b/g;
const SECRET_QUERY_PARAM =
  /([?&](?:api[_-]?key|token|access_token|refresh_token|auth|secret|password|key|sig|signature|x-amz-credential|x-amz-signature)=)[^&#\s]+/gi;
/** Shorter values are too likely to collide with ordinary text to replace blindly. */
const MIN_SECRET_LENGTH = 4;

function maskUrlCredentials(_match: string, scheme: string, userinfo: string): string {
  if (/^(?:ssh|git\+ssh):\/\/$/i.test(scheme) && userinfo === "git") {
    return `${scheme}${userinfo}@`;
  }
  return `${scheme}[redacted]@`;
}

/**
 * Returns a deep copy of `value` with secrets replaced by `[redacted]`.
 *
 * - Object fields whose *name* looks secret (`apiKey`, `authorization`, …) are replaced.
 * - Strings are terminal-sanitised, then URL credentials, auth headers, PEM blocks, API key
 *   prefixes, and secret query parameters are masked, and known secret values are replaced.
 * - Known secret values are `extraSecrets` plus the values of environment variables whose
 *   names contain KEY/TOKEN/PASSWORD/SECRET/CREDENTIAL. The environment is read on every
 *   call, so redaction tracks the current process.
 *
 * Non-string primitives are returned unchanged. The input is never mutated.
 */
export function redact(value: unknown, extraSecrets: readonly string[] = []): unknown {
  const secrets = [
    ...new Set(
      [
        ...extraSecrets,
        ...Object.entries(process.env)
          .filter(([key]) => SECRET_ENV_NAME.test(key))
          .map(([, val]) => val ?? ""),
      ].filter((text) => text.length >= MIN_SECRET_LENGTH),
    ),
  ].sort((left, right) => right.length - left.length);

  const redactString = (text: string): string => {
    let result = sanitizeTerminalOutput(text)
      .replace(PEM_PRIVATE_KEY, "[redacted]")
      .replace(BEARER_AUTH_HEADER, "$1[redacted]")
      .replace(KNOWN_API_KEY_PREFIX, "[redacted]")
      .replace(URL_CREDENTIALS, maskUrlCredentials)
      .replace(SECRET_QUERY_PARAM, "$1[redacted]");
    for (const secret of secrets) result = result.split(secret).join("[redacted]");
    return result;
  };

  const ancestors = new WeakSet<object>();
  const walk = (item: unknown): unknown => {
    if (typeof item === "string") return redactString(item);
    if (!item || typeof item !== "object") return item;
    if (ancestors.has(item)) return "[circular]";
    ancestors.add(item);
    try {
      if (Array.isArray(item)) return item.map(walk);
      return Object.fromEntries(
        Object.entries(item).map(([key, val]) => [
          key,
          SECRET_FIELD_NAME.test(key) ? "[redacted]" : walk(val),
        ]),
      );
    } finally {
      ancestors.delete(item);
    }
  };

  return walk(value);
}

function collectSecretsFromRecord(
  value: unknown,
  parentKey: string,
  out: string[],
  seen: WeakSet<object>,
): void {
  if (typeof value === "string") {
    if (value.length >= MIN_SECRET_LENGTH && SECRET_FIELD_NAME.test(parentKey)) {
      out.push(value);
    }
    return;
  }
  if (!value || typeof value !== "object") return;
  if (seen.has(value)) return;
  seen.add(value);
  if (Array.isArray(value)) {
    for (const entry of value) collectSecretsFromRecord(entry, parentKey, out, seen);
    return;
  }
  for (const [key, entry] of Object.entries(value)) {
    collectSecretsFromRecord(entry, key, out, seen);
  }
}

/** API keys configured in `providers.json`, which are passed to {@link redact} as extra secrets. */
export function providerSecrets(config: ProviderWorkspaceConfig): string[] {
  const out = Object.values(config.providers ?? {}).flatMap((provider) =>
    provider?.apiKey ? [provider.apiKey] : [],
  );
  if (config.legacyProviderData) {
    collectSecretsFromRecord(config.legacyProviderData, "", out, new WeakSet<object>());
  }
  return [...new Set(out)];
}

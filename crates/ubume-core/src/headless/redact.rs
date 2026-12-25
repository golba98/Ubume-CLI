//! Secret redaction for everything the headless commands print.
//!
//! Every JSON envelope, human-readable result and redirected stderr stream passes through
//! [`redact`] or [`redact_text`] before it reaches the terminal, so configuration dumps and
//! provider diagnostics can be pasted into bug reports safely.

use std::io::Write;
use std::sync::{Arc, LazyLock, Mutex};

use regex::Regex;
use ubume_json::{Object, Value};
use ubume_text::js;
use ubume_text::sanitize::sanitize_terminal_output;

use crate::env::Env;
use crate::headless::command_result::OutputStream;
use crate::provider_launcher::types::ProviderWorkspaceConfig;

/// The characters JavaScript's `\s` matches.
pub(crate) const JS_SPACE: &str = r"\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";

fn pattern(source: &str) -> Regex {
    Regex::new(source).expect("a valid redaction pattern")
}

/// Environment variable names whose values are secrets. Case is ignored for ASCII letters
/// only, as JavaScript's `i` flag does without the `u` flag.
static SECRET_ENV_NAME: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?i-u:KEY|TOKEN|PASSWORD|SECRET|CREDENTIAL)"));
/// Object field names whose values are secrets.
static SECRET_FIELD_NAME: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?i-u:api[_-]?key|authorization|set-cookie|cookie|password|secret|credential|(?:access|refresh|auth|bearer|id)[_-]?token|private[_-]?key|client[_-]?secret|^token$)",
    )
});
/// `userinfo@` after the scheme of any URL.
static URL_CREDENTIALS: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        r"((?i-u:[a-z][a-z0-9+.-]*)://)([^/@{JS_SPACE}]+)@"
    ))
});
/// A `Bearer`, `Basic` or `Token` credential.
static BEARER_AUTH_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        r"((?-u:\b)(?i-u:Bearer|Basic|Token)[{JS_SPACE}]+)[A-Za-z0-9._~+/=-]{{6,}}"
    ))
});
/// A whole PEM private key block.
static PEM_PRIVATE_KEY: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----(?s:.)*?-----END [A-Z0-9 ]*PRIVATE KEY-----")
});
/// Keys recognisable by their prefix.
static KNOWN_API_KEY_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?-u:\b)(?:sk-(?:proj-|ant-|live-|test-)?[A-Za-z0-9_-]{12,}|gh[pousr]_[A-Za-z0-9]{16,}|github_pat_[A-Za-z0-9_]{20,}|AIza[0-9A-Za-z_-]{20,}|AKIA[0-9A-Z]{16}|ASIA[0-9A-Z]{16}|xox[baprs]-[0-9A-Za-z-]{10,})(?-u:\b)",
    )
});
/// A secret query parameter's value.
static SECRET_QUERY_PARAM: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        r"([?&](?i-u:api[_-]?key|token|access_token|refresh_token|auth|secret|password|key|sig|signature|x-amz-credential|x-amz-signature)=)[^&#{JS_SPACE}]+"
    ))
});
/// Shorter values are too likely to collide with ordinary text to replace blindly.
const MIN_SECRET_LENGTH: usize = 4;
/// What a secret is replaced with.
const REDACTED: &str = "[redacted]";

/// Keeps `ssh://git@` (the user name is not a secret there) and masks every other userinfo.
fn mask_url_credentials(scheme: &str, userinfo: &str) -> String {
    let ssh = scheme.eq_ignore_ascii_case("ssh://") || scheme.eq_ignore_ascii_case("git+ssh://");
    if ssh && userinfo == "git" {
        format!("{scheme}{userinfo}@")
    } else {
        format!("{scheme}{REDACTED}@")
    }
}

/// Redacts with one set of known secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redactor {
    secrets: Vec<String>,
}

impl Redactor {
    /// Known secrets are `extra_secrets` plus the values of the environment variables whose
    /// names contain KEY, TOKEN, PASSWORD, SECRET or CREDENTIAL, in that order. Values shorter
    /// than four UTF-16 units are ignored.
    pub fn new<S: AsRef<str>>(extra_secrets: &[S], env: &Env) -> Redactor {
        let mut secrets: Vec<String> = Vec::new();
        for text in extra_secrets
            .iter()
            .map(|secret| secret.as_ref().to_string())
            .chain(
                env.iter()
                    .filter(|(name, _)| SECRET_ENV_NAME.is_match(name))
                    .map(|(_, value)| value.to_string()),
            )
            .filter(|text| js::utf16_len(text) >= MIN_SECRET_LENGTH)
        {
            if !secrets.contains(&text) {
                secrets.push(text);
            }
        }
        // Longest first, so that a secret that is a prefix of another cannot leave the rest
        // of the longer one showing. The sort is stable, as JavaScript's is.
        secrets.sort_by_key(|secret| std::cmp::Reverse(js::utf16_len(secret)));
        Redactor { secrets }
    }

    /// The text terminal-sanitized, with PEM private keys, auth headers, API key prefixes, URL
    /// credentials and secret query parameters masked and every occurrence of a known secret
    /// replaced.
    pub fn text(&self, text: &str) -> String {
        let sanitized = sanitize_terminal_output(text);
        let pem = PEM_PRIVATE_KEY.replace_all(&sanitized, REDACTED);
        let bearer = BEARER_AUTH_HEADER.replace_all(&pem, "${1}[redacted]");
        let prefixed = KNOWN_API_KEY_PREFIX.replace_all(&bearer, REDACTED);
        let urls = URL_CREDENTIALS.replace_all(&prefixed, |captures: &regex::Captures<'_>| {
            mask_url_credentials(&captures[1], &captures[2])
        });
        let mut result = SECRET_QUERY_PARAM
            .replace_all(&urls, "${1}[redacted]")
            .into_owned();
        for secret in &self.secrets {
            if result.contains(secret.as_str()) {
                result = result.replace(secret.as_str(), REDACTED);
            }
        }
        result
    }

    /// A deep copy of `value` with secrets replaced by `[redacted]`: object fields whose name
    /// looks secret (`apiKey`, `authorization`, …) are replaced whole, and strings are
    /// redacted as by [`Redactor::text`]. Other values are returned unchanged.
    pub fn value(&self, value: &Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.text(text)),
            Value::Array(items) => {
                Value::Array(items.iter().map(|item| self.value(item)).collect())
            }
            Value::Object(object) => {
                let mut copy = Object::new();
                for (key, item) in object {
                    let redacted = if SECRET_FIELD_NAME.is_match(key) {
                        Value::String(REDACTED.to_string())
                    } else {
                        self.value(item)
                    };
                    copy.insert(key.clone(), redacted);
                }
                // A JavaScript object lists integer-like keys first, whatever order they
                // were given in.
                ubume_json::js_key_order(&mut copy);
                Value::Object(copy)
            }
            other => other.clone(),
        }
    }
}

/// Returns a deep copy of `value` with secrets replaced by `[redacted]`; see [`Redactor`] for
/// what counts as a secret. The environment is read on every call, so redaction tracks the
/// environment given.
pub fn redact<S: AsRef<str>>(value: &Value, extra_secrets: &[S], env: &Env) -> Value {
    Redactor::new(extra_secrets, env).value(value)
}

/// [`redact`] for a single string.
pub fn redact_text<S: AsRef<str>>(text: &str, extra_secrets: &[S], env: &Env) -> String {
    Redactor::new(extra_secrets, env).text(text)
}

/// The secrets a stream redacts with, which may grow while it is in use.
pub type SharedSecrets = Arc<Mutex<Vec<String>>>;

struct RedactingWriter {
    target: OutputStream,
    secrets: SharedSecrets,
    env: Env,
}

impl Write for RedactingWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let secrets = self
            .secrets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let text = String::from_utf8_lossy(buf);
        self.target.write(&redact_text(&text, &secrets, &self.env));
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A stream that redacts each write with the secrets known at that moment, then writes it to
/// `target`. Redaction is per write: a secret split across two writes is not seen as one.
pub fn redacting_stream(target: OutputStream, secrets: SharedSecrets, env: Env) -> OutputStream {
    OutputStream::new(RedactingWriter {
        target,
        secrets,
        env,
    })
}

/// A string under a secret-looking key, found anywhere inside legacy provider data.
fn collect_secrets_from_record(value: &Value, parent_key: &str, out: &mut Vec<String>) {
    match value {
        Value::String(text) => {
            if js::utf16_len(text) >= MIN_SECRET_LENGTH && SECRET_FIELD_NAME.is_match(parent_key) {
                out.push(text.clone());
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_secrets_from_record(item, parent_key, out);
            }
        }
        Value::Object(object) => {
            for (key, item) in object {
                collect_secrets_from_record(item, key, out);
            }
        }
        _ => {}
    }
}

/// API keys configured in `providers.json`, which are passed to [`redact`] as extra secrets:
/// each provider's key, then the keys of its local backends, then every secret-named string
/// kept in the legacy provider data. Without duplicates, in first-seen order.
pub fn provider_secrets(config: &ProviderWorkspaceConfig) -> Vec<String> {
    let mut out: Vec<String> = config
        .providers
        .iter()
        .flat_map(|providers| providers.values())
        .flat_map(|provider| {
            std::iter::once(provider.api_key.clone()).chain(
                provider
                    .backends
                    .iter()
                    .flat_map(|backends| backends.values())
                    .map(|backend| backend.api_key.clone()),
            )
        })
        .flatten()
        .filter(|key| !key.is_empty())
        .collect();
    if let Some(legacy) = &config.legacy_provider_data {
        for (key, item) in legacy {
            collect_secrets_from_record(item, key, &mut out);
        }
    }
    let mut unique: Vec<String> = Vec::with_capacity(out.len());
    for secret in out {
        if !unique.contains(&secret) {
            unique.push(secret);
        }
    }
    unique
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::Platform;

    #[test]
    fn case_is_ignored_for_ascii_letters_only() {
        assert!(SECRET_ENV_NAME.is_match("my_api_Key"));
        // JavaScript's `i` flag without `u` never folds the Kelvin sign or the long s.
        assert!(!SECRET_ENV_NAME.is_match("\u{212A}EY"));
        assert!(!SECRET_FIELD_NAME.is_match("\u{17F}ecret"));
        assert!(SECRET_FIELD_NAME.is_match("TOKEN"));
        assert!(!SECRET_FIELD_NAME.is_match("tokens"));
        assert!(!SECRET_FIELD_NAME.is_match("token\n"));
    }

    #[test]
    fn javascript_whitespace_ends_url_credentials() {
        let env = Env::new(Platform::Linux);
        let none: [&str; 0] = [];
        assert_eq!(
            redact_text("http://a\u{FEFF}b:c@d", &none, &env),
            "http://a\u{FEFF}b:c@d"
        );
        assert_eq!(
            redact_text("http://a\u{85}b:c@d", &none, &env),
            "http://[redacted]@d"
        );
    }

    #[test]
    fn a_redacting_stream_redacts_each_write_with_the_secrets_known_then() {
        let (target, captured) = OutputStream::capture();
        let secrets: SharedSecrets = Arc::new(Mutex::new(Vec::new()));
        let stream = redacting_stream(target, Arc::clone(&secrets), Env::new(Platform::Linux));
        // Not yet known: written as it is.
        stream.write("one hunter2-secret\n");
        secrets.lock().unwrap().push("hunter2-secret".to_string());
        stream.write("two hunter2-secret\n");
        // A secret split across two writes is not seen as a secret by either: this is how
        // the reference redacts streamed output too, one write at a time.
        stream.write("three hunter2-");
        stream.write("secret\n");
        assert_eq!(
            captured.text(),
            "one hunter2-secret\ntwo [redacted]\nthree hunter2-secret\n"
        );
    }

    #[test]
    fn secrets_that_look_like_other_secrets_are_still_hidden_whole() {
        let env = Env::new(Platform::Linux);
        assert_eq!(
            redact_text(
                "sk-live-abcdefghijkl-tail",
                &["sk-live-abcdefghijkl-tail"],
                &env
            ),
            "[redacted]"
        );
    }
}

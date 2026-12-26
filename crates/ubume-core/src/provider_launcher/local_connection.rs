//! The settings and connection of each local server, and an identity for that connection.
//! Shared by the interface and the runtime.

use std::sync::LazyLock;

use sha2::{Digest, Sha256};
use ubume_json::{Object, Value};
use ubume_text::js;

use super::types::{LocalBackendId, ProviderEndpointType, ProviderWorkspaceOverride};
use crate::host::{Host, home_dir};

/// The settings of one local server. Connection and model fields saved directly on the local
/// record belong to the saved server (LM Studio when none is saved); the server's own entry
/// under `backends` overrides them.
pub fn local_backend_settings(
    local: Option<&ProviderWorkspaceOverride>,
    backend: LocalBackendId,
) -> ProviderWorkspaceOverride {
    let owns_legacy = local
        .and_then(|local| local.local_backend)
        .unwrap_or(LocalBackendId::LmStudio)
        == backend;
    let mut settings = local.cloned().unwrap_or_default();
    if !owns_legacy {
        settings.base_url = None;
        settings.api_key = None;
        settings.current_model = None;
        settings.current_reasoning = None;
        settings.pinned_model = None;
        settings.default_model = None;
        settings.models = None;
    }
    if let Some(own) = local
        .and_then(|local| local.backends.as_ref())
        .and_then(|backends| backends.get(&backend))
    {
        let overlay = |target: &mut Option<String>, value: &Option<String>| {
            if value.is_some() {
                target.clone_from(value);
            }
        };
        overlay(&mut settings.base_url, &own.base_url);
        overlay(&mut settings.api_key, &own.api_key);
        overlay(&mut settings.current_model, &own.current_model);
        overlay(&mut settings.current_reasoning, &own.current_reasoning);
        overlay(&mut settings.pinned_model, &own.pinned_model);
        overlay(&mut settings.default_model, &own.default_model);
        if own.models.is_some() {
            settings.models.clone_from(&own.models);
        }
    }
    settings.local_backend = Some(backend);
    settings
}

/// `value` with every trailing `/` removed.
fn strip_trailing_slashes(value: &str) -> &str {
    value.trim_end_matches('/')
}

/// The default address of a local server, used when the configured one is refused.
fn default_base_url(backend: LocalBackendId) -> &'static str {
    match backend {
        LocalBackendId::LmStudio => "http://localhost:1234/v1",
        LocalBackendId::Unsloth => "http://127.0.0.1:8888/v1",
    }
}

/// Whether a URL host (as `new URL(...).hostname` spells it: IPv6 in brackets) is this
/// machine: `localhost`, `[::1]` or an address `127.a.b.c`.
pub fn is_loopback_hostname(hostname: &str) -> bool {
    let lower = hostname.to_lowercase();
    if lower == "localhost" || lower == "[::1]" {
        return true;
    }
    let Some(rest) = lower.strip_prefix("127.") else {
        return false;
    };
    let parts: Vec<&str> = rest.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| (1..=3).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether `url` is https anywhere, or plain http on loopback, without embedded credentials.
pub fn is_https_or_loopback_http_without_credentials(url: &reqwest::Url) -> bool {
    if !url.username().is_empty() || url.password().is_some_and(|password| !password.is_empty()) {
        return false;
    }
    match url.scheme() {
        "https" => true,
        "http" => url.host_str().is_some_and(is_loopback_hostname),
        _ => false,
    }
}

/// Accepts https anywhere and plain http only on loopback, never with embedded credentials.
/// Anything else falls back to the backend's own loopback default. The accepted text is
/// returned as written (trimmed, without trailing slashes), not as the parser spells it.
fn normalize_base_url(value: &str, backend: LocalBackendId) -> String {
    let trimmed = strip_trailing_slashes(js::trim(value));
    match reqwest::Url::parse(trimmed) {
        Ok(url) if is_https_or_loopback_http_without_credentials(&url) => trimmed.to_string(),
        _ => default_base_url(backend).to_string(),
    }
}

/// A server address in one spelling, so equal addresses compare equal: `localhost` becomes
/// `127.0.0.1`, trailing slashes and any fragment are dropped. Text that is not a URL is
/// only trimmed and loses its trailing slashes.
pub fn canonical_local_url(value: &str) -> String {
    let trimmed = js::trim(value);
    let Ok(mut url) = reqwest::Url::parse(trimmed) else {
        return strip_trailing_slashes(trimmed).to_string();
    };
    if url
        .host_str()
        .is_some_and(|host| host.to_lowercase() == "localhost")
    {
        let _ = url.set_host(Some("127.0.0.1"));
    }
    if !url.cannot_be_a_base() {
        let path = strip_trailing_slashes(url.path()).to_string();
        url.set_path(if path.is_empty() { "/" } else { &path });
    }
    url.set_fragment(None);
    let text = url.to_string();
    text.strip_suffix('/').unwrap_or(&text).to_string()
}

/// Where a local server is reached and with which key, after settings and environment.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedLocalConnection {
    /// The server's own settings; see [`local_backend_settings`].
    pub settings: ProviderWorkspaceOverride,
    /// The API address without trailing slashes.
    pub base_url: String,
    /// The API key; may be empty for Unsloth Studio, which then uses its cached credential.
    pub api_key: String,
    pub local_backend: LocalBackendId,
}

fn non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(js::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Resolves a local server's address and key: saved settings first, then the environment
/// (`UNSLOTH_STUDIO_URL` and `UNSLOTH_API_KEY` for Unsloth; `UBUME_LOCAL_BASE_URL`,
/// `OPENAI_BASE_URL`, `OPENAI_API_BASE` and `UBUME_LOCAL_API_KEY` for LM Studio), then the
/// server's default. `OPENAI_API_KEY` is never used. An address that is not https, or http
/// on loopback, or that carries credentials, is replaced by the server's default.
pub fn resolve_local_connection(
    local: Option<&ProviderWorkspaceOverride>,
    backend: LocalBackendId,
    host: &Host,
) -> ResolvedLocalConnection {
    let settings = local_backend_settings(local, backend);
    let env = |name: &str| non_empty(host.env.get(name));
    let unsloth = backend == LocalBackendId::Unsloth;
    let configured = non_empty(settings.base_url.as_deref());
    let mut base_url = configured.unwrap_or_else(|| {
        if unsloth {
            env("UNSLOTH_STUDIO_URL")
                .unwrap_or_else(|| default_base_url(LocalBackendId::Unsloth).to_string())
        } else {
            env("UBUME_LOCAL_BASE_URL")
                .or_else(|| env("OPENAI_BASE_URL"))
                .or_else(|| env("OPENAI_API_BASE"))
                .unwrap_or_else(|| default_base_url(LocalBackendId::LmStudio).to_string())
        }
    });
    base_url = normalize_base_url(&base_url, backend);
    if unsloth {
        base_url = canonical_local_url(&base_url);
        let ends_with_v1 = base_url.len() >= 3
            && base_url.is_char_boundary(base_url.len() - 3)
            && base_url[base_url.len() - 3..].eq_ignore_ascii_case("/v1");
        if !ends_with_v1 {
            base_url.push_str("/v1");
        }
    }
    let api_key = non_empty(settings.api_key.as_deref()).unwrap_or_else(|| {
        if unsloth {
            env("UNSLOTH_API_KEY").unwrap_or_default()
        } else {
            env("UBUME_LOCAL_API_KEY").unwrap_or_else(|| "lm-studio".to_string())
        }
    });
    ResolvedLocalConnection {
        settings,
        base_url,
        api_key,
        local_backend: backend,
    }
}

/// A random salt drawn once per process, so identities never leave it.
static SALT: LazyLock<[u8; 32]> = LazyLock::new(|| {
    let mut salt = [0u8; 32];
    if getrandom::fill(&mut salt).is_err() {
        let fallback = uuid::Uuid::new_v4();
        salt[..16].copy_from_slice(fallback.as_bytes());
        salt[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    }
    salt
});

/// A salted identity of a local server's connection, valid for this process only. Model
/// preferences and the other servers' settings do not change it; the address, key, cached
/// Unsloth credential, enabled state and endpoint type do.
pub fn local_connection_identity(
    local: Option<&ProviderWorkspaceOverride>,
    backend: LocalBackendId,
    host: &Host,
) -> String {
    local_connection_identity_salted(&SALT[..], local, backend, host)
}

/// [`local_connection_identity`] with a given salt, so tests can compare identities across
/// processes.
pub fn local_connection_identity_salted(
    salt: &[u8],
    local: Option<&ProviderWorkspaceOverride>,
    backend: LocalBackendId,
    host: &Host,
) -> String {
    let ResolvedLocalConnection {
        settings,
        base_url,
        api_key,
        ..
    } = resolve_local_connection(local, backend, host);
    let mut cached_credential = String::new();
    if backend == LocalBackendId::Unsloth && api_key.is_empty() {
        let path = host.join(&[
            &home_dir(&host.env),
            ".unsloth/studio/auth/agent_api_key.json",
        ]);
        if let Some(credential) = cached_unsloth_credential(&path, &base_url) {
            cached_credential = credential;
        }
    }
    let mut identity = Object::new();
    identity.insert("backend".into(), Value::String(backend.id().into()));
    identity.insert(
        "baseUrl".into(),
        Value::String(canonical_local_url(&base_url)),
    );
    identity.insert("apiKey".into(), Value::String(api_key));
    identity.insert("cachedCredential".into(), Value::String(cached_credential));
    identity.insert(
        "enabled".into(),
        Value::Bool(settings.enabled != Some(false)),
    );
    identity.insert(
        "type".into(),
        Value::String(
            settings
                .r#type
                .unwrap_or(ProviderEndpointType::OpenaiCompatible)
                .id()
                .into(),
        ),
    );
    let mut hash = Sha256::new();
    hash.update(salt);
    hash.update(ubume_json::stringify(&Value::Object(identity)).as_bytes());
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The credential Unsloth Studio cached for the server at `base_url`, as JSON text (`null`
/// when the file names none). `None` when the file cannot be read or parsed, which is a
/// distinct connection state.
fn cached_unsloth_credential(path: &str, base_url: &str) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let cache = ubume_json::parse_slice(&bytes).ok()?;
    let server = base_url.strip_suffix("/v1").unwrap_or(base_url);
    let entry = match &cache {
        // Reading a property of `null` throws in the reference.
        Value::Null => return None,
        Value::Object(cache) => match cache.get("servers") {
            Some(Value::Object(servers)) => servers.get(server).cloned(),
            _ => None,
        },
        _ => None,
    };
    Some(ubume_json::stringify(&entry.unwrap_or(Value::Null)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::{Env, Platform};

    fn host(pairs: &[(&str, &str)]) -> Host {
        let env = Env::from_pairs(
            Platform::current(),
            pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())),
        );
        Host::new(
            Platform::current(),
            env,
            "/nonexistent-home",
            "/nonexistent-cwd",
        )
    }

    fn resolve_url(base_url: &str, backend: LocalBackendId) -> String {
        let local = ProviderWorkspaceOverride {
            local_backend: Some(backend),
            base_url: Some(base_url.to_string()),
            ..ProviderWorkspaceOverride::default()
        };
        resolve_local_connection(Some(&local), backend, &host(&[])).base_url
    }

    #[test]
    fn shared_local_connections_ignore_openai_api_key_and_only_use_plain_http_on_loopback() {
        let env = host(&[("OPENAI_API_KEY", "sk-prod-secret")]);
        assert_eq!(
            resolve_local_connection(None, LocalBackendId::LmStudio, &env).api_key,
            "lm-studio"
        );
        assert_eq!(
            resolve_local_connection(None, LocalBackendId::Unsloth, &env).api_key,
            ""
        );
        for refused in [
            "http://remote.example/v1",
            "https://user:pass@remote.example/v1",
            "nope",
        ] {
            assert_eq!(
                resolve_url(refused, LocalBackendId::LmStudio),
                "http://localhost:1234/v1"
            );
            assert_eq!(
                resolve_url(refused, LocalBackendId::Unsloth),
                "http://127.0.0.1:8888/v1"
            );
        }
        assert_eq!(
            resolve_url("https://remote.example/v1", LocalBackendId::Unsloth),
            "https://remote.example/v1"
        );
        assert_eq!(
            resolve_url("http://[::1]:9000/v1", LocalBackendId::LmStudio),
            "http://[::1]:9000/v1"
        );
    }

    #[test]
    fn odd_addresses_follow_the_url_standard() {
        let lm = LocalBackendId::LmStudio;
        let refused = "http://localhost:1234/v1";
        for (input, expected) in [
            ("http://127.1/v1/", "http://127.1/v1"),
            ("http://127.0.0.1:9/v1//", "http://127.0.0.1:9/v1"),
            ("http://LOCALHOST/v1", "http://LOCALHOST/v1"),
            ("HTTP://LocalHost:5/v1", "HTTP://LocalHost:5/v1"),
            ("  http://localhost:5/v1//  ", "http://localhost:5/v1"),
            ("http://%6cocalhost/v1", "http://%6cocalhost/v1"),
            ("http://[0:0:0:0:0:0:0:1]/v1", "http://[0:0:0:0:0:0:0:1]/v1"),
            ("http://LOCALHOST./v1", refused),
            ("http://localhost.evil.example/v1", refused),
            ("http://localhost@evil.example/v1", refused),
            ("http://:pw@localhost:1/v1", refused),
            ("http://128.0.0.1/v1", refused),
            ("http://[::2]/v1", refused),
            ("http://0.0.0.0/v1", refused),
            ("ftp://localhost/v1", refused),
            ("localhost:1234/v1", refused),
            ("https://", refused),
            ("", refused),
        ] {
            assert_eq!(resolve_url(input, lm), expected, "{input:?}");
        }
    }

    #[test]
    fn a_refused_environment_address_is_replaced_by_the_backends_own_default() {
        let env = host(&[
            ("UBUME_LOCAL_BASE_URL", "http://remote.example/v1"),
            ("UNSLOTH_STUDIO_URL", "http://remote.example"),
        ]);
        assert_eq!(
            resolve_local_connection(None, LocalBackendId::LmStudio, &env).base_url,
            "http://localhost:1234/v1"
        );
        assert_eq!(
            resolve_local_connection(None, LocalBackendId::Unsloth, &env).base_url,
            "http://127.0.0.1:8888/v1"
        );
    }
}

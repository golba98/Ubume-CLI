//! Whether a route runs on this machine: Codexa routes always do, Local routes when their
//! saved deployment says so or, without one, when their server's address is loopback.

use super::local::resolve_local_provider_config;
use crate::host::Host;
use crate::provider_launcher::types::{
    LocalBackendId, ProviderDeployment, ProviderId, ProviderWorkspaceOverride,
};
use crate::provider_runtime::types::ActiveProviderRoute;

/// Where Unsloth Studio listens when `UNSLOTH_STUDIO_URL` is not set.
const DEFAULT_UNSLOTH_URL: &str = "http://127.0.0.1:8888";

/// Whether `endpoint` is a loopback address: `localhost` or a name under it, `::1`, or a
/// dotted 127 address. Addresses on the local network do not count; they need an explicit
/// deployment setting. Text that is not a URL is not local.
pub fn is_local_endpoint(endpoint: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(endpoint) else {
        return false;
    };
    let lower = url.host_str().unwrap_or("").to_lowercase();
    let host = lower.strip_prefix('[').unwrap_or(&lower);
    let host = host.strip_suffix(']').unwrap_or(host);
    host == "localhost" || host.ends_with(".localhost") || host == "::1" || is_dotted_127(host)
}

/// `/^127(?:\.\d{1,3}){3}$/`.
fn is_dotted_127(host: &str) -> bool {
    let mut parts = host.split('.');
    parts.next() == Some("127")
        && parts.clone().count() == 3
        && parts
            .all(|part| (1..=3).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether `route` runs on this machine. An explicit deployment in `config` decides first;
/// otherwise the server address does: `UNSLOTH_STUDIO_URL` (or Studio's default) for
/// Unsloth, the resolved Local address for LM Studio. When `config` is absent the address is
/// resolved from `configured`, the Local settings last handed to the runtime.
pub fn is_local_runtime(
    route: &ActiveProviderRoute,
    config: Option<&ProviderWorkspaceOverride>,
    configured: Option<&ProviderWorkspaceOverride>,
    host: &Host,
) -> bool {
    match route.provider_id {
        ProviderId::CodexaNative | ProviderId::CodexaCupy => return true,
        ProviderId::Local => {}
        _ => return false,
    }
    if let Some(deployment) = config.and_then(|config| config.deployment) {
        return deployment == ProviderDeployment::Local;
    }
    let endpoint = if route.local_backend == Some(LocalBackendId::Unsloth) {
        host.env
            .get("UNSLOTH_STUDIO_URL")
            .filter(|url| !url.is_empty())
            .unwrap_or(DEFAULT_UNSLOTH_URL)
            .to_string()
    } else {
        resolve_local_provider_config(config.or(configured), host, None).base_url
    };
    is_local_endpoint(&endpoint)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_names_and_addresses_are_local() {
        for endpoint in [
            "http://localhost:1234/v1",
            "http://LOCALHOST/v1",
            "http://studio.localhost/v1",
            "http://127.0.0.1:8888",
            "http://127.12.3.4/v1",
            "http://[::1]:8000/v1",
            "   http://localhost/v1   ",
        ] {
            assert!(is_local_endpoint(endpoint), "{endpoint}");
        }
        for endpoint in [
            "http://192.168.1.2/v1",
            "https://cloud.example/v1",
            "http://localhost.example/v1",
            "malformed",
            "",
        ] {
            assert!(!is_local_endpoint(endpoint), "{endpoint}");
        }
    }

    #[test]
    fn dotted_127_addresses_need_four_short_numeric_parts() {
        assert!(is_dotted_127("127.0.0.1"));
        assert!(is_dotted_127("127.000.000.001"));
        assert!(!is_dotted_127("127.0.0.1."));
        assert!(!is_dotted_127("127.1"));
        assert!(!is_dotted_127("127.1234.0.1"));
        assert!(!is_dotted_127("127..0.1"));
    }
}

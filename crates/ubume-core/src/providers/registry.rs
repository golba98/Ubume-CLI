//! The low-level backends a run can be sent to. Codex is the only one; every lookup ends
//! there.

use crate::config::settings::DEFAULT_BACKEND;
use crate::host::Host;
use crate::providers::codex_subprocess::CodexSubprocessProvider;
use crate::providers::types::BackendProvider;

/// The backend registered as `id`, else the configured default backend, else Codex.
pub fn get_backend_provider(id: &str, host: &Host) -> Box<dyn BackendProvider> {
    let providers: Vec<Box<dyn BackendProvider>> =
        vec![Box::new(CodexSubprocessProvider::new(host.clone()))];
    let index = providers
        .iter()
        .position(|provider| provider.id() == id)
        .or_else(|| {
            providers
                .iter()
                .position(|provider| provider.id() == DEFAULT_BACKEND)
        })
        .unwrap_or(0);
    providers
        .into_iter()
        .nth(index)
        .unwrap_or_else(|| Box::new(CodexSubprocessProvider::new(host.clone())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::{Env, Platform};

    #[test]
    fn every_id_resolves_to_the_codex_backend() {
        let host = Host::new(
            Platform::Linux,
            Env::from_pairs(Platform::Linux, [("PATH", "/usr/bin")]),
            "/home/test",
            "/work",
        );
        for id in ["codex-subprocess", "missing", ""] {
            assert_eq!(get_backend_provider(id, &host).id(), "codex-subprocess");
        }
    }
}

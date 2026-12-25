//! Several writers saving one workspace's `providers.json` at once must neither fail on a
//! shared temporary file nor leave a truncated or interleaved file. The reference runs four
//! processes; this runs four threads, which share one process id and so exercise the
//! temporary-name counter instead.

use std::sync::Arc;

use serde_json::{Value as Json, json};
use ubume_core::provider_launcher::types::{ProviderId, ProviderWorkspaceConfig};
use ubume_core::provider_launcher::workspace_config::{
    get_provider_workspace_config_file, save_provider_workspace_config,
};
use ubume_core::{Env, Host, Platform};
use ubume_testkit::IsolatedEnv;

#[test]
fn concurrent_providers_json_saves_stay_whole() {
    let sandbox = IsolatedEnv::new();
    let root = sandbox.root().display().to_string();
    let home = format!("{root}/home");
    let host = Arc::new(Host::new(
        Platform::current(),
        Env::from_pairs(
            Platform::current(),
            [
                ("PATH", String::new()),
                ("HOME", home.clone()),
                ("UBUME_DATA_DIR", format!("{root}/data")),
            ],
        ),
        &home,
        &format!("{root}/project"),
    ));
    let workspace = format!("{root}/project");
    let roles = [
        ProviderId::Openai,
        ProviderId::Anthropic,
        ProviderId::Google,
        ProviderId::Mistral,
    ];
    let handles: Vec<_> = roles
        .iter()
        .map(|role| {
            let (host, workspace, role) = (Arc::clone(&host), workspace.clone(), *role);
            std::thread::spawn(move || {
                for iteration in 0..40 {
                    let legacy = json!({ "writer": role.id(), "iteration": iteration, "padding": "x".repeat(4096) });
                    let config = ProviderWorkspaceConfig {
                        workspace_default_provider_id: Some(role),
                        legacy_provider_data: legacy.as_object().map(|object| {
                            serde_json::from_value(Json::Object(object.clone())).expect("an object")
                        }),
                        ..ProviderWorkspaceConfig::default()
                    };
                    save_provider_workspace_config(&host, &workspace, &config).expect("a save");
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("a writer finished");
    }
    let file = get_provider_workspace_config_file(&host, &workspace, false);
    let saved: Json = serde_json::from_str(&std::fs::read_to_string(file).expect("the file"))
        .expect("whole JSON");
    let winner = saved["workspaceDefaultProviderId"]
        .as_str()
        .expect("a default");
    assert!(roles.iter().any(|role| role.id() == winner));
    assert_eq!(saved["legacyProviderData"]["writer"], json!(winner));
}

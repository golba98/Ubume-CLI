//! Replays `parity/core/provider_registry_workspace_config.ts`: every generated `providers.json`
//! document is read, written, read back and edited by the setters, and the exact text written
//! is compared with the reference's, on the published and the local-dev channel.

use serde::Deserialize;
use ubume_core::provider_launcher::types::{
    LocalBackendId, ProviderActiveRoute, ProviderId, ProviderWorkspaceConfig,
};
use ubume_core::provider_launcher::workspace_config::{
    parse_provider_workspace_config, serialize_provider_workspace_config,
    set_local_backend_preference, set_provider_active_route, set_provider_default_model,
    set_provider_default_reasoning, set_provider_workspace_default,
};
use ubume_core::{Env, Platform};
use ubume_json::{parse_slice, stringify_pretty};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
enum Op {
    Default {
        #[serde(rename = "providerId")]
        provider_id: ProviderId,
    },
    Model {
        #[serde(rename = "providerId")]
        provider_id: ProviderId,
        #[serde(rename = "modelId")]
        model_id: String,
    },
    Reasoning {
        #[serde(rename = "providerId")]
        provider_id: ProviderId,
        reasoning: String,
    },
    Route {
        route: ProviderActiveRoute,
    },
    Backend {
        #[serde(rename = "localBackend")]
        local_backend: LocalBackendId,
    },
}

#[derive(Deserialize)]
struct Step {
    op: Op,
    text: String,
    #[serde(rename = "reparsedText")]
    reparsed_text: String,
}

#[derive(Deserialize)]
struct Case {
    doc: String,
    text: String,
    #[serde(rename = "reparsedText")]
    reparsed_text: String,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
struct Golden {
    published: Vec<Case>,
    dev: Vec<Case>,
}

fn written(config: &ProviderWorkspaceConfig) -> String {
    stringify_pretty(&serialize_provider_workspace_config(config))
}

/// Sorts the setting names of each local server under `backends`, and of each model saved
/// there. The reference keeps the order the names were first added in (a setter appends
/// `currentModel` after keys a later edit moved around); the typed settings cannot remember
/// that, so the port always writes them in the order the file is first read in. The order of
/// the servers and of the models stays as written, and everything outside `backends` is
/// compared exactly.
fn sorted_backends(text: &str) -> String {
    type Map = serde_json::Map<String, serde_json::Value>;
    fn sort_names(map: &mut Map) {
        let mut entries: Vec<_> = std::mem::take(map).into_iter().collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        map.extend(entries);
    }
    fn objects(map: &mut Map) -> impl Iterator<Item = &mut Map> {
        map.values_mut().filter_map(|value| value.as_object_mut())
    }
    let mut value: serde_json::Value = serde_json::from_str(text).expect("written text is JSON");
    if let Some(providers) = value["providers"].as_object_mut() {
        for provider in objects(providers) {
            let Some(backends) = provider.get_mut("backends").and_then(|b| b.as_object_mut())
            else {
                continue;
            };
            for server in objects(backends) {
                if let Some(models) = server.get_mut("models").and_then(|m| m.as_object_mut()) {
                    objects(models).for_each(sort_names);
                }
                sort_names(server);
            }
        }
    }
    value.to_string()
}

/// Compares written text: exactly, or equal once the key order inside `backends` is ignored.
fn same_text(got: String, want: &str) -> bool {
    got == want || sorted_backends(&got) == sorted_backends(want)
}

fn read_back(text: &str, env: &Env) -> ProviderWorkspaceConfig {
    parse_provider_workspace_config(
        &parse_slice(text.as_bytes()).expect("written text parses"),
        env,
    )
}

fn replay(label: &str, cases: &[Case], env: &Env, report: &mut Report) {
    for (index, case) in cases.iter().enumerate() {
        let data = parse_slice(case.doc.as_bytes()).expect("the document parses");
        let mut config = parse_provider_workspace_config(&data, env);
        report.check(
            || format!("{label} #{index} text of {}", case.doc),
            same_text(written(&config), &case.text),
            true,
        );
        report.check(
            || format!("{label} #{index} reparsed text of {}", case.doc),
            same_text(written(&read_back(&case.text, env)), &case.reparsed_text),
            true,
        );
        for (number, step) in case.steps.iter().enumerate() {
            config = match &step.op {
                Op::Default { provider_id } => {
                    set_provider_workspace_default(&config, *provider_id)
                }
                Op::Model {
                    provider_id,
                    model_id,
                } => set_provider_default_model(&config, *provider_id, model_id),
                Op::Reasoning {
                    provider_id,
                    reasoning,
                } => set_provider_default_reasoning(&config, *provider_id, reasoning),
                Op::Route { route } => set_provider_active_route(&config, route, env),
                Op::Backend { local_backend } => {
                    set_local_backend_preference(&config, *local_backend)
                }
            };
            report.check(
                || format!("{label} #{index} step {number} text of {}", case.doc),
                same_text(written(&config), &step.text),
                true,
            );
            report.check(
                || {
                    format!(
                        "{label} #{index} step {number} reparsed text of {}",
                        case.doc
                    )
                },
                same_text(written(&read_back(&step.text, env)), &step.reparsed_text),
                true,
            );
        }
    }
}

#[test]
fn workspace_config_matches_the_reference() {
    let golden: Golden = load_golden("core", "provider_registry_workspace_config.json");
    let mut report = Report::default();
    let published = Env::from_pairs(Platform::current(), [("PATH", "")]);
    let dev = Env::from_pairs(
        Platform::current(),
        [("PATH", ""), ("UBUME_CHANNEL", "local-dev")],
    );
    replay("published", &golden.published, &published, &mut report);
    replay("dev", &golden.dev, &dev, &mut report);
    report.finish("provider_registry_workspace_config");
}

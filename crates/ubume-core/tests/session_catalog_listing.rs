//! Replays `parity/core/session_catalog_*.ts` for the listing half of the session catalog:
//! data folders listed with fake native sources, summaries and merging, filtering, saved-route
//! assessment and relaunch plans, all compared with what the reference produced.
//!
//! In the goldens `<scenario>` stands for the scenario's folder and `<key:NAME>` for the storage
//! key of workspace NAME.
#![cfg_attr(windows, allow(dead_code, unused_imports, unused_variables))]

use std::collections::HashMap;
use std::fs;
use std::sync::Mutex;

use serde::Serialize;
use serde_json::{Map, Value, json};
use ubume_core::external_sessions::types::{
    ExternalSessionScope, ExternalSessionSource, ExternalSessionSummary,
};
use ubume_core::provider_launcher::types::ProviderId;
use ubume_core::provider_runtime::registry::provider_backend_kind;
use ubume_core::provider_runtime::types::{ProviderBackendKind, ProviderModelDiscoveryResult};
use ubume_core::session::session_catalog::{
    RelaunchResume, SavedRouteAssessment, SessionCatalogOptions, SessionFilter, SessionScope,
    SessionSummary, assess_saved_route, conversation_summary, create_session_workspace_relaunch,
    filter_session_catalog, list_session_catalog, merge_session_summaries,
};
use ubume_core::workspace::app_data::workspace_storage_key;
use ubume_core::workspace::conversation_store::{ConversationListEntry, ConversationMetadata};
use ubume_core::workspace::launch_context::{LaunchContext, LaunchKind};
use ubume_core::{Env, Host, Platform};
use ubume_testkit::{Report, by_conversation, load_golden};

/// A value as the reference's JSON prints it, so numbers and key order compare the same way.
fn canon<T: Serialize>(value: &T) -> Value {
    let value = ubume_json::to_value(value).expect("serializes");
    serde_json::from_str(&ubume_json::stringify(&value)).expect("reads back")
}

fn canon_value(value: &Value) -> Value {
    serde_json::from_str(&ubume_json::stringify(value)).expect("reads back")
}

/// The path of the first place two values differ, to make a mismatch readable.
fn difference(got: &Value, want: &Value, path: &str) -> String {
    match (got, want) {
        (Value::Object(left), Value::Object(right)) => {
            for (key, value) in left {
                match right.get(key) {
                    Some(other) if other == value => {}
                    Some(other) => return difference(value, other, &format!("{path}.{key}")),
                    None => return format!("{path}.{key} (unexpected)"),
                }
            }
            for key in right.keys() {
                if !left.contains_key(key) {
                    return format!("{path}.{key} (missing)");
                }
            }
            path.to_string()
        }
        (Value::Array(left), Value::Array(right)) => {
            for (index, (a, b)) in left.iter().zip(right).enumerate() {
                if a != b {
                    return difference(a, b, &format!("{path}[{index}]"));
                }
            }
            format!("{path} (length {} vs {})", left.len(), right.len())
        }
        _ => format!("{path}: {got} vs {want}"),
    }
}

fn check_values(report: &mut Report, what: impl Fn() -> String, got: Value, want: Value) {
    let (got, want) = (canon_value(&got), canon_value(&want));
    report.check(
        || format!("{} at {}", what(), difference(&got, &want, "")),
        got.clone(),
        want.clone(),
    );
}

fn host_in(dir: &str, pairs: &[(&str, &str)]) -> Host {
    let platform = Platform::current();
    let mut env = Env::new(platform);
    for (name, value) in pairs {
        env.set(name, value);
    }
    Host::new(platform, env, &format!("{dir}/home"), dir)
}

/// A fresh folder with its symbolic links resolved, as the reference's scenario folders are.
fn scratch() -> (tempfile::TempDir, String) {
    let root = tempfile::tempdir().expect("a temporary folder");
    let dir = fs::canonicalize(root.path())
        .expect("canonical folder")
        .to_string_lossy()
        .into_owned();
    (root, dir)
}

// ─── Scenarios ────────────────────────────────────────────────────────────────

struct Names {
    dir: String,
    keys: Vec<(String, String)>,
}

impl Names {
    /// `<scenario>` and `<key:NAME>` replaced by the real values.
    fn real(&self, text: &str) -> String {
        let mut text = text.replace("<scenario>", &self.dir);
        for (name, key) in &self.keys {
            text = text.replace(&format!("<key:{name}>"), key);
        }
        text
    }

    /// Real values replaced by `<scenario>` and `<key:NAME>`.
    fn norm(&self, text: &str) -> String {
        let mut text = text.replace(&self.dir, "<scenario>");
        for (name, key) in &self.keys {
            text = text.replace(key, &format!("<key:{name}>"));
        }
        text
    }

    fn norm_value(&self, value: &Value) -> Value {
        serde_json::from_str(&self.norm(&ubume_json::stringify(value))).expect("normalized JSON")
    }
}

#[cfg(unix)]
fn symlink(target: &str, link: &str) {
    std::os::unix::fs::symlink(target, link).expect("a symbolic link");
}

#[cfg(unix)]
fn set_mode(path: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("permissions");
}

#[cfg(unix)]
#[test]
fn data_folders_list_as_the_reference_lists_them() {
    let golden: Value = load_golden("core", "session_catalog_listing.json");
    let mut report = Report::default();
    for scenario in golden["scenarios"].as_array().unwrap() {
        let name = scenario["name"].as_str().unwrap();
        let (_guard, dir) = scratch();
        let mut names = Names {
            dir: dir.clone(),
            keys: Vec::new(),
        };
        for (workspace, path) in scenario["workspaces"].as_object().unwrap() {
            let path = names.real(path.as_str().unwrap());
            names
                .keys
                .push((workspace.clone(), workspace_storage_key(&path)));
        }
        for (path, content) in scenario["files"].as_object().unwrap() {
            let target = format!("{dir}/{}", names.real(path));
            if path.ends_with('/') {
                fs::create_dir_all(&target).unwrap();
            } else {
                fs::create_dir_all(std::path::Path::new(&target).parent().unwrap()).unwrap();
                fs::write(&target, names.real(content.as_str().unwrap())).unwrap();
            }
        }
        for link in scenario["symlinks"].as_array().unwrap() {
            symlink(
                &names.real(link["target"].as_str().unwrap()),
                &format!("{dir}/{}", names.real(link["path"].as_str().unwrap())),
            );
        }
        let chmods = scenario["chmods"].as_array().unwrap();
        for chmod in chmods {
            set_mode(
                &format!("{dir}/{}", names.real(chmod["path"].as_str().unwrap())),
                chmod["mode"].as_u64().unwrap() as u32,
            );
        }
        // A user who can read anything (root) cannot reproduce a refused read.
        let privileged = chmods.iter().any(|chmod| {
            let path = format!("{dir}/{}", names.real(chmod["path"].as_str().unwrap()));
            fs::metadata(&path).is_ok_and(|meta| meta.is_dir()) && fs::read_dir(&path).is_ok()
                || fs::metadata(&path).is_ok_and(|meta| meta.is_file()) && fs::read(&path).is_ok()
        });

        let run = &scenario["run"];
        let loader = run["loader"].as_object().cloned().unwrap_or_default();
        let calls: Mutex<Vec<Value>> = Mutex::new(Vec::new());
        let load = |source: ExternalSessionSource,
                    scope: &ExternalSessionScope|
         -> Result<Vec<ExternalSessionSummary>, String> {
            calls.lock().unwrap().push(
                json!({ "source": source.id(), "scope": serde_json::to_value(scope).unwrap() }),
            );
            let Some(entry) = loader.get(source.id()) else {
                return Ok(Vec::new());
            };
            if let Some(text) = entry.get("throwText").and_then(Value::as_str) {
                return Err(text.to_string());
            }
            if let Some(message) = entry.get("error").and_then(Value::as_str) {
                return Err(message.to_string());
            }
            let sessions = names.real(&entry["sessions"].to_string());
            Ok(serde_json::from_str(if entry.get("sessions").is_some() {
                &sessions
            } else {
                "[]"
            })
            .unwrap())
        };
        let sources: Option<Vec<ExternalSessionSource>> = run.get("sources").map(|sources| {
            sources
                .as_array()
                .unwrap()
                .iter()
                .map(|id| ExternalSessionSource::from_id(id.as_str().unwrap()).unwrap())
                .collect()
        });
        let host = host_in(&dir, &[("HOME", &format!("{dir}/home"))]);
        let result = list_session_catalog(
            &host,
            &names.real(run["workspace"].as_str().unwrap()),
            if run["scope"] == "all" {
                SessionScope::All
            } else {
                SessionScope::Workspace
            },
            &SessionCatalogOptions {
                data_dir: Some(format!("{dir}/data")),
                legacy_data_dir: Some(format!("{dir}/legacy")),
                load_external: Some(&load),
                sources,
            },
        );
        for chmod in chmods {
            set_mode(
                &format!("{dir}/{}", names.real(chmod["path"].as_str().unwrap())),
                0o700,
            );
        }
        if privileged {
            ubume_testkit::skip("the superuser may read every folder");
            continue;
        }
        let got = names.norm_value(&json!({
            "sessions": canon(&result.sessions),
            "errors": by_conversation(result.errors),
        }));
        let mut want = scenario["result"].clone();
        let errors: Vec<String> = serde_json::from_value(want["errors"].take()).unwrap();
        want["errors"] = json!(by_conversation(errors));
        check_values(&mut report, || format!("{name}: catalog"), got, want);
        let mut got_calls: Vec<String> = calls
            .lock()
            .unwrap()
            .iter()
            .map(|call| names.norm_value(call).to_string())
            .collect();
        let mut want_calls: Vec<String> = scenario["calls"]
            .as_array()
            .unwrap()
            .iter()
            .map(|call| canon_value(call).to_string())
            .collect();
        got_calls.sort();
        want_calls.sort();
        report.check(|| format!("{name}: calls"), got_calls, want_calls);
    }
    report.finish("session catalog listing");
}

// ─── Merging and filtering ───────────────────────────────────────────────────

fn summaries_json(sessions: &[SessionSummary]) -> Value {
    canon(&sessions)
}

#[test]
fn summaries_merge_and_filter_as_the_reference_does() {
    let golden: Value = load_golden("core", "session_catalog_merge.json");
    let (_guard, dir) = scratch();
    fs::create_dir_all(format!("{dir}/real/sub")).unwrap();
    #[cfg(unix)]
    symlink(&format!("{dir}/real"), &format!("{dir}/alias"));
    let names = Names {
        dir: dir.clone(),
        keys: Vec::new(),
    };
    let realize = |value: &Value| -> Value {
        serde_json::from_str(
            &value
                .to_string()
                .replace("<real>", &format!("{dir}/real"))
                .replace("<alias>", &format!("{dir}/alias")),
        )
        .unwrap()
    };
    let host = host_in(&dir, &[]);
    let mut filters: HashMap<u64, Vec<&Value>> = HashMap::new();
    for filter in golden["filters"].as_array().unwrap() {
        filters
            .entry(filter["merge"].as_u64().unwrap())
            .or_default()
            .push(filter);
    }
    let mut report = Report::default();
    for (index, case) in golden["merges"].as_array().unwrap().iter().enumerate() {
        let summaries: Vec<SessionSummary> = case["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|input| {
                let entry: ConversationListEntry =
                    serde_json::from_value(realize(&input["entry"])).unwrap();
                let workspace = realize(&input["workspace"]);
                conversation_summary(
                    &entry,
                    workspace.as_str(),
                    input["key"].as_str().unwrap(),
                    &host,
                )
            })
            .collect();
        check_values(
            &mut report,
            || format!("merge {index}: summaries"),
            names.norm_value(&summaries_json(&summaries)),
            case["summaries"].clone(),
        );
        let natives: Vec<ExternalSessionSummary> =
            serde_json::from_value(realize(&case["natives"])).unwrap();
        let merged = merge_session_summaries(&summaries, &natives, &host);
        check_values(
            &mut report,
            || format!("merge {index}: merged"),
            names.norm_value(&summaries_json(&merged)),
            case["merged"].clone(),
        );
        for filter in filters.get(&(index as u64)).into_iter().flatten() {
            let options = &filter["options"];
            let passed = filter_session_catalog(
                &merged,
                &SessionFilter {
                    provider: options["provider"].as_str(),
                    backend: options["backend"].as_str(),
                    model: options["model"].as_str(),
                    query: options["query"].as_str(),
                },
            );
            let got: Vec<usize> = passed
                .iter()
                .map(|session| {
                    merged
                        .iter()
                        .position(|other| std::ptr::eq(other, *session))
                        .unwrap()
                })
                .collect();
            let want: Vec<usize> = filter["pass"]
                .as_array()
                .unwrap()
                .iter()
                .map(|position| position.as_u64().unwrap() as usize)
                .collect();
            report.check(|| format!("merge {index}: filter {options}"), got, want);
        }
    }
    report.finish("merging and filtering");
}

// ─── Saved routes ────────────────────────────────────────────────────────────

fn assessment_json(assessment: &SavedRouteAssessment) -> Value {
    match assessment {
        SavedRouteAssessment::Ready { route } => {
            json!({ "status": "ready", "route": canon(route) })
        }
        SavedRouteAssessment::Unavailable { message, route } => {
            let mut object = Map::new();
            object.insert("status".into(), "unavailable".into());
            object.insert("message".into(), message.clone().into());
            if let Some(route) = route {
                object.insert("route".into(), canon(route));
            }
            Value::Object(object)
        }
    }
}

#[test]
fn saved_routes_are_assessed_as_the_reference_assesses_them() {
    let golden: Value = load_golden("core", "session_catalog_routes.json");
    let mut report = Report::default();
    for (index, case) in golden["routes"].as_array().unwrap().iter().enumerate() {
        let metadata: ConversationMetadata =
            serde_json::from_value(case["metadata"].clone()).unwrap();
        let discovery: Option<ProviderModelDiscoveryResult> = (!case["discovery"].is_null())
            .then(|| serde_json::from_value(case["discovery"].clone()).unwrap());
        let mut pairs: Vec<(&str, &str)> = Vec::new();
        if let Some(channel) = case["channel"].as_str() {
            pairs.push(("UBUME_CHANNEL", channel));
        }
        let host = host_in("/nowhere", &pairs);
        let enabled = case["enabled"].as_bool().unwrap_or(true);
        let assessment = assess_saved_route(&host, &metadata, discovery.as_ref(), enabled);
        // DIVERGENCES.md entry 11: a saved backend kind this version does not know resumes on
        // the provider's own kind instead of passing the unknown text through.
        let mut want = case["assessment"].clone();
        let saved_kind = case["metadata"]["backendKind"].as_str().unwrap_or("");
        if !saved_kind.is_empty()
            && saved_kind != "unavailable"
            && ProviderBackendKind::from_id(saved_kind).is_none()
            && let Some(route) = want.get_mut("route")
            && route["providerId"] != "google"
        {
            let provider = ProviderId::from_id(route["providerId"].as_str().unwrap()).unwrap();
            route["backendKind"] = provider_backend_kind(provider).id().into();
        }
        check_values(
            &mut report,
            || format!("route {index}: {}", case["metadata"]),
            assessment_json(&assessment),
            want,
        );
    }
    report.finish("saved routes");
}

// ─── Relaunch plans ──────────────────────────────────────────────────────────

#[test]
fn relaunch_plans_match_the_reference() {
    let golden: Value = load_golden("core", "session_catalog_relaunch.json");
    let (_guard, dir) = scratch();
    for folder in ["ws/a", "ws/b/c", "ws/with space"] {
        fs::create_dir_all(format!("{dir}/{folder}")).unwrap();
    }
    fs::write(format!("{dir}/ws/file"), "x").unwrap();
    let names = Names {
        dir: dir.clone(),
        keys: Vec::new(),
    };
    let mut report = Report::default();
    for (index, case) in golden["relaunches"].as_array().unwrap().iter().enumerate() {
        let context = names.real(&case["context"].to_string());
        let context: Value = serde_json::from_str(&context).unwrap();
        let launch_context = LaunchContext {
            workspace_root: context["workspaceRoot"].as_str().unwrap().to_string(),
            package_root: context["packageRoot"].as_str().unwrap().to_string(),
            launch_kind: LaunchKind::from_id(context["launchKind"].as_str().unwrap()).unwrap(),
            launcher_script_path: context["launcherScriptPath"].as_str().map(str::to_string),
            relaunch_executable: context["relaunchExecutable"].as_str().unwrap().to_string(),
            relaunch_args: context["relaunchArgs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|argument| argument.as_str().unwrap().to_string())
                .collect(),
        };
        let pairs: Vec<(String, String)> = case["baseEnv"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(name, value)| (name.clone(), value.as_str().unwrap().to_string()))
            .collect();
        let pair_refs: Vec<(&str, &str)> = pairs
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let host = host_in(&dir, &pair_refs);
        let resume = &case["resume"];
        let resume = if let Some(id) = resume["conversationId"].as_str() {
            Some(RelaunchResume::Conversation(id))
        } else {
            resume["source"]
                .as_str()
                .map(|source| RelaunchResume::Native {
                    source,
                    session_id: resume["sessionId"].as_str().unwrap(),
                })
        };
        let target = names.real(case["target"].as_str().unwrap());
        let got = match create_session_workspace_relaunch(&target, &launch_context, resume, &host) {
            Ok(plan) => {
                let env: Map<String, Value> = plan
                    .env
                    .iter()
                    .map(|(name, value)| (name.to_string(), Value::from(value)))
                    .collect();
                json!({ "ok": true, "plan": {
                    "executable": plan.executable,
                    "args": plan.args,
                    "cwd": plan.cwd,
                    "env": env,
                    "targetWorkspaceRoot": plan.target_workspace_root,
                } })
            }
            Err(message) => json!({ "ok": false, "message": message }),
        };
        check_values(
            &mut report,
            || {
                format!(
                    "relaunch {index}: {} {}",
                    case["target"], case["context"]["relaunchArgs"]
                )
            },
            names.norm_value(&got),
            case["plan"].clone(),
        );
    }
    report.finish("relaunch plans");
}

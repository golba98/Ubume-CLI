//! Replays the harness home against the reference (`parity/core/local_harness_profile.ts`): the
//! folder of a workspace and the files left in an isolated app-data folder, including legacy
//! migration and reuse of an existing home. The two files of the harness's profile, which the
//! reference writes there as well, are not (DIVERGENCES.md, 81). Also ports the reference's
//! scratch-note tests.

use std::path::Path;

use serde::Deserialize;
use ubume_core::clock::ManualClock;
use ubume_core::config::runtime_config::{default_runtime_config, resolve_runtime_config};
use ubume_core::env::{Env, Platform};
use ubume_core::host::Host;
use ubume_core::provider_runtime::local_harness::profile::{
    ensure_harness_home, prepare_session_scratch,
};
use ubume_core::provider_runtime::types::{ProviderChatRequest, RunIntent};
use ubume_json::json;
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Scenario {
    name: String,
    workspace: String,
    legacy: Option<String>,
    home: String,
    files: Vec<(String, String)>,
}

#[derive(Deserialize)]
struct Golden {
    scenarios: Vec<Scenario>,
}

/// A host whose app data lives under `root`, laid out as the reference's isolated folder.
fn isolated_host(root: &str) -> Host {
    for dir in [
        "home", "data", "plans", "project", "codex", "claude", "vibe", "xdg",
    ] {
        std::fs::create_dir_all(Path::new(root).join(dir)).unwrap();
    }
    let join = |dir: &str| Path::new(root).join(dir).to_string_lossy().into_owned();
    let env = Env::from_pairs(
        Platform::current(),
        [
            ("HOME", join("home")),
            ("USERPROFILE", join("home")),
            ("UBUME_DATA_DIR", join("data")),
            ("CODEXA_DATA_DIR", join("legacy-data")),
            ("XDG_DATA_HOME", join("xdg")),
            ("XDG_CONFIG_HOME", join("xdg")),
        ]
        .map(|(name, value)| (name.to_string(), value)),
    );
    Host::new(Platform::current(), env, &join("home"), &join("project"))
}

/// Every file under `dir`, as its path relative to `root` with `/` separators and its text.
fn files(root: &Path) -> Vec<(String, String)> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((relative, std::fs::read_to_string(&path).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort_by(|(a, _), (b, _)| a.cmp(b));
    out
}

#[test]
fn the_home_is_the_references_without_the_profile() {
    let golden: Golden = load_golden("core", "local_harness_profile.json");
    let mut report = Report::default();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let root_text = root.to_string_lossy().into_owned();
    let host = isolated_host(&root_text);
    for scenario in &golden.scenarios {
        if let Some(legacy) = &scenario.legacy {
            let key = ubume_core::workspace::app_data::workspace_storage_key(&scenario.workspace);
            let legacy_home = root
                .join(legacy)
                .join("workspaces")
                .join(key)
                .join("local-harness/v-0.1.2-rc.1");
            std::fs::create_dir_all(legacy_home.join("sessions/s-1")).unwrap();
            std::fs::write(
                legacy_home.join("sessions/s-1/state.json"),
                format!("{{\"from\":\"{legacy}\"}}\n"),
            )
            .unwrap();
            std::fs::write(
                legacy_home.join("note.txt"),
                format!("legacy {}", scenario.name),
            )
            .unwrap();
        }
        let home = ensure_harness_home(&scenario.workspace, &host).unwrap();
        let relative = Path::new(&home)
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        report.check(
            || format!("{} home", scenario.name),
            relative,
            scenario.home.clone(),
        );
        let (profile, recorded): (Vec<_>, Vec<_>) =
            scenario.files.iter().cloned().partition(|(name, _)| {
                name.ends_with("/profiles/ubume-local/cordis.patch.yml")
                    || name.ends_with("/profiles/ubume-local/package.json")
            });
        assert!(!profile.is_empty(), "{}", scenario.name);
        report.check(
            || format!("{} files", scenario.name),
            files(&root),
            recorded,
        );
    }
    report.finish("local harness home");
}

#[test]
fn writable_sessions_get_a_scratch_note_without_files_and_plans_get_none() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().to_string_lossy().into_owned();
    let data = tempfile::tempdir().unwrap();
    let host = isolated_host(&data.path().to_string_lossy());
    let mut request: ProviderChatRequest = serde_json::from_value(json!({
        "prompt": "inspect the workspace",
        "route": { "providerId": "local", "modelId": "Qwen", "backendKind": "local-openai-compatible" },
        "workspaceRoot": workspace,
        "runtime": ubume_json::to_value(&resolve_runtime_config(&default_runtime_config(), Platform::Linux)).unwrap(),
    }))
    .unwrap();
    let note = prepare_session_scratch(
        &request,
        "session-1",
        false,
        &host,
        &ManualClock::new(1_700_000_000_000.0),
    )
    .unwrap();
    assert!(note.contains(".ubume/scratch/session-1/"), "{note}");
    assert!(!temp.path().join(".ubume").exists());
    request.run_intent = Some(RunIntent::Plan);
    assert_eq!(
        prepare_session_scratch(
            &request,
            "session-2",
            false,
            &host,
            &ManualClock::new(1_700_000_000_000.0)
        ),
        None
    );
    assert!(!temp.path().join(".ubume/scratch/session-2").exists());
}

#[cfg(unix)]
#[test]
fn the_home_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let host = isolated_host(&root.to_string_lossy());
    let home = ensure_harness_home("/workspace-x", &host).unwrap();
    let mode = std::fs::metadata(&home).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
}

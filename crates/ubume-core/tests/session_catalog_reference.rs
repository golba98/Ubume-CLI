//! The reference's own tests for the session catalog, restore, relocation and route checks,
//! ported by name: `session/resumeReliability.test.ts` and
//! `core/providerRuntime/selectionReliability.test.ts`. The goldens in the other
//! `session_catalog_*` tests cover the same ground with generated cases; these keep the
//! reference's hand-written scenarios readable.

use std::fs;

use serde_json::{Value, json};
use ubume_core::provider_launcher::types::ProviderId;
use ubume_core::provider_runtime::registry::provider_backend_kind;
use ubume_core::provider_runtime::types::ProviderModelDiscoveryResult;
use ubume_core::session::event_ids::EventIds;
use ubume_core::session::relocate_conversation::{RelocateOptions, relocate_conversation};
use ubume_core::session::session_catalog::UbumeSessionRef;
use ubume_core::session::session_catalog::{
    RelaunchResume, SavedRouteAssessment, SessionAction, SessionCatalogOptions, SessionRef,
    SessionScope, assess_saved_route, create_session_workspace_relaunch, idle_snapshot,
    list_session_catalog,
};
use ubume_core::workspace::app_data::workspace_storage_key;
use ubume_core::workspace::conversation_store::{
    ConversationMessage, ConversationMessageRole, ConversationMetadata, ConversationRoute,
    ConversationStore, ConversationStoreOptions,
};
use ubume_core::workspace::launch_context::{LaunchContext, LaunchKind};
use ubume_core::{Env, Host, Platform};

fn sandbox() -> (tempfile::TempDir, String, String, Host) {
    let root = tempfile::tempdir().expect("a temporary folder");
    let base = fs::canonicalize(root.path())
        .expect("canonical folder")
        .to_string_lossy()
        .into_owned();
    let workspace = format!("{base}/nested folder/プロジェクト");
    fs::create_dir_all(&workspace).expect("workspace");
    let platform = Platform::current();
    let mut env = Env::new(platform);
    env.set("HOME", &base);
    env.set("UBUME_DATA_DIR", &format!("{base}/data"));
    env.set("CODEXA_DATA_DIR", &format!("{base}/legacy"));
    env.set("CODEX_WORKSPACE_ROOT", &workspace);
    let host = Host::new(platform, env, &base, &workspace);
    (root, base, workspace, host)
}

fn route() -> ConversationRoute {
    ConversationRoute {
        provider_id: Some("openai".into()),
        model_id: "fixture".into(),
        backend_kind: Some("codex-cli-auth".into()),
        ..ConversationRoute::default()
    }
}

fn message(role: ConversationMessageRole, content: &str) -> ConversationMessage {
    serde_json::from_value(json!({ "role": role.id(), "content": content })).expect("a message")
}

fn context(workspace: &str, kind: LaunchKind, args: &[&str]) -> LaunchContext {
    LaunchContext {
        workspace_root: workspace.to_string(),
        package_root: "/package".into(),
        launch_kind: kind,
        launcher_script_path: None,
        relaunch_executable: "/usr/bin/bun".into(),
        relaunch_args: args.iter().map(|arg| arg.to_string()).collect(),
    }
}

fn save_one(host: &Host, folder: &str, title: &str, content: &str) -> String {
    let mut store = ConversationStore::new(host, folder, ConversationStoreOptions::default());
    let mut record = store.create_conversation(route()).expect("created");
    record.metadata.title = title.to_string();
    record.messages = vec![message(ConversationMessageRole::User, content)];
    store.save(&record).expect("saved");
    record.metadata.id
}

fn no_sources() -> SessionCatalogOptions<'static> {
    SessionCatalogOptions {
        sources: Some(Vec::new()),
        ..SessionCatalogOptions::default()
    }
}

#[test]
fn all_project_discovery_keeps_duplicate_titles_and_basenames_distinct_and_isolates_corrupt_records()
 {
    let (_root, base, workspace, host) = sandbox();
    let other = format!("{base}/other parent/プロジェクト");
    fs::create_dir_all(&other).unwrap();
    for folder in [&workspace, &other] {
        save_one(&host, folder, "same title", folder);
    }
    let malformed = format!(
        "{base}/data/chats/{}/conversations/chat_bad",
        workspace_storage_key(&workspace)
    );
    fs::create_dir(&malformed).unwrap();
    fs::write(format!("{malformed}/snapshot.json"), "interrupted JSON").unwrap();

    let all = list_session_catalog(&host, &workspace, SessionScope::All, &no_sources());
    assert_eq!(all.sessions.len(), 2);
    let keys: std::collections::HashSet<_> = all.sessions.iter().map(|s| s.key.clone()).collect();
    assert_eq!(keys.len(), 2);
    assert!(
        all.errors
            .iter()
            .any(|message| message.contains("chat_bad"))
    );
    let here = list_session_catalog(&host, &workspace, SessionScope::Workspace, &no_sources());
    assert_eq!(here.sessions.len(), 1);
}

#[cfg(unix)]
#[test]
fn symlink_comparison_discovers_existing_aliases_without_changing_their_storage_identity() {
    let (_root, base, workspace, host) = sandbox();
    let alias = format!("{base}/alias folder");
    std::os::unix::fs::symlink(&workspace, &alias).unwrap();
    save_one(&host, &alias, "alias history", "alias history");
    let catalog = list_session_catalog(&host, &workspace, SessionScope::Workspace, &no_sources());
    assert_eq!(catalog.sessions.len(), 1);
    match &catalog.sessions[0].session_ref {
        SessionRef::Ubume(found) => assert_eq!(found.workspace_key, workspace_storage_key(&alias)),
        other => panic!("expected an Ubume session, got {other:?}"),
    }
}

#[test]
fn legacy_relative_workspace_metadata_is_view_only_instead_of_being_resolved_against_the_launch_folder()
 {
    let (_root, base, workspace, host) = sandbox();
    let relative = "same basename";
    let key = workspace_storage_key(relative);
    let mut store = ConversationStore::new(
        &host,
        relative,
        ConversationStoreOptions {
            root_dir: Some(format!("{base}/data/chats/{key}/conversations")),
            ..ConversationStoreOptions::default()
        },
    );
    let mut record = store.create_conversation(route()).unwrap();
    record.messages = vec![message(
        ConversationMessageRole::User,
        "do not guess my original cwd",
    )];
    store.save(&record).unwrap();
    let catalog = list_session_catalog(&host, &workspace, SessionScope::All, &no_sources());
    let entry = catalog
        .sessions
        .iter()
        .find(|session| {
            matches!(&session.session_ref, SessionRef::Ubume(found) if found.conversation_id == record.metadata.id)
        })
        .expect("the legacy conversation is listed");
    assert_eq!(entry.workspace_root.as_deref(), Some(relative));
    assert_eq!(entry.actions, vec![SessionAction::View]);
}

#[test]
fn explicit_relocation_preserves_the_source_and_resets_native_sessions_checkpoints_grants_and_queue()
 {
    let (_root, base, workspace, host) = sandbox();
    let mut store = ConversationStore::new(&host, &workspace, ConversationStoreOptions::default());
    let mut original = store.create_conversation(route()).unwrap();
    original.messages = vec![
        message(ConversationMessageRole::User, "keep source"),
        message(ConversationMessageRole::Assistant, "historical reply"),
    ];
    original.metadata.native_sessions = Some(vec![
        serde_json::from_value(json!({ "source": "codex", "sessionId": "source-session" }))
            .unwrap(),
    ]);
    let mut snapshot = idle_snapshot(Vec::new(), Vec::new());
    snapshot.draft = "must not submit".into();
    snapshot.cursor = 15;
    original.session = Some(snapshot);
    store.save(&original).unwrap();
    let source_path = store.location(&original.metadata.id).unwrap();
    let source = fs::read(&source_path).unwrap();

    let destination = format!("{base}/moved repo");
    fs::create_dir(&destination).unwrap();
    let reference = UbumeSessionRef {
        conversation_id: original.metadata.id.clone(),
        workspace_root: Some(workspace.clone()),
        workspace_key: workspace_storage_key(&workspace),
    };
    let relocated = relocate_conversation(
        &host,
        &EventIds::new(),
        &reference,
        &destination,
        RelocateOptions::default(),
    )
    .expect("relocated");

    let mut target =
        ConversationStore::new(&host, &destination, ConversationStoreOptions::default());
    let copy = target.load(&relocated.id).expect("the copy loads");
    assert_ne!(copy.metadata.id, original.metadata.id);
    assert_eq!(fs::read(&source_path).unwrap(), source);
    assert_eq!(
        copy.metadata.original_workspace_root.as_deref(),
        Some(workspace.as_str())
    );
    assert_eq!(
        copy.metadata.workspace_root.as_deref(),
        Some(destination.as_str())
    );
    assert_eq!(
        copy.metadata
            .relocated_from
            .as_ref()
            .map(|from| from.conversation_id.as_str()),
        Some(original.metadata.id.as_str())
    );
    assert!(copy.metadata.native_sessions.is_none());
    let session = copy.session.expect("a snapshot");
    assert_eq!(session.draft, "");
    assert!(session.checkpoints.is_empty());
    assert!(session.queue.is_empty());
    assert_eq!(
        serde_json::to_value(&copy.messages).unwrap(),
        serde_json::to_value(&original.messages).unwrap()
    );
}

#[test]
fn relocation_resolves_an_empty_or_relative_destination_against_the_working_folder() {
    let (_root, base, workspace, host) = sandbox();
    let id = save_one(&host, &workspace, "title", "hello");
    let reference = UbumeSessionRef {
        conversation_id: id,
        workspace_root: Some(workspace.clone()),
        workspace_key: workspace_storage_key(&workspace),
    };
    fs::create_dir(format!("{base}/nested folder/プロジェクト/inner")).unwrap();
    let relocated = relocate_conversation(
        &host,
        &EventIds::new(),
        &reference,
        "inner",
        RelocateOptions::default(),
    )
    .expect("a relative destination is read from the working folder");
    assert!(
        relocated.folder.ends_with("プロジェクト/inner")
            || relocated.folder.ends_with("プロジェクト\\inner")
    );
    let missing = relocate_conversation(
        &host,
        &EventIds::new(),
        &reference,
        "does not exist",
        RelocateOptions::default(),
    );
    assert!(missing.is_err());
}

fn relaunch_args(
    kind: LaunchKind,
    prefix: &[&str],
    prior: &[&str],
    workspace: &str,
) -> Vec<String> {
    let host = Host::new(
        Platform::current(),
        Env::new(Platform::current()),
        "/home",
        workspace,
    );
    let args: Vec<&str> = prefix.iter().chain(prior).copied().collect();
    let plan = create_session_workspace_relaunch(
        workspace,
        &context(workspace, kind, &args),
        Some(RelaunchResume::Conversation("chat_new")),
        &host,
    )
    .expect("a relaunch plan");
    plan.args
}

#[test]
fn installed_bin_and_dev_run_workspace_relaunch_replace_startup_targets_and_remove_prompts_and_source_model_overrides()
 {
    let (_root, _base, workspace, _host) = sandbox();
    for (kind, prefix) in [
        (LaunchKind::InstalledBin, vec!["/package/bin/ubume.js"]),
        (
            LaunchKind::DevRun,
            vec!["run", "--silent", "/package/src/index.tsx"],
        ),
    ] {
        for prior in [
            vec!["--resume", "chat_old"],
            vec!["--import-session", "claude:old"],
            vec!["--model", "old", "initial prompt"],
        ] {
            let args = relaunch_args(kind, &prefix, &prior, &workspace);
            let mut want: Vec<String> = prefix.iter().map(|part| part.to_string()).collect();
            want.extend(["--resume".to_string(), "chat_new".to_string()]);
            assert_eq!(args, want, "{kind:?} after {prior:?}");
        }
    }
}

#[test]
fn dev_relaunch_preserves_the_bun_separator_profile_and_sandbox_policy_while_dropping_source_grants()
 {
    let (_root, _base, workspace, _host) = sandbox();
    let host = Host::new(
        Platform::current(),
        Env::new(Platform::current()),
        "/home",
        &workspace,
    );
    let plan = create_session_workspace_relaunch(
        &workspace,
        &context(
            &workspace,
            LaunchKind::DevRun,
            &[
                "run",
                "--silent",
                "/package/src/index.tsx",
                "--",
                "--profile",
                "review",
                "-c",
                "sandbox_mode=\"read-only\"",
                "-c",
                "sandbox_workspace_write.writable_roots=[\"/other\"]",
                "--resume",
                "chat_old",
            ],
        ),
        Some(RelaunchResume::Conversation("chat_new")),
        &host,
    )
    .expect("a relaunch plan");
    assert_eq!(
        plan.args,
        [
            "run",
            "--silent",
            "/package/src/index.tsx",
            "--",
            "--profile",
            "review",
            "--config",
            "sandbox_mode=\"read-only\"",
            "--resume",
            "chat_new",
        ]
    );
}

// ─── Saved routes (selectionReliability.test.ts) ──────────────────────────────

fn withdrawn_discovery(id: &str, backend_kind: &str) -> ProviderModelDiscoveryResult {
    serde_json::from_value(json!({
        "providerId": id,
        "backendKind": backend_kind,
        "status": "ready",
        "models": [],
        "freshness": "verified",
        "complete": true,
    }))
    .expect("a discovery result")
}

fn metadata(value: Value) -> ConversationMetadata {
    let mut base = json!({
        "version": 1,
        "id": "chat_x",
        "title": "t",
        "createdAt": "2026-10-01T00:00:00.000Z",
        "updatedAt": "2026-10-01T00:00:00.000Z",
        "messageCount": 0,
    });
    for (key, value) in value.as_object().unwrap() {
        base[key] = value.clone();
    }
    serde_json::from_value(base).expect("metadata")
}

#[test]
fn a_withdrawn_persisted_model_is_refused_without_substituting_another_for_every_provider() {
    let host = Host::new(
        Platform::current(),
        Env::new(Platform::current()),
        "/home",
        "/tmp",
    );
    for id in ["openai", "anthropic", "google", "mistral", "local"] {
        let kind = provider_backend_kind(ProviderId::from_id(id).expect("a provider id")).id();
        let mut saved = json!({ "providerId": id, "modelId": "withdrawn", "backendKind": kind });
        if id == "local" {
            saved["localBackend"] = json!("lm-studio");
        }
        let assessment = assess_saved_route(
            &host,
            &metadata(saved),
            Some(&withdrawn_discovery(id, kind)),
            true,
        );
        match assessment {
            SavedRouteAssessment::Unavailable { route, .. } => {
                assert_eq!(
                    route.expect("the saved route").model_id,
                    "withdrawn",
                    "{id}"
                );
            }
            SavedRouteAssessment::Ready { .. } => panic!("{id} accepted a withdrawn model"),
        }
    }
}

#[test]
fn saved_mistral_aliases_resolve_only_through_advertised_metadata() {
    let host = Host::new(
        Platform::current(),
        Env::new(Platform::current()),
        "/home",
        "/tmp",
    );
    let discovery: ProviderModelDiscoveryResult = serde_json::from_value(json!({
        "providerId": "mistral",
        "backendKind": "mistral-vibe-cli-auth",
        "status": "ready",
        "freshness": "verified",
        "complete": true,
        "models": [{
            "id": "native",
            "modelId": "native",
            "label": "Clean label",
            "description": null,
            "defaultReasoningLevel": null,
            "supportedReasoningLevels": null,
            "raw": { "vibeAliases": ["stored-alias"] },
        }],
    }))
    .unwrap();
    match assess_saved_route(
        &host,
        &metadata(json!({ "providerId": "mistral", "modelId": "stored-alias" })),
        Some(&discovery),
        true,
    ) {
        SavedRouteAssessment::Ready { route } => assert_eq!(route.model_id, "stored-alias"),
        other => panic!("expected a ready route, got {other:?}"),
    }
    assert!(matches!(
        assess_saved_route(
            &host,
            &metadata(json!({ "providerId": "mistral", "modelId": "Clean label" })),
            Some(&discovery),
            true,
        ),
        SavedRouteAssessment::Unavailable { .. }
    ));
}

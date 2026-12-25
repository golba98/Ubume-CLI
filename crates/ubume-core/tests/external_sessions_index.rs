//! Replays the native-session entry points against the reference
//! (`parity/core/external_sessions_index.ts`): listing and reading every source over mixed
//! stores, turning transcripts into conversation messages, building resume launches, and the
//! provider and label of each source.

#![cfg(unix)]

#[path = "external_sessions_support.rs"]
mod support;

use serde::Deserialize;
use serde_json::{Value, json};
use support::{Fixture, context, options};
use ubume_core::external_sessions::index::{
    ConversionOptions, ExternalResumeLaunchResult, ResumeLaunchOptions,
    build_external_resume_launch, external_provider_id,
    external_transcript_to_conversation_messages, list_external_sessions, read_external_transcript,
};
use ubume_core::external_sessions::types::{
    EXTERNAL_SESSION_SOURCES, ExternalSessionScope, ExternalSessionSource, ExternalSessionSummary,
    ExternalTranscript, external_source_label, is_safe_native_session_id,
};
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Golden {
    stores: Vec<Store>,
    conversions: Vec<Conversion>,
    launches: Vec<Launch>,
    providers: Vec<Provider>,
    #[serde(rename = "safeIds")]
    safe_ids: Vec<SafeId>,
    sources: Vec<String>,
}

#[derive(Deserialize)]
struct Store {
    tree: Value,
    lists: Vec<List>,
    transcripts: Vec<Read>,
    touched: Vec<String>,
}

#[derive(Deserialize)]
struct List {
    source: ExternalSessionSource,
    scope: Value,
    result: Value,
}

#[derive(Deserialize)]
struct Read {
    summary: Value,
    transcript: Value,
    conversions: Vec<StoreConversion>,
}

#[derive(Deserialize)]
struct StoreConversion {
    options: Value,
    messages: Value,
}

#[derive(Deserialize)]
struct Conversion {
    transcript: ExternalTranscript,
    options: Value,
    messages: Value,
}

#[derive(Deserialize)]
struct Launch {
    summary: Value,
    mode: String,
    result: Value,
}

#[derive(Deserialize)]
struct Provider {
    source: ExternalSessionSource,
    provider: String,
    label: String,
}

#[derive(Deserialize)]
struct SafeId {
    id: String,
    safe: bool,
}

/// The options every store call used.
fn store_options() -> Value {
    json!({
        "home": "<base>/store/home",
        "env": {
            "CODEX_HOME": "<base>/store/codex",
            "CLAUDE_CONFIG_DIR": "<base>/store/claude",
            "VIBE_HOME": "<base>/store/vibe",
            "HOME": "<base>/store/home",
        },
    })
}

fn conversion_options(value: &Value) -> ConversionOptions {
    ConversionOptions {
        max_chars: value["maxChars"].as_u64().map(|max| max as usize),
        include_tool_details: value["includeToolDetails"].as_bool().unwrap_or(false),
    }
}

#[test]
fn mixed_stores_match_the_reference() {
    let golden: Golden = load_golden("core", "external_sessions_index.json");
    let fixture = Fixture::temporary();
    let host = fixture.host();
    let options = options(&fixture, &store_options());
    let context = context(&host, &options);
    let mut report = Report::default();
    for (index, store) in golden.stores.iter().enumerate() {
        assert!(
            store.touched.is_empty(),
            "store {index}: the reference changed it"
        );
        fixture.build(&store.tree);
        let before = fixture.snapshot();
        for list in &store.lists {
            let scope: ExternalSessionScope = fixture.materialize(&list.scope);
            report.check(
                || {
                    format!(
                        "store {index}: {} sessions in {}",
                        list.source.id(),
                        list.scope
                    )
                },
                fixture.outcome(list_external_sessions(list.source, &scope, &context)),
                list.result.clone(),
            );
        }
        for read in &store.transcripts {
            let summary: ExternalSessionSummary = fixture.materialize(&read.summary);
            let transcript = read_external_transcript(&summary, &context);
            report.check(
                || format!("store {index}: transcript of {}", read.summary),
                fixture.outcome(transcript.clone()),
                read.transcript.clone(),
            );
            let Ok(transcript) = transcript else { continue };
            for conversion in &read.conversions {
                report.check(
                    || format!("store {index}: {} as {}", read.summary, conversion.options),
                    fixture.portable(&external_transcript_to_conversation_messages(
                        &transcript,
                        conversion_options(&conversion.options),
                    )),
                    conversion.messages.clone(),
                );
            }
        }
        report.check(
            || format!("store {index}: unchanged"),
            fixture.snapshot(),
            before,
        );
    }
    report.finish("mixed stores");
}

#[test]
fn conversions_match_the_reference() {
    let golden: Golden = load_golden("core", "external_sessions_index.json");
    let mut report = Report::default();
    for (index, conversion) in golden.conversions.iter().enumerate() {
        let messages = external_transcript_to_conversation_messages(
            &conversion.transcript,
            conversion_options(&conversion.options),
        );
        report.check(
            || format!("conversion {index} with {}", conversion.options),
            serde_json::to_value(&messages).unwrap(),
            conversion.messages.clone(),
        );
    }
    report.finish("transcript conversions");
}

#[test]
fn resume_launches_match_the_reference() {
    let golden: Golden = load_golden("core", "external_sessions_index.json");
    let fixture = Fixture::temporary();
    fixture.build(&json!([
        { "path": "work", "kind": "dir" },
        { "path": "file", "kind": "file", "parts": [{ "text": "x" }] },
        { "path": "wörk 日本", "kind": "dir" },
    ]));
    let host = fixture.host();
    let gone = format!("{}/store/gone", fixture.base);
    let mut report = Report::default();
    for (index, launch) in golden.launches.iter().enumerate() {
        let summary: ExternalSessionSummary = fixture.materialize(&launch.summary);
        let resolve = |source: ExternalSessionSource| {
            if launch.mode == "failing" {
                Err(format!("no {} here", source.id()))
            } else {
                Ok(format!("/bin/{}-cli", source.id()))
            }
        };
        let exists = |path: &str| path != gone && path != "/gone";
        let options = ResumeLaunchOptions {
            fallback_cwd: "/current".to_string(),
            resolve_executable: Some(&resolve),
            folder_exists: (launch.mode == "stub").then_some(&exists as &dyn Fn(&str) -> bool),
            ..ResumeLaunchOptions::default()
        };
        let result =
            build_external_resume_launch(&summary, &options, &host).map(|result| match result {
                ExternalResumeLaunchResult::Launch(launch) => json!({
                    "ok": true,
                    "launch": {
                        "displayName": launch.display_name,
                        "executable": launch.executable,
                        "args": launch.args,
                        "cwd": launch.cwd,
                    },
                }),
                ExternalResumeLaunchResult::Refused { message } => {
                    json!({ "ok": false, "message": message })
                }
            });
        report.check(
            || format!("launch {index}: {} ({})", launch.summary, launch.mode),
            fixture.outcome(result),
            launch.result.clone(),
        );
    }
    report.finish("resume launches");
}

#[test]
fn sources_providers_and_identifiers_match_the_reference() {
    let golden: Golden = load_golden("core", "external_sessions_index.json");
    let mut report = Report::default();
    for provider in &golden.providers {
        report.check(
            || format!("provider of {}", provider.source.id()),
            (
                external_provider_id(provider.source).id().to_string(),
                external_source_label(provider.source).to_string(),
            ),
            (provider.provider.clone(), provider.label.clone()),
        );
    }
    for id in &golden.safe_ids {
        report.check(
            || format!("{:?} is a safe identifier", id.id),
            is_safe_native_session_id(&id.id),
            id.safe,
        );
    }
    report.check(
        || "offered sources".to_string(),
        EXTERNAL_SESSION_SOURCES
            .iter()
            .map(|source| source.id().to_string())
            .collect::<Vec<_>>(),
        golden.sources.clone(),
    );
    report.finish("sources, providers and identifiers");
}

/// The reference's own tests (`importTranscript.test.ts`, `resumeLaunch.test.ts`).
mod reference {
    use ubume_core::external_sessions::index::{
        ConversionOptions, ExternalResumeLaunch, ExternalResumeLaunchResult, ResumeLaunchOptions,
        build_external_resume_launch, external_provider_id,
        external_transcript_to_conversation_messages,
    };
    use ubume_core::external_sessions::types::{
        ExternalSessionSource, ExternalSessionSummary, ExternalTranscript, ExternalTranscriptEntry,
        ExternalTranscriptEntryKind, ExternalTranscriptEntryStatus,
    };
    use ubume_core::provider_launcher::types::ProviderId;
    use ubume_core::workspace::conversation_store::{ConversationMessage, ConversationMessageRole};

    use super::support::Fixture;

    fn entry(
        kind: ExternalTranscriptEntryKind,
        text: &str,
        title: Option<&str>,
    ) -> ExternalTranscriptEntry {
        ExternalTranscriptEntry {
            status: None,
            id: format!("e-{text}"),
            kind,
            title: title.unwrap_or(kind.id()).to_string(),
            text: text.to_string(),
            timestamp: None,
        }
    }

    fn transcript(entries: Vec<ExternalTranscriptEntry>) -> ExternalTranscript {
        ExternalTranscript {
            summary: ExternalSessionSummary {
                source: ExternalSessionSource::Claude,
                id: "abc".to_string(),
                title: "t".to_string(),
                cwd: Some("/w".to_string()),
                updated_at: "2026-09-30T10:00:00.000Z".to_string(),
                model: None,
                message_count: None,
                file_path: None,
            },
            entries,
            notice: None,
        }
    }

    fn message(
        role: ConversationMessageRole,
        content: &str,
        activity: Option<&str>,
    ) -> ConversationMessage {
        ConversationMessage {
            generation_metadata: None,
            role,
            content: content.to_string(),
            activity_summary: activity.map(str::to_string),
            submitted_content: None,
            turn_id: None,
            created_at: None,
        }
    }

    use ConversationMessageRole::{Assistant, User};
    use ExternalTranscriptEntryKind::{Assistant as Reply, Note, Tool, User as Prompt};

    #[test]
    fn each_tool_maps_to_the_provider_that_talks_to_it() {
        assert_eq!(
            external_provider_id(ExternalSessionSource::Claude),
            ProviderId::Anthropic
        );
        assert_eq!(
            external_provider_id(ExternalSessionSource::Codex),
            ProviderId::Openai
        );
        assert_eq!(
            external_provider_id(ExternalSessionSource::Vibe),
            ProviderId::Mistral
        );
        assert_eq!(
            external_provider_id(ExternalSessionSource::Google),
            ProviderId::Google
        );
        assert_eq!(
            external_provider_id(ExternalSessionSource::Antigravity),
            ProviderId::Google
        );
    }

    #[test]
    fn replies_merge_and_tool_calls_fold_into_activity() {
        let messages = external_transcript_to_conversation_messages(
            &transcript(vec![
                entry(Note, "/model", Some("Command")),
                entry(Prompt, "List files", None),
                entry(Reply, "Checking.", None),
                entry(Tool, "ls", Some("Bash · List files")),
                entry(Tool, "ls -a", Some("Bash · List all")),
                entry(Tool, "a.txt", Some("Read · a.txt")),
                entry(Reply, "Two files.", None),
                entry(Prompt, "Thanks", None),
                entry(Prompt, "Also this", None),
                entry(Tool, "x", Some("Edit · x")),
            ]),
            ConversionOptions::default(),
        );
        assert_eq!(
            messages,
            [
                message(User, "List files", None),
                message(
                    Assistant,
                    "Checking.\n\nTwo files.",
                    Some("Tools used: Bash ×2, Read")
                ),
                message(User, "Thanks\n\nAlso this", None),
                message(
                    Assistant,
                    "[No reply text; tool activity only]",
                    Some("Tools used: Edit")
                ),
            ]
        );
    }

    #[test]
    fn the_newest_turns_are_kept_within_the_size_limit() {
        let old_reply = "old reply ".repeat(10);
        let messages = external_transcript_to_conversation_messages(
            &transcript(vec![
                entry(Prompt, "old prompt", None),
                entry(Reply, &old_reply, None),
                entry(Prompt, "new prompt", None),
                entry(Reply, "new reply", None),
            ]),
            ConversionOptions {
                max_chars: Some(40),
                include_tool_details: false,
            },
        );
        assert_eq!(
            messages,
            [
                message(
                    User,
                    "[Imported from Claude Code session abc; 2 earlier messages omitted]\n\nnew prompt",
                    None
                ),
                message(Assistant, "new reply", None),
            ]
        );
    }

    #[test]
    fn imported_history_keeps_tool_output_failures_and_reply_order() {
        let mut failed = entry(
            Tool,
            "exit 7\npermission denied\n```embedded fence```",
            Some("Bash"),
        );
        failed.status = Some(ExternalTranscriptEntryStatus::Failed);
        let messages = external_transcript_to_conversation_messages(
            &transcript(vec![
                entry(Prompt, "task", None),
                entry(Reply, "before tool", None),
                failed,
                entry(Reply, "after tool", None),
            ]),
            ConversionOptions {
                max_chars: None,
                include_tool_details: true,
            },
        );
        let content = &messages[1].content;
        let at = |text: &str| content.find(text).unwrap();
        assert!(at("before tool") < at("permission denied"));
        assert!(at("permission denied") < at("after tool"));
        assert!(content.contains("failed"));
        assert!(content.contains("````text"));
        assert!(
            messages[1]
                .activity_summary
                .as_deref()
                .unwrap()
                .contains("Bash (failed)")
        );
    }

    fn summary(
        source: ExternalSessionSource,
        id: &str,
        cwd: Option<&str>,
    ) -> ExternalSessionSummary {
        ExternalSessionSummary {
            source,
            id: id.to_string(),
            title: "Title".to_string(),
            cwd: cwd.map(str::to_string),
            updated_at: "2026-09-30T10:00:00.000Z".to_string(),
            model: None,
            message_count: None,
            file_path: None,
        }
    }

    fn launch(source: ExternalSessionSource, cwd: Option<&str>) -> ExternalResumeLaunchResult {
        let host = Fixture::temporary().host();
        let resolve = |source: ExternalSessionSource| Ok(format!("/bin/{}-cli", source.id()));
        let exists = |path: &str| path != "/gone";
        let options = ResumeLaunchOptions {
            fallback_cwd: "/current".to_string(),
            resolve_executable: Some(&resolve),
            folder_exists: Some(&exists),
            ..ResumeLaunchOptions::default()
        };
        build_external_resume_launch(&summary(source, "abc-123", cwd), &options, &host).unwrap()
    }

    fn refusal(result: ExternalResumeLaunchResult) -> String {
        match result {
            ExternalResumeLaunchResult::Refused { message } => message,
            ExternalResumeLaunchResult::Launch(launch) => panic!("launched {launch:?}"),
        }
    }

    #[test]
    fn each_tool_resumes_by_session_id_in_the_sessions_folder() {
        let cases = [
            (
                ExternalSessionSource::Claude,
                "Claude Code",
                "/bin/claude-cli",
                ["--resume", "abc-123"],
            ),
            (
                ExternalSessionSource::Codex,
                "Codex",
                "/bin/codex-cli",
                ["resume", "abc-123"],
            ),
            (
                ExternalSessionSource::Vibe,
                "Mistral Vibe",
                "/bin/vibe-cli",
                ["--resume", "abc-123"],
            ),
            (
                ExternalSessionSource::Google,
                "Google",
                "/bin/google-cli",
                ["--conversation", "abc-123"],
            ),
            (
                ExternalSessionSource::Antigravity,
                "Google",
                "/bin/antigravity-cli",
                ["--conversation", "abc-123"],
            ),
        ];
        for (source, name, executable, args) in cases {
            assert_eq!(
                launch(source, Some("/work")),
                ExternalResumeLaunchResult::Launch(ExternalResumeLaunch {
                    display_name: name.to_string(),
                    executable: executable.to_string(),
                    args: args.map(str::to_string).to_vec(),
                    cwd: "/work".to_string(),
                })
            );
        }
    }

    #[test]
    fn a_gone_or_unknown_folder_is_refused_for_every_tool() {
        let gone = refusal(launch(ExternalSessionSource::Codex, Some("/gone")));
        assert!(gone.contains("no longer exists: /gone"), "{gone}");
        for &source in ExternalSessionSource::ALL {
            let unknown = refusal(launch(source, None));
            assert!(unknown.contains("original folder"), "{unknown}");
        }
    }

    #[test]
    fn option_like_and_control_character_identifiers_are_refused_before_any_lookup() {
        let host = Fixture::temporary().host();
        let resolve = |_: ExternalSessionSource| -> Result<String, String> {
            Err("must not resolve invalid native IDs".to_string())
        };
        let exists = |_: &str| true;
        let options = ResumeLaunchOptions {
            fallback_cwd: "/fixture".to_string(),
            resolve_executable: Some(&resolve),
            folder_exists: Some(&exists),
            ..ResumeLaunchOptions::default()
        };
        for id in [
            "--dangerously-skip-permissions",
            "bad\nidentity",
            "bad identity",
        ] {
            let mut invalid = summary(ExternalSessionSource::Claude, id, Some("/fixture"));
            invalid.title = "invalid".to_string();
            invalid.updated_at = "2026-10-21T00:00:00Z".to_string();
            let result = build_external_resume_launch(&invalid, &options, &host).unwrap();
            assert!(
                matches!(result, ExternalResumeLaunchResult::Refused { .. }),
                "{id:?}"
            );
        }
    }

    #[test]
    fn a_relative_saved_folder_is_never_resolved_against_a_guess() {
        refusal(launch(
            ExternalSessionSource::Codex,
            Some("relative/project"),
        ));
    }
}

//! Replays Claude Code session listing and transcript reading against the reference
//! (`parity/core/external_sessions_claude.ts`): project folders named from working folders,
//! bounded head and tail reads, titles, models, tool pairing and injected context.

#![cfg(unix)]

#[path = "external_sessions_support.rs"]
mod support;

use serde::Deserialize;
use serde_json::Value;
use support::{Fixture, context, options, replay_store_cases};
use ubume_core::external_sessions::claude_sessions::{
    encode_claude_project_dir, list_claude_sessions, read_claude_transcript,
};
use ubume_core::external_sessions::types::{ExternalSessionScope, ExternalSessionSummary};
use ubume_core::host::Host;
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
struct Encoding {
    cwd: String,
    encoded: String,
}

fn transcript(fixture: &Fixture, host: &Host, summary: &Value) -> Value {
    let summary: ExternalSessionSummary = fixture.materialize(summary);
    fixture.outcome(read_claude_transcript(&summary, host))
}

#[test]
fn claude_sessions_match_the_reference() {
    let golden: Value = load_golden("core", "external_sessions_claude.json");
    let report = replay_store_cases(
        &golden,
        |fixture, host, call| match call["kind"].as_str() {
            Some("list") => {
                let scope: ExternalSessionScope = fixture.materialize(&call["scope"]);
                let options = options(fixture, &call["options"]);
                fixture.outcome(Ok(list_claude_sessions(&scope, &context(host, &options))))
            }
            _ => transcript(fixture, host, &call["summary"]),
        },
        transcript,
    );
    report.finish("claude sessions");
}

#[test]
fn project_folder_names_match_the_reference() {
    let golden: Value = load_golden("core", "external_sessions_claude.json");
    let encodings: Vec<Encoding> = serde_json::from_value(golden["encodings"].clone()).unwrap();
    let mut report = Report::default();
    for encoding in &encodings {
        report.check(
            || format!("{:?}", encoding.cwd),
            encode_claude_project_dir(&encoding.cwd),
            encoding.encoded.clone(),
        );
    }
    report.finish("claude project folder names");
}

/// The reference's own tests (`claudeSessions.test.ts`).
mod reference {
    use std::fs;
    use std::path::Path;
    use std::time::{Duration, UNIX_EPOCH};

    use serde_json::{Value, json};
    use ubume_core::external_sessions::claude_sessions::{
        encode_claude_project_dir, list_claude_sessions, read_claude_transcript,
    };
    use ubume_core::external_sessions::store_io::resolve_home;
    use ubume_core::external_sessions::types::{
        ExternalSessionOptions, ExternalSessionScope, ExternalSessionSource, ExternalSessionSummary,
    };
    use ubume_core::time::parse_iso;

    use super::support::{Fixture, KOLKATA, context};

    const WORKSPACE: &str = "/work/my app";

    fn write_lines(path: &Path, records: &[Value]) {
        let text: Vec<String> = records.iter().map(Value::to_string).collect();
        fs::write(path, format!("{}\n", text.join("\n"))).unwrap();
    }

    fn write_session(home: &str, cwd: &str, id: &str, records: &[Value], mtime: &str) -> String {
        let dir = Path::new(home)
            .join(".claude/projects")
            .join(encode_claude_project_dir(cwd));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{id}.jsonl"));
        write_lines(&path, records);
        let time = UNIX_EPOCH + Duration::from_millis(parse_iso(mtime, KOLKATA).unwrap() as u64);
        fs::File::open(&path).unwrap().set_modified(time).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn user(cwd: &str, id: &str, content: Value, extra: Value) -> Value {
        let mut record = json!({
            "type": "user",
            "cwd": cwd,
            "sessionId": id,
            "entrypoint": "cli",
            "timestamp": "2026-09-30T10:00:00.000Z",
            "message": { "role": "user", "content": content },
        });
        if let (Some(record), Some(extra)) = (record.as_object_mut(), extra.as_object()) {
            record.extend(extra.clone());
        }
        record
    }

    fn assistant(id: &str, content: Value) -> Value {
        json!({
            "type": "assistant",
            "sessionId": id,
            "timestamp": "2026-09-30T10:00:05.000Z",
            "message": { "role": "assistant", "model": "claude-opus-5-5", "content": content },
        })
    }

    fn home_only(home: &str) -> ExternalSessionOptions {
        ExternalSessionOptions {
            home: Some(home.to_string()),
            env: Some(Default::default()),
        }
    }

    #[test]
    fn project_folders_are_named_like_claude_code_names_them() {
        assert_eq!(
            encode_claude_project_dir("/home/k9-vortex/Development/2-TypeScript/8-Ubume CLI"),
            "-home-k9-vortex-Development-2-TypeScript-8-Ubume-CLI"
        );
    }

    #[test]
    fn this_folders_sessions_are_listed_with_the_best_available_title() {
        let fixture = Fixture::temporary();
        let host = fixture.host();
        let home = format!("{}/home", fixture.base);
        let none = Value::Null;
        write_session(
            &home,
            WORKSPACE,
            "aaa",
            &[
                user(
                    WORKSPACE,
                    "aaa",
                    json!("<local-command-caveat>ignored</local-command-caveat>"),
                    json!({ "isMeta": true }),
                ),
                user(
                    WORKSPACE,
                    "aaa",
                    json!("Fix the flaky resume test please"),
                    none.clone(),
                ),
                assistant("aaa", json!([{ "type": "text", "text": "Looking." }])),
                json!({ "type": "ai-title", "aiTitle": "Fix flaky resume test", "sessionId": "aaa" }),
            ],
            "2026-09-30T10:00:00.000Z",
        );
        write_session(
            &home,
            WORKSPACE,
            "bbb",
            &[
                user(
                    WORKSPACE,
                    "bbb",
                    json!([{ "type": "text", "text": "Rename the package" }]),
                    none.clone(),
                ),
                json!({ "type": "ai-title", "aiTitle": "Rename package", "sessionId": "bbb" }),
                json!({ "type": "custom-title", "customTitle": "My rename", "sessionId": "bbb" }),
            ],
            "2026-09-30T12:00:00.000Z",
        );
        write_session(
            &home,
            WORKSPACE,
            "meta-only",
            &[user(
                WORKSPACE,
                "meta-only",
                json!("<command-name>/clear</command-name>"),
                none.clone(),
            )],
            "2026-09-30T13:00:00.000Z",
        );
        write_session(
            &home,
            WORKSPACE,
            "print-run",
            &[user(
                WORKSPACE,
                "print-run",
                json!("Ubume headless prompt"),
                json!({ "entrypoint": "sdk-cli" }),
            )],
            "2026-09-30T14:00:00.000Z",
        );
        write_session(
            &home,
            "/elsewhere",
            "ccc",
            &[user("/elsewhere", "ccc", json!("Other project"), none)],
            "2026-09-30T15:00:00.000Z",
        );
        let options = home_only(&home);
        let scope = ExternalSessionScope::Workspace {
            root: WORKSPACE.to_string(),
        };
        let sessions = list_claude_sessions(&scope, &context(&host, &options));
        let rows: Vec<(&str, &str)> = sessions
            .iter()
            .map(|session| (session.id.as_str(), session.title.as_str()))
            .collect();
        assert_eq!(
            rows,
            [
                ("print-run", "Ubume headless prompt"),
                ("bbb", "My rename"),
                ("aaa", "Fix flaky resume test"),
            ]
        );
        assert_eq!(sessions[2].model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(sessions[2].cwd.as_deref(), Some(WORKSPACE));
        assert_eq!(sessions[2].updated_at, "2026-09-30T10:00:00.000Z");
    }

    #[test]
    fn every_project_is_listed_from_the_configured_claude_folder() {
        let fixture = Fixture::temporary();
        let host = fixture.host();
        let home = format!("{}/home", fixture.base);
        let config_home = format!("{home}/custom");
        write_session(
            &home,
            WORKSPACE,
            "default-dir",
            &[user(
                WORKSPACE,
                "default-dir",
                json!("Should not be read"),
                Value::Null,
            )],
            "2026-09-30T10:00:00.000Z",
        );
        let custom = Path::new(&config_home)
            .join("projects")
            .join(encode_claude_project_dir("/elsewhere"));
        fs::create_dir_all(&custom).unwrap();
        write_lines(
            &custom.join("ccc.jsonl"),
            &[user(
                "/elsewhere",
                "ccc",
                json!("Other project"),
                Value::Null,
            )],
        );
        fs::create_dir(custom.join("memory")).unwrap();
        let options = ExternalSessionOptions {
            home: Some(home),
            env: Some(
                [("CLAUDE_CONFIG_DIR".to_string(), config_home)]
                    .into_iter()
                    .collect(),
            ),
        };
        let sessions = list_claude_sessions(&ExternalSessionScope::All, &context(&host, &options));
        let rows: Vec<(&str, &str, Option<&str>)> = sessions
            .iter()
            .map(|session| {
                (
                    session.id.as_str(),
                    session.title.as_str(),
                    session.cwd.as_deref(),
                )
            })
            .collect();
        assert_eq!(rows, [("ccc", "Other project", Some("/elsewhere"))]);
    }

    #[test]
    fn a_missing_claude_store_lists_nothing() {
        let fixture = Fixture::temporary();
        let host = fixture.host();
        let options = home_only(&format!("{}/home", fixture.base));
        assert!(
            list_claude_sessions(&ExternalSessionScope::All, &context(&host, &options)).is_empty()
        );
    }

    #[test]
    fn a_transcript_pairs_tool_calls_with_results_and_skips_injected_context() {
        let fixture = Fixture::temporary();
        let host = fixture.host();
        let home = format!("{}/home", fixture.base);
        let none = Value::Null;
        let mut side_work = assistant("ddd", json!([{ "type": "text", "text": "side work" }]));
        side_work["isSidechain"] = json!(true);
        let path = write_session(
            &home,
            WORKSPACE,
            "ddd",
            &[
                user(
                    WORKSPACE,
                    "ddd",
                    json!(
                        "<command-name>/model</command-name>\n<command-message>model</command-message>"
                    ),
                    none.clone(),
                ),
                user(
                    WORKSPACE,
                    "ddd",
                    json!("<local-command-stdout>Set model</local-command-stdout>"),
                    none.clone(),
                ),
                user(
                    WORKSPACE,
                    "ddd",
                    json!([
                        { "type": "text", "text": "<system-reminder>injected</system-reminder>" },
                        { "type": "text", "text": "List the files" },
                    ]),
                    none.clone(),
                ),
                assistant(
                    "ddd",
                    json!([{ "type": "thinking", "thinking": "hidden" }, { "type": "text", "text": "Sure." }]),
                ),
                assistant(
                    "ddd",
                    json!([{ "type": "tool_use", "id": "tool-1", "name": "Bash", "input": { "command": "ls -la", "description": "List files" } }]),
                ),
                user(
                    WORKSPACE,
                    "ddd",
                    json!([{ "type": "tool_result", "tool_use_id": "tool-1", "content": [{ "type": "text", "text": "a.txt\nb.txt" }] }]),
                    none,
                ),
                side_work,
                assistant("ddd", json!([{ "type": "text", "text": "Two files." }])),
                assistant("ddd", json!([{ "type": "text", "text": "Done." }])),
                assistant(
                    "ddd",
                    json!([{ "type": "tool_use", "id": "tool-2", "name": "Skill", "input": { "skill": "superpowers:brainstorming", "args": 3 } }]),
                ),
            ],
            "2026-09-30T10:00:00.000Z",
        );
        let summary = ExternalSessionSummary {
            source: ExternalSessionSource::Claude,
            id: "ddd".to_string(),
            title: "t".to_string(),
            cwd: Some(WORKSPACE.to_string()),
            updated_at: "2026-09-30T10:00:00.000Z".to_string(),
            model: None,
            message_count: None,
            file_path: Some(path),
        };
        let transcript = read_claude_transcript(&summary, &host).unwrap();
        let entries: Vec<(&str, &str, &str)> = transcript
            .entries
            .iter()
            .map(|entry| (entry.kind.id(), entry.title.as_str(), entry.text.as_str()))
            .collect();
        assert_eq!(
            entries,
            [
                ("note", "Command", "/model"),
                ("user", "You", "List the files"),
                ("assistant", "Claude", "Sure."),
                ("tool", "Bash · List files", "ls -la\n\na.txt\nb.txt"),
                ("assistant", "Claude", "Two files.\n\nDone."),
                (
                    "tool",
                    "Skill · superpowers:brainstorming",
                    "{\n  \"skill\": \"superpowers:brainstorming\",\n  \"args\": 3\n}",
                ),
            ]
        );
        assert_eq!(
            transcript.entries[1].timestamp.as_deref(),
            Some("2026-09-30T10:00:00.000Z")
        );
    }

    #[test]
    fn a_home_override_comes_before_the_injected_user_profile() {
        let fixture = Fixture::temporary();
        let host = fixture.host();
        let env = || {
            Some(
                [("USERPROFILE".to_string(), "C:\\Users\\tester".to_string())]
                    .into_iter()
                    .collect(),
            )
        };
        let profile = ExternalSessionOptions {
            home: None,
            env: env(),
        };
        assert_eq!(resolve_home(&context(&host, &profile)), "C:\\Users\\tester");
        let both = ExternalSessionOptions {
            home: Some("/fixtures".to_string()),
            env: env(),
        };
        assert_eq!(resolve_home(&context(&host, &both)), "/fixtures");
    }
}

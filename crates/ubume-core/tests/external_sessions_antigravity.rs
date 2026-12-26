//! Replays Antigravity session listing and transcript reading against the reference
//! (`parity/core/external_sessions_antigravity.ts`): summary databases of every schema, time
//! and folder spelling, step databases decoded from protobuf, and the prompt history.

#![cfg(unix)]

#[path = "external_sessions_support.rs"]
mod support;

use serde_json::Value;
use support::{context, options, replay_store_cases};
use ubume_core::external_sessions::antigravity_sessions::{
    list_antigravity_sessions, read_antigravity_transcript,
};
use ubume_core::external_sessions::types::{ExternalSessionScope, ExternalSessionSummary};
use ubume_testkit::load_golden;

#[test]
fn antigravity_sessions_match_the_reference() {
    let golden: Value = load_golden("core", "external_sessions_antigravity.json");
    let report = replay_store_cases(
        &golden,
        |fixture, host, call| {
            let options = options(fixture, &call["options"]);
            let context = context(host, &options);
            match call["kind"].as_str() {
                Some("list") => {
                    let scope: ExternalSessionScope = fixture.materialize(&call["scope"]);
                    fixture.outcome(Ok(list_antigravity_sessions(&scope, &context)))
                }
                _ => {
                    let summary: ExternalSessionSummary = fixture.materialize(&call["summary"]);
                    fixture.outcome(Ok(read_antigravity_transcript(&summary, &context)))
                }
            }
        },
        |_, _, summary| panic!("no transcripts are recorded for {summary}"),
    );
    report.finish("antigravity sessions");
}

/// The reference's own tests (`antigravitySessions.test.ts`).
mod reference {
    use std::fs;
    use std::path::{Path, PathBuf};

    use serde_json::{Value, json};
    use ubume_core::external_sessions::antigravity_sessions::{
        list_antigravity_sessions, read_antigravity_transcript,
    };
    use ubume_core::external_sessions::types::{
        ExternalSessionOptions, ExternalSessionScope, ExternalSessionSource, ExternalSessionSummary,
    };
    use ubume_core::time::parse_iso;

    use super::support::{Fixture, KOLKATA, context};

    const WORKSPACE: &str = "/work/my app";
    const UUID: &str = "3bbf88f9-ca08-4a09-ae3f-178193e8c5e3";

    fn varint(mut value: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        while value > 0x7f {
            bytes.push((value & 0x7f) as u8 | 0x80);
            value >>= 7;
        }
        bytes.push(value as u8);
        bytes
    }

    /// A message whose fields 1, 2, … hold `strings` as length-delimited text.
    fn message(strings: &[&str]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for (index, text) in strings.iter().enumerate() {
            bytes.extend(varint(((index + 1) << 3) | 2));
            bytes.extend(varint(text.len()));
            bytes.extend(text.as_bytes());
        }
        bytes
    }

    fn agy_home(fixture: &Fixture) -> (String, PathBuf) {
        let home = format!("{}/home", fixture.base);
        let root = Path::new(&home).join(".gemini/antigravity-cli");
        fs::create_dir_all(root.join("conversations")).unwrap();
        (home, root)
    }

    fn options(home: &str) -> ExternalSessionOptions {
        ExternalSessionOptions {
            home: Some(home.to_string()),
            env: Some(Default::default()),
        }
    }

    fn write_summaries(root: &Path, rows: &[Value]) {
        let database = rusqlite::Connection::open(root.join("conversation_summaries.db")).unwrap();
        database
            .execute(
                "CREATE TABLE conversation_summaries (conversation_id text, title text NOT NULL DEFAULT '', preview text NOT NULL DEFAULT '', step_count integer NOT NULL DEFAULT 0, last_modified_time datetime NOT NULL, workspace_uris text NOT NULL, nesting_depth integer NOT NULL DEFAULT 0, killed numeric NOT NULL DEFAULT false, PRIMARY KEY (conversation_id))",
                [],
            )
            .unwrap();
        for row in rows {
            let urls: Vec<String> = row["folders"]
                .as_array()
                .unwrap()
                .iter()
                .map(|folder| format!("file://{}", folder.as_str().unwrap().replace(' ', "%20")))
                .collect();
            database
                .execute(
                    "INSERT INTO conversation_summaries VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                    rusqlite::params![
                        row["id"].as_str().unwrap(),
                        row["title"].as_str().unwrap_or(""),
                        row["preview"].as_str().unwrap_or(""),
                        row["steps"].as_i64().unwrap_or(3),
                        row["time"].as_str().unwrap(),
                        serde_json::to_string(&urls).unwrap(),
                        row["depth"].as_i64().unwrap_or(0),
                        row["killed"].as_i64().unwrap_or(0),
                    ],
                )
                .unwrap();
        }
    }

    fn write_steps(root: &Path, id: &str, steps: &[(i64, Vec<u8>)]) {
        let database =
            rusqlite::Connection::open(root.join("conversations").join(format!("{id}.db")))
                .unwrap();
        database
            .execute(
                "CREATE TABLE steps (idx integer, step_type integer NOT NULL DEFAULT 0, status integer NOT NULL DEFAULT 0, step_payload blob, PRIMARY KEY (idx))",
                [],
            )
            .unwrap();
        for (index, (kind, payload)) in steps.iter().enumerate() {
            database
                .execute(
                    "INSERT INTO steps (idx, step_type, step_payload) VALUES (?, ?, ?)",
                    rusqlite::params![index as i64, kind, payload],
                )
                .unwrap();
        }
    }

    fn summary(id: &str) -> ExternalSessionSummary {
        ExternalSessionSummary {
            source: ExternalSessionSource::Antigravity,
            id: id.to_string(),
            title: "t".to_string(),
            cwd: Some(WORKSPACE.to_string()),
            updated_at: "2026-09-30T00:00:00.000Z".to_string(),
            model: None,
            message_count: None,
            file_path: None,
        }
    }

    #[test]
    fn conversation_summaries_are_listed_for_this_folder() {
        let fixture = Fixture::temporary();
        let host = fixture.host();
        let (home, root) = agy_home(&fixture);
        write_summaries(
            &root,
            &[
                json!({ "id": "a1", "title": "Model identity", "time": "2026-09-30 02:59:07.896083311+00:00", "folders": [WORKSPACE] }),
                json!({ "id": "a2", "title": "", "preview": "Preview title", "time": "2026-09-30 04:00:00.5+00:00", "folders": ["/other", WORKSPACE] }),
                json!({ "id": "a3", "title": "Elsewhere", "time": "2026-09-30 05:00:00+00:00", "folders": ["/other"] }),
                json!({ "id": "empty", "title": "Nothing", "steps": 0, "time": "2026-09-30 06:00:00+00:00", "folders": [WORKSPACE] }),
                json!({ "id": "sub", "title": "Subagent", "depth": 1, "time": "2026-09-30 06:00:00+00:00", "folders": [WORKSPACE] }),
                json!({ "id": "killed", "title": "Killed", "killed": 1, "time": "2026-09-30 06:00:00+00:00", "folders": [WORKSPACE] }),
            ],
        );
        let options = options(&home);
        let context = context(&host, &options);
        let scope = ExternalSessionScope::Workspace {
            root: WORKSPACE.to_string(),
        };
        let here = list_antigravity_sessions(&scope, &context);
        let rows: Vec<(&str, &str, Option<&str>, &str)> = here
            .iter()
            .map(|session| {
                (
                    session.id.as_str(),
                    session.title.as_str(),
                    session.cwd.as_deref(),
                    session.updated_at.as_str(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                (
                    "a2",
                    "Preview title",
                    Some(WORKSPACE),
                    "2026-09-30T04:00:00.500Z"
                ),
                (
                    "a1",
                    "Model identity",
                    Some(WORKSPACE),
                    "2026-09-30T02:59:07.896Z"
                ),
            ]
        );
        let all = list_antigravity_sessions(&ExternalSessionScope::All, &context);
        let rows: Vec<(&str, Option<&str>)> = all
            .iter()
            .map(|session| (session.id.as_str(), session.cwd.as_deref()))
            .collect();
        assert_eq!(
            rows,
            [
                ("a3", Some("/other")),
                ("a2", Some("/other")),
                ("a1", Some(WORKSPACE))
            ]
        );
    }

    #[test]
    fn a_missing_antigravity_store_lists_nothing() {
        let fixture = Fixture::temporary();
        let host = fixture.host();
        let options = options(&format!("{}/home", fixture.base));
        assert!(
            list_antigravity_sessions(&ExternalSessionScope::All, &context(&host, &options))
                .is_empty()
        );
    }

    #[test]
    fn prompts_replies_and_tool_calls_come_from_step_payloads() {
        let fixture = Fixture::temporary();
        let host = fixture.host();
        let (home, root) = agy_home(&fixture);
        let expanded = format!("\n${UUID}\"${UUID}");
        write_steps(
            &root,
            "a1",
            &[
                (
                    14,
                    message(&[
                        UUID,
                        &expanded,
                        "hello there",
                        "hello there",
                        "command(*)",
                        "command_assessor",
                        "command_assessor",
                    ]),
                ),
                // A planning step that only calls a tool has no reply text of its own.
                (
                    15,
                    message(&[
                        "bot-d1cc57b2",
                        "sessionID",
                        "-3750763034362895579",
                        UUID,
                        "call_1170319",
                        "run_command",
                        "{\"CommandLine\":\"ls\"}",
                    ]),
                ),
                (
                    132,
                    message(&[
                        "call_1170319",
                        "run_command",
                        "{\"CommandLine\":\"ls\",\"Cwd\":\"/work\"}",
                        UUID,
                        "toolSummary",
                        "List directory contents",
                        "\nThe command exited with code 0.\nOutput:\na.txt",
                        "type.googleapis.com/gemini_coder.Step",
                    ]),
                ),
                (
                    101,
                    message(&["internal bookkeeping", "internal bookkeeping"]),
                ),
                (
                    15,
                    message(&[
                        "bot-d1cc57b2",
                        "sessionID",
                        UUID,
                        "I'm running on **GPT**.",
                        "User asks which model; the reasoning is longer than the reply itself.",
                        "I'm running on **GPT**.",
                    ]),
                ),
                // Slash commands store the typed text once and an expanded copy for the model.
                (
                    14,
                    message(&[
                        UUID,
                        "/plan Rename the project",
                        "plan",
                        "<PLAN>expanded instructions</PLAN>",
                        " Rename the project",
                        "command(*)",
                    ]),
                ),
            ],
        );
        let options = options(&home);
        let transcript = read_antigravity_transcript(&summary("a1"), &context(&host, &options));
        let entries: Vec<(&str, &str, &str)> = transcript
            .entries
            .iter()
            .map(|entry| (entry.kind.id(), entry.title.as_str(), entry.text.as_str()))
            .collect();
        assert_eq!(
            entries,
            [
                ("user", "You", "hello there"),
                (
                    "tool",
                    "run_command · List directory contents",
                    "ls\n\nThe command exited with code 0.\nOutput:\na.txt",
                ),
                ("assistant", "Antigravity", "I'm running on **GPT**."),
                ("user", "You", "/plan Rename the project"),
            ]
        );
        assert!(
            transcript
                .notice
                .unwrap_or_default()
                .contains("best-effort")
        );
    }

    #[test]
    fn the_prompt_history_stands_in_for_a_missing_step_database() {
        let fixture = Fixture::temporary();
        let host = fixture.host();
        let (home, root) = agy_home(&fixture);
        fs::write(root.join("conversations/old.pb"), "binary").unwrap();
        let at = |iso: &str| parse_iso(iso, KOLKATA).unwrap() as i64;
        let history = [
            json!({ "display": "First prompt", "timestamp": at("2026-09-30T10:00:00.000Z"), "workspace": WORKSPACE, "conversationId": "old" }),
            json!({ "display": "/btw hello", "timestamp": at("2026-09-30T10:01:00.000Z"), "workspace": WORKSPACE, "conversationId": "old", "type": "slash_command" }),
            json!({ "display": "Other conversation", "timestamp": at("2026-09-30T10:02:00.000Z"), "workspace": WORKSPACE, "conversationId": "other" }),
            json!({ "display": "Second prompt", "timestamp": at("2026-09-30T10:03:00.000Z"), "workspace": WORKSPACE, "conversationId": "old" }),
        ];
        let lines: Vec<String> = history.iter().map(Value::to_string).collect();
        fs::write(root.join("history.jsonl"), lines.join("\n")).unwrap();
        let options = options(&home);
        let transcript = read_antigravity_transcript(&summary("old"), &context(&host, &options));
        let entries: Vec<(&str, &str, Option<&str>)> = transcript
            .entries
            .iter()
            .map(|entry| {
                (
                    entry.kind.id(),
                    entry.text.as_str(),
                    entry.timestamp.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            entries,
            [
                ("user", "First prompt", Some("2026-09-30T10:00:00.000Z")),
                ("user", "Second prompt", Some("2026-09-30T10:03:00.000Z")),
            ]
        );
        assert!(
            transcript
                .notice
                .unwrap_or_default()
                .to_lowercase()
                .contains("prompts only")
        );
    }

    #[test]
    fn rejects_traversal_conversation_ids_and_encodes_question_mark_and_hash_in_sqlite_file_uris() {
        let fixture = Fixture::temporary();
        let host = fixture.host();
        let (home, root) = agy_home(&fixture);
        let options = options(&home);
        let traversal =
            read_antigravity_transcript(&summary("../../etc/passwd"), &context(&host, &options));
        assert!(traversal.entries.is_empty());

        // A database whose path contains '?' or '#' opens without URI injection.
        let odd_dir = root.join("conversations").join("sub?dir#1");
        fs::create_dir_all(&odd_dir).unwrap();
        let missing = odd_dir.join("missing?#.db");
        assert!(
            ubume_core::external_sessions::store_io::open_readonly_database(
                &host,
                &missing.to_string_lossy()
            )
            .is_none()
        );
    }
}

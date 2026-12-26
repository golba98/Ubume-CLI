//! Replays Codex session listing and transcript reading against the reference
//! (`parity/core/external_sessions_codex.ts`): thread indexes of every schema and age, the
//! rollout scan they fall back to, and rollout files of every shape, over synthetic stores.

#![cfg(unix)]

#[path = "external_sessions_support.rs"]
mod support;

use serde_json::Value;
use support::{Fixture, context, options, replay_store_cases};
use ubume_core::external_sessions::codex_sessions::{list_codex_sessions, read_codex_transcript};
use ubume_core::external_sessions::types::{ExternalSessionScope, ExternalSessionSummary};
use ubume_core::host::Host;
use ubume_testkit::load_golden;

fn transcript(fixture: &Fixture, host: &Host, summary: &Value) -> Value {
    let summary: ExternalSessionSummary = fixture.materialize(summary);
    fixture.outcome(read_codex_transcript(&summary, host))
}

#[test]
fn codex_sessions_match_the_reference() {
    let golden: Value = load_golden("core", "external_sessions_codex.json");
    let report = replay_store_cases(
        &golden,
        |fixture, host, call| match call["kind"].as_str() {
            Some("list") => {
                let scope: ExternalSessionScope = fixture.materialize(&call["scope"]);
                let options = options(fixture, &call["options"]);
                fixture.outcome(Ok(list_codex_sessions(&scope, &context(host, &options))))
            }
            _ => transcript(fixture, host, &call["summary"]),
        },
        transcript,
    );
    report.finish("codex sessions");
}

/// The reference's own tests (`codexSessions.test.ts`).
mod reference {
    use std::fs;
    use std::path::Path;
    use std::time::{Duration, UNIX_EPOCH};

    use serde_json::{Value, json};
    use ubume_core::external_sessions::codex_sessions::{
        list_codex_sessions, read_codex_transcript,
    };
    use ubume_core::external_sessions::types::{
        ExternalSessionOptions, ExternalSessionScope, ExternalSessionSource, ExternalSessionSummary,
    };
    use ubume_core::time::parse_iso;

    use super::support::{Fixture, KOLKATA, context};

    const WORKSPACE: &str = "/work/app";

    fn millis(iso: &str) -> f64 {
        parse_iso(iso, KOLKATA).unwrap()
    }

    fn write_rollout(home: &str, name: &str, records: &[Value], mtime: &str) -> String {
        let dir = Path::new(home).join("sessions/2026/09/30");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        let text: Vec<String> = records.iter().map(Value::to_string).collect();
        fs::write(&path, format!("{}\n", text.join("\n"))).unwrap();
        fs::File::open(&path)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_millis(millis(mtime) as u64))
            .unwrap();
        path.to_string_lossy().into_owned()
    }

    fn meta(id: &str, cwd: &str, source: &str) -> Value {
        json!({
            "timestamp": "2026-09-30T10:00:00.000Z",
            "type": "session_meta",
            "payload": {
                "id": id,
                "cwd": cwd,
                "source": source,
                "originator": "codex-tui",
                "base_instructions": { "text": "long instructions" },
            },
        })
    }

    fn message(role: &str, text: &str, timestamp: &str) -> Value {
        let kind = if role == "assistant" {
            "output_text"
        } else {
            "input_text"
        };
        json!({
            "timestamp": timestamp,
            "type": "response_item",
            "payload": { "type": "message", "role": role, "content": [{ "type": kind, "text": text }] },
        })
    }

    fn user(text: &str) -> Value {
        message("user", text, "2026-09-30T10:00:01.000Z")
    }

    fn write_state_db(home: &str, rows: &[Value]) {
        let database = rusqlite::Connection::open(Path::new(home).join("state_5.sqlite")).unwrap();
        database
            .execute(
                "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, source TEXT NOT NULL, cwd TEXT NOT NULL, title TEXT NOT NULL, archived INTEGER NOT NULL DEFAULT 0, first_user_message TEXT NOT NULL DEFAULT '', model TEXT, name TEXT, updated_at_ms INTEGER)",
                [],
            )
            .unwrap();
        for row in rows {
            let text = |key: &str, default: &str| row[key].as_str().unwrap_or(default).to_string();
            let optional = |key: &str| row[key].as_str().map(str::to_string);
            let updated_ms = row["updated_at_ms"].as_i64().unwrap();
            database
                .execute(
                    "INSERT INTO threads (id, rollout_path, created_at, updated_at, source, cwd, title, archived, first_user_message, model, name, updated_at_ms) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    rusqlite::params![
                        text("id", ""),
                        text("rollout_path", ""),
                        0,
                        updated_ms / 1000,
                        text("source", "cli"),
                        text("cwd", ""),
                        text("title", ""),
                        row["archived"].as_i64().unwrap_or(0),
                        text("first_user_message", ""),
                        optional("model"),
                        optional("name"),
                        updated_ms,
                    ],
                )
                .unwrap();
        }
    }

    fn workspace() -> ExternalSessionScope {
        ExternalSessionScope::Workspace {
            root: WORKSPACE.to_string(),
        }
    }

    fn codex_home(home: &str) -> ExternalSessionOptions {
        ExternalSessionOptions {
            home: None,
            env: Some(
                [("CODEX_HOME".to_string(), home.to_string())]
                    .into_iter()
                    .collect(),
            ),
        }
    }

    #[test]
    fn the_thread_index_lists_exec_runs_and_hides_archived_and_empty_threads() {
        let fixture = Fixture::temporary();
        let host = fixture.host();
        let home = format!("{}/codex", fixture.base);
        let at = |iso: &str| millis(iso) as i64;
        write_state_db(
            &home,
            &[
                json!({ "id": "t-named", "cwd": WORKSPACE, "title": "Fix the build", "name": "Build fix", "first_user_message": "Fix the build", "model": "gpt-6.1", "updated_at_ms": at("2026-09-30T12:00:00.000Z") }),
                json!({ "id": "t-plain", "cwd": WORKSPACE, "title": "Explain\nthe   parser", "first_user_message": "Explain the parser", "updated_at_ms": at("2026-09-30T11:00:00.000Z") }),
                json!({ "id": "t-exec", "cwd": WORKSPACE, "source": "exec", "title": "Ubume run", "first_user_message": "Ubume run", "updated_at_ms": at("2026-09-30T13:00:00.000Z") }),
                json!({ "id": "t-archived", "cwd": WORKSPACE, "archived": 1, "title": "Old", "first_user_message": "Old", "updated_at_ms": at("2026-09-30T14:00:00.000Z") }),
                json!({ "id": "t-empty", "cwd": WORKSPACE, "title": "", "first_user_message": "", "updated_at_ms": at("2026-09-30T15:00:00.000Z") }),
                json!({ "id": "t-other", "cwd": "/elsewhere", "title": "Other", "first_user_message": "Other", "updated_at_ms": at("2026-09-30T16:00:00.000Z") }),
            ],
        );
        let options = codex_home(&home);
        let here = list_codex_sessions(&workspace(), &context(&host, &options));
        let rows: Vec<(&str, &str, &str)> = here
            .iter()
            .map(|session| {
                (
                    session.id.as_str(),
                    session.title.as_str(),
                    session.updated_at.as_str(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("t-exec", "Ubume run", "2026-09-30T13:00:00.000Z"),
                ("t-named", "Build fix", "2026-09-30T12:00:00.000Z"),
                ("t-plain", "Explain the parser", "2026-09-30T11:00:00.000Z"),
            ]
        );
        assert_eq!(here[1].model.as_deref(), Some("gpt-6.1"));

        let all = list_codex_sessions(&ExternalSessionScope::All, &context(&host, &options));
        let ids: Vec<&str> = all.iter().map(|session| session.id.as_str()).collect();
        assert_eq!(ids, ["t-other", "t-exec", "t-named", "t-plain"]);
    }

    #[test]
    fn rollout_files_stand_in_for_an_unusable_thread_index() {
        let fixture = Fixture::temporary();
        let host = fixture.host();
        let home = format!("{}/codex", fixture.base);
        fs::write(Path::new(&home).join("state_5.sqlite"), "not a database").unwrap();
        write_rollout(
            &home,
            "rollout-2026-09-30T10-00-00-aaa.jsonl",
            &[
                meta("aaa", WORKSPACE, "cli"),
                user("<environment_context>\n  <cwd>/work/app</cwd>\n</environment_context>"),
                user("Add a settings page"),
            ],
            "2026-09-30T10:00:00.000Z",
        );
        write_rollout(
            &home,
            "rollout-2026-09-30T11-00-00-bbb.jsonl",
            &[meta("bbb", WORKSPACE, "cli"), user("Rename things")],
            "2026-09-30T11:00:00.000Z",
        );
        write_rollout(
            &home,
            "rollout-2026-09-30T12-00-00-exec.jsonl",
            &[meta("exec", WORKSPACE, "exec"), user("Ubume run")],
            "2026-09-30T10:00:00.000Z",
        );
        write_rollout(
            &home,
            "rollout-2026-09-30T13-00-00-empty.jsonl",
            &[meta("empty", WORKSPACE, "cli")],
            "2026-09-30T10:00:00.000Z",
        );
        fs::write(
            Path::new(&home).join("session_index.jsonl"),
            format!(
                "{}\n",
                json!({ "id": "bbb", "thread_name": "Rename pass", "updated_at": "2026-09-30T11:00:00Z" })
            ),
        )
        .unwrap();
        let options = codex_home(&home);
        let sessions = list_codex_sessions(&workspace(), &context(&host, &options));
        let rows: Vec<(&str, &str)> = sessions
            .iter()
            .map(|session| (session.id.as_str(), session.title.as_str()))
            .collect();
        // `exec` and `aaa` share a time; the reference leaves equal times in folder order.
        assert_eq!(rows[0], ("bbb", "Rename pass"));
        let mut rest = rows[1..].to_vec();
        rest.sort();
        assert_eq!(
            rest,
            [("aaa", "Add a settings page"), ("exec", "Ubume run")]
        );
    }

    #[test]
    fn a_missing_codex_store_lists_nothing() {
        let fixture = Fixture::temporary();
        let host = fixture.host();
        let options = codex_home(&format!("{}/codex/missing", fixture.base));
        assert!(
            list_codex_sessions(&ExternalSessionScope::All, &context(&host, &options)).is_empty()
        );
    }

    #[test]
    fn a_transcript_shows_prompts_replies_and_tool_calls_with_their_output() {
        let fixture = Fixture::temporary();
        let host = fixture.host();
        let home = format!("{}/codex", fixture.base);
        let call = |timestamp: &str, payload: Value| json!({ "timestamp": timestamp, "type": "response_item", "payload": payload });
        let exec = "const r = await tools.exec_command({cmd:\"git status --short\", yield_time_ms: 1000});\ntext(r)";
        let path = write_rollout(
            &home,
            "rollout-2026-09-30T10-00-00-ccc.jsonl",
            &[
                meta("ccc", WORKSPACE, "cli"),
                message("developer", "system rules", "2026-09-30T10:00:01.000Z"),
                user("<environment_context>ignored</environment_context>"),
                user(
                    "# AGENTS.md instructions for /work/app\n\n<INSTRUCTIONS>rules</INSTRUCTIONS>",
                ),
                user("List files"),
                call(
                    "2026-09-30T10:00:02.000Z",
                    json!({ "type": "reasoning", "summary": [] }),
                ),
                message("assistant", "Checking.", "2026-09-30T10:00:01.000Z"),
                call(
                    "2026-09-30T10:00:03.000Z",
                    json!({ "type": "function_call", "name": "exec_command", "call_id": "c1", "arguments": json!({ "cmd": "ls" }).to_string() }),
                ),
                call(
                    "2026-09-30T10:00:04.000Z",
                    json!({ "type": "function_call_output", "call_id": "c1", "output": "a.txt" }),
                ),
                call(
                    "2026-09-30T10:00:05.000Z",
                    json!({ "type": "custom_tool_call", "name": "apply_patch", "call_id": "c2", "input": "*** Begin Patch" }),
                ),
                call(
                    "2026-09-30T10:00:06.000Z",
                    json!({ "type": "custom_tool_call_output", "call_id": "c2", "output": [{ "type": "input_text", "text": "Success" }] }),
                ),
                call(
                    "2026-09-30T10:00:06.200Z",
                    json!({ "type": "custom_tool_call", "name": "exec", "call_id": "c3", "input": exec }),
                ),
                json!({ "timestamp": "2026-09-30T10:00:06.500Z", "type": "event_msg", "payload": { "type": "agent_message", "message": "duplicate" } }),
                message("assistant", "One file.", "2026-09-30T10:00:07.000Z"),
            ],
            "2026-09-30T10:00:00.000Z",
        );
        let summary = ExternalSessionSummary {
            source: ExternalSessionSource::Codex,
            id: "ccc".to_string(),
            title: "t".to_string(),
            cwd: Some(WORKSPACE.to_string()),
            updated_at: "2026-09-30T10:00:00.000Z".to_string(),
            model: None,
            message_count: None,
            file_path: Some(path),
        };
        let transcript = read_codex_transcript(&summary, &host).unwrap();
        let entries: Vec<(&str, &str, &str)> = transcript
            .entries
            .iter()
            .map(|entry| (entry.kind.id(), entry.title.as_str(), entry.text.as_str()))
            .collect();
        assert_eq!(
            entries,
            [
                ("user", "You", "List files"),
                ("assistant", "Codex", "Checking."),
                ("tool", "exec_command · ls", "ls\n\na.txt"),
                (
                    "tool",
                    "apply_patch · *** Begin Patch",
                    "*** Begin Patch\n\nSuccess"
                ),
                ("tool", "exec · git status --short", exec),
                ("assistant", "Codex", "One file."),
            ]
        );
    }
}

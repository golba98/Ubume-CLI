//! Replays Mistral Vibe session listing and transcript reading against the reference
//! (`parity/core/external_sessions_vibe.ts`): the session folder named by `config.toml`,
//! damaged and half-written sessions, and messages with tool calls.

#![cfg(unix)]

#[path = "external_sessions_support.rs"]
mod support;

use serde_json::Value;
use support::{Fixture, context, options, replay_store_cases};
use ubume_core::external_sessions::types::{ExternalSessionScope, ExternalSessionSummary};
use ubume_core::external_sessions::vibe_sessions::{
    list_vibe_sessions, read_vibe_transcript, vibe_session_dir,
};
use ubume_core::host::Host;
use ubume_testkit::load_golden;

fn transcript(fixture: &Fixture, host: &Host, summary: &Value) -> Value {
    let summary: ExternalSessionSummary = fixture.materialize(summary);
    fixture.outcome(read_vibe_transcript(&summary, host))
}

#[test]
fn vibe_sessions_match_the_reference() {
    let golden: Value = load_golden("core", "external_sessions_vibe.json");
    let report = replay_store_cases(
        &golden,
        |fixture, host, call| match call["kind"].as_str() {
            Some("dir") => {
                let options = options(fixture, &call["options"]);
                fixture.outcome(vibe_session_dir(&context(host, &options)))
            }
            Some("list") => {
                let scope: ExternalSessionScope = fixture.materialize(&call["scope"]);
                let options = options(fixture, &call["options"]);
                fixture.outcome(list_vibe_sessions(&scope, &context(host, &options)))
            }
            _ => transcript(fixture, host, &call["summary"]),
        },
        transcript,
    );
    report.finish("vibe sessions");
}

/// The reference's own test (`vibeSessions.test.ts`).
mod reference {
    use std::fs;
    use std::path::Path;

    use serde_json::{Value, json};
    use ubume_core::external_sessions::types::{ExternalSessionOptions, ExternalSessionScope};
    use ubume_core::external_sessions::vibe_sessions::{list_vibe_sessions, read_vibe_transcript};

    use super::support::{Fixture, context};

    #[test]
    fn configured_storage_is_listed_and_read_without_writing_native_files() {
        let fixture = Fixture::temporary();
        let host = fixture.host();
        let home = format!("{}/vibe-home", fixture.base);
        fs::create_dir_all(&home).unwrap();
        fs::write(
            Path::new(&home).join("config.toml"),
            "[session_logging]\nsave_dir = \"saved\"\n",
        )
        .unwrap();
        for (id, cwd) in [("a", "/work"), ("b", "/other")] {
            let dir = Path::new(&home).join("saved").join(id);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("meta.json"),
                json!({ "session_id": id, "environment": { "working_directory": cwd }, "config": { "active_model": "chosen" } }).to_string(),
            )
            .unwrap();
            let messages = [
                json!({ "role": "system", "content": "rules" }),
                json!({ "role": "user", "content": "fix it" }),
                json!({ "role": "assistant", "content": "checking", "tool_calls": [{ "function": { "name": "read_file", "arguments": "{\"path\":\"a.ts\"}" } }] }),
                json!({ "role": "tool", "name": "read_file", "content": "source" }),
                json!({ "role": "assistant", "content": "done" }),
            ];
            let lines: Vec<String> = messages.iter().map(Value::to_string).collect();
            fs::write(dir.join("messages.jsonl"), lines.join("\n")).unwrap();
        }
        let invalid = Path::new(&home).join("saved/corrupt");
        fs::create_dir(&invalid).unwrap();
        fs::write(invalid.join("meta.json"), "broken").unwrap();

        let options = ExternalSessionOptions {
            home: None,
            env: Some([("VIBE_HOME".to_string(), home)].into_iter().collect()),
        };
        let context = context(&host, &options);
        let all = list_vibe_sessions(&ExternalSessionScope::All, &context).unwrap();
        assert_eq!(all.len(), 2);
        let scope = ExternalSessionScope::Workspace {
            root: "/work/".to_string(),
        };
        let here = list_vibe_sessions(&scope, &context).unwrap();
        assert_eq!(here.len(), 1);
        assert_eq!(here[0].model.as_deref(), Some("chosen"));
        let file = here[0].file_path.clone().unwrap();
        let original = fs::read(&file).unwrap();
        let transcript = read_vibe_transcript(&here[0], &host).unwrap();
        let kinds: Vec<&str> = transcript
            .entries
            .iter()
            .map(|entry| entry.kind.id())
            .collect();
        assert_eq!(
            kinds,
            ["note", "user", "assistant", "tool", "tool", "assistant"]
        );
        assert_eq!(fs::read(&file).unwrap(), original);
    }
}

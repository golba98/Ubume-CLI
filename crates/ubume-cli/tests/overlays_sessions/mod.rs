//! Helpers of the tests of the saved-session overlays: the invented chats and sessions of
//! other tools that `parity/cli/overlays_sessions_screens.ts` writes for the reference, and
//! keys sent as the terminal writes them.
#![allow(dead_code, reason = "each test file uses some of these")]

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use ubume_cli::app::App;
use ubume_core::Host;
use ubume_core::clock::{Clock, ManualClock};
use ubume_core::workspace::conversation_store::{
    ConversationMessage, ConversationMessageRole, ConversationRecord, ConversationRoute,
    ConversationStore, ConversationStoreOptions,
};
use ubume_core::workspace::workspace_root::resolve_workspace_root;
use ubume_term::input::parse_input;

use crate::app_overlays::{Step, call};

/// The workspace the application runs in: a folder that does not exist, so that no folder of
/// this machine is on a screen.
pub const WORKSPACE: &str = "/ubume-work/project";

/// The host of a screen: the reference's isolated machine, working in [`WORKSPACE`].
pub fn sessions_host(sandbox: &ubume_testkit::IsolatedEnv) -> Host {
    let mut host = crate::app_overlays::screen_host(sandbox);
    host.env.set("CODEX_WORKSPACE_ROOT", WORKSPACE);
    host
}

/// A folder that does not exist, where one of the chats was saved.
pub const GONE: &str = "/ubume-gone/project";

/// 2025-11-24T12:00:00Z, when the chats were saved.
const SEED_TIME: f64 = 1_763_985_600_000.0;

/// 2025-11-20T12:00:00Z, the modification time of the sessions of other tools.
const FILE_TIME_SECONDS: u64 = 1_763_640_000;

/// A key as the terminal writes it, sent to the open panel.
pub fn send(raw: &str) -> Step {
    let key = parse_input(raw);
    call(move |app, cx| ubume_cli::app::overlays::overlay_panels::input(app, cx, &key))
}

/// The keys of `text`, one by one.
pub fn typed(text: &str) -> Vec<String> {
    text.chars().map(String::from).collect()
}

fn message(role: ConversationMessageRole, content: &str) -> ConversationMessage {
    ConversationMessage {
        generation_metadata: None,
        role,
        content: content.to_string(),
        activity_summary: None,
        submitted_content: None,
        turn_id: None,
        created_at: None,
    }
}

/// Saves chat `chat_<suffix>` in `root` with these messages (`user` or `assistant`).
pub fn seed_chat(
    host: &Host,
    root: &str,
    suffix: &'static str,
    title: &str,
    messages: &[(&str, &str)],
) -> ConversationRecord {
    let mut store = ConversationStore::new(
        host,
        root,
        ConversationStoreOptions {
            ownership: false,
            id_factory: Some(Box::new(move || suffix.to_string())),
            clock: Some(Arc::new(ManualClock::new(SEED_TIME)) as Arc<dyn Clock>),
            ..ConversationStoreOptions::default()
        },
    );
    let mut record = store
        .create_conversation(ConversationRoute {
            provider_id: Some("openai".to_string()),
            model_id: "gpt-5.4".to_string(),
            backend_kind: Some("codex-cli-auth".to_string()),
            reasoning: None,
            local_backend: None,
        })
        .expect("created");
    record.metadata.title = title.to_string();
    record.messages = messages
        .iter()
        .map(|(role, content)| {
            message(
                if *role == "user" {
                    ConversationMessageRole::User
                } else {
                    ConversationMessageRole::Assistant
                },
                content,
            )
        })
        .collect();
    store.save(&record).expect("saved");
    record
}

fn write_with_time(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().expect("a folder")).expect("created");
    fs::write(path, text).expect("written");
    let file = fs::File::options().write(true).open(path).expect("opened");
    file.set_modified(UNIX_EPOCH + Duration::from_secs(FILE_TIME_SECONDS))
        .expect("the time is set");
}

fn claude(host: &Host, cwd: &str, id: &str, lines: &[String]) {
    let encoded: String = cwd
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let dir = format!(
        "{}/projects/{encoded}",
        host.env.get("CLAUDE_CONFIG_DIR").expect("set")
    );
    write_with_time(
        &Path::new(&dir).join(format!("{id}.jsonl")),
        &format!("{}\n", lines.join("\n")),
    );
}

/// The chats and sessions the screens golden is made from.
pub fn seed_all(host: &Host) {
    seed_in_workspace(host, &resolve_workspace_root(host));
}

/// The same, none of them in the folder the application runs in, so that the folder of a
/// throwaway home is on no screen.
pub fn seed_elsewhere(host: &Host) {
    seed_in_workspace(host, OTHER);
}

/// A folder that does not exist, holding the chats and sessions of `seed_elsewhere`.
pub const OTHER: &str = "/work/app";

fn seed_in_workspace(host: &Host, workspace: &str) {
    seed_chat(
        host,
        workspace,
        "a",
        "Fix the failing parser test",
        &[
            ("user", "The parser test fails on empty input."),
            (
                "assistant",
                "The parser read past the end of the buffer. It now stops at the end.",
            ),
        ],
    );
    seed_chat(
        host,
        workspace,
        "b",
        "Explain the render pipeline",
        &[
            ("user", "How does a frame get to the terminal?"),
            (
                "assistant",
                "Rows are measured, wrapped and written as one frame.",
            ),
        ],
    );
    seed_chat(
        host,
        GONE,
        "c",
        "Move the config loader",
        &[
            ("user", "Split the config loader in two."),
            (
                "assistant",
                "Done: the loader and the merge now live in separate files.",
            ),
            ("user", "Thanks, also rename the helper."),
        ],
    );
    let assistant = |content: &str| {
        format!(
            r#"{{"type":"assistant","message":{{"role":"assistant","model":"claude-opus-5-5","content":{content}}}}}"#
        )
    };
    claude(
        host,
        workspace,
        "claude-1",
        &[
            format!(
                r#"{{"type":"user","cwd":{},"sessionId":"claude-1","message":{{"role":"user","content":"Rename the helper to buildRow"}}}}"#,
                ubume_json::stringify(&ubume_json::Value::from(workspace))
            ),
            assistant(r#"[{"type":"text","text":"Renamed it everywhere."}]"#),
        ],
    );
    claude(
        host,
        "/work/app",
        "claude-2",
        &[
            r#"{"type":"user","cwd":"/work/app","sessionId":"claude-2","message":{"role":"user","content":"Fix the failing build"}}"#.to_string(),
            assistant(
                r#"[{"type":"text","text":"Let me look at the build log first."},{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"bun run build"}}]"#,
            ),
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"error: missing semicolon on line 4"}]}}"#.to_string(),
            assistant(r#"[{"type":"text","text":"Added the semicolon. The build passes now."}]"#),
        ],
    );
    let codex_home = host.env.get("CODEX_HOME").expect("set").to_string();
    let item = |role: &str, text: &str| {
        let kind = if role == "assistant" {
            "output_text"
        } else {
            "input_text"
        };
        format!(
            r#"{{"type":"response_item","payload":{{"type":"message","role":"{role}","content":[{{"type":"{kind}","text":"{text}"}}]}}}}"#
        )
    };
    let meta = format!(
        r#"{{"type":"session_meta","payload":{{"id":"codex-1","cwd":{},"source":"cli"}}}}"#,
        ubume_json::stringify(&ubume_json::Value::from(workspace))
    );
    write_with_time(
        &Path::new(&codex_home).join("sessions/2025/11/20/rollout-codex-1.jsonl"),
        &format!(
            "{}\n",
            [
                meta,
                item("user", "Add a settings page"),
                item("assistant", "I added the settings page and its route."),
            ]
            .join("\n")
        ),
    );
}

/// What a script does to open the picker: let the start-up work finish, then open it.
pub fn opening() -> Vec<Step> {
    let mut script: Vec<Step> = (0..10).map(|_| call(|_: &mut App, _| {})).collect();
    script.push(call(
        ubume_cli::app::conversation::use_resume_flows::open_resume_picker,
    ));
    // The catalog is read on another thread.
    script.extend((0..6).map(|_| call(|_: &mut App, _| {})));
    script
}

/// Lets what keys started on other threads finish.
pub fn settle() -> Vec<Step> {
    (0..3).map(|_| call(|_: &mut App, _| {})).collect()
}

/// A sandbox with the settings of the screens and the invented sessions, on the machine of
/// the screens golden but with a workspace that exists, so that chats there can be resumed.
pub fn keys_host() -> (ubume_testkit::IsolatedEnv, Host) {
    let sandbox = ubume_testkit::IsolatedEnv::new();
    let host = crate::app_overlays::screen_host(&sandbox);
    crate::app_support::write(
        &format!("{}/.ubume-settings.json", host.home),
        r##"{"ui":{"theme":"custom","customTheme":{"accent":"#112233"}}}"##,
    );
    seed_all(&host);
    (sandbox, host)
}

/// The script that opens the picker, sends each key and takes a picture after each.
pub fn keyed(keys: &[&str]) -> Vec<Step> {
    let mut script = opening();
    for key in keys {
        script.push(send(key));
        script.extend(settle());
        script.push(Step::Snap);
    }
    script
}

/// Whether the screen shows `text`.
pub fn shows(grid: &ubume_testkit::Grid, text: &str) -> bool {
    grid.text().iter().any(|row| row.contains(text))
}

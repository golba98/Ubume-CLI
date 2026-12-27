//! Conversation switching side by side with the reference's: each scenario seeds the same
//! saved chats (and, for imports, the same invented session of another tool) into a throwaway
//! home for the reference application and for this one, starts each in its own
//! pseudo-terminal, and compares the screens where they come to rest.
//!
//! These tests need the reference checkout and its runtime, so they run only when
//! `UBUME_TS_ORACLE` names it (see `differential.rs`).

mod intended;

use std::sync::Arc;
use std::time::Duration;

use ubume_core::clock::{Clock, ManualClock};
use ubume_core::workspace::conversation_store::{
    ConversationMessage, ConversationMessageRole, ConversationRoute, ConversationStore,
    ConversationStoreOptions,
};
use ubume_core::workspace::workspace_root::resolve_workspace_root;
use ubume_core::{Env, Host, Platform};
use ubume_testkit::{IsolatedEnv, PtySession};

/// What a scenario starts the application with, and types.
struct Scenario {
    name: &'static str,
    args: &'static [&'static str],
    /// Chats saved before the application starts, by suffix.
    chats: &'static [&'static str],
    /// Whether a Claude Code session `claude-1` is saved for the project.
    claude_session: bool,
    steps: &'static [&'static str],
}

fn host_of(env: &IsolatedEnv) -> Host {
    let pairs = env
        .vars()
        .into_iter()
        .map(|(name, value)| (name.to_string(), value.to_string()));
    Host::new(
        Platform::current(),
        Env::from_pairs(Platform::current(), pairs),
        &env.home().display().to_string(),
        &env.project().display().to_string(),
    )
}

fn message(role: ConversationMessageRole, content: String) -> ConversationMessage {
    ConversationMessage {
        generation_metadata: None,
        role,
        content,
        activity_summary: None,
        submitted_content: None,
        turn_id: None,
        created_at: None,
    }
}

fn seed(env: &IsolatedEnv, scenario: &Scenario) {
    let host = host_of(env);
    let workspace = resolve_workspace_root(&host);
    for suffix in scenario.chats {
        let id = suffix.to_string();
        let mut store = ConversationStore::new(
            &host,
            &workspace,
            ConversationStoreOptions {
                ownership: false,
                id_factory: Some(Box::new(move || id.clone())),
                clock: Some(Arc::new(ManualClock::new(1_764_000_000_000.0)) as Arc<dyn Clock>),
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
        record.metadata.title = format!("TITLE_{}", suffix.to_uppercase());
        record.messages = vec![
            message(ConversationMessageRole::User, format!("{suffix}_PROMPT")),
            message(
                ConversationMessageRole::Assistant,
                format!("{suffix}_ANSWER\n\nA second paragraph of the answer."),
            ),
        ];
        store.save(&record).expect("saved");
    }
    if scenario.claude_session {
        let project = env.project().display().to_string();
        let encoded: String = project
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let dir = env.root().join("claude/projects").join(encoded);
        std::fs::create_dir_all(&dir).expect("created");
        let user = format!(
            r#"{{"type":"user","cwd":"{project}","sessionId":"claude-1","entrypoint":"cli","timestamp":"2026-09-30T10:00:00.000Z","message":{{"role":"user","content":"Fix the failing test"}}}}"#
        );
        let reply = r#"{"type":"assistant","sessionId":"claude-1","timestamp":"2026-09-30T10:00:05.000Z","message":{"role":"assistant","model":"claude-opus-5-5","content":[{"type":"text","text":"The test is fixed."}]}}"#;
        std::fs::write(dir.join("claude-1.jsonl"), format!("{user}\n{reply}\n")).expect("written");
    }
}

/// Starts one program in a home of its own, which must outlive it.
fn start(
    of_reference: bool,
    oracle: &std::path::Path,
    scenario: &Scenario,
) -> (PtySession, IsolatedEnv) {
    let env = IsolatedEnv::new();
    seed(&env, scenario);
    env.pick_high_level();
    let mut session = if of_reference {
        let node = env.root().join("bin").join("node");
        assert!(node.exists(), "node is needed to run the reference");
        let launcher = oracle.join("bin/ubume.js").display().to_string();
        let mut args = vec![launcher.as_str()];
        args.extend_from_slice(scenario.args);
        PtySession::spawn_in(&node, &args, &env.vars(), Some(&env.project()), 100, 30)
    } else {
        PtySession::spawn_in(
            std::path::Path::new(env!("CARGO_BIN_EXE_ubume")),
            scenario.args,
            &env.vars(),
            Some(&env.project()),
            100,
            30,
        )
    };
    session.wait_for("the start-up screen", Duration::from_secs(30), |screen| {
        screen.viewport().iter().any(|row| row.contains("v0.1.18"))
    });
    session.settle(Duration::from_millis(2500));
    (session, env)
}

fn run(scenario: &Scenario) {
    let Some(oracle) = ubume_testkit::oracle_dir() else {
        return;
    };
    let (mut want, _want_env) = start(true, &oracle, scenario);
    let (mut got, _got_env) = start(false, &oracle, scenario);
    for step in scenario.steps {
        for session in [&mut want, &mut got] {
            session.send(step.as_bytes());
        }
        for session in [&mut want, &mut got] {
            session.settle(Duration::from_millis(400));
        }
        want.settle_alike(&mut got, Duration::from_secs(10));
    }
    for session in [&mut want, &mut got] {
        session.settle(Duration::from_millis(2500));
    }
    want.settle_alike(&mut got, Duration::from_secs(10));
    let (want, got) = (want.screen().grid(), got.screen().grid());
    println!("{}", scenario.name);
    for (want, got) in want.text().iter().zip(got.text()) {
        println!("{want:<100}|{got}");
    }
    // The import keeps the model Claude Code used. This application names it from its list of
    // Claude's models, with the level that model starts with; the reference shows the id. The
    // footer's row is left out where it says just that, and every other row is compared.
    let (mut want, mut got) = (want, got);
    intended::footer_apart(
        &mut want.rows,
        &mut got.rows,
        "Claude Code CLI / claude-opus-5-5",
        "Claude Code CLI / Claude Opus 5.5 (Medium)",
    );
    got.assert_looks_like(&want, scenario.name);
}

#[test]
fn resuming_a_chat_by_its_id_looks_the_same() {
    run(&Scenario {
        name: "/resume chat_a",
        args: &["--no-clear"],
        chats: &["a", "b"],
        claude_session: false,
        steps: &["/resume chat_a", "\r"],
    });
}

#[test]
fn resuming_a_chat_that_does_not_exist_looks_the_same() {
    run(&Scenario {
        name: "/resume chat_missing",
        args: &["--no-clear"],
        chats: &["a"],
        claude_session: false,
        steps: &["/resume chat_missing", "\r"],
    });
}

#[test]
fn the_start_up_resume_looks_the_same() {
    run(&Scenario {
        name: "--resume chat_b",
        args: &["--no-clear", "--resume", "chat_b"],
        chats: &["a", "b"],
        claude_session: false,
        steps: &[],
    });
}

#[test]
fn the_start_up_resume_of_a_missing_chat_looks_the_same() {
    run(&Scenario {
        name: "--resume chat_missing",
        args: &["--no-clear", "--resume", "chat_missing"],
        chats: &["a"],
        claude_session: false,
        steps: &[],
    });
}

#[test]
fn the_start_up_import_looks_the_same() {
    run(&Scenario {
        name: "--import-session claude:claude-1",
        args: &["--no-clear", "--import-session", "claude:claude-1"],
        chats: &[],
        claude_session: true,
        steps: &[],
    });
}

#[test]
fn a_clear_after_a_resume_looks_the_same() {
    run(&Scenario {
        name: "/resume then /clear",
        args: &["--no-clear"],
        chats: &["a"],
        claude_session: false,
        steps: &["/resume chat_a", "\r", "/clear", "\r"],
    });
}

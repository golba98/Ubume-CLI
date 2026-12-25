//! Other tools' sessions: resuming one in its own tool with the terminal lent, importing one as
//! a conversation, and the start-up `--import-session` path, with small invented session files.

mod app_support;
mod gaps_conversation;

use std::fs;
use std::sync::{Arc, Mutex};

use app_support::{app, prepared, run_app, write};
use gaps_conversation::{
    active_id, break_saving, locked, notice, notices, on_screen, titles, user, workspace,
};
use ubume_cli::app::App;
use ubume_cli::app::conversation::use_active_conversation::append_conversation_message;
use ubume_cli::app::conversation::use_resume_flows::{
    continue_external_session, resume_external_session_native,
};
use ubume_cli::app::providers::use_provider_route::LaunchSeams;
use ubume_core::Host;
use ubume_core::external_sessions::types::{ExternalSessionSource, ExternalSessionSummary};
use ubume_core::provider_launcher::launcher::{CliExit, CliSpawnError};
use ubume_core::provider_launcher::workspace_config::get_provider_workspace_config_file;

type Calls = Arc<Mutex<Vec<(String, Vec<String>, String)>>>;

/// A home whose saved configuration names `claude` as Claude Code's executable.
fn home_with_claude() -> (ubume_testkit::IsolatedEnv, Host) {
    let (sandbox, host) = prepared();
    let executable = fake_tool(&host);
    write(
        &get_provider_workspace_config_file(&host, &workspace(&host), false),
        &format!(
            r#"{{"activeRoute":{{"providerId":"anthropic","modelId":"opus","backendKind":"claude-code-auth","reasoning":"high"}},"providers":{{"anthropic":{{"claudeCommandPath":"{executable}"}}}}}}"#
        ),
    );
    (sandbox, host)
}

/// An executable file of the sandbox that stands for Claude Code (it is never started).
fn fake_tool(host: &Host) -> String {
    let path = format!("{}/bin/claude", host.home);
    write(&path, "#!/bin/sh\nexit 0\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("permissions");
    }
    path
}

fn summary(source: ExternalSessionSource, id: &str, cwd: Option<&str>) -> ExternalSessionSummary {
    ExternalSessionSummary {
        source,
        id: id.to_string(),
        title: "Fix the build".to_string(),
        cwd: cwd.map(str::to_string),
        updated_at: "2026-09-30T10:00:00.000Z".to_string(),
        model: None,
        message_count: None,
        file_path: None,
    }
}

/// Makes the application start tools through `outcome` and record what it was asked to run.
fn spawning(
    app: &mut App,
    exists: bool,
    outcome: impl Fn() -> Result<CliExit, CliSpawnError> + Send + Sync + 'static,
) -> Calls {
    let calls: Calls = Arc::default();
    let log = Arc::clone(&calls);
    app.hooks.provider_route.seams = LaunchSeams {
        spawner: Some(Arc::new(
            move |executable: &str, args: &[String], cwd: &str| {
                log.lock().expect("log").push((
                    executable.to_string(),
                    args.to_vec(),
                    cwd.to_string(),
                ));
                outcome()
            },
        )),
        command_exists: Some(Arc::new(move |_: &str| exists)),
        setup: None,
    };
    calls
}

fn workspace_folder(host: &Host) -> String {
    let folder = workspace(host);
    fs::create_dir_all(&folder).expect("created");
    fs::canonicalize(&folder)
        .expect("resolved")
        .to_string_lossy()
        .into_owned()
}

#[test]
fn a_session_is_resumed_in_its_own_tool_and_ubume_goes_on_when_it_exits() {
    let (_sandbox, host) = home_with_claude();
    let here = workspace_folder(&host);
    let mut app = app(&host, &[]);
    let calls = spawning(&mut app, true, || {
        Ok(CliExit {
            exit_code: Some(0),
            signal: None,
        })
    });
    let session = summary(ExternalSessionSource::Claude, "abc-123", Some(&here));
    run_app(&mut app, move |app, cx| {
        resume_external_session_native(app, cx, session)
    });
    assert_eq!(
        *calls.lock().expect("calls"),
        vec![(
            fake_tool(&host),
            vec!["--resume".to_string(), "abc-123".to_string()],
            here.clone()
        )]
    );
    assert_eq!(
        notices(&app),
        vec![
            (
                "Resume in native CLI".to_string(),
                format!(
                    "Suspending Ubume and resuming \"Fix the build\" in Claude Code ({here}). Ubume will resume when Claude Code exits."
                )
            ),
            (
                "Resume in native CLI".to_string(),
                "Claude Code launch finished with exit code 0.".to_string()
            ),
        ]
    );
    assert!(
        !app.state.recovery,
        "the guard is given up when the tool exits"
    );
}

#[test]
fn a_tool_that_exits_with_an_error_code_is_still_a_finished_launch() {
    let (_sandbox, host) = home_with_claude();
    let here = workspace_folder(&host);
    let mut app = app(&host, &[]);
    let _calls = spawning(&mut app, true, || {
        Ok(CliExit {
            exit_code: Some(3),
            signal: None,
        })
    });
    let session = summary(ExternalSessionSource::Claude, "abc-123", Some(&here));
    run_app(&mut app, move |app, cx| {
        resume_external_session_native(app, cx, session)
    });
    assert_eq!(
        notice(&app, "Resume in native CLI")
            .into_iter()
            .collect::<Vec<_>>()
            .len(),
        1
    );
    let all = notices(&app);
    assert_eq!(all.len(), 2, "{all:?}");
    assert_eq!(all[1].0, "Resume in native CLI");
    assert_eq!(all[1].1, "Claude Code launch finished with exit code 3.");
    assert!(!app.state.recovery);
}

#[test]
fn a_tool_that_cannot_be_started_is_reported_as_a_failed_resume() {
    let (_sandbox, host) = home_with_claude();
    let here = workspace_folder(&host);
    let mut app = app(&host, &[]);
    let _calls = spawning(&mut app, true, || {
        Err(CliSpawnError {
            code: Some("EACCES".to_string()),
            message: "spawn /opt/fake/claude EACCES".to_string(),
        })
    });
    let session = summary(ExternalSessionSource::Claude, "abc-123", Some(&here));
    run_app(&mut app, move |app, cx| {
        resume_external_session_native(app, cx, session)
    });
    let all = notices(&app);
    assert_eq!(all.len(), 2, "{all:?}");
    assert_eq!(all[1].0, "error: Claude Code resume failed");
    assert!(!app.state.recovery);
}

#[test]
fn a_tool_that_is_missing_is_reported_without_starting_anything() {
    let (_sandbox, host) = home_with_claude();
    let here = workspace_folder(&host);
    let mut app = app(&host, &[]);
    let calls = spawning(&mut app, false, || {
        Ok(CliExit {
            exit_code: Some(0),
            signal: None,
        })
    });
    let session = summary(ExternalSessionSource::Claude, "abc-123", Some(&here));
    run_app(&mut app, move |app, cx| {
        resume_external_session_native(app, cx, session)
    });
    assert!(calls.lock().expect("calls").is_empty());
    let all = notices(&app);
    assert_eq!(all.len(), 2, "{all:?}");
    assert_eq!(all[1].0, "error: Claude Code resume failed");
    assert_eq!(
        all[1].1,
        format!(
            "Claude Code could not be launched because `{}` is not installed or not available on PATH.",
            fake_tool(&host)
        )
    );
    assert!(!app.state.recovery);
}

#[test]
fn a_session_whose_folder_is_gone_or_unrecorded_is_refused() {
    let (_sandbox, host) = home_with_claude();
    let here = workspace_folder(&host);
    let gone = format!("{here}/vanished");
    for (cwd, expected_title, expected) in [
        (
            Some(gone.clone()),
            "error: Claude Code resume unavailable",
            format!("The session's folder no longer exists: {gone}"),
        ),
        (
            None,
            "error: Claude Code resume unavailable",
            "Claude Code resumes a session from its original folder, which this session does not record."
                .to_string(),
        ),
    ] {
        let mut app = app(&host, &[]);
        let calls = spawning(&mut app, true, || {
            Ok(CliExit {
                exit_code: Some(0),
                signal: None,
            })
        });
        let session = summary(ExternalSessionSource::Claude, "abc-123", cwd.as_deref());
        run_app(&mut app, move |app, cx| {
            resume_external_session_native(app, cx, session)
        });
        assert!(calls.lock().expect("calls").is_empty());
        assert_eq!(notices(&app), vec![(expected_title.to_string(), expected)]);
        assert!(!app.state.recovery);
    }
}

#[test]
fn an_unsafe_session_id_is_never_passed_to_the_tool() {
    let (_sandbox, host) = home_with_claude();
    let here = workspace_folder(&host);
    let mut app = app(&host, &[]);
    let calls = spawning(&mut app, true, || {
        Ok(CliExit {
            exit_code: Some(0),
            signal: None,
        })
    });
    let session = summary(ExternalSessionSource::Claude, "--dangerous", Some(&here));
    run_app(&mut app, move |app, cx| {
        resume_external_session_native(app, cx, session)
    });
    assert!(calls.lock().expect("calls").is_empty());
    assert_eq!(
        notices(&app),
        vec![(
            "error: Claude Code resume unavailable".to_string(),
            "The native session identifier is invalid. Open its transcript for viewing."
                .to_string()
        )]
    );
}

#[test]
fn a_native_resume_is_refused_while_busy_and_gives_up_when_the_chat_cannot_be_saved() {
    let (_sandbox, host) = home_with_claude();
    let here = workspace_folder(&host);
    let mut busy = app(&host, &[]);
    let calls = spawning(&mut busy, true, || {
        Ok(CliExit {
            exit_code: Some(0),
            signal: None,
        })
    });
    let session = summary(ExternalSessionSource::Claude, "abc-123", Some(&here));
    let again = session.clone();
    run_app(&mut busy, move |app, cx| {
        app.state.active_run_id = Some(2);
        resume_external_session_native(app, cx, session)
    });
    assert!(calls.lock().expect("calls").is_empty());
    assert_eq!(
        notices(&busy),
        vec![(
            "Resume unavailable".to_string(),
            "Finish the active run before opening another CLI.".to_string()
        )]
    );

    let mut unsaved = app(&host, &[]);
    let calls = spawning(&mut unsaved, true, || {
        Ok(CliExit {
            exit_code: Some(0),
            signal: None,
        })
    });
    let inner = host.clone();
    run_app(&mut unsaved, move |app, cx| {
        append_conversation_message(app, cx, user("unsaved"));
        let id = active_id(app).expect("a chat");
        break_saving(&inner, &id);
        resume_external_session_native(app, cx, again)
    });
    assert!(
        calls.lock().expect("calls").is_empty(),
        "the tool never started"
    );
    let found = notices(&unsaved);
    let error = found
        .iter()
        .find(|(title, _)| title == "error: Claude Code resume failed")
        .expect("said so");
    assert!(
        error.1.starts_with("Current chat could not be saved: "),
        "{error:?}"
    );
    assert!(!unsaved.state.recovery);
    let _ = (titles(&unsaved), on_screen, locked);
}

#[test]
fn the_overlay_is_left_before_the_tool_starts() {
    let (_sandbox, host) = home_with_claude();
    let here = workspace_folder(&host);
    let mut app = app(&host, &[]);
    let _calls = spawning(&mut app, true, || {
        Ok(CliExit {
            exit_code: Some(0),
            signal: None,
        })
    });
    let session = summary(ExternalSessionSource::Claude, "abc-123", Some(&here));
    let viewed = session.clone();
    run_app(&mut app, move |app, cx| {
        app.state.external_viewer_session.replace(Some(viewed));
        app.state
            .screen
            .set(ubume_core::session::types::Screen::ExternalSessionViewer);
        resume_external_session_native(app, cx, session)
    });
    assert_eq!(*app.state.external_viewer_session.get(), None);
    assert_eq!(
        *app.state.screen.get(),
        ubume_core::session::types::Screen::Main
    );
    let _ = continue_external_session;
}

// ─── Importing a session as a conversation ───────────────────────────────────────────────

use ubume_core::external_sessions::claude_sessions::encode_claude_project_dir;
use ubume_core::workspace::conversation_store::ConversationMessageRole;

/// What `--import-session` of each source needs on disk: one small session in `here`.
fn write_session(host: &Host, source: &str, id: &str, here: &str) -> String {
    let root = std::path::Path::new(&host.home)
        .parent()
        .expect("the sandbox")
        .display()
        .to_string();
    match source {
        "claude" => {
            let path = format!(
                "{root}/claude/projects/{}/{id}.jsonl",
                encode_claude_project_dir(here)
            );
            let user = ubume_json::json!({"type":"user","cwd":here,"sessionId":id,"entrypoint":"cli","timestamp":"2026-09-30T10:00:00.000Z","message":{"role":"user","content":"Fix the failing test"}});
            let reply = ubume_json::json!({"type":"assistant","sessionId":id,"timestamp":"2026-09-30T10:00:05.000Z","message":{"role":"assistant","model":"claude-opus-5-5","content":[{"type":"text","text":"The test is fixed."}]}});
            write(&path, &format!("{user}\n{reply}\n"));
            path
        }
        "codex" => {
            let path =
                format!("{root}/codex/sessions/2026/09/30/rollout-2026-09-30T10-00-00-{id}.jsonl");
            let meta = ubume_json::json!({"timestamp":"2026-09-30T10:00:00.000Z","type":"session_meta","payload":{"id":id,"cwd":here,"source":"cli"}});
            let user = ubume_json::json!({"timestamp":"2026-09-30T10:00:01.000Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Fix the failing test"}]}});
            let reply = ubume_json::json!({"timestamp":"2026-09-30T10:00:02.000Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"The test is fixed."}]}});
            write(&path, &format!("{meta}\n{user}\n{reply}\n"));
            path
        }
        "vibe" => {
            let dir = format!("{root}/vibe/logs/session/{id}");
            write(
                &format!("{dir}/meta.json"),
                &ubume_json::json!({"session_id":id,"environment":{"working_directory":here},"config":{"active_model":"chosen"}}).to_string(),
            );
            let lines = [
                ubume_json::json!({"role":"system","content":"rules"}),
                ubume_json::json!({"role":"user","content":"Fix the failing test"}),
                ubume_json::json!({"role":"assistant","content":"The test is fixed."}),
            ]
            .map(|line| line.to_string())
            .join("\n");
            let path = format!("{dir}/messages.jsonl");
            write(&path, &format!("{lines}\n"));
            path
        }
        other => panic!("no fixture for {other}"),
    }
}

fn session_ids() -> [(&'static str, &'static str); 3] {
    [
        ("claude", "claude-1"),
        ("codex", "codex-1"),
        ("vibe", "vibe-1"),
    ]
}

#[test]
fn the_start_up_import_turns_each_tools_session_into_a_conversation_and_opens_it() {
    for (source, id) in session_ids() {
        let (_sandbox, host) = prepared();
        let here = workspace_folder(&host);
        write_session(&host, source, id, &here);
        let mut app = app(&host, &["--import-session", &format!("{source}:{id}")]);
        run_app(&mut app, |_, cx| {
            cx.set_timeout(std::time::Duration::from_millis(500), |_, cx| cx.exit(0));
        });
        let opened = active_id(&app).unwrap_or_else(|| panic!("{source}: {:?}", notices(&app)));
        let saved = gaps_conversation::load(&host, &opened).expect("saved");
        let roles: Vec<_> = saved.messages.iter().map(|message| message.role).collect();
        assert_eq!(
            roles,
            [
                ConversationMessageRole::User,
                ConversationMessageRole::Assistant
            ],
            "{source}"
        );
        assert_eq!(
            saved.messages[0].content, "Fix the failing test",
            "{source}"
        );
        assert!(
            saved.messages[1].content.starts_with("The test is fixed."),
            "{source}: {}",
            saved.messages[1].content
        );
        let titles = titles(&app);
        assert_eq!(
            titles,
            vec![
                "Conversation resumed".to_string(),
                "Continuing in Ubume".to_string()
            ],
            "{source}"
        );
        let note = notice(&app, "Continuing in Ubume").expect("said so");
        let label = match source {
            "claude" => "Claude Code",
            "codex" => "Codex",
            _ => "Mistral Vibe",
        };
        assert!(
            note.starts_with(&format!(
                "Imported \u{201c}Fix the failing test\u{201d} from {label}. Context is reconstructed from its transcript."
            )),
            "{source}: {note}"
        );
        assert!(!app.state.recovery, "{source}");
        assert!(!app.state.resume_loading.get(), "{source}");
        assert!(!locked(&host, "execution"), "{source}");
    }
}

#[test]
fn an_import_of_a_session_that_is_not_there_says_startup_resume_failed() {
    let (_sandbox, host) = prepared();
    workspace_folder(&host);
    let mut app = app(&host, &["--import-session", "claude:missing-1"]);
    run_app(&mut app, |_, cx| {
        cx.set_timeout(std::time::Duration::from_millis(500), |_, cx| cx.exit(0));
    });
    assert_eq!(active_id(&app), None);
    assert_eq!(
        notices(&app),
        vec![(
            "error: Startup resume failed".to_string(),
            "The selected native session was not found in its original workspace.".to_string()
        )]
    );
}

#[test]
fn a_session_file_that_is_emptied_or_gone_after_it_was_listed_fails_the_import() {
    for how in ["emptied", "gone", "damaged"] {
        let (_sandbox, host) = prepared();
        let here = workspace_folder(&host);
        let path = write_session(&host, "claude", "claude-2", &here);
        let mut listed = app(&host, &[]);
        let target = summary(ExternalSessionSource::Claude, "claude-2", Some(&here));
        let target = ExternalSessionSummary {
            file_path: Some(path.clone()),
            ..target
        };
        match how {
            "emptied" => fs::write(&path, "").expect("emptied"),
            "gone" => fs::remove_file(&path).expect("removed"),
            _ => fs::write(&path, "{ this is not json\n\u{0}\u{1}\n").expect("damaged"),
        }
        run_app(&mut listed, move |app, cx| {
            let _ = continue_external_session(app, cx, target);
        });
        let expected = match how {
            "gone" => format!("ENOENT: no such file or directory, open '{path}'"),
            _ => "This session has no readable dialogue to import.".to_string(),
        };
        assert_eq!(
            notices(&listed),
            vec![("error: Continue failed".to_string(), expected)],
            "{how}"
        );
        // Nothing half-made is opened, and the guards are released.
        assert_eq!(active_id(&listed), None, "{how}");
        assert!(!listed.state.recovery, "{how}");
        assert!(!listed.state.resume_loading.get(), "{how}");
        assert!(!locked(&host, "execution"), "{how}");
    }
}

#[test]
fn an_import_from_another_folder_starts_ubume_there_instead() {
    let (_sandbox, host) = prepared();
    let other = {
        let path = format!(
            "{}/elsewhere",
            std::path::Path::new(&host.home).parent().unwrap().display()
        );
        fs::create_dir_all(&path).expect("created");
        fs::canonicalize(&path)
            .unwrap()
            .to_string_lossy()
            .into_owned()
    };
    let mut app = app(&host, &[]);
    let target = summary(ExternalSessionSource::Codex, "codex-9", Some(&other));
    run_app(&mut app, move |app, cx| {
        let _ = continue_external_session(app, cx, target);
    });
    let handoff = app.handoff.as_ref().expect("a hand-over");
    assert_eq!(handoff.plan.target_workspace_root, other);
    assert!(
        handoff
            .plan
            .args
            .windows(2)
            .any(|pair| pair == ["--import-session", "codex:codex-9"]),
        "{:?}",
        handoff.plan.args
    );
}

#[test]
fn a_session_without_an_absolute_folder_cannot_be_imported() {
    let (_sandbox, host) = prepared();
    for cwd in [None, Some("relative/dir"), Some("")] {
        let mut app = app(&host, &[]);
        let target = summary(ExternalSessionSource::Codex, "codex-9", cwd);
        run_app(&mut app, move |app, cx| {
            let _ = continue_external_session(app, cx, target);
        });
        assert_eq!(
            notices(&app),
            vec![(
                "error: Original workspace unknown".to_string(),
                "This session does not record an absolute original folder. Open its transcript for viewing.".to_string()
            )],
            "{cwd:?}"
        );
        assert!(!app.state.recovery);
    }
}

#[test]
fn an_import_is_refused_while_something_runs_and_stops_when_the_chat_cannot_be_saved() {
    let (_sandbox, host) = prepared();
    let here = workspace_folder(&host);
    write_session(&host, "claude", "claude-3", &here);
    let target = summary(ExternalSessionSource::Claude, "claude-3", Some(&here));
    let mut busy = app(&host, &[]);
    let refused = target.clone();
    run_app(&mut busy, move |app, cx| {
        app.state.submission = true;
        let _ = continue_external_session(app, cx, refused);
    });
    assert_eq!(
        notices(&busy),
        vec![(
            "Resume unavailable".to_string(),
            "Stop the active operation before importing history.".to_string()
        )]
    );

    let mut unsaved = app(&host, &[]);
    let inner = host.clone();
    run_app(&mut unsaved, move |app, cx| {
        append_conversation_message(app, cx, user("unsaved"));
        let id = active_id(app).expect("a chat");
        break_saving(&inner, &id);
        let _ = continue_external_session(app, cx, target);
    });
    let found = notices(&unsaved);
    let failure = found
        .iter()
        .find(|(title, _)| title == "error: Continue failed")
        .expect("said so");
    assert!(
        failure.1.starts_with("Current chat could not be saved: "),
        "{failure:?}"
    );
    assert!(!unsaved.state.recovery);
    assert_eq!(
        gaps_conversation::store(&host, "x")
            .list()
            .iter()
            .filter(|entry| entry.metadata.id.starts_with("chat_"))
            .count(),
        0,
        "nothing was imported"
    );
    let _ = on_screen;
}

#[test]
fn an_import_canceled_while_the_transcript_is_read_creates_nothing() {
    let (_sandbox, host) = prepared();
    let here = workspace_folder(&host);
    let path = write_session(&host, "claude", "claude-4", &here);
    let target = ExternalSessionSummary {
        file_path: Some(path),
        ..summary(ExternalSessionSource::Claude, "claude-4", Some(&here))
    };
    let mut app = app(&host, &[]);
    run_app(&mut app, move |app, cx| {
        let _ = continue_external_session(app, cx, target);
        // The user leaves the picker before the file has been read.
        cx.next_turn(|app, cx| {
            ubume_cli::app::conversation::use_resume_flows::cancel_resume(app, cx)
        });
        cx.set_timeout(std::time::Duration::from_millis(500), |_, cx| cx.exit(0));
    });
    assert_eq!(active_id(&app), None);
    assert!(notices(&app).is_empty(), "{:?}", notices(&app));
    assert!(!app.state.recovery);
    assert!(!app.state.resume_loading.get());
    assert!(
        gaps_conversation::store(&host, "x").list().is_empty(),
        "no conversation was made"
    );
}

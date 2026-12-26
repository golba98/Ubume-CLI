//! The reference's `src/session/workbenchApp.test.ts` with its fixture
//! `src/test/fixtures/workbenchApp.tsx`: the whole application, driven by keys, on a data
//! folder that several starts share. Every scenario the reference runs as a process of its
//! own runs here as a process of its own (`Run::child` starts this test binary again for one
//! scenario); the one step that runs `exec --resume` runs the built binary.
#![cfg(unix)]

mod app_conversation;
mod app_support;
mod e2e_app;
mod gaps_conversation;
mod gaps_run;

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use e2e_app::{Controlled, Launch, Run, Ui, script};
use ubume_core::Host;
use ubume_core::session::plan_flow::PlanFlowState;
use ubume_core::session::types::TimelineEvent;
use ubume_core::workspace::conversation_store::ConversationRecord;

const BIN: &str = env!("CARGO_BIN_EXE_ubume");

// ---------------------------------------------------------------------------------------
// The parent: which scenarios each reference case chains
// ---------------------------------------------------------------------------------------

#[test]
fn actual_app_resumes_after_process_restart_with_partial_transcript_draft_and_paused_queue() {
    Run::new().scenarios(&["save", "resume"]);
}

#[test]
fn actual_app_does_not_persist_a_new_conversation_until_the_first_prompt_is_sent() {
    Run::new().scenarios(&["draft-only"]);
}

#[test]
fn actual_app_queues_during_runs_and_interrupts_without_overlapping_cleanup_or_losing_draft() {
    Run::new().scenarios(&["flow"]);
}

#[test]
fn saved_conversation_continues_from_tui_to_terminal_commands_and_back() {
    let mut run = Run::new();
    run.child("save", &[]);
    headless_resume(&mut run);
    run.child("resume", &[]);
}

#[test]
fn actual_app_quits_on_a_second_ctrl_c_only_while_the_exit_hint_is_visible() {
    Run::new().scenarios(&["quit"]);
}

#[test]
fn interrupt_during_checkpoint_preparation_does_not_start_provider_or_leak_execution_lease() {
    Run::new().scenarios(&["cancel-start"]);
}

#[test]
fn actual_app_redraws_plans_immediately_and_implements_directly_in_auto() {
    Run::new().scenarios(&["plan-actions"]);
}

#[test]
fn actual_app_opens_usage_during_a_run_without_cancelling_it_or_sending_it_to_the_provider() {
    Run::new().scenarios(&["usage-during-run"]);
}

#[test]
fn codex_plan_warnings_preserve_approval_through_immediate_save_restart_resize_revision_and_cancel()
{
    Run::new().scenarios(&["plan-warning-save", "plan-warning-resume"]);
}

#[test]
fn actual_app_finalizes_a_shell_command_in_scrollback_instead_of_leaving_it_executing() {
    Run::new().scenarios(&["shell-complete"]);
}

/// The step `headless`: the saved conversation is continued by `ubume exec --resume` with a
/// fake Codex, through the built binary.
fn headless_resume(run: &mut Run) {
    let host = app_support::host(&run.env);
    let id = gaps_conversation::store(&host, "unused")
        .list()
        .first()
        .expect("the saved conversation")
        .metadata
        .id
        .clone();
    let provider = run.env.root().join("headless-codex");
    script(
        &provider,
        r#"#!/bin/sh
case "$*" in *--version*) echo 'codex-cli 0.0.0'; exit 0;; esac
while IFS= read -r line; do :; done
printf '%s\n' '{"type":"item.completed","item":{"id":"answer","type":"agent_message","text":"fixture final answer"}}'
printf '%s\n' '{"type":"turn.completed"}'
"#,
    );
    run.env
        .set("CODEX_EXECUTABLE", &provider.display().to_string());
    let output = Command::new(BIN)
        .args(["exec", "--resume", &id, "headless continuation", "--json"])
        .env_clear()
        .envs(run.env.vars())
        .current_dir(run.project())
        .output()
        .expect("the launcher runs");
    assert!(
        output.status.success(),
        "{:?}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    let stdout: ubume_json::Value =
        ubume_json::from_str(&String::from_utf8_lossy(&output.stdout)).expect("json on stdout");
    assert_eq!(stdout["data"]["sessionId"], id.as_str());
}

// ---------------------------------------------------------------------------------------
// The scenarios, in the process that runs them
// ---------------------------------------------------------------------------------------

#[test]
fn scenario_child() {
    let Some((name, host)) = e2e_app::child_scenario() else {
        return;
    };
    match name.as_str() {
        "save" => save(&host),
        "resume" => resume(&host),
        "flow" => flow(&host),
        "draft-only" => draft_only(&host),
        "quit" => quit(&host),
        "cancel-start" => cancel_start(&host),
        "plan-actions" => plan_actions(&host),
        "plan-warning-save" => plan_warning_save(&host),
        "plan-warning-resume" => plan_warning_resume(&host),
        "usage-during-run" => usage_during_run(&host),
        "shell-complete" => shell_complete(&host),
        other => panic!("Unknown workbench scenario: {other}"),
    }
}

/// The application started as the fixture starts it, once its first frame shows the model.
fn begin(host: &Host, provider: Option<Arc<Controlled>>) -> Ui {
    let mut launch = Launch::new().args(&["--model", "gpt-5.4", "--no-clear"]);
    if let Some(provider) = provider {
        launch = launch.provider(provider);
    }
    let ui = Ui::start(host, launch);
    ui.until_frame("gpt-5.4");
    ui
}

/// Types `text` and presses Enter.
fn send(ui: &Ui, text: &str) {
    ui.keys(text);
    ui.keys("\r");
}

const CTRL_A: &str = "\u{1}";
const CTRL_K: &str = "\u{b}";

fn first(host: &Host) -> Option<ConversationRecord> {
    let mut store = gaps_conversation::store(host, "unused");
    let id = store.list().first()?.metadata.id.clone();
    store.load(&id)
}

fn id_of(host: &Host) -> String {
    gaps_conversation::store(host, "unused")
        .list()
        .first()
        .expect("a saved conversation")
        .metadata
        .id
        .clone()
}

fn saved_draft(host: &Host) -> Option<String> {
    first(host)?.session.map(|session| session.draft)
}

fn saved_queue(host: &Host) -> Option<usize> {
    Some(first(host)?.session?.queue.len())
}

fn assistant_text(record: &ConversationRecord) -> Vec<String> {
    record
        .session
        .as_ref()
        .map(|session| {
            session
                .events
                .iter()
                .filter_map(|event| match event {
                    TimelineEvent::Assistant(reply) => Some(format!(
                        "{}{}",
                        reply.content,
                        reply.content_chunks.concat()
                    )),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn queued(ui: &Ui, count: usize) -> bool {
    ui.ask(move |app| app.state.prompt_queue.items.len() == count)
}

fn lease_free(ui: &Ui) -> bool {
    !ui.ask(|app| gaps_run::lease_on_disk(app))
}

fn sleep(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

fn save(host: &Host) {
    let provider = Controlled::new();
    let ui = begin(host, Some(provider.clone()));
    send(&ui, "first instruction");
    ui.until("first run", |_| provider.count() == 1);
    provider.run(0).delta("partial reply");
    send(&ui, "queued instruction");
    ui.until("the second prompt queued", |ui| queued(ui, 1));
    ui.keys("unsent draft");
    // The autosave runs 300 ms after the last change.
    ui.until("the draft saved", |_| {
        saved_draft(host).as_deref() == Some("unsent draft")
    });
    let loaded = first(host).expect("a saved conversation");
    let session = loaded.session.as_ref().expect("a session");
    assert_eq!(session.draft, "unsent draft");
    assert_eq!(session.queue.len(), 1);
    assert_eq!(session.queue[0].submitted, "queued instruction");
    assert_eq!(
        loaded.messages[0].submitted_content.as_deref(),
        Some("first instruction")
    );
    assert!(
        assistant_text(&loaded)
            .iter()
            .any(|text| text.contains("partial reply")),
        "{:?}",
        assistant_text(&loaded)
    );
    // An abrupt exit exercises the resume of a snapshot captured during a live run.
    std::process::exit(0);
}

fn resume(host: &Host) {
    let provider = Controlled::new();
    let ui = begin(host, Some(provider.clone()));
    let original = id_of(host);
    send(&ui, &format!("/resume {original}"));
    ui.until_output("Conversation resumed");
    assert_eq!(
        provider.count(),
        0,
        "resuming must not dispatch queued work"
    );
    let restored = first(host).expect("the record");
    assert_eq!(
        restored.session.as_ref().map(|s| s.draft.as_str()),
        Some("unsent draft")
    );
    assert!(ui.output().contains("partial reply"), "{}", ui.describe());
    // Clears the restored draft with conventional editing.
    ui.keys(CTRL_A);
    ui.keys(CTRL_K);
    send(&ui, "/queue");
    ui.until_output("QUEUE · paused");
    ui.keys("s");
    ui.until("continued queue", |_| provider.count() == 1);
    let call = provider.run(0);
    assert_eq!(call.prompt, "queued instruction");
    assert!(
        call.history
            .iter()
            .any(|message| message.contains("partial reply"))
    );
    call.stop();
    call.respond("completed queued instruction");
    ui.until("queue persisted removal", |_| saved_queue(host) == Some(0));
    ui.dispose();
}

fn flow(host: &Host) {
    let provider = Controlled::new();
    let ui = begin(host, Some(provider.clone()));
    send(&ui, "first");
    ui.until("first running", |_| provider.count() == 1);
    send(&ui, "second");
    ui.until("second queued and composer reset", |ui| {
        saved_queue(host) == Some(1)
            && saved_draft(host).as_deref() == Some("")
            && ui.frame().contains("1 queued")
            && !ui.frame().contains("second")
    });
    ui.keys("independent draft");
    assert_eq!(provider.count(), 1);
    provider.run(0).stop();
    provider.run(0).respond("first response");
    ui.until("FIFO automatic continuation", |_| provider.count() == 2);
    assert_eq!(provider.run(1).prompt, "second");
    ui.until("the draft saved", |_| {
        saved_draft(host).as_deref() == Some("independent draft")
    });
    ui.keys(CTRL_A);
    ui.keys(CTRL_K);
    send(&ui, "third");
    ui.until("third queued and composer reset", |ui| {
        saved_queue(host) == Some(1)
            && saved_draft(host).as_deref() == Some("")
            && ui.frame().contains("1 queued")
            && !ui.frame().contains("third")
    });
    ui.keys("fourth");
    ui.keys("\u{18}"); // Ctrl+X
    ui.keys("\u{13}"); // Ctrl+S
    ui.until("interrupt and continue", |_| provider.count() == 3);
    assert_eq!(provider.run(2).prompt, "third\n\nfourth");
    // Late callbacks from the canceled run must not append an answer or clear the new draft.
    provider.run(1).respond("stale answer");
    ui.keys("retained after interrupt");
    ui.until("the draft is on screen", |ui| {
        ui.frame().contains("retained after interrupt")
    });
    provider.run(2).delta("last buffered partial reply");
    ui.keys("\u{14}"); // Ctrl+T opens the transcript
    ui.until_output("TRANSCRIPT");
    ui.keys("\u{3}");
    ui.until("the draft saved", |_| {
        saved_draft(host).as_deref() == Some("retained after interrupt")
    });
    let record = first(host).expect("a record");
    assert!(
        assistant_text(&record)
            .iter()
            .any(|text| text.contains("last buffered partial reply")),
        "{:?}",
        assistant_text(&record)
    );
    assert!(
        !record
            .messages
            .iter()
            .any(|message| message.content == "stale answer")
    );
    assert!(
        !provider.overlapped.load(Ordering::SeqCst),
        "a new run overlapped provider cleanup"
    );
    ui.dispose();
}

fn draft_only(host: &Host) {
    let ui = begin(host, None);
    // A fresh start that never sends a prompt must not leave a /resume entry.
    ui.keys("/model");
    ui.keys(CTRL_A);
    ui.keys(CTRL_K);
    ui.keys("unsent draft only");
    ui.until_frame("unsent draft only");
    // The autosave of a draft runs after 300 ms: this is a test about time.
    sleep(1100);
    ui.dispose();
    let workspace = ubume_core::workspace::workspace_root::resolve_workspace_root(host);
    let directory =
        ubume_core::workspace::app_data::resolve_ubume_conversation_dir(host, &workspace);
    let found: Vec<_> = std::fs::read_dir(&directory)
        .map(|entries| entries.flatten().map(|entry| entry.file_name()).collect())
        .unwrap_or_default();
    assert!(found.is_empty(), "{found:?}");
    assert!(gaps_conversation::store(host, "unused").list().is_empty());
}

fn quit(host: &Host) {
    // The exit hint is visible exactly while a second Ctrl+C would quit.
    let hint = "Press Ctrl+C again to exit";
    let ui = begin(host, None);
    ui.keys("\u{3}");
    ui.until_frame(hint);
    ui.until("armed exit expires", |ui| !ui.frame().contains(hint));
    assert!(!ui.exited());
    ui.keys("\u{3}");
    ui.until("exit re-armed after expiry", |ui| ui.frame().contains(hint));
    assert!(
        !ui.exited(),
        "a press after the window must re-arm, not quit"
    );
    ui.keys("\u{3}");
    ui.until("second press quits", |ui| ui.exited());
}

fn cancel_start(host: &Host) {
    let provider = Controlled::new();
    let project = &host.cwd;
    for index in 0..800 {
        std::fs::write(format!("{project}/file-{index}.txt"), "checkpoint fixture")
            .expect("a file");
    }
    let ui = begin(host, Some(provider.clone()));
    send(&ui, "cancel during preparation");
    sleep(10);
    ui.keys("\u{3}");
    // The lease is taken for the preparation and must be given back.
    sleep(500);
    ui.until("preparation lock released", lease_free);
    assert_eq!(
        provider.count(),
        0,
        "canceled preparation must not launch the provider"
    );
    ui.dispose();
}

fn plan_actions(host: &Host) {
    let provider = Controlled::new();
    let ui = begin(host, Some(provider.clone()));
    send(&ui, "/plan on");
    ui.until("plan mode on", |ui| {
        ui.ask(|app| app.derived.runtime().plan_mode)
    });
    send(&ui, "Plan a safe fix");
    ui.until("planning run", |_| provider.count() == 1);
    provider.run(0).stop();
    provider
        .run(0)
        .respond("1. Inspect the code.\n2. Fix the error.\n3. Run tests.");
    ui.until_output("[R] Redo plan");
    // The review shows before the finished run gives the workspace back (the reference waits
    // 150 ms here); pressing earlier meets the busy workspace, in either application.
    ui.until("the workspace is free", lease_free);
    ui.keys("r");
    ui.until("redo without feedback modal", |_| provider.count() == 2);
    let redo = provider.run(1);
    assert_eq!(redo.mode, "suggest");
    assert!(redo.prompt.contains("Plan a safe fix"), "{}", redo.prompt);
    assert!(redo.prompt.contains("Redo the plan"), "{}", redo.prompt);
    redo.stop();
    redo.respond("1. Inspect.\n2. Correct the error with tests.");
    ui.until("revised plan actions rendered", |ui| {
        let output = ui.output();
        output
            .rfind("Correct the error with tests.")
            .is_some_and(|index| output[index..].contains("[R] Redo plan"))
    });
    ui.until("the workspace is free", lease_free);
    ui.keys("i");
    ui.until("implement in Auto", |_| provider.count() == 3);
    let implement = provider.run(2);
    assert_eq!(implement.mode, "auto-edit");
    assert!(!implement.plan_mode);
    ui.keys("i");
    ui.keys("\u{3}");
    sleep(200);
    assert_eq!(provider.count(), 3, "double action must not start twice");
    ui.dispose();
}

/// A Codex that answers with a warning and a plan, in two writes that split a JSON line.
fn plan_codex(directory: &Path) -> std::path::PathBuf {
    let events = [
        r#"{"type":"item.completed","item":{"id":"warning","type":"error","message":"Nonfatal planning warning"}}"#,
        r#"{"type":"item.completed","item":{"id":"plan","type":"agent_message","text":"<proposed_plan>\n1. Inspect the code.\n2. Repair it with tests.\n</proposed_plan>"}}"#,
        r#"{"type":"turn.completed"}"#,
    ]
    .join("\n");
    let (head, tail) = events.split_at(33);
    let path = directory.join("codex-plan-fixture");
    script(
        &path,
        &format!(
            "#!/bin/sh\ncase \"$*\" in *--version*) echo 'codex-cli 0.0.0'; exit 0;; esac\ncase \"$*\" in *exec*) ;; *) exit 1;; esac\nwhile IFS= read -r line; do :; done\nprintf '%s' '{head}'\nsleep 0.01\nprintf '%s' '{tail}'\n"
        ),
    );
    path
}

fn plan_warning_save(host: &Host) {
    let fake = plan_codex(Path::new(&host.cwd));
    let host = e2e_app::with_env(host, &[("CODEX_EXECUTABLE", &fake.display().to_string())]);
    let ui = begin(&host, None);
    send(&ui, "/plan on");
    ui.until("plan mode on", |ui| {
        ui.ask(|app| app.derived.runtime().plan_mode)
    });
    send(&ui, "Plan a safe fix");
    ui.until_frame("[R] Redo plan");
    assert!(
        !ui.frame().contains("Ask again or use /command"),
        "{}",
        ui.describe()
    );
    // Before the 300 ms draft autosave, then an exit without a normal teardown.
    let start = Instant::now();
    loop {
        let persisted = first(&host)
            .and_then(|record| record.session)
            .is_some_and(|session| matches!(session.plan, PlanFlowState::AwaitingAction { .. }));
        if persisted {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_millis(200),
            "review persisted immediately\n{}",
            ui.describe()
        );
        sleep(2);
    }
    std::process::exit(0);
}

fn plan_warning_resume(host: &Host) {
    let provider = Controlled::new();
    let ui = begin(host, Some(provider.clone()));
    let original = id_of(host);
    let plan = first(host)
        .and_then(|record| record.session)
        .map(|session| session.plan);
    assert!(
        matches!(plan, Some(PlanFlowState::AwaitingAction { .. })),
        "{plan:?}"
    );
    send(&ui, &format!("/resume {original}"));
    ui.until("restored review picker", |ui| {
        ui.frame().contains("[R] Redo plan")
    });
    assert_eq!(provider.count(), 0);
    // The emulator keeps its size: what is read is the last frame the application drew, so
    // that a resize cannot garble the picture in flight.
    let widest = |ui: &Ui| {
        ui.last_frame()
            .iter()
            .map(|row| ubume_text::string_width(row))
            .max()
            .unwrap_or(0)
    };
    ui.resize_device(45, 30);
    ui.until("review survives narrow resize", |ui| {
        widest(ui) <= 45 && ui.last_frame().join("\n").contains("Plan ready")
    });
    ui.resize_device(100, 30);
    ui.until("the wide review is back", |ui| {
        widest(ui) > 45 && ui.last_frame().join("\n").contains("[R] Redo plan")
    });
    ui.keys("r");
    ui.until("restored review can revise", |_| provider.count() == 1);
    let revision = provider.run(0);
    assert!(
        revision.prompt.contains("Plan a safe fix"),
        "{}",
        revision.prompt
    );
    revision.delta("1. Revised plan with tests.");
    revision.stop();
    revision.respond("1. Revised plan with tests.");
    ui.until("streamed revision ready", |ui| {
        ui.frame().contains("[R] Redo plan")
    });
    ui.keys("\u{1b}");
    ui.until("restored review can cancel", |ui| {
        ui.frame().contains("Plan review canceled")
    });
    assert_eq!(provider.count(), 1);
    ui.dispose();
}

fn usage_during_run(host: &Host) {
    // A Codex stand-in that fails fast, so /usage never reaches a real account.
    let fake = Path::new(&host.cwd).join("codex-usage-fixture");
    script(&fake, "#!/bin/sh\necho 'not logged in' >&2\nexit 1\n");
    let host = e2e_app::with_env(host, &[("CODEX_EXECUTABLE", &fake.display().to_string())]);
    let provider = Controlled::new();
    let ui = begin(&host, Some(provider.clone()));
    send(&ui, "first instruction");
    ui.until("first run", |_| provider.count() == 1);
    provider.run(0).delta("partial reply");
    send(&ui, "/usage");
    ui.until("usage panel open", |ui| {
        ui.frame().contains("Usage · OpenAI / Codex")
    });
    ui.until_output("exited before Codex usage check completed");
    ui.keys("\u{1b}");
    ui.until("usage panel closed", |ui| {
        !ui.frame().contains("Usage · OpenAI / Codex")
    });
    sleep(200);
    assert_eq!(
        provider.cancels.load(Ordering::SeqCst),
        0,
        "closing /usage must not cancel the active run"
    );
    provider.run(0).stop();
    provider.run(0).respond("partial reply and the rest");
    ui.until_output("partial reply and the rest");
    ui.until("the answer saved", |_| {
        first(&host).is_some_and(|record| {
            record
                .messages
                .iter()
                .any(|message| message.content.contains("partial reply and the rest"))
        })
    });
    assert_eq!(provider.count(), 1, "/usage must not start a provider run");
    assert!(
        provider
            .runs
            .lock()
            .expect("runs")
            .iter()
            .all(|run| !run.prompt.contains("/usage"))
    );
    let record = first(&host).expect("a record");
    let messages = ubume_json::to_string(&record.messages).expect("json");
    assert!(
        !messages.contains("/usage"),
        "/usage must stay out of history"
    );
    ui.dispose();
}

fn shell_complete(host: &Host) {
    let ui = begin(host, None);
    send(&ui, "!printf 'one\\ntwo\\n'");
    ui.until("completed shell event with its summary", |ui| {
        let output = ui.output();
        output.contains("Executed shell") && output.contains("2 lines")
    });
    assert!(
        ui.frame().contains("Ask Ubume"),
        "composer is usable again\n{}",
        ui.describe()
    );
    ui.dispose();
}

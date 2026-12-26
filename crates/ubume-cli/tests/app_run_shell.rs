//! `!command` execution with harmless commands: output batching, the finished event, a
//! superseded start, and a cancel that stops the whole process tree.
#![cfg(unix)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ubume_cli::app::App;
use ubume_cli::app::run::use_prompt_execution::handle_shell_execute;
use ubume_cli::app::run::use_run_lifecycle::cancel_active_run;
use ubume_cli::runtime::event_loop::Cx;
use ubume_core::session::types::{TimelineEvent, ToolStatus};
use ubume_core::workspace::ownership::{OwnershipLease, acquire_ownership};

mod app_support;
use app_support::{app, host, run_app};

fn shell_events(app: &App) -> Vec<ubume_core::session::types::ShellEvent> {
    app.session
        .drawn_static_events()
        .iter()
        .chain(app.session.drawn_active_events())
        .filter_map(|event| match event {
            TimelineEvent::Shell(shell) => Some(shell.clone()),
            _ => None,
        })
        .collect()
}

fn alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Waits, on a thread of its own, for the marker file, then cancels the run from the
/// application's thread. The run's own work keeps the loop alive until then.
fn cancel_when_started(cx: &mut Cx<App>, marker: std::path::PathBuf) {
    let poster = cx.poster();
    std::thread::spawn(move || {
        let begin = Instant::now();
        while !marker.exists() && begin.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(5));
        }
        poster.post(|app, cx| {
            assert!(cancel_active_run(app, cx, true));
        });
    });
}

#[test]
fn a_shell_command_streams_its_output_and_finishes_with_the_result() {
    let sandbox = ubume_testkit::IsolatedEnv::new();
    let host = host(&sandbox);
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        handle_shell_execute(app, cx, "echo one; echo two 1>&2");
    });
    assert_eq!(app.state.active_run_id, None);
    assert!(app.state.cleanup.is_none());
    let events = shell_events(&app);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].status, ToolStatus::Completed);
    assert_eq!(events[0].lines, ["one"]);
    assert_eq!(events[0].stderr_lines, ["two"]);
    assert_eq!(events[0].exit_code, Some(0));
}

/// The submission ends when the command is the active run, not before: a prompt sent in
/// between would take its place.
#[test]
fn starting_is_over_once_the_command_is_the_active_run() {
    let sandbox = ubume_testkit::IsolatedEnv::new();
    let host = host(&sandbox);
    let mut app = app(&host, &[]);
    let seen = std::rc::Rc::new(std::cell::Cell::new(None));
    let note = std::rc::Rc::clone(&seen);
    run_app(&mut app, move |app, cx| {
        let started = handle_shell_execute(app, cx, "echo hello");
        assert_eq!(app.state.active_run_id, None);
        started.then(cx, move |app, _, ()| {
            note.set(Some(app.state.active_run_id.is_some()));
        });
    });
    assert_eq!(seen.get(), Some(true));
    assert_eq!(shell_events(&app).len(), 1);
}

#[test]
fn a_failing_shell_command_is_reported_as_failed() {
    let sandbox = ubume_testkit::IsolatedEnv::new();
    let host = host(&sandbox);
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        handle_shell_execute(app, cx, "exit 3");
    });
    let events = shell_events(&app);
    assert_eq!(events[0].status, ToolStatus::Failed);
    assert_eq!(events[0].exit_code, Some(3));
}

#[test]
fn a_command_whose_start_was_overtaken_by_a_run_is_dropped_and_the_lease_is_given_back() {
    let sandbox = ubume_testkit::IsolatedEnv::new();
    let host = host(&sandbox);
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        handle_shell_execute(app, cx, "echo never");
        // A run began while the workspace was being checked.
        app.state.active_run_id = Some(99);
    });
    assert!(shell_events(&app).is_empty());
    assert_eq!(app.state.active_run_id, Some(99));
    // The lease is free again: another one can be taken.
    let root = app.services.workspace_root.clone();
    let again: Result<OwnershipLease, _> =
        acquire_ownership(&host, &root, "execution", &*app.services.clock);
    assert!(again.is_ok(), "the lease was kept");
}

#[test]
fn cancelling_a_shell_command_stops_its_whole_process_tree() {
    let sandbox = ubume_testkit::IsolatedEnv::new();
    let host = host(&sandbox);
    let mut app = app(&host, &[]);
    let marker = sandbox.project().join("started");
    let pid_file = sandbox.project().join("grandchild.pid");
    // The shell guard refuses paths outside the workspace, so the sleeping process is started
    // by a script inside it: the sleep is a grandchild of the shell.
    let script = sandbox.project().join("sleeper.sh");
    std::fs::write(
        &script,
        "#!/bin/sh\n/bin/sleep 60 &\necho $! > grandchild.pid\n: > started\nwait\n",
    )
    .expect("the script");
    ubume_testkit::make_executable(&script);
    let watch_marker = marker.clone();
    let lease_free: Arc<Mutex<Option<bool>>> = Arc::default();
    let sink = Arc::clone(&lease_free);
    let waiter = Arc::clone(&lease_free);
    let watched_pid = pid_file.clone();
    run_app(&mut app, move |app, cx| {
        handle_shell_execute(app, cx, "./sleeper.sh");
        // Keep the loop going until the lease has been looked at.
        cx.spawn(
            "wait-for-the-check",
            move || {
                let begin = Instant::now();
                while waiter.lock().expect("waiter").is_none()
                    && begin.elapsed() < Duration::from_secs(20)
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
            },
            |_, _, ()| {},
        );
        // Wait, off the application's thread, for the command to be really running.
        cancel_when_started(cx, watch_marker);
        // Keep the loop going until the sleep is gone and its stop has been seen.
        cx.spawn(
            "watch-the-grandchild",
            move || {
                let begin = Instant::now();
                while !watched_pid.exists() && begin.elapsed() < Duration::from_secs(20) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                let pid = std::fs::read_to_string(&watched_pid).unwrap_or_default();
                let pid = pid.trim().to_string();
                std::thread::sleep(Duration::from_millis(200));
                while alive(&pid) && begin.elapsed() < Duration::from_secs(20) {
                    std::thread::sleep(Duration::from_millis(20));
                }
                (pid.clone(), alive(&pid))
            },
            move |app, cx, (pid, survived)| {
                assert!(!pid.is_empty());
                assert!(!survived, "the sleeping grandchild survived the cancel");
                // The lease goes back once the process has been seen to stop.
                app.state.stopping.clone().then(cx, move |app, _, ()| {
                    let root = app.services.workspace_root.clone();
                    let host = Arc::clone(&app.services.host);
                    let taken = acquire_ownership(&host, &root, "execution", &*app.services.clock);
                    *sink.lock().expect("sink") = Some(taken.is_ok());
                });
            },
        );
    });
    assert_eq!(app.state.active_run_id, None);
    assert_eq!(
        *lease_free.lock().expect("lease"),
        Some(true),
        "the lease was kept after the cancel"
    );
}

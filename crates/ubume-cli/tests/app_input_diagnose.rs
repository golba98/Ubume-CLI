//! `/diagnose github` through the application: the tools are asked on another thread, and the
//! report follows as a notice.

mod app_support;

use app_support::{app, host, run_app};
use ubume_cli::app::input::command_dispatch::{dispatch_command, github_diagnostics_text};
use ubume_cli::app::{App, Notice};
use ubume_cli::commands::handler::{CommandAction, CommandResult};
use ubume_core::session::types::TimelineEvent;
use ubume_testkit::IsolatedEnv;

/// The titles and texts of the notices, the newest included.
fn notices(app: &App) -> Vec<(String, String)> {
    let session = app.session.latest();
    session
        .static_events
        .iter()
        .chain(&session.active_events)
        .filter_map(|event| match event {
            TimelineEvent::System(notice) => Some((notice.title.clone(), notice.content.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn the_github_report_does_not_hold_up_the_application() {
    let sandbox = IsolatedEnv::new();
    // Nothing is on the path of this host, so neither git nor gh runs.
    let host = host(&sandbox);
    let expected = github_diagnostics_text(&host);
    let mut app = app(&host, &[]);
    run_app(&mut app, |app, cx| {
        let command = CommandResult {
            action: CommandAction::DiagnoseGithub,
            value: None,
            message: None,
        };
        dispatch_command(app, cx, &command);
        app.append_event(Notice::System, "Meanwhile", "still answering");
    });
    let said = notices(&app);
    let place = |title: &str| said.iter().position(|(found, _)| found == title);
    let report = place("GitHub Diagnostics").expect("the report");
    assert!(place("Meanwhile").expect("the other notice") < report);
    assert_eq!(said[report].1, expected);
}

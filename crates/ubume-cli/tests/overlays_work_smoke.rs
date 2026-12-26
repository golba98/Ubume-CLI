//! Each screen of the work overlays opens, draws and closes.

mod app_overlays;
mod app_support;
mod gaps_run;
mod overlays_work;

use app_overlays::{Step, call, escape};
use overlays_work::{run_work, work_host};
use ubume_cli::app::input::use_workbench_actions::open_workbench;
use ubume_cli::app::providers::use_provider_usage::open_usage_panel;
use ubume_core::session::types::Screen;
use ubume_testkit::IsolatedEnv;
use ubume_ui::panels::workbench_panel::WorkbenchView;

fn text(ran: &overlays_work::Ran, picture: usize) -> String {
    ran.pictures[picture].text().join("\n")
}

#[test]
fn every_workbench_view_opens_and_escape_closes_it() {
    for (view, title) in [
        (WorkbenchView::Queue, "QUEUE"),
        (WorkbenchView::Transcript, "TRANSCRIPT"),
        (WorkbenchView::Diff, "DIFF"),
        (WorkbenchView::Rewind, "REWIND"),
    ] {
        let sandbox = IsolatedEnv::new();
        let host = work_host(&sandbox, &[]);
        let ran = run_work(
            &host,
            100,
            30,
            vec![
                call(move |app, cx| open_workbench(app, cx, view)),
                Step::Snap,
                escape(),
            ],
        );
        assert!(text(&ran, 0).contains(title), "{}", text(&ran, 0));
        assert_eq!(*ran.app.state.screen.get(), Screen::Main);
    }
}

#[test]
fn the_usage_panel_opens_and_escape_closes_it() {
    let sandbox = IsolatedEnv::new();
    let host = work_host(&sandbox, &[]);
    let ran = run_work(
        &host,
        100,
        30,
        vec![call(open_usage_panel), Step::Snap, escape()],
    );
    assert!(text(&ran, 0).contains("Usage"), "{}", text(&ran, 0));
    assert_eq!(*ran.app.state.screen.get(), Screen::Main);
}

#[test]
fn a_plan_runs_to_its_end() {
    use overlays_work::{Action, run_plan};
    let sandbox = IsolatedEnv::new();
    let host = work_host(&sandbox, &[]);
    let (_, pictures) = run_plan(&host, 100, 30, None, |_| {
        vec![
            Action::Pace(std::time::Duration::from_millis(30)),
            Action::Do(Box::new(|app, cx| {
                open_workbench(app, cx, WorkbenchView::Queue)
            })),
            Action::Pace(std::time::Duration::from_millis(30)),
            Action::Snap,
        ]
    });
    assert_eq!(pictures.len(), 1);
}

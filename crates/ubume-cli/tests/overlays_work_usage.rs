//! The usage panel: its own one-second clock (mounted, ticking, stopped when the panel
//! leaves), the refresh key and the cooldown it counts down, on a clock that moves only to the
//! next timer.

mod app_overlays;
mod app_support;
mod gaps_run;
mod overlays_work;

use std::time::Duration;

use app_overlays::{Step, call, escape};
use overlays_work::{letter, run_script_gap, work_host};
use ubume_cli::app::providers::use_provider_usage::open_usage_panel;
use ubume_core::session::types::Screen;
use ubume_testkit::IsolatedEnv;

fn footer(ran: &overlays_work::Ran, picture: usize) -> String {
    ran.pictures[picture]
        .text()
        .into_iter()
        .find(|row| row.contains("Esc close"))
        .unwrap_or_default()
}

fn run(steps: Vec<Step>) -> overlays_work::Ran {
    let sandbox = IsolatedEnv::new();
    let host = work_host(&sandbox, &[]);
    run_script_gap(&host, 100, 30, None, Duration::from_secs(1), steps)
}

#[test]
fn the_cooldown_counts_down_one_second_at_a_time() {
    // The panel opens at the first second and asks the provider, which starts the cooldown.
    // Each picture is taken just before the tick of its own second.
    let nothing = || call(|_, _| {});
    let ran = run(vec![
        call(open_usage_panel),
        Step::Snap,
        Step::Snap,
        Step::Snap,
        nothing(),
        nothing(),
        nothing(),
        nothing(),
        nothing(),
        Step::Snap,
        escape(),
    ]);
    let rows: Vec<String> = (0..4).map(|n| footer(&ran, n)).collect();
    let wanted = ["R in 30s", "R in 29s", "R in 28s", "R in 22s"];
    for (row, wanted) in rows.iter().zip(wanted) {
        assert!(
            row.contains(&format!("Checked never · {wanted} · Esc close")),
            "{row}"
        );
    }
}

#[test]
fn after_the_cooldown_the_footer_offers_the_refresh_again() {
    let nothing = || call(|_, _| {});
    let steps: Vec<Step> = std::iter::once(call(open_usage_panel))
        .chain((0..31).map(|_| nothing()))
        .chain([Step::Snap, escape()])
        .collect();
    let ran = run(steps);
    let row = footer(&ran, 0);
    assert!(
        row.contains("Checked never · R refresh · Esc close"),
        "{row}"
    );
}

#[test]
fn leaving_the_panel_stops_its_clock_and_the_run_ends() {
    // The loop only comes to an end when no timer is left: the panel's tick must be gone.
    let ran = run(vec![call(open_usage_panel), Step::Snap, escape()]);
    assert_eq!(*ran.app.state.screen.get(), Screen::Main);
}

#[test]
fn refreshing_after_the_cooldown_starts_it_again() {
    let nothing = || call(|_, _| {});
    let steps: Vec<Step> = std::iter::once(call(open_usage_panel))
        .chain((0..31).map(|_| nothing()))
        .chain([letter("r"), Step::Snap, Step::Snap, escape()])
        .collect();
    let ran = run(steps);
    // The key at the 33rd second asked again; the cooldown counts from there.
    let row = footer(&ran, 0);
    assert!(row.contains("R in 30s"), "{row}");
    assert!(footer(&ran, 1).contains("R in 29s"), "{}", footer(&ran, 1));
}

#[test]
fn refresh_asks_again_after_the_cooldown_and_not_before() {
    let ran = run(vec![
        call(open_usage_panel),
        Step::Snap,
        letter("r"),
        Step::Snap,
        escape(),
    ]);
    // Within the cooldown the key does not reach the provider: the footer keeps counting.
    assert!(footer(&ran, 1).contains("R in 28s"), "{}", footer(&ran, 1));
}

#[test]
fn closing_before_the_answer_arrives_loses_nothing() {
    let ran = run(vec![
        call(|app, cx| {
            open_usage_panel(app, cx);
            app.state.screen.set(Screen::Main);
        }),
        call(open_usage_panel),
        Step::Snap,
        escape(),
    ]);
    // Opened again, the panel shows what the first request found.
    let screen = ran.pictures[0].text().join("\n");
    assert!(screen.contains("Usage could not be retrieved."), "{screen}");
}

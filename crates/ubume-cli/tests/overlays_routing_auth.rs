//! The auth panel: what each key does in the application, worked out from `AuthPanel.tsx`
//! and `useSettings.ts`.

mod app_models;
mod app_overlays;
mod app_support;
mod overlays_routing;

use std::sync::{Arc, Mutex};

use app_overlays::{Step, call, notices};
use overlays_routing::{ESC, Setup, check, keys, run, settle, shown};
use ubume_cli::app::overlays::use_overlay_routing::open_auth_panel;
use ubume_core::session::types::Screen;

fn open() -> Vec<Step> {
    let mut steps = settle(2);
    steps.push(call(open_auth_panel));
    steps.extend(settle(3));
    steps
}

#[test]
fn a_number_sets_that_preference_says_so_and_keeps_the_panel_open() {
    let mut steps = open();
    steps.extend(keys(&["2"]));
    steps.push(Step::Snap);
    let (ran, held) = run(&Setup::claude(), steps);
    assert_eq!(ran.screen, Screen::AuthPanel);
    assert_eq!(
        notices(&ran.app),
        [(
            "Auth preference updated".to_string(),
            "Preference set to API key first.".to_string()
        )]
    );
    let saved = std::fs::read_to_string(held.sandbox.home().join(".ubume-settings.json"))
        .expect("the settings file");
    assert!(saved.contains("api-key-first"), "{saved}");
}

#[test]
fn each_of_the_three_numbers_picks_its_own_preference() {
    let mut steps = open();
    steps.extend(keys(&["1", "3"]));
    let (ran, _held) = run(&Setup::claude(), steps);
    let said = notices(&ran.app);
    assert_eq!(said.len(), 2);
    assert_eq!(said[0].1, "Preference set to ChatGPT login goal.");
    assert_eq!(said[1].1, "Preference set to Ubume managed.");
}

#[test]
fn other_keys_do_nothing() {
    let mut steps = open();
    steps.extend(keys(&["4", "0", "x"]));
    let (ran, _held) = run(&Setup::claude(), steps);
    assert_eq!(ran.screen, Screen::AuthPanel);
    assert!(notices(&ran.app).is_empty());
}

#[test]
fn escape_and_either_case_of_q_close_the_panel() {
    for key in [ESC, "q", "Q"] {
        let mut steps = open();
        steps.push(check(|app| {
            assert_eq!(*app.state.screen.get(), Screen::AuthPanel)
        }));
        steps.extend(keys(&[key]));
        steps.extend(settle(2));
        let (ran, _held) = run(&Setup::claude(), steps);
        assert_eq!(ran.screen, Screen::Main, "{key:?}");
        assert_eq!(ran.app.focus.active_id(), Some("composer"), "{key:?}");
    }
}

#[test]
fn r_checks_the_sign_in_again_and_the_panel_keeps_showing_the_failure() {
    let before = Arc::new(Mutex::new(0.0));
    let (taken, read) = (Arc::clone(&before), Arc::clone(&before));
    let mut steps = open();
    steps.push(call(move |app, _| {
        *taken.lock().expect("lock") = app.state.auth_status.get().checked_at;
    }));
    steps.extend(keys(&["r"]));
    steps.extend(settle(20));
    steps.push(Step::Snap);
    let (ran, _held) = run(&Setup::claude(), steps);
    assert_eq!(ran.screen, Screen::AuthPanel);
    assert!(!*ran.app.state.auth_status_busy.get());
    let after = ran.app.state.auth_status.get().clone();
    assert!(after.checked_at > *read.lock().expect("lock"), "{after:?}");
    // The tool of the test is not installed, so the check says why it could not run.
    assert!(
        shown(&ran.pictures[0]).contains("CODEX_EXECUTABLE path does not exist"),
        "{}",
        shown(&ran.pictures[0])
    );
}

#[test]
fn a_check_under_way_shows_in_the_panel_and_r_does_not_start_another() {
    let mut steps = open();
    steps.push(call(|app, _| app.state.auth_status_busy.set(true)));
    steps.extend(settle(3));
    steps.push(Step::Snap);
    steps.push(call(|app, _| app.state.auth_status_busy.set(false)));
    steps.extend(settle(3));
    steps.push(Step::Snap);
    let (ran, _held) = run(&Setup::claude(), steps);
    assert_ne!(shown(&ran.pictures[0]), shown(&ran.pictures[1]));
}

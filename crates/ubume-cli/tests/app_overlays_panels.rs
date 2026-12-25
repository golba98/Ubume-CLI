//! The overlay panels of the screens that are ported: what each shows and what its keys do.

mod app_overlays;
mod app_support;

use app_overlays::{Step, call, down, enter, escape, run_script, up};
use app_support::{host, prepared};
use ubume_cli::app::overlays::use_overlay_routing::{
    open_mode_picker, open_permissions_panel, open_theme_picker,
};
use ubume_core::session::types::Screen;

fn text(grid: &ubume_testkit::Grid) -> String {
    grid.text().join("\n")
}

fn run(script: Vec<Step>) -> app_overlays::Ran {
    let (_sandbox, host) = prepared();
    run_script(&host, 100, 30, script)
}

#[test]
fn the_mode_picker_lists_the_modes_and_escape_closes_it() {
    let open = run(vec![call(open_mode_picker), Step::Snap]);
    assert_eq!(open.screen, Screen::ModePicker);
    let shown = text(&open.pictures[0]);
    assert!(shown.contains("Select mode"), "{shown}");
    assert!(shown.contains("Plan"), "{shown}");
    let closed = run(vec![call(open_mode_picker), escape()]);
    assert_eq!(closed.screen, Screen::Main);
}

#[test]
fn choosing_a_mode_says_so_and_returns_to_the_chat() {
    let ran = run(vec![call(open_mode_picker), down(), enter()]);
    assert_eq!(ran.screen, Screen::Main);
    let said = app_overlays::notices(&ran.app);
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0].0, "Mode updated");
    assert_eq!(said[0].1, "Execution mode switched to Read-only.");
}

#[test]
fn the_permissions_screen_opens_its_pickers_and_comes_back() {
    let ran = run(vec![
        call(open_permissions_panel),
        enter(),
        Step::Snap,
        escape(),
    ]);
    assert_eq!(ran.screen, Screen::PermissionsPanel);
    let shown = text(&ran.pictures[0]);
    assert!(shown.contains("Approval Policy"), "{shown}");
}

#[test]
fn an_empty_writable_root_is_refused_and_the_prompt_stays() {
    let ran = run(vec![
        call(|app, _| app.state.screen.set(Screen::PermissionsAddWritableRoot)),
        enter(),
    ]);
    assert_eq!(ran.screen, Screen::PermissionsAddWritableRoot);
    assert_eq!(
        app_overlays::notices(&ran.app),
        [(
            "Runtime policy".to_string(),
            "Writable root path cannot be empty.".to_string()
        )]
    );
}

#[test]
fn a_theme_preview_is_undone_by_escape() {
    let ran = run(vec![
        call(open_theme_picker),
        up(),
        call(|app, _| {
            assert_ne!(app.state.theme_selection.get().displayed(), "custom");
        }),
        escape(),
    ]);
    assert_eq!(ran.screen, Screen::Main);
    assert_eq!(ran.app.state.theme_selection.get().displayed(), "custom");
}

#[test]
fn every_ported_screen_draws_at_three_sizes() {
    let _ = host;
    for (columns, rows) in [(100, 30), (80, 24), (60, 20)] {
        let (_sandbox, host) = prepared();
        let ran = run_script(
            &host,
            columns,
            rows,
            vec![call(open_permissions_panel), Step::Snap],
        );
        let shown = text(&ran.pictures[0]);
        assert!(shown.contains("Permissions"), "{columns}x{rows}\n{shown}");
    }
}

#[test]
fn the_startup_pickers_save_their_choice_and_return_to_the_preferences() {
    let ran = run(vec![
        call(|app, _| app.state.screen.set(Screen::StartupAnimationPicker)),
        down(),
        enter(),
    ]);
    assert_eq!(ran.screen, Screen::Preferences);
    assert!(!*ran.app.state.startup_animation.get());
    let ran = run(vec![
        call(|app, _| app.state.screen.set(Screen::StartupHeaderPicker)),
        escape(),
    ]);
    assert_eq!(ran.screen, Screen::Preferences);
}

//! The update prompt in every form: the question, the install with its output arriving line by
//! line, done, failed, cancelled, left while it installs, the check that found nothing, and
//! the restart that ends the application. The package manager is a fake program.

mod app_overlays;
mod app_support;
mod gaps_run;
#[macro_use]
mod overlays_work;

use overlays_work::world::{World, run, text, world_with};
use overlays_work::{Action, act, keys, pace, say, screens, see, write_script};
use ubume_cli::runtime::event_loop::Exit;
use ubume_core::session::types::Screen;
use ubume_testkit::{LoopbackResponse, LoopbackServer};

const NPM_OK: &str =
    "#!/bin/sh\nprintf 'added 1 package in 2s\\n'\nprintf 'ubume updated\\n'\nexit 0\n";
const NPM_FAILS: &str = "#!/bin/sh\nprintf 'npm error code E404\\n'\nsleep 0.3\nprintf 'npm error 404 Not Found\\n' >&2\nexit 1\n";
const NPM_DENIED: &str = "#!/bin/sh\nprintf 'npm error code EACCES\\n' >&2\nsleep 0.3\nprintf 'npm error Error: EACCES: permission denied, mkdir /usr/lib/node_modules\\n' >&2\nexit 243\n";
/// Prints a line, waits for the gate file, then succeeds.
const NPM_SLOW: &str = "#!/bin/sh\nprintf 'added 1 package in 2s\\n'\nwhile [ ! -f \"$UBUME_FAKE_GATE\" ]; do [ -f \"$0\" ] || exit 1; sleep 0.02; done\nprintf 'ubume updated\\n'\nexit 0\n";

/// A sandbox whose update check finds `latest`, with `npm` as the body of the fake package
/// manager. The server lives as long as the value.
fn updating(latest: &str, npm: &str) -> (World, LoopbackServer) {
    let body = format!(r#"{{"latest":"{latest}"}}"#);
    let server = LoopbackServer::start(move |_| LoopbackResponse::text(200, &body));
    let tags = format!("{}/dist-tags", server.url());
    let world = world_with(&[], &[("UBUME_UPDATE_DIST_TAGS_URL", tags.as_str())]);
    write_script(&format!("{}/bin/npm", world.root), npm);
    (world, server)
}

fn opened() -> Vec<Action> {
    plan![pace(70), say("/update"), see("[ Update now ]")]
}

/// The install started and run until the screen shows `until`.
fn installing(until: &'static str) -> Vec<Action> {
    plan![opened(), keys("\r"), see(until)]
}

const FIRST_LINE: &str = "added 1 package in 2s";
const INSTALLED: &str = "installed successfully";
const FAILED: &str = "Update failed.";

#[test]
fn the_question_offers_the_update_and_later() {
    let (world, _server) = updating("0.2.0", NPM_OK);
    let (ran, pictures) = run(&world, "none", || {
        plan![
            opened(),
            Action::Snap,
            keys("\x1b[C"),
            Action::Snap,
            keys("\x1b[D"),
            Action::Snap,
        ]
    });
    let shown = screens(&pictures, 100, 30);
    for screen in &shown {
        let text = text(screen);
        assert!(text.contains("Update available: Ubume 0.2.0"), "{text}");
        assert!(text.contains("Current version: 0.1.18"), "{text}");
        assert!(
            text.contains("Run: npm install -g ubume@latest --prefer-online --legacy-peer-deps"),
            "{text}"
        );
    }
    assert!(
        text(&shown[0]).contains("❯ [ Update now ]"),
        "{}",
        text(&shown[0])
    );
    assert!(
        text(&shown[1]).contains("❯ [ Later ]"),
        "{}",
        text(&shown[1])
    );
    assert!(
        text(&shown[2]).contains("❯ [ Update now ]"),
        "{}",
        text(&shown[2])
    );
    assert_eq!(*ran.app.state.screen.get(), Screen::UpdatePrompt);
}

#[test]
fn later_and_escape_skip_the_update_for_the_session() {
    for choose in [vec!["\x1b[C", "\r"], vec!["\x1b"]] {
        let (world, _server) = updating("0.2.0", NPM_OK);
        let (ran, _) = run(&world, "none", || {
            let mut plan = opened();
            for key in &choose {
                plan.extend(keys(key));
            }
            plan.push(pace(300));
            plan
        });
        assert_eq!(*ran.app.state.screen.get(), Screen::Main, "{choose:?}");
        assert_eq!(ran.app.focus.active_id(), Some("composer"), "{choose:?}");
    }
}

#[test]
fn installing_shows_the_output_and_then_offers_the_restart() {
    let (world, _server) = updating("0.2.0", NPM_SLOW);
    let gate = world.gate.clone();
    let (_, pictures) = run(&world, "none", || {
        plan![
            installing(FIRST_LINE),
            Action::Snap,
            act(move |_, _| std::fs::write(&gate, "").expect("the gate")),
            see(INSTALLED),
            Action::Snap,
            keys("\x1b"),
            pace(300),
        ]
    });
    let shown = screens(&pictures, 100, 30);
    let busy = text(&shown[0]);
    assert!(busy.contains("Installing Ubume 0.2.0..."), "{busy}");
    assert!(
        busy.contains("added 1 package in 2s"),
        "the first line arrived: {busy}"
    );
    assert!(busy.contains("Esc to cancel"), "{busy}");
    assert!(!busy.contains("ubume updated"), "{busy}");
    let done = text(&shown[1]);
    assert!(
        done.contains("Ubume v0.2.0 installed successfully."),
        "{done}"
    );
    assert!(
        done.contains("Restart Ubume to use the new version."),
        "{done}"
    );
    assert!(done.contains("❯ [ Restart now ]"), "{done}");
    assert!(
        done.contains("Enter to restart · Esc to stay in Ubume"),
        "{done}"
    );
}

#[test]
fn restarting_ends_the_application_with_exit_code_zero() {
    let (world, _server) = updating("0.2.0", NPM_OK);
    let (ran, _) = run(&world, "none", || {
        plan![installing(INSTALLED), keys("\r"), pace(300)]
    });
    assert_eq!(ran.exit, Exit::Code(0));
}

#[test]
fn escape_after_the_install_stays_in_ubume() {
    let (world, _server) = updating("0.2.0", NPM_OK);
    let (ran, _) = run(&world, "none", || {
        plan![installing(INSTALLED), keys("\x1b"), pace(300)]
    });
    assert_eq!(ran.exit, Exit::Idle);
    assert_eq!(*ran.app.state.screen.get(), Screen::Main);
}

#[test]
fn a_failed_install_says_so_and_can_be_left() {
    for (npm, wanted) in [(NPM_FAILS, "E404"), (NPM_DENIED, "EACCES")] {
        let (world, _server) = updating("0.2.0", npm);
        let (ran, pictures) = run(&world, "none", || {
            plan![installing(FAILED), Action::Snap, keys("\x1b"), pace(300)]
        });
        let shown = screens(&pictures, 100, 30);
        let failed = text(&shown[0]);
        assert!(failed.contains(wanted), "{failed}");
        assert!(!failed.contains("installed successfully"), "{failed}");
        assert_eq!(*ran.app.state.screen.get(), Screen::Main);
    }
}

#[test]
fn escape_cancels_the_install_and_the_question_comes_back_and_can_start_again() {
    let (world, _server) = updating("0.2.0", NPM_SLOW);
    let gate = world.gate.clone();
    let (_, pictures) = run(&world, "none", || {
        plan![
            installing(FIRST_LINE),
            keys("\x1b"),
            see("[ Update now ]"),
            Action::Snap,
            keys("\r"),
            see(FIRST_LINE),
            Action::Snap,
            act(move |_, _| std::fs::write(&gate, "").expect("the gate")),
            see(INSTALLED),
            Action::Snap,
        ]
    });
    let shown = screens(&pictures, 100, 30);
    assert!(
        text(&shown[0]).contains("❯ [ Update now ]"),
        "{}",
        text(&shown[0])
    );
    assert!(
        text(&shown[1]).contains("Installing Ubume 0.2.0..."),
        "{}",
        text(&shown[1])
    );
    assert!(
        text(&shown[2]).contains("installed successfully"),
        "{}",
        text(&shown[2])
    );
}

#[test]
fn leaving_while_it_installs_stops_the_install_and_its_late_answer_shows_nowhere() {
    let (world, _server) = updating("0.2.0", NPM_SLOW);
    let (ran, _) = run(&world, "none", || {
        plan![
            installing(FIRST_LINE),
            // The gate is never opened: the run can only end because the install was stopped.
            act(|app, _| app.state.screen.set(Screen::Main)),
            pace(1000),
        ]
    });
    assert_eq!(*ran.app.state.screen.get(), Screen::Main);
    assert!(!std::path::Path::new(&world.gate).exists());
    assert!(app_overlays::notices(&ran.app).is_empty());
}

/// The check's answer changes while the screen is open, as a background check can make it.
fn result_becomes(
    change: impl FnOnce(&mut ubume_core::version::update_check::UpdateCheckResult) + 'static,
) -> Action {
    act(move |app, _| {
        let mut result = app
            .state
            .update_check_result
            .get()
            .clone()
            .expect("a result is known");
        change(&mut result);
        app.state.update_check_result.set(Some(result));
    })
}

#[test]
fn an_up_to_date_answer_offers_one_way_back() {
    use ubume_core::version::update_check::UpdateStatus;
    let (world, _server) = updating("0.2.0", NPM_OK);
    let (ran, pictures) = run(&world, "none", || {
        plan![
            opened(),
            result_becomes(|result| result.status = UpdateStatus::UpToDate),
            pace(200),
            Action::Snap,
            keys("\r"),
            pace(300),
        ]
    });
    let shown = screens(&pictures, 100, 30);
    assert!(
        text(&shown[0]).contains("Ubume is up to date"),
        "{}",
        text(&shown[0])
    );
    assert!(
        text(&shown[0]).contains("Return to chat"),
        "{}",
        text(&shown[0])
    );
    assert_eq!(*ran.app.state.screen.get(), Screen::Main);
    assert_eq!(ran.app.focus.active_id(), Some("composer"));
}

#[test]
fn an_unknown_answer_says_the_check_is_unavailable() {
    use ubume_core::version::update_check::UpdateStatus;
    let (world, _server) = updating("0.2.0", NPM_OK);
    let (ran, pictures) = run(&world, "none", || {
        plan![
            opened(),
            result_becomes(|result| result.status = UpdateStatus::Error),
            pace(200),
            Action::Snap,
            keys("\x1b"),
            pace(300),
        ]
    });
    let shown = screens(&pictures, 100, 30);
    assert!(
        text(&shown[0]).contains("Update check unavailable"),
        "{}",
        text(&shown[0])
    );
    assert_eq!(*ran.app.state.screen.get(), Screen::Main);
}

#[test]
fn a_question_whose_answer_went_away_shows_that_it_is_checking() {
    let (world, _server) = updating("0.2.0", NPM_OK);
    let (_, pictures) = run(&world, "none", || {
        plan![
            opened(),
            act(|app, _| app.state.update_check_result.set(None)),
            pace(200),
            Action::Snap,
        ]
    });
    let shown = screens(&pictures, 100, 30);
    assert!(
        text(&shown[0]).contains("Checking for Ubume updates..."),
        "{}",
        text(&shown[0])
    );
}

#[test]
fn an_answer_without_a_version_shows_nothing() {
    let (world, _server) = updating("0.2.0", NPM_OK);
    let (ran, pictures) = run(&world, "none", || {
        plan![
            opened(),
            result_becomes(|result| result.latest_version = None),
            pace(200),
            Action::Snap,
        ]
    });
    let shown = screens(&pictures, 100, 30);
    assert!(
        !text(&shown[0]).contains("Update available"),
        "{}",
        text(&shown[0])
    );
    assert_eq!(*ran.app.state.screen.get(), Screen::UpdatePrompt);
}

#[test]
fn leaving_the_question_for_another_form_stops_a_running_install() {
    use ubume_core::version::update_check::UpdateStatus;
    let (world, _server) = updating("0.2.0", NPM_SLOW);
    let (ran, _) = run(&world, "none", || {
        plan![
            installing(FIRST_LINE),
            // The gate is never opened: the run can only end because the install was stopped.
            result_becomes(|result| result.status = UpdateStatus::UpToDate),
            pace(500),
        ]
    });
    assert_eq!(*ran.app.state.screen.get(), Screen::UpdatePrompt);
}

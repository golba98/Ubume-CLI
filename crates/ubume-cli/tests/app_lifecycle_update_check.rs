//! The startup and background update check: what a result changes, what a failure leaves
//! alone, the retry after a failure, the shared manual check and the cleanup at the end.

mod app_support;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use app_support::{app, host, run_app, write};
use ubume_cli::app::App;
use ubume_cli::app::lifecycle::use_focus_routing::return_from_update_overlay;
use ubume_cli::app::lifecycle::use_update_check::{self, UpdateCheckSeam, request_update_check};
use ubume_cli::runtime::event_loop::Cx;
use ubume_core::cancel::CancelToken;
use ubume_core::config::settings::APP_VERSION;
use ubume_core::session::types::Screen;
use ubume_core::version::update_check::{
    UpdateCheckCache, UpdateCheckResult, UpdateSource, UpdateStatus, load_update_check_cache,
    save_update_check_cache,
};
use ubume_core::version::update_scheduler::CheckFn;
use ubume_testkit::IsolatedEnv;

const MINUTE: u64 = 60_000;

fn result(status: UpdateStatus, latest: Option<&str>, error: Option<&str>) -> UpdateCheckResult {
    UpdateCheckResult {
        status,
        current_version: APP_VERSION.to_string(),
        latest_version: latest.map(str::to_string),
        error_message: error.map(str::to_string),
        checked_at: 1_765_000_000_000.0,
        source: Some(UpdateSource::Npm),
    }
}

fn available(latest: &str) -> UpdateCheckResult {
    result(UpdateStatus::UpdateAvailable, Some(latest), None)
}

fn up_to_date() -> UpdateCheckResult {
    result(UpdateStatus::UpToDate, Some(APP_VERSION), None)
}

fn failed() -> UpdateCheckResult {
    result(
        UpdateStatus::Error,
        None,
        Some("getaddrinfo ENOTFOUND registry.npmjs.org"),
    )
}

/// A check that answers from a list and records the token of every request.
struct Scripted {
    results: Mutex<VecDeque<UpdateCheckResult>>,
    tokens: Mutex<Vec<CancelToken>>,
}

impl Scripted {
    fn new(results: Vec<UpdateCheckResult>) -> Arc<Scripted> {
        Arc::new(Scripted {
            results: Mutex::new(results.into()),
            tokens: Mutex::new(Vec::new()),
        })
    }

    fn requests(&self) -> usize {
        self.tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    fn check(self: &Arc<Self>) -> Arc<CheckFn> {
        let script = Arc::clone(self);
        Arc::new(move |token: &CancelToken| {
            script
                .tokens
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(token.clone());
            script
                .results
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pop_front()
                .ok_or_else(|| "unexpected extra update check".to_string())
        })
    }
}

/// A check that does not answer until it is released or cancelled.
fn held_check(
    release: Arc<Mutex<Option<UpdateCheckResult>>>,
    tokens: Arc<Mutex<Vec<CancelToken>>>,
) -> Arc<CheckFn> {
    Arc::new(move |token: &CancelToken| {
        tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(token.clone());
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(5) {
            if let Some(result) = release
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
            {
                return Ok(result);
            }
            if token.is_cancelled() {
                return Err("cancelled".to_string());
            }
            thread::sleep(Duration::from_millis(2));
        }
        Err("never released".to_string())
    })
}

/// Answers the held check after `ms` of real time.
fn release_after(
    release: &Arc<Mutex<Option<UpdateCheckResult>>>,
    ms: u64,
    answer: UpdateCheckResult,
) {
    let release = Arc::clone(release);
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(ms));
        *release.lock().unwrap_or_else(PoisonError::into_inner) = Some(answer);
    });
}

/// An application whose update check is `check`, started or not, in a throwaway home.
fn mount(sandbox: &IsolatedEnv, startup: bool, check: Arc<CheckFn>) -> App {
    let mut host = host(sandbox);
    host.env.remove("UBUME_CHANNEL");
    write(
        &format!("{}/.ubume-settings.json", host.home),
        &format!(r#"{{"updateCheck":{{"enabled":{startup}}}}}"#),
    );
    let mut app = app(&host, &[]);
    assert_eq!(app.services.startup_update_enabled, startup);
    app.hooks.update_check.seam = Some(UpdateCheckSeam {
        check: Some(check),
        policy: None,
        random: Some(Arc::new(|| 0.0)),
        trace: Some(Arc::new(|_, _| {})),
    });
    app
}

/// What `run_for` calls on every tick.
type Observer = Box<dyn FnMut(&mut App, &mut Cx<App>, u64)>;

/// Runs one loop for `total_ms` of loop time. Every `tick_ms` the threads get a moment to
/// finish and `each` sees the application with the loop time reached.
fn run_for(
    app: &mut App,
    total_ms: u64,
    tick_ms: u64,
    first: impl FnOnce(&mut App, &mut Cx<App>) + 'static,
    each: impl FnMut(&mut App, &mut Cx<App>, u64) + 'static,
) {
    fn tick(app: &mut App, cx: &mut Cx<App>, at: u64, total: u64, step: u64, mut each: Observer) {
        // Short ticks are for tests that wait for a thread of the check.
        thread::sleep(Duration::from_millis(if step <= 500 { 25 } else { 3 }));
        each(app, cx, at);
        if at >= total {
            cx.exit(0);
            return;
        }
        cx.set_timeout(Duration::from_millis(step), move |app, cx| {
            tick(app, cx, at + step, total, step, each);
        });
    }
    run_app(app, move |app, cx| {
        first(app, cx);
        tick(app, cx, 0, total_ms, tick_ms, Box::new(each));
    });
}

fn status(app: &App) -> Option<UpdateStatus> {
    app.state
        .update_check_result
        .latest()
        .as_ref()
        .map(|result| result.status)
}

fn latest(app: &App) -> Option<String> {
    app.state
        .update_check_result
        .latest()
        .as_ref()
        .and_then(|result| result.latest_version.clone())
}

/// `run_for` with nothing to do on each tick.
fn run_quietly(app: &mut App, total_ms: u64, tick_ms: u64) {
    run_for(app, total_ms, tick_ms, |_, _| {}, |_, _, _| {});
}

#[test]
fn an_update_at_launch_is_shown_without_taking_focus() {
    let sandbox = IsolatedEnv::new();
    let script = Scripted::new(vec![available("0.1.11")]);
    let mut app = mount(&sandbox, true, script.check());
    run_quietly(&mut app, 1_000, 500);
    assert_eq!(*app.state.screen.get(), Screen::Main);
    assert_eq!(status(&app), Some(UpdateStatus::UpdateAvailable));
    assert_eq!(latest(&app).as_deref(), Some("0.1.11"));
    let cache = load_update_check_cache(&app.services.host).expect("a saved cache");
    assert!(cache.update_available);
    assert_eq!(cache.latest_version.as_deref(), Some("0.1.11"));
}

#[test]
fn launching_while_up_to_date_shows_no_update() {
    let sandbox = IsolatedEnv::new();
    let script = Scripted::new(vec![up_to_date()]);
    let mut app = mount(&sandbox, true, script.check());
    run_quietly(&mut app, 1_000, 500);
    assert_eq!(*app.state.screen.get(), Screen::Main);
    assert_eq!(status(&app), Some(UpdateStatus::UpToDate));
    let cache = load_update_check_cache(&app.services.host).expect("a saved cache");
    assert!(!cache.update_available);
}

#[test]
fn a_failed_startup_check_stores_nothing_and_retries_in_thirty_seconds() {
    let sandbox = IsolatedEnv::new();
    let script = Scripted::new(vec![failed(), up_to_date()]);
    let mut app = mount(&sandbox, true, script.check());
    let seen = Rc::new(RefCell::new(Vec::new()));
    let record = Rc::clone(&seen);
    let counted = Arc::clone(&script);
    run_for(
        &mut app,
        31_000,
        1_000,
        |_, _| {},
        move |app, _, at| {
            if at == 5_000 {
                let snapshot = app.hooks.update_check.snapshot().expect("a scheduler");
                record.borrow_mut().push((
                    status(app),
                    counted.requests(),
                    snapshot.consecutive_failures,
                    *app.state.screen.get(),
                ));
            }
        },
    );
    assert_eq!(
        *seen.borrow(),
        vec![(None, 1, 1, Screen::Main)],
        "a failure is not stored as a result"
    );
    assert_eq!(script.requests(), 2, "the retry came after thirty seconds");
    assert_eq!(status(&app), Some(UpdateStatus::UpToDate));
}

#[test]
fn a_failed_startup_check_falls_back_to_a_cached_update() {
    let sandbox = IsolatedEnv::new();
    let script = Scripted::new(vec![result(
        UpdateStatus::Error,
        None,
        Some("The operation timed out"),
    )]);
    let mut app = mount(&sandbox, true, script.check());
    save_update_check_cache(
        &UpdateCheckCache {
            last_checked: 1_765_000_000_000.0 - 60_000.0,
            current_version: APP_VERSION.to_string(),
            latest_version: Some("0.1.11".to_string()),
            update_available: true,
        },
        &app.services.host,
    );
    // The cache was written after startup, so nothing is known until the failure.
    app.state.update_check_result.replace(None);
    run_quietly(&mut app, 1_000, 500);
    assert_eq!(*app.state.screen.get(), Screen::Main);
    assert_eq!(status(&app), Some(UpdateStatus::UpdateAvailable));
    assert_eq!(latest(&app).as_deref(), Some("0.1.11"));
}

#[test]
fn an_update_published_mid_session_is_picked_up() {
    let sandbox = IsolatedEnv::new();
    let script = Scripted::new(vec![up_to_date(), available("0.1.11")]);
    let mut app = mount(&sandbox, true, script.check());
    run_quietly(&mut app, 15 * MINUTE + 5_000, 5_000);
    assert_eq!(*app.state.screen.get(), Screen::Main);
    assert_eq!(status(&app), Some(UpdateStatus::UpdateAvailable));
    assert_eq!(latest(&app).as_deref(), Some("0.1.11"));
}

#[test]
fn a_detected_update_survives_later_failures() {
    let sandbox = IsolatedEnv::new();
    let script = Scripted::new(vec![up_to_date(), available("0.1.11"), failed(), failed()]);
    let mut app = mount(&sandbox, true, script.check());
    run_quietly(&mut app, 30 * MINUTE + 60_000, 5_000);
    assert_eq!(script.requests(), 4);
    assert_eq!(status(&app), Some(UpdateStatus::UpdateAvailable));
    assert_eq!(latest(&app).as_deref(), Some("0.1.11"));
}

#[test]
fn finding_the_same_update_again_changes_nothing() {
    let sandbox = IsolatedEnv::new();
    let script = Scripted::new(vec![up_to_date(), available("0.1.11"), available("0.1.11")]);
    let mut app = mount(&sandbox, true, script.check());
    let versions = Rc::new(RefCell::new(Vec::new()));
    let record = Rc::clone(&versions);
    run_for(
        &mut app,
        30 * MINUTE + 10_000,
        5_000,
        |_, _| {},
        move |app, _, at| {
            if at == 15 * MINUTE + 10_000 || at == 30 * MINUTE + 10_000 {
                record
                    .borrow_mut()
                    .push(app.state.update_check_result.version());
            }
        },
    );
    assert_eq!(script.requests(), 3);
    let versions = versions.borrow();
    assert_eq!(versions.len(), 2);
    assert_eq!(
        versions[0], versions[1],
        "the notice was not published again"
    );
}

#[test]
fn a_late_result_never_changes_the_screen() {
    let sandbox = IsolatedEnv::new();
    let release = Arc::new(Mutex::new(None));
    let mut app = mount(
        &sandbox,
        true,
        held_check(Arc::clone(&release), Arc::default()),
    );
    release_after(&release, 150, up_to_date());
    run_for(
        &mut app,
        3_000,
        500,
        |app, _| app.state.screen.set(Screen::ModelPicker),
        |_, _, _| {},
    );
    assert_eq!(*app.state.screen.get(), Screen::ModelPicker);
    assert_eq!(status(&app), Some(UpdateStatus::UpToDate));
}

#[test]
fn dismissing_the_prompt_is_not_undone_by_background_checks() {
    let sandbox = IsolatedEnv::new();
    let script = Scripted::new(vec![
        available("0.1.11"),
        available("0.1.11"),
        available("0.1.12"),
    ]);
    let mut app = mount(&sandbox, true, script.check());
    let screens = Rc::new(RefCell::new(Vec::new()));
    let record = Rc::clone(&screens);
    run_for(
        &mut app,
        30 * MINUTE + 10_000,
        5_000,
        |app, _| app.state.screen.set(Screen::UpdatePrompt),
        move |app, _, at| {
            if at == 10_000 {
                return_from_update_overlay(app);
            }
            record.borrow_mut().push(*app.state.screen.get());
        },
    );
    assert_eq!(script.requests(), 3);
    let screens = screens.borrow();
    assert_eq!(screens[1], Screen::UpdatePrompt);
    assert!(screens[3..].iter().all(|screen| *screen == Screen::Main));
    assert_eq!(latest(&app).as_deref(), Some("0.1.12"));
}

#[test]
fn manual_checks_join_the_check_in_flight() {
    let sandbox = IsolatedEnv::new();
    let release = Arc::new(Mutex::new(None));
    let tokens: Arc<Mutex<Vec<CancelToken>>> = Arc::default();
    let mut app = mount(
        &sandbox,
        true,
        held_check(Arc::clone(&release), Arc::clone(&tokens)),
    );
    release_after(&release, 200, available("0.1.11"));
    let outcomes = Rc::new(RefCell::new(Vec::new()));
    let seen = Rc::clone(&outcomes);
    run_for(
        &mut app,
        3_000,
        500,
        move |_, cx| {
            // Two turns on, the startup check is under way.
            cx.next_turn(move |_, cx| {
                cx.next_turn(move |app, cx| {
                    for _ in 0..2 {
                        let seen = Rc::clone(&seen);
                        request_update_check(app, cx)
                            .then(cx, move |_, _, result| seen.borrow_mut().push(result));
                    }
                });
            });
        },
        |_, _, _| {},
    );
    assert_eq!(
        tokens.lock().unwrap_or_else(PoisonError::into_inner).len(),
        1
    );
    let outcomes = outcomes.borrow();
    assert_eq!(outcomes.len(), 2);
    assert_eq!(outcomes[0], outcomes[1]);
    assert_eq!(outcomes[0].status, UpdateStatus::UpdateAvailable);
}

#[test]
fn manual_checks_work_without_polling_when_startup_checks_are_off() {
    let sandbox = IsolatedEnv::new();
    let script = Scripted::new(vec![available("0.1.11")]);
    let mut app = mount(&sandbox, false, script.check());
    let outcome = Rc::new(RefCell::new(None));
    let seen = Rc::clone(&outcome);
    let counted = Arc::clone(&script);
    let before = Rc::new(RefCell::new(None));
    let early = Rc::clone(&before);
    run_for(
        &mut app,
        3_000,
        500,
        |_, _| {},
        move |app, cx, at| {
            if at == 500 {
                *early.borrow_mut() = Some(counted.requests());
                let seen = Rc::clone(&seen);
                request_update_check(app, cx).then(cx, move |app, _, result| {
                    app.state.update_check_result.replace(Some(result.clone()));
                    *seen.borrow_mut() = Some(result);
                });
            }
        },
    );
    assert_eq!(*before.borrow(), Some(0), "nothing is requested on its own");
    assert_eq!(
        outcome.borrow().as_ref().map(|result| result.status),
        Some(UpdateStatus::UpdateAvailable)
    );
    assert_eq!(status(&app), Some(UpdateStatus::UpdateAvailable));
}

#[test]
fn ending_stops_polling_and_cancels_the_check_in_flight() {
    let sandbox = IsolatedEnv::new();
    let script = Scripted::new(vec![up_to_date()]);
    let mut app = mount(&sandbox, true, script.check());
    let seen = Rc::new(RefCell::new(Vec::new()));
    let record = Rc::clone(&seen);
    run_for(
        &mut app,
        3_000,
        500,
        |_, _| {},
        move |app, cx, at| {
            if at == 1_000 {
                let armed = app
                    .hooks
                    .update_check
                    .snapshot()
                    .is_some_and(|snapshot| snapshot.next_check_at.is_some());
                record.borrow_mut().push(armed);
            }
            if at == 1_500 {
                use_update_check::ended(app, cx);
                record
                    .borrow_mut()
                    .push(app.hooks.update_check.snapshot().is_some());
            }
        },
    );
    assert_eq!(*seen.borrow(), vec![true, false]);

    let release = Arc::new(Mutex::new(None));
    let tokens: Arc<Mutex<Vec<CancelToken>>> = Arc::default();
    let other = IsolatedEnv::new();
    let mut second = mount(&other, true, held_check(release, Arc::clone(&tokens)));
    run_for(
        &mut second,
        3_000,
        500,
        |_, cx| {
            cx.next_turn(|_, cx| {
                cx.next_turn(use_update_check::ended);
            });
        },
        |_, _, _| {},
    );
    let tokens = tokens.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(tokens.len(), 1);
    assert!(tokens[0].is_cancelled());
}

#[test]
fn a_pending_check_leaves_an_explicit_update_overlay_open() {
    let sandbox = IsolatedEnv::new();
    let release = Arc::new(Mutex::new(None));
    let mut app = mount(
        &sandbox,
        true,
        held_check(Arc::clone(&release), Arc::default()),
    );
    release_after(&release, 150, up_to_date());
    run_for(
        &mut app,
        3_000,
        500,
        |app, _| app.state.screen.set(Screen::UpdatePrompt),
        |_, _, _| {},
    );
    assert_eq!(*app.state.screen.get(), Screen::UpdatePrompt);
    assert_eq!(status(&app), Some(UpdateStatus::UpToDate));
}

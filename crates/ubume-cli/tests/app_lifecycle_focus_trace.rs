//! The input diagnostics name where the keys go once each time a screen opens or the composer
//! is replaced, however often that screen is drawn.
//!
//! The diagnostics channel is process-wide, so this file holds one test.

mod app_support;

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use app_support::{app, host, run_app};
use ubume_core::perf::{self, Channel};
use ubume_core::session::types::Screen;
use ubume_testkit::IsolatedEnv;

#[test]
fn the_focus_is_traced_once_for_each_screen() {
    let targets: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = Arc::clone(&targets);
    perf::install(
        &[Channel::Input],
        Arc::new(move |_, event, fields| {
            if event == "focus_route" {
                sink.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(fields["focusTarget"].as_str().unwrap_or("?").to_string());
            }
        }),
    );
    let sandbox = IsolatedEnv::new();
    let mut app = app(&host(&sandbox), &[]);
    run_app(&mut app, |app, cx| {
        app.redraw();
        for (step, screen) in [
            None,
            Some(Screen::ThemePicker),
            None,
            Some(Screen::Main),
            None,
        ]
        .into_iter()
        .enumerate()
        {
            let at = Duration::from_millis(100 * (step as u64 + 1));
            cx.set_timeout(at, move |app, _| match screen {
                Some(screen) => app.state.screen.set(screen),
                None => app.redraw(),
            });
        }
    });
    perf::uninstall();
    let targets = targets.lock().unwrap_or_else(PoisonError::into_inner);
    // Coming back to the main screen replaces the composer, which routes the focus once more.
    assert_eq!(
        *targets,
        ["composer", "theme-picker", "composer", "composer"]
    );
}

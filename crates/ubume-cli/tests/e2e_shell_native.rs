//! The reference's "native mode" tests of the whole screen (`AppShell.test.tsx`): while an
//! answer streams, Page Up and End belong to the terminal. The application shows no pause
//! indicator and no history position of its own, before or after the keys.
#![cfg_attr(windows, allow(dead_code, unused_imports, unused_variables))]

mod app_support;

use std::time::Duration;

use app_support::{app, prepared, run_app_shown};
use ubume_cli::app::App;
use ubume_cli::app::screen;
use ubume_cli::runtime::event_loop::Cx;
use ubume_cli::runtime::input::Delivery;
use ubume_core::session::app_session::SessionAction;
use ubume_core::session::chat_lifecycle::UiStateAction;
use ubume_term::input::parse_input;

fn press(app: &mut App, cx: &mut Cx<App>, text: &str) {
    let batch = vec![
        Delivery::Chunk(text.to_string()),
        Delivery::Input {
            text: text.to_string(),
            key: parse_input(text),
        },
    ];
    screen::input(app, cx, batch);
}

fn after(ms: u64, cx: &mut Cx<App>, task: impl FnOnce(&mut App, &mut Cx<App>) + 'static) {
    cx.set_timeout(Duration::from_millis(ms), task);
}

/// `History <digits>%`.
fn shows_history_position(text: &str) -> bool {
    text.match_indices("History ").any(|(at, _)| {
        let rest = &text[at + "History ".len()..];
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        digits > 0 && rest[digits..].starts_with('%')
    })
}

fn indicator(text: &str) -> bool {
    text.contains("End to follow") || shows_history_position(text)
}

/// The screen after the application started a streaming answer and `keys` were pressed one
/// after the other.
fn streaming_with(keys: &'static [&'static str]) -> Vec<String> {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let (_, grid) = run_app_shown(&mut app, move |_, cx| {
        after(100, cx, |app, _| {
            app.dispatch(SessionAction::UiAction(UiStateAction::PromptRunStarted {
                turn_id: 1,
            }));
            app.dispatch(SessionAction::UiAction(
                UiStateAction::FirstAssistantDelta { turn_id: 1 },
            ));
        });
        for (index, key) in keys.iter().enumerate() {
            after(300 + 100 * index as u64, cx, move |app, cx| {
                press(app, cx, key)
            });
        }
        // The busy animation never settles by itself: end the run once the keys are in.
        let end = 400 + 100 * keys.len() as u64;
        after(end, cx, |_, cx| cx.exit(0));
    });
    grid.text()
}

#[test]
fn native_mode_page_up_is_not_intercepted_by_an_in_app_pause_indicator() {
    let screen = streaming_with(&["\u{1b}[5~"]);
    let text = screen.join("\n");
    assert!(
        text.contains(" is working"),
        "the run state is on screen: {text}"
    );
    assert!(
        !indicator(&text),
        "native terminal owns history navigation: {text}"
    );
}

#[test]
fn native_mode_end_does_not_activate_application_history_ui() {
    let screen = streaming_with(&["\u{1b}[5~", "\u{1b}[F"]);
    let text = screen.join("\n");
    assert!(text.contains(" is working"), "{text}");
    assert!(!indicator(&text), "{text}");
    let tail = screen[screen.len().saturating_sub(10)..].join("\n");
    assert!(!tail.contains("End to follow"));
}

#[test]
fn native_mode_busy_streaming_never_mounts_a_native_paused_notice() {
    let screen = streaming_with(&["\u{1b}[5~", "\u{1b}[6~", "\u{1b}[H", "\u{1b}[F"]);
    let text = screen.join("\n");
    assert!(text.contains(" is working"), "{text}");
    assert!(!indicator(&text), "{text}");
}

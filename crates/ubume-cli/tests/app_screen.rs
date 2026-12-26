//! The whole application drawn on a terminal: what each change leaves on the screen.

mod app_support;

use std::time::Duration;

use app_support::{app, prepared, run_app_shown, run_app_written};
use ubume_cli::app::{App, Notice};
use ubume_cli::runtime::event_loop::{Application, Cx, Exit};
use ubume_cli::runtime::input::Delivery;
use ubume_core::session::app_session::SessionAction;
use ubume_core::session::types::Screen;
use ubume_term::input::parse_input;
use ubume_term::sys::Size;
use ubume_testkit::Grid;

fn shown(first: impl FnOnce(&mut App, &mut Cx<App>) + 'static) -> Vec<String> {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let (exit, grid): (Exit, Grid) = run_app_shown(&mut app, first);
    assert_eq!(exit, Exit::Idle);
    grid.text()
}

fn after(ms: u64, cx: &mut Cx<App>, task: impl FnOnce(&mut App, &mut Cx<App>) + 'static) {
    cx.set_timeout(Duration::from_millis(ms), task);
}

/// Presses the key that sends `text`, as one read of the terminal.
fn press(app: &mut App, cx: &mut Cx<App>, text: &str) {
    let key = Delivery::Input {
        text: text.to_string(),
        key: parse_input(text),
    };
    app.input(cx, vec![Delivery::Chunk(text.to_string()), key]);
}

fn times(screen: &[String], text: &str) -> usize {
    screen.iter().filter(|line| line.contains(text)).count()
}

#[test]
fn a_notice_stands_below_the_header() {
    let screen = shown(|app, _| app.append_event(Notice::System, "A title", "Some text"));
    let header = screen.iter().position(|line| line.contains("v0.1.18"));
    let notice = screen.iter().position(|line| line.contains("A title"));
    assert!(header.is_some() && header < notice, "{screen:#?}");
}

#[test]
fn an_overlay_hides_the_transcript_and_gives_it_back_with_what_came_meanwhile() {
    let open = shown(|app, _| {
        app.append_event(Notice::System, "Before", "one");
        app.state.screen.set(Screen::ThemePicker);
    });
    assert_eq!(times(&open, "Before"), 0, "{open:#?}");
    let closed = shown(|app, cx| {
        app.append_event(Notice::System, "Before", "one");
        after(100, cx, |app, _| app.state.screen.set(Screen::ThemePicker));
        after(200, cx, |app, _| {
            app.append_event(Notice::System, "Meanwhile", "two")
        });
        after(300, cx, |app, _| app.state.screen.set(Screen::Main));
    });
    assert_eq!(
        (times(&closed, "Before"), times(&closed, "Meanwhile")),
        (1, 1),
        "{closed:#?}"
    );
}

#[test]
fn a_repaint_shows_the_same_screen_and_a_cleared_transcript_is_gone() {
    let fill = |app: &mut App| {
        for number in 0..4 {
            app.append_event(Notice::System, &format!("Notice {number}"), "text");
        }
    };
    let plain = shown(move |app, _| fill(app));
    let repainted = shown(move |app, cx| {
        fill(app);
        after(100, cx, |app, _| app.repaint());
    });
    assert_eq!(plain, repainted);
    let cleared = shown(move |app, cx| {
        fill(app);
        let clear = SessionAction::ClearTranscript { seed_events: None };
        after(100, cx, |app, _| app.dispatch(clear));
    });
    assert_eq!(times(&cleared, "Notice"), 0, "{cleared:#?}");
}

#[test]
fn a_long_history_is_whole_after_the_terminal_became_narrower() {
    let screen = shown(|app, cx| {
        for number in 0..40 {
            app.append_event(Notice::System, &format!("Notice {number}"), "text");
        }
        after(100, cx, |app, cx| {
            let size = Size {
                columns: 70,
                rows: 30,
            };
            app.resized(cx, Some(size));
        });
    });
    for number in 35..40 {
        assert_eq!(
            times(&screen, &format!("Notice {number}")),
            1,
            "{screen:#?}"
        );
    }
}

/// Makes ten changes 5 ms apart, each showing one more `x` after `label`, and counts the ones
/// that reached the terminal.
fn drawn_of_ten(
    label: &str,
    change: impl Fn(&mut App, &mut Cx<App>, usize) + Copy + 'static,
) -> usize {
    let (_sandbox, host) = prepared();
    let mut app = app(&host, &[]);
    let (exit, written) = run_app_written(&mut app, move |_, cx| {
        after(500, cx, move |app, cx| {
            change(app, cx, 0);
            for number in 1..=10 {
                let wait = 100 + 5 * number as u64;
                after(wait, cx, move |app, cx| change(app, cx, number));
            }
        });
    });
    assert_eq!(exit, Exit::Idle);
    (1..=10)
        .filter(|number| written.contains(&format!("{label}{} ", "x".repeat(*number))))
        .count()
}

#[test]
fn only_what_a_part_changes_by_itself_waits_for_the_next_drawing() {
    // The application's own state, as a streamed answer is.
    let notices = drawn_of_ten("Theme ", |app, _, number| {
        let text = format!("Theme {} set", "x".repeat(number));
        app.state.theme_notice.set(Some(text));
    });
    assert_eq!(notices, 10);
    // The words of a history search, which only the composer keeps.
    let searched = drawn_of_ten("History search: ", |app, cx, number| {
        press(app, cx, if number == 0 { "\u{12}" } else { "x" });
    });
    assert!((2..6).contains(&searched), "{searched} of 10");
}

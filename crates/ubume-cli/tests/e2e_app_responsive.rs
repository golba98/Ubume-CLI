//! The reference's `src/ui/responsiveLayout.test.tsx` with its fixture
//! `src/test/fixtures/responsiveLayout.tsx`. The reference mounts the shell and the composer
//! with fixed labels; here the same checks run on the whole application started at each size
//! (it composes the same header, editor and footer), and the last frame it drew is read as
//! the reference reads Ink's last output: no row wider than the terminal, no more rows than
//! the terminal has, the prompt mark and the model there.
#![cfg(unix)]

mod app_support;
mod e2e_app;

use std::time::Duration;

use e2e_app::{Controlled, Launch, Ui};
use ubume_core::session::app_session::SessionAction;
use ubume_testkit::IsolatedEnv;

const MATRIX: [(u16, u16); 21] = [
    (100, 22),
    (100, 30),
    (140, 22),
    (80, 22),
    (100, 15),
    (60, 15),
    (40, 10),
    (160, 40),
    (200, 22),
    (80, 60),
    (240, 60),
    (300, 80),
    (120, 30),
    (140, 35),
    (200, 50),
    (90, 20),
    (80, 24),
    (80, 18),
    (70, 16),
    (50, 12),
    (30, 8),
];

const DRAFT: &str = "A multiline draft\n開発👩🏽‍💻\nthird\nfourth\nfifth\nsixth";

fn host_with_style(env: &IsolatedEnv, style: &str) -> ubume_core::Host {
    std::fs::write(
        env.home().join(".ubume-settings.json"),
        format!(
            r#"{{"updateCheck":{{"enabled":false}},"ui":{{"theme":"purple","startupLogoStyle":"{style}","startupAnimation":false}}}}"#
        ),
    )
    .expect("settings");
    e2e_app::host_in(env, "project", &[])
}

/// The input box is whole: the corners, and an edge on both sides of every row between. The
/// renderer cuts a row that is too wide, and a frame that is too high, so a layout that does
/// not fit shows here as a missing edge rather than as a row out of bounds.
fn box_is_whole(lines: &[String]) -> Result<(), String> {
    let top = lines
        .iter()
        .position(|line| line.starts_with('╭'))
        .ok_or("no top edge")?;
    let width = ubume_text::string_width(&lines[top]);
    for (at, line) in lines.iter().enumerate().skip(top) {
        let (left, right, last) = match line.chars().next() {
            Some('╭') if at == top => ('╭', '╮', false),
            Some('│') => ('│', '│', false),
            Some('╰') => ('╰', '╯', true),
            _ => return Err(format!("row {at} is not part of the box")),
        };
        if !(line.starts_with(left) && line.ends_with(right))
            || ubume_text::string_width(line) != width
        {
            return Err(format!("row {at} lacks an edge"));
        }
        if last {
            return Ok(());
        }
    }
    Err("no bottom edge".to_string())
}

/// What the matrix demands of a screen.
fn check(ui: &Ui, style: &str, columns: u16, rows: u16, draft: bool) {
    ui.until(
        &format!("{style} {columns}x{rows}: the model and the prompt mark"),
        |ui| {
            let frame = ui.frame();
            frame.contains("fixture-model") && frame.contains('❯')
        },
    );
    ui.settle(Duration::from_millis(150));
    let lines = ui.last_frame();
    let shown = lines.join("\n");
    for line in &lines {
        assert!(
            ubume_text::string_width(line) <= usize::from(columns),
            "{style} {columns}x{rows} draft {draft}: horizontal bounds\n{shown}"
        );
    }
    assert!(
        lines.len() <= usize::from(rows),
        "{style} {columns}x{rows} draft {draft}: {} rows exceed viewport\n{shown}",
        lines.len()
    );
    assert!(shown.contains('❯'), "{style} {columns}x{rows}\n{shown}");
    assert_eq!(
        box_is_whole(&lines),
        Ok(()),
        "{style} {columns}x{rows} draft {draft}\n{shown}"
    );
    assert!(
        shown.contains("fixture-model"),
        "{style} {columns}x{rows}\n{shown}"
    );
}

fn matrix(style: &str) {
    let env = IsolatedEnv::new();
    let host = host_with_style(&env, style);
    for (columns, rows) in MATRIX {
        let provider = Controlled::new();
        let ui = Ui::start(
            &host,
            Launch::new()
                .args(&["--model", "fixture-model", "--no-clear"])
                .provider(provider)
                .size(columns, rows),
        );
        check(&ui, style, columns, rows, false);
        ui.ask(|app| {
            app.dispatch(SessionAction::SetInput {
                value: DRAFT.to_string(),
                cursor: None,
            });
        });
        ui.until("the draft is on", |ui| {
            ui.frame().contains("sixth") || rows < 12
        });
        check(&ui, style, columns, rows, true);
        ui.dispose();
    }
}

#[test]
fn normal_real_header_editor_and_footer_fit_the_complete_requested_matrix() {
    matrix("normal");
}

#[test]
fn minimal_real_header_editor_and_footer_fit_the_complete_requested_matrix() {
    matrix("minimal");
}

#[test]
fn simple_real_header_editor_and_footer_fit_the_complete_requested_matrix() {
    matrix("simple");
}

#[test]
fn live_resize_bursts_preserve_editable_draft_and_use_final_dimensions() {
    let env = IsolatedEnv::new();
    let host = host_with_style(&env, "simple");
    let provider = Controlled::new();
    let ui = Ui::start(
        &host,
        Launch::new()
            .args(&["--model", "fixture-model", "--no-clear"])
            .provider(provider.clone())
            .size(100, 22),
    );
    ui.until_frame("fixture-model");
    ui.keys("draft kept");
    ui.until_frame("draft kept");
    for (columns, rows) in MATRIX.iter().copied().chain([(0, 0), (100, 22)]) {
        ui.resize_device(columns, rows);
    }
    ui.until("the final dimensions apply", |ui| {
        ui.ask(|app| {
            let viewport = app.state.viewport.get();
            (viewport.cols, viewport.rows)
        }) == (100, 22)
    });
    ui.until("the draft is drawn at the final size", |ui| {
        ui.frame().contains("draft kept")
    });
    ui.settle(Duration::from_millis(150));
    assert_eq!(
        ui.ask(|app| app.session.latest().input_value.clone()),
        "draft kept"
    );
    // The draft stays editable: more typing lands in it.
    ui.keys("!");
    ui.until_frame("draft kept!");
    ui.resize_device(100, 22);
    ui.settle(Duration::from_millis(100));
    assert_eq!(
        ui.ask(|app| app.session.latest().input_value.clone()),
        "draft kept!"
    );
    ui.dispose();
}

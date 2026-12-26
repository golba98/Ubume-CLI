//! Port of `src/app/settings/useThemeCommit.ts`: committing a theme choice. The theme is
//! saved, becomes the committed one, and a short notice shows in the header.

use std::time::Duration;

use ubume_core::config::settings::format_theme_label;
use ubume_ui::theme::ThemeSelection;

use super::use_settings::{drawn_ui_preferences, save_preferences};
use crate::app::App;
use crate::runtime::event_loop::Cx;

/// How long the "Theme switched" notice stays visible.
const THEME_NOTICE_MS: u64 = 1800;

/// Makes a theme the chosen one, repaints the home screen and shows a notice.
///
/// The theme is saved at once as well as by the settings effect: the terminal may be closed
/// right after the choice, before another effect pass.
pub fn repaint_committed_theme(app: &mut App, cx: &mut Cx<App>, theme: &str) {
    let preferences = drawn_ui_preferences(app, Some(theme), None);
    save_preferences(app, &preferences);
    app.state
        .theme_selection
        .replace(ThemeSelection::committed(theme));
    app.state.theme_notice.set(Some(format!(
        "Theme switched to {}.",
        format_theme_label(theme)
    )));
    request_home_repaint(app);
    show_notice_for_a_while(app, cx, THEME_NOTICE_MS);
}

/// Asks for the atomic repaint of the home screen, which recolors the banner that was flushed
/// to the terminal's scrollback.
pub fn request_home_repaint(app: &mut App) {
    app.state.home_repaint_tick.update(|tick| tick + 1);
}

/// Hides the notice after `ms`, replacing the timer of an earlier notice.
pub fn show_notice_for_a_while(app: &mut App, cx: &mut Cx<App>, ms: u64) {
    cx.clear_timer_in(&mut app.state.theme_notice_timer);
    app.state.theme_notice_timer = Some(cx.set_timeout(Duration::from_millis(ms), |app, _| {
        app.state.theme_notice.set(None);
        app.state.theme_notice_timer = None;
    }));
}

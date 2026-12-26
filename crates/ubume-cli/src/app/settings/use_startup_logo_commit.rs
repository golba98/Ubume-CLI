//! Port of `src/app/settings/useStartupLogoCommit.ts`: committing a startup logo style. It
//! shares its shape with the theme commit, and both save through the same settings payload, so
//! neither can drop the other's value.

use ubume_core::config::settings::{StartupLogoStyle, format_startup_logo_style_label};

use super::use_settings::{drawn_ui_preferences, save_preferences};
use super::use_theme_commit::{request_home_repaint, show_notice_for_a_while};
use crate::app::App;
use crate::runtime::event_loop::Cx;

/// How long the "Startup logo set" notice stays visible.
const LOGO_NOTICE_MS: u64 = 1800;

/// Makes a logo style the chosen one, repaints the home screen and shows a notice.
///
/// The choice is saved at once as well as by the settings effect, so that it survives an
/// immediate exit.
pub fn commit_startup_logo_style(app: &mut App, cx: &mut Cx<App>, style: StartupLogoStyle) {
    let preferences = drawn_ui_preferences(app, None, Some(style));
    save_preferences(app, &preferences);
    app.state.startup_logo_style.set(style);
    app.state.theme_notice.set(Some(format!(
        "Startup logo set to {}.",
        format_startup_logo_style_label(style.id())
    )));
    request_home_repaint(app);
    show_notice_for_a_while(app, cx, LOGO_NOTICE_MS);
}

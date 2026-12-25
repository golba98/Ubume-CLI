//! The `/auth` overlay (`auth-panel` screen): shows the active backend, the saved sign-in
//! preference, the last Codex sign-in probe and guidance, and lets the user switch the
//! preference or probe again.
//!
//! The panel keeps no state of its own: the preference, the probe result and the busy flag
//! come from the application, which carries out the [`AuthPanelAction`]s. It switches to a
//! condensed layout in compact mode or below 16 available rows.
//!
//! Keys, while focused: `1` to `3` choose the matching preference, `R` probes again, Esc or
//! `Q` close.

use ubume_core::codex::codex_auth::{CodexAuthProbeResult, CodexAuthState, get_auth_state_label};
use ubume_core::config::settings::{AuthPreference, format_auth_preference_label};
use ubume_core::providers::types::BackendProvider;
use ubume_core::time::{Zone, format_time};
use ubume_layout::{BorderStyle, BoxNode, Dimension, Element, FlexDirection, TextNode, TextWrap};
use ubume_term::input::Key;
use ubume_text::clamp_visual;
use ubume_text::sanitize::sanitize_terminal_output;

use crate::layout::{LayoutMode, PanelLayout};
use crate::theme::{Theme, ThemeToken};

/// What the panel shows of the active backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthPanelProvider {
    /// The backend's name.
    pub label: String,
    /// How the backend signs in.
    pub auth_label: String,
    /// The backend's status line.
    pub status_message: String,
}

impl AuthPanelProvider {
    /// The three texts of `backend` the panel shows.
    pub fn from_backend(backend: &dyn BackendProvider) -> AuthPanelProvider {
        AuthPanelProvider {
            label: backend.label(),
            auth_label: backend.auth_label(),
            status_message: backend.status_message(),
        }
    }
}

/// What the auth panel is drawn from.
#[derive(Debug, Clone, Copy)]
pub struct AuthPanelProps<'a> {
    /// The active backend.
    pub provider: &'a AuthPanelProvider,
    /// The saved preference id (one of the [`AuthPreference`] ids).
    pub auth_preference: &'a str,
    /// The latest probe result; a `checked_at` of 0 means it was never probed.
    pub auth_status: &'a CodexAuthProbeResult,
    /// A probe is running.
    pub auth_status_busy: bool,
    /// The room the shell gives the panel (24 rows by 84 columns without one).
    pub panel_layout: Option<PanelLayout>,
    /// The zone the probe time is shown in.
    pub zone: Zone,
    /// Whether the panel holds keyboard focus; keys are ignored without it.
    pub focused: bool,
}

/// What the panel asks the application to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthPanelAction {
    /// Save a sign-in preference (`onSetPreference`).
    SetPreference(String),
    /// Probe the sign-in again (`onRefreshAuthStatus`).
    RefreshAuthStatus,
    /// Close the panel (`onClose`).
    Close,
}

/// `Number.parseInt(text, 10)` for the digits: the number when the text starts (after white
/// space and a sign) with a digit.
fn parse_int(text: &str) -> Option<f64> {
    let trimmed = ubume_text::js::trim_start(text);
    let (negative, rest) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let value: f64 = digits.parse().ok()?;
    Some(if negative { -value } else { value })
}

/// Handles one key, as the panel's `useInput` handler does. Nothing happens unless
/// `props.focused`.
pub fn input(input: &str, key: &Key, props: &AuthPanelProps<'_>) -> Vec<AuthPanelAction> {
    if !props.focused {
        return Vec::new();
    }
    let lower = input.to_lowercase();
    if key.escape || lower == "q" {
        return vec![AuthPanelAction::Close];
    }
    let mut actions = Vec::new();
    let count = AuthPreference::ALL.len() as f64;
    if let Some(number) = parse_int(input).filter(|number| *number >= 1.0 && *number <= count) {
        actions.push(AuthPanelAction::SetPreference(
            AuthPreference::ALL[number as usize - 1].id().to_string(),
        ));
    }
    if lower == "r" {
        actions.push(AuthPanelAction::RefreshAuthStatus);
    }
    actions
}

fn colored(text: TextNode, theme: &Theme, token: ThemeToken) -> TextNode {
    match theme.raw(token) {
        Some(color) => text.color(color),
        None => text,
    }
}

fn text(content: impl Into<String>, theme: &Theme, token: ThemeToken) -> TextNode {
    colored(TextNode::new(content), theme, token)
}

fn preference_rows(props: &AuthPanelProps<'_>, theme: &Theme) -> Vec<TextNode> {
    AuthPreference::ALL
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let chosen = item.id() == props.auth_preference;
            text(
                format!(
                    "{}. {} {}",
                    index + 1,
                    item.label(),
                    if chosen { "✓" } else { "" }
                ),
                theme,
                if chosen {
                    ThemeToken::Success
                } else {
                    ThemeToken::Text
                },
            )
        })
        .collect()
}

/// The panel as a layout element. Draw it in the panel stage.
pub fn view(props: &AuthPanelProps<'_>, theme: &Theme) -> Element {
    let layout = props.panel_layout;
    let compact = layout.is_some_and(|layout| layout.mode == LayoutMode::Compact)
        || layout.map_or(24, |layout| layout.available_rows) < 16;
    let content_width =
        (layout.map_or(80, |layout| layout.available_cols) as i64 - 4).max(1) as usize;
    let status = props.auth_status;
    let state_label = get_auth_state_label(status.state);
    let summary = if status.raw_summary.is_empty() {
        "No probe output yet"
    } else {
        status.raw_summary.as_str()
    };
    let provider = props.provider;
    let count = AuthPreference::ALL.len();

    if compact {
        let mut panel = BoxNode::new()
            .border_style(BorderStyle::Round)
            .flex_direction(FlexDirection::Column)
            .padding_x(1)
            .width(Dimension::percent(100));
        if let Some(color) = theme.raw(ThemeToken::BorderFocused) {
            panel = panel.border_color(color);
        }
        panel = panel
            .child(text("Auth and subscription guidance", theme, ThemeToken::Accent).bold(true))
            .child(
                text(
                    clamp_visual(
                        &sanitize_terminal_output(&format!(
                            "{} · {} · {state_label}",
                            provider.label, provider.auth_label
                        )),
                        content_width,
                    ),
                    theme,
                    ThemeToken::TextMuted,
                )
                .wrap(TextWrap::Truncate),
            )
            .child(
                text(
                    clamp_visual(
                        &sanitize_terminal_output(&format!("Probe: {summary}")),
                        content_width,
                    ),
                    theme,
                    ThemeToken::TextDim,
                )
                .wrap(TextWrap::Truncate),
            )
            .children(preference_rows(props, theme))
            .child(text(
                format!("1-{count} change · R refresh · Esc close"),
                theme,
                ThemeToken::TextDim,
            ));
        if props.auth_status_busy {
            panel = panel.child(text("Checking auth status...", theme, ThemeToken::Warning));
        }
        if !status.recommended_action.is_empty() {
            panel = panel.child(
                text(
                    clamp_visual(
                        &sanitize_terminal_output(&format!("Next: {}", status.recommended_action)),
                        content_width,
                    ),
                    theme,
                    ThemeToken::TextDim,
                )
                .wrap(TextWrap::Truncate),
            );
        }
        return panel.into();
    }

    let state_token = match status.state {
        CodexAuthState::Authenticated => ThemeToken::Success,
        CodexAuthState::Unauthenticated => ThemeToken::Error,
        _ => ThemeToken::Warning,
    };
    let checked_at = if status.checked_at > 0.0 {
        format_time(status.checked_at, props.zone)
    } else {
        "not checked yet".to_string()
    };
    let mut panel = BoxNode::new()
        .border_style(BorderStyle::Round)
        .flex_direction(FlexDirection::Column)
        .padding_x(2)
        .padding_y(1)
        .margin_top(1)
        .width(Dimension::percent(100));
    if let Some(color) = theme.raw(ThemeToken::BorderFocused) {
        panel = panel.border_color(color);
    }
    panel = panel
        .child(text("Auth and subscription guidance", theme, ThemeToken::Accent).bold(true))
        .child(text(
            format!(
                "Current backend: {}",
                sanitize_terminal_output(&provider.label)
            ),
            theme,
            ThemeToken::TextMuted,
        ))
        .child(text(
            format!(
                "Current preference: {}",
                format_auth_preference_label(props.auth_preference)
            ),
            theme,
            ThemeToken::TextMuted,
        ))
        .child(text(
            format!(
                "Backend auth: {}",
                sanitize_terminal_output(&provider.auth_label)
            ),
            theme,
            ThemeToken::Info,
        ))
        .child(text(
            format!("Runtime auth state: {state_label}"),
            theme,
            state_token,
        ))
        .child(text(
            format!("Last checked: {checked_at}"),
            theme,
            ThemeToken::TextDim,
        ))
        .child(text(
            format!("Probe summary: {}", sanitize_terminal_output(summary)),
            theme,
            ThemeToken::TextDim,
        ))
        .child(text(
            "This UI securely bridges to the Ubume neural network. It does not collect or store your ChatGPT credentials.",
            theme,
            ThemeToken::Text,
        ))
        .child(text(
            sanitize_terminal_output(&provider.status_message),
            theme,
            ThemeToken::Text,
        ))
        .child(
            BoxNode::new()
                .flex_direction(FlexDirection::Column)
                .margin_top(1)
                .child(text("Commands:", theme, ThemeToken::Info))
                .child(text(" /login guided ChatGPT sign-in steps", theme, ThemeToken::Text))
                .child(text(" /logout guided sign-out steps", theme, ThemeToken::Text))
                .child(text(
                    " /auth status refresh Ubume authentication",
                    theme,
                    ThemeToken::Text,
                )),
        )
        .child(
            BoxNode::new()
                .flex_direction(FlexDirection::Column)
                .margin_top(1)
                .children(preference_rows(props, theme)),
        )
        .child(BoxNode::new().margin_top(1).child(text(
            format!(
                "Press 1-{count} to change preference, R to refresh status, Esc to close."
            ),
            theme,
            ThemeToken::TextDim,
        )));
    if props.auth_status_busy {
        panel = panel.child(BoxNode::new().margin_top(1).child(text(
            "Checking auth status...",
            theme,
            ThemeToken::Warning,
        )));
    }
    if !status.recommended_action.is_empty() {
        panel = panel.child(BoxNode::new().margin_top(1).child(text(
            format!(
                "Next step: {}",
                sanitize_terminal_output(&status.recommended_action)
            ),
            theme,
            ThemeToken::TextDim,
        )));
    }
    panel.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_int_reads_the_leading_digits_as_the_reference_does() {
        assert_eq!(parse_int("2"), Some(2.0));
        assert_eq!(parse_int("  3x"), Some(3.0));
        assert_eq!(parse_int("+1"), Some(1.0));
        assert_eq!(parse_int("-1"), Some(-1.0));
        assert_eq!(parse_int("2.9"), Some(2.0));
        assert_eq!(parse_int("x2"), None);
        assert_eq!(parse_int(""), None);
        assert_eq!(parse_int("٣"), None);
    }

    #[test]
    fn keys_choose_a_preference_refresh_or_close() {
        let status = CodexAuthProbeResult {
            state: CodexAuthState::Unknown,
            checked_at: 0.0,
            raw_summary: String::new(),
            recommended_action: String::new(),
        };
        let provider = AuthPanelProvider {
            label: "OpenAI".into(),
            auth_label: "ChatGPT".into(),
            status_message: String::new(),
        };
        let props = AuthPanelProps {
            provider: &provider,
            auth_preference: "api-key-first",
            auth_status: &status,
            auth_status_busy: false,
            panel_layout: None,
            zone: Zone::UTC,
            focused: true,
        };
        let key = Key::default();
        assert_eq!(
            input("2", &key, &props),
            [AuthPanelAction::SetPreference("api-key-first".into())]
        );
        assert_eq!(input("4", &key, &props), []);
        assert_eq!(
            input("R", &key, &props),
            [AuthPanelAction::RefreshAuthStatus]
        );
        assert_eq!(input("Q", &key, &props), [AuthPanelAction::Close]);
        let unfocused = AuthPanelProps {
            focused: false,
            ..props
        };
        assert_eq!(input("1", &key, &unfocused), []);
    }
}

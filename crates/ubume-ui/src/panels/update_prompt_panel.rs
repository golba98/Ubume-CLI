//! The update overlay (`update-prompt` screen): offers "Update now" or "Later", runs the
//! global package-manager update while showing its output as it arrives, then offers a
//! restart or shows the failure.
//!
//! States: `Available` → `Installing` → `Success` | `Failed`. Entering `Installing` asks the
//! application to start the update command ([`UpdatePromptAction::StartUpdate`], carried out
//! with [`ubume_core::version::package_manager::run_update_command`]); leaving it before the
//! command settles (Esc, unmount) asks it to cancel the command, and output or a result from
//! an attempt that was left is ignored.
//!
//! Keys: available — Left/`h`, Right/`l` choose (a horizontal arrow seen in the raw chunk
//! counts too), Enter confirms, Esc skips; installing — Esc cancels back to `Available`;
//! success — Enter restarts, Esc skips; failed — Enter or Esc closes.

use ubume_core::process::command_runner::{CommandResult, CommandStatus};
use ubume_core::version::package_manager::{
    GlobalPackageManager, format_permission_guidance, get_update_command, is_permission_error,
};
use ubume_core::version::update_check::{UBUME_NPM_PACKAGE, format_version_label};
use ubume_layout::{BorderStyle, BoxNode, Dimension, Element, FlexDirection, TextNode};
use ubume_term::input::Key;
use ubume_term::input::raw_arrow_keys::{HorizontalArrowDirection, get_horizontal_arrow_direction};
use ubume_text::sanitize::sanitize_terminal_output;

use crate::theme::{Theme, ThemeToken};

const MENU_ITEMS: [&str; 2] = ["Update now", "Later"];

/// Where the update prompt is in its flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpdateUiState {
    /// Offering the update.
    #[default]
    Available,
    /// The update command is running.
    Installing,
    /// The update installed; offering a restart.
    Success,
    /// The update failed; showing why.
    Failed,
}

/// What the update prompt is drawn from.
#[derive(Debug, Clone, Copy)]
pub struct UpdatePromptPanelProps<'a> {
    /// The running version.
    pub current_version: &'a str,
    /// The version on offer.
    pub latest_version: &'a str,
    /// The package manager that installed Ubume.
    pub package_manager: GlobalPackageManager,
    /// Whether the prompt holds keyboard focus; keys are ignored without it.
    pub focused: bool,
}

/// What the prompt asks the application to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdatePromptAction {
    /// Close the prompt without updating (`onSkip`).
    Skip,
    /// Restart Ubume on the new version (`onRestart`).
    Restart,
    /// Give the prompt keyboard focus again (Ink drops focus on a bare Escape; cancelling an
    /// install keeps the prompt open).
    Focus,
    /// Start the update command for attempt `attempt`, and report its output with
    /// [`UpdatePromptPanelState::on_output`] and its result with
    /// [`UpdatePromptPanelState::on_finished`], both tagged with the attempt.
    StartUpdate {
        attempt: u64,
        package_manager: GlobalPackageManager,
    },
    /// Cancel the command of attempt `attempt`; it has not settled.
    CancelUpdate { attempt: u64 },
}

/// The prompt's own state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdatePromptPanelState {
    /// Where the flow is.
    pub update_state: UpdateUiState,
    /// The highlighted menu item: 0 for "Update now", 1 for "Later".
    pub selected_index: usize,
    /// Output lines of the current attempt.
    pub output_lines: Vec<String>,
    /// Why the update failed.
    pub error_message: Option<String>,
    /// The last horizontal arrow seen in a raw chunk, used once by the next key.
    raw_arrow: Option<HorizontalArrowDirection>,
    /// The state and package manager the running effect was set up for.
    effect: Option<(UpdateUiState, GlobalPackageManager)>,
    /// The number of attempts started.
    attempts: u64,
    /// The attempt whose output is still taken, and whether its command has settled.
    live_attempt: Option<(u64, bool)>,
}

impl UpdatePromptPanelState {
    /// The label of the highlighted menu item.
    pub fn selected_item(&self) -> &'static str {
        MENU_ITEMS[self.selected_index]
    }

    /// Records the horizontal arrow in a raw stdin chunk (or that there was none). Call with
    /// every raw chunk before its keys are handled.
    pub fn on_raw_chunk(&mut self, chunk: &str) {
        self.raw_arrow = get_horizontal_arrow_direction(chunk);
    }

    /// Handles one key, as the prompt's `useInput` handler does. Nothing happens unless
    /// `props.focused`.
    ///
    /// `rendered` is the state as last drawn. Every key of one stdin chunk is handled before
    /// the next draw, so the flow state and the highlighted item a key acts on are the drawn
    /// ones; arrow moves accumulate in `self`.
    pub fn input(
        &mut self,
        rendered: &UpdatePromptPanelState,
        input: &str,
        key: &Key,
        props: &UpdatePromptPanelProps<'_>,
    ) -> Vec<UpdatePromptAction> {
        if !props.focused {
            return Vec::new();
        }
        if key.escape {
            if rendered.update_state == UpdateUiState::Installing {
                self.output_lines.clear();
                self.error_message = None;
                self.update_state = UpdateUiState::Available;
                // Ink clears the focus on a bare Escape before the handlers run; cancelling
                // keeps the prompt open, so it takes the focus back.
                return vec![UpdatePromptAction::Focus];
            }
            return vec![UpdatePromptAction::Skip];
        }
        match rendered.update_state {
            UpdateUiState::Available => {
                let raw_arrow = self.raw_arrow.take();
                if key.left_arrow
                    || raw_arrow == Some(HorizontalArrowDirection::Left)
                    || input == "h"
                {
                    self.selected_index = self.selected_index.saturating_sub(1);
                    return Vec::new();
                }
                if key.right_arrow
                    || raw_arrow == Some(HorizontalArrowDirection::Right)
                    || input == "l"
                {
                    self.selected_index = (self.selected_index + 1).min(MENU_ITEMS.len() - 1);
                    return Vec::new();
                }
                if key.return_key {
                    if rendered.selected_index == 0 {
                        self.output_lines.clear();
                        self.error_message = None;
                        self.update_state = UpdateUiState::Installing;
                        return Vec::new();
                    }
                    return vec![UpdatePromptAction::Skip];
                }
                Vec::new()
            }
            UpdateUiState::Success if key.return_key => vec![UpdatePromptAction::Restart],
            UpdateUiState::Failed if key.return_key => vec![UpdatePromptAction::Skip],
            _ => Vec::new(),
        }
    }

    /// Runs the install effect. Call after every draw (and once on mount): when the flow has
    /// entered `Installing` it starts a new attempt, and when it has left an attempt whose
    /// command has not settled it cancels that command. A change of package manager while
    /// installing restarts the attempt.
    pub fn sync_effects(&mut self, props: &UpdatePromptPanelProps<'_>) -> Vec<UpdatePromptAction> {
        let wanted = (self.update_state, props.package_manager);
        if self.effect == Some(wanted) {
            return Vec::new();
        }
        let mut actions = self.cleanup();
        self.effect = Some(wanted);
        if self.update_state == UpdateUiState::Installing {
            self.attempts += 1;
            self.live_attempt = Some((self.attempts, false));
            actions.push(UpdatePromptAction::StartUpdate {
                attempt: self.attempts,
                package_manager: props.package_manager,
            });
        }
        actions
    }

    /// Ends the running effect. Call when the prompt is unmounted: a command that has not
    /// settled is cancelled.
    pub fn unmount(&mut self) -> Vec<UpdatePromptAction> {
        let actions = self.cleanup();
        self.effect = None;
        actions
    }

    fn cleanup(&mut self) -> Vec<UpdatePromptAction> {
        match self.live_attempt.take() {
            Some((attempt, false)) => vec![UpdatePromptAction::CancelUpdate { attempt }],
            _ => Vec::new(),
        }
    }

    fn is_live(&self, attempt: u64) -> bool {
        matches!(self.live_attempt, Some((live, _)) if live == attempt)
    }

    /// Takes a chunk of the update command's standard output or standard error. Its
    /// non-empty lines are appended; output from an attempt that was left is ignored.
    pub fn on_output(&mut self, attempt: u64, text: &str) {
        if !self.is_live(attempt) {
            return;
        }
        self.output_lines.extend(
            text.split('\n')
                .map(|line| line.strip_suffix('\r').unwrap_or(line))
                .filter(|line| !line.is_empty())
                .map(str::to_string),
        );
    }

    /// Takes the update command's result: success, or failure with permission guidance (for
    /// a permission error) or the runner's message. A result from an attempt that was left
    /// is ignored.
    pub fn on_finished(
        &mut self,
        attempt: u64,
        result: &CommandResult,
        package_manager: GlobalPackageManager,
    ) {
        if !self.is_live(attempt) {
            return;
        }
        self.live_attempt = Some((attempt, true));
        if result.status == CommandStatus::Completed && result.exit_code == Some(0) {
            self.update_state = UpdateUiState::Success;
            return;
        }
        self.error_message = Some(if is_permission_error(result) {
            format_permission_guidance(package_manager)
        } else {
            result.user_message.clone()
        });
        self.update_state = UpdateUiState::Failed;
    }
}

fn text(content: impl Into<String>, color: Option<&str>) -> TextNode {
    let node = TextNode::new(content);
    match color {
        Some(color) => node.color(color),
        None => node,
    }
}

/// The prompt as a layout element. Draw it in the panel stage, which is as wide as the
/// content area.
pub fn view(
    props: &UpdatePromptPanelProps<'_>,
    state: &UpdatePromptPanelState,
    theme: &Theme,
) -> Element {
    let color = |token| theme.raw(token);
    let footer_text = match state.update_state {
        UpdateUiState::Available => "←/→ to choose · Enter to confirm · Esc to close",
        UpdateUiState::Success => "Enter to restart · Esc to stay in Ubume",
        UpdateUiState::Installing => "Esc to cancel",
        UpdateUiState::Failed => "Esc to close",
    };
    let border = if state.update_state == UpdateUiState::Available {
        color(ThemeToken::BorderFocused)
    } else {
        color(ThemeToken::Border)
    };
    let mut card = BoxNode::new().border_style(BorderStyle::Round);
    if let Some(border) = border {
        card = card.border_color(border);
    }
    let mut card = card
        .padding_x(2)
        .padding_y(1)
        .width(Dimension::percent(100))
        .flex_direction(FlexDirection::Column);
    let muted = color(ThemeToken::TextMuted);
    match state.update_state {
        UpdateUiState::Available => {
            let menu = BoxNode::new()
                .margin_top(1)
                .children(MENU_ITEMS.iter().enumerate().map(|(index, label)| {
                    let selected = index == state.selected_index;
                    text(
                        format!(
                            "{}[ {label} ]{}",
                            if selected { "❯ " } else { "  " },
                            if index == 0 { "  " } else { "" }
                        ),
                        if selected {
                            color(ThemeToken::Text)
                        } else {
                            muted
                        },
                    )
                    .bold(selected)
                }));
            card = card
                .child(
                    text(
                        sanitize_terminal_output(&format!(
                            "Update available: Ubume {}",
                            props.latest_version
                        )),
                        color(ThemeToken::Accent),
                    )
                    .bold(true),
                )
                .child(BoxNode::new().margin_top(1).child(text(
                    sanitize_terminal_output(&format!(
                        "Current version: {}",
                        props.current_version
                    )),
                    color(ThemeToken::Text),
                )))
                .child(text(format!("Package: {UBUME_NPM_PACKAGE}"), muted))
                .child(text(
                    format!(
                        "Run: {}",
                        get_update_command(props.package_manager).display_command
                    ),
                    muted,
                ))
                .child(menu);
        }
        UpdateUiState::Installing => {
            card = card
                .child(text(
                    sanitize_terminal_output(&format!(
                        "Installing Ubume {}...",
                        props.latest_version
                    )),
                    color(ThemeToken::Text),
                ))
                .children(
                    state
                        .output_lines
                        .iter()
                        .map(|line| text(sanitize_terminal_output(line), muted)),
                );
        }
        UpdateUiState::Success => {
            card = card
                .child(text(
                    sanitize_terminal_output(&format!(
                        "Ubume {} installed successfully.",
                        format_version_label(props.latest_version)
                    )),
                    color(ThemeToken::Success),
                ))
                .child(text("Restart Ubume to use the new version.", muted))
                .child(
                    BoxNode::new()
                        .margin_top(1)
                        .child(text("❯ [ Restart now ]", color(ThemeToken::Text)).bold(true)),
                );
        }
        UpdateUiState::Failed => {
            card = card.child(text("Update failed.", color(ThemeToken::Error)));
            if let Some(message) = &state.error_message {
                card = card.child(text(sanitize_terminal_output(message), muted));
            }
            let tail = state.output_lines.len().saturating_sub(5);
            card = card.children(
                state.output_lines[tail..]
                    .iter()
                    .map(|line| text(sanitize_terminal_output(line), color(ThemeToken::TextDim))),
            );
        }
    }
    card = card.child(
        BoxNode::new()
            .margin_top(1)
            .child(text(footer_text, color(ThemeToken::TextDim))),
    );
    BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .width(Dimension::percent(100))
        .margin_top(1)
        .child(card)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props() -> UpdatePromptPanelProps<'static> {
        UpdatePromptPanelProps {
            current_version: "1.0.4",
            latest_version: "1.0.5",
            package_manager: GlobalPackageManager::Npm,
            focused: true,
        }
    }

    #[test]
    fn output_lines_split_on_line_feeds_and_drop_blanks() {
        let mut state = UpdatePromptPanelState {
            update_state: UpdateUiState::Installing,
            ..UpdatePromptPanelState::default()
        };
        let actions = state.sync_effects(&props());
        assert_eq!(
            actions,
            vec![UpdatePromptAction::StartUpdate {
                attempt: 1,
                package_manager: GlobalPackageManager::Npm
            }]
        );
        state.on_output(1, "a\r\n\nb\rc\n");
        assert_eq!(state.output_lines, vec!["a", "b\rc"]);
        state.on_output(2, "ignored");
        assert_eq!(state.output_lines.len(), 2);
    }

    #[test]
    fn leaving_an_unsettled_attempt_cancels_it_and_ignores_its_result() {
        let mut state = UpdatePromptPanelState {
            update_state: UpdateUiState::Installing,
            ..UpdatePromptPanelState::default()
        };
        state.sync_effects(&props());
        state.update_state = UpdateUiState::Available;
        assert_eq!(
            state.sync_effects(&props()),
            vec![UpdatePromptAction::CancelUpdate { attempt: 1 }]
        );
        state.on_finished(1, &CommandResult::completed(), GlobalPackageManager::Npm);
        assert_eq!(state.update_state, UpdateUiState::Available);
    }

    #[test]
    fn a_settled_attempt_is_not_cancelled() {
        let mut state = UpdatePromptPanelState {
            update_state: UpdateUiState::Installing,
            ..UpdatePromptPanelState::default()
        };
        state.sync_effects(&props());
        state.on_finished(1, &CommandResult::completed(), GlobalPackageManager::Npm);
        assert_eq!(state.update_state, UpdateUiState::Success);
        assert_eq!(state.sync_effects(&props()), vec![]);
        assert_eq!(state.unmount(), vec![]);
    }
}

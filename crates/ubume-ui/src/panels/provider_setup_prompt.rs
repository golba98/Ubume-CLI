//! The overlay shown when a provider's command-line tool cannot be found
//! (`provider-setup` screen): explains the situation and offers to install the tool and
//! sign in (when an install command is known) or to retry the launch after a manual install,
//! plus Cancel, on a [`super::selection_panel`] menu.
//!
//! The prompt keeps no state beyond the selection panel's. Both the install and the retry
//! choices report [`ProviderSetupEvent::Install`]; the application decides what that means.
//! The colours here are literal (`yellow`, `gray`), not theme tokens.

use ubume_layout::{BoxNode, Dimension, Element, FlexDirection, TextNode};

use super::selection_panel::{
    SelectionItem, SelectionPanelAction, SelectionPanelProps, SelectionPanelState, view,
};
use crate::input::focus::FocusTargetId;
use crate::layout::PanelLayout;
use crate::theme::Theme;

/// What the prompt asks the application to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderSetupEvent {
    /// Install and sign in, or retry the launch (`onInstall`).
    Install,
    /// Close the prompt (`onCancel`).
    Cancel,
}

/// What the provider setup prompt is drawn from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSetupPrompt {
    /// The provider's name.
    pub provider_label: String,
    /// The executable that was not found.
    pub executable: String,
    /// The install command, or `None` when Ubume cannot install this provider (manual
    /// install, then retry); an empty command counts as none.
    pub install_command: Option<String>,
    /// The sign-in or setup command shown when an install command exists.
    pub setup_command: String,
    /// The menu heading.
    pub title: String,
    /// The menu's choices.
    pub items: Vec<SelectionItem>,
}

impl ProviderSetupPrompt {
    /// The prompt for `provider_label`, whose `executable` was not found.
    pub fn new(
        provider_label: &str,
        executable: &str,
        install_command: Option<&str>,
        setup_command: &str,
    ) -> ProviderSetupPrompt {
        let install_command = install_command
            .filter(|command| !command.is_empty())
            .map(str::to_string);
        let items = if install_command.is_some() {
            vec![
                SelectionItem::new(format!("Install {provider_label} and sign in"), "install"),
                SelectionItem::new("Cancel", "cancel"),
            ]
        } else {
            vec![
                SelectionItem::new("I installed it — retry launch", "retry"),
                SelectionItem::new("Cancel", "cancel"),
            ]
        };
        ProviderSetupPrompt {
            provider_label: provider_label.to_string(),
            executable: executable.to_string(),
            install_command,
            setup_command: setup_command.to_string(),
            title: format!("Set up {provider_label}"),
            items,
        }
    }

    /// The focus target the prompt registers.
    pub fn focus_id(&self) -> FocusTargetId {
        FocusTargetId::ProviderSetup
    }

    /// The selection panel's state when the prompt mounts.
    pub fn state(&self) -> SelectionPanelState {
        SelectionPanelState::new(&self.items, None)
    }

    /// The selection panel's props, for keys and drawing. The menu offers no replay.
    pub fn props(&self, focused: bool) -> SelectionPanelProps<'_> {
        SelectionPanelProps {
            title: &self.title,
            subtitle: "Enter starts installation and setup · Esc cancels",
            items: &self.items,
            replay: false,
            focused,
        }
    }

    /// What a selection panel action means here; highlight reports are ignored.
    pub fn event(&self, action: SelectionPanelAction) -> Option<ProviderSetupEvent> {
        match action {
            SelectionPanelAction::Select(value) if value == "install" || value == "retry" => {
                Some(ProviderSetupEvent::Install)
            }
            SelectionPanelAction::Select(_) | SelectionPanelAction::Cancel => {
                Some(ProviderSetupEvent::Cancel)
            }
            SelectionPanelAction::Highlight(_) | SelectionPanelAction::Replay => None,
        }
    }

    /// The prompt as a layout element. Draw it in the panel stage.
    pub fn view(
        &self,
        state: &SelectionPanelState,
        theme: &Theme,
        panel_layout: Option<&PanelLayout>,
        focused: bool,
    ) -> Element {
        let label = &self.provider_label;
        let mut notice = BoxNode::new()
            .flex_direction(FlexDirection::Column)
            .padding_x(1)
            .margin_bottom(1)
            .child(
                TextNode::new(format!("{label} is not ready"))
                    .color("yellow")
                    .bold(true),
            )
            .child(
                TextNode::new(format!(
                    "Ubume could not find `{}` on this computer.",
                    self.executable
                ))
                .color("gray"),
            )
            .child(
                TextNode::new(if self.install_command.is_some() {
                    format!("Install it and open {label}'s sign-in/setup flow?")
                } else {
                    format!("Install {label} manually, then retry the launch?")
                })
                .color("gray"),
            )
            .child(
                TextNode::new(
                    "Credentials stay in the provider’s own CLI and are not stored by Ubume.",
                )
                .color("gray"),
            );
        if self.install_command.is_some() {
            notice = notice.child(
                TextNode::new(format!("Setup command: {}", self.setup_command)).color("gray"),
            );
        }
        BoxNode::new()
            .flex_direction(FlexDirection::Column)
            .width(Dimension::percent(100))
            .child(notice)
            .child(view(&self.props(focused), state, theme, panel_layout))
            .into()
    }
}

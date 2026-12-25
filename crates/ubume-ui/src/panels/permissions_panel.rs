//! The `/permissions` overlay (`permissions-panel` screen): a [`super::selection_panel`] menu
//! showing the effective approval policy, sandbox mode and network access next to the
//! configured values, plus the writable-root actions.
//!
//! The panel keeps no state of its own beyond the selection panel's: it only maps a choice to
//! a [`PermissionsPanelAction`] for the application, which opens a sub-picker or the
//! writable-root entry screen, prints the writable-root summary, or clears the roots. When the
//! provider enforces its own permissions (`provider_managed`) the menu collapses to a single
//! "Back to chat" item and every choice closes the panel.

use ubume_core::config::runtime_config::format_network_access_flag_label;
use ubume_core::config::runtime_types::{ResolvedRuntimeConfig, RuntimeConfig};
use ubume_layout::Element;

use super::selection_panel::{
    SelectionItem, SelectionPanelAction, SelectionPanelProps, SelectionPanelState, view,
};
use crate::input::focus::FocusTargetId;
use crate::layout::PanelLayout;
use crate::theme::Theme;

ubume_core::string_enum! {
    /// The menu choices reported to the application.
    pub enum PermissionsPanelAction {
        ApprovalPolicy = "approval-policy",
        Sandbox = "sandbox",
        Network = "network",
        WritableRootsSummary = "writable-roots-summary",
        WritableRootsAdd = "writable-roots-add",
        WritableRootsRemove = "writable-roots-remove",
        WritableRootsClear = "writable-roots-clear",
    }
}

/// What the panel asks the application to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionsPanelEvent {
    /// A menu item was chosen (`onSelect`).
    Select(PermissionsPanelAction),
    /// Close the panel (`onCancel`).
    Cancel,
}

/// The panel's menu, built from the configured and the effective permissions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionsPanel {
    /// The heading.
    pub title: &'static str,
    /// Appended to the heading on wide panels.
    pub subtitle: &'static str,
    /// The choices.
    pub items: Vec<SelectionItem>,
    /// The provider enforces its own permissions: the menu is only "Back to chat".
    pub provider_managed: bool,
}

/// How many writable roots are configured, in words.
fn format_roots_summary(count: usize) -> String {
    if count == 1 {
        "1 configured".to_string()
    } else {
        format!("{count} configured")
    }
}

impl PermissionsPanel {
    /// The menu for the configured `runtime` and the effective `resolved` settings.
    pub fn new(
        runtime: &RuntimeConfig,
        resolved: &ResolvedRuntimeConfig,
        provider_managed: bool,
    ) -> PermissionsPanel {
        let policy = &runtime.policy;
        let effective = &resolved.policy;
        let items = if provider_managed {
            vec![SelectionItem::new("Back to chat", "cancel")]
        } else {
            let entry = |action: PermissionsPanelAction, label: String| {
                SelectionItem::new(label, action.id())
            };
            vec![
                entry(
                    PermissionsPanelAction::ApprovalPolicy,
                    format!(
                        "Approval policy  {} (configured: {})",
                        effective.approval_policy.label(),
                        policy.approval_policy.label()
                    ),
                ),
                entry(
                    PermissionsPanelAction::Sandbox,
                    format!(
                        "Sandbox mode  {} (configured: {})",
                        effective.sandbox_mode.label(),
                        policy.sandbox_mode.label()
                    ),
                ),
                entry(
                    PermissionsPanelAction::Network,
                    format!(
                        "Network access  {} (configured: {})",
                        format_network_access_flag_label(effective.network_access),
                        policy.network_access.label()
                    ),
                ),
                entry(
                    PermissionsPanelAction::WritableRootsSummary,
                    format!(
                        "Writable roots  {}",
                        format_roots_summary(policy.writable_roots.len())
                    ),
                ),
                entry(
                    PermissionsPanelAction::WritableRootsAdd,
                    "Add writable root".to_string(),
                ),
                entry(
                    PermissionsPanelAction::WritableRootsRemove,
                    "Remove writable root".to_string(),
                ),
                entry(
                    PermissionsPanelAction::WritableRootsClear,
                    "Clear writable roots".to_string(),
                ),
            ]
        };
        PermissionsPanel {
            title: "Permissions",
            subtitle: if provider_managed {
                "Google permissions are managed by Antigravity CLI. Ubume's Codex policy settings are not forwarded."
            } else {
                "Ubume policy guards. Recommended for local coding: On request + Workspace write."
            },
            items,
            provider_managed,
        }
    }

    /// The focus target the panel registers.
    pub fn focus_id(&self) -> FocusTargetId {
        FocusTargetId::PermissionsPanel
    }

    /// The selection panel's state when the panel mounts.
    pub fn state(&self) -> SelectionPanelState {
        SelectionPanelState::new(&self.items, None)
    }

    /// The selection panel's props. The menu offers no replay.
    pub fn props(&self, focused: bool) -> SelectionPanelProps<'_> {
        SelectionPanelProps {
            title: self.title,
            subtitle: self.subtitle,
            items: &self.items,
            replay: false,
            focused,
        }
    }

    /// What a selection panel action means here; highlight reports are ignored.
    pub fn event(&self, action: SelectionPanelAction) -> Option<PermissionsPanelEvent> {
        match action {
            SelectionPanelAction::Select(value) => {
                if self.provider_managed {
                    Some(PermissionsPanelEvent::Cancel)
                } else {
                    PermissionsPanelAction::from_id(&value).map(PermissionsPanelEvent::Select)
                }
            }
            SelectionPanelAction::Cancel => Some(PermissionsPanelEvent::Cancel),
            SelectionPanelAction::Highlight(_) | SelectionPanelAction::Replay => None,
        }
    }

    /// The panel as a layout element. Draw it in the panel stage.
    pub fn view(
        &self,
        state: &SelectionPanelState,
        theme: &Theme,
        panel_layout: Option<&PanelLayout>,
        focused: bool,
    ) -> Element {
        view(&self.props(focused), state, theme, panel_layout)
    }
}

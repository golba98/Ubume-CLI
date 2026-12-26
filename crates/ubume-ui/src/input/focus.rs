//! Focus ids for every focusable surface and the screen-to-focus-target mapping.
//!
//! Every focusable panel claims one of these ids, and focus routing gives keyboard input to
//! [`get_focus_target_for_screen`] of the active screen. Keeping the ids in one place means a
//! panel and the router cannot drift apart.

use ubume_core::session::types::Screen;

ubume_core::string_enum! {
    /// Every registered focus id.
    pub enum FocusTargetId {
        Composer = "composer",
        Workbench = "workbench-panel",
        ResumePicker = "resume-picker",
        ExternalSessionViewer = "external-session-viewer",
        ResumeWorkspace = "resume-workspace",
        PlanReviewPanel = "plan-review-panel",
        ProviderPicker = "provider-picker",
        ProviderSetup = "provider-setup",
        ModelPicker = "model-picker",
        ModePicker = "mode-picker",
        ReasoningPicker = "reasoning-picker",
        ThemePicker = "theme-picker",
        PreferencesPanel = "preferences-panel",
        StartupLogoPicker = "startup-logo-picker",
        StartupAnimationPicker = "startup-animation-picker",
        StartupHeaderPicker = "startup-header-picker",
        StartupRenderingPicker = "startup-rendering-picker",
        SettingsPanel = "settings-panel",
        AuthPanel = "auth-panel",
        PermissionsPanel = "permissions-panel",
        PermissionsApprovalPicker = "permissions-approval-picker",
        PermissionsSandboxPicker = "permissions-sandbox-picker",
        PermissionsNetworkPicker = "permissions-network-picker",
        PermissionsAddWritableRoot = "permissions-add-writable-root",
        PermissionsRemoveWritableRoot = "permissions-remove-writable-root",
        ImportConfirmationPanel = "import-confirmation",
        ToolApprovalPanel = "tool-approval",
        UpdatePrompt = "update-prompt",
        UsagePanel = "usage-panel",
    }
}

/// The focus id that owns keyboard input on `screen`.
///
/// The saved and external session viewers share one panel and therefore one id. The main
/// screen falls back to the composer, so focus is never left on a panel that is not shown.
pub fn get_focus_target_for_screen(screen: Screen) -> FocusTargetId {
    match screen {
        Screen::WorkbenchPanel => FocusTargetId::Workbench,
        Screen::ResumePicker => FocusTargetId::ResumePicker,
        Screen::SavedSessionViewer | Screen::ExternalSessionViewer => {
            FocusTargetId::ExternalSessionViewer
        }
        Screen::ResumeWorkspace => FocusTargetId::ResumeWorkspace,
        Screen::ProviderPicker => FocusTargetId::ProviderPicker,
        Screen::ProviderSetup => FocusTargetId::ProviderSetup,
        Screen::ModelPicker => FocusTargetId::ModelPicker,
        Screen::ModePicker => FocusTargetId::ModePicker,
        Screen::ReasoningPicker => FocusTargetId::ReasoningPicker,
        Screen::ThemePicker => FocusTargetId::ThemePicker,
        Screen::Preferences => FocusTargetId::PreferencesPanel,
        Screen::StartupLogoPicker => FocusTargetId::StartupLogoPicker,
        Screen::StartupHeaderPicker => FocusTargetId::StartupHeaderPicker,
        Screen::StartupRenderingPicker => FocusTargetId::StartupRenderingPicker,
        Screen::StartupAnimationPicker => FocusTargetId::StartupAnimationPicker,
        Screen::SettingsPanel => FocusTargetId::SettingsPanel,
        Screen::AuthPanel => FocusTargetId::AuthPanel,
        Screen::PermissionsPanel => FocusTargetId::PermissionsPanel,
        Screen::PermissionsApprovalPicker => FocusTargetId::PermissionsApprovalPicker,
        Screen::PermissionsSandboxPicker => FocusTargetId::PermissionsSandboxPicker,
        Screen::PermissionsNetworkPicker => FocusTargetId::PermissionsNetworkPicker,
        Screen::PermissionsAddWritableRoot => FocusTargetId::PermissionsAddWritableRoot,
        Screen::PermissionsRemoveWritableRoot => FocusTargetId::PermissionsRemoveWritableRoot,
        Screen::ImportConfirmation => FocusTargetId::ImportConfirmationPanel,
        Screen::ToolApproval => FocusTargetId::ToolApprovalPanel,
        Screen::UpdatePrompt => FocusTargetId::UpdatePrompt,
        Screen::UsagePanel => FocusTargetId::UsagePanel,
        Screen::Main => FocusTargetId::Composer,
    }
}

/// [`get_focus_target_for_screen`] for a screen named by its id; an unknown name falls back
/// to the composer, as the reference's `default` branch does.
pub fn get_focus_target_for_screen_id(screen: &str) -> FocusTargetId {
    Screen::from_id(screen).map_or(FocusTargetId::Composer, get_focus_target_for_screen)
}

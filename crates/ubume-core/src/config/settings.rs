//! Application identity, defaults, and the fixed choices behind every setting.

use serde::{Deserialize, Serialize};
use ubume_json::Value;
use ubume_text::js;

pub const APP_NAME: &str = "Ubume";
/// The version shown in the header and sent to providers.
///
/// Development builds, which only run in a test sandbox, say the version of the TypeScript app
/// whose recorded screens and files the tests replay.
pub const APP_VERSION: &str = if cfg!(debug_assertions) {
    "0.1.18"
} else {
    env!("CARGO_PKG_VERSION")
};
pub const DEFAULT_BACKEND: &str = "codex-subprocess";
pub const DEFAULT_MODEL: &str = "gpt-5.4";
/// No level: nothing is sent, so the provider's own default applies, or what the user set in
/// that provider's tool.
pub const DEFAULT_REASONING_LEVEL: &str = "";
pub const DEFAULT_LAYOUT_STYLE: &str = "gemini-shell";
pub const DEFAULT_THEME: &str = "dark";
pub const DEFAULT_SHOW_BUSY_LOADER: bool = true;
pub const DEFAULT_STARTUP_ANIMATION: bool = true;
pub const MAX_CHAT_LINES: usize = 2000;

/// A backend the app can run prompts through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backend {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
}

pub const AVAILABLE_BACKENDS: [Backend; 1] = [Backend {
    id: "codex-subprocess",
    label: "Ubume Core",
    description: "Direct connection to the Ubume neural network.",
}];

/// The model list used when model discovery is unavailable.
pub const LEGACY_FALLBACK_MODELS: [&str; 5] = [
    "gpt-5.5",
    "gpt-5.4",
    "gpt-5.4-mini",
    "gpt-5.3-codex",
    "gpt-5.2",
];

const REASONING_LEVELS: [(&str, &str); 8] = [
    (DEFAULT_REASONING_LEVEL, "Default"),
    ("none", "None"),
    ("minimal", "Minimal"),
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "XHigh"),
    ("max", "Max"),
];

crate::string_enum! {
    /// How much a provider may do without asking.
    pub enum Mode {
        Suggest = "suggest" => "Read-only",
        AutoEdit = "auto-edit" => "Auto",
        FullAuto = "full-auto" => "Full Access",
    }
}

impl Mode {
    pub const DEFAULT: Mode = Mode::FullAuto;
}

/// The label for a mode id; an unknown id is shown in capitals.
pub fn format_mode_label(mode: &str) -> String {
    Mode::from_id(mode).map_or_else(|| mode.to_uppercase(), |mode| mode.label().to_string())
}

/// The mode a command-line or slash-command argument names, aliases included.
pub fn resolve_mode_command(mode: &str) -> Option<Mode> {
    let normalized = mode.to_lowercase();
    Mode::from_id(&normalized).or(match normalized.as_str() {
        "default" => Some(Mode::DEFAULT),
        "ask" => Some(Mode::Suggest),
        "add" | "auto" => Some(Mode::AutoEdit),
        _ => None,
    })
}

pub fn format_mode_command_help() -> &'static str {
    "plan, suggest, auto-edit, full-auto; aliases: default, ask, add, auto"
}

/// The next mode in the cycle suggest → auto-edit → full-auto → suggest.
pub fn next_mode(mode: Mode) -> Mode {
    match mode {
        Mode::Suggest => Mode::AutoEdit,
        Mode::AutoEdit => Mode::FullAuto,
        Mode::FullAuto => Mode::Suggest,
    }
}

/// A mode together with whether planning is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RotatingModeState {
    pub mode: Mode,
    pub plan_mode: bool,
}

/// The next stop of the Shift+Tab loop: the three modes, then planning, then read-only again.
/// Planning is separate from the mode: it forces a read-only planning turn while the chosen
/// execution mode is kept for later runs.
pub fn next_rotating_mode(mode: Mode, plan_mode: bool) -> RotatingModeState {
    if plan_mode {
        RotatingModeState {
            mode: Mode::Suggest,
            plan_mode: false,
        }
    } else if mode == Mode::FullAuto {
        RotatingModeState {
            mode,
            plan_mode: true,
        }
    } else {
        RotatingModeState {
            mode: next_mode(mode),
            plan_mode: false,
        }
    }
}

pub fn format_backend_label(backend: &str) -> &str {
    AVAILABLE_BACKENDS
        .iter()
        .find(|item| item.id == backend)
        .map_or(backend, |item| item.label)
}

/// The label for a reasoning level: a known label, or the id with each word capitalized. No
/// level is `Default`.
pub fn format_reasoning_label(reasoning: &str) -> String {
    if let Some((_, label)) = REASONING_LEVELS.iter().find(|(id, _)| *id == reasoning) {
        return (*label).to_string();
    }
    let words: Vec<String> = reasoning
        .split(|character| character == '-' || character == '_' || js::is_whitespace(character))
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut characters = part.chars();
            match characters.next() {
                // Only a character that is one UTF-16 unit is capitalized, as in the reference.
                Some(first) if first.len_utf16() == 1 => {
                    first.to_uppercase().chain(characters).collect()
                }
                _ => part.to_string(),
            }
        })
        .collect();
    if words.is_empty() {
        reasoning.to_string()
    } else {
        words.join(" ")
    }
}

crate::string_enum! {
    /// How the workspace is named in the header and the terminal title.
    pub enum WorkspaceDisplayMode {
        Dir = "dir" => "Dir",
        Name = "name" => "Name",
        Simple = "simple" => "Simple",
    }
}

/// The terminal title uses the same choices as the header.
pub type TerminalTitleMode = WorkspaceDisplayMode;

crate::string_enum! {
    /// The older name of the workspace display setting.
    pub enum LegacyDirectoryDisplayMode {
        Normal = "normal",
        Simple = "simple",
    }
}

pub fn format_workspace_display_mode_label(mode: WorkspaceDisplayMode) -> &'static str {
    mode.label()
}

pub fn format_terminal_title_mode_label(mode: TerminalTitleMode) -> &'static str {
    mode.label()
}

/// Maps the older "normal" value to "dir".
pub fn normalize_legacy_directory_display_mode(
    mode: LegacyDirectoryDisplayMode,
) -> WorkspaceDisplayMode {
    match mode {
        LegacyDirectoryDisplayMode::Simple => WorkspaceDisplayMode::Simple,
        LegacyDirectoryDisplayMode::Normal => WorkspaceDisplayMode::Dir,
    }
}

pub fn format_busy_loader_setting_value(enabled: bool) -> &'static str {
    if enabled { "true" } else { "false" }
}

pub fn parse_busy_loader_setting_value(value: &str) -> bool {
    value == "true"
}

/// One choice of a setting in the preferences panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingOption {
    pub value: &'static str,
    pub label: &'static str,
}

/// A setting in the preferences panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingDefinition {
    pub key: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub options: &'static [SettingOption],
}

const DISPLAY_OPTIONS: [SettingOption; 3] = [
    SettingOption {
        value: "dir",
        label: "Dir",
    },
    SettingOption {
        value: "name",
        label: "Name",
    },
    SettingOption {
        value: "simple",
        label: "Simple",
    },
];

pub const USER_SETTING_DEFINITIONS: [SettingDefinition; 3] = [
    SettingDefinition {
        key: "workspaceDisplayMode",
        label: "Workspace display",
        description: "Controls how the workspace label is displayed in the Ubume header.",
        options: &DISPLAY_OPTIONS,
    },
    SettingDefinition {
        key: "terminalTitleMode",
        label: "Terminal title",
        description: "Controls how the terminal tab/window title is displayed.",
        options: &DISPLAY_OPTIONS,
    },
    SettingDefinition {
        key: "showBusyLoader",
        label: "Busy loader",
        description: "Controls whether the footer shows a subtle loading animation while Ubume is busy.",
        options: &[
            SettingOption {
                value: "true",
                label: "True",
            },
            SettingOption {
                value: "false",
                label: "False",
            },
        ],
    },
];

/// The values edited in the preferences panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserSettingValues {
    pub workspace_display_mode: WorkspaceDisplayMode,
    pub terminal_title_mode: TerminalTitleMode,
    pub show_busy_loader: bool,
}

/// A rough token count: about four characters per token.
pub fn estimate_tokens(characters: usize) -> usize {
    characters.div_ceil(4)
}

crate::string_enum! {
    /// How the user prefers to sign in.
    pub enum AuthPreference {
        ChatgptLoginGoal = "chatgpt-login-goal" => "ChatGPT login goal",
        ApiKeyFirst = "api-key-first" => "API key first",
        RunnerManaged = "runner-managed" => "Ubume managed",
    }
}

impl AuthPreference {
    pub const DEFAULT: AuthPreference = AuthPreference::ChatgptLoginGoal;

    pub const fn description(self) -> &'static str {
        match self {
            AuthPreference::ChatgptLoginGoal => {
                "Design toward account-style sign-in without claiming it works as a backend today."
            }
            AuthPreference::ApiKeyFirst => {
                "Prefer official API credentials when native OpenAI support is added."
            }
            AuthPreference::RunnerManaged => {
                "Rely on the core neural bridge to manage authentication."
            }
        }
    }
}

pub fn format_auth_preference_label(preference: &str) -> &str {
    AuthPreference::from_id(preference).map_or(preference, |known| known.label())
}

/// Which parts of the header are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeaderConfig {
    pub show_brand: bool,
    pub show_workspace: bool,
    pub show_provider: bool,
    pub show_model: bool,
    pub show_reasoning: bool,
    pub show_context: bool,
    pub show_auth_status: bool,
}

impl Default for HeaderConfig {
    fn default() -> HeaderConfig {
        HeaderConfig {
            show_brand: true,
            show_workspace: true,
            show_provider: true,
            show_model: true,
            show_reasoning: false,
            show_context: false,
            show_auth_status: false,
        }
    }
}

/// Theme ids and labels in picker order; `custom` opens the editor.
pub const AVAILABLE_THEMES: [(&str, &str); 9] = [
    ("dark", "Ubume Dark"),
    ("purple", "Midnight Purple"),
    ("mono", "Black & White"),
    ("black", "Codex the Black"),
    ("nordic", "Nordic Frost"),
    ("dracula", "Dracula Night"),
    ("gruvbox", "Gruvbox Hard"),
    ("ocean", "Deep Oceanic"),
    ("custom", "Customize..."),
];

pub fn format_theme_label(theme_id: &str) -> &str {
    AVAILABLE_THEMES
        .iter()
        .find(|(id, _)| *id == theme_id)
        .map_or(theme_id, |(_, label)| label)
}

crate::string_enum! {
    /// How the startup branding is drawn.
    pub enum StartupLogoStyle {
        Normal = "normal" => "Normal",
        Minimal = "minimal" => "Minimal",
        Simple = "simple" => "Simple",
    }
}

impl StartupLogoStyle {
    pub const DEFAULT: StartupLogoStyle = StartupLogoStyle::Normal;

    pub const fn description(self) -> &'static str {
        match self {
            StartupLogoStyle::Normal => "The classic large UBUME ASCII banner.",
            StartupLogoStyle::Minimal => {
                "An animated developer mark beside three compact metadata rows."
            }
            StartupLogoStyle::Simple => {
                "The shared animated developer mark with product info alongside it."
            }
        }
    }
}

pub fn format_startup_logo_style_label(style_id: &str) -> &str {
    StartupLogoStyle::from_id(style_id).map_or(style_id, |known| known.label())
}

/// The style a stored value names; anything else is the default.
pub fn normalize_startup_logo_style(value: &Value) -> StartupLogoStyle {
    value
        .as_str()
        .and_then(StartupLogoStyle::from_id)
        .unwrap_or(StartupLogoStyle::DEFAULT)
}

/// A stored startup-animation value as a flag; anything but a boolean means enabled.
pub fn normalize_startup_animation(value: &Value) -> bool {
    value.as_bool().unwrap_or(DEFAULT_STARTUP_ANIMATION)
}

crate::string_enum! {
    /// What the middle line of the compact startup header shows.
    pub enum StartupHeaderMiddleLine {
        Provider = "provider" => "Provider",
        Model = "model" => "Model",
        ProviderModel = "provider-model" => "Provider + Model",
        Usage = "usage" => "Usage",
        Hidden = "hidden" => "Hidden",
    }
}

crate::string_enum! {
    /// How the startup logo image is sent to the terminal.
    pub enum StartupLogoRendering {
        Auto = "auto" => "Auto",
        Kitty = "kitty" => "Kitty Graphics",
        Iterm2 = "iterm2" => "iTerm2 Images",
        Sixel = "sixel" => "Sixel",
        Solid = "solid" => "Solid Text",
    }
}

pub fn normalize_startup_header_middle_line(value: &Value) -> StartupHeaderMiddleLine {
    value
        .as_str()
        .and_then(StartupHeaderMiddleLine::from_id)
        .unwrap_or(StartupHeaderMiddleLine::Provider)
}

pub fn normalize_startup_logo_rendering(value: &Value) -> StartupLogoRendering {
    value
        .as_str()
        .and_then(StartupLogoRendering::from_id)
        .unwrap_or(StartupLogoRendering::Auto)
}

/// The folder holding Codex configuration: `CODEX_HOME` when set, else `.codex` in the home
/// directory.
pub fn get_codex_home(host: &crate::host::Host) -> String {
    host.env
        .get_trimmed("CODEX_HOME")
        .map_or_else(|| host.join(&[&host.home, ".codex"]), str::to_string)
}

/// Joins by Windows rules when `base` is a drive or network path, else by the platform's.
fn smart_join(host: &crate::host::Host, base: &str, name: &str) -> String {
    if crate::path::is_windows_style_path(base) {
        crate::path::win32::join(&[base, name])
    } else {
        host.join(&[base, name])
    }
}

/// The main Codex configuration file.
pub fn get_codex_config_file(host: &crate::host::Host) -> String {
    smart_join(host, &get_codex_home(host), "config.toml")
}

/// The list of trusted project folders.
pub fn get_ubume_trust_store_file(host: &crate::host::Host) -> String {
    smart_join(host, &get_codex_home(host), "ubume-trust.json")
}

/// The trust list from before the rename, read only to import it.
pub fn get_legacy_codexa_trust_store_file(host: &crate::host::Host) -> String {
    smart_join(host, &get_codex_home(host), "codexa-trust.json")
}

/// The settings file in the home directory.
pub fn get_settings_file(host: &crate::host::Host) -> String {
    host.join(&[&host.home, ".ubume-settings.json"])
}

/// The settings file from before the rename, read only to import it.
pub fn get_legacy_settings_file(host: &crate::host::Host) -> String {
    host.join(&[&host.home, ".codexa-settings.json"])
}

/// The last segment of a workspace path, or the filesystem root for a root.
fn format_workspace_leaf(workspace_root: &str, host: &crate::host::Host) -> String {
    use crate::path::Flavor;
    use crate::workspace::workspace_root::{root_of, strip_trailing_separators};
    let trimmed = js::trim(workspace_root);
    if trimmed.is_empty() {
        return String::new();
    }
    let flavor = if crate::path::is_windows_style_path(trimmed) {
        Flavor::Win32
    } else {
        host.flavor()
    };
    let root = root_of(flavor, trimmed);
    let normalized = strip_trailing_separators(trimmed, js::utf16_len(root));
    if normalized.is_empty() {
        return trimmed.to_string();
    }
    if normalized == root {
        return if root.is_empty() {
            trimmed.to_string()
        } else {
            root.to_string()
        };
    }
    let leaf = flavor.basename(normalized, None);
    if leaf.is_empty() {
        normalized.to_string()
    } else {
        leaf.to_string()
    }
}

/// How the workspace is named in the header: the app's name, or the folder's own name.
pub fn format_workspace_display_path(
    workspace_root: &str,
    mode: WorkspaceDisplayMode,
    host: &crate::host::Host,
) -> String {
    if mode == WorkspaceDisplayMode::Name {
        APP_NAME.to_string()
    } else {
        format_workspace_leaf(workspace_root, host)
    }
}

/// The workspace path with the home directory shortened to `~`, for the compact startup
/// header. A path outside the home directory is shown whole.
pub fn format_workspace_branding_path(workspace_root: &str, host: &crate::host::Host) -> String {
    let trimmed = js::trim(workspace_root);
    let home = host.home.as_str();
    if trimmed.is_empty() || home.is_empty() {
        return trimmed.to_string();
    }
    if trimmed == home {
        return "~".to_string();
    }
    let under_home = trimmed.strip_prefix(home).filter(|rest| {
        rest.starts_with('/')
            || (crate::path::is_windows_style_path(home) && rest.starts_with('\\'))
    });
    under_home.map_or_else(|| trimmed.to_string(), |rest| format!("~{rest}"))
}

/// How the workspace is named in the terminal title.
pub fn format_terminal_title_path(
    workspace_root: &str,
    mode: TerminalTitleMode,
    host: &crate::host::Host,
) -> String {
    if mode == WorkspaceDisplayMode::Dir {
        format_workspace_leaf(workspace_root, host)
    } else {
        APP_NAME.to_string()
    }
}

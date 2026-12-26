//! The catalog of slash commands shown as composer autocomplete suggestions.
//!
//! This list only drives suggestions and the exact-match check on Enter; commands are parsed
//! and run elsewhere. Adding an entry here does not implement a command, and a command
//! missing here still works when typed.

use super::input_buffer::js_to_lower_case;

/// One suggestion: the canonical command, its description, and aliases that also match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlashCommand {
    /// The canonical command, with its leading slash.
    pub cmd: &'static str,
    /// The one-line description shown beside it.
    pub desc: &'static str,
    /// Other spellings that match a typed prefix.
    pub aliases: &'static [&'static str],
}

const fn command(cmd: &'static str, desc: &'static str) -> SlashCommand {
    SlashCommand {
        cmd,
        desc,
        aliases: &[],
    }
}

/// Suggestion entries in display order.
pub const SLASH_COMMANDS: &[SlashCommand] = &[
    command("/help", "Show available commands"),
    command("/clear", "Clear chat and cancel active run"),
    command(
        "/resume",
        "Resume a conversation, or a Claude Code / Codex / Mistral Vibe session",
    ),
    SlashCommand {
        cmd: "/providers",
        desc: "Open AI provider picker",
        aliases: &["/provider"],
    },
    command("/model", "Change active model"),
    command("/models", "Open model picker"),
    command("/mode", "Change execution mode"),
    command("/route", "Show active chat route"),
    command("/reasoning", "Change reasoning level"),
    command("/plan", "Show or toggle session plan mode"),
    SlashCommand {
        cmd: "/settings",
        desc: "Open the settings picker",
        aliases: &["/setting"],
    },
    command("/status", "Show effective runtime configuration"),
    command(
        "/usage",
        "Show account usage limits for the active provider",
    ),
    command(
        "/permissions",
        "Inspect or update permissions and sandbox controls",
    ),
    command("/runtime", "Compatibility runtime policy controls"),
    command("/themes", "Open visual theme picker"),
    command(
        "/preferences",
        "Open preferences (startup logo, color theme)",
    ),
    command("/verbose", "Toggle verbose mode (detailed processing info)"),
    command("/auth", "Manage authentication"),
    command("/workspace", "Show the locked workspace"),
    command(
        "/copy",
        "Copy the full conversation transcript to clipboard",
    ),
    command(
        "/paste-image",
        "Attach the image currently on the clipboard",
    ),
    command("/update", "Check for updates and install the latest Ubume"),
    command("/queue", "Manage queued instructions"),
    command("/transcript", "Inspect tool activity and output"),
    command("/diff", "Review session or turn changes"),
    command("/rewind", "Preview conversation and file recovery"),
    command("/send-now", "Interrupt and send queued instructions"),
    command("/exit", "Quit the application"),
];

/// Suggestions shown at once.
const MAX_SUGGESTIONS: usize = 5;

fn matches_prefix(suggestion: &SlashCommand, prefix: &str) -> bool {
    suggestion.cmd.starts_with(prefix)
        || suggestion
            .aliases
            .iter()
            .any(|alias| alias.starts_with(prefix))
}

/// Up to five suggestions whose command or any alias starts with `prefix` (case-insensitive),
/// in catalog order. A suggestion shows its canonical `cmd` even when only an alias matched.
pub fn get_slash_command_suggestions(prefix: &str) -> Vec<&'static SlashCommand> {
    let normalized = js_to_lower_case(prefix);
    SLASH_COMMANDS
        .iter()
        .filter(|command| matches_prefix(command, &normalized))
        .take(MAX_SUGGESTIONS)
        .collect()
}

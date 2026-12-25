//! Port of `src/ui/panels/resumePickerRows.ts`: the provider tabs of the resume picker, their
//! labels, and the one-line text of each session row (Ubume conversations and the sessions
//! of the native command-line tools).
//!
//! [`ResumePickerPosition`] is also what the application keeps between openings, so the
//! picker comes back on the same tab, scope, filters and row. Dates are written in the
//! reference's `en-US` style, in the zone and relative to the "now" of a [`RowEnv`].

use ubume_core::Millis;
use ubume_core::external_sessions::types::{
    ExternalSessionSource, ExternalSessionSummary, external_source_label,
};
use ubume_core::path::Flavor;
use ubume_core::provider_launcher::types::LocalBackendId;
use ubume_core::session::session_catalog::SessionSummary;
use ubume_core::time::{Zone, civil, format_iso_date, format_month_day, format_time_short};
use ubume_core::workspace::conversation_store::ConversationListEntry;
use ubume_text::strip_attachment_ids;

/// Provider filter tabs. The two `codexa-*` tabs are appended conditionally by the picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ResumePickerTab {
    /// Every provider.
    #[default]
    All,
    /// OpenAI (Codex).
    Openai,
    /// Anthropic (Claude Code).
    Anthropic,
    /// Google (Gemini, Antigravity).
    Google,
    /// Mistral (Vibe).
    Mistral,
    /// Local servers.
    Local,
    /// The native PyTorch engine.
    CodexaNative,
    /// The CuPy engine.
    CodexaCupy,
}

impl ResumePickerTab {
    /// The tab's id as the reference writes it (`all`, `openai`, `codexa-native`, …).
    pub const fn id(self) -> &'static str {
        match self {
            ResumePickerTab::All => "all",
            ResumePickerTab::Openai => "openai",
            ResumePickerTab::Anthropic => "anthropic",
            ResumePickerTab::Google => "google",
            ResumePickerTab::Mistral => "mistral",
            ResumePickerTab::Local => "local",
            ResumePickerTab::CodexaNative => "codexa-native",
            ResumePickerTab::CodexaCupy => "codexa-cupy",
        }
    }

    /// The tab with the id `id`, if there is one.
    pub fn from_id(id: &str) -> Option<ResumePickerTab> {
        Some(match id {
            "all" => ResumePickerTab::All,
            "openai" => ResumePickerTab::Openai,
            "anthropic" => ResumePickerTab::Anthropic,
            "google" => ResumePickerTab::Google,
            "mistral" => ResumePickerTab::Mistral,
            "local" => ResumePickerTab::Local,
            "codexa-native" => ResumePickerTab::CodexaNative,
            "codexa-cupy" => ResumePickerTab::CodexaCupy,
            _ => return None,
        })
    }
}

/// Session list scope: the current workspace only, or every project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ExternalListScope {
    /// Only the current workspace.
    #[default]
    Workspace,
    /// Every project.
    All,
}

impl ExternalListScope {
    /// The scope's id as the reference writes it (`workspace` or `all`).
    pub const fn id(self) -> &'static str {
        match self {
            ExternalListScope::Workspace => "workspace",
            ExternalListScope::All => "all",
        }
    }

    /// The scope with the id `id`, if there is one.
    pub fn from_id(id: &str) -> Option<ExternalListScope> {
        match id {
            "workspace" => Some(ExternalListScope::Workspace),
            "all" => Some(ExternalListScope::All),
            _ => None,
        }
    }
}

/// The Local tab's backend filter: every backend, or one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BackendFilter {
    /// No backend filter.
    #[default]
    All,
    /// Only this backend.
    Only(LocalBackendId),
}

impl BackendFilter {
    /// The filter's id as the reference writes it (`all`, `lm-studio`, `unsloth`).
    pub const fn id(self) -> &'static str {
        match self {
            BackendFilter::All => "all",
            BackendFilter::Only(backend) => backend.id(),
        }
    }

    /// The filter with the id `id`, if there is one.
    pub fn from_id(id: &str) -> Option<BackendFilter> {
        if id == "all" {
            return Some(BackendFilter::All);
        }
        LocalBackendId::from_id(id).map(BackendFilter::Only)
    }
}

/// Picker state the application keeps between openings, so reopening restores the tab, scope,
/// filters and selection.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ResumePickerPosition {
    /// The provider tab.
    pub tab: ResumePickerTab,
    /// The session list scope.
    pub scope: ExternalListScope,
    /// `SessionSummary.key` of the highlighted row; restored once that row loads.
    pub selected_id: Option<String>,
    /// The Local backend filter; only applied on the Local tab. `None` is `all`.
    pub backend: Option<BackendFilter>,
    /// The Local model filter (empty is all); only applied on the Local tab.
    pub model: Option<String>,
    /// The free-text search query.
    pub query: Option<String>,
}

/// Always-visible tabs, in display order.
pub const RESUME_PICKER_TABS: [ResumePickerTab; 6] = [
    ResumePickerTab::All,
    ResumePickerTab::Openai,
    ResumePickerTab::Anthropic,
    ResumePickerTab::Google,
    ResumePickerTab::Mistral,
    ResumePickerTab::Local,
];

/// What the row texts are written against: the current time, the zone dates are shown in
/// and the path rules folder names are taken by.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowEnv {
    /// The current time, in epoch milliseconds.
    pub now: Millis,
    /// The zone times of day and dates are written in.
    pub zone: Zone,
    /// The path rules of the platform.
    pub flavor: Flavor,
}

/// Display label for a tab ("All" or the provider name).
pub fn resume_tab_label(tab: ResumePickerTab) -> &'static str {
    if tab == ResumePickerTab::All {
        "All"
    } else {
        provider_label(Some(tab.id()))
    }
}

/// The previous (`direction` -1) or next (1) tab within `tabs`, wrapping around; a tab that
/// is not in `tabs` counts as the first.
pub fn next_resume_tab(
    tab: ResumePickerTab,
    direction: i64,
    tabs: &[ResumePickerTab],
) -> ResumePickerTab {
    let index = tabs.iter().position(|item| *item == tab).unwrap_or(0) as i64;
    let length = tabs.len() as i64;
    tabs[(index + direction + length).rem_euclid(length) as usize]
}

/// The calendar day before the one `instant` falls on, as an instant inside that day.
fn day_before(instant: Millis, zone: Zone) -> Millis {
    let Some(time) = civil(instant, zone) else {
        return instant;
    };
    let into_day = f64::from(time.hour) * 3_600_000.0
        + f64::from(time.minute) * 60_000.0
        + f64::from(time.second) * 1_000.0
        + f64::from(time.millisecond);
    instant - into_day - 12.0 * 3_600_000.0
}

/// "Today, 02:05 PM", "Yesterday, 09:12 AM", otherwise a short date; "Unknown time" for
/// input that is not a date.
pub fn activity_label(value: &str, env: &RowEnv) -> String {
    let Some(date) = ubume_core::time::parse_iso(value, env.zone) else {
        return "Unknown time".to_string();
    };
    let time = format_time_short(date, env.zone);
    let day = format_iso_date(date, env.zone);
    if day == format_iso_date(env.now, env.zone) {
        return format!("Today, {time}");
    }
    if day == format_iso_date(day_before(env.now, env.zone), env.zone) {
        return format!("Yesterday, {time}");
    }
    format_month_day(date, env.zone)
}

/// A provider id as its display name; unknown or missing ids are "Unavailable".
fn provider_label(provider_id: Option<&str>) -> &'static str {
    match provider_id {
        Some("local") => "Local",
        Some("anthropic") => "Anthropic",
        Some("google" | "antigravity") => "Google",
        Some("mistral") => "Mistral",
        Some("codexa-native") => "ubume-PyTorch",
        Some("codexa-cupy") => "CuPy",
        Some("openai") => "OpenAI",
        _ => "Unavailable",
    }
}

/// The label for an imported conversation's source; unknown sources are shown as they are.
fn imported_label(source: &str) -> String {
    match source {
        "claude" | "codex" | "google" | "antigravity" | "vibe" => {
            ExternalSessionSource::from_id(source).map_or_else(
                || source.to_string(),
                |known| external_source_label(known).to_string(),
            )
        }
        _ => source.to_string(),
    }
}

/// A saved title without the ids composer attachments leave in it.
fn display_title(title: &str) -> String {
    strip_attachment_ids(title).into_owned()
}

/// The row text of an Ubume conversation: title, an em dash, then activity, model, provider,
/// backend, message count and import source joined with " · ".
pub fn ubume_row_text(conversation: &ConversationListEntry, env: &RowEnv) -> String {
    let metadata = &conversation.metadata;
    let mut parts = vec![
        activity_label(
            metadata
                .last_activity_at
                .as_deref()
                .unwrap_or(&metadata.updated_at),
            env,
        ),
        metadata.model_id.clone(),
        provider_label(metadata.provider_id.as_deref()).to_string(),
    ];
    if let Some(backend) = metadata.local_backend {
        parts.push(
            if backend == LocalBackendId::Unsloth {
                "Unsloth"
            } else {
                "LM Studio"
            }
            .to_string(),
        );
    }
    parts.push(format!("{} messages", metadata.message_count));
    if let Some(imported) = &metadata.imported_from {
        parts.push(format!("from {}", imported_label(&imported.source)));
    }
    format!("{} — {}", display_title(&metadata.title), parts.join(" · "))
}

/// The folder's name: the last path segment, or the whole path when that is empty.
fn folder_name(path: &str, flavor: Flavor) -> String {
    let name = flavor.basename(path, None);
    if name.is_empty() { path } else { name }.to_string()
}

/// The row text of a native tool's session; adds the project folder name when listing every
/// project.
pub fn external_row_text(
    summary: &ExternalSessionSummary,
    scope: ExternalListScope,
    env: &RowEnv,
) -> String {
    let mut parts = vec![
        activity_label(&summary.updated_at, env),
        external_source_label(summary.source).to_string(),
    ];
    if let Some(model) = summary.model.as_deref().filter(|model| !model.is_empty()) {
        parts.push(model.to_string());
    }
    if scope == ExternalListScope::All
        && let Some(cwd) = summary.cwd.as_deref().filter(|cwd| !cwd.is_empty())
    {
        parts.push(folder_name(cwd, env.flavor));
    }
    format!("{} — {}", display_title(&summary.title), parts.join(" · "))
}

/// Whether any field holds `query`, in any letter case; an empty query matches everything.
pub fn matches_query(fields: &[Option<&str>], query: &str) -> bool {
    let needle = query.to_lowercase();
    needle.is_empty()
        || fields
            .iter()
            .flatten()
            .any(|field| field.to_lowercase().contains(&needle))
}

/// The row text of a catalog entry: native sessions and Ubume conversations use the builders
/// above (the workspace folder is appended in the `all` scope); an entry with neither shows
/// its raw title.
pub fn session_row_text(
    session: &SessionSummary,
    scope: ExternalListScope,
    env: &RowEnv,
) -> String {
    if let Some(native) = &session.native {
        return external_row_text(native, scope, env);
    }
    let Some(conversation) = &session.conversation else {
        return session.title.clone();
    };
    let text = ubume_row_text(conversation, env);
    if scope != ExternalListScope::All {
        return text;
    }
    let folder = match session.workspace_root.as_deref() {
        Some(root) if !root.is_empty() => env.flavor.basename(root, None).to_string(),
        _ => "Folder unknown".to_string(),
    };
    format!("{text} · {folder}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ubume_core::time::parse_iso;

    fn env() -> RowEnv {
        RowEnv {
            now: parse_iso("2026-09-30T15:00:00", Zone::UTC).unwrap(),
            zone: Zone::UTC,
            flavor: Flavor::Posix,
        }
    }

    #[test]
    fn activity_describes_recent_times_relative_to_now() {
        let env = env();
        assert_eq!(
            activity_label("2026-09-30T09:05:00", &env),
            "Today, 09:05 AM"
        );
        assert_eq!(
            activity_label("2026-09-29T21:05:00", &env),
            "Yesterday, 09:05 PM"
        );
        assert_eq!(activity_label("2026-09-28T09:05:00", &env), "Sep 28");
        assert_eq!(activity_label("not a date", &env), "Unknown time");
    }

    #[test]
    fn yesterday_is_the_previous_calendar_day_across_month_ends() {
        let env = RowEnv {
            now: parse_iso("2026-10-01T00:30:00", Zone::UTC).unwrap(),
            ..env()
        };
        assert_eq!(
            activity_label("2026-09-30T23:59:00", &env),
            "Yesterday, 11:59 PM"
        );
    }

    #[test]
    fn tabs_wrap_in_both_directions() {
        use ResumePickerTab::*;
        assert_eq!(next_resume_tab(All, 1, &RESUME_PICKER_TABS), Openai);
        assert_eq!(next_resume_tab(Local, 1, &RESUME_PICKER_TABS), All);
        assert_eq!(next_resume_tab(All, -1, &RESUME_PICKER_TABS), Local);
        assert_eq!(next_resume_tab(CodexaCupy, 1, &RESUME_PICKER_TABS), Openai);
        assert_eq!(resume_tab_label(CodexaNative), "ubume-PyTorch");
        assert_eq!(resume_tab_label(All), "All");
    }

    #[test]
    fn queries_match_any_field_in_any_case() {
        assert!(matches_query(
            &[Some("Rename package"), Some("/work/app")],
            "WORK"
        ));
        assert!(!matches_query(&[Some("Rename package"), None], "missing"));
        assert!(matches_query(&[Some("anything")], ""));
        assert!(matches_query(&[], ""));
    }

    #[test]
    fn ids_round_trip() {
        for tab in [
            ResumePickerTab::All,
            ResumePickerTab::CodexaNative,
            ResumePickerTab::CodexaCupy,
        ] {
            assert_eq!(ResumePickerTab::from_id(tab.id()), Some(tab));
        }
        assert_eq!(
            ExternalListScope::from_id("all"),
            Some(ExternalListScope::All)
        );
        assert_eq!(
            BackendFilter::from_id("unsloth"),
            Some(BackendFilter::Only(LocalBackendId::Unsloth))
        );
        assert_eq!(BackendFilter::from_id("x"), None);
    }

    fn conversation(extra: serde_json::Value) -> ConversationListEntry {
        let mut value = serde_json::json!({
            "version": 1, "id": "chat_a", "title": "Fix picker", "createdAt": "",
            "updatedAt": "not a date", "providerId": "anthropic", "modelId": "sonnet",
            "backendKind": null, "messageCount": 4
        });
        if let (Some(map), Some(extra)) = (value.as_object_mut(), extra.as_object()) {
            map.extend(extra.clone());
        }
        serde_json::from_value(value).expect("a conversation")
    }

    fn external(title: &str, model: Option<&str>) -> ExternalSessionSummary {
        serde_json::from_value(serde_json::json!({
            "source": "claude", "id": "abc", "title": title, "cwd": "/work/my app",
            "updatedAt": "not a date", "model": model
        }))
        .expect("a session")
    }

    #[test]
    fn rows_hide_attachment_ids_without_changing_titles_or_stored_metadata() {
        let mut ids = crate::input::pasted_content::AtomicTokenIds::new(1.0);
        for label in [
            "[Pasted Content 22,703 chars]",
            "[Image: photo.png]",
            "[File: notes.txt]",
        ] {
            let title = format!("{} · café ❤️", ids.create_atomic_content_token(label));
            let entry = conversation(
                serde_json::json!({ "title": title, "providerId": "local", "modelId": "qwen", "messageCount": 9 }),
            );
            assert_eq!(
                ubume_row_text(&entry, &env()),
                format!("{label} · café ❤️ — Unknown time · qwen · Local · 9 messages")
            );
            assert_eq!(
                external_row_text(
                    &external(&title, None),
                    ExternalListScope::Workspace,
                    &env()
                ),
                format!("{label} · café ❤️ — Unknown time · Claude Code")
            );
            assert_eq!(entry.metadata.title, title);
        }
    }

    #[test]
    fn ubume_rows_show_route_size_and_where_an_import_came_from() {
        let base = "Fix picker — Unknown time · sonnet · Anthropic · 4 messages";
        assert_eq!(
            ubume_row_text(&conversation(serde_json::json!({})), &env()),
            base
        );
        for source in ["google", "antigravity"] {
            let entry = conversation(
                serde_json::json!({ "importedFrom": { "source": source, "sessionId": "x" } }),
            );
            assert_eq!(
                ubume_row_text(&entry, &env()),
                format!("{base} · from Google")
            );
        }
    }

    #[test]
    fn external_rows_add_the_folder_name_only_when_listing_every_project() {
        assert_eq!(
            external_row_text(
                &external("Rename package", Some("claude-opus-5-5")),
                ExternalListScope::Workspace,
                &env()
            ),
            "Rename package — Unknown time · Claude Code · claude-opus-5-5"
        );
        assert_eq!(
            external_row_text(
                &external("Rename package", None),
                ExternalListScope::All,
                &env()
            ),
            "Rename package — Unknown time · Claude Code · my app"
        );
    }
}

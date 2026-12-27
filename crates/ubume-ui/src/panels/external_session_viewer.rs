//! The read-only transcript viewers of the `external-session-viewer` and
//! `saved-session-viewer` screens.
//!
//! [`TranscriptViewerState`] is the shared viewer: it asks for a transcript, shows the entries
//! as collapsible sections (prompts, replies and notes open; tool calls folded), supports
//! search, and scrolls by wrapped row. [`external_session_props`] sets it up for a native
//! Claude Code, Codex, Gemini or Mistral Vibe session (with "open natively" and "continue
//! here"), and [`saved_session_props`] with [`saved_session_transcript`] for an Ubume
//! conversation saved under another workspace (with "locate original folder").
//!
//! Loading: the state asks with [`TranscriptViewerAction::Load`] when it is shown and again
//! whenever [`TranscriptViewerProps::load_key`] changes (the reference reloads when its load
//! function changes), and takes the answer with [`TranscriptViewerState::loaded`]. An answer
//! for an earlier key, or after [`TranscriptViewerState::unmount`], is dropped.
//!
//! The wrapped text of an entry is kept by entry id and width, so a key press that only moves
//! the selection wraps nothing again.
//!
//! Keys, while focused: Up/`k` and Down/`j` select an entry; Page Up and Page Down scroll a
//! page; Home and End jump; Enter toggles the selected entry; `e` expands or collapses every
//! tool entry; `/` starts a search; `o` opens natively and `c` continues (when wired); Esc goes
//! back. Search mode: typing filters, Backspace and Delete erase, Enter keeps the query, Esc
//! clears it.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use ubume_core::external_sessions::types::{
    ExternalSessionSummary, ExternalTranscriptEntry, ExternalTranscriptEntryKind,
    external_source_label,
};
use ubume_core::session::session_catalog::{SessionRef, SessionSummary, UbumeSessionRef};
use ubume_core::session::workbench::inspection_entries;
use ubume_core::time::{Zone, format_time_short, parse_iso};
use ubume_core::workspace::conversation_store::{ConversationMessageRole, ConversationRecord};
use ubume_layout::{
    BorderStyle, BoxNode, Dimension, Element, FlexDirection, Overflow, TextNode, TextWrap,
};
use ubume_term::input::Key;
use ubume_text::sanitize::sanitize_terminal_output;
use ubume_text::{clamp_visual, wrap_plain};

use crate::layout::PanelLayout;
use crate::theme::{Theme, ThemeToken};

/// What a transcript load gives: the entries and an optional notice line.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TranscriptContent {
    /// The entries, oldest first.
    pub entries: Vec<ExternalTranscriptEntry>,
    /// Shown above the transcript when the content is incomplete or approximate.
    pub notice: Option<String>,
}

/// What the transcript viewer is drawn from.
#[derive(Debug, Clone, Copy)]
pub struct TranscriptViewerProps<'a> {
    /// The session's title, in the header.
    pub title: &'a str,
    /// The folder the session ran in; `None` is shown as "Unknown folder".
    pub cwd: Option<&'a str>,
    /// The session's id, in the header.
    pub id: Option<&'a str>,
    /// The source's name, in the title and the "open in …" hint.
    pub label: &'a str,
    /// Whether `o` is wired (the hint shows only then).
    pub has_open_native: bool,
    /// Whether `c` is wired (the hint shows only then).
    pub has_continue: bool,
    /// The hint text of the `c` action.
    pub continue_label: &'a str,
    /// Names the load in effect; a different key asks for the transcript again, as the
    /// reference does when its load function changes.
    pub load_key: u64,
    /// The zone entry times are written in.
    pub zone: Zone,
    /// Whether the viewer holds keyboard focus; keys are ignored without it.
    pub focused: bool,
}

/// The props of the viewer of a native session.
pub fn external_session_props(
    summary: &ExternalSessionSummary,
    load_key: u64,
    zone: Zone,
    focused: bool,
) -> TranscriptViewerProps<'_> {
    TranscriptViewerProps {
        title: &summary.title,
        cwd: summary.cwd.as_deref(),
        id: Some(&summary.id),
        label: external_source_label(summary.source),
        has_open_native: true,
        has_continue: true,
        continue_label: "continue here",
        load_key,
        zone,
        focused,
    }
}

/// The props of the viewer of an Ubume conversation saved under another workspace.
pub fn saved_session_props(
    session: &SessionSummary,
    load_key: u64,
    zone: Zone,
    focused: bool,
) -> TranscriptViewerProps<'_> {
    TranscriptViewerProps {
        title: &session.title,
        cwd: session.workspace_root.as_deref(),
        id: None,
        label: "Ubume",
        has_open_native: false,
        has_continue: true,
        continue_label: "locate or relocate",
        load_key,
        zone,
        focused,
    }
}

/// The entries of a saved conversation: built from the recorded session events when there
/// are any (the kind follows the id prefix of the inspection entry), otherwise from the plain
/// message list. `read` loads the conversation a catalog entry names; it fails the load with
/// "Expected a Ubume conversation." for a native entry without calling it.
pub fn saved_session_transcript(
    session: &SessionSummary,
    read: &dyn Fn(&UbumeSessionRef) -> Result<ConversationRecord, String>,
    zone: Zone,
) -> Result<TranscriptContent, String> {
    let SessionRef::Ubume(reference) = &session.session_ref else {
        return Err("Expected a Ubume conversation.".to_string());
    };
    let record = read(reference)?;
    let entries = match &record.session {
        Some(snapshot) => inspection_entries(&snapshot.events, zone)
            .into_iter()
            .map(|entry| {
                let kind = if entry.id.starts_with("user-") {
                    ExternalTranscriptEntryKind::User
                } else if entry.id.starts_with("assistant-") {
                    ExternalTranscriptEntryKind::Assistant
                } else if entry.id.starts_with("tool-") {
                    ExternalTranscriptEntryKind::Tool
                } else {
                    ExternalTranscriptEntryKind::Note
                };
                ExternalTranscriptEntry {
                    status: None,
                    id: entry.id,
                    kind,
                    title: entry.title,
                    text: entry.details,
                    timestamp: None,
                }
            })
            .collect(),
        None => record
            .messages
            .iter()
            .enumerate()
            .map(|(index, message)| {
                let user = message.role == ConversationMessageRole::User;
                ExternalTranscriptEntry {
                    status: None,
                    id: index.to_string(),
                    kind: if user {
                        ExternalTranscriptEntryKind::User
                    } else {
                        ExternalTranscriptEntryKind::Assistant
                    },
                    title: if user { "You" } else { "Assistant" }.to_string(),
                    text: [
                        Some(message.content.as_str()),
                        message.activity_summary.as_deref(),
                    ]
                    .into_iter()
                    .flatten()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n\n"),
                    timestamp: None,
                }
            })
            .collect(),
    };
    Ok(TranscriptContent {
        entries,
        notice: Some(format!(
            "Original workspace: {}. Locate the original folder or explicitly relocate a copy to continue.",
            session.workspace_root.as_deref().unwrap_or("not recorded")
        )),
    })
}

/// What the viewer asks the application to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptViewerAction {
    /// Load the transcript named by this key and answer with
    /// [`TranscriptViewerState::loaded`].
    Load(u64),
    /// Go back (`onBack`).
    Back,
    /// Open the session in its own tool (`onOpenNative`).
    OpenNative,
    /// Continue the session (`onContinue`).
    Continue,
}

/// How far the transcript load has got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscriptLoad {
    /// Not answered yet.
    Loading,
    /// Loaded.
    Ready(TranscriptContent),
    /// The load failed with this message.
    Error(String),
}

/// Wrapped entry text by entry id and width, shared by every copy of the state.
#[derive(Debug, Default)]
struct WrapCache {
    lines: HashMap<String, Arc<Vec<String>>>,
    wraps: usize,
}

/// The viewer's own state.
#[derive(Debug, Clone)]
pub struct TranscriptViewerState {
    load: TranscriptLoad,
    expanded: HashSet<String>,
    query: String,
    searching: bool,
    selected: usize,
    offset: usize,
    mounted: bool,
    active_key: Option<u64>,
    wrap_cache: Arc<Mutex<WrapCache>>,
}

/// One drawn line of the transcript, located by the entry it belongs to.
struct RowIndex {
    /// The row each entry's header is on.
    headers: Vec<usize>,
    /// The wrapped body of each entry; empty while it is folded.
    bodies: Vec<Arc<Vec<String>>>,
    /// How many rows there are.
    total: usize,
}

/// Everything one draw computes from the state and the props.
struct Derived<'a> {
    all: &'a [ExternalTranscriptEntry],
    entries: Vec<&'a ExternalTranscriptEntry>,
    notice: Option<&'a str>,
    width: usize,
    height: usize,
    rows: RowIndex,
    max_offset: usize,
    start: usize,
    selected_index: usize,
}

/// The `HH:MM` of an entry timestamp, or nothing when it is missing or not a date.
fn entry_time(timestamp: Option<&str>, zone: Zone) -> String {
    match timestamp.filter(|timestamp| !timestamp.is_empty()) {
        Some(timestamp) => {
            parse_iso(timestamp, zone).map_or_else(String::new, |at| format_time_short(at, zone))
        }
        None => String::new(),
    }
}

/// Sanitizes and wraps entry text to `width`, keeping blank lines.
fn wrap_entry_text(text: &str, width: usize) -> Vec<String> {
    sanitize_terminal_output(text)
        .split('\n')
        .flat_map(|line| {
            if line.is_empty() {
                vec![String::new()]
            } else {
                wrap_plain(line, width, None)
            }
        })
        .collect()
}

fn matches(entry: &ExternalTranscriptEntry, needle: &str) -> bool {
    format!("{}\n{}", entry.title, entry.text)
        .to_lowercase()
        .contains(needle)
}

fn colored(text: TextNode, theme: &Theme, token: ThemeToken) -> TextNode {
    match theme.raw(token) {
        Some(color) => text.color(color),
        None => text,
    }
}

impl RowIndex {
    /// The index of the entry the row `row` belongs to.
    fn entry_of(&self, row: usize) -> Option<usize> {
        if row >= self.total {
            return None;
        }
        self.headers
            .partition_point(|header| *header <= row)
            .checked_sub(1)
    }
}

impl Default for TranscriptViewerState {
    fn default() -> Self {
        TranscriptViewerState::new()
    }
}

impl TranscriptViewerState {
    /// The state when the viewer is shown. Call [`TranscriptViewerState::settle`] to get the
    /// first load request.
    pub fn new() -> TranscriptViewerState {
        TranscriptViewerState {
            load: TranscriptLoad::Loading,
            expanded: HashSet::new(),
            query: String::new(),
            searching: false,
            selected: 0,
            offset: 0,
            mounted: true,
            active_key: None,
            wrap_cache: Arc::new(Mutex::new(WrapCache::default())),
        }
    }

    /// How the load stands.
    pub fn load(&self) -> &TranscriptLoad {
        &self.load
    }

    /// The search query.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Whether a search is being typed.
    pub fn searching(&self) -> bool {
        self.searching
    }

    /// The entry highlighted in a viewer drawn with `layout`, by its place and id.
    pub fn selected_entry(&self, layout: Option<&PanelLayout>) -> Option<(usize, String)> {
        let derived = self.derive(layout);
        let entry = derived.entries.get(derived.selected_index)?;
        Some((derived.selected_index, entry.id.clone()))
    }

    /// The first row shown by a viewer drawn with `layout`.
    pub fn first_row(&self, layout: Option<&PanelLayout>) -> usize {
        self.derive(layout).start
    }

    /// The ids of the entries listed, all of them or a search's hits, in their order.
    pub fn listed_ids(&self, layout: Option<&PanelLayout>) -> Vec<String> {
        let entries = self.derive(layout).entries;
        entries.iter().map(|entry| entry.id.clone()).collect()
    }

    /// Whether the entry with this id is unfolded.
    pub fn expanded(&self, id: &str) -> bool {
        self.expanded.contains(id)
    }

    /// How many times entry text has been wrapped since the state was made; a key press that
    /// only moves the selection leaves it as it is.
    pub fn wrap_count(&self) -> usize {
        self.wrap_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .wraps
    }

    /// Asks for the transcript when the viewer is shown or its load key changed. Call after
    /// the first draw and whenever the props change.
    pub fn settle(&mut self, props: &TranscriptViewerProps<'_>) -> Vec<TranscriptViewerAction> {
        if self.active_key == Some(props.load_key) {
            return Vec::new();
        }
        self.active_key = Some(props.load_key);
        vec![TranscriptViewerAction::Load(props.load_key)]
    }

    /// Takes in the answer to a [`TranscriptViewerAction::Load`]. It is dropped when the
    /// viewer was unmounted or the key is no longer the one in effect. Prompts, replies and
    /// notes start open; tool calls stay folded.
    pub fn loaded(&mut self, key: u64, result: Result<TranscriptContent, String>) {
        if !self.mounted || self.active_key != Some(key) {
            return;
        }
        match result {
            Ok(content) => {
                self.expanded = content
                    .entries
                    .iter()
                    .filter(|entry| entry.kind != ExternalTranscriptEntryKind::Tool)
                    .map(|entry| entry.id.clone())
                    .collect();
                self.load = TranscriptLoad::Ready(content);
            }
            Err(message) => self.load = TranscriptLoad::Error(message),
        }
    }

    /// The viewer was closed: answers that arrive later are dropped.
    pub fn unmount(&mut self) {
        self.mounted = false;
    }

    fn derive<'a>(&'a self, layout: Option<&PanelLayout>) -> Derived<'a> {
        let (all, notice): (&[ExternalTranscriptEntry], Option<&str>) = match &self.load {
            TranscriptLoad::Ready(content) => (
                content.entries.as_slice(),
                content
                    .notice
                    .as_deref()
                    .filter(|notice| !notice.is_empty()),
            ),
            _ => (&[], None),
        };
        let needle = self.query.to_lowercase();
        let entries: Vec<&ExternalTranscriptEntry> = if needle.is_empty() {
            all.iter().collect()
        } else {
            all.iter().filter(|entry| matches(entry, &needle)).collect()
        };
        let width = layout
            .map_or(80, |layout| layout.available_cols)
            .saturating_sub(4)
            .max(8);
        let height = layout
            .map_or(20, |layout| layout.available_rows)
            .saturating_sub(5 + usize::from(notice.is_some()))
            .max(1);
        let mut headers = Vec::with_capacity(entries.len());
        let mut bodies = Vec::with_capacity(entries.len());
        let mut total = 0;
        {
            let mut cache = self
                .wrap_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for entry in &entries {
                headers.push(total);
                total += 1;
                if !self.expanded.contains(&entry.id) {
                    bodies.push(Arc::new(Vec::new()));
                    continue;
                }
                let key = format!("{}:{width}", entry.id);
                let lines = match cache.lines.get(&key) {
                    Some(lines) => Arc::clone(lines),
                    None => {
                        let lines = Arc::new(wrap_entry_text(&entry.text, width - 4));
                        cache.wraps += 1;
                        cache.lines.insert(key, Arc::clone(&lines));
                        lines
                    }
                };
                total += lines.len();
                bodies.push(lines);
            }
        }
        let max_offset = total.saturating_sub(height);
        let start = self.offset.min(max_offset);
        let selected_index = self.selected.min(entries.len().saturating_sub(1));
        Derived {
            all,
            entries,
            notice,
            width,
            height,
            rows: RowIndex {
                headers,
                bodies,
                total,
            },
            max_offset,
            start,
            selected_index,
        }
    }

    /// Handles one key, as the viewer's `useInput` handler does. Nothing happens unless
    /// `props.focused`.
    ///
    /// `rendered` is the state as last drawn, and `props` and `layout` are what it was drawn
    /// with. Every key of one stdin chunk is handled before the next draw: the rows, the
    /// selection and the scroll position a key acts on are those of the drawn viewer, while
    /// the query and the folded entries accumulate in `self`.
    pub fn input(
        &mut self,
        rendered: &TranscriptViewerState,
        input: &str,
        key: &Key,
        props: &TranscriptViewerProps<'_>,
        layout: Option<&PanelLayout>,
    ) -> Vec<TranscriptViewerAction> {
        if !props.focused {
            return Vec::new();
        }
        if rendered.searching {
            if key.escape {
                self.searching = false;
                self.query.clear();
            } else if key.return_key {
                self.searching = false;
            } else if key.backspace || key.delete {
                self.query = ubume_text::js::slice(&self.query, 0, -1).to_string();
            } else if !key.ctrl && !key.meta && !input.is_empty() {
                self.query.push_str(input);
            }
            self.selected = 0;
            self.offset = 0;
            return Vec::new();
        }
        if key.escape {
            return vec![TranscriptViewerAction::Back];
        }
        if input == "o" {
            return if props.has_open_native {
                vec![TranscriptViewerAction::OpenNative]
            } else {
                Vec::new()
            };
        }
        if input == "c" {
            return if props.has_continue {
                vec![TranscriptViewerAction::Continue]
            } else {
                Vec::new()
            };
        }
        if input == "/" {
            self.searching = true;
            return Vec::new();
        }
        let derived = rendered.derive(layout);
        let count = derived.entries.len();
        let selected = derived.selected_index;
        // Select an entry and scroll its header into view if needed.
        let select = |this: &mut TranscriptViewerState, index: i64| {
            let next = index.min(count as i64 - 1).max(0) as usize;
            this.selected = next;
            let header = derived.rows.headers.get(next).copied().unwrap_or(0);
            if header < derived.start || header >= derived.start + derived.height {
                this.offset = header;
            }
        };
        // Scroll to a row and select the entry that row belongs to.
        let scroll_to = |this: &mut TranscriptViewerState, row: i64| {
            let next = row.min(derived.max_offset as i64).max(0) as usize;
            this.offset = next;
            if let Some(entry) = derived.rows.entry_of(next) {
                this.selected = entry;
            }
        };
        if key.up_arrow || input == "k" {
            select(self, selected as i64 - 1);
        } else if key.down_arrow || input == "j" {
            select(self, selected as i64 + 1);
        } else if key.page_down {
            scroll_to(self, (derived.start + derived.height) as i64);
        } else if key.page_up {
            scroll_to(self, derived.start as i64 - derived.height as i64);
        } else if key.home {
            self.selected = 0;
            self.offset = 0;
        } else if key.end {
            self.selected = count.saturating_sub(1);
            self.offset = derived.max_offset;
        } else if key.return_key {
            let Some(entry) = derived.entries.get(selected) else {
                return Vec::new();
            };
            if !self.expanded.remove(&entry.id) {
                self.expanded.insert(entry.id.clone());
            }
            let header = derived.rows.headers.get(selected).copied().unwrap_or(0);
            if header < derived.start {
                self.offset = header;
            }
        } else if input == "e" {
            let tools: Vec<&ExternalTranscriptEntry> = derived
                .all
                .iter()
                .filter(|entry| entry.kind == ExternalTranscriptEntryKind::Tool)
                .collect();
            let all_open = tools
                .iter()
                .all(|entry| rendered.expanded.contains(&entry.id));
            for tool in tools {
                if all_open {
                    self.expanded.remove(&tool.id);
                } else {
                    self.expanded.insert(tool.id.clone());
                }
            }
        }
        Vec::new()
    }
}

/// The text of one row of the transcript: a header line or an indented body line.
fn row_text(
    derived: &Derived<'_>,
    props: &TranscriptViewerProps<'_>,
    state: &TranscriptViewerState,
    row: usize,
) -> (usize, bool, String) {
    let entry_index = derived.rows.entry_of(row).unwrap_or(0);
    let header_row = derived.rows.headers[entry_index];
    if row == header_row {
        let entry = derived.entries[entry_index];
        let open = state.expanded.contains(&entry.id);
        let time = entry_time(entry.timestamp.as_deref(), props.zone);
        let tool = if entry.kind == ExternalTranscriptEntryKind::Tool {
            format!(
                " · {}",
                entry.status.map_or("outcome unknown", |status| status.id())
            )
        } else {
            String::new()
        };
        let text = format!(
            "{} {}{}{}",
            if open { "\u{25be}" } else { "\u{25b8}" },
            if time.is_empty() {
                String::new()
            } else {
                format!("{time} · ")
            },
            sanitize_terminal_output(&entry.title),
            tool
        );
        (entry_index, true, text)
    } else {
        let line = &derived.rows.bodies[entry_index][row - header_row - 1];
        (entry_index, false, format!("  {line}"))
    }
}

/// The viewer as a layout element. Draw it in the panel stage.
pub fn view(
    props: &TranscriptViewerProps<'_>,
    state: &TranscriptViewerState,
    theme: &Theme,
    layout: Option<&PanelLayout>,
) -> Element {
    let derived = state.derive(layout);
    let counts = if matches!(state.load, TranscriptLoad::Ready(_)) {
        format!(
            " · {}{} entries",
            derived.entries.len(),
            if state.query.is_empty() {
                String::new()
            } else {
                format!(" of {}", derived.all.len())
            }
        )
    } else {
        String::new()
    };
    let placeholder: Option<(String, ThemeToken)> = match &state.load {
        TranscriptLoad::Loading => Some(("Loading transcript…".to_string(), ThemeToken::TextMuted)),
        TranscriptLoad::Error(message) => Some((
            format!("Could not read this session: {message}"),
            ThemeToken::Error,
        )),
        TranscriptLoad::Ready(_) if derived.entries.is_empty() => Some((
            if state.query.is_empty() {
                "This session has no readable messages."
            } else {
                "No entries match your search."
            }
            .to_string(),
            ThemeToken::TextMuted,
        )),
        TranscriptLoad::Ready(_) => None,
    };

    let mut body = BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .height(derived.height)
        .overflow(Overflow::Hidden);
    match &placeholder {
        Some((text, token)) => {
            body = body.child(
                colored(TextNode::new(sanitize_terminal_output(text)), theme, *token)
                    .wrap(TextWrap::Truncate),
            );
        }
        None => {
            let end = (derived.start + derived.height).min(derived.rows.total);
            for row in derived.start..end {
                let (entry_index, header, text) = row_text(&derived, props, state, row);
                let is_selected = header && entry_index == derived.selected_index;
                let kind = derived.entries[entry_index].kind;
                let token = if is_selected {
                    ThemeToken::Accent
                } else if header {
                    match kind {
                        ExternalTranscriptEntryKind::User => ThemeToken::Prompt,
                        ExternalTranscriptEntryKind::Assistant => ThemeToken::Text,
                        ExternalTranscriptEntryKind::Note => ThemeToken::Info,
                        ExternalTranscriptEntryKind::Tool => ThemeToken::Command,
                    }
                } else if matches!(
                    kind,
                    ExternalTranscriptEntryKind::Tool | ExternalTranscriptEntryKind::Note
                ) {
                    ThemeToken::TextMuted
                } else {
                    ThemeToken::Text
                };
                let shown = if header {
                    format!(
                        "{} {}",
                        if is_selected { "\u{203a}" } else { " " },
                        clamp_visual(&text, derived.width.saturating_sub(2).max(1))
                    )
                } else if text.is_empty() {
                    " ".to_string()
                } else {
                    text
                };
                body = body.child(
                    colored(TextNode::new(shown), theme, token)
                        .bold(header)
                        .wrap(TextWrap::Truncate),
                );
            }
        }
    }

    let footer = if state.searching {
        format!("Search: {}", sanitize_terminal_output(&state.query))
    } else {
        format!(
            "\u{2191}\u{2193} select · Enter expand · e tools · PgUp/PgDn · / search{}{} · Esc back",
            if props.has_open_native {
                format!(" · o open in {}", props.label)
            } else {
                String::new()
            },
            if props.has_continue {
                format!(" · c {}", props.continue_label)
            } else {
                String::new()
            }
        )
    };

    let mut panel = BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .width(Dimension::percent(100))
        .border_style(BorderStyle::Round);
    if let Some(color) = theme.raw(ThemeToken::BorderFocused) {
        panel = panel.border_color(color);
    }
    panel = panel
        .padding_x(1)
        .child(
            colored(
                TextNode::new(sanitize_terminal_output(&format!(
                    "{} · {}",
                    props.label, props.title
                ))),
                theme,
                ThemeToken::Accent,
            )
            .bold(true)
            .wrap(TextWrap::Truncate),
        )
        .child(
            colored(
                TextNode::new(sanitize_terminal_output(&format!(
                    "{} · {}{counts}",
                    props.cwd.unwrap_or("Unknown folder"),
                    props.id.unwrap_or("")
                ))),
                theme,
                ThemeToken::TextDim,
            )
            .wrap(TextWrap::Truncate),
        );
    if let Some(notice) = derived.notice {
        panel = panel.child(
            colored(
                TextNode::new(sanitize_terminal_output(notice)),
                theme,
                ThemeToken::Warning,
            )
            .wrap(TextWrap::Truncate),
        );
    }
    panel
        .child(body)
        .child(colored(TextNode::new(footer), theme, ThemeToken::TextDim).wrap(TextWrap::Truncate))
        .into()
}

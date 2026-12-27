//! The multi-view workbench overlay (`workbench-panel` screen) behind `/queue`, `/transcript`,
//! `/diff` and `/rewind`. [`WorkbenchProps::view`] selects which one is shown.
//!
//! - queue: the queued prompts; edit, remove, reorder, pause, or continue sending.
//! - transcript: tool activity and output ([`inspection_entries`]) as collapsible entries
//!   with search.
//! - diff: the files changed for the whole session (the default) or one turn, from the
//!   checkpoint store; Enter asks for that file's patch and shows it in a scrollable view.
//! - rewind: the previous turns; preview a conversation, file, or combined recovery, then
//!   confirm with Enter.
//!
//! State: the selection, the diff turn (-1 is the whole session), the scroll offset, the
//! search query, the open entries, the loaded patch, the restore preview, the notice line and
//! a `working` flag that blocks input while an operation on the store or the rewind runs.
//! The queue, the checkpoints and the store belong to the application, which also performs the
//! queue actions and the rewind.
//!
//! Work that touches the store is asked for with an action and answered with a named method:
//! [`WorkbenchAction::Preview`] with [`WorkbenchState::previewed`], [`WorkbenchAction::Patch`]
//! with [`WorkbenchState::patched`] and [`WorkbenchAction::Rewind`] with
//! [`WorkbenchState::rewound`]. Each carries a token; an answer for an unknown token is
//! dropped.
//!
//! Keys, while focused (ignored for Ctrl and Meta chords): Up/`k` and Down/`j` select (or
//! scroll a patch or a preview), Page Up and Page Down scroll, Esc closes the preview or the
//! patch first, then the panel. Per view: queue: `e` edit, `d` or Delete remove, `[` `]`
//! reorder, Space pause, `s` or Enter continue and close; rewind: `c`, `f`, `b` (Enter is `b`)
//! preview, Enter again applies; diff: Left and Right change the turn, Enter opens the patch;
//! transcript: Enter toggles, `/` searches (Enter keeps the query, Esc clears it).

use std::collections::HashSet;

use ubume_core::session::types::TimelineEvent;
use ubume_core::session::workbench::{InspectionEntry, QueuedPrompt, inspection_entries};
use ubume_core::time::Zone;
use ubume_core::workspace::checkpoints::{
    CheckpointStore, FileBoundary, FileCheckpoint, RestoreOperation,
};
use ubume_layout::{
    BorderStyle, BoxNode, Dimension, Element, FlexDirection, Overflow, TextNode, TextWrap,
};
use ubume_term::input::Key;
use ubume_text::sanitize::sanitize_terminal_output;
use ubume_text::{js, wrap_plain};

use crate::layout::PanelLayout;
use crate::theme::{Theme, ThemeToken};

/// What the workbench overlay shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkbenchView {
    /// The queued prompts.
    Queue,
    /// Tool activity and output of the session.
    Transcript,
    /// The files changed in the session or one turn.
    Diff,
    /// The previous turns, to rewind to.
    Rewind,
}

impl WorkbenchView {
    /// The view's name as the reference writes it (`queue`, `transcript`, `diff`, `rewind`).
    pub const fn id(self) -> &'static str {
        match self {
            WorkbenchView::Queue => "queue",
            WorkbenchView::Transcript => "transcript",
            WorkbenchView::Diff => "diff",
            WorkbenchView::Rewind => "rewind",
        }
    }
}

/// What can be done to the prompt queue. `Pause` and `Continue` concern the whole queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueAction {
    /// Edit the prompt.
    Edit,
    /// Remove the prompt.
    Remove,
    /// Move the prompt up.
    Up,
    /// Move the prompt down.
    Down,
    /// Pause or resume the queue.
    Pause,
    /// Send the queued prompts.
    Continue,
}

impl QueueAction {
    /// The action's name as the reference writes it.
    pub const fn id(self) -> &'static str {
        match self {
            QueueAction::Edit => "edit",
            QueueAction::Remove => "remove",
            QueueAction::Up => "up",
            QueueAction::Down => "down",
            QueueAction::Pause => "pause",
            QueueAction::Continue => "continue",
        }
    }
}

/// What a rewind restores.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryMode {
    /// Only the conversation.
    Conversation,
    /// Only the files.
    Files,
    /// The conversation and the files.
    Both,
}

impl RecoveryMode {
    /// The mode's name as the reference writes it.
    pub const fn id(self) -> &'static str {
        match self {
            RecoveryMode::Conversation => "conversation",
            RecoveryMode::Files => "files",
            RecoveryMode::Both => "both",
        }
    }
}

/// What the diff view asks of the checkpoint store while it draws.
pub trait ChangedFiles {
    /// The paths whose files differ between two boundaries, sorted.
    fn changed(&self, before: &FileBoundary, after: &FileBoundary) -> Vec<String>;
}

impl ChangedFiles for CheckpointStore {
    fn changed(&self, before: &FileBoundary, after: &FileBoundary) -> Vec<String> {
        CheckpointStore::changed(self, before, after)
    }
}

/// What the workbench is drawn from.
#[derive(Clone, Copy)]
pub struct WorkbenchProps<'a> {
    /// Which view is shown.
    pub view: WorkbenchView,
    /// The timeline events of the transcript view.
    pub events: &'a [TimelineEvent],
    /// The queued prompts.
    pub queue: &'a [QueuedPrompt],
    /// Whether the queue is paused, shown in the title.
    pub paused: bool,
    /// The per-turn file checkpoints, oldest first; used by the diff and rewind views.
    pub checkpoints: &'a [FileCheckpoint],
    /// The session diff's end boundary after a restore; otherwise the last checkpoint's
    /// `after` is used.
    pub restored_file_boundary: Option<&'a FileBoundary>,
    /// The checkpoint store of the diff view, or none when unavailable.
    pub store: Option<&'a dyn ChangedFiles>,
    /// The zone the inspection entries' times are written in.
    pub zone: Zone,
    /// Whether the panel holds keyboard focus; keys are ignored without it.
    pub focused: bool,
}

/// What the workbench asks the application to do.
#[derive(Debug, Clone, PartialEq)]
pub enum WorkbenchAction {
    /// Do something to the queue (`onQueueAction`); `id` names the selected prompt.
    Queue {
        /// What to do.
        action: QueueAction,
        /// The prompt it applies to, when it applies to one.
        id: Option<String>,
    },
    /// Rewind to a checkpoint (`onRewind`); answer with [`WorkbenchState::rewound`].
    Rewind {
        /// Names the request for the answer.
        token: u64,
        /// The checkpoint to rewind to.
        checkpoint: Box<FileCheckpoint>,
        /// What to restore.
        mode: RecoveryMode,
        /// The file operations the preview showed.
        operations: Vec<RestoreOperation>,
    },
    /// Close the panel (`onClose`).
    Close,
    /// Work out what restoring would do (`store.preview`); answer with
    /// [`WorkbenchState::previewed`].
    Preview {
        /// Names the request for the answer.
        token: u64,
        /// The checkpoints from the selected one on.
        checkpoints: Vec<FileCheckpoint>,
    },
    /// Build one file's patch (`store.patch`); answer with [`WorkbenchState::patched`].
    Patch {
        /// Names the request for the answer.
        token: u64,
        /// The files before.
        before: Box<FileBoundary>,
        /// The files after.
        after: Box<FileBoundary>,
        /// The file's path.
        path: String,
    },
}

/// A restore preview shown instead of the list.
#[derive(Debug, Clone, PartialEq)]
struct Preview {
    mode: RecoveryMode,
    checkpoint: FileCheckpoint,
    operations: Vec<RestoreOperation>,
}

/// Work the application was asked to do and has not answered yet.
#[derive(Debug, Clone, PartialEq)]
enum Pending {
    /// A restore preview for this checkpoint and mode.
    Preview(u64, Box<FileCheckpoint>, RecoveryMode),
    /// A rewind.
    Rewind(u64),
    /// A patch.
    Patch(u64),
}

impl Pending {
    fn token(&self) -> u64 {
        match self {
            Pending::Preview(token, ..) | Pending::Rewind(token) | Pending::Patch(token) => *token,
        }
    }
}

/// The panel's own state.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkbenchState {
    index: usize,
    turn: i64,
    offset: usize,
    query: Option<String>,
    searching: bool,
    expanded: HashSet<String>,
    patch: Option<String>,
    notice: String,
    working: bool,
    preview: Option<Preview>,
    pending: Vec<Pending>,
    unavailable: usize,
    next_token: u64,
    last_count: Option<usize>,
}

/// Everything one draw computes from the state and the props.
struct Derived {
    entries: Vec<InspectionEntry>,
    before: Option<FileBoundary>,
    after: Option<FileBoundary>,
    height: usize,
    files: Vec<String>,
    count: usize,
    rows: Vec<String>,
    start: usize,
}

/// The message of a preview with no store.
const NO_STORE: &str = "File recovery is unavailable for this conversation.";

fn colored(text: TextNode, theme: &Theme, token: ThemeToken) -> TextNode {
    match theme.raw(token) {
        Some(color) => text.color(color),
        None => text,
    }
}

/// The wrapped rows of one display line.
fn wrapped(line: &str, width: usize) -> Vec<String> {
    wrap_plain(&sanitize_terminal_output(line), width, None)
}

fn marker(selected: bool) -> &'static str {
    if selected { "\u{203a}" } else { " " }
}

fn triangle(open: bool) -> &'static str {
    if open { "\u{25be}" } else { "\u{25b8}" }
}

impl Default for WorkbenchState {
    fn default() -> Self {
        WorkbenchState::new()
    }
}

impl WorkbenchState {
    /// The state when the panel opens. Call [`WorkbenchState::settle`] after the first draw.
    pub fn new() -> WorkbenchState {
        WorkbenchState {
            index: 0,
            turn: -1,
            offset: 0,
            query: None,
            searching: false,
            expanded: HashSet::new(),
            patch: None,
            notice: String::new(),
            working: false,
            preview: None,
            pending: Vec::new(),
            unavailable: 0,
            next_token: 1,
            last_count: None,
        }
    }

    /// The selected row.
    pub fn index(&self) -> usize {
        self.index
    }

    /// The notice line (empty when there is none).
    pub fn notice(&self) -> &str {
        &self.notice
    }

    /// Whether an operation is running and keys are ignored.
    pub fn working(&self) -> bool {
        self.working
    }

    /// The turn the diff view shows, or -1 for the whole session.
    pub fn turn(&self) -> i64 {
        self.turn
    }

    /// The transcript search, once one was started.
    pub fn query(&self) -> Option<&str> {
        self.query.as_deref()
    }

    /// Whether a search is being typed.
    pub fn searching(&self) -> bool {
        self.searching
    }

    /// The ids of the unfolded transcript entries, sorted.
    pub fn expanded(&self) -> Vec<&str> {
        let mut ids: Vec<&str> = self.expanded.iter().map(String::as_str).collect();
        ids.sort_unstable();
        ids
    }

    /// The patch shown instead of the list.
    pub fn patch(&self) -> Option<&str> {
        self.patch.as_deref()
    }

    /// The restore preview shown instead of the list: what it restores, the checkpoint's id
    /// and how many file operations it has.
    pub fn preview(&self) -> Option<(RecoveryMode, &str, usize)> {
        self.preview.as_ref().map(|preview| {
            let id = preview.checkpoint.id.as_str();
            (preview.mode, id, preview.operations.len())
        })
    }

    /// In a panel drawn with `props` and `layout`: the id (for the diff view the path) of the
    /// highlighted item, the first row shown, and how many items are listed.
    pub fn shown(
        &self,
        props: &WorkbenchProps<'_>,
        layout: Option<&PanelLayout>,
    ) -> (Option<String>, usize, usize) {
        let derived = self.derive(props, layout);
        let at = self.index;
        let selected = match props.view {
            WorkbenchView::Queue => props.queue.get(at).map(|item| item.id.clone()),
            WorkbenchView::Rewind => props.checkpoints.get(at).map(|item| item.id.clone()),
            WorkbenchView::Diff => derived.files.get(at).cloned(),
            WorkbenchView::Transcript => derived.entries.get(at).map(|item| item.id.clone()),
        };
        (selected, derived.start, derived.count)
    }

    fn token(&mut self) -> u64 {
        let token = self.next_token;
        self.next_token += 1;
        token
    }

    fn derive(&self, props: &WorkbenchProps<'_>, layout: Option<&PanelLayout>) -> Derived {
        let width = layout
            .map_or(80, |layout| layout.available_cols)
            .saturating_sub(4)
            .max(1);
        let entries: Vec<InspectionEntry> = inspection_entries(props.events, props.zone)
            .into_iter()
            .filter(|entry| match self.query.as_deref() {
                None | Some("") => true,
                Some(query) => format!("{}\n{}", entry.title, entry.details)
                    .to_lowercase()
                    .contains(&query.to_lowercase()),
            })
            .collect();
        // The diff range: one turn's before and after, or (turn -1) the whole session from
        // the first checkpoint to the restored boundary or the last checkpoint.
        let point = usize::try_from(self.turn)
            .ok()
            .and_then(|turn| props.checkpoints.get(turn));
        let before = point
            .map(|point| point.before.clone())
            .or_else(|| props.checkpoints.first().map(|point| point.before.clone()));
        let after = match point {
            Some(point) => point.after.clone(),
            None if self.turn < 0 => props.restored_file_boundary.cloned().or_else(|| {
                props
                    .checkpoints
                    .last()
                    .and_then(|point| point.after.clone())
            }),
            None => None,
        };
        let skipped = before
            .as_ref()
            .is_some_and(|before| !before.skipped.is_empty());
        let height = layout
            .map_or(20, |layout| layout.available_rows)
            .saturating_sub(5 + usize::from(!self.notice.is_empty()) + usize::from(skipped))
            .max(1);
        let files = match (&before, &after, props.store) {
            (Some(before), Some(after), Some(store)) => store.changed(before, after),
            _ => Vec::new(),
        };
        let count = match props.view {
            WorkbenchView::Queue => props.queue.len(),
            WorkbenchView::Rewind => props.checkpoints.len(),
            WorkbenchView::Diff => files.len(),
            WorkbenchView::Transcript => entries.len(),
        };
        let lines = self.lines(props, &entries, &files, after.is_some());
        let rows: Vec<String> = lines.iter().flat_map(|line| wrapped(line, width)).collect();
        let selected_lines: Vec<String> = if props.view == WorkbenchView::Transcript {
            entries
                .iter()
                .take(self.index)
                .flat_map(|entry| {
                    let open = self.expanded.contains(&entry.id);
                    let mut lines = vec![format!("  {} {}", triangle(open), entry.title)];
                    if open {
                        lines.extend(entry.details.split('\n').map(|line| format!("  {line}")));
                    }
                    lines
                })
                .collect()
        } else {
            lines.iter().take(self.index).cloned().collect()
        };
        // The wrapped row of the selected item, so the list scrolls to keep it visible. A
        // patch and a preview scroll freely by the offset instead.
        let selected_row: usize = selected_lines
            .iter()
            .map(|line| wrapped(line, width).len())
            .sum();
        let start = if self.patch.is_some() || self.preview.is_some() {
            self.offset
        } else {
            self.offset.max((selected_row + 1).saturating_sub(height))
        };
        Derived {
            entries,
            before,
            after,
            height,
            files,
            count,
            rows,
            start,
        }
    }

    fn lines(
        &self,
        props: &WorkbenchProps<'_>,
        entries: &[InspectionEntry],
        files: &[String],
        has_after: bool,
    ) -> Vec<String> {
        if let Some(preview) = &self.preview {
            let mut lines = vec![format!(
                "Restore {} before: {}",
                preview.mode.id(),
                preview.checkpoint.prompt
            )];
            lines.extend(preview.operations.iter().map(|operation| {
                let kind = if operation.target.is_none() {
                    "DELETE"
                } else if operation.current.is_none() {
                    "CREATE"
                } else {
                    "RESTORE"
                };
                format!("{kind} {}", operation.path)
            }));
            lines.push("Press Enter to apply, Esc to cancel.".to_string());
            return lines;
        }
        if let Some(patch) = &self.patch {
            return patch.split('\n').map(str::to_string).collect();
        }
        match props.view {
            WorkbenchView::Queue => {
                if props.queue.is_empty() {
                    vec!["No queued instructions.".to_string()]
                } else {
                    props
                        .queue
                        .iter()
                        .enumerate()
                        .map(|(i, item)| {
                            format!("{} {}. {}", marker(i == self.index), i + 1, item.display)
                        })
                        .collect()
                }
            }
            WorkbenchView::Rewind => {
                if props.checkpoints.is_empty() {
                    vec!["No previous turns.".to_string()]
                } else {
                    props
                        .checkpoints
                        .iter()
                        .enumerate()
                        .map(|(i, item)| {
                            let conversation_only = if item.after.is_some()
                                && item.recovery_invalidated != Some(true)
                            {
                                ""
                            } else {
                                " · conversation only"
                            };
                            format!(
                                "{} Before: {}{conversation_only}",
                                marker(i == self.index),
                                item.prompt
                            )
                        })
                        .collect()
                }
            }
            WorkbenchView::Diff => {
                if files.is_empty() {
                    vec![
                        if has_after {
                            "No supported text-file changes."
                        } else {
                            "No finalized file checkpoint available."
                        }
                        .to_string(),
                    ]
                } else {
                    files
                        .iter()
                        .enumerate()
                        .map(|(i, file)| format!("{} {file}", marker(i == self.index)))
                        .collect()
                }
            }
            WorkbenchView::Transcript => entries
                .iter()
                .enumerate()
                .flat_map(|(i, entry)| {
                    let open = self.expanded.contains(&entry.id);
                    let mut lines = vec![format!(
                        "{} {} {}",
                        marker(i == self.index),
                        triangle(open),
                        entry.title
                    )];
                    if open {
                        lines.extend(entry.details.split('\n').map(|line| format!("  {line}")));
                    }
                    lines
                })
                .collect(),
        }
    }

    /// Runs the effects that follow a draw: the selection is kept inside a list whose length
    /// changed, and a restore preview that cannot be made (no store) fails. Call after every
    /// batch of keys, answer or change of props.
    pub fn settle(
        &mut self,
        props: &WorkbenchProps<'_>,
        layout: Option<&PanelLayout>,
    ) -> Vec<WorkbenchAction> {
        while self.unavailable > 0 {
            self.unavailable -= 1;
            self.notice = NO_STORE.to_string();
            self.working = false;
        }
        let count = self.derive(props, layout).count;
        if self.last_count != Some(count) {
            self.last_count = Some(count);
            self.index = self.index.min(count.saturating_sub(1));
        }
        Vec::new()
    }

    /// Takes in the answer to a [`WorkbenchAction::Preview`]. Call
    /// [`WorkbenchState::settle`] afterwards.
    pub fn previewed(&mut self, token: u64, result: Result<Vec<RestoreOperation>, String>) {
        let Some(position) = self.pending.iter().position(|p| p.token() == token) else {
            return;
        };
        let Pending::Preview(_, checkpoint, mode) = self.pending.remove(position) else {
            return;
        };
        match result {
            Ok(operations) => {
                self.preview = Some(Preview {
                    mode,
                    checkpoint: *checkpoint,
                    operations,
                });
                self.offset = 0;
            }
            Err(message) => self.notice = message,
        }
        self.working = false;
    }

    /// Takes in the answer to a [`WorkbenchAction::Patch`]. Call [`WorkbenchState::settle`]
    /// afterwards.
    pub fn patched(&mut self, token: u64, result: Result<String, String>) {
        let Some(position) = self.pending.iter().position(|p| p.token() == token) else {
            return;
        };
        if !matches!(self.pending.remove(position), Pending::Patch(_)) {
            return;
        }
        match result {
            Ok(text) => {
                self.patch = Some(text);
                self.offset = 0;
            }
            Err(message) => self.notice = message,
        }
        self.working = false;
    }

    /// Takes in the answer to a [`WorkbenchAction::Rewind`]: the panel closes when it
    /// worked, and shows the error and leaves the preview when it did not. Call
    /// [`WorkbenchState::settle`] afterwards.
    pub fn rewound(&mut self, token: u64, result: Result<(), String>) -> Vec<WorkbenchAction> {
        if let Some(position) = self.pending.iter().position(|p| p.token() == token)
            && matches!(self.pending[position], Pending::Rewind(_))
        {
            self.pending.remove(position);
        }
        match result {
            Ok(()) => {
                self.working = false;
                vec![WorkbenchAction::Close]
            }
            Err(message) => {
                self.notice = message;
                self.preview = None;
                self.working = false;
                Vec::new()
            }
        }
    }

    /// Starts a restore preview for the selected checkpoint. A conversation-only rewind
    /// touches no files and is ready at once; file modes ask the store, which the application
    /// answers.
    fn prepare(
        &mut self,
        rendered: &WorkbenchState,
        props: &WorkbenchProps<'_>,
        mode: RecoveryMode,
    ) -> Vec<WorkbenchAction> {
        let Some(checkpoint) = props.checkpoints.get(rendered.index) else {
            return Vec::new();
        };
        self.working = true;
        self.notice.clear();
        if mode == RecoveryMode::Conversation {
            self.preview = Some(Preview {
                mode,
                checkpoint: checkpoint.clone(),
                operations: Vec::new(),
            });
            self.offset = 0;
            self.working = false;
            return Vec::new();
        }
        if props.store.is_none() {
            self.unavailable += 1;
            return Vec::new();
        }
        let token = self.token();
        self.pending
            .push(Pending::Preview(token, Box::new(checkpoint.clone()), mode));
        vec![WorkbenchAction::Preview {
            token,
            checkpoints: props.checkpoints[rendered.index..].to_vec(),
        }]
    }

    /// Handles one key, as the panel's `useInput` handler does. Nothing happens unless
    /// `props.focused`, and Ctrl and Meta chords and every key while an operation runs are
    /// ignored.
    ///
    /// `rendered` is the state as last drawn, and `props` and `layout` are what it was drawn
    /// with. Every key of one stdin chunk is handled before the next draw: the selection, the
    /// list and the scroll bounds a key acts on are those of the drawn panel, while the
    /// scroll offset, the query and the open entries accumulate in `self`.
    pub fn input(
        &mut self,
        rendered: &WorkbenchState,
        input: &str,
        key: &Key,
        props: &WorkbenchProps<'_>,
        layout: Option<&PanelLayout>,
    ) -> Vec<WorkbenchAction> {
        if !props.focused || rendered.working || key.ctrl || key.meta {
            return Vec::new();
        }
        if rendered.searching {
            if key.escape || key.return_key {
                self.searching = false;
                if key.escape {
                    self.query = None;
                }
                return Vec::new();
            }
            if key.backspace {
                self.query =
                    Some(js::slice(self.query.as_deref().unwrap_or(""), 0, -1).to_string());
            } else if !input.is_empty() {
                let mut query = self.query.take().unwrap_or_default();
                query.push_str(input);
                self.query = Some(query);
                self.index = 0;
                self.offset = 0;
            }
            return Vec::new();
        }
        if key.escape {
            if rendered.preview.is_some() {
                self.preview = None;
                self.offset = 0;
                return Vec::new();
            }
            if rendered.patch.is_some() {
                self.patch = None;
                self.offset = 0;
                return Vec::new();
            }
            return vec![WorkbenchAction::Close];
        }
        if let Some(preview) = &rendered.preview
            && key.return_key
        {
            self.working = true;
            let token = self.token();
            self.pending.push(Pending::Rewind(token));
            return vec![WorkbenchAction::Rewind {
                token,
                checkpoint: Box::new(preview.checkpoint.clone()),
                mode: preview.mode,
                operations: preview.operations.clone(),
            }];
        }
        let derived = rendered.derive(props, layout);
        let viewing = rendered.patch.is_some() || rendered.preview.is_some();
        if key.page_down || key.page_up || (viewing && (key.down_arrow || key.up_arrow)) {
            let backwards = key.page_up || key.up_arrow;
            let step = if key.page_up || key.page_down {
                derived.height as i64
            } else {
                1
            };
            let limit = derived.rows.len().saturating_sub(derived.height) as i64;
            let next = self.offset as i64 + if backwards { -step } else { step };
            self.offset = next.min(limit).max(0) as usize;
            return Vec::new();
        }
        if viewing {
            return Vec::new();
        }
        if key.up_arrow || input == "k" {
            self.index = self.index.saturating_sub(1);
            self.offset = 0;
            return Vec::new();
        }
        if key.down_arrow || input == "j" {
            self.index = (self.index + 1).min(derived.count.saturating_sub(1));
            self.offset = 0;
            return Vec::new();
        }
        match props.view {
            WorkbenchView::Queue => {
                let id = props.queue.get(rendered.index).map(|item| item.id.clone());
                let queue = |action| {
                    vec![WorkbenchAction::Queue {
                        action,
                        id: id.clone(),
                    }]
                };
                if input == "e" {
                    return queue(QueueAction::Edit);
                } else if input == "d" || key.delete {
                    return queue(QueueAction::Remove);
                } else if input == "[" {
                    return queue(QueueAction::Up);
                } else if input == "]" {
                    return queue(QueueAction::Down);
                } else if input == " " {
                    return vec![WorkbenchAction::Queue {
                        action: QueueAction::Pause,
                        id: None,
                    }];
                } else if input == "s" || key.return_key {
                    return vec![
                        WorkbenchAction::Queue {
                            action: QueueAction::Continue,
                            id: None,
                        },
                        WorkbenchAction::Close,
                    ];
                }
            }
            WorkbenchView::Rewind => {
                if input == "c" {
                    return self.prepare(rendered, props, RecoveryMode::Conversation);
                } else if input == "f" {
                    return self.prepare(rendered, props, RecoveryMode::Files);
                } else if input == "b" || key.return_key {
                    return self.prepare(rendered, props, RecoveryMode::Both);
                }
            }
            WorkbenchView::Diff => {
                if key.left_arrow || key.right_arrow {
                    let next = self.turn + if key.left_arrow { -1 } else { 1 };
                    self.turn = next.min(props.checkpoints.len() as i64 - 1).max(-1);
                    self.index = 0;
                    self.offset = 0;
                } else if key.return_key
                    && props.store.is_some()
                    && let (Some(before), Some(after), Some(path)) = (
                        derived.before.as_ref(),
                        derived.after.as_ref(),
                        derived.files.get(rendered.index),
                    )
                {
                    self.working = true;
                    let token = self.token();
                    self.pending.push(Pending::Patch(token));
                    return vec![WorkbenchAction::Patch {
                        token,
                        before: Box::new(before.clone()),
                        after: Box::new(after.clone()),
                        path: path.clone(),
                    }];
                }
            }
            WorkbenchView::Transcript => {
                if input == "/" {
                    self.query = Some(String::new());
                    self.searching = true;
                    self.index = 0;
                    return Vec::new();
                }
                if key.return_key
                    && let Some(entry) = derived.entries.get(rendered.index)
                    && !self.expanded.remove(&entry.id)
                {
                    self.expanded.insert(entry.id.clone());
                }
            }
        }
        Vec::new()
    }
}

/// The panel as a layout element. Draw it in the panel stage.
pub fn view(
    props: &WorkbenchProps<'_>,
    state: &WorkbenchState,
    theme: &Theme,
    layout: Option<&PanelLayout>,
) -> Element {
    let derived = state.derive(props, layout);
    let hint = match props.view {
        WorkbenchView::Queue => "e edit · d remove · [/] reorder · Space pause · s continue",
        WorkbenchView::Rewind => "c conversation · f files · b both · Enter preview",
        WorkbenchView::Diff => {
            "\u{2190}/\u{2192} session/turn · \u{2191}\u{2193} file · Enter patch"
        }
        WorkbenchView::Transcript => "\u{2191}\u{2193} select · Enter expand · / search",
    };
    let mut title = props.view.id().to_uppercase();
    match props.view {
        WorkbenchView::Queue => title.push_str(if props.paused {
            " · paused"
        } else {
            " · active"
        }),
        WorkbenchView::Diff => {
            if state.turn < 0 {
                title.push_str(" · Session");
            } else {
                title.push_str(&format!(" · Turn {}", state.turn + 1));
            }
        }
        _ => {}
    }
    if state.working {
        title.push_str(" · working…");
    }

    let mut body = BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .height(derived.height)
        .overflow(Overflow::Hidden);
    for row in derived.rows.iter().skip(derived.start).take(derived.height) {
        let token = if row.starts_with('+') {
            ThemeToken::Success
        } else if row.starts_with('-') {
            ThemeToken::Error
        } else {
            ThemeToken::Text
        };
        body = body.child(colored(
            TextNode::new(if row.is_empty() { " " } else { row.as_str() }),
            theme,
            token,
        ));
    }

    let mut panel = BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .width(Dimension::percent(100))
        .border_style(BorderStyle::Round);
    if let Some(color) = theme.raw(ThemeToken::BorderFocused) {
        panel = panel.border_color(color);
    }
    panel = panel
        .padding_x(1)
        .child(colored(TextNode::new(title), theme, ThemeToken::Accent).bold(true))
        .child(body);
    if !state.notice.is_empty() {
        panel = panel.child(
            BoxNode::new().height(1).overflow(Overflow::Hidden).child(
                colored(
                    TextNode::new(sanitize_terminal_output(&state.notice)),
                    theme,
                    ThemeToken::Error,
                )
                .wrap(TextWrap::Truncate),
            ),
        );
    }
    if let Some(before) = derived
        .before
        .as_ref()
        .filter(|before| !before.skipped.is_empty())
    {
        panel = panel.child(
            colored(
                TextNode::new(format!(
                    "Unsupported files omitted: {}",
                    before.skipped.len()
                )),
                theme,
                ThemeToken::TextDim,
            )
            .wrap(TextWrap::Truncate),
        );
    }
    let footer = match &state.query {
        Some(query) => format!("Search: {query} · PgUp/PgDn scroll · Esc close"),
        None => format!("{hint} · PgUp/PgDn scroll · Esc close"),
    };
    panel
        .child(colored(TextNode::new(footer), theme, ThemeToken::TextDim))
        .into()
}

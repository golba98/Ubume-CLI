//! The composer's input controller: everything the composer view draws from (viewport,
//! suggestions, status line, footer) and the handling of keys while the composer has focus.
//!
//! In order of a key press:
//! 1. Raw terminal reads ([`ComposerState::on_raw_chunk`]) recover shortcuts and mouse reports
//!    the key decoder mangles, and the raw delete byte (Backspace or Delete).
//! 2. [`composer_keymap`] turns the key into one action.
//! 3. [`ComposerState::key`] performs it: global shortcuts and modal states first, then a
//!    pending Ctrl+X chord, then commands and edits. Text edits are the pure functions of
//!    [`super::composer_editing`], Ctrl+R is [`super::history_search`], and typed or pasted
//!    text goes through the [`PasteAssembler`].
//!
//! The draft (`value` and `cursor`) belongs to the application, which passes it in the props
//! and receives every edit as [`ComposerRequest::ChangeInput`]. The controller keeps its own
//! copy of the draft that every edit updates at once, so the keys of one terminal read build
//! on each other before the application draws again. Everything else a key handler reads is
//! as it was at the last drawing: the props, and the controller's own drawn state (suggestion
//! index, history search, file list). Its changes take effect at [`ComposerState::commit`],
//! which the application calls after each drawing; `commit` also runs what the reference
//! runs after a render (resetting the suggestion index, keeping the scroll row, arming the
//! file-list debounce and the run timer).
//!
//! Nothing here owns a timer, a thread or a clock. The paste-burst settle time, the run timer,
//! the file-list debounce and the status animation are deadlines: the application asks for
//! [`ComposerState::next_deadline`] and calls [`ComposerState::poll`] when it has passed.
//! Listing the workspace's files touches the disk, so the controller asks for it with
//! [`ComposerRequest::ListWorkspaceFiles`] and takes the answer in
//! [`ComposerState::receive_workspace_files`], dropping answers that arrive after the `@`
//! query changed.

use ubume_core::clock::Millis;
use ubume_core::perf::debug_log::StdinDebugState;
use ubume_core::perf::{Channel, bench_trace, render_debug};
use ubume_core::workspace::workspace_files::fuzzy_files;
use ubume_json::{Object, Value};
use ubume_term::input::raw_stdin_signals::{
    RawStdinSignalSpec, RawStdinSignals, is_mouse_report_sequence,
};
use ubume_text::clamp_visual;

use super::composer_editing::{
    DraftState, SubmitContext, SubmitResolution, complete_slash_command, delete_draft_backward,
    delete_draft_forward, insert_file_token, kill_draft_text, move_draft_left, move_draft_right,
    resolve_submit,
};
use super::composer_keymap::{
    CTRL_ALT_P_ESCAPE_SEQUENCE, CTRL_M_ESCAPE_SEQUENCE, ComposerAction, ComposerKeyContext,
    DeleteIntent, Key, composer_keymap, is_backtab_sequence, resolve_delete_intent_from_raw_input,
};
use super::composer_model::{
    BottomComposerProps, CommandSuggestionState, ComposerGeometry, ComposerPersona,
    StatusLineParams, TokenBarDisplay, composer_geometry, file_query_before,
    get_command_suggestion_state, get_composer_persona, get_external_cli_label, get_placeholder,
    get_token_bar_display, get_visible_composer_status_line, text_before_cursor, ui_state_kind,
};
use super::history_search::{HistorySearchState, HistorySearchStep, step_history_search};
use super::paste_assembler::{PasteAssembler, PasteOutput};
use crate::chrome::status_indicators::{
    AnimatedStatusTextProps, SPINNER_FRAME_MS, StatusAnimation, StatusAnimationStyle, ticks_after,
};
use crate::input::input_buffer::{
    COMPOSER_ROW_CHROME, ComposerRowLayout, InputUndo, InputViewport, InputViewportParams,
    create_input_viewport, get_composer_row_layout, insert_input_text, line_boundary,
    normalize_cursor_offset, normalize_input_text, search_history, vertical_cursor, word_boundary,
};
use crate::input::pasted_content::{AtomicTokenIds, is_large_paste};
use crate::layout::LayoutMode;
use crate::theme::Theme;

/// How long the composer waits after the `@` query changes before it asks for the file list.
pub const FILE_LIST_DEBOUNCE_MS: Millis = 100.0;

/// How often the run timer of a starting provider ticks.
pub const RUN_ELAPSED_TICK_MS: Millis = 1_000.0;

/// What the composer asks the application to do, in the order the reference calls its
/// callbacks. The application acts on those it has a handler for and ignores the others, as
/// the reference skips a callback it was not given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposerRequest {
    /// The draft changed (`onChangeInput`). Both are normalized; the cursor is a UTF-16
    /// offset.
    ChangeInput {
        /// The new draft.
        value: String,
        /// The new cursor.
        cursor: usize,
    },
    /// A large paste became the chip `label`; keep `content` for it (`onRegisterPaste`).
    RegisterPaste {
        /// The chip token inserted into the draft.
        label: String,
        /// The pasted text.
        content: String,
    },
    /// Ctrl+V: attach the clipboard image (`onPasteImage`).
    PasteImage,
    /// Enter on a draft to send (`onSubmit`).
    Submit,
    /// Ctrl+C (`onInterrupt`).
    Interrupt,
    /// Ctrl+L (`onRedraw`).
    Redraw,
    /// Ctrl+T: open the transcript (`onTranscript`).
    Transcript,
    /// Ctrl+G: edit the draft in an external editor (`onExternalEditor`).
    ExternalEditor,
    /// Ctrl+X Ctrl+S or Ctrl+Enter: send the queue now (`onSendNow`).
    SendNow,
    /// A file was attached as the chip `token` (`onRegisterFile`).
    RegisterFile {
        /// The chip token inserted into the draft.
        token: String,
        /// The workspace-relative path.
        path: String,
    },
    /// Escape (`onCancel`).
    Cancel,
    /// Up on the first row: the previous prompt (`onHistoryUp`).
    HistoryUp,
    /// Down on the last row: the next prompt (`onHistoryDown`).
    HistoryDown,
    /// Ctrl+Alt+P (`onOpenProviderPicker`).
    OpenProviderPicker,
    /// Ctrl+O, Alt+P or the kitty Ctrl+M (`onOpenModelPicker`).
    OpenModelPicker,
    /// Shift+Tab (`onCycleMode`).
    CycleMode,
    /// Ctrl+Q (`onQuit`).
    Quit,
    /// List the files of `root` and give the result to
    /// [`ComposerState::receive_workspace_files`] with this `request` number.
    ListWorkspaceFiles {
        /// The workspace root.
        root: String,
        /// Identifies the listing; an answer for an older number is dropped.
        request: u64,
    },
}

/// What a key handler reads at the moment the key arrives rather than from the last drawing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ComposerLive {
    /// The wall clock (`Date.now()`), in milliseconds.
    pub now: Millis,
    /// A tool approval holds the keyboard (`inputBlocked.current`).
    pub input_blocked: bool,
    /// The terminal input's state, for the input trace.
    pub stdin: StdinDebugState,
}

impl ComposerLive {
    /// Nothing blocks the input; the terminal state is unknown.
    pub fn at(now: Millis) -> ComposerLive {
        ComposerLive {
            now,
            input_blocked: false,
            stdin: StdinDebugState::default(),
        }
    }
}

/// The raw-input signals the composer watches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RawSignal {
    /// Swallow the printable fragments of a mouse report.
    Mouse,
    /// Shift+Tab variants: cycle the mode.
    Backtab,
    /// Ctrl+M as the kitty protocol sends it: the model picker.
    CtrlM,
    /// Ctrl+Alt+P: the provider picker.
    CtrlAltP,
}

fn is_ctrl_m(raw: &str) -> bool {
    CTRL_M_ESCAPE_SEQUENCE.is_match(raw)
}

fn is_ctrl_alt_p(raw: &str) -> bool {
    CTRL_ALT_P_ESCAPE_SEQUENCE.is_match(raw)
}

fn raw_signals() -> RawStdinSignals<RawSignal> {
    RawStdinSignals::new(&[
        (
            RawSignal::Mouse,
            RawStdinSignalSpec {
                matches: is_mouse_report_sequence,
                hold_ms: 32.0,
            },
        ),
        (
            RawSignal::Backtab,
            RawStdinSignalSpec {
                matches: is_backtab_sequence,
                hold_ms: 64.0,
            },
        ),
        (
            RawSignal::CtrlM,
            RawStdinSignalSpec {
                matches: is_ctrl_m,
                hold_ms: 64.0,
            },
        ),
        (
            RawSignal::CtrlAltP,
            RawStdinSignalSpec {
                matches: is_ctrl_alt_p,
                hold_ms: 64.0,
            },
        ),
    ])
}

/// One piece of the composer's own state, as last drawn and as it will be drawn next.
#[derive(Debug, Clone, PartialEq)]
struct Slot<T> {
    drawn: T,
    next: Option<T>,
}

impl<T: Clone + PartialEq> Slot<T> {
    fn new(value: T) -> Slot<T> {
        Slot {
            drawn: value,
            next: None,
        }
    }

    /// What handlers read: the value at the last drawing.
    fn get(&self) -> &T {
        &self.drawn
    }

    /// The value with every change so far.
    fn latest(&self) -> &T {
        self.next.as_ref().unwrap_or(&self.drawn)
    }

    fn set(&mut self, value: T) {
        self.next = Some(value);
    }

    fn update(&mut self, change: impl FnOnce(&T) -> T) {
        let value = change(self.latest());
        self.set(value);
    }

    fn pending(&self) -> bool {
        self.next.as_ref().is_some_and(|next| *next != self.drawn)
    }

    fn commit(&mut self) {
        if let Some(next) = self.next.take() {
            self.drawn = next;
        }
    }
}

/// The values the reference keeps in `useState`.
#[derive(Debug, Clone, PartialEq)]
struct Values<'a> {
    selected_index: usize,
    scroll_row: usize,
    search_query: Option<&'a str>,
    file_paths: &'a [String],
    dismissed_file: Option<&'a str>,
    run_elapsed_seconds: f64,
}

/// The dependencies of the effects that run after a drawing, as of the last one.
#[derive(Debug, Clone, PartialEq)]
struct EffectDeps {
    focused: bool,
    file_query: Option<String>,
    workspace_root: Option<String>,
    kind: &'static str,
    permission_pending: bool,
    value: String,
    cursor: usize,
}

/// A timer of the composer: when it fires, and its place in the order timers were set, which
/// breaks ties as the reference's timer queue does.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Timer {
    due: Millis,
    order: u64,
}

/// What the render reads, derived from the props and one set of state values.
#[derive(Debug, Clone)]
struct Derived {
    persona: ComposerPersona,
    allow_commands: bool,
    file_query: Option<String>,
    file_suggestions: Vec<String>,
    command: CommandSuggestionState,
    row_layout: ComposerRowLayout,
}

fn derive(props: &BottomComposerProps, values: &Values<'_>) -> Derived {
    let persona = get_composer_persona(&props.ui_state);
    let allow_commands = persona != ComposerPersona::Answer;
    let file_query =
        file_query_before(text_before_cursor(&props.value, props.cursor)).map(str::to_string);
    let file_suggestions = match &file_query {
        Some(query) if values.dismissed_file != Some(dismiss_key(props).as_str()) => {
            fuzzy_files(values.file_paths, query)
        }
        _ => Vec::new(),
    };
    Derived {
        persona,
        allow_commands,
        file_query,
        file_suggestions,
        command: get_command_suggestion_state(&props.value, allow_commands),
        row_layout: get_composer_row_layout(props.width),
    }
}

/// `${value}:${cursor}`: the draft a dismissed file list belongs to.
fn dismiss_key(props: &BottomComposerProps) -> String {
    format!("{}:{}", props.value, props.cursor)
}

fn status_line(props: &BottomComposerProps, values: &Values<'_>, allow_commands: bool) -> String {
    get_visible_composer_status_line(&StatusLineParams {
        ui_state: &props.ui_state,
        interrupt_hint: props.interrupt_hint,
        value: &props.value,
        allow_commands,
        active_provider_id: Some(&props.active_provider_id),
        run_elapsed_seconds: Some(values.run_elapsed_seconds),
        external_cli_status: props.external_cli_status,
    })
}

/// Everything the composer view draws, computed from the props and the controller's state
/// (the reference hook's return value).
#[derive(Debug, Clone)]
pub struct ComposerViewModel<'t> {
    /// Which rows fit.
    pub geometry: ComposerGeometry,
    /// The theme the composer's own parts use.
    pub theme: &'t Theme,
    /// The persona for the run state.
    pub persona: ComposerPersona,
    /// The `@` query before the cursor, if any.
    pub file_query: Option<String>,
    /// The slash-command suggestions.
    pub command_suggestion_state: CommandSuggestionState,
    /// The layout mode.
    pub layout_mode: LayoutMode,
    /// The composer has the keyboard.
    pub is_focused: bool,
    /// The open history search's query.
    pub search_query: Option<String>,
    /// The files matching the `@` query, unless the list was dismissed.
    pub file_suggestions: Vec<String>,
    /// The highlighted suggestion.
    pub selected_index: usize,
    /// The prompt glyph.
    pub prompt_prefix: &'static str,
    /// The editable width of a draft row.
    pub prompt_width: usize,
    /// The row's body, prompt and editor widths.
    pub row_layout: ComposerRowLayout,
    /// The status row's text, empty when hidden.
    pub raw_status_line: String,
    /// The status line is not empty.
    pub show_status_line: bool,
    /// The status row is drawn.
    pub show_transient_status_row: bool,
    /// The visible draft rows and the cursor.
    pub prompt_viewport: InputViewport,
    /// The placeholder of an empty draft, cut to the row.
    pub placeholder_text: String,
    /// The slash-command list takes Tab, → and Enter.
    pub show_suggestions: bool,
    /// The suggestion row's text.
    pub suggestion_text: String,
    /// The context meter.
    pub token_display: TokenBarDisplay,
    /// The footer's runtime label.
    pub footer_runtime_display: String,
    /// Answering a question: the prompt box is drawn in the warning color.
    pub is_answer_mode: bool,
}

/// The theme the composer draws with: the named built-in theme, or `inherited` (the theme the
/// composer is drawn inside) for `custom` and unknown names.
pub fn resolve_composer_theme<'t>(theme_name: &str, inherited: &'t Theme) -> &'t Theme {
    if theme_name == "custom" {
        return inherited;
    }
    Theme::built_in(theme_name).unwrap_or(inherited)
}

/// The props of the status label in the status row.
pub fn status_text_props<'a>(
    props: &BottomComposerProps,
    persona: ComposerPersona,
    raw_status_line: &'a str,
) -> AnimatedStatusTextProps<'a> {
    AnimatedStatusTextProps {
        base_text: raw_status_line,
        is_active: props.interrupt_hint.is_none()
            && persona == ComposerPersona::Busy
            && props.show_busy_loader,
        is_error: persona == ComposerPersona::Error,
        animation_frame: None,
        animation_style: StatusAnimationStyle::Flow,
    }
}

/// Whether the status row shows the spinner: a provider tool is starting.
fn shows_spinner(props: &BottomComposerProps) -> bool {
    get_external_cli_label(&props.active_provider_id).is_some()
        && ui_state_kind(&props.ui_state) == "THINKING"
}

/// The composer's input state: the controller's draft copy, edit history, kill ring, chord,
/// history search, suggestion index, file list, timers and raw-input signals.
#[derive(Debug, Clone)]
pub struct ComposerState {
    selected_index: Slot<usize>,
    scroll_row: Slot<usize>,
    search_query: Slot<Option<String>>,
    search_offset: Slot<usize>,
    file_paths: Slot<Vec<String>>,
    dismissed_file: Slot<Option<String>>,
    run_elapsed_seconds: Slot<f64>,

    undo: InputUndo,
    kill_text: String,
    desired_column: Option<usize>,
    chord: bool,
    search_original: DraftState,
    value_ref: String,
    cursor_ref: usize,
    last_props_value: String,
    last_props_cursor: usize,
    delete_intent: Option<DeleteIntent>,
    signals: RawStdinSignals<RawSignal>,
    paste: PasteAssembler,

    effects: Option<EffectDeps>,
    timer_order: u64,
    paste_timer: Option<Timer>,
    elapsed_timer: Option<Timer>,
    file_timer: Option<Timer>,
    file_request: u64,
    file_root: String,

    status_mounted: bool,
    status_animation: StatusAnimation,
    spinner_since: Option<Millis>,
    render_watch: render_debug::RenderWatch,
    lifecycle_fields: Option<Object>,
}

impl ComposerState {
    /// A composer mounted with `props`: its draft copy starts as the props' draft. Call
    /// [`ComposerState::commit`] after the first drawing.
    pub fn new(props: &BottomComposerProps) -> ComposerState {
        ComposerState {
            selected_index: Slot::new(0),
            scroll_row: Slot::new(0),
            search_query: Slot::new(None),
            search_offset: Slot::new(0),
            file_paths: Slot::new(Vec::new()),
            dismissed_file: Slot::new(None),
            run_elapsed_seconds: Slot::new(0.0),
            undo: InputUndo::new(),
            kill_text: String::new(),
            desired_column: None,
            chord: false,
            search_original: DraftState::default(),
            value_ref: props.value.clone(),
            cursor_ref: props.cursor,
            last_props_value: props.value.clone(),
            last_props_cursor: props.cursor,
            delete_intent: None,
            signals: raw_signals(),
            paste: PasteAssembler::new(),
            effects: None,
            timer_order: 0,
            paste_timer: None,
            elapsed_timer: None,
            file_timer: None,
            file_request: 0,
            file_root: String::new(),
            status_mounted: false,
            status_animation: StatusAnimation::new(),
            spinner_since: None,
            render_watch: render_debug::RenderWatch::new(),
            lifecycle_fields: None,
        }
    }

    fn values(&self, latest: bool) -> Values<'_> {
        if latest {
            Values {
                selected_index: *self.selected_index.latest(),
                scroll_row: *self.scroll_row.latest(),
                search_query: self.search_query.latest().as_deref(),
                file_paths: self.file_paths.latest(),
                dismissed_file: self.dismissed_file.latest().as_deref(),
                run_elapsed_seconds: *self.run_elapsed_seconds.latest(),
            }
        } else {
            Values {
                selected_index: *self.selected_index.get(),
                scroll_row: *self.scroll_row.get(),
                search_query: self.search_query.get().as_deref(),
                file_paths: self.file_paths.get(),
                dismissed_file: self.dismissed_file.get().as_deref(),
                run_elapsed_seconds: *self.run_elapsed_seconds.get(),
            }
        }
    }

    fn next_order(&mut self) -> u64 {
        self.timer_order += 1;
        self.timer_order
    }

    /// The draft as the controller sees it: the props' draft plus every edit since.
    pub fn draft(&self) -> DraftState {
        DraftState {
            value: self.value_ref.clone(),
            cursor: self.cursor_ref,
        }
    }

    /// The open history search's query, as it will be drawn next.
    pub fn search_query(&self) -> Option<&str> {
        self.search_query.latest().as_deref()
    }

    /// Whether a change of the controller's own state waits to be drawn.
    pub fn needs_draw(&self) -> bool {
        self.selected_index.pending()
            || self.scroll_row.pending()
            || self.search_query.pending()
            || self.search_offset.pending()
            || self.file_paths.pending()
            || self.dismissed_file.pending()
            || self.run_elapsed_seconds.pending()
    }

    /// Everything the view draws for `props`, with the state as it will be drawn next.
    /// `inherited` is the theme the composer is drawn inside.
    pub fn view_model<'t>(
        &self,
        props: &BottomComposerProps,
        inherited: &'t Theme,
    ) -> ComposerViewModel<'t> {
        build_view_model(props, &self.values(true), inherited)
    }

    // ─── Raw input ───────────────────────────────────────────────────────────────────────

    /// Takes one raw chunk of terminal input read at `now`, before its keys are handled (the
    /// reference's listener on the input stream). Runs whether or not the composer has focus.
    pub fn on_raw_chunk(&mut self, raw: &str, now: Millis) {
        self.signals.on_raw_chunk(raw, now);
        if let Some(intent) = resolve_delete_intent_from_raw_input(raw) {
            self.delete_intent = Some(intent);
        }
    }

    // ─── Edits ───────────────────────────────────────────────────────────────────────────

    fn commit_input_change(
        &mut self,
        next_value: &str,
        next_cursor: usize,
        now: Millis,
        out: &mut Vec<ComposerRequest>,
    ) {
        let value = normalize_input_text(next_value);
        let cursor = normalize_cursor_offset(&value, next_cursor);
        let before = DraftState {
            value: std::mem::take(&mut self.value_ref),
            cursor: self.cursor_ref,
        };
        let after = DraftState {
            value: value.clone(),
            cursor,
        };
        self.undo.record(&before, &after, now);
        self.value_ref = value.clone();
        self.cursor_ref = cursor;
        self.last_props_value = value.clone();
        self.last_props_cursor = cursor;
        out.push(ComposerRequest::ChangeInput { value, cursor });
    }

    fn insert_text(&mut self, text: &str, now: Millis, out: &mut Vec<ComposerRequest>) {
        if text.is_empty() {
            return;
        }
        let next = insert_input_text(&self.value_ref, self.cursor_ref, text);
        self.commit_input_change(&next.value, next.cursor_offset, now, out);
    }

    fn insert_paste(
        &mut self,
        text: &str,
        now: Millis,
        ids: &mut AtomicTokenIds,
        out: &mut Vec<ComposerRequest>,
    ) {
        let pasted = normalize_input_text(text);
        if is_large_paste(&pasted) {
            let label = ids.create_pasted_content_token(&pasted);
            out.push(ComposerRequest::RegisterPaste {
                label: label.clone(),
                content: pasted,
            });
            self.insert_text(&label, now, out);
            return;
        }
        self.insert_text(&pasted, now, out);
    }

    /// Hands reassembled input to the draft, if the composer takes input as last drawn.
    fn sink(
        &mut self,
        outputs: Vec<PasteOutput>,
        props: &BottomComposerProps,
        live: ComposerLive,
        ids: &mut AtomicTokenIds,
        out: &mut Vec<ComposerRequest>,
    ) {
        for output in outputs {
            if !(props.input_enabled && !live.input_blocked && props.focused) {
                continue;
            }
            match output {
                PasteOutput::Text(text) => self.insert_text(&text, live.now, out),
                PasteOutput::Paste(text) => self.insert_paste(&text, live.now, ids, out),
            }
        }
    }

    fn feed_paste(
        &mut self,
        input: &str,
        props: &BottomComposerProps,
        live: ComposerLive,
        ids: &mut AtomicTokenIds,
        out: &mut Vec<ComposerRequest>,
    ) {
        let before = self.paste.deadline();
        let outputs = self.paste.feed(input, live.now);
        let after = self.paste.deadline();
        if after != before {
            self.paste_timer = after.map(|due| Timer {
                due,
                order: self.next_order(),
            });
        }
        self.sink(outputs, props, live, ids, out);
    }

    // ─── Keys ────────────────────────────────────────────────────────────────────────────

    /// Handles one key, as the reference's input handler does. `props` are the props of the
    /// last drawing; `live` what is read at the moment of the key. Returns the requests in
    /// the order the reference makes its callbacks.
    ///
    /// Nothing happens unless the composer had the focus and took input at the last drawing.
    pub fn key(
        &mut self,
        props: &BottomComposerProps,
        input: &str,
        key: &Key,
        live: ComposerLive,
        ids: &mut AtomicTokenIds,
    ) -> Vec<ComposerRequest> {
        let mut out = Vec::new();
        if !(props.focused && props.input_enabled) || live.input_blocked {
            return out;
        }
        let now = live.now;
        let drawn = self.values(false);
        let derived = derive(props, &drawn);
        let search_query = drawn.search_query.map(str::to_string);
        let selected_index = drawn.selected_index;
        let search_offset = *self.search_offset.get();
        let show_suggestions = derived.command.show_suggestions;
        let suggestions = derived.command.suggestions.clone();
        let action = composer_keymap(
            input,
            key,
            &ComposerKeyContext {
                mouse_event: self.signals.is_active(RawSignal::Mouse, now),
                backtab_event: self.signals.is_active(RawSignal::Backtab, now),
                ctrl_m_event: self.signals.is_active(RawSignal::CtrlM, now),
                ctrl_alt_p_event: self.signals.is_active(RawSignal::CtrlAltP, now),
                search_query: search_query.as_deref(),
                file_suggestion_count: derived.file_suggestions.len(),
                file_query: derived.file_query.as_deref(),
                show_suggestions,
                suggestion_count: suggestions.len(),
                chord: self.chord,
            },
        );

        // Phase 1: global shortcuts and modal states. These never consume a pending chord.
        match action {
            ComposerAction::Ignore => return out,
            ComposerAction::RawCycleMode => {
                self.signals.consume(RawSignal::Backtab);
                out.push(ComposerRequest::CycleMode);
                return out;
            }
            ComposerAction::CycleMode => {
                out.push(ComposerRequest::CycleMode);
                return out;
            }
            ComposerAction::RawModelPicker => {
                self.signals.consume(RawSignal::CtrlM);
                let focused = props.focused;
                let allow_commands = derived.allow_commands;
                let stdin = live.stdin;
                ubume_core::perf::trace(Channel::Input, "model_picker_shortcut_received", || {
                    let mut fields = Object::new();
                    fields.insert("handler".into(), Value::from("BottomComposer.useInput"));
                    fields.insert("source".into(), Value::from("ctrl-m-csi-u"));
                    fields.insert("allowCommands".into(), Value::from(allow_commands));
                    fields.insert("isFocused".into(), Value::from(focused));
                    fields.insert("stdin".into(), Value::Object(stdin.fields()));
                    fields
                });
                out.push(ComposerRequest::OpenModelPicker);
                return out;
            }
            ComposerAction::RawProviderPicker => {
                self.signals.consume(RawSignal::CtrlAltP);
                if derived.allow_commands {
                    out.push(ComposerRequest::OpenProviderPicker);
                }
                return out;
            }
            ComposerAction::Quit => {
                out.push(ComposerRequest::Quit);
                return out;
            }
            ComposerAction::Interrupt => {
                out.push(ComposerRequest::Interrupt);
                return out;
            }
            ComposerAction::Redraw => {
                out.push(ComposerRequest::Redraw);
                return out;
            }
            ComposerAction::HistorySearch => {
                if let Some(query) = search_query.clone() {
                    let step = step_history_search(
                        &HistorySearchState {
                            query,
                            offset: search_offset,
                        },
                        input,
                        key,
                        &props.history,
                    );
                    match step {
                        HistorySearchStep::Cancel => {
                            let original = self.search_original.clone();
                            self.commit_input_change(
                                &original.value,
                                original.cursor,
                                now,
                                &mut out,
                            );
                            self.search_query.set(None);
                        }
                        HistorySearchStep::Accept => self.search_query.set(None),
                        HistorySearchStep::Update { state, found } => {
                            self.search_query.set(Some(state.query));
                            self.search_offset.set(state.offset);
                            if let Some(found) = found {
                                let cursor = ubume_text::js::utf16_len(&found);
                                self.commit_input_change(&found, cursor, now, &mut out);
                            }
                        }
                        HistorySearchStep::Ignore => {}
                    }
                    return out;
                }
            }
            ComposerAction::DismissFiles => {
                self.dismissed_file.set(Some(dismiss_key(props)));
                return out;
            }
            ComposerAction::Cancel => {
                out.push(ComposerRequest::Cancel);
                return out;
            }
            _ => {}
        }

        // Phase 2: Ctrl+X arms a chord that the very next key consumes. Ctrl+X Ctrl+S sends
        // now; any other key disarms the chord and is then handled normally.
        if self.chord {
            self.chord = false;
            if key.ctrl && input == "s" {
                out.push(ComposerRequest::SendNow);
                return out;
            }
        }

        let draft = self.draft();
        let prompt_width = derived.row_layout.editor_width;

        // Phase 3: commands and edits. Vertical movement remembers the column it started
        // from; explicit horizontal moves and the edits below forget it.
        match action {
            ComposerAction::StartChord => {
                self.chord = true;
                return out;
            }
            ComposerAction::Transcript => {
                out.push(ComposerRequest::Transcript);
                return out;
            }
            ComposerAction::ExternalEditor => {
                out.push(ComposerRequest::ExternalEditor);
                return out;
            }
            ComposerAction::StartHistorySearch => {
                self.search_original = draft.clone();
                self.search_query.set(Some(String::new()));
                self.search_offset.set(0);
                if let Some(found) = search_history(&props.history, "", 0).map(str::to_string) {
                    let cursor = ubume_text::js::utf16_len(&found);
                    self.commit_input_change(&found, cursor, now, &mut out);
                }
                return out;
            }
            ComposerAction::ModelPicker => {
                out.push(ComposerRequest::OpenModelPicker);
                return out;
            }
            ComposerAction::LineBoundary => {
                self.desired_column = None;
                let cursor = line_boundary(&draft.value, draft.cursor, key.end);
                self.commit_input_change(&draft.value, cursor, now, &mut out);
                return out;
            }
            ComposerAction::LineShortcut => {
                self.desired_column = None;
                let cursor = line_boundary(&draft.value, draft.cursor, input == "e");
                self.commit_input_change(&draft.value, cursor, now, &mut out);
                return out;
            }
            ComposerAction::CharacterShortcut => {
                self.desired_column = None;
                let cursor = if input == "b" {
                    move_draft_left(&draft.value, draft.cursor)
                } else {
                    move_draft_right(&draft.value, draft.cursor)
                };
                self.commit_input_change(&draft.value, cursor, now, &mut out);
                return out;
            }
            ComposerAction::WordBoundary => {
                self.desired_column = None;
                let direction = if input == "b" { -1 } else { 1 };
                let cursor = word_boundary(&draft.value, draft.cursor, direction, false);
                self.commit_input_change(&draft.value, cursor, now, &mut out);
                return out;
            }
            ComposerAction::KillText => {
                let next = kill_draft_text(&draft, input);
                self.kill_text = next.killed;
                self.commit_input_change(&next.value, next.cursor, now, &mut out);
                return out;
            }
            ComposerAction::Yank => {
                let text = self.kill_text.clone();
                self.insert_text(&text, now, &mut out);
                return out;
            }
            ComposerAction::Undo => {
                // Undo does not go through the usual commit, so it is not itself recorded.
                if let Some(previous) = self.undo.undo() {
                    self.value_ref = previous.value.clone();
                    self.cursor_ref = previous.cursor;
                    out.push(ComposerRequest::ChangeInput {
                        value: previous.value,
                        cursor: previous.cursor,
                    });
                }
                return out;
            }
            ComposerAction::PasteImage => {
                out.push(ComposerRequest::PasteImage);
                return out;
            }
            ComposerAction::SendNow => {
                out.push(ComposerRequest::SendNow);
                return out;
            }
            ComposerAction::Newline => {
                self.insert_text("\n", now, &mut out);
                return out;
            }
            ComposerAction::Vertical => {
                let direction: isize = if key.up_arrow || input == "p" { -1 } else { 1 };
                // An open suggestion list takes Up and Down; otherwise move between rows, then
                // fall through to history at the first or last row.
                let list_len = if !derived.file_suggestions.is_empty() {
                    derived.file_suggestions.len()
                } else if show_suggestions {
                    suggestions.len()
                } else {
                    0
                };
                if list_len > 0 {
                    self.selected_index.update(|index| {
                        let moved = *index as isize + direction;
                        moved.min(list_len as isize - 1).max(0) as usize
                    });
                    return out;
                }
                let next = vertical_cursor(
                    &draft.value,
                    draft.cursor,
                    prompt_width,
                    direction,
                    self.desired_column,
                );
                self.desired_column = Some(next.column);
                if !next.boundary {
                    self.commit_input_change(&draft.value, next.cursor, now, &mut out);
                } else if derived.allow_commands {
                    out.push(if direction < 0 {
                        ComposerRequest::HistoryUp
                    } else {
                        ComposerRequest::HistoryDown
                    });
                    self.desired_column = None;
                }
                return out;
            }
            _ => {}
        }

        self.desired_column = None;
        match action {
            ComposerAction::AcceptFile => {
                let Some(file_query) = derived.file_query.as_deref() else {
                    return out;
                };
                let Some(last) = derived.file_suggestions.len().checked_sub(1) else {
                    return out;
                };
                let Some(path) = derived.file_suggestions.get(selected_index.min(last)) else {
                    return out;
                };
                let token = ids.create_atomic_content_token(&format!("[File: {path}]"));
                out.push(ComposerRequest::RegisterFile {
                    token: token.clone(),
                    path: path.clone(),
                });
                let next = insert_file_token(&draft, file_query, &token);
                self.commit_input_change(&next.value, next.cursor, now, &mut out);
            }
            ComposerAction::AcceptCommand => {
                if let Some(selected) = suggestions.get(selected_index) {
                    let next = complete_slash_command(selected.cmd);
                    self.commit_input_change(&next.value, next.cursor, now, &mut out);
                }
            }
            ComposerAction::Submit => {
                match resolve_submit(SubmitContext {
                    draft: &draft,
                    show_suggestions,
                    suggestions: &suggestions,
                    selected_index,
                }) {
                    SubmitResolution::ContinueLine(next)
                    | SubmitResolution::CompleteCommand(next) => {
                        self.commit_input_change(&next.value, next.cursor, now, &mut out);
                    }
                    SubmitResolution::Submit => out.push(ComposerRequest::Submit),
                    SubmitResolution::Ignore => {}
                }
            }
            ComposerAction::Left => {
                let cursor = move_draft_left(&draft.value, draft.cursor);
                self.commit_input_change(&draft.value, cursor, now, &mut out);
            }
            ComposerAction::Right => {
                let cursor = move_draft_right(&draft.value, draft.cursor);
                self.commit_input_change(&draft.value, cursor, now, &mut out);
            }
            ComposerAction::Backspace => {
                self.delete_intent = None;
                let next = delete_draft_backward(&draft);
                self.commit_input_change(&next.value, next.cursor, now, &mut out);
            }
            ComposerAction::Delete => {
                let intent = self.delete_intent.take();
                let next = delete_draft_forward(&draft, intent);
                self.commit_input_change(&next.value, next.cursor, now, &mut out);
            }
            ComposerAction::Text => self.feed_paste(input, props, live, ids, &mut out),
            _ => {}
        }
        out
    }

    // ─── Timers ──────────────────────────────────────────────────────────────────────────

    /// The next time [`ComposerState::poll`] has work, or the drawing must change: a paste
    /// burst settling, the run timer, the file-list debounce, or the next frame of the status
    /// animation or the spinner. `props` are the props of the last drawing.
    pub fn next_deadline(&self, props: &BottomComposerProps, now: Millis) -> Option<Millis> {
        let mut deadlines: Vec<Millis> = [self.paste_timer, self.elapsed_timer, self.file_timer]
            .into_iter()
            .flatten()
            .map(|timer| timer.due)
            .collect();
        if self.status_mounted && !props.permission_pending {
            let values = self.values(false);
            let derived = derive(props, &values);
            let raw_status_line = status_line(props, &values, derived.allow_commands);
            let status = status_text_props(props, derived.persona, &raw_status_line);
            if let Some(due) =
                self.status_animation
                    .clone()
                    .next_deadline(&status, props.status_flags, now)
            {
                deadlines.push(due);
            }
        }
        if let Some(since) = self.spinner_since {
            let ticks = ticks_after(now - since, SPINNER_FRAME_MS);
            deadlines.push(since + (ticks + 1) as f64 * SPINNER_FRAME_MS);
        }
        deadlines.into_iter().min_by(f64::total_cmp)
    }

    /// Fires the composer's timers that are due at `now`, in the order they come due: a paste
    /// burst is inserted, the run timer counts a second, the file-list debounce asks for the
    /// list. `props` are the props of the last drawing; `live.now` is the wall clock.
    pub fn poll(
        &mut self,
        props: &BottomComposerProps,
        live: ComposerLive,
        ids: &mut AtomicTokenIds,
    ) -> Vec<ComposerRequest> {
        let mut out = Vec::new();
        loop {
            let due = [
                (0, self.paste_timer),
                (1, self.elapsed_timer),
                (2, self.file_timer),
            ]
            .into_iter()
            .filter_map(|(kind, timer)| timer.filter(|t| t.due <= live.now).map(|t| (kind, t)))
            .min_by(|a, b| a.1.due.total_cmp(&b.1.due).then(a.1.order.cmp(&b.1.order)));
            let Some((kind, timer)) = due else {
                break;
            };
            match kind {
                0 => {
                    self.paste_timer = None;
                    let outputs = self.paste.fire();
                    self.sink(outputs, props, live, ids, &mut out);
                }
                1 => {
                    self.run_elapsed_seconds.update(|seconds| seconds + 1.0);
                    self.elapsed_timer = Some(Timer {
                        due: timer.due + RUN_ELAPSED_TICK_MS,
                        order: timer.order,
                    });
                }
                _ => {
                    self.file_timer = None;
                    out.push(ComposerRequest::ListWorkspaceFiles {
                        root: self.file_root.clone(),
                        request: self.file_request,
                    });
                }
            }
        }
        out
    }

    /// Takes the answer to [`ComposerRequest::ListWorkspaceFiles`]. An answer for a listing
    /// the composer no longer waits for (the `@` query or the workspace changed since) is
    /// dropped; a failed listing empties the list.
    pub fn receive_workspace_files(&mut self, request: u64, files: Result<Vec<String>, String>) {
        if request != self.file_request {
            return;
        }
        self.file_paths.set(files.unwrap_or_default());
    }

    // ─── After a drawing ─────────────────────────────────────────────────────────────────

    /// Call after every drawing of the composer, with the props it was drawn with: the state
    /// changes drawn become the state handlers read, and the reference's effects run (the
    /// suggestion index resets when the draft changes, the scroll row follows the cursor, the
    /// controller's draft copy follows a draft the application changed, the file-list
    /// debounce and the run timer start or stop). Returns whether the composer must be drawn
    /// again.
    pub fn commit(&mut self, props: &BottomComposerProps, now: Millis) -> bool {
        self.selected_index.commit();
        self.scroll_row.commit();
        self.search_query.commit();
        self.search_offset.commit();
        self.file_paths.commit();
        self.dismissed_file.commit();
        self.run_elapsed_seconds.commit();

        let derived = derive(props, &self.values(false));
        self.trace_render(props);

        let deps = EffectDeps {
            focused: props.focused,
            file_query: derived.file_query.clone(),
            workspace_root: props.workspace_root.clone(),
            kind: ui_state_kind(&props.ui_state),
            permission_pending: props.permission_pending,
            value: props.value.clone(),
            cursor: props.cursor,
        };
        let previous = self.effects.take();
        let changed = |pick: &dyn Fn(&EffectDeps) -> bool| previous.as_ref().is_none_or(pick);

        if previous.is_none() {
            let fields = lifecycle_fields(props);
            render_debug::trace_lifecycle_event("Composer", "mount", || fields.clone());
            self.lifecycle_fields = Some(fields);
        }
        if changed(&|p| p.focused != deps.focused) && props.focused {
            bench_trace::startup_mark_once("composer-focused", None);
        }
        if changed(&|p| p.file_query != deps.file_query || p.workspace_root != deps.workspace_root)
        {
            self.file_request += 1;
            self.file_timer = None;
            if let (Some(_), Some(root)) = (&deps.file_query, &deps.workspace_root)
                && !root.is_empty()
            {
                self.file_root = root.clone();
                self.file_timer = Some(Timer {
                    due: now + FILE_LIST_DEBOUNCE_MS,
                    order: self.next_order(),
                });
            }
        }
        if changed(&|p| p.kind != deps.kind || p.permission_pending != deps.permission_pending) {
            self.elapsed_timer = None;
            self.run_elapsed_seconds.set(0.0);
            if !deps.permission_pending && deps.kind == "THINKING" {
                self.elapsed_timer = Some(Timer {
                    due: now + RUN_ELAPSED_TICK_MS,
                    order: self.next_order(),
                });
            }
        }
        if changed(&|p| p.value != deps.value || p.cursor != deps.cursor)
            && (props.value != self.last_props_value || props.cursor != self.last_props_cursor)
        {
            self.value_ref = props.value.clone();
            self.cursor_ref = props.cursor;
            self.last_props_value = props.value.clone();
            self.last_props_cursor = props.cursor;
        }
        if changed(&|p| p.value != deps.value) {
            self.selected_index.set(0);
        }
        let viewport = self.drawn_viewport(props, &derived);
        if viewport.scroll_row != *self.scroll_row.get() {
            self.scroll_row.set(viewport.scroll_row);
        }
        self.effects = Some(deps);

        // The status row's animation restarts whenever the row appears, and the spinner
        // counts from when it appeared.
        let values = self.values(false);
        let raw_status_line = status_line(props, &values, derived.allow_commands);
        let geometry = drawn_geometry(props, &derived, !raw_status_line.is_empty());
        let row_drawn =
            !props.permission_pending && !raw_status_line.is_empty() && geometry.show_status;
        if row_drawn {
            if !self.status_mounted {
                self.status_animation = StatusAnimation::new();
            }
            let status = status_text_props(props, derived.persona, &raw_status_line);
            self.status_animation
                .frame_index(&status, props.status_flags, now);
            self.status_mounted = true;
        } else {
            self.status_mounted = false;
        }
        if row_drawn && shows_spinner(props) {
            self.spinner_since.get_or_insert(now);
        } else {
            self.spinner_since = None;
        }
        self.needs_draw()
    }

    fn drawn_viewport(&self, props: &BottomComposerProps, derived: &Derived) -> InputViewport {
        let values = self.values(false);
        let raw_status_line = status_line(props, &values, derived.allow_commands);
        let geometry = drawn_geometry(props, derived, !raw_status_line.is_empty());
        create_input_viewport(InputViewportParams {
            text: &props.value,
            cursor_offset: normalize_cursor_offset(&props.value, props.cursor),
            width: derived.row_layout.editor_width,
            max_visible_rows: geometry.max_input_rows,
            scroll_row: Some(values.scroll_row),
        })
    }

    /// The spinner's frame and the status label's frame index at `now`, for the view.
    pub fn animation_frames(&self, props: &BottomComposerProps, now: Millis) -> (u64, u64) {
        let spinner = self
            .spinner_since
            .map_or(0, |since| ticks_after(now - since, SPINNER_FRAME_MS));
        let values = self.values(true);
        let persona = get_composer_persona(&props.ui_state);
        let raw_status_line = status_line(props, &values, persona != ComposerPersona::Answer);
        let status = status_text_props(props, persona, &raw_status_line);
        let mut animation = if self.status_mounted {
            self.status_animation.clone()
        } else {
            StatusAnimation::new()
        };
        let frame = animation.frame_index(&status, props.status_flags, now);
        (spinner, frame)
    }

    fn trace_render(&mut self, props: &BottomComposerProps) {
        let layout = props.layout;
        render_debug::observe_render(&mut self.render_watch, "Composer", || {
            let mut watched = Object::new();
            watched.insert("cols".into(), Value::from(layout.cols as f64));
            watched.insert("rows".into(), Value::from(layout.rows as f64));
            watched.insert("mode".into(), Value::from(layout.mode.as_str()));
            watched.insert(
                "uiStateKind".into(),
                Value::from(ui_state_kind(&props.ui_state)),
            );
            watched.insert("themeName".into(), Value::from(props.theme_name.as_str()));
            watched.insert("runtimeMode".into(), Value::from(props.mode.as_str()));
            watched.insert("model".into(), Value::from(props.model.as_str()));
            watched.insert(
                "reasoningLevel".into(),
                Value::from(props.reasoning_level.as_str()),
            );
            watched.insert("planMode".into(), Value::from(props.plan_mode));
            watched.insert("tokensUsed".into(), Value::from(props.tokens_used));
            watched.insert(
                "modelSpecStatus".into(),
                Value::from(model_spec_status(&props.model_spec)),
            );
            watched.insert("value".into(), Value::from(props.value.as_str()));
            watched.insert("cursor".into(), Value::from(props.cursor as f64));
            watched
        });
        render_debug::trace_layout_validity(
            "Composer",
            &[
                ("cols", Some(layout.cols as f64)),
                ("rows", Some(layout.rows as f64)),
            ],
        );
    }

    /// Call when the composer leaves the screen: a pending paste burst is dropped, a file
    /// listing in flight is ignored, and the timers and raw-input signals stop.
    pub fn unmount(&mut self) {
        self.paste.dispose();
        self.paste_timer = None;
        self.file_request += 1;
        self.file_timer = None;
        self.elapsed_timer = None;
        self.signals.clear();
        self.status_mounted = false;
        self.spinner_since = None;
        if let Some(fields) = self.lifecycle_fields.take() {
            render_debug::trace_lifecycle_event("Composer", "unmount", || fields);
        }
    }
}

fn model_spec_status(spec: &ubume_core::provider_runtime::context_metadata::ModelSpec) -> String {
    use ubume_core::provider_runtime::context_metadata::ModelSpec;
    match spec {
        ModelSpec::Verified(spec) => spec.status.to_string(),
        ModelSpec::Pending(spec) => spec.status.to_string(),
    }
}

fn lifecycle_fields(props: &BottomComposerProps) -> Object {
    let mut fields = Object::new();
    fields.insert(
        "uiStateKind".into(),
        Value::from(ui_state_kind(&props.ui_state)),
    );
    fields.insert("cols".into(), Value::from(props.layout.cols as f64));
    fields.insert("rows".into(), Value::from(props.layout.rows as f64));
    fields.insert("mode".into(), Value::from(props.layout.mode.as_str()));
    fields
}

fn drawn_geometry(
    props: &BottomComposerProps,
    derived: &Derived,
    show_status_line: bool,
) -> ComposerGeometry {
    composer_geometry(
        props.layout.rows as f64,
        usize::from(props.queue_count > 0 || derived.file_query.is_some())
            + usize::from(derived.command.reserve_suggestion_row),
        usize::from(show_status_line),
    )
}

fn build_view_model<'t>(
    props: &BottomComposerProps,
    values: &Values<'_>,
    inherited: &'t Theme,
) -> ComposerViewModel<'t> {
    let derived = derive(props, values);
    let theme = resolve_composer_theme(&props.theme_name, inherited);
    let prompt_width = derived.row_layout.editor_width;
    let suggestion_text = derived
        .command
        .suggestions
        .iter()
        .enumerate()
        .map(|(index, suggestion)| {
            let marker = if index == values.selected_index {
                "›"
            } else {
                "·"
            };
            format!("{marker} {}", suggestion.cmd)
        })
        .collect::<Vec<_>>()
        .join("   ");
    let raw_status_line = status_line(props, values, derived.allow_commands);
    let show_status_line = !raw_status_line.is_empty();
    let geometry = drawn_geometry(props, &derived, show_status_line);
    let prompt_viewport = create_input_viewport(InputViewportParams {
        text: &props.value,
        cursor_offset: normalize_cursor_offset(&props.value, props.cursor),
        width: prompt_width,
        max_visible_rows: geometry.max_input_rows,
        scroll_row: Some(values.scroll_row),
    });
    let placeholder_text = clamp_visual(
        get_placeholder(derived.persona),
        prompt_width.saturating_sub(1).max(1),
    );
    let reasoning_suffix = if props.reasoning_level.is_empty() {
        String::new()
    } else {
        format!(" ({})", props.reasoning_level)
    };
    let footer_runtime_display = props
        .footer_model_display
        .clone()
        .unwrap_or_else(|| format!("{}{reasoning_suffix}", props.model));
    ComposerViewModel {
        geometry,
        theme,
        persona: derived.persona,
        show_suggestions: derived.command.show_suggestions,
        file_query: derived.file_query,
        command_suggestion_state: derived.command,
        layout_mode: props.layout.mode,
        is_focused: props.focused,
        search_query: values.search_query.map(str::to_string),
        file_suggestions: derived.file_suggestions,
        selected_index: values.selected_index,
        prompt_prefix: COMPOSER_ROW_CHROME.prompt,
        prompt_width,
        row_layout: derived.row_layout,
        show_transient_status_row: show_status_line && geometry.show_status,
        raw_status_line,
        show_status_line,
        prompt_viewport,
        placeholder_text,
        suggestion_text,
        token_display: get_token_bar_display(props.tokens_used, &props.model_spec),
        footer_runtime_display,
        is_answer_mode: derived.persona == ComposerPersona::Answer,
    }
}

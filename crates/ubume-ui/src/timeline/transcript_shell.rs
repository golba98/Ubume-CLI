//! The main screen: finished content written once into the terminal's scrollback, a live
//! region for the running turn, then the notice line and the composer.
//!
//! [`TranscriptState`] is everything the reference's `TranscriptShell` kept between frames,
//! and [`TranscriptState::render`] turns the props of one frame into a [`TranscriptFrame`]:
//! the rows that became history, the live rows, and what the application must do next. Nothing
//! here owns a thread or a timer: the loop asks [`TranscriptState::next_deadline`] and calls
//! [`TranscriptState::step`].
//!
//! Data flow: events become render items ([`super::timeline_items`]), measured into rows. The
//! finished half is built incrementally ([`super::use_static_transcript`]); the live half (the
//! running turn) is measured on every frame and cut to its last rows by
//! [`super::live_viewport_window`].
//!
//! # History
//!
//! `history` ([`TranscriptState::history`]) holds every row the terminal has been given as
//! scrollback in the current generation. It only ever grows within a generation. It changes
//! in any other way in exactly these cases, and each is reported by the frame:
//!
//! - the generation changes (`/clear`, a new width, a new repaint generation): the screen
//!   is repainted, the history is rebuilt from the start and `history_reset` is set;
//! - the terminal becomes too small to draw the shell and large enough again: the finished
//!   list is printed a second time after the old rows, as the reference does, because its
//!   scrolling list is unmounted by the "Resize to at least 8x3" message;
//! - the finished list shrinks and grows again: rows already written are never written again
//!   (the written count follows the list length, as in the reference).
//!
//! A theme change never changes the history: rows written keep the colors they were written
//! in, and only the live rows follow the theme. An application that wants the history
//! recolored bumps `repaint_generation`.
//!
//! # Height rules
//!
//! The live part must stay strictly shorter than the terminal, or the terminal's scrollback
//! is lost: the live window leaves [`LIVE_WINDOW_SAFETY_ROWS`] free, a spacer pads short
//! transcripts so the composer sits at the bottom, and a compact header stays live next to a
//! short conversation until the whole body no longer fits.

use ubume_core::Millis;
use ubume_core::clock::Clock;
use ubume_core::codex::codex_auth::CodexAuthState;
use ubume_core::config::runtime_types::RuntimeSummary;
use ubume_core::config::settings::{
    StartupHeaderMiddleLine, StartupLogoStyle, format_workspace_branding_path,
};
use ubume_core::host::Host;
use ubume_core::perf::render_debug;
use ubume_core::session::types::{TimelineEvent, UiState};
use ubume_json::{Object, Tri, Value};
use ubume_layout::{
    BoxNode, Dimension, Display, Element, FlexDirection, Overflow, StaticNode, TextNode, TextWrap,
    render_frame,
};
use ubume_term::Line;

use super::live_viewport_window::{LIVE_WINDOW_SAFETY_ROWS, window_live_rows};
use super::measure::startup_branding_rows::IntroRenderTimelineItem;
use super::static_transcript_cache::StaticTranscriptBuildOptions;
use super::timeline_items::{
    TimelineItem, build_active_render_items, build_intro_render_item, build_static_render_items,
    build_timeline_items,
};
use super::timeline_measure::{
    RenderTimelineItem, TimelineBuildOptions, TimelineMeasureCaches, build_compact_startup_rows,
    build_native_transcript_parts,
};
use super::transcript_reflow::TranscriptReflowState;
use super::use_static_transcript::{Services, StaticTranscript, StaticTranscriptResult};
use crate::layout::{
    Layout, StartupHeaderMode, TerminalViewport, resolve_startup_header_mode, shell_height,
    shell_width,
};
use crate::paint::drawn_line;
use crate::render::logo_variants::{
    LOGO_COMPACT, LOGO_COMPACT_MIN_COLS, LOGO_LARGE, LOGO_MEDIUM, select_logo_variant,
};
use crate::render::responsive_header::{
    ResponsiveHeader, ResponsiveHeaderInput, compute_responsive_header,
};
use crate::render::startup_animation::{
    StartupAnimationDecision, StartupLogoAnimationFrame, final_startup_logo_frame,
    should_play_startup_animation,
};
use crate::render::startup_graphic_row::startup_graphic_row;
use crate::render::startup_logo_layout::StartupLogoSize;
use crate::render::use_startup_logo_animation::StartupLogoAnimation;
use crate::rows::{Row, Span, wrap_rows};
use crate::theme::{Theme, ThemeToken};

/// Rows the live header leaves for startup notices so they are never windowed out entirely.
const STARTUP_BODY_RESERVE_ROWS: usize = 1;

/// The message shown instead of the screen when the terminal is below the supported size.
pub const CRAMPED_MESSAGE: &str = "Resize to at least 8\u{d7}3";

/// Whether `event` is conversation content (a prompt, a reply, a run or a shell command)
/// rather than a notice.
pub fn is_transcript_event(event: &TimelineEvent) -> bool {
    matches!(
        event,
        TimelineEvent::User(_)
            | TimelineEvent::Assistant(_)
            | TimelineEvent::Run(_)
            | TimelineEvent::Shell(_)
    )
}

fn is_home_screen_state(
    static_events: &[TimelineEvent],
    active_events: &[TimelineEvent],
    ui_state: &UiState,
) -> bool {
    *ui_state == UiState::Idle
        && !static_events.iter().any(is_transcript_event)
        && !active_events.iter().any(is_transcript_event)
}

/// The compact styles draw a three-row header that stays live.
fn is_compact_logo_style(style: StartupLogoStyle) -> bool {
    matches!(style, StartupLogoStyle::Minimal | StartupLogoStyle::Simple)
}

/// Compact styles never let the shell reach the terminal's last column.
fn compact_shell_width(cols: usize) -> usize {
    shell_width(u16::try_from(cols).ok())
        .min(cols.saturating_sub(1))
        .max(1)
}

/// Rows of the screen the transcript may use: the shell height less the composer and notice.
fn conversation_viewport_rows(rows: usize, composer_rows: Option<usize>, notice: bool) -> usize {
    shell_height(u16::try_from(rows).ok())
        .saturating_sub(composer_rows.unwrap_or(0) + usize::from(notice))
}

fn ui_state_kind(ui_state: &UiState) -> &'static str {
    match ui_state {
        UiState::Idle => "IDLE",
        UiState::Thinking { .. } => "THINKING",
        UiState::Responding { .. } => "RESPONDING",
        UiState::AnswerVisible { .. } => "ANSWER_VISIBLE",
        UiState::AwaitingUserAction { .. } => "AWAITING_USER_ACTION",
        UiState::Error { .. } => "ERROR",
        UiState::ShellRunning { .. } => "SHELL_RUNNING",
    }
}

/// Names the logo variant for the startup trace.
fn logo_variant_name(rows: &[&str], no_ascii_logo: bool) -> &'static str {
    if rows.is_empty() {
        return if no_ascii_logo { "none" } else { "wordmark" };
    }
    if rows == LOGO_LARGE {
        "large"
    } else if rows == LOGO_MEDIUM {
        "medium"
    } else if rows == LOGO_COMPACT {
        "compact"
    } else {
        "wordmark"
    }
}

fn logo_hidden_reason(
    mode: StartupHeaderMode,
    variant: &str,
    width: usize,
    no_ascii_logo: bool,
) -> Option<String> {
    if mode == StartupHeaderMode::Tiny {
        return Some("terminal-too-small".into());
    }
    if no_ascii_logo {
        return Some("UBUME_NO_ASCII_LOGO".into());
    }
    match variant {
        "wordmark" => Some(format!("no-ascii-variant-fits-width-{width}")),
        "none" => Some(format!("no-logo-variant-fits-width-{width}")),
        _ => None,
    }
}

/// The color a tone is drawn in: the theme's value, or the terminal default.
fn tone_color(theme: &Theme, tone: Option<crate::rows::Tone>) -> Option<String> {
    tone.and_then(|tone| theme.raw(tone.theme_token()))
        .map(str::to_string)
}

/// One measured row as one line: a full-width box holding one truncating text of styled
/// spans. A row is exactly one terminal line, so nothing here adds padding or borders.
pub fn timeline_row_view(row: &Row, theme: &Theme) -> Element {
    let mut text = TextNode::empty().wrap(TextWrap::TruncateEnd);
    for span in &row.spans {
        text = text.span(span_view(span, theme));
    }
    BoxNode::new()
        .width(Dimension::percent(100))
        .overflow(Overflow::Hidden)
        .child(text)
        .into()
}

/// The lines the layout engine makes of `row` as part of a longer list: one, or none for a row
/// without any text.
pub fn laid_out_lines(row: &Row, theme: &Theme, columns: usize) -> Vec<Line> {
    // The row below keeps a blank row from being dropped as an empty output.
    let column = BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .child(timeline_row_view(row, theme))
        .child(TextNode::new("|"));
    let mut lines = render_frame(&StaticNode::new().child(column).into(), columns).static_lines;
    lines.pop();
    lines
}

fn span_view(span: &Span, theme: &Theme) -> TextNode {
    let mut node = TextNode::empty()
        .bold(span.bold == Some(true))
        .italic(span.italic == Some(true))
        .underline(span.underline == Some(true))
        .strikethrough(span.strikethrough == Some(true))
        .text(span.text.clone());
    if let Some(color) = tone_color(theme, span.tone) {
        node = node.color(color);
    }
    if let Some(color) = tone_color(theme, span.background_tone) {
        node = node.background_color(color);
    }
    node
}

/// The index a header row's key names (`...-compact-<n>`), if it ends that way.
fn compact_row_index(key: &str) -> Option<f64> {
    key.match_indices("-compact-").find_map(|(at, marker)| {
        let rest = &key[at + marker.len()..];
        (!rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| rest.parse::<f64>().ok())
            .flatten()
    })
}

/// A column of measured rows, one line each. Header rows named by `logo` are drawn with the
/// graphical logo's placeholder cells instead.
fn native_rows_item(
    rows: &[Row],
    theme: &Theme,
    logo: Option<(u32, StartupLogoSize)>,
) -> Result<Element, String> {
    let mut column = BoxNode::new().flex_direction(FlexDirection::Column);
    for row in rows {
        let graphic = match (logo, compact_row_index(&row.key)) {
            (Some((image_id, size)), Some(index))
                if index >= 0.0 && index < f64::from(size.rows) =>
            {
                Some(startup_graphic_row(
                    row,
                    image_id,
                    index as u32,
                    1,
                    size,
                    theme,
                )?)
            }
            _ => None,
        };
        column = column.child(graphic.unwrap_or_else(|| timeline_row_view(row, theme)));
    }
    Ok(column.into())
}

/// Everything about one frame of the main screen that the state does not keep itself.
#[derive(Clone, Copy)]
pub struct TranscriptShellProps<'a> {
    /// The terminal as the UI lays itself out for it.
    pub layout: TerminalViewport,
    /// The sign-in state shown in the header.
    pub auth_state: CodexAuthState,
    /// The workspace label shown in the header.
    pub workspace_label: &'a str,
    /// The workspace root, hidden from paths in plans and shown in the compact header.
    pub workspace_root: Option<&'a str>,
    /// The runtime summary the header shows provider and model from.
    pub runtime_summary: Option<&'a RuntimeSummary>,
    /// How the startup branding is drawn (the classic banner by default).
    pub logo_style: StartupLogoStyle,
    /// Whether the compact header's entrance animation may play (true by default).
    pub startup_animation: bool,
    /// What the middle line of the compact header shows.
    pub startup_header_middle_line: StartupHeaderMiddleLine,
    /// The model label as the startup header shows it.
    pub startup_model_label: Option<&'a str>,
    /// The usage line of the startup header.
    pub startup_usage_label: Option<&'a str>,
    /// Finished events.
    pub static_events: &'a [TimelineEvent],
    /// Tells the finished events of two frames apart: the same number means the same events,
    /// and the finished half of the screen is then kept as it is.
    pub static_version: u64,
    /// In-flight events.
    pub active_events: &'a [TimelineEvent],
    /// The session's UI state.
    pub ui_state: &'a UiState,
    /// The composer, already built; drawn below the notice while the shell is visible.
    pub composer: Option<&'a Element>,
    /// Rows the composer occupies.
    pub composer_rows: Option<usize>,
    /// A one-row notice above the composer.
    pub notice: Option<&'a str>,
    /// Verbose mode.
    pub verbose_mode: bool,
    /// Bumped by `/clear`.
    pub clear_count: u64,
    /// Bumped when the history must be written again (a width change settling).
    pub repaint_generation: u64,
    /// False while an overlay hides the shell.
    pub visible: bool,
    /// The image the graphical startup logo was prepared as, when there is one.
    pub logo_image_id: Option<u32>,
    /// The active theme, and its name.
    pub theme: &'a Theme,
    /// The name of the active theme.
    pub theme_name: &'a str,
    /// Whether the output is a terminal (decides whether the entrance animation may play).
    pub is_tty: bool,
    /// The environment, home directory and platform.
    pub host: &'a Host,
}

/// What one render of the main screen decided.
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptFrame {
    /// Counts rebuilds of the history: a changed value means the screen is repainted.
    pub generation: u64,
    /// The `/clear` count this frame was drawn for.
    pub clear_count: u64,
    /// The width this frame was drawn for.
    pub cols: usize,
    /// The repaint generation this frame was drawn for.
    pub repaint_generation: u64,
    /// The theme this frame was drawn in (informational, see the module docs).
    pub theme: String,
    /// The live rows, top to bottom: header, spacer, running turn, notice and composer.
    pub live: Vec<Line>,
    /// How many rows were appended to the history by this frame.
    pub history_written: usize,
    /// The history was discarded and rebuilt: the screen is repainted from its first row.
    pub history_reset: bool,
    /// False while an overlay hides the shell; the other fields then describe the shell as
    /// it was last drawn.
    pub visible: bool,
    /// The terminal is below the supported size and the cramped message is drawn instead.
    pub cramped: bool,
    /// Finished history is still being prepared after a width change.
    pub history_reflow_pending: bool,
    /// The header is drawn live (no repaint of the history is needed while it changes).
    pub startup_live: bool,
    /// The header follows the terminal size (live compact header or home screen).
    pub startup_responsive: bool,
    /// The header is the live compact header (it has not yet entered the history).
    pub compact_home: bool,
    /// Rows of the running turn cut from the live window.
    pub live_rows_hidden: usize,
    /// Blank rows between the transcript and the composer.
    pub spacer_rows: usize,
    /// The compact header's mark size, frozen once the header enters the history.
    pub logo_size: Option<StartupLogoSize>,
    /// Whether the startup animation should run (feed to the animation state).
    pub animating: bool,
    /// Whether the startup logo may be drawn as an image (feed to the graphic state).
    pub logo_graphic_wanted: bool,
}

/// Events of the conversation as the screen shows them. While an overlay hides the screen
/// they stay as they were, whatever the conversation does meanwhile.
#[derive(Default)]
struct ShownEvents {
    timeline: Vec<TimelineItem>,
    turn_ids: Vec<i64>,
    /// Whether any of them is conversation content.
    has_transcript: bool,
}

impl ShownEvents {
    fn of(events: &[TimelineEvent]) -> Self {
        let timeline = build_timeline_items(events);
        let turn_ids = timeline
            .iter()
            .filter_map(|item| match item {
                TimelineItem::Turn(turn) => Some(turn.turn_id),
                TimelineItem::Event(_) => None,
            })
            .collect();
        Self {
            timeline,
            turn_ids,
            has_transcript: events.iter().any(is_transcript_event),
        }
    }
}

/// What the finished half was built from.
#[derive(Clone, PartialEq)]
struct FinishedDeps {
    static_version: u64,
    active_turn_ids: Vec<i64>,
    intro: IntroRenderTimelineItem,
    options: StaticTranscriptBuildOptions,
}

/// The finished half as last built, and the number of its rows.
struct Finished {
    deps: FinishedDeps,
    result: StaticTranscriptResult,
    rows: usize,
}

/// A value derived from a key, recomputed only when the key changes.
struct Memo<K, V> {
    entry: Option<(K, V)>,
}

impl<K: PartialEq + Clone, V: Clone> Memo<K, V> {
    fn new() -> Self {
        Memo { entry: None }
    }

    fn get(&mut self, key: &K, compute: impl FnOnce() -> V) -> V {
        if let Some((held, value)) = &self.entry
            && held == key
        {
            return value.clone();
        }
        let value = compute();
        self.entry = Some((key.clone(), value.clone()));
        value
    }
}

/// What the responsive header allocation depends on.
#[derive(Debug, Clone, PartialEq)]
struct HeaderDeps {
    cols: usize,
    rows: usize,
    composer_rows: Option<usize>,
    notice: Option<String>,
    middle_line: StartupHeaderMiddleLine,
    logo_style: StartupLogoStyle,
}

/// What the main screen is mounted for: any change remounts it (fresh scrolling list, fresh
/// cache), as the reference keys its inner component.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MountKey {
    clear_count: u64,
    cols: usize,
    repaint_generation: u64,
}

/// The state of one mount.
struct Mount {
    key: MountKey,
    statics: StaticTranscript,
    /// How many finished items the scrolling list has written (its printed index).
    static_index: usize,
    /// Whether the scrolling list is mounted (it is not while the cramped message shows).
    static_mounted: bool,
    trace_key: Option<String>,
    static_version: u64,
    static_shown: ShownEvents,
    active_shown: ShownEvents,
    ui_state: UiState,
    finished: Option<Finished>,
}

/// What the main screen keeps between frames.
pub struct TranscriptState {
    reflow_clear: Option<u64>,
    reflow: TranscriptReflowState,
    presentation_clear: Option<u64>,
    committed: bool,
    logo_size: Option<StartupLogoSize>,
    header_memo: Memo<HeaderDeps, ResponsiveHeader>,
    animation: Option<StartupLogoAnimation>,
    previous_visible: Option<bool>,
    previous_clear: Option<u64>,
    last_frame: Option<TranscriptFrame>,
    mount: Option<Mount>,
    generation: u64,
    history: Vec<Line>,
    needs_render: bool,
}

impl Default for TranscriptState {
    fn default() -> Self {
        TranscriptState::new()
    }
}

impl TranscriptState {
    /// The state of a screen that was never drawn.
    pub fn new() -> TranscriptState {
        TranscriptState {
            reflow_clear: None,
            reflow: TranscriptReflowState::new(),
            presentation_clear: None,
            committed: false,
            logo_size: None,
            header_memo: Memo::new(),
            animation: None,
            previous_visible: None,
            previous_clear: None,
            last_frame: None,
            mount: None,
            generation: 0,
            history: Vec::new(),
            needs_render: false,
        }
    }

    /// Every row written as scrollback in the current generation (see the module docs).
    pub fn history(&self) -> &[Line] {
        &self.history
    }

    /// Whether the compact header has entered the history (it never leaves until `/clear`).
    pub fn committed(&self) -> bool {
        self.committed
    }

    /// The reflow state shared by the mounts of this conversation.
    pub fn reflow(&self) -> &TranscriptReflowState {
        &self.reflow
    }

    /// The finished-list cache's counters, while a mount exists.
    pub fn static_cache(&self) -> Option<&super::static_transcript_cache::StaticTranscriptCache> {
        self.mount.as_ref().map(|mount| mount.statics.cache())
    }

    /// The frame last drawn.
    pub fn last_frame(&self) -> Option<&TranscriptFrame> {
        self.last_frame.as_ref()
    }

    /// The frame of the logo's entrance the last render drew.
    pub fn logo_frame(&self) -> &'static StartupLogoAnimationFrame {
        self.animation
            .as_ref()
            .map_or_else(final_startup_logo_frame, StartupLogoAnimation::frame)
    }

    /// Whether something finished since the last render (history preparation, an animation
    /// frame) and the screen must be drawn again with the same props.
    pub fn needs_render(&self) -> bool {
        self.needs_render
    }

    /// When the next timed work is due: a slice of history preparation or an animation frame.
    pub fn next_deadline(&self) -> Option<Millis> {
        let reflow = self
            .mount
            .as_ref()
            .and_then(|mount| mount.statics.next_deadline());
        let animation = self
            .animation
            .as_ref()
            .and_then(StartupLogoAnimation::next_deadline);
        match (reflow, animation) {
            (Some(left), Some(right)) => Some(left.min(right)),
            (left, right) => left.or(right),
        }
    }

    /// Runs the timed work that is due at `clock`'s reading. Sets [`needs_render`] when the
    /// screen must be drawn again.
    ///
    /// [`needs_render`]: TranscriptState::needs_render
    pub fn step(
        &mut self,
        clock: &dyn Clock,
        caches: &mut TimelineMeasureCaches,
        host: &Host,
    ) -> Result<(), String> {
        let now = clock.now_ms();
        if let Some(mount) = self.mount.as_mut()
            && mount.statics.next_deadline().is_some_and(|due| due <= now)
            && mount
                .statics
                .step(&mut self.reflow, clock, caches, &host.env)?
        {
            self.needs_render = true;
        }
        if let Some(animation) = self.animation.as_mut()
            && animation.next_deadline().is_some_and(|due| due <= now)
            && animation.fire(now)
        {
            self.needs_render = true;
        }
        Ok(())
    }

    /// Draws one frame of the main screen. Fails with the message of the measurement that
    /// failed (a header asking for a wordmark height that does not exist).
    pub fn render(
        &mut self,
        props: &TranscriptShellProps<'_>,
        clock: &dyn Clock,
        caches: &mut TimelineMeasureCaches,
    ) -> Result<TranscriptFrame, String> {
        self.needs_render = false;

        // While hidden behind an overlay, props changes are ignored, except a conversation
        // replacement: the costly reflow waits until the transcript is visible again.
        let skip = self.previous_visible == Some(false)
            && !props.visible
            && self.previous_clear == Some(props.clear_count);
        self.previous_visible = Some(props.visible);
        self.previous_clear = Some(props.clear_count);
        if skip && let Some(frame) = &self.last_frame {
            let mut frame = frame.clone();
            frame.history_written = 0;
            frame.history_reset = false;
            return Ok(frame);
        }

        if self.reflow_clear != Some(props.clear_count) {
            self.reflow_clear = Some(props.clear_count);
            self.reflow = TranscriptReflowState::new();
        }
        if self.presentation_clear != Some(props.clear_count) {
            self.presentation_clear = Some(props.clear_count);
            self.committed = false;
        }

        let layout = props.layout;
        let (cols, rows) = (layout.cols, layout.rows);
        let env = &props.host.env;
        let compact_style = is_compact_logo_style(props.logo_style);
        let no_ascii_logo = env.get("UBUME_NO_ASCII_LOGO") == Some("1");

        let header_layout = self.header_memo.get(
            &HeaderDeps {
                cols,
                rows,
                composer_rows: props.composer_rows,
                notice: props.notice.map(str::to_string),
                middle_line: props.startup_header_middle_line,
                logo_style: props.logo_style,
            },
            || {
                compute_responsive_header(&ResponsiveHeaderInput {
                    inner_width: compact_shell_width(cols) as f64 - 2.0,
                    terminal_rows: rows as f64,
                    available_rows: conversation_viewport_rows(
                        rows,
                        props.composer_rows,
                        props.notice.is_some_and(|notice| !notice.is_empty()),
                    )
                    .saturating_sub(LIVE_WINDOW_SAFETY_ROWS + STARTUP_BODY_RESERVE_ROWS)
                        as f64,
                    metadata_rows: if props.startup_header_middle_line
                        == StartupHeaderMiddleLine::Hidden
                        && compact_style
                    {
                        2.0
                    } else {
                        3.0
                    },
                    style: props.logo_style,
                    previous: self.logo_size,
                    hide_logo: !compact_style && no_ascii_logo,
                })
            },
        );
        if !self.committed {
            self.logo_size = header_layout.size;
        }
        let logo_size = if compact_style { self.logo_size } else { None };
        let now = clock.now_ms();
        let can_animate = props.visible
            && !props.static_events.iter().any(is_transcript_event)
            && !props.active_events.iter().any(is_transcript_event)
            && *props.ui_state == UiState::Idle
            && should_play_startup_animation(&StartupAnimationDecision {
                is_tty: props.is_tty,
                env,
                logo_style: props.logo_style,
                animation_enabled: props.startup_animation,
                logo_size: logo_size.map(StartupLogoSize::cells),
            });
        let animation = self
            .animation
            .get_or_insert_with(|| StartupLogoAnimation::new(can_animate, now));
        animation.set_enabled(can_animate, now);
        let logo_frame: &'static StartupLogoAnimationFrame = animation.frame();
        let logo_graphic_wanted = logo_size.is_some() && props.visible && !self.committed;

        // The mount: any change of the key starts a fresh scrolling list and cache.
        let key = MountKey {
            clear_count: props.clear_count,
            cols,
            repaint_generation: props.repaint_generation,
        };
        let mut history_reset = false;
        if self.mount.as_ref().map(|mount| &mount.key) != Some(&key) {
            if let Some(mut old) = self.mount.take() {
                old.statics.cancel();
            }
            self.generation += 1;
            self.history.clear();
            history_reset = true;
            // A preparation belongs to the mount that asked for it: the list a new mount
            // builds is a new list, so an earlier preparation is never taken for it.
            self.reflow.prepared = None;
            self.mount = Some(Mount {
                key,
                statics: StaticTranscript::new(),
                static_index: 0,
                static_mounted: true,
                trace_key: None,
                static_version: props.static_version,
                static_shown: ShownEvents::of(props.static_events),
                active_shown: ShownEvents::of(props.active_events),
                ui_state: props.ui_state.clone(),
                finished: None,
            });
        }
        let Some(mount) = self.mount.as_mut() else {
            return Err("transcript mount missing".into());
        };

        let startup_header_mode = resolve_startup_header_mode(
            u16::try_from(cols).ok(),
            u16::try_from(rows).ok(),
            8,
            props.composer_rows.unwrap_or(5),
        );
        let home_screen_active = props.visible
            && is_home_screen_state(props.static_events, props.active_events, props.ui_state);
        let shell_width_value = if compact_style {
            compact_shell_width(cols)
        } else {
            shell_width(u16::try_from(cols).ok())
        };
        let intro_inner_width = shell_width_value.saturating_sub(2).max(1);

        if props.visible {
            if mount.static_version != props.static_version {
                mount.static_version = props.static_version;
                mount.static_shown = ShownEvents::of(props.static_events);
            }
            mount.active_shown = ShownEvents::of(props.active_events);
            mount.ui_state = props.ui_state.clone();
        }

        let conversation_rows = conversation_viewport_rows(
            rows,
            props.composer_rows,
            props.notice.is_some_and(|notice| !notice.is_empty()),
        );
        let all_turn_ids: Vec<i64> = [&mount.static_shown, &mount.active_shown]
            .into_iter()
            .flat_map(|shown| shown.turn_ids.iter().copied())
            .collect();
        let active_turn_id = mount.active_shown.turn_ids.first().copied();

        let model_label = props.runtime_summary.map(|summary| {
            summary
                .model_label
                .clone()
                .unwrap_or_else(|| summary.model.clone())
        });
        let intro = build_intro_item(
            props,
            IntroInputs {
                startup_header_mode,
                model_label,
                logo_size,
                header_layout,
                committed: self.committed,
                compact_style,
            },
            env,
        );
        let deps = FinishedDeps {
            static_version: mount.static_version,
            active_turn_ids: mount.active_shown.turn_ids.clone(),
            intro: intro.clone(),
            options: StaticTranscriptBuildOptions {
                total_width: shell_width_value,
                verbose_mode: props.verbose_mode,
                workspace_root: props.workspace_root.map(str::to_string),
            },
        };
        // While the history is still being prepared, every frame asks whether it is ready.
        let kept = mount
            .finished
            .take_if(|finished| finished.deps == deps && !finished.result.pending);
        let finished = match kept {
            Some(finished) => finished,
            None => {
                let mut items = vec![RenderTimelineItem::Intro(intro.clone())];
                items.extend(build_static_render_items(
                    &mount.static_shown.timeline,
                    &all_turn_ids,
                    active_turn_id,
                    None,
                    None,
                ));
                let result = mount.statics.render(
                    &items,
                    &deps.options,
                    &mut self.reflow,
                    props.visible,
                    &mut Services { clock, caches, env },
                )?;
                Finished {
                    deps,
                    rows: result.static_items.iter().map(|item| item.rows.len()).sum(),
                    result,
                }
            }
        };
        let finished = mount.finished.insert(finished);

        let active_render =
            build_active_render_items(&mount.active_shown.timeline, &all_turn_ids, &mount.ui_state);
        let active = build_native_transcript_parts(
            &active_render,
            &TimelineBuildOptions {
                total_width: shell_width_value,
                verbose_mode: props.verbose_mode,
                debug_label: Some("transcript-shell-native"),
                workspace_root: props.workspace_root,
            },
            caches,
            env,
        )?;

        let static_items = || {
            finished
                .result
                .static_items
                .iter()
                .chain(&active.static_items)
        };
        let static_count = finished.result.static_items.len() + active.static_items.len();
        let static_rows = finished.rows
            + active
                .static_items
                .iter()
                .map(|item| item.rows.len())
                .sum::<usize>();
        let mut live_rows: Vec<Row> = finished.result.live_rows.clone();
        live_rows.extend(active.live_rows);

        let live_window_rows = conversation_rows.saturating_sub(LIVE_WINDOW_SAFETY_ROWS);
        let body_rows = static_rows + live_rows.len();
        if compact_style
            && body_rows > live_window_rows
            && (mount.static_shown.has_transcript || mount.active_shown.has_transcript)
        {
            self.committed = true;
        }
        let compact_home = compact_style && !self.committed;
        let startup_live = compact_home && props.visible;
        let startup_responsive = (compact_home || home_screen_active) && props.visible;

        let committed_rows = if compact_home { 0 } else { static_rows };
        let visible_live_rows: Vec<Row> = if compact_home {
            let header = wrap_rows(
                &build_compact_startup_rows(&intro, intro_inner_width, logo_frame)
                    .ok_or("the compact header has no rows")?,
                shell_width_value,
                true,
                &intro.key,
                true,
            );
            let header_rows: Vec<Row> = header.into_iter().take(live_window_rows).collect();
            let notices: Vec<Row> = static_items()
                .filter(|item| item.key != intro.key)
                .flat_map(|item| item.rows.iter().cloned())
                .collect();
            let mut body = notices;
            body.extend(live_rows.iter().cloned());
            let remaining = live_window_rows - header_rows.len();
            let mut all = header_rows;
            all.extend(window_live_rows(&body, remaining as f64));
            all
        } else {
            window_live_rows(&live_rows, live_window_rows as f64)
        };
        let live_rows_hidden = if compact_home {
            0
        } else {
            live_rows.len() - visible_live_rows.len()
        };
        let spacer_rows = conversation_rows
            .saturating_sub(committed_rows)
            .saturating_sub(visible_live_rows.len());

        // The startup trace, once per distinct state.
        let selected_rows: &[&str] = match startup_header_mode {
            StartupHeaderMode::Tiny => &[],
            StartupHeaderMode::Large => select_logo_variant(intro_inner_width as f64, env),
            StartupHeaderMode::Compact => {
                if intro_inner_width as f64 >= LOGO_COMPACT_MIN_COLS {
                    LOGO_COMPACT
                } else {
                    &[]
                }
            }
        };
        let variant = logo_variant_name(selected_rows, no_ascii_logo);
        let trace_key = [
            cols.to_string(),
            rows.to_string(),
            layout.mode.as_str().to_string(),
            startup_header_mode.as_str().to_string(),
            if home_screen_active {
                "home"
            } else {
                "transcript"
            }
            .to_string(),
            props.static_events.len().to_string(),
            props.active_events.len().to_string(),
            ui_state_kind(props.ui_state).to_string(),
            variant.to_string(),
            props.clear_count.to_string(),
        ]
        .join("|");
        if mount.trace_key.as_deref() != Some(trace_key.as_str()) {
            mount.trace_key = Some(trace_key);
            render_debug::trace_event("startup", "homeRender", || {
                let mut fields = Object::new();
                let message_count = props
                    .static_events
                    .iter()
                    .chain(props.active_events.iter())
                    .filter(|event| is_transcript_event(event))
                    .count();
                fields.insert("cols".into(), Value::from(cols));
                fields.insert("rows".into(), Value::from(rows));
                fields.insert("layoutMode".into(), Value::from(layout.mode.as_str()));
                fields.insert("activeRoot".into(), Value::from("TranscriptShell"));
                fields.insert("messageCount".into(), Value::from(message_count));
                fields.insert(
                    "staticEventsLength".into(),
                    Value::from(props.static_events.len()),
                );
                fields.insert(
                    "activeEventsLength".into(),
                    Value::from(props.active_events.len()),
                );
                fields.insert(
                    "uiStateKind".into(),
                    Value::from(ui_state_kind(props.ui_state)),
                );
                fields.insert(
                    "selectedLayoutMode".into(),
                    Value::from(startup_header_mode.as_str()),
                );
                fields.insert("selectedLogoVariant".into(), Value::from(variant));
                fields.insert(
                    "logoBranchSelected".into(),
                    Value::from(variant != "none" && variant != "wordmark"),
                );
                fields.insert(
                    "logoHiddenReason".into(),
                    logo_hidden_reason(
                        startup_header_mode,
                        variant,
                        intro_inner_width,
                        no_ascii_logo,
                    )
                    .map_or(Value::Null, Value::from),
                );
                fields.insert("composerCount".into(), Value::from(u8::from(props.visible)));
                fields.insert("footerCount".into(), Value::from(u8::from(props.visible)));
                fields.insert(
                    "homeScreenRendererUsed".into(),
                    Value::from(home_screen_active),
                );
                fields.insert(
                    "staticItemCount".into(),
                    Value::from(props.static_events.len()),
                );
                fields.insert(
                    "liveRowCount".into(),
                    Value::from(props.active_events.len()),
                );
                fields.insert("liveRowsHidden".into(), Value::from(live_rows_hidden));
                fields.insert("clearCount".into(), Value::from(props.clear_count));
                fields
            });
        }

        let cramped = layout.is_cramped;
        let listed = if compact_home { 0 } else { static_count };
        let (written, live) = if cramped {
            // The scrolling list is unmounted by the message and starts over when it is back.
            mount.static_mounted = false;
            mount.static_index = 0;
            let element: Element = BoxNode::new()
                .width(shell_width(u16::try_from(cols).ok()))
                .height(1)
                .overflow(Overflow::Hidden)
                .child(TextNode::new(CRAMPED_MESSAGE).wrap(TextWrap::Truncate))
                .into();
            let frame = render_frame(&element, cols);
            (Vec::new(), frame.lines)
        } else {
            if !mount.static_mounted {
                mount.static_mounted = true;
                mount.static_index = 0;
            }
            let start = mount.static_index.min(listed);
            mount.static_index = listed;
            // A hidden screen writes nothing.
            let mut written = Vec::new();
            for row in static_items()
                .take(if props.visible { listed } else { 0 })
                .skip(start)
                .flat_map(|item| &item.rows)
            {
                match drawn_line(row, props.theme, cols) {
                    Some(line) => written.push(line),
                    None => written.extend(laid_out_lines(row, props.theme, cols)),
                }
            }
            // The reference writes nothing for a list that prints as a single blank row.
            if matches!(written.as_slice(), [only] if only.runs.is_empty()) {
                written.clear();
            }
            let logo = props.logo_image_id.zip(logo_size);
            let mut root = BoxNode::new()
                .flex_direction(FlexDirection::Column)
                .width(Dimension::percent(100))
                .display(if props.visible {
                    Display::Flex
                } else {
                    Display::None
                });
            if compact_home {
                root = root.child(native_rows_item(&visible_live_rows, props.theme, logo)?);
            }
            if spacer_rows > 0 {
                root = root.child(BoxNode::new().height(spacer_rows));
            }
            if !compact_home {
                root = root.child(native_rows_item(&visible_live_rows, props.theme, None)?);
            }
            if props.visible
                && let Some(notice) = props.notice.filter(|notice| !notice.is_empty())
            {
                let mut text = TextNode::new(notice).wrap(TextWrap::Truncate);
                if let Some(color) = props.theme.raw(ThemeToken::Success) {
                    text = text.color(color);
                }
                root = root.child(
                    BoxNode::new()
                        .width(Dimension::percent(100))
                        .padding_x(1)
                        .child(text),
                );
            }
            if props.visible
                && let Some(composer) = props.composer
            {
                root = root.child(composer.clone());
            }
            (written, render_frame(&root.into(), cols).lines)
        };
        let history_written = written.len();
        self.history.extend(written);

        let frame = TranscriptFrame {
            generation: self.generation,
            clear_count: props.clear_count,
            cols,
            repaint_generation: props.repaint_generation,
            theme: props.theme_name.to_string(),
            live,
            history_written,
            history_reset,
            visible: props.visible,
            cramped,
            history_reflow_pending: finished.result.pending,
            startup_live,
            startup_responsive,
            compact_home,
            live_rows_hidden,
            spacer_rows,
            logo_size,
            animating: can_animate,
            logo_graphic_wanted,
        };
        self.last_frame = Some(frame.clone());
        Ok(frame)
    }
}

/// What the startup header item is built from besides the props.
struct IntroInputs {
    startup_header_mode: StartupHeaderMode,
    model_label: Option<String>,
    logo_size: Option<StartupLogoSize>,
    header_layout: ResponsiveHeader,
    committed: bool,
    compact_style: bool,
}

/// The startup header item for this frame.
fn build_intro_item(
    props: &TranscriptShellProps<'_>,
    inputs: IntroInputs,
    env: &ubume_core::env::Env,
) -> IntroRenderTimelineItem {
    let IntroInputs {
        startup_header_mode,
        model_label,
        logo_size,
        header_layout,
        committed,
        compact_style,
    } = inputs;
    use super::timeline_items::IntroItemParams;
    let layout: Layout = props.layout.layout();
    let tri = |value: Option<&str>| value.map_or(Tri::Null, |text| Tri::Value(text.to_string()));
    build_intro_render_item(
        IntroItemParams {
            auth_state: props.auth_state,
            workspace_label: props.workspace_label.to_string(),
            layout,
            startup_header_mode: Some(startup_header_mode),
            provider_label: props
                .runtime_summary
                .map(|summary| summary.provider_label.clone()),
            model_label,
            middle_line: Some(props.startup_header_middle_line),
            startup_model_label: tri(props.startup_model_label),
            usage_label: tri(props.startup_usage_label),
            workspace_path: Some(format_workspace_branding_path(
                props.workspace_root.unwrap_or(""),
                props.host,
            )),
            logo_style: Some(props.logo_style),
            logo_size: logo_size.map_or(Tri::Null, Tri::Value),
            header_layout: if (props.logo_style == StartupLogoStyle::Normal
                && env.get("UBUME_COMPACT_LOGO") == Some("1"))
                || (compact_style && committed)
            {
                None
            } else {
                Some(header_layout)
            },
        },
        env,
    )
}

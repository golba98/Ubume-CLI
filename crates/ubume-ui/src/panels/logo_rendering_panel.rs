//! The startup logo renderer picker: the renderers in a [`super::selection_panel`] list, the
//! renderer that would actually be used (and why) on a status line, and a live preview of the
//! compact startup header drawn with the highlighted renderer.
//!
//! Highlighting a renderer only previews it; Enter on a renderer chooses it, and "Preview /
//! Replay" (or `r`) replays the logo animation. With 13 rows or more the preview sits above
//! the list; on shorter panels a replay switches to a preview-only screen (at most 5 rows)
//! that Esc or Enter leaves, and `r` replays again. Without a panel layout the panel assumes
//! 16 rows by 80 columns.
//!
//! The preview is remounted on every replay: its animation and terminal image start afresh.
//! [`LogoRenderingPanelState::commit`] mounts and unmounts the parts after each change, as
//! React commits a render, and hands back the image work the preview needs.

use ubume_core::Millis;
use ubume_core::config::settings::StartupLogoRendering;
use ubume_core::shared::startup_logo_dimensions::STARTUP_LOGO_BASE_SIZE;
use ubume_core::terminal::startup_graphics::{
    GraphicsCapabilities, StartupGraphicsChannel, logo_renderer_status,
};
use ubume_layout::{BoxNode, Dimension, Element, FlexDirection, Overflow, TextNode, TextWrap};
use ubume_term::input::Key;

use super::selection_panel::{
    self, SelectionItem, SelectionPanelAction, SelectionPanelProps, SelectionPanelState,
};
use crate::layout::{LayoutMode, PanelLayout};
use crate::render::startup_animation::{
    STARTUP_LOGO_FRAMES, StartupLogoAnimationFrame, final_startup_logo_frame,
};
use crate::render::startup_graphic_row::startup_graphic_row;
use crate::render::startup_logo_layout::BASE_STARTUP_LOGO_SIZE;
use crate::render::use_startup_logo_animation::StartupLogoAnimation;
use crate::render::use_startup_logo_graphic::{
    LogoGraphicInputs, LogoGraphicUpdate, StartupLogoGraphic,
};
use crate::rows::{Row, Tone};
use crate::theme::{Theme, ThemeToken};
use crate::timeline::measure::startup_branding_rows::{
    IntroRenderTimelineItem, build_compact_startup_rows,
};

/// The list item that replays the preview instead of choosing a renderer.
pub const PREVIEW_VALUE: &str = "preview";

const TITLE: &str = "Logo Rendering";
const SUBTITLE: &str = "Preview uses the actual terminal renderer";
const PREVIEW_HINT: &str = "r replay · Esc back";
/// The preview's height: the compact header's three rows.
const PREVIEW_ROWS: u16 = 3;
/// The narrowest preview that may draw the logo as a terminal image.
const MIN_IMAGE_COLUMNS: usize = 40;
/// The fewest rows that show the preview above the list.
const MIN_INLINE_ROWS: usize = 13;

/// What the panel is drawn from.
#[derive(Debug, Clone, Copy)]
pub struct LogoRenderingPanelProps<'a> {
    /// The saved renderer, marked in the list and highlighted first.
    pub value: StartupLogoRendering,
    /// The startup header the preview draws.
    pub item: &'a IntroRenderTimelineItem,
    /// Whether the startup animation is turned on in the preferences.
    pub animation: bool,
    /// Whether the environment turns startup animations off (`UBUME_NO_STARTUP_ANIMATION`
    /// set to `1`).
    pub animation_disabled: bool,
    /// What the terminal confirmed for startup images.
    pub capabilities: &'a GraphicsCapabilities,
    /// The output's color depth in bits, when it can tell.
    pub color_depth: Option<u32>,
    /// Whether the panel holds keyboard focus; keys are ignored without it.
    pub focused: bool,
}

impl LogoRenderingPanelProps<'_> {
    fn true_color(&self) -> bool {
        self.color_depth.is_some_and(|depth| depth >= 24)
    }
}

/// What the panel asks the application to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogoRenderingPanelAction {
    /// Save this renderer (`onSelect`).
    Select(StartupLogoRendering),
    /// Close the panel (`onCancel`).
    Cancel,
}

/// What a commit asks of the caller.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LogoRenderingCommit {
    /// A focusable part mounted: it takes the focus when nothing holds it.
    pub focus: bool,
    /// The preview image's work: a capability query, an image or frames to prepare.
    pub graphic: LogoGraphicUpdate,
}

/// The panel layout the panel uses: the shell's, or 16 rows by 80 columns.
fn effective_layout(panel_layout: Option<&PanelLayout>) -> PanelLayout {
    panel_layout.copied().unwrap_or(PanelLayout {
        mode: LayoutMode::Regular,
        available_rows: 16,
        available_cols: 80,
    })
}

fn is_inline(layout: &PanelLayout) -> bool {
    layout.available_rows >= MIN_INLINE_ROWS
}

/// The layout the list gets: what the preview and the status line leave.
fn list_layout(layout: &PanelLayout) -> PanelLayout {
    let taken = if is_inline(layout) {
        4
    } else if layout.available_rows >= 4 {
        1
    } else {
        0
    };
    PanelLayout {
        available_rows: (layout.available_rows as i64 - taken).max(1) as usize,
        ..*layout
    }
}

/// The list: every renderer (the saved one marked), then the replay item.
pub fn logo_rendering_items(value: StartupLogoRendering) -> Vec<SelectionItem> {
    StartupLogoRendering::ALL
        .iter()
        .map(|renderer| {
            let mark = if *renderer == value { "  ✓" } else { "" };
            SelectionItem::new(format!("{}{mark}", renderer.label()), renderer.id())
        })
        .chain([SelectionItem::new("Preview / Replay", PREVIEW_VALUE)])
        .collect()
}

/// The mounted preview; a replay mounts a new one.
#[derive(Debug, Clone, PartialEq)]
struct Preview {
    generation: u64,
    animation: StartupLogoAnimation,
    graphic: StartupLogoGraphic,
}

impl Preview {
    fn unmount(&mut self) {
        self.animation.unmount();
        self.graphic.unmount();
    }
}

/// The focusable part that is mounted.
#[derive(Debug, Clone, PartialEq)]
enum Keys {
    /// Nothing yet (before the first commit).
    None,
    /// The renderer list.
    List(SelectionPanelState),
    /// The preview-only screen's keys.
    Preview,
}

/// The panel's own state.
#[derive(Debug, Clone, PartialEq)]
pub struct LogoRenderingPanelState {
    selected: StartupLogoRendering,
    generation: u64,
    playing: bool,
    preview_only: bool,
    keys: Keys,
    preview: Option<Preview>,
}

impl LogoRenderingPanelState {
    /// The state when the panel mounts: the saved renderer highlighted and previewed.
    pub fn new(value: StartupLogoRendering) -> LogoRenderingPanelState {
        LogoRenderingPanelState {
            selected: value,
            generation: 0,
            playing: false,
            preview_only: false,
            keys: Keys::None,
            preview: None,
        }
    }

    /// The renderer being previewed.
    pub fn selected(&self) -> StartupLogoRendering {
        self.selected
    }

    /// The list's highlight and scroll position; `None` on the preview-only screen.
    pub fn list(&self) -> Option<&SelectionPanelState> {
        match &self.keys {
            Keys::List(list) => Some(list),
            _ => None,
        }
    }

    /// Whether the preview-only screen is shown.
    pub fn preview_only(&self) -> bool {
        self.preview_only
    }

    /// How many times the preview was replayed. Each replay is a preview of its own.
    pub fn replays(&self) -> u64 {
        self.generation
    }

    fn animate(&self, props: &LogoRenderingPanelProps<'_>) -> bool {
        self.playing && props.animation && !props.animation_disabled
    }

    /// Mounts and unmounts the list, the preview-only keys and the preview to match the
    /// state, passes the preview's animation its input and runs the preview image's effects,
    /// as React commits a render. Call after every change of state or props, including the
    /// first draw; `channel` is the output's startup graphics channel when one is
    /// registered.
    pub fn commit(
        &mut self,
        props: &LogoRenderingPanelProps<'_>,
        panel_layout: Option<&PanelLayout>,
        theme: &Theme,
        channel: Option<&mut StartupGraphicsChannel>,
        now: Millis,
    ) -> LogoRenderingCommit {
        let layout = effective_layout(panel_layout);
        let mut commit = LogoRenderingCommit::default();
        if self.preview_only {
            if !matches!(self.keys, Keys::Preview) {
                self.keys = Keys::Preview;
                commit.focus = true;
            }
        } else {
            let items = logo_rendering_items(props.value);
            let list_layout = list_layout(&layout);
            if !matches!(self.keys, Keys::List(_)) {
                self.keys = Keys::List(SelectionPanelState::new(&items, Some(self.selected.id())));
                commit.focus = true;
            }
            if let Keys::List(list) = &mut self.keys {
                list.sync_effects(&list_props(&items, props.focused), Some(&list_layout));
            }
        }
        let animate = self.animate(props);
        if self.preview_only || is_inline(&layout) {
            match &mut self.preview {
                Some(preview) if preview.generation == self.generation => {
                    preview.animation.set_enabled(animate, now);
                }
                current => {
                    if let Some(old) = current {
                        old.unmount();
                    }
                    *current = Some(Preview {
                        generation: self.generation,
                        animation: StartupLogoAnimation::new(animate, now),
                        graphic: StartupLogoGraphic::new(true),
                    });
                }
            }
        } else if let Some(mut old) = self.preview.take() {
            old.unmount();
        }
        if let Some(preview) = &mut self.preview {
            commit.graphic = preview.graphic.update(
                &LogoGraphicInputs {
                    frame: preview.animation.frame(),
                    requested: self.selected,
                    enabled: layout.available_cols >= MIN_IMAGE_COLUMNS,
                    size: STARTUP_LOGO_BASE_SIZE,
                    paused: false,
                    theme,
                    color_depth: props.color_depth,
                },
                channel,
            );
        }
        commit
    }

    /// When the preview's animation next moves, if it is running.
    pub fn next_deadline(&self) -> Option<Millis> {
        self.preview
            .as_ref()
            .and_then(|preview| preview.animation.next_deadline())
    }

    /// Runs the preview animation's due timer at `now`; returns whether its frame changed.
    /// Commit again afterwards so the image follows the frame.
    pub fn fire(&mut self, now: Millis) -> bool {
        self.preview
            .as_mut()
            .is_some_and(|preview| preview.animation.fire(now))
    }

    /// The preview's logo image state, for handing back prepared images
    /// ([`StartupLogoGraphic::complete`]).
    pub fn graphic_mut(&mut self) -> Option<&mut StartupLogoGraphic> {
        self.preview.as_mut().map(|preview| &mut preview.graphic)
    }

    fn replay(&mut self, inline: bool) {
        self.generation += 1;
        self.playing = true;
        if !inline {
            self.preview_only = true;
        }
    }

    /// Handles one key, as the list's or the preview-only screen's `useInput` handler does.
    /// Nothing happens unless `props.focused`.
    ///
    /// `rendered` is the state as last drawn. Every key of one stdin chunk goes to the part
    /// that was drawn, before the next draw.
    pub fn input(
        &mut self,
        rendered: &LogoRenderingPanelState,
        input: &str,
        key: &Key,
        props: &LogoRenderingPanelProps<'_>,
        panel_layout: Option<&PanelLayout>,
    ) -> Vec<LogoRenderingPanelAction> {
        if !props.focused {
            return Vec::new();
        }
        let layout = effective_layout(panel_layout);
        let inline = is_inline(&layout);
        match &rendered.keys {
            Keys::None => Vec::new(),
            Keys::Preview => {
                if key.escape || key.return_key {
                    self.preview_only = false;
                    self.playing = false;
                } else if input == "r" {
                    self.replay(inline);
                }
                Vec::new()
            }
            Keys::List(drawn) => {
                let items = logo_rendering_items(props.value);
                let Keys::List(list) = &mut self.keys else {
                    return Vec::new();
                };
                let actions = list.input(
                    drawn,
                    input,
                    key,
                    &list_props(&items, props.focused),
                    Some(&list_layout(&layout)),
                );
                let mut out = Vec::new();
                for action in actions {
                    match action {
                        SelectionPanelAction::Highlight(value) => {
                            if let Some(renderer) = StartupLogoRendering::from_id(&value) {
                                self.selected = renderer;
                                self.playing = false;
                            }
                        }
                        SelectionPanelAction::Select(value) => {
                            match StartupLogoRendering::from_id(&value) {
                                Some(renderer) => {
                                    out.push(LogoRenderingPanelAction::Select(renderer));
                                }
                                None => self.replay(inline),
                            }
                        }
                        SelectionPanelAction::Replay => self.replay(inline),
                        SelectionPanelAction::Cancel => {
                            out.push(LogoRenderingPanelAction::Cancel);
                        }
                    }
                }
                out
            }
        }
    }
}

fn list_props(items: &[SelectionItem], focused: bool) -> SelectionPanelProps<'_> {
    SelectionPanelProps {
        title: TITLE,
        subtitle: SUBTITLE,
        items,
        replay: true,
        focused,
    }
}

fn colored(text: TextNode, color: Option<&str>) -> TextNode {
    match color {
        Some(color) => text.color(color),
        None => text,
    }
}

/// One header row drawn as text: its spans in their tones, cut at the panel's edge.
fn row_view(row: &Row, theme: &Theme) -> Element {
    let tone = |tone: Option<Tone>| tone.and_then(|tone| theme.raw(tone.theme_token()));
    let text = row.spans.iter().fold(
        TextNode::empty().wrap(TextWrap::TruncateEnd),
        |text, span| {
            let mut node = colored(TextNode::new(span.text.clone()), tone(span.tone));
            if let Some(background) = tone(span.background_tone) {
                node = node.background_color(background);
            }
            if let Some(bold) = span.bold {
                node = node.bold(bold);
            }
            if let Some(italic) = span.italic {
                node = node.italic(italic);
            }
            if let Some(underline) = span.underline {
                node = node.underline(underline);
            }
            if let Some(strikethrough) = span.strikethrough {
                node = node.strikethrough(strikethrough);
            }
            text.span(node)
        },
    );
    BoxNode::new()
        .width(Dimension::percent(100))
        .overflow(Overflow::Hidden)
        .child(text)
        .into()
}

/// The preview: the compact header at the panel's width, three rows high.
fn preview_view(
    props: &LogoRenderingPanelProps<'_>,
    state: &LogoRenderingPanelState,
    theme: &Theme,
    width: usize,
) -> BoxNode {
    let mounted = state
        .preview
        .as_ref()
        .filter(|preview| preview.generation == state.generation);
    // A preview that is about to mount draws its first frame.
    let frame: &StartupLogoAnimationFrame = match mounted {
        Some(preview) => preview.animation.frame(),
        None if state.animate(props) => &STARTUP_LOGO_FRAMES[0],
        None => final_startup_logo_frame(),
    };
    let image = mounted.and_then(|preview| preview.graphic.image_id());
    let rows = build_compact_startup_rows(props.item, width, frame).unwrap_or_default();
    BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .height(PREVIEW_ROWS)
        .flex_shrink(0)
        .overflow(Overflow::Hidden)
        .children(rows.iter().enumerate().map(|(index, row)| {
            image
                .and_then(|id| {
                    startup_graphic_row(row, id, index as u32, 0, BASE_STARTUP_LOGO_SIZE, theme)
                        .ok()
                })
                .unwrap_or_else(|| row_view(row, theme))
        }))
}

/// The panel as a layout element. Draw it in the panel stage.
pub fn view(
    props: &LogoRenderingPanelProps<'_>,
    state: &LogoRenderingPanelState,
    theme: &Theme,
    panel_layout: Option<&PanelLayout>,
) -> Element {
    let layout = effective_layout(panel_layout);
    let rows = layout.available_rows;
    let muted = theme.raw(ThemeToken::TextMuted);
    let status = logo_renderer_status(state.selected, props.capabilities, props.true_color());
    let status_line = || colored(TextNode::new(status.clone()), muted).wrap(TextWrap::Truncate);
    let preview = || preview_view(props, state, theme, layout.available_cols);
    if state.preview_only {
        let mut screen = BoxNode::new()
            .flex_direction(FlexDirection::Column)
            .height(rows.min(5) as u16)
            .overflow(Overflow::Hidden)
            .child(preview());
        if rows >= 5 {
            screen = screen.child(status_line());
        }
        if rows >= 4 {
            screen = screen.child(colored(TextNode::new(PREVIEW_HINT), muted));
        }
        return screen.into();
    }
    let items = logo_rendering_items(props.value);
    let list_layout = list_layout(&layout);
    let fresh;
    let list = match &state.keys {
        Keys::List(list) => list,
        // A list that is about to mount draws its first state.
        Keys::None | Keys::Preview => {
            fresh = SelectionPanelState::new(&items, Some(state.selected.id()));
            &fresh
        }
    };
    let mut panel = BoxNode::new().flex_direction(FlexDirection::Column);
    if is_inline(&layout) {
        panel = panel.child(preview());
    }
    if rows >= 4 {
        panel = panel.child(status_line());
    }
    panel
        .child(selection_panel::view(
            &list_props(&items, props.focused),
            list,
            theme,
            Some(&list_layout),
        ))
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timeline::measure::startup_branding_rows::IntroDetails;
    use ubume_core::config::settings::StartupLogoStyle;
    use ubume_core::terminal::startup_graphics::NO_GRAPHICS;
    use ubume_json::Tri;
    use ubume_layout::render_to_string;

    /// The header item of the reference's colocated tests.
    fn item() -> IntroRenderTimelineItem {
        IntroRenderTimelineItem {
            key: "preview".into(),
            padded: false,
            intro: IntroDetails {
                version: "runtime".into(),
                layout_mode: LayoutMode::Regular,
                startup_header_mode: None,
                auth_label: String::new(),
                workspace_label: String::new(),
                provider_label: Tri::Value("Current Provider".into()),
                model_label: Tri::Absent,
                middle_line: None,
                startup_model_label: Tri::Absent,
                usage_label: Tri::Absent,
                workspace_path: Tri::Value("~/actual-workspace".into()),
                logo_style: Some(StartupLogoStyle::Minimal),
                logo_size: Tri::Absent,
                header_layout: None,
            },
        }
    }

    fn key(edit: impl FnOnce(&mut Key)) -> Key {
        let mut key = Key::default();
        edit(&mut key);
        key
    }

    /// The panel inside the reference test's 80-column panel layout.
    struct Harness {
        state: LogoRenderingPanelState,
        item: IntroRenderTimelineItem,
        layout: PanelLayout,
        focused: bool,
    }

    impl Harness {
        fn new(rows: usize) -> Harness {
            let mut harness = Harness {
                state: LogoRenderingPanelState::new(StartupLogoRendering::Auto),
                item: item(),
                layout: PanelLayout {
                    mode: LayoutMode::Regular,
                    available_rows: rows,
                    available_cols: 80,
                },
                focused: true,
            };
            harness.commit();
            harness
        }

        fn props(&self) -> LogoRenderingPanelProps<'_> {
            LogoRenderingPanelProps {
                value: StartupLogoRendering::Auto,
                item: &self.item,
                animation: false,
                animation_disabled: false,
                capabilities: &NO_GRAPHICS,
                color_depth: None,
                focused: self.focused,
            }
        }

        fn commit(&mut self) {
            let layout = self.layout;
            let mut state = self.state.clone();
            let commit = state.commit(&self.props(), Some(&layout), Theme::dark(), None, 0.0);
            self.state = state;
            if commit.focus {
                self.focused = true;
            }
        }

        /// One stdin read, then a draw.
        fn press(&mut self, input: &str, key: Key) -> Vec<LogoRenderingPanelAction> {
            let rendered = self.state.clone();
            let layout = self.layout;
            let mut state = self.state.clone();
            let actions = state.input(&rendered, input, &key, &self.props(), Some(&layout));
            self.state = state;
            self.commit();
            actions
        }

        fn frame(&self) -> String {
            let element = view(
                &self.props(),
                &self.state,
                Theme::dark(),
                Some(&self.layout),
            );
            ubume_text::ansi::strip(&render_to_string(&element, 100)).into_owned()
        }
    }

    // The colocated reference tests, `LogoRenderingPanel.test.tsx`: one per row count.
    fn renderer_preview_stays_bounded_and_never_commits_on_highlight_or_replay(rows: usize) {
        let mut harness = Harness::new(rows);
        let mut chosen = Vec::new();
        let mut closed = false;
        let mut record = |actions: Vec<LogoRenderingPanelAction>| {
            for action in actions {
                match action {
                    LogoRenderingPanelAction::Select(value) => chosen.push(value),
                    LogoRenderingPanelAction::Cancel => closed = true,
                }
            }
        };
        record(harness.press("", key(|key| key.down_arrow = true)));
        record(harness.press("r", Key::default()));
        let frame = harness.frame();
        assert!(frame.contains("Current Provider"), "{frame}");
        assert!(frame.contains("actual-workspace"), "{frame}");
        assert!(frame.trim_end().split('\n').count() <= rows, "{frame}");
        // The kitty keyboard protocol's Escape, which keeps the focus.
        record(harness.press("", key(|key| key.escape = true)));
        if rows < 13 {
            record(harness.press("", key(|key| key.return_key = true)));
        }
        if rows < 13 {
            assert!(!closed, "Escape returns from compact preview to list");
            assert_eq!(chosen, vec![StartupLogoRendering::Kitty]);
        } else {
            assert!(closed);
            assert!(chosen.is_empty());
        }
    }

    #[test]
    fn renderer_preview_at_3_rows_stays_bounded_and_never_commits_on_highlight_or_replay() {
        renderer_preview_stays_bounded_and_never_commits_on_highlight_or_replay(3);
    }

    #[test]
    fn renderer_preview_at_4_rows_stays_bounded_and_never_commits_on_highlight_or_replay() {
        renderer_preview_stays_bounded_and_never_commits_on_highlight_or_replay(4);
    }

    #[test]
    fn renderer_preview_at_5_rows_stays_bounded_and_never_commits_on_highlight_or_replay() {
        renderer_preview_stays_bounded_and_never_commits_on_highlight_or_replay(5);
    }

    #[test]
    fn renderer_preview_at_6_rows_stays_bounded_and_never_commits_on_highlight_or_replay() {
        renderer_preview_stays_bounded_and_never_commits_on_highlight_or_replay(6);
    }

    #[test]
    fn renderer_preview_at_16_rows_stays_bounded_and_never_commits_on_highlight_or_replay() {
        renderer_preview_stays_bounded_and_never_commits_on_highlight_or_replay(16);
    }
}

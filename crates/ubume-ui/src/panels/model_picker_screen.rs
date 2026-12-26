//! The model picker overlay (`model-picker` screen): lists the active provider's models and
//! lets the user choose a model and its reasoning (Default or a level, a thinking budget, or
//! Gemini effort variants), reporting the choice as [`ModelPickerAction::Select`].
//!
//! Drawing and keys live here; selection rules, variant grouping and the responsive window
//! are the pure functions of [`super::model_picker_model`]. For Google and Antigravity the
//! per-effort Gemini variants are shown as one row per family.
//!
//! The application keeps a [`ModelPickerState`] while the picker is open and calls
//! [`ModelPickerState::sync`] whenever the model list, the provider label or the active model
//! or reasoning changes (model discovery can refresh or shrink the list, and another surface
//! can change the active route); the draft then follows its model or keeps its row.
//!
//! Keys, while focused: Up/Down or `k`/`j` move, Home/End and Page Up/Page Down jump,
//! Left/Right or `h`/`l` change the reasoning, `A`/`D` set an automatic or disabled thinking
//! budget, `R` refreshes (when the caller offers it), Enter selects, Esc or Ctrl+C/Ctrl+Q
//! cancel. Enter on an empty list cancels with [`ModelPickerCloseReason::EmptySelection`].

use ubume_core::models::codex_model_capabilities::{CodexModelCapability, ModelCapabilitySource};
use ubume_core::models::reasoning_control::{KnownReasoning, reasoning_tool};
use ubume_core::perf::{Channel, trace};
use ubume_core::provider_launcher::types::ProviderId;
use ubume_core::provider_runtime::types::ReasoningControl;
use ubume_json::{Object, Value};
use ubume_layout::{
    BorderStyle, BoxNode, Dimension, Element, FlexDirection, Overflow, TextNode, TextWrap,
};
use ubume_term::input::Key;
use ubume_text::{clamp_visual, string_width};

use super::model_picker_model::{
    ModelPickerSelection, ModelPickerSelectionAction, ModelPickerWindow, ModelPickerWindowMode,
    ModelPickerWindowParams, PickerStep, calculate_model_picker_window,
    collapse_gemini_effort_variants, get_compact_model_name, get_model_name,
    get_model_source_marker, get_variant_reasoning, init_model_picker_selection,
    is_model_identified_by, model_picker_selection_reducer, resolve_variant_model_id,
};
use crate::input::focus::FocusTargetId;
use crate::layout::{
    ActivePanelLayout, AppLayoutBudget, Layout, LayoutMode, PanelLayout, PickerPanelGeometry,
    PickerPanelGeometryInput, resolve_picker_panel_geometry,
};
use crate::theme::{Theme, ThemeToken};

/// The provider named when the caller names none.
pub const DEFAULT_MODEL_PICKER_PROVIDER_LABEL: &str = "OpenAI";

/// The narrowest the picker's box gets when its width comes from the terminal.
const MIN_PANEL_WIDTH: usize = 38;
/// The fewest usable columns when they come from the terminal.
const MIN_AVAILABLE_COLS: usize = 20;
/// The highlight marker column.
const MARKER_WIDTH: usize = 2;
/// The current-model check column.
const CHECK_WIDTH: usize = 2;

/// Where a picker gets its size: the terminal layout, and what the shell provides around the
/// panel (its panel layout, the measured panel box, the row budget and the app's layout
/// budget). Explicit values given to the picker are merged in by the caller: an explicit
/// measured box or row budget replaces the shell's, and an explicit panel layout wins over
/// everything.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PickerLayout {
    /// The terminal layout; a 120 by 24 regular terminal is assumed without one.
    pub layout: Option<Layout>,
    /// The terminal's content width, when the layout comes from a full viewport.
    pub content_width: Option<usize>,
    /// An explicit panel layout, which wins over the shell's.
    pub panel_layout: Option<PanelLayout>,
    /// The panel layout the shell provides.
    pub shell_panel_layout: Option<PanelLayout>,
    /// The measured panel box.
    pub active_panel_layout: Option<ActivePanelLayout>,
    /// The rows the panel may use.
    pub available_rows: Option<usize>,
    /// The shell's division of the terminal.
    pub app_layout_budget: Option<AppLayoutBudget>,
    /// `UBUME_NO_ASCII_LOGO=1`: the block-letter logo is never shown.
    pub no_ascii_logo: bool,
}

impl PickerLayout {
    /// The picker's box and text widths and its panel layout.
    pub fn geometry(
        &self,
        min_panel_width: usize,
        min_available_cols: usize,
    ) -> PickerPanelGeometry {
        resolve_picker_panel_geometry(PickerPanelGeometryInput {
            layout: self.layout,
            content_width: self.layout.and(self.content_width),
            panel_layout: self.panel_layout,
            context_panel_layout: self.shell_panel_layout,
            active_panel_layout: self.active_panel_layout,
            available_rows: self.available_rows,
            min_panel_width,
            min_available_cols,
            no_ascii_logo: self.no_ascii_logo,
        })
    }
}

/// What the model picker is drawn from.
#[derive(Debug, Clone, Copy)]
pub struct ModelPickerProps<'a> {
    /// The models as discovered; Gemini effort variants are grouped for Google and
    /// Antigravity.
    pub models: &'a [CodexModelCapability],
    /// The active model id.
    pub current_model: &'a str,
    /// The reasoning picked for the active model; empty for Default.
    pub current_reasoning: &'a str,
    /// The provider whose models are listed.
    pub provider_id: ProviderId,
    /// The provider's name ([`DEFAULT_MODEL_PICKER_PROVIDER_LABEL`] when the caller has none).
    pub active_provider_label: &'a str,
    /// Discovery is still running (shown while the list is empty).
    pub is_loading: bool,
    /// Shown for an empty list after discovery, instead of "No models available.".
    pub empty_message: Option<&'a str>,
    /// Replaces the "Choose a … model" line.
    pub route_text_override: Option<&'a str>,
    /// Whether the caller offers a refresh (`onRefresh`): `R` asks for it.
    pub refresh: bool,
    /// A line about a refresh in progress or its outcome.
    pub refresh_message: Option<&'a str>,
    /// Whether the picker holds keyboard focus; keys are ignored without it.
    pub focused: bool,
}

ubume_core::string_enum! {
    /// Why the picker closed without a choice.
    pub enum ModelPickerCloseReason {
        /// Esc, Ctrl+C or Ctrl+Q.
        Escape = "escape" => "Escape",
        /// Enter on an empty list.
        EmptySelection = "empty-selection" => "Empty selection",
    }
}

/// What the picker asks the application to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelPickerAction {
    /// Use `model` with `reasoning` (`onSelect`); for a grouped Gemini row, `model` is the
    /// variant of the chosen effort.
    Select {
        /// The model id to use.
        model: String,
        /// The reasoning value to use.
        reasoning: String,
    },
    /// Discover the models again (`onRefresh`).
    Refresh,
    /// Close the picker (`onCancel`).
    Cancel(ModelPickerCloseReason),
}

/// Whether Gemini effort variants are grouped for this provider.
fn is_antigravity(label: &str) -> bool {
    label == "Google" || label.to_lowercase().contains("antigravity")
}

/// The list the picker shows for `props`.
fn displayed_models(props: &ModelPickerProps<'_>) -> Vec<CodexModelCapability> {
    let mut models = if is_antigravity(props.active_provider_label) {
        collapse_gemini_effort_variants(props.models)
    } else {
        props.models.to_vec()
    };
    // The row in use has the pick in use, also when the highlight comes back to it.
    if let Some(row) = models
        .iter_mut()
        .find(|model| is_model_identified_by(model, props.current_model))
    {
        row.reasoning_preference = Some(
            get_variant_reasoning(Some(row), props.current_model)
                .unwrap_or_else(|| props.current_reasoning.to_string()),
        );
    }
    models
}

/// The picker's own state: the displayed list, the draft and the scroll position.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelPickerState {
    models: Vec<CodexModelCapability>,
    /// The draft: highlighted row and drafted reasoning.
    pub selection: ModelPickerSelection,
    /// The first visible row as of the last draw.
    pub scroll_offset: usize,
    /// The window start the scroll offset last followed.
    last_start: Option<usize>,
    /// The active model and reasoning the draft was last synchronised with.
    active: (String, String),
}

impl ModelPickerState {
    /// The state when the picker opens: the active model highlighted with its reasoning, and
    /// the list scrolled to show it.
    pub fn new(props: &ModelPickerProps<'_>, layout: &PickerLayout) -> ModelPickerState {
        let models = displayed_models(props);
        trace(Channel::Input, "model_picker_panel_mounted", || {
            let mut fields = Object::new();
            fields.insert(
                "focusTarget".into(),
                Value::from(FocusTargetId::ModelPicker.id()),
            );
            fields.insert("modelCount".into(), Value::from(models.len()));
            fields.insert("isLoading".into(), Value::from(props.is_loading));
            fields
        });
        let selection =
            init_model_picker_selection(&models, props.current_model, props.current_reasoning);
        let mut state = ModelPickerState {
            models: Vec::new(),
            selection,
            scroll_offset: 0,
            last_start: None,
            active: (
                props.current_model.to_string(),
                props.current_reasoning.to_string(),
            ),
        };
        state.apply_sync(models, props, layout);
        state
    }

    /// The rows the picker shows (Gemini variants grouped for Google and Antigravity).
    pub fn models(&self) -> &[CodexModelCapability] {
        &self.models
    }

    /// Keeps the draft valid after the model list, the provider label or the active model or
    /// reasoning changed. The highlight stays on its model while it is listed; a new active
    /// model or reasoning resets the drafted reasoning to it. Draw afterwards.
    pub fn sync(&mut self, props: &ModelPickerProps<'_>, layout: &PickerLayout) {
        self.apply_sync(displayed_models(props), props, layout);
    }

    fn apply_sync(
        &mut self,
        models: Vec<CodexModelCapability>,
        props: &ModelPickerProps<'_>,
        layout: &PickerLayout,
    ) {
        self.models = models;
        // The draw with the new list and the old draft moves the scroll position first.
        self.follow_window_start(props, layout);
        let active_changed =
            self.active.0 != props.current_model || self.active.1 != props.current_reasoning;
        self.active = (
            props.current_model.to_string(),
            props.current_reasoning.to_string(),
        );
        self.selection = model_picker_selection_reducer(
            &self.selection,
            ModelPickerSelectionAction::Sync {
                models: &self.models,
                current_model: props.current_model,
                current_reasoning: props.current_reasoning,
                active_changed,
            },
        );
        self.sync_effects(props, layout);
    }

    /// Records the drawn window's start as the scroll offset when it moved; returns whether
    /// the offset changed (which draws again).
    fn follow_window_start(&mut self, props: &ModelPickerProps<'_>, layout: &PickerLayout) -> bool {
        let start = self.window(props, layout).start;
        if self.last_start == Some(start) {
            return false;
        }
        self.last_start = Some(start);
        let moved = self.scroll_offset != start;
        self.scroll_offset = start;
        moved
    }

    /// Runs the effects that follow a draw: the scroll offset follows the drawn window until
    /// it settles. Call after every draw.
    pub fn sync_effects(&mut self, props: &ModelPickerProps<'_>, layout: &PickerLayout) {
        while self.follow_window_start(props, layout) {}
    }

    /// Reports that the picker closed, for the input trace.
    pub fn unmount(&self) {
        trace(Channel::Input, "model_picker_panel_unmounted", || {
            let mut fields = Object::new();
            fields.insert(
                "focusTarget".into(),
                Value::from(FocusTargetId::ModelPicker.id()),
            );
            fields
        });
    }

    /// The visible window for the current draft.
    pub fn window(&self, props: &ModelPickerProps<'_>, layout: &PickerLayout) -> ModelPickerWindow {
        let geometry = layout.geometry(MIN_PANEL_WIDTH, MIN_AVAILABLE_COLS);
        let has_source_marker =
            get_model_source_marker(&self.models, props.active_provider_label).is_some();
        calculate_model_picker_window(ModelPickerWindowParams {
            item_count: self.models.len(),
            selected_index: self.selection.cursor as i64,
            available_rows: geometry.panel_layout.available_rows as i64,
            scroll_offset: self.scroll_offset as i64,
            has_source_marker,
            allow_full: layout
                .app_layout_budget
                .is_none_or(|budget| budget.show_panel_column_headers),
            active_model_index: self.active_model_index(props.current_model),
        })
    }

    fn active_model_index(&self, current_model: &str) -> i64 {
        self.models
            .iter()
            .position(|model| is_model_identified_by(model, current_model))
            .map_or(-1, |index| index as i64)
    }

    /// Handles one key, as the picker's `useInput` handler does. Nothing happens unless
    /// `props.focused`.
    ///
    /// `rendered` is the state as last drawn. Every key of one stdin chunk is handled before
    /// the next draw: moves and reasoning steps build on each other (Down, Right, Enter in
    /// one chunk chooses the next model at the next level), while Page Up and Page Down page
    /// by the drawn window.
    pub fn input(
        &mut self,
        rendered: &ModelPickerState,
        input: &str,
        key: &Key,
        props: &ModelPickerProps<'_>,
        layout: &PickerLayout,
    ) -> Vec<ModelPickerAction> {
        if !props.focused {
            return Vec::new();
        }
        if input.to_lowercase() == "r" && props.refresh {
            return vec![ModelPickerAction::Refresh];
        }
        let cursor = self.selection.cursor;
        let control = self
            .models
            .get(cursor)
            .and_then(|model| model.reasoning_control.as_ref());
        if let Some(ReasoningControl::Budget {
            auto, can_disable, ..
        }) = control
        {
            let shortcut = match input {
                "a" if *auto => Some("auto"),
                "d" if *can_disable => Some("budget:0"),
                _ => None,
            };
            if let Some(reasoning) = shortcut {
                self.selection = model_picker_selection_reducer(
                    &self.selection,
                    ModelPickerSelectionAction::SetReasoning { reasoning },
                );
                return Vec::new();
            }
        }
        trace(Channel::Input, "model_picker_panel_input", || {
            let mut described = Object::new();
            described.insert("input".into(), Value::from(input));
            for (name, value) in [
                ("escape", key.escape),
                ("return", key.return_key),
                ("upArrow", key.up_arrow),
                ("downArrow", key.down_arrow),
                ("leftArrow", key.left_arrow),
                ("rightArrow", key.right_arrow),
                ("ctrl", key.ctrl),
                ("meta", key.meta),
            ] {
                described.insert(name.into(), Value::from(value));
            }
            let mut fields = Object::new();
            fields.insert("handler".into(), Value::from("ModelPickerScreen.useInput"));
            fields.insert("key".into(), Value::Object(described));
            fields.insert("isFocused".into(), Value::from(props.focused));
            fields.insert("isLoading".into(), Value::from(props.is_loading));
            fields.insert("modelCount".into(), Value::from(self.models.len()));
            fields.insert("cursor".into(), Value::from(cursor));
            fields.insert(
                "draftReasoning".into(),
                Value::from(self.selection.reasoning.as_str()),
            );
            fields
        });

        if (key.ctrl && (input == "c" || input == "q")) || key.escape {
            return vec![ModelPickerAction::Cancel(ModelPickerCloseReason::Escape)];
        }
        if key.return_key {
            let Some(model) = self.models.get(cursor) else {
                return vec![ModelPickerAction::Cancel(
                    ModelPickerCloseReason::EmptySelection,
                )];
            };
            // The pick goes on as it is, so that it stays saved where the model offers less.
            // A level in the model's name has to be one of the names.
            let known = KnownReasoning::from(Some(model));
            let reasoning = if known.in_the_name() {
                known.settle(props.provider_id, &self.selection.reasoning)
            } else {
                self.selection.reasoning.clone()
            };
            return vec![ModelPickerAction::Select {
                model: resolve_variant_model_id(model, &reasoning, props.current_model),
                reasoning,
            }];
        }

        let page = rendered.window(props, layout).capacity.max(1) as i64;
        let models = self.models.as_slice();
        let action = if key.up_arrow || input == "k" {
            ModelPickerSelectionAction::Move {
                models,
                direction: PickerStep::Previous,
            }
        } else if key.down_arrow || input == "j" {
            ModelPickerSelectionAction::Move {
                models,
                direction: PickerStep::Next,
            }
        } else if key.home {
            ModelPickerSelectionAction::Select { models, index: 0 }
        } else if key.end {
            ModelPickerSelectionAction::Select {
                models,
                index: models.len() as i64 - 1,
            }
        } else if key.page_up {
            ModelPickerSelectionAction::Select {
                models,
                index: cursor as i64 - page,
            }
        } else if key.page_down {
            ModelPickerSelectionAction::Select {
                models,
                index: cursor as i64 + page,
            }
        } else if key.left_arrow || input == "h" {
            ModelPickerSelectionAction::StepReasoning {
                models,
                direction: PickerStep::Previous,
            }
        } else if key.right_arrow || input == "l" {
            ModelPickerSelectionAction::StepReasoning {
                models,
                direction: PickerStep::Next,
            }
        } else {
            return Vec::new();
        };
        self.selection = model_picker_selection_reducer(&self.selection, action);
        Vec::new()
    }
}

fn colored(text: TextNode, theme: &Theme, token: ThemeToken) -> TextNode {
    match theme.raw(token) {
        Some(color) => text.color(color),
        None => text,
    }
}

/// A full-width row that clips its one text.
fn line(text: TextNode) -> BoxNode {
    BoxNode::new()
        .width(Dimension::percent(100))
        .overflow(Overflow::Hidden)
        .child(text)
}

/// The `Choose a … model` line, with "an" before a vowel.
fn route_text(label: &str) -> String {
    let vowel = label
        .chars()
        .next()
        .is_some_and(|first| matches!(first.to_ascii_lowercase(), 'a' | 'e' | 'i' | 'o' | 'u'));
    let article = if vowel { "an" } else { "a" };
    format!("Choose {article} {label} model to use inside Ubume.")
}

/// One model row: highlight marker, name (the full name when highlighted), and a check on
/// the active model.
fn model_row(
    model: &CodexModelCapability,
    width: usize,
    current_model: &str,
    highlighted: bool,
    theme: &Theme,
) -> BoxNode {
    let current = is_model_identified_by(model, current_model);
    let name_width = (width as i64 - (MARKER_WIDTH + CHECK_WIDTH) as i64).max(8) as usize;
    let unavailable = !model.available && model.source == ModelCapabilitySource::Runtime;
    let shown = if highlighted {
        get_model_name(model)
    } else {
        get_compact_model_name(model)
    };
    let prefix = if unavailable { "[Unavailable] " } else { "" };
    let name = clamp_visual(&format!("{prefix}{shown}"), name_width);
    let mut name_box = BoxNode::new()
        .width(name_width)
        .flex_shrink(0)
        .overflow(Overflow::Hidden);
    if !name.is_empty() {
        let token = if highlighted {
            ThemeToken::Text
        } else {
            ThemeToken::TextMuted
        };
        name_box = name_box.child(
            colored(TextNode::new(name), theme, token)
                .bold(highlighted)
                .wrap(TextWrap::Truncate),
        );
    }
    let marker_token = if highlighted {
        ThemeToken::Accent
    } else {
        ThemeToken::TextDim
    };
    BoxNode::new()
        .width(Dimension::percent(100))
        .overflow(Overflow::Hidden)
        .child(
            BoxNode::new()
                .width(MARKER_WIDTH)
                .flex_shrink(0)
                .child(colored(
                    TextNode::new(if highlighted { ">" } else { " " }),
                    theme,
                    marker_token,
                )),
        )
        .child(name_box)
        .child(
            BoxNode::new()
                .width(CHECK_WIDTH)
                .flex_shrink(0)
                .child(colored(
                    TextNode::new(if current { "✓" } else { " " }),
                    theme,
                    ThemeToken::TextDim,
                )),
        )
}

/// The reasoning slider: the choices as a track with the used one marked.
fn intelligence_slider(
    known: &KnownReasoning<'_>,
    selected: &str,
    width: usize,
    theme: &Theme,
) -> BoxNode {
    let choices = known.choices();
    // The track says Default without the level behind it, which the reasoning line names.
    let word = |id: &str| {
        if id.is_empty() {
            "Default".to_string()
        } else {
            known.label(id)
        }
    };
    let selected_index = choices.iter().position(|id| *id == selected).unwrap_or(0);
    let low = word(choices.first().copied().unwrap_or_default());
    let high = word(choices.last().copied().unwrap_or_default());
    let value = word(selected);
    let words = string_width(&format!("Intelligence  {low}  {high}  {value}"));
    let track_width = (width as i64 - 26)
        .min(width as i64 - words as i64)
        .clamp(5, 24) as usize;
    let thumb = if choices.len() <= 1 {
        0
    } else {
        ubume_text::js::round(
            selected_index as f64 / (choices.len() - 1) as f64 * (track_width - 1) as f64,
        ) as usize
    };
    let track: String = (0..track_width)
        .map(|index| if index == thumb { '●' } else { '─' })
        .collect();
    let text = format!("Intelligence  {low} {track} {high}  {value}");
    BoxNode::new()
        .margin_top(1)
        .width(Dimension::percent(100))
        .overflow(Overflow::Hidden)
        .child(
            colored(
                TextNode::new(clamp_visual(&text, width)),
                theme,
                ThemeToken::TextMuted,
            )
            .wrap(TextWrap::Truncate),
        )
}

/// The picker as a layout element. Draw it in the panel stage.
pub fn view(
    props: &ModelPickerProps<'_>,
    state: &ModelPickerState,
    theme: &Theme,
    layout: &PickerLayout,
) -> Element {
    let models = state.models();
    let label = props.active_provider_label;
    let geometry = layout.geometry(MIN_PANEL_WIDTH, MIN_AVAILABLE_COLS);
    let inner_width = geometry.inner_width;
    let cursor = state.selection.cursor;
    let selected_model = models.get(cursor);
    let known = KnownReasoning::from(selected_model);
    // What the highlighted model would get for the drafted pick.
    let reasoning = known.settle(props.provider_id, &state.selection.reasoning);
    let control = known.control();
    let budget = matches!(control, Some(ReasoningControl::Budget { .. }));
    let nothing_to_step = !budget && known.choices().len() <= 1;
    let reasoning_unavailable = !budget && known.levels().is_empty();
    let help = if geometry.panel_layout.mode == LayoutMode::Compact {
        "↑↓ model · ←→ effort · R refresh · Enter · Esc"
    } else {
        "↑↓ model · ←→ reasoning · R refresh · Enter select · Esc cancel"
    };
    let window = state.window(props, layout);
    let title = if window.mode == ModelPickerWindowMode::Windowed {
        format!(
            "Models · {}/{} · {label}",
            window.selected_index + 1,
            models.len()
        )
    } else {
        format!("Select model · {label}   {help}")
    };

    let mut panel = BoxNode::new()
        .border_style(BorderStyle::Round)
        .padding_x(1)
        .padding_y(0)
        .width(geometry.panel_width)
        .flex_direction(FlexDirection::Column);
    if let Some(color) = theme.raw(ThemeToken::Prompt) {
        panel = panel.border_color(color);
    }
    panel = panel.child(line(
        colored(
            TextNode::new(clamp_visual(&title, inner_width)),
            theme,
            ThemeToken::Accent,
        )
        .bold(true),
    ));
    if window.show_route_text {
        let route = props
            .route_text_override
            .map_or_else(|| route_text(label), str::to_string);
        panel = panel.child(line(colored(
            TextNode::new(clamp_visual(&route, inner_width)),
            theme,
            ThemeToken::TextMuted,
        )));
    }
    if window.show_reasoning_text {
        let text = if models.is_empty() {
            "Reasoning: current/default".to_string()
        } else if reasoning_unavailable && is_antigravity(label) {
            "Uses this model's native AGY configuration".to_string()
        } else {
            match control {
                Some(ReasoningControl::Fixed { .. }) => "Reasoning: fixed".to_string(),
                Some(ReasoningControl::Unsupported) => "Reasoning: none".to_string(),
                _ => format!("Reasoning: {}", known.label(&reasoning)),
            }
        };
        let token = if reasoning_unavailable {
            ThemeToken::TextDim
        } else {
            ThemeToken::TextMuted
        };
        panel = panel.child(line(colored(
            TextNode::new(clamp_visual(&text, inner_width)),
            theme,
            token,
        )));
    }
    if window.show_source_marker
        && let Some(marker) = get_model_source_marker(models, label)
    {
        panel = panel.child(line(colored(
            TextNode::new(clamp_visual(&marker, inner_width)),
            theme,
            ThemeToken::TextDim,
        )));
    }
    let active_model = usize::try_from(state.active_model_index(props.current_model))
        .ok()
        .and_then(|index| models.get(index));
    if window.show_current_line
        && let Some(active) = active_model
    {
        let name = clamp_visual(
            &get_model_name(active),
            (inner_width as i64 - 9).max(1) as usize,
        );
        let current = TextNode::empty()
            .text("Current:")
            .text(" ")
            .span(colored(TextNode::new(name), theme, ThemeToken::Text).bold(true));
        panel = panel.child(
            BoxNode::new()
                .height(1)
                .overflow(Overflow::Hidden)
                .child(colored(current, theme, ThemeToken::TextMuted).wrap(TextWrap::Truncate)),
        );
    }
    if let Some(message) = props.refresh_message.filter(|message| !message.is_empty()) {
        panel = panel.child(
            colored(TextNode::new(message), theme, ThemeToken::TextMuted).wrap(TextWrap::Truncate),
        );
    }

    let mut list = BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .margin_top(0)
        .width(Dimension::percent(100));
    if models.is_empty() {
        let message = if props.is_loading {
            let source = if label == "OpenAI" {
                "the Codex runtime"
            } else {
                label
            };
            format!("Discovering models from {source}...")
        } else {
            props
                .empty_message
                .unwrap_or("No models available.")
                .to_string()
        };
        if !message.is_empty() {
            list = list.child(colored(
                TextNode::new(message),
                theme,
                ThemeToken::TextMuted,
            ));
        }
    } else {
        let visible = models.get(window.start..window.end).unwrap_or_default();
        list = list
            .height(visible.len())
            .overflow(Overflow::Hidden)
            .children(visible.iter().enumerate().map(|(offset, model)| {
                model_row(
                    model,
                    inner_width,
                    props.current_model,
                    window.start + offset == cursor,
                    theme,
                )
            }));
    }
    panel = panel.child(list);

    if !models.is_empty()
        && window.mode != ModelPickerWindowMode::Windowed
        && !budget
        && !nothing_to_step
    {
        panel = panel.child(intelligence_slider(&known, &reasoning, inner_width, theme));
    }
    if let Some(ReasoningControl::Budget { can_disable, .. }) = control {
        panel = panel.child(colored(
            TextNode::empty()
                .text("Thinking budget: ")
                .text(if reasoning.is_empty() {
                    known.label("")
                } else {
                    reasoning.replacen("budget:", "", 1)
                })
                .text(" · ←/→ adjust · A automatic")
                .text(if *can_disable { " · D off" } else { "" }),
            theme,
            ThemeToken::Accent,
        ));
    } else if nothing_to_step {
        let text = match (control, known.levels().first()) {
            (Some(ReasoningControl::Fixed { label }), _) => label.clone(),
            (Some(ReasoningControl::Unsupported), _) => {
                "This model takes no reasoning level".to_string()
            }
            (_, Some(level)) => format!("Fixed variant: {}", level.label),
            _ if models.is_empty() => String::new(),
            _ => {
                // The local servers are named by the picker; the others by their tool.
                let tool = if props.provider_id == ProviderId::Local {
                    label
                } else {
                    reasoning_tool(props.provider_id, None)
                };
                format!("{tool} has not listed reasoning levels")
            }
        };
        if !text.is_empty() {
            panel = panel.child(
                colored(TextNode::new(text), theme, ThemeToken::TextMuted).wrap(TextWrap::Truncate),
            );
        }
    }

    BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .width(geometry.panel_width)
        .child(panel)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::create_layout_snapshot;
    use ubume_core::config::settings::format_reasoning_label;
    use ubume_core::models::codex_model_capabilities::ReasoningEffortCapability;
    use ubume_layout::render_to_string;

    fn level(id: &str) -> ReasoningEffortCapability {
        ReasoningEffortCapability {
            id: id.to_string(),
            label: format_reasoning_label(id),
            description: None,
        }
    }

    fn model(
        id: &str,
        label: &str,
        levels: Option<Vec<ReasoningEffortCapability>>,
    ) -> CodexModelCapability {
        CodexModelCapability {
            id: id.to_string(),
            model: id.to_string(),
            label: label.to_string(),
            description: None,
            available: true,
            hidden: false,
            is_default: false,
            default_reasoning_level: Some(String::new()),
            reasoning_level_count: levels.as_ref().map(|levels| levels.len() as u64),
            supported_reasoning_levels: levels,
            reasoning_control: None,
            reasoning_preference: None,
            source: ModelCapabilitySource::Fallback,
            raw: Value::Null,
        }
    }

    fn numbered(count: usize) -> Vec<CodexModelCapability> {
        (0..count)
            .map(|index| model(&format!("model-{index}"), &format!("Model {index}"), None))
            .collect()
    }

    fn props<'a>(models: &'a [CodexModelCapability], current: &'a str) -> ModelPickerProps<'a> {
        ModelPickerProps {
            models,
            current_model: current,
            current_reasoning: "medium",
            provider_id: ProviderId::Openai,
            active_provider_label: DEFAULT_MODEL_PICKER_PROVIDER_LABEL,
            is_loading: false,
            empty_message: None,
            route_text_override: None,
            refresh: false,
            refresh_message: None,
            focused: true,
        }
    }

    fn terminal(cols: u16, rows: u16) -> PickerLayout {
        let viewport = create_layout_snapshot(Some(cols), Some(rows), None);
        PickerLayout {
            layout: Some(viewport.layout()),
            content_width: Some(viewport.content_width),
            ..PickerLayout::default()
        }
    }

    fn purple() -> &'static Theme {
        Theme::built_in("purple").unwrap_or_else(|| panic!("no purple theme"))
    }

    fn strip(text: &str) -> String {
        let mut plain = String::new();
        let mut chars = text.chars();
        while let Some(char) = chars.next() {
            if char == '\u{1b}' {
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                plain.push(char);
            }
        }
        plain
    }

    fn draw(props: &ModelPickerProps<'_>, layout: &PickerLayout, columns: usize) -> String {
        let state = ModelPickerState::new(props, layout);
        strip(&render_to_string(
            &view(props, &state, purple(), layout),
            columns,
        ))
    }

    fn key(set: impl FnOnce(&mut Key)) -> Key {
        let mut key = Key::default();
        set(&mut key);
        key
    }

    #[test]
    fn model_and_reasoning_arrows_followed_by_enter_in_one_input_chunk_commit_the_new_draft() {
        let models: Vec<CodexModelCapability> = ["first", "second"]
            .iter()
            .map(|id| CodexModelCapability {
                default_reasoning_level: Some("low".into()),
                ..model(id, id, Some(vec![level("low"), level("high")]))
            })
            .collect();
        let layout = terminal(100, 30);
        let props = ModelPickerProps {
            current_reasoning: "low",
            active_provider_label: "Unsloth",
            ..props(&models, "first")
        };
        let mut state = ModelPickerState::new(&props, &layout);
        let rendered = state.clone();
        let mut actions = Vec::new();
        for key in [
            key(|key| key.down_arrow = true),
            key(|key| key.right_arrow = true),
            key(|key| key.return_key = true),
        ] {
            actions.extend(state.input(&rendered, "", &key, &props, &layout));
        }
        assert_eq!(
            actions,
            [ModelPickerAction::Select {
                model: "second".into(),
                // Nothing was picked for it: it starts on Default, and one step is Low.
                reasoning: "low".into()
            }]
        );
    }

    #[test]
    fn model_picker_loading_state_names_the_active_provider() {
        let props = ModelPickerProps {
            active_provider_label: "Mistral Vibe CLI",
            is_loading: true,
            ..props(&[], "gpt-5.4")
        };
        assert!(
            draw(&props, &terminal(120, 40), 120)
                .contains("Discovering models from Mistral Vibe CLI...")
        );
    }

    #[test]
    fn model_picker_loading_state_keeps_codex_runtime_copy_for_openai() {
        let props = ModelPickerProps {
            is_loading: true,
            ..props(&[], "gpt-5.4")
        };
        assert!(
            draw(&props, &terminal(120, 40), 120)
                .contains("Discovering models from the Codex runtime...")
        );
    }

    #[test]
    fn model_picker_shows_empty_message_when_not_loading() {
        let props = ModelPickerProps {
            empty_message: Some("No Mistral models available."),
            ..props(&[], "gpt-5.4")
        };
        let output = draw(&props, &terminal(120, 40), 120);
        assert!(output.contains("No Mistral models available."));
        assert!(!output.contains("Discovering models"));
    }

    #[test]
    fn route_text_follows_the_provider_label_and_the_override() {
        let layout = terminal(120, 40);
        let google = ModelPickerProps {
            active_provider_label: "Google",
            ..props(&[], "gpt-5.4")
        };
        assert!(draw(&google, &layout, 120).contains("Choose a Google model to use inside Ubume."));
        let override_text = "Model selection is managed by the active provider route.";
        let overridden = ModelPickerProps {
            route_text_override: Some(override_text),
            ..google
        };
        let output = draw(&overridden, &layout, 120);
        assert!(output.contains(override_text));
        assert!(!output.contains("Choose a Google model"));
        assert!(draw(&props(&[], "gpt-5.4"), &layout, 120).contains("Choose an OpenAI"));
    }

    #[test]
    fn model_picker_width_follows_the_layout_content_width() {
        let models = vec![model("model-1", "Model 1", None)];
        let output = draw(&props(&models, "gpt-5.4"), &terminal(180, 40), 180);
        let border = output.lines().find(|line| line.contains('╭'));
        assert_eq!(
            border.map(|border| border.trim().chars().count()),
            Some(173)
        );
    }

    #[test]
    fn a_small_picker_windows_its_list() {
        let models = numbered(5);
        let output = draw(&props(&models, "model-0"), &terminal(80, 15), 80);
        assert!(output.contains("Models · 1/5"));
        assert!(output.contains("Model 0"));
    }

    #[test]
    fn the_picker_uses_every_calculated_row_at_120_by_22() {
        let models = numbered(15);
        let output = draw(&props(&models, "model-0"), &terminal(120, 22), 120);
        let shown = (0..15)
            .filter(|index| {
                let name = format!("Model {index}");
                output.lines().any(|line| {
                    line.match_indices(&name).any(|(at, _)| {
                        !line[at + name.len()..].starts_with(|next: char| next.is_ascii_digit())
                    })
                })
            })
            .count();
        assert_eq!(shown, 7, "{output}");
    }

    #[test]
    fn small_lists_are_shown_whole_at_100_by_21() {
        let models = numbered(5);
        let output = draw(&props(&models, "model-0"), &terminal(100, 21), 100);
        for index in 0..5 {
            assert!(output.contains(&format!("Model {index}")));
        }
        assert!(!output.contains("Models · "));
        assert!(!output.contains("Showing"));
        assert!(!output.contains("more"));
    }

    #[test]
    fn the_active_model_is_highlighted_when_a_long_list_opens() {
        let models = numbered(15);
        let output = draw(&props(&models, "model-10"), &terminal(120, 22), 120);
        assert!(output.contains("> Model 10"));
    }

    #[test]
    fn a_tiny_picker_shows_the_position_without_page_copy() {
        let models = numbered(15);
        let output = draw(&props(&models, "model-0"), &terminal(120, 11), 120);
        assert!(output.contains("Models · 1/15"));
        assert!(!output.contains("Showing"));
        assert!(!output.contains("more"));
    }

    #[test]
    fn the_active_model_gets_a_current_line_when_scrolled_out_of_view() {
        let models = numbered(15);
        let layout = terminal(120, 13);
        let props = props(&models, "model-10");
        let mut state = ModelPickerState::new(&props, &layout);
        for _ in 0..10 {
            let rendered = state.clone();
            state.input(&rendered, "k", &Key::default(), &props, &layout);
            state.sync_effects(&props, &layout);
        }
        assert_eq!(state.selection.cursor, 0);
        let output = strip(&render_to_string(
            &view(&props, &state, purple(), &layout),
            120,
        ));
        assert!(output.contains("Current: Model 10"), "{output}");
    }

    #[test]
    fn budget_shortcuts_refresh_and_the_two_ways_to_cancel() {
        let models = vec![CodexModelCapability {
            reasoning_control: Some(ReasoningControl::Budget {
                min: 1024,
                max: 8192,
                r#default: 2048,
                auto: true,
                can_disable: true,
            }),
            ..model("claude", "Claude", None)
        }];
        let layout = terminal(120, 40);
        let props = ModelPickerProps {
            current_reasoning: "budget:2048",
            refresh: true,
            ..props(&models, "claude")
        };
        let mut state = ModelPickerState::new(&props, &layout);
        let rendered = state.clone();
        assert_eq!(
            state.input(&rendered, "R", &Key::default(), &props, &layout),
            [ModelPickerAction::Refresh]
        );
        state.input(&rendered, "a", &Key::default(), &props, &layout);
        assert_eq!(state.selection.reasoning, "auto");
        state.input(&rendered, "d", &Key::default(), &props, &layout);
        assert_eq!(state.selection.reasoning, "budget:0");
        assert_eq!(
            state.input(
                &rendered,
                "",
                &key(|key| key.escape = true),
                &props,
                &layout
            ),
            [ModelPickerAction::Cancel(ModelPickerCloseReason::Escape)]
        );
        let empty = ModelPickerProps {
            models: &[],
            ..props
        };
        let mut state = ModelPickerState::new(&empty, &layout);
        let rendered = state.clone();
        assert_eq!(
            state.input(
                &rendered,
                "\r",
                &key(|key| key.return_key = true),
                &empty,
                &layout
            ),
            [ModelPickerAction::Cancel(
                ModelPickerCloseReason::EmptySelection
            )]
        );
    }
}

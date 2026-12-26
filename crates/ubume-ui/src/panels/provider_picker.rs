//! The provider picker overlay (`provider-picker` screen, `/provider`, Ctrl+Alt+P): lists the
//! configured providers and lets the user use one in Ubume, choose its model, or make it the
//! default. Codexa Native and Local open a drill-in list first (the engines, the backends).
//!
//! The picker owns only view state (list mode, highlighted row, scroll offset). Grouping,
//! windowing and the key mapping are the pure functions of [`super::provider_picker_model`];
//! the actual provider changes happen in the application, which receives
//! [`ProviderPickerEvent`]s. `R` in the Local list refreshes both backend badges: opening the
//! list uses the cached state and selecting a backend contacts only that connection.
//!
//! The application keeps a [`ProviderPickerState`] while the picker is open and calls
//! [`ProviderPickerState::sync`] whenever the provider list or the active Local backend
//! changes (a provider can disappear from the registry under an open picker).

use ubume_core::perf::{Channel, trace};
use ubume_core::provider_launcher::types::{
    LocalBackendId, ProviderConfig, ProviderId, ProviderPickerAction,
};
use ubume_core::values::clamp_index;
use ubume_json::{Object, Value};
use ubume_layout::{BorderStyle, BoxNode, Dimension, Element, FlexDirection, Overflow, TextNode};
use ubume_term::input::Key;
use ubume_text::clamp_visual;

use super::model_picker_screen::PickerLayout;
use super::provider_picker_model::{
    ProviderPickerCommand, ProviderPickerKeyContext, ProviderPickerMode, ProviderPickerWindow,
    ProviderPickerWindowParams, build_local_backend_rows, calculate_provider_picker_window,
    get_codexa_native_model_providers, get_initial_provider_index, get_provider_picker_help,
    get_provider_picker_title, group_codexa_native_providers, local_backend_at,
    resolve_provider_picker_key,
};
use crate::theme::{Theme, ThemeToken};

/// The narrowest the picker's box gets when its width comes from the terminal.
const MIN_PANEL_WIDTH: usize = 42;
/// The fewest usable columns when they come from the terminal.
const MIN_AVAILABLE_COLS: usize = 30;
/// The highlight marker column.
const MARKER_WIDTH: usize = 2;

ubume_core::string_enum! {
    /// How far a Local backend's probe has got.
    pub enum LocalBackendState {
        Idle = "idle",
        Checking = "checking",
        Loading = "loading",
        Ready = "ready",
        NoModel = "no-model",
        NotRunning = "not-running",
        AuthRequired = "auth-required",
        AuthFailed = "auth-failed",
        ServerError = "server-error",
        Timeout = "timeout",
    }
}

/// The probe result of one Local backend, shown beside its row in the Local list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalBackendStatus {
    /// How far the probe has got; colours the label.
    pub state: LocalBackendState,
    /// What the row says after its name.
    pub label: String,
}

/// The probe results of the two Local backends; a backend not probed yet has none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalBackendStatuses {
    /// LM Studio's result.
    pub lm_studio: Option<LocalBackendStatus>,
    /// Unsloth's result.
    pub unsloth: Option<LocalBackendStatus>,
}

impl LocalBackendStatuses {
    /// The result of `backend`.
    pub fn get(&self, backend: LocalBackendId) -> Option<&LocalBackendStatus> {
        match backend {
            LocalBackendId::LmStudio => self.lm_studio.as_ref(),
            LocalBackendId::Unsloth => self.unsloth.as_ref(),
        }
    }
}

/// What the provider picker is drawn from.
#[derive(Debug, Clone, Copy)]
pub struct ProviderPickerProps<'a> {
    /// The providers as the registry lists them.
    pub providers: &'a [ProviderConfig],
    /// The Local backend in use (LM Studio unless the caller says otherwise).
    pub active_local_backend: LocalBackendId,
    /// The probe results of the Local backends.
    pub local_backend_statuses: &'a LocalBackendStatuses,
    /// A message about the last Local selection, shown in the heading of the Local list.
    pub local_selection_message: Option<&'a str>,
    /// Whether the picker holds keyboard focus; keys are ignored without it.
    pub focused: bool,
    /// `UBUME_DEBUG_LAYOUT=1`: a line of layout numbers is drawn under the panel.
    pub debug_layout: bool,
}

/// What the picker asks the application to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderPickerEvent {
    /// A choice was made (`onAction`).
    Action {
        /// The provider chosen.
        provider_id: ProviderId,
        /// What to do with it.
        action: ProviderPickerAction,
        /// The backend chosen in the Local list.
        local_backend: Option<LocalBackendId>,
        /// Whether the call names a backend at all (setting the default does not).
        with_local_backend: bool,
    },
    /// Close the picker (`onCancel`).
    Cancel,
    /// Probe both Local backends (`onLocalBackendsOpen`): `R` in the Local list.
    LocalBackendsOpen,
    /// The Local list was left (`onLocalBackendsLeave`).
    LocalBackendsLeave,
}

/// `text` with every run of whitespace turned into one space and the ends trimmed.
fn collapse_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_run = false;
    for scalar in text.chars() {
        if ubume_text::js::is_whitespace(scalar) {
            in_run = true;
        } else {
            if in_run && !out.is_empty() {
                out.push(' ');
            }
            in_run = false;
            out.push(scalar);
        }
    }
    out
}

/// The message to show for `props`, in the Local list only.
fn selection_message(mode: ProviderPickerMode, props: &ProviderPickerProps<'_>) -> Option<String> {
    if mode != ProviderPickerMode::LocalBackends {
        return None;
    }
    props
        .local_selection_message
        .map(collapse_whitespace)
        .filter(|message| !message.is_empty())
}

/// The picker's own state: the three lists, the shown list, the highlighted row and the
/// scroll position.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderPickerState {
    grouped: Vec<ProviderConfig>,
    native_models: Vec<ProviderConfig>,
    local_backends: Vec<ProviderConfig>,
    /// The list shown.
    pub mode: ProviderPickerMode,
    /// The highlighted row of the list shown.
    pub index: usize,
    /// The first visible row as of the last draw.
    pub scroll_offset: usize,
    /// The window start the scroll offset last followed.
    last_start: Option<usize>,
    /// The row count the highlight was last kept valid for.
    last_len: Option<usize>,
}

impl ProviderPickerState {
    /// The state when the picker opens: the provider list with `initial_provider_id`
    /// highlighted (the first row when it is not listed or not given).
    pub fn new(
        props: &ProviderPickerProps<'_>,
        initial_provider_id: Option<ProviderId>,
        layout: &PickerLayout,
    ) -> ProviderPickerState {
        let grouped = group_codexa_native_providers(props.providers);
        let index = get_initial_provider_index(&grouped, initial_provider_id);
        let mut state = ProviderPickerState {
            grouped,
            native_models: get_codexa_native_model_providers(props.providers),
            local_backends: build_local_backend_rows(props.providers, props.active_local_backend),
            mode: ProviderPickerMode::Providers,
            index,
            scroll_offset: 0,
            last_start: None,
            last_len: None,
        };
        state.sync_effects(layout);
        state
    }

    /// Takes in a changed provider list or active Local backend. The highlight is kept inside
    /// a list that shrank. Draw afterwards.
    pub fn sync(&mut self, props: &ProviderPickerProps<'_>, layout: &PickerLayout) {
        self.grouped = group_codexa_native_providers(props.providers);
        self.native_models = get_codexa_native_model_providers(props.providers);
        self.local_backends = build_local_backend_rows(props.providers, props.active_local_backend);
        self.sync_effects(layout);
    }

    /// The rows of the list shown.
    pub fn rows(&self) -> &[ProviderConfig] {
        self.rows_of(self.mode)
    }

    fn rows_of(&self, mode: ProviderPickerMode) -> &[ProviderConfig] {
        match mode {
            ProviderPickerMode::Providers => &self.grouped,
            ProviderPickerMode::CodexaNativeModels => &self.native_models,
            ProviderPickerMode::LocalBackends => &self.local_backends,
        }
    }

    /// The visible window of the list shown for the current highlight.
    pub fn window(&self, layout: &PickerLayout) -> ProviderPickerWindow {
        let geometry = layout.geometry(MIN_PANEL_WIDTH, MIN_AVAILABLE_COLS);
        let rows = self.rows();
        calculate_provider_picker_window(ProviderPickerWindowParams {
            item_count: rows.len(),
            selected_index: self.index as i64,
            available_rows: geometry.panel_layout.available_rows as i64,
            scroll_offset: self.scroll_offset as i64,
            active_route_index: rows
                .iter()
                .position(|provider| provider.is_active_route)
                .map_or(-1, |index| index as i64),
        })
    }

    /// Runs the effects that follow a draw: the highlight is kept inside a list whose length
    /// changed, and the scroll offset follows the drawn window until it settles. Call after
    /// every draw.
    pub fn sync_effects(&mut self, layout: &PickerLayout) {
        loop {
            let len = self.rows().len();
            if self.last_len != Some(len) {
                self.last_len = Some(len);
                self.index = clamp_index(self.index as i64, len);
            }
            let start = self.window(layout).start;
            if self.last_start == Some(start) {
                return;
            }
            self.last_start = Some(start);
            if self.scroll_offset == start {
                return;
            }
            self.scroll_offset = start;
        }
    }

    /// Handles one key, as the picker's `useInput` handler does. Nothing happens unless
    /// `props.focused`.
    ///
    /// `rendered` is the state as last drawn, `layout` the layout it was drawn with. Every key
    /// of one stdin chunk is handled before the next draw: the list and the highlight a key
    /// acts on are the latest ones (Down then Enter in one chunk uses the row reached), while
    /// the rows per page and the lists come from the drawn state.
    pub fn input(
        &mut self,
        rendered: &ProviderPickerState,
        input: &str,
        key: &Key,
        props: &ProviderPickerProps<'_>,
        layout: &PickerLayout,
    ) -> Vec<ProviderPickerEvent> {
        if !props.focused {
            return Vec::new();
        }
        let mode = self.mode;
        let index = self.index;
        let rows = rendered.rows_of(mode);
        let selected = rows.get(clamp_index(index as i64, rows.len()));
        trace(Channel::Input, "provider_picker_input", || {
            let mut fields = Object::new();
            fields.insert("handler".into(), Value::from("ProviderPicker.useInput"));
            fields.insert("input".into(), Value::from(input));
            fields.insert("return".into(), Value::from(key.return_key));
            fields.insert("escape".into(), Value::from(key.escape));
            fields.insert("upArrow".into(), Value::from(key.up_arrow));
            fields.insert("downArrow".into(), Value::from(key.down_arrow));
            fields.insert("mode".into(), Value::from(mode.id()));
            fields.insert("providerIndex".into(), Value::from(index));
            fields.insert("actionIndex".into(), Value::Null);
            fields
        });

        if mode == ProviderPickerMode::LocalBackends && input.to_lowercase() == "r" {
            return vec![ProviderPickerEvent::LocalBackendsOpen];
        }
        let command = resolve_provider_picker_key(
            input,
            key,
            &ProviderPickerKeyContext {
                mode,
                row_count: rows.len(),
                page_size: rendered.window(layout).capacity.max(1) as i64,
                selected_provider: selected,
                selected_index: index as i64,
                grouped_providers: &rendered.grouped,
                codexa_native_models: &rendered.native_models,
                local_backend_row_count: rendered.local_backends.len(),
                active_local_backend: props.active_local_backend,
            },
        );
        match command {
            ProviderPickerCommand::None => Vec::new(),
            ProviderPickerCommand::Cancel => vec![ProviderPickerEvent::Cancel],
            ProviderPickerCommand::Move { delta } => {
                self.index = clamp_index(index as i64 + delta, rows.len());
                Vec::new()
            }
            ProviderPickerCommand::Jump { index } => {
                self.index = index;
                Vec::new()
            }
            ProviderPickerCommand::Open { mode: next, index } => {
                self.mode = next;
                self.index = index;
                self.scroll_offset = 0;
                if mode == ProviderPickerMode::LocalBackends {
                    vec![ProviderPickerEvent::LocalBackendsLeave]
                } else {
                    Vec::new()
                }
            }
            ProviderPickerCommand::Action {
                provider_id,
                action,
                local_backend,
                with_local_backend,
            } => vec![ProviderPickerEvent::Action {
                provider_id,
                action,
                local_backend,
                with_local_backend,
            }],
        }
    }
}

fn colored(text: TextNode, theme: &Theme, token: ThemeToken) -> TextNode {
    match theme.raw(token) {
        Some(color) => text.color(color),
        None => text,
    }
}

/// One provider row: highlight marker, display name, optional status suffix.
fn provider_row(
    provider: &ProviderConfig,
    highlighted: bool,
    secondary: Option<(&str, Option<LocalBackendState>)>,
    theme: &Theme,
) -> BoxNode {
    let marker = colored(
        TextNode::new(if highlighted { ">" } else { " " }),
        theme,
        if highlighted {
            ThemeToken::Accent
        } else {
            ThemeToken::TextDim
        },
    );
    let mut name_box = BoxNode::new()
        .flex_grow(1)
        .overflow(Overflow::Hidden)
        .child(
            colored(
                TextNode::new(provider.display_name.as_str()),
                theme,
                if highlighted {
                    ThemeToken::Text
                } else {
                    ThemeToken::TextMuted
                },
            )
            .bold(highlighted),
        );
    if let Some((text, state)) = secondary.filter(|(text, _)| !text.is_empty()) {
        let token = match state {
            Some(LocalBackendState::Ready) => ThemeToken::Success,
            Some(LocalBackendState::Checking | LocalBackendState::Loading) => ThemeToken::Accent,
            _ => ThemeToken::TextDim,
        };
        name_box = name_box.child(colored(TextNode::new(format!(" — {text}")), theme, token));
    }
    BoxNode::new()
        .width(Dimension::percent(100))
        .overflow(Overflow::Hidden)
        .flex_direction(FlexDirection::Row)
        .flex_shrink(0)
        .child(
            BoxNode::new()
                .width(MARKER_WIDTH)
                .flex_shrink(0)
                .child(marker),
        )
        .child(name_box)
}

/// The picker as a layout element. Draw it in the panel stage.
pub fn view(
    props: &ProviderPickerProps<'_>,
    state: &ProviderPickerState,
    theme: &Theme,
    layout: &PickerLayout,
) -> Element {
    let geometry = layout.geometry(MIN_PANEL_WIDTH, MIN_AVAILABLE_COLS);
    let panel_width = geometry.panel_width;
    let inner_width = geometry.inner_width;
    let available_rows = geometry.panel_layout.available_rows;
    let mode = state.mode;
    let rows = state.rows();
    let window = state.window(layout);
    let help = get_provider_picker_help(mode);
    let message = selection_message(mode, props);
    let visible = rows.get(window.start..window.end).unwrap_or_default();
    let mode_title = get_provider_picker_title(mode);
    let position = format!(
        "{mode_title} · {}/{}",
        window.selected_index + 1,
        rows.len()
    );
    let title = if window.show_range {
        position.clone()
    } else {
        mode_title.to_string()
    };

    let mut panel = BoxNode::new();
    if window.show_border {
        panel = panel.border_style(BorderStyle::Round);
    }
    if let Some(color) = theme.raw(ThemeToken::Prompt) {
        panel = panel.border_color(color);
    }
    let mut panel = panel
        .padding_x(if window.show_border { 1 } else { 0 })
        .padding_y(0)
        .width(panel_width)
        .flex_direction(FlexDirection::Column)
        .flex_shrink(0);
    if window.show_title {
        let text = match &message {
            Some(message) => format!("{title}   {message}"),
            None if window.show_border => format!("{title}   {help}"),
            None => title.clone(),
        };
        let token = if message.is_some() {
            ThemeToken::Warning
        } else {
            ThemeToken::Accent
        };
        panel = panel.child(
            BoxNode::new()
                .width(Dimension::percent(100))
                .overflow(Overflow::Hidden)
                .flex_shrink(0)
                .child(
                    colored(
                        TextNode::new(clamp_visual(&text, inner_width)),
                        theme,
                        token,
                    )
                    .bold(true),
                ),
        );
    } else if window.show_range {
        // Too short for a title row: keep the scroll position visible on its own line.
        panel = panel.child(
            BoxNode::new()
                .width(Dimension::percent(100))
                .overflow(Overflow::Hidden)
                .flex_shrink(0)
                .child(colored(TextNode::new(position), theme, ThemeToken::Accent)),
        );
    }
    panel = panel.child(
        BoxNode::new()
            .flex_direction(FlexDirection::Column)
            .margin_top(0)
            .width(Dimension::percent(100))
            .flex_shrink(0)
            .children(visible.iter().enumerate().map(|(offset, provider)| {
                let row = window.start + offset;
                let secondary = (mode == ProviderPickerMode::LocalBackends).then(|| {
                    let status = props
                        .local_backend_statuses
                        .get(local_backend_at(row as i64));
                    (
                        status.map_or("Checking…", |status| status.label.as_str()),
                        status.map(|status| status.state),
                    )
                });
                provider_row(provider, row == state.index, secondary, theme)
            })),
    );

    let mut root = BoxNode::new()
        .flex_direction(FlexDirection::Column)
        .width(panel_width)
        .flex_shrink(0)
        .child(panel);
    if props.debug_layout {
        let budget = layout.app_layout_budget;
        let text = format!(
            "DEBUG layout: rows={} cols={} mode={} headerRows={} panelRows={} bottomChromeRows={} composerRows={} providerRows={} renderMode=compact",
            layout
                .layout
                .map_or(String::new(), |layout| layout.rows.to_string()),
            layout
                .layout
                .map_or(String::new(), |layout| layout.cols.to_string()),
            layout.layout.map_or("", |layout| layout.mode.as_str()),
            budget.map_or(6, |budget| budget.header_rows),
            available_rows,
            budget.map_or(4, |budget| budget.bottom_chrome_budget.total_rows),
            budget.map_or(3, |budget| budget.composer_rows),
            visible.len(),
        );
        root = root.child(
            BoxNode::new()
                .flex_direction(FlexDirection::Column)
                .margin_top(1)
                .flex_shrink(0)
                .child(TextNode::new(text).color("red")),
        );
    }
    root.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_messages_collapse_their_whitespace_as_the_reference_does() {
        assert_eq!(collapse_whitespace("  a \n\t b\u{a0}\u{3000}c  "), "a b c");
        assert_eq!(collapse_whitespace("   "), "");
        assert_eq!(collapse_whitespace("plain"), "plain");
    }

    #[test]
    fn local_backend_statuses_are_looked_up_by_backend() {
        let statuses = LocalBackendStatuses {
            lm_studio: None,
            unsloth: Some(LocalBackendStatus {
                state: LocalBackendState::Ready,
                label: "Ready".into(),
            }),
        };
        assert!(statuses.get(LocalBackendId::LmStudio).is_none());
        assert_eq!(
            statuses
                .get(LocalBackendId::Unsloth)
                .map(|status| status.state),
            Some(LocalBackendState::Ready)
        );
    }
}

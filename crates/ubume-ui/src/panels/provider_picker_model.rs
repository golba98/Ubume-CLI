//! The pure half of the provider picker: the grouping of the Codexa Native routes, the Local
//! backend rows, the responsive window and the key to command mapping.
//!
//! [`super::provider_picker`] draws the picker and keeps its view state; it asks
//! [`resolve_provider_picker_key`] what each key means and applies the answer. No provider
//! configuration is read or written here: choices leave the picker as actions and the
//! application performs them.
//!
//! The picker has three lists:
//! - `Providers`: one row per provider; the two Codexa Native routes share one "Codexa Native"
//!   row.
//! - `CodexaNativeModels`: the drill-in listing the grouped Codexa Native routes.
//! - `LocalBackends`: the drill-in listing the Local backends (LM Studio, Unsloth).

use ubume_core::provider_launcher::types::{
    LocalBackendId, ProviderConfig, ProviderId, ProviderPickerAction,
};
use ubume_term::input::Key;

use super::responsive_picker_viewport::{
    PickerViewport, PickerViewportOptions, calculate_responsive_picker_viewport,
};

ubume_core::string_enum! {
    /// Which list the provider picker shows.
    pub enum ProviderPickerMode {
        Providers = "providers",
        CodexaNativeModels = "codexa-native-models",
        LocalBackends = "local-backends",
    }
}

fn is_codexa_native_provider(provider: &ProviderConfig) -> bool {
    matches!(
        provider.id,
        ProviderId::CodexaNative | ProviderId::CodexaCupy
    )
}

/// Folds the Codexa Native routes into one "Codexa Native" row where the first of them
/// stands. The row is enabled, the default or the active route when any route is, and it
/// shows the model of the active route (else the default one, else the PyTorch one).
pub fn group_codexa_native_providers(providers: &[ProviderConfig]) -> Vec<ProviderConfig> {
    let native: Vec<&ProviderConfig> = providers
        .iter()
        .filter(|provider| is_codexa_native_provider(provider))
        .collect();
    let Some(first) = native.first() else {
        return providers.to_vec();
    };
    let primary = native
        .iter()
        .find(|provider| provider.id == ProviderId::CodexaNative)
        .unwrap_or(first);
    let active = native.iter().find(|provider| provider.is_active_route);
    let default = native.iter().find(|provider| provider.is_default);
    let shown = active.or(default).unwrap_or(primary);
    let unavailable = native.iter().all(|provider| {
        provider
            .route_unavailable_reason
            .as_deref()
            .is_some_and(|reason| !reason.is_empty())
    });
    let grouped = ProviderConfig {
        display_name: "Codexa Native".to_string(),
        current_model: shown.current_model.clone(),
        enabled: native.iter().any(|provider| provider.enabled),
        is_default: native.iter().any(|provider| provider.is_default),
        is_active_route: native.iter().any(|provider| provider.is_active_route),
        route_unavailable_reason: if unavailable {
            first.route_unavailable_reason.clone()
        } else {
            None
        },
        ..(*primary).clone()
    };
    let mut seen = false;
    providers
        .iter()
        .filter_map(|provider| {
            if !is_codexa_native_provider(provider) {
                return Some(provider.clone());
            }
            if seen {
                return None;
            }
            seen = true;
            Some(grouped.clone())
        })
        .collect()
}

/// The Codexa Native routes on their own, named by engine, for the drill-in list.
pub fn get_codexa_native_model_providers(providers: &[ProviderConfig]) -> Vec<ProviderConfig> {
    providers
        .iter()
        .filter(|provider| is_codexa_native_provider(provider))
        .map(|provider| ProviderConfig {
            display_name: if provider.id == ProviderId::CodexaNative {
                "Codexa PyTorch".to_string()
            } else {
                "Codexa CuPy".to_string()
            },
            ..provider.clone()
        })
        .collect()
}

/// The rows of the Local drill-in: the Local provider once per backend. Only the active
/// backend shows the configured model; the other shows a server hint. Row 0 is LM Studio and
/// row 1 is Unsloth (see [`local_backend_at`]). Empty without a Local provider.
pub fn build_local_backend_rows(
    providers: &[ProviderConfig],
    active_local_backend: LocalBackendId,
) -> Vec<ProviderConfig> {
    let Some(local) = providers
        .iter()
        .find(|provider| provider.id == ProviderId::Local)
    else {
        return Vec::new();
    };
    let row = |name: &str, backend: LocalBackendId, hint: &str| ProviderConfig {
        display_name: name.to_string(),
        current_model: if active_local_backend == backend {
            local.current_model.clone()
        } else {
            hint.to_string()
        },
        ..local.clone()
    };
    vec![
        row("LM Studio", LocalBackendId::LmStudio, "Local server"),
        row("Unsloth", LocalBackendId::Unsloth, "Studio server"),
    ]
}

/// The Local backend shown at a row of the Local drill-in.
pub fn local_backend_at(index: i64) -> LocalBackendId {
    if index == 1 {
        LocalBackendId::Unsloth
    } else {
        LocalBackendId::LmStudio
    }
}

/// The row highlighted when the picker opens (`codexa-cupy` stands for the grouped row).
pub fn get_initial_provider_index(
    grouped_providers: &[ProviderConfig],
    initial_provider_id: Option<ProviderId>,
) -> usize {
    let Some(initial) = initial_provider_id else {
        return 0;
    };
    let target = if initial == ProviderId::CodexaCupy {
        ProviderId::CodexaNative
    } else {
        initial
    };
    grouped_providers
        .iter()
        .position(|provider| provider.id == target)
        .unwrap_or(0)
}

/// The list heading of a mode.
pub fn get_provider_picker_title(mode: ProviderPickerMode) -> &'static str {
    match mode {
        ProviderPickerMode::Providers => "Providers",
        ProviderPickerMode::CodexaNativeModels => "Codexa Native Models",
        ProviderPickerMode::LocalBackends => "Local Backends",
    }
}

/// The key hint of a mode.
pub fn get_provider_picker_help(mode: ProviderPickerMode) -> &'static str {
    match mode {
        ProviderPickerMode::Providers => "Enter use · M models · Esc close",
        ProviderPickerMode::LocalBackends => "Enter use · R refresh · Esc back",
        ProviderPickerMode::CodexaNativeModels => "Enter use · Esc back",
    }
}

/// Column widths of a provider table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderTableLayout {
    pub provider: i64,
    pub model: i64,
    pub context: i64,
    pub tool: i64,
    pub stream: i64,
    pub status: i64,
    pub trailing_padding: i64,
}

/// Column widths for a provider table `inner_width` columns wide. No table header is drawn
/// at present (the picker shows one-line rows), but the widths are kept for when it returns.
pub fn get_table_layout(inner_width: i64, is_micro: bool) -> ProviderTableLayout {
    if inner_width < 70 {
        let budget = 26.max(inner_width - 5 - 4);
        let status = 8.min(6.max(budget - 20));
        let tool = if inner_width < 65 { 0 } else { 4 };
        let stream = if inner_width < 65 { 0 } else { 4 };
        let or_four = |value: i64| if value == 0 { 4 } else { value };
        let context = if inner_width < 45 {
            0
        } else {
            11.min(10.max(budget - status - or_four(tool) - or_four(stream) - 16))
        };
        let provider = (if is_micro { 10 } else { 14 })
            .min(8.max(budget - status - tool - stream - context - 8));
        let model = 5.max(budget - provider - context - tool - stream - status);
        return ProviderTableLayout {
            provider,
            model,
            context,
            tool,
            stream,
            status,
            trailing_padding: 0,
        };
    }
    let share = |part: f64| (inner_width as f64 * part).floor() as i64;
    let provider = 22.min(12.max(share(0.18)));
    let status = 20.min(12.max(share(0.15)));
    let context = 14.min(11.max(share(0.12)));
    let tool = 4;
    let stream = 4;
    let fixed = 5 + provider + 1 + context + 1 + tool + 1 + stream + 1 + status;
    let model = 10.max(inner_width - fixed - 3);
    let trailing_padding = 0.max(inner_width - (fixed + 1 + model + 1));
    ProviderTableLayout {
        provider,
        model,
        context,
        tool,
        stream,
        status,
        trailing_padding,
    }
}

/// The visible part of the list and which chrome rows show. The picker always draws one line
/// per provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderPickerWindow {
    /// The first visible row; keep it as the next scroll offset.
    pub start: usize,
    /// One past the last visible row.
    pub end: usize,
    /// How many rows fit.
    pub capacity: usize,
    /// The highlighted row, held inside the list.
    pub selected_index: usize,
    /// Whether the list is longer than the window.
    pub has_overflow: bool,
    /// Rows above the window.
    pub hidden_above: usize,
    /// Rows below the window.
    pub hidden_below: usize,
    /// Show "n/total" in the heading because the list scrolls.
    pub show_range: bool,
    /// Draw the border.
    pub show_border: bool,
    /// Draw the heading row.
    pub show_title: bool,
}

/// What the window is computed from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderPickerWindowParams {
    /// The number of rows.
    pub item_count: usize,
    /// The highlighted row.
    pub selected_index: i64,
    /// The rows the panel may use.
    pub available_rows: i64,
    /// The previous window start.
    pub scroll_offset: i64,
    /// The active route's row, or -1.
    pub active_route_index: i64,
}

/// Fits the list into `available_rows`. The border needs at least 3 rows and the heading at
/// least 2.
///
/// When the list scrolls and the active route is outside the visible window, one more chrome
/// row is kept back. The model picker shows a "Current:" line in that row; this picker does
/// not, so the window is only shorter, which keeps the visible rows as they have always been.
pub fn calculate_provider_picker_window(
    params: ProviderPickerWindowParams,
) -> ProviderPickerWindow {
    let show_border = params.available_rows >= 3;
    let show_title = params.available_rows >= 2;
    let chrome_rows = i64::from(show_title);
    let viewport = |chrome: i64| {
        calculate_responsive_picker_viewport(PickerViewportOptions {
            item_count: params.item_count as f64,
            selected_index: params.selected_index as f64,
            available_rows: params.available_rows as f64,
            chrome_rows: chrome as f64,
            scroll_offset: Some(params.scroll_offset as f64),
        })
    };
    let outside = |window: &PickerViewport| {
        params.active_route_index < window.start as i64
            || params.active_route_index >= window.end as i64
    };
    let mut window = viewport(chrome_rows);
    if window.has_overflow && params.active_route_index >= 0 && outside(&window) {
        window = viewport(chrome_rows + 1);
    }
    ProviderPickerWindow {
        start: window.start,
        end: window.end,
        capacity: window.capacity,
        selected_index: window.selected_index,
        has_overflow: window.has_overflow,
        hidden_above: window.hidden_above,
        hidden_below: window.hidden_below,
        show_range: window.has_overflow,
        show_border,
        show_title,
    }
}

/// What a key asks the picker to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderPickerCommand {
    /// Nothing.
    None,
    /// Close the picker.
    Cancel,
    /// Move the highlight from its latest position.
    Move {
        /// Rows to move; negative moves up.
        delta: i64,
    },
    /// Move the highlight to a row.
    Jump {
        /// The row.
        index: usize,
    },
    /// Switch lists (drill in, or back out), highlight `index` and scroll to the top.
    Open {
        /// The list to show.
        mode: ProviderPickerMode,
        /// The row to highlight.
        index: usize,
    },
    /// Hand a choice to the application.
    Action {
        /// The provider chosen.
        provider_id: ProviderId,
        /// What to do with it.
        action: ProviderPickerAction,
        /// The backend chosen, only from the Local drill-in.
        local_backend: Option<LocalBackendId>,
        /// False when the action takes no backend (setting the default).
        with_local_backend: bool,
    },
}

/// What the key resolver knows about the picker.
#[derive(Debug, Clone, Copy)]
pub struct ProviderPickerKeyContext<'a> {
    /// The list shown.
    pub mode: ProviderPickerMode,
    /// Its row count.
    pub row_count: usize,
    /// Rows per page for Page Up and Page Down.
    pub page_size: i64,
    /// The highlighted provider.
    pub selected_provider: Option<&'a ProviderConfig>,
    /// The highlighted row.
    pub selected_index: i64,
    /// The provider rows (Codexa Native grouped).
    pub grouped_providers: &'a [ProviderConfig],
    /// The Codexa Native drill-in rows.
    pub codexa_native_models: &'a [ProviderConfig],
    /// The Local drill-in's row count.
    pub local_backend_row_count: usize,
    /// The Local backend in use.
    pub active_local_backend: LocalBackendId,
}

/// Maps a key to a picker command.
///
/// - Esc: from a drill-in, back to the provider list on the row it was opened from; from the
///   provider list, close. Ctrl+C and Ctrl+Q always close.
/// - Up/Down or `k`/`j`, Page Up/Page Down, Home/End: move the highlight.
/// - Enter or `U`: use the highlighted provider in Ubume (Codexa Native and Local open their
///   drill-in first).
/// - `M`: choose a model (Codexa Native opens its drill-in first).
/// - `S`: make the provider the default (Codexa Native opens its drill-in first).
pub fn resolve_provider_picker_key(
    input: &str,
    key: &Key,
    context: &ProviderPickerKeyContext<'_>,
) -> ProviderPickerCommand {
    let mode = context.mode;
    if key.ctrl && (input == "c" || input == "q") {
        return ProviderPickerCommand::Cancel;
    }
    if key.escape {
        if mode == ProviderPickerMode::Providers {
            return ProviderPickerCommand::Cancel;
        }
        let parent = if mode == ProviderPickerMode::LocalBackends {
            ProviderId::Local
        } else {
            ProviderId::CodexaNative
        };
        let index = context
            .grouped_providers
            .iter()
            .position(|provider| provider.id == parent)
            .unwrap_or(0);
        return ProviderPickerCommand::Open {
            mode: ProviderPickerMode::Providers,
            index,
        };
    }
    if key.home {
        return ProviderPickerCommand::Jump { index: 0 };
    }
    if key.end {
        return ProviderPickerCommand::Jump {
            index: context.row_count.saturating_sub(1),
        };
    }
    if key.page_up {
        return ProviderPickerCommand::Move {
            delta: -context.page_size,
        };
    }
    if key.page_down {
        return ProviderPickerCommand::Move {
            delta: context.page_size,
        };
    }
    if key.up_arrow || input == "k" {
        return ProviderPickerCommand::Move { delta: -1 };
    }
    if key.down_arrow || input == "j" {
        return ProviderPickerCommand::Move { delta: 1 };
    }

    let letter = input.to_lowercase();
    let shortcut = letter == "m" || letter == "u" || letter == "s" || key.return_key;
    let Some(selected) = context.selected_provider.filter(|_| shortcut) else {
        return ProviderPickerCommand::None;
    };
    let at_providers = mode == ProviderPickerMode::Providers;
    // Grouped rows open their drill-in instead of acting on the group.
    if at_providers
        && selected.id == ProviderId::CodexaNative
        && !context.codexa_native_models.is_empty()
    {
        let index = context
            .codexa_native_models
            .iter()
            .position(|provider| provider.is_active_route || provider.is_default)
            .unwrap_or(0);
        return ProviderPickerCommand::Open {
            mode: ProviderPickerMode::CodexaNativeModels,
            index,
        };
    }
    if (letter == "u" || key.return_key)
        && at_providers
        && selected.id == ProviderId::Local
        && context.local_backend_row_count > 0
    {
        let index = if context.active_local_backend == LocalBackendId::Unsloth {
            1
        } else {
            0
        };
        return ProviderPickerCommand::Open {
            mode: ProviderPickerMode::LocalBackends,
            index,
        };
    }

    let local_backend = (mode == ProviderPickerMode::LocalBackends)
        .then(|| local_backend_at(context.selected_index));
    if letter == "m" {
        return ProviderPickerCommand::Action {
            provider_id: selected.id,
            action: ProviderPickerAction::SelectModel,
            local_backend,
            with_local_backend: true,
        };
    }
    if letter == "s" {
        return ProviderPickerCommand::Action {
            provider_id: selected.id,
            action: ProviderPickerAction::SetDefault,
            local_backend: None,
            with_local_backend: false,
        };
    }
    ProviderPickerCommand::Action {
        provider_id: selected.id,
        action: ProviderPickerAction::UseInUbume,
        local_backend,
        with_local_backend: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ubume_core::provider_launcher::types::{ProviderBackendType, ProviderRouteMode};

    fn provider(id: ProviderId) -> ProviderConfig {
        ProviderConfig {
            id,
            display_name: id.id().to_string(),
            current_model: format!("{}-model", id.id()),
            context_length_label: None,
            context_length_source: None,
            capability_profile: None,
            backend_type: ProviderBackendType::OpenaiApiKey,
            route_mode: ProviderRouteMode::InUbume,
            enabled: true,
            status_label: String::new(),
            launch_command: None,
            is_default: false,
            is_active_route: false,
            route_unavailable_reason: None,
            route_diagnostics: None,
        }
    }

    fn grouped() -> Vec<ProviderConfig> {
        vec![
            provider(ProviderId::Openai),
            provider(ProviderId::CodexaNative),
            provider(ProviderId::Local),
        ]
    }

    fn native_models() -> Vec<ProviderConfig> {
        vec![
            provider(ProviderId::CodexaNative),
            ProviderConfig {
                is_default: true,
                ..provider(ProviderId::CodexaCupy)
            },
        ]
    }

    fn key(set: impl FnOnce(&mut Key)) -> Key {
        let mut key = Key::default();
        set(&mut key);
        key
    }

    fn context<'a>(
        grouped: &'a [ProviderConfig],
        native: &'a [ProviderConfig],
    ) -> ProviderPickerKeyContext<'a> {
        ProviderPickerKeyContext {
            mode: ProviderPickerMode::Providers,
            row_count: grouped.len(),
            page_size: 5,
            selected_provider: grouped.first(),
            selected_index: 0,
            grouped_providers: grouped,
            codexa_native_models: native,
            local_backend_row_count: 2,
            active_local_backend: LocalBackendId::Unsloth,
        }
    }

    #[test]
    fn navigation_keys_move_relative_to_the_latest_index_or_jump() {
        let (grouped, native) = (grouped(), native_models());
        let context = context(&grouped, &native);
        let none = Key::default();
        assert_eq!(
            resolve_provider_picker_key("j", &none, &context),
            ProviderPickerCommand::Move { delta: 1 }
        );
        assert_eq!(
            resolve_provider_picker_key("", &key(|key| key.up_arrow = true), &context),
            ProviderPickerCommand::Move { delta: -1 }
        );
        assert_eq!(
            resolve_provider_picker_key("", &key(|key| key.page_down = true), &context),
            ProviderPickerCommand::Move { delta: 5 }
        );
        assert_eq!(
            resolve_provider_picker_key("", &key(|key| key.end = true), &context),
            ProviderPickerCommand::Jump { index: 2 }
        );
    }

    #[test]
    fn esc_backs_out_of_a_drill_in_to_its_parent_row_and_cancels_at_the_top_level() {
        let (grouped, native) = (grouped(), native_models());
        let escape = key(|key| key.escape = true);
        assert_eq!(
            resolve_provider_picker_key("", &escape, &context(&grouped, &native)),
            ProviderPickerCommand::Cancel
        );
        let in_backends = ProviderPickerKeyContext {
            mode: ProviderPickerMode::LocalBackends,
            ..context(&grouped, &native)
        };
        assert_eq!(
            resolve_provider_picker_key("", &escape, &in_backends),
            ProviderPickerCommand::Open {
                mode: ProviderPickerMode::Providers,
                index: 2
            }
        );
        assert_eq!(
            resolve_provider_picker_key("q", &key(|key| key.ctrl = true), &in_backends),
            ProviderPickerCommand::Cancel
        );
    }

    #[test]
    fn grouped_rows_drill_in_instead_of_acting() {
        let (grouped, native) = (grouped(), native_models());
        let on_native = ProviderPickerKeyContext {
            selected_provider: grouped.get(1),
            selected_index: 1,
            ..context(&grouped, &native)
        };
        for input in ["m", "u", "s"] {
            assert_eq!(
                resolve_provider_picker_key(input, &Key::default(), &on_native),
                ProviderPickerCommand::Open {
                    mode: ProviderPickerMode::CodexaNativeModels,
                    index: 1
                }
            );
        }
        let on_local = ProviderPickerKeyContext {
            selected_provider: grouped.get(2),
            selected_index: 2,
            ..context(&grouped, &native)
        };
        assert_eq!(
            resolve_provider_picker_key("\r", &key(|key| key.return_key = true), &on_local),
            ProviderPickerCommand::Open {
                mode: ProviderPickerMode::LocalBackends,
                index: 1
            }
        );
        assert_eq!(
            resolve_provider_picker_key("m", &Key::default(), &on_local),
            ProviderPickerCommand::Action {
                provider_id: ProviderId::Local,
                action: ProviderPickerAction::SelectModel,
                local_backend: None,
                with_local_backend: true,
            }
        );
    }

    #[test]
    fn actions_from_the_local_drill_in_carry_the_highlighted_backend_and_set_default_never_does() {
        let (grouped, native) = (grouped(), native_models());
        let local = provider(ProviderId::Local);
        let in_backends = ProviderPickerKeyContext {
            mode: ProviderPickerMode::LocalBackends,
            selected_provider: Some(&local),
            selected_index: 1,
            ..context(&grouped, &native)
        };
        assert_eq!(
            resolve_provider_picker_key("u", &Key::default(), &in_backends),
            ProviderPickerCommand::Action {
                provider_id: ProviderId::Local,
                action: ProviderPickerAction::UseInUbume,
                local_backend: Some(LocalBackendId::Unsloth),
                with_local_backend: true,
            }
        );
        assert_eq!(
            resolve_provider_picker_key("s", &Key::default(), &in_backends),
            ProviderPickerCommand::Action {
                provider_id: ProviderId::Local,
                action: ProviderPickerAction::SetDefault,
                local_backend: None,
                with_local_backend: false,
            }
        );
        assert_eq!(
            resolve_provider_picker_key("x", &Key::default(), &in_backends),
            ProviderPickerCommand::None
        );
        let nothing_selected = ProviderPickerKeyContext {
            selected_provider: None,
            ..context(&grouped, &native)
        };
        assert_eq!(
            resolve_provider_picker_key("m", &Key::default(), &nothing_selected),
            ProviderPickerCommand::None
        );
    }

    #[test]
    fn local_backend_rows_show_the_model_only_on_the_active_backend() {
        let rows =
            build_local_backend_rows(&[provider(ProviderId::Local)], LocalBackendId::Unsloth);
        let shown: Vec<(&str, &str)> = rows
            .iter()
            .map(|row| (row.display_name.as_str(), row.current_model.as_str()))
            .collect();
        assert_eq!(
            shown,
            [("LM Studio", "Local server"), ("Unsloth", "local-model")]
        );
        assert!(
            build_local_backend_rows(&[provider(ProviderId::Openai)], LocalBackendId::Unsloth)
                .is_empty()
        );
        assert_eq!(
            get_initial_provider_index(&grouped(), Some(ProviderId::CodexaCupy)),
            1
        );
        assert_eq!(get_initial_provider_index(&grouped(), None), 0);
    }

    #[test]
    fn the_window_reserves_a_row_while_the_active_route_is_scrolled_out_of_view() {
        let base = ProviderPickerWindowParams {
            item_count: 10,
            selected_index: 0,
            available_rows: 6,
            scroll_offset: 0,
            active_route_index: 1,
        };
        let visible = calculate_provider_picker_window(base);
        let hidden = calculate_provider_picker_window(ProviderPickerWindowParams {
            active_route_index: 9,
            ..base
        });
        assert_eq!(visible.end - visible.start, 5);
        assert_eq!(hidden.end - hidden.start, 4);
        assert_eq!(
            (visible.show_border, visible.show_title, visible.show_range),
            (true, true, true)
        );
        let tiny = calculate_provider_picker_window(ProviderPickerWindowParams {
            available_rows: 1,
            active_route_index: -1,
            ..base
        });
        assert_eq!((tiny.show_border, tiny.show_title), (false, false));
    }

    #[test]
    fn get_table_layout_calculations_for_wide_terminals() {
        let columns = get_table_layout(146, false);
        assert!(columns.model > 30, "model column {}", columns.model);
        assert!(columns.status <= 22 && columns.status >= 16);
        assert!(columns.provider <= 22);
        assert!(columns.trailing_padding >= 0);
    }
}

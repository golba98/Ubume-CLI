//! The reference's own `ProviderPicker.test.tsx`, case by case. Each test draws the picker with
//! the stand-in for Ink's input handling, presses the keys the reference's test writes to
//! stdin, and checks the same things about the text on screen and the callbacks. The provider
//! lists the reference builds with its registry come from the registry golden.

mod panel_support;

use panel_support::{Driven, InkInput, theme};
use serde::Deserialize;
use std::collections::BTreeMap;
use ubume_core::provider_launcher::types::{
    LocalBackendId, ProviderBackendType, ProviderConfig, ProviderId, ProviderRouteMode,
};
use ubume_layout::render_to_string;
use ubume_term::input::Key;
use ubume_testkit::load_golden;
use ubume_ui::layout::{LayoutMode, PanelLayout, create_layout_snapshot};
use ubume_ui::panels::model_picker_screen::PickerLayout;
use ubume_ui::panels::provider_picker::{
    LocalBackendState, LocalBackendStatus, LocalBackendStatuses, ProviderPickerEvent,
    ProviderPickerProps, ProviderPickerState, view,
};
use ubume_ui::panels::provider_picker_model::{
    get_codexa_native_model_providers, group_codexa_native_providers,
};

const DOWN: &str = "\u{1b}[B";
const ESC: &str = "\u{1b}";

#[derive(Deserialize)]
struct Registry {
    lists: BTreeMap<String, Vec<ProviderConfig>>,
    #[serde(rename = "visibleNames")]
    visible_names: BTreeMap<String, Vec<String>>,
}

fn registry() -> Registry {
    load_golden("ui", "panels_routing_provider_picker_registry.json")
}

/// A provider as the reference's `buildMockProvider` makes it.
fn mock(id: ProviderId, name: &str) -> ProviderConfig {
    ProviderConfig {
        id,
        display_name: name.to_string(),
        current_model: "gpt-5.4-mini".to_string(),
        context_length_label: None,
        context_length_source: None,
        capability_profile: None,
        backend_type: ProviderBackendType::OpenaiApiKey,
        route_mode: ProviderRouteMode::InUbume,
        enabled: true,
        status_label: "Enabled".to_string(),
        launch_command: None,
        is_default: false,
        is_active_route: false,
        route_unavailable_reason: None,
        route_diagnostics: None,
    }
}

/// The picker as the reference's tests mount it.
struct Harness {
    providers: Vec<ProviderConfig>,
    statuses: LocalBackendStatuses,
    message: Option<String>,
    layout: PickerLayout,
    state: ProviderPickerState,
    ink: InkInput,
    /// What the application was told: `provider:action[:backend]`, `cancel`, `open`, `leave`.
    events: Vec<String>,
}

#[derive(Default)]
struct Options {
    cols: usize,
    rows: usize,
    panel_layout: Option<PanelLayout>,
    available_rows: Option<usize>,
    statuses: LocalBackendStatuses,
    message: Option<String>,
}

impl Options {
    fn size(cols: usize, rows: usize) -> Options {
        Options {
            cols,
            rows,
            ..Options::default()
        }
    }
}

fn describe(event: &ProviderPickerEvent) -> String {
    match event {
        ProviderPickerEvent::Action {
            provider_id,
            action,
            local_backend,
            ..
        } => format!(
            "{}:{}{}",
            provider_id.id(),
            action.id(),
            local_backend.map_or(String::new(), |backend| format!(":{}", backend.id()))
        ),
        ProviderPickerEvent::Cancel => "cancel".to_string(),
        ProviderPickerEvent::LocalBackendsOpen => "open".to_string(),
        ProviderPickerEvent::LocalBackendsLeave => "leave".to_string(),
    }
}

#[derive(Clone)]
struct Driver {
    state: ProviderPickerState,
    providers: Vec<ProviderConfig>,
    statuses: LocalBackendStatuses,
    message: Option<String>,
    layout: PickerLayout,
    events: Vec<String>,
}

impl Driver {
    fn props(&self, focused: bool) -> ProviderPickerProps<'_> {
        ProviderPickerProps {
            providers: &self.providers,
            active_local_backend: LocalBackendId::LmStudio,
            local_backend_statuses: &self.statuses,
            local_selection_message: self.message.as_deref(),
            focused,
            debug_layout: false,
        }
    }
}

impl Driven for Driver {
    fn key(
        &mut self,
        rendered: &Self,
        input: &str,
        key: &Key,
        focused: bool,
        focus: &mut bool,
        _now: f64,
    ) -> Vec<serde_json::Value> {
        if key.tab {
            *focus = true;
        }
        let props = rendered.props(focused);
        let events = self
            .state
            .input(&rendered.state, input, key, &props, &rendered.layout);
        self.events.extend(events.iter().map(describe));
        Vec::new()
    }

    fn after_draw(&mut self, _focus: &mut bool, _now: f64) -> Vec<serde_json::Value> {
        self.state.sync_effects(&self.layout);
        Vec::new()
    }
}

impl Harness {
    fn new(providers: Vec<ProviderConfig>, options: Options) -> Harness {
        let viewport = create_layout_snapshot(
            Some(u16::try_from(options.cols).unwrap_or(120)),
            Some(u16::try_from(options.rows).unwrap_or(24)),
            None,
        );
        let layout = PickerLayout {
            layout: Some(viewport.layout()),
            content_width: Some(viewport.content_width),
            panel_layout: options.panel_layout,
            available_rows: options.available_rows,
            ..PickerLayout::default()
        };
        let mut harness = Harness {
            providers,
            statuses: options.statuses,
            message: options.message,
            layout,
            state: ProviderPickerState::new(
                &ProviderPickerProps {
                    providers: &[],
                    active_local_backend: LocalBackendId::LmStudio,
                    local_backend_statuses: &LocalBackendStatuses::default(),
                    local_selection_message: None,
                    focused: true,
                    debug_layout: false,
                },
                None,
                &PickerLayout::default(),
            ),
            ink: InkInput::new(),
            events: Vec::new(),
        };
        let driver = harness.driver();
        harness.state = ProviderPickerState::new(&driver.props(true), None, &harness.layout);
        harness
    }

    fn driver(&self) -> Driver {
        Driver {
            state: self.state.clone(),
            providers: self.providers.clone(),
            statuses: self.statuses.clone(),
            message: self.message.clone(),
            layout: self.layout,
            events: Vec::new(),
        }
    }

    /// Writes one chunk to stdin and lets the draw that follows happen.
    fn write(&mut self, chunk: &str) {
        let mut driver = self.driver();
        let wait = if chunk == ESC { 60.0 } else { 0.0 };
        self.ink.step(&mut driver, Some(chunk), wait);
        self.state = driver.state;
        self.events.extend(driver.events);
    }

    /// The text on screen: the picker as drawn into the reference test terminal, 120 columns
    /// wide whatever the layout says.
    fn frame(&self) -> String {
        let driver = self.driver();
        let element = view(
            &driver.props(self.ink.focused),
            &self.state,
            theme("purple"),
            &self.layout,
        );
        strip(&render_to_string(&element, 120))
    }

    fn lines(&self) -> Vec<String> {
        self.frame().split('\n').map(str::to_string).collect()
    }

    fn take_events(&mut self) -> Vec<String> {
        std::mem::take(&mut self.events)
    }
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

fn visible_names(providers: &[ProviderConfig]) -> Vec<String> {
    providers
        .iter()
        .map(|provider| {
            if provider.id == ProviderId::Mistral {
                "Mistral Vibe".to_string()
            } else {
                provider.display_name.clone()
            }
        })
        .collect()
}

fn assert_provider_order(frame: &str, names: &[String]) {
    let mut previous: Option<usize> = None;
    for name in names {
        let next = frame
            .find(name.as_str())
            .unwrap_or_else(|| panic!("expected {name} to render in\n{frame}"));
        assert!(
            previous.is_none_or(|previous| next > previous),
            "expected {name} to render after the previous provider"
        );
        previous = Some(next);
    }
}

fn assert_provider_rows_are_adjacent(frame: &str, names: &[String]) {
    let lines: Vec<&str> = frame.split('\n').collect();
    let indexes: Vec<usize> = names
        .iter()
        .map(|name| {
            lines
                .iter()
                .position(|line| line.contains(name.as_str()))
                .unwrap_or_else(|| panic!("expected {name} row to render"))
        })
        .collect();
    for pair in indexes.windows(2) {
        assert_eq!(
            pair[1],
            pair[0] + 1,
            "expected no blank row between providers"
        );
    }
}

fn assert_selected_provider_line(frame: &str, name: &str) {
    let line = frame
        .split('\n')
        .find(|line| line.contains(name))
        .unwrap_or_else(|| panic!("expected {name} row to render in\n{frame}"));
    assert!(
        line.contains('>'),
        "expected {name} row to contain the selected marker: {line}"
    );
}

fn contains_any(text: &str, words: &[&str]) -> bool {
    words.iter().any(|word| text.contains(word))
}

fn border_line_length(frame: &str) -> usize {
    frame
        .split('\n')
        .find(|line| line.contains('╭'))
        .unwrap_or_else(|| panic!("should find the top border line in\n{frame}"))
        .chars()
        .count()
}

fn lists() -> BTreeMap<String, Vec<ProviderConfig>> {
    registry().lists
}

fn press(harness: &mut Harness, chunks: &[&str]) {
    for chunk in chunks {
        harness.write(chunk);
    }
}

fn downs(count: usize) -> Vec<&'static str> {
    vec![DOWN; count]
}

fn index_of(providers: &[ProviderConfig], id: ProviderId) -> usize {
    providers
        .iter()
        .position(|provider| provider.id == id)
        .unwrap_or_else(|| panic!("no provider {}", id.id()))
}

fn harness_registry() -> Vec<ProviderConfig> {
    lists().remove("harness").unwrap_or_default()
}

fn names_of_default_registry() -> Vec<String> {
    registry().visible_names.remove("plain").unwrap_or_default()
}

#[test]
fn provider_picker_renders_compact_aligned_provider_rows() {
    let harness = Harness::new(harness_registry(), Options::size(100, 22));
    let frame = harness.frame();
    let names = names_of_default_registry();
    assert!(frame.contains("Providers"));
    assert!(frame.contains("Enter use · M models · Esc close"));
    for name in &names {
        assert!(frame.contains(name.as_str()), "{name} in\n{frame}");
    }
    assert_provider_order(&frame, &names);
    assert_provider_rows_are_adjacent(&frame, &names);
    assert!(!contains_any(&frame, &["Context", "Tool", "Strm"]));
    assert!(!contains_any(&frame, &["Ready", "Active", "Off", "Config"]));
    assert!(!frame.contains("0/unknown"));
}

#[test]
fn provider_picker_stays_readable_in_a_cramped_terminal_layout() {
    let providers = lists().remove("mini").unwrap_or_default();
    let harness = Harness::new(providers, Options::size(44, 18));
    let output = harness.frame();
    assert!(output.contains("Providers"));
    assert!(!output.contains("Gemini CLIEnabled"));
    for name in ["OpenAI", "Anthrop", "Google", "Local", "Mistral"] {
        assert!(output.contains(name), "{name} in\n{output}");
    }
    assert!(!contains_any(
        &output,
        &["Ready", "Active", "Off", "Config"]
    ));
    assert!(!output.contains("undefined"));
}

#[test]
fn provider_picker_small_layout_renders_the_providers() {
    // The reference also checks that React logs no warning about an `availableRows` prop on a
    // fragment; there is no such prop here.
    let providers = lists().remove("mini").unwrap_or_default();
    let harness = Harness::new(providers, Options::size(70, 15));
    let output = harness.frame();
    assert!(output.contains("Providers"));
    assert!(output.contains("Anthropic"));
}

#[test]
fn provider_picker_supports_setting_default_with_s() {
    let mut harness = Harness::new(harness_registry(), Options::size(100, 22));
    press(&mut harness, &[DOWN, "s"]);
    assert_eq!(harness.take_events(), ["anthropic:set-default"]);
}

#[test]
fn provider_picker_enter_uses_the_selected_provider_directly_in_ubume() {
    let mut harness = Harness::new(harness_registry(), Options::size(100, 22));
    press(&mut harness, &[DOWN, "\r"]);
    assert_eq!(harness.take_events(), ["anthropic:use-in-ubume"]);
    let frame = harness.frame();
    assert!(!frame.contains("Provider action") && !frame.contains("Launch external CLI"));
}

#[test]
fn provider_picker_reports_anthropic_in_ubume_route_actions_without_launching() {
    let mut harness = Harness::new(harness_registry(), Options::size(100, 22));
    press(&mut harness, &[DOWN, "\r"]);
    assert_eq!(harness.take_events(), ["anthropic:use-in-ubume"]);
}

#[test]
fn provider_picker_reports_mistral_vibe_in_ubume_route_actions_without_launching() {
    let providers = lists().remove("plain").unwrap_or_default();
    let mistral = index_of(&providers, ProviderId::Mistral);
    let mut harness = Harness::new(harness_registry(), Options::size(100, 22));
    press(&mut harness, &downs(mistral));
    press(&mut harness, &["\r"]);
    assert_eq!(harness.take_events(), ["mistral:use-in-ubume"]);
    assert!(!harness.frame().contains("Provider action"));
}

#[test]
fn provider_picker_opens_local_backends_and_enter_selects_lm_studio() {
    let local = index_of(&harness_registry(), ProviderId::Local);
    let mut harness = Harness::new(harness_registry(), Options::size(100, 22));
    press(&mut harness, &downs(local));
    press(&mut harness, &["\r"]);
    let frame = harness.frame();
    assert!(frame.contains("Local Backends"));
    assert!(frame.contains("LM Studio"));
    assert!(frame.contains("Unsloth"));
    press(&mut harness, &["\r"]);
    assert_eq!(harness.take_events(), ["local:use-in-ubume:lm-studio"]);
    let frame = harness.frame();
    assert!(!frame.contains("Provider action") && !frame.contains("diagnostics"));
}

#[test]
fn provider_picker_selects_unsloth_from_the_local_backends_page() {
    let local = index_of(&harness_registry(), ProviderId::Local);
    let mut harness = Harness::new(harness_registry(), Options::size(100, 22));
    press(&mut harness, &downs(local));
    press(&mut harness, &["\r", DOWN, "\r"]);
    assert_eq!(harness.take_events(), ["local:use-in-ubume:unsloth"]);
}

fn status(state: LocalBackendState, label: &str) -> Option<LocalBackendStatus> {
    Some(LocalBackendStatus {
        state,
        label: label.to_string(),
    })
}

#[test]
fn local_backends_page_shows_independent_statuses_and_refreshes_both_only_on_r() {
    let providers = lists().remove("plain").unwrap_or_default();
    let local = index_of(&providers, ProviderId::Local);
    let mut harness = Harness::new(
        providers,
        Options {
            statuses: LocalBackendStatuses {
                lm_studio: status(LocalBackendState::NotRunning, "Not running"),
                unsloth: status(LocalBackendState::NoModel, "No model loaded"),
            },
            ..Options::size(100, 22)
        },
    );
    press(&mut harness, &downs(local));
    press(&mut harness, &["\r"]);
    let frame = harness.frame();
    let row = |name: &str, label: &str| {
        frame.split('\n').any(|line| {
            line.find(name).is_some_and(|at| {
                let rest = line[at + name.len()..].trim_start();
                rest.starts_with(&format!("— {label}"))
            })
        })
    };
    assert!(row("LM Studio", "Not running"), "{frame}");
    assert!(row("Unsloth", "No model loaded"), "{frame}");
    assert!(
        !harness.events.iter().any(|event| event == "open"),
        "opening the list must not query either server"
    );
    press(&mut harness, &["r"]);
    assert_eq!(
        harness
            .events
            .iter()
            .filter(|event| *event == "open")
            .count(),
        1,
        "R explicitly refreshes both backend badges"
    );
}

#[test]
fn provider_picker_cancels_from_provider_list_with_esc() {
    let mut harness = Harness::new(harness_registry(), Options::size(100, 22));
    press(&mut harness, &[ESC]);
    assert_eq!(harness.take_events(), ["cancel"]);
}

#[test]
fn pressing_u_fires_use_in_ubume_for_the_selected_provider() {
    let mut harness = Harness::new(harness_registry(), Options::size(100, 22));
    press(&mut harness, &["u"]);
    assert_eq!(harness.take_events(), ["openai:use-in-ubume"]);
}

#[test]
fn pressing_u_after_navigating_down_fires_use_in_ubume_for_the_selected_provider() {
    let mut harness = Harness::new(harness_registry(), Options::size(100, 22));
    press(&mut harness, &["j", "u"]);
    assert_eq!(harness.take_events(), ["anthropic:use-in-ubume"]);
}

#[test]
fn provider_picker_renders_provider_names_only_at_normal_width() {
    let providers = vec![mock(ProviderId::Openai, "OpenAI"), {
        let mut provider = mock(ProviderId::Anthropic, "Anthropic");
        provider.current_model = "claude-3-opus".to_string();
        provider
    }];
    let harness = Harness::new(providers, Options::size(110, 32));
    let output = harness.frame();
    assert!(output.contains("Providers"));
    assert!(!contains_any(
        &output,
        &["Status", "Context", "Tool", "Strm"]
    ));
    assert!(output.contains("OpenAI"));
    assert!(!contains_any(&output, &["gpt-5.4-mini", "claude-3-opus"]));
}

#[test]
fn provider_picker_keeps_provider_only_rows_at_narrow_widths() {
    let providers = vec![mock(ProviderId::Openai, "OpenAI")];
    for (cols, available_cols) in [(60, 56), (40, 36)] {
        let harness = Harness::new(
            providers.clone(),
            Options {
                panel_layout: Some(PanelLayout {
                    mode: LayoutMode::Regular,
                    available_rows: 15,
                    available_cols,
                }),
                ..Options::size(cols, 28)
            },
        );
        let output = harness.frame();
        if cols == 60 {
            assert!(output.contains("OpenAI"));
            assert!(!output.contains("gpt-5.4-mini"));
        }
        assert!(!contains_any(&output, &["Context", "Tool", "Strm"]));
    }
}

#[test]
fn provider_picker_at_maximized_width_still_omits_model_names() {
    let harness = Harness::new(
        vec![mock(ProviderId::Openai, "OpenAI")],
        Options::size(150, 30),
    );
    let output = harness.frame();
    assert!(border_line_length(&output) > 100);
    assert!(output.contains("OpenAI"));
    assert!(!output.contains("gpt-5.4-mini"));
}

#[test]
fn provider_picker_renders_only_the_selection_marker() {
    let mut provider = mock(ProviderId::Openai, "OpenAI");
    provider.is_default = true;
    provider.is_active_route = true;
    let harness = Harness::new(vec![provider], Options::size(80, 24));
    let output = harness.frame();
    assert!(output.contains("> OpenAI"));
    assert!(!output.contains('*') && !output.contains("@OpenAI"));
}

#[test]
fn provider_picker_table_rendering_down_j_moves_one_provider_not_two() {
    let mut harness = Harness::new(harness_registry(), Options::size(100, 22));
    press(&mut harness, &["j"]);
    let frame = harness.frame();
    let line = frame
        .split('\n')
        .find(|line| line.contains("Anthropic"))
        .unwrap_or_default();
    assert!(line.contains('>'), "{frame}");
    assert!(!frame.contains("> * @ OpenAI"));
    let open_ai = frame
        .split('\n')
        .find(|line| line.contains("OpenAI"))
        .unwrap_or_default();
    assert!(!open_ai.contains('>'), "only one row is selected");
}

#[test]
fn provider_picker_wide_layout_still_renders_only_provider_names() {
    let harness = Harness::new(
        vec![mock(ProviderId::Openai, "OpenAI")],
        Options::size(180, 24),
    );
    let output = harness.frame();
    assert!(border_line_length(&output) > 100);
    let data = output
        .split('\n')
        .find(|line| line.contains("OpenAI"))
        .unwrap_or_default();
    assert!(!contains_any(data, &["gpt-5.4-mini", "Enabled"]));
}

#[test]
fn provider_picker_width_at_content_width_171_is_over_150() {
    let harness = Harness::new(
        vec![mock(ProviderId::Openai, "OpenAI")],
        Options::size(180, 24),
    );
    assert!(border_line_length(&harness.frame()) > 150);
}

#[test]
fn provider_picker_width_at_content_width_207_is_over_190() {
    let harness = Harness::new(
        vec![mock(ProviderId::Openai, "OpenAI")],
        Options::size(220, 24),
    );
    assert!(border_line_length(&harness.frame()) > 190);
}

fn five() -> Vec<ProviderConfig> {
    vec![
        mock(ProviderId::Openai, "ProviderOne"),
        mock(ProviderId::Anthropic, "ProviderTwo"),
        mock(ProviderId::Google, "ProviderThree"),
        mock(ProviderId::Local, "ProviderFour"),
        mock(ProviderId::Mistral, "ProviderFive"),
    ]
}

#[test]
fn provider_picker_with_5_providers_shows_all_providers_when_rows_are_sufficient() {
    let harness = Harness::new(five(), Options::size(120, 40));
    let output = harness.frame();
    for name in [
        "ProviderOne",
        "ProviderTwo",
        "ProviderThree",
        "ProviderFour",
        "ProviderFive",
    ] {
        assert!(output.contains(name), "{name}");
    }
}

#[test]
fn provider_picker_does_not_reserve_excessive_empty_vertical_rows() {
    let harness = Harness::new(five(), Options::size(120, 40));
    let empty_panel_lines = harness
        .lines()
        .iter()
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
        .filter(|line| {
            line.starts_with('│')
                && line.ends_with('│')
                && line
                    .trim_start_matches('│')
                    .trim_end_matches('│')
                    .trim()
                    .is_empty()
        })
        .count();
    assert_eq!(
        empty_panel_lines, 0,
        "Compact mode should not render empty interior panel rows"
    );
}

#[test]
fn provider_picker_at_100x21_uses_compact_mode_and_shows_all_selectable_providers() {
    let providers = lists().remove("miniDefault").unwrap_or_default();
    let harness = Harness::new(providers.clone(), Options::size(100, 21));
    let frame = harness.frame();
    let names = visible_names(&providers);
    for name in &names {
        assert!(frame.contains(name.as_str()), "{name} in\n{frame}");
    }
    assert_provider_order(&frame, &names);
    assert_provider_rows_are_adjacent(&frame, &names);
    assert!(!frame.contains("Showing") && !frame.contains(" more"));
    assert!(!frame.contains("Current:"));
    assert!(frame.contains("OpenAI") && frame.contains("Anthropic") && frame.contains("Local"));
    assert!(!frame.contains("Antigravity"));
    assert!(frame.contains("Google"));
}

fn render_at_index(
    providers: &[ProviderConfig],
    selected: usize,
    cols: usize,
    rows: usize,
) -> String {
    let mut harness = Harness::new(providers.to_vec(), Options::size(cols, rows));
    press(&mut harness, &vec!["j"; selected]);
    harness.frame()
}

#[test]
fn provider_picker_keeps_each_selected_provider_visible_at_normal_size() {
    let providers = lists().remove("miniDefault").unwrap_or_default();
    let names = visible_names(&providers);
    for (index, name) in names.iter().enumerate() {
        let frame = render_at_index(&providers, index, 100, 21);
        assert!(frame.contains(name.as_str()));
        assert_provider_order(&frame, &names);
        assert_selected_provider_line(&frame, name);
        assert!(!frame.contains("Showing"));
    }
}

#[test]
fn provider_picker_cursor_remains_visible_on_codexa_native_and_local() {
    let providers = lists().remove("localDevDefault").unwrap_or_default();
    let native = index_of(&providers, ProviderId::CodexaNative);
    assert_selected_provider_line(
        &render_at_index(&providers, native, 100, 21),
        "Codexa Native",
    );
    let grouped = group_codexa_native_providers(&providers);
    let local = index_of(&grouped, ProviderId::Local);
    assert_selected_provider_line(&render_at_index(&providers, local, 100, 21), "Local");
}

#[test]
fn codexa_native_grouping_keeps_route_identities_while_improving_model_labels() {
    let providers = lists().remove("localDev").unwrap_or_default();
    let grouped = group_codexa_native_providers(&providers);
    let models = get_codexa_native_model_providers(&providers);
    assert_eq!(
        grouped
            .iter()
            .filter(|provider| provider.display_name == "Codexa Native")
            .count(),
        1
    );
    assert!(
        !grouped
            .iter()
            .any(|provider| provider.display_name == "codexa-PyTorch")
    );
    assert!(
        !grouped
            .iter()
            .any(|provider| provider.display_name == "CuPy")
    );
    assert_eq!(
        models
            .iter()
            .map(|provider| (provider.id.id(), provider.display_name.as_str()))
            .collect::<Vec<_>>(),
        [
            ("codexa-native", "Codexa PyTorch"),
            ("codexa-cupy", "Codexa CuPy")
        ]
    );
}

#[test]
fn codexa_native_opens_a_responsive_child_page_and_selects_exactly_one_backend() {
    let providers = lists().remove("localDev").unwrap_or_default();
    let native = index_of(
        &group_codexa_native_providers(&providers),
        ProviderId::CodexaNative,
    );
    let mut harness = Harness::new(providers, Options::size(100, 21));
    press(&mut harness, &vec!["j"; native]);
    press(&mut harness, &["\r"]);
    let child = harness.frame();
    assert!(child.contains("Codexa Native Models"));
    assert!(child.contains("Codexa PyTorch"));
    assert!(child.contains("Codexa CuPy"));
    assert!(!contains_any(
        &child,
        &["OpenAI", "Anthropic", "Mistral Vibe", "Local"]
    ));
    assert!(harness.events.is_empty());
    press(&mut harness, &["j"]);
    press(&mut harness, &["\r"]);
    assert_eq!(harness.take_events(), ["codexa-cupy:use-in-ubume"]);
}

#[test]
fn codexa_native_child_page_inherits_compact_resize_windowing_and_escape_returns_to_providers() {
    let providers = lists().remove("localDev").unwrap_or_default();
    let native = index_of(
        &group_codexa_native_providers(&providers),
        ProviderId::CodexaNative,
    );
    let mut harness = Harness::new(
        providers,
        Options {
            panel_layout: Some(PanelLayout {
                mode: LayoutMode::Compact,
                available_rows: 2,
                available_cols: 42,
            }),
            ..Options::size(44, 12)
        },
    );
    press(&mut harness, &vec!["j"; native]);
    press(&mut harness, &["\r"]);
    assert!(harness.frame().contains("Codexa Native Models · 1/2"));
    press(&mut harness, &["j"]);
    let resized = harness.frame();
    assert!(resized.contains("Codexa Native Models · 2/2"));
    assert_selected_provider_line(&resized, "Codexa CuPy");
    press(&mut harness, &[ESC]);
    let parent = harness.frame();
    assert!(parent.contains("Providers"));
    assert_selected_provider_line(&parent, "Codexa Native");
}

#[test]
fn provider_picker_at_wide_standard_size_keeps_selectable_providers_compact_and_contiguous() {
    let providers = lists().remove("miniDefault").unwrap_or_default();
    let harness = Harness::new(providers.clone(), Options::size(150, 30));
    let frame = harness.frame();
    let names = visible_names(&providers);
    for name in &names {
        assert!(frame.contains(name.as_str()));
    }
    assert_provider_order(&frame, &names);
    assert_provider_rows_are_adjacent(&frame, &names);
    assert!(!frame.contains("Showing"));
    assert!(frame.contains("Google"));
    assert!(!frame.contains(" more"));
    assert!(!contains_any(&frame, &["Context", "Tool", "Strm"]));
}

/// The reference's ten made-up providers, with ids the typed id has no value for.
fn ten() -> Vec<ProviderConfig> {
    let ids = [
        ProviderId::Openai,
        ProviderId::Anthropic,
        ProviderId::Google,
        ProviderId::Local,
        ProviderId::Mistral,
    ];
    (0..10)
        .map(|index| {
            let id = ids[index % ids.len()];
            mock(id, &format!("Provider{}", index + 1))
        })
        .collect()
}

#[test]
fn tiny_provider_picker_with_many_providers_shows_continuous_selection_position() {
    let harness = Harness::new(ten(), Options::size(120, 11));
    let output = harness.frame();
    assert!(output.contains("Providers · 1/10"));
    assert!(!output.contains("Showing") && !output.contains("more"));
    assert!(output.contains("Provider1"));
    assert!(!output.contains("Provider10"));
}

#[test]
fn tiny_provider_picker_keeps_selection_visible_and_reports_its_position() {
    let providers = vec![
        mock(ProviderId::Openai, "OpenAI"),
        mock(ProviderId::Anthropic, "Anthropic"),
        mock(ProviderId::Google, "Google"),
        mock(ProviderId::Local, "Local"),
        mock(ProviderId::Mistral, "Mistral"),
    ];
    let frame = render_at_index(&providers, 3, 120, 11);
    assert!(frame.contains("Local"));
    assert_selected_provider_line(&frame, "Local");
    assert!(frame.contains("Providers · 4/5"));
    assert!(!frame.contains("Showing") && !frame.contains("more"));
}

#[test]
fn sliced_provider_order_is_contiguous_and_does_not_skip_anthropic() {
    let harness = Harness::new(
        ten(),
        Options {
            available_rows: Some(7),
            ..Options::size(120, 40)
        },
    );
    let frame = harness.frame();
    assert!(frame.contains("Provider1"));
    assert!(frame.contains("Provider2"));
    assert!(frame.find("Provider1").unwrap_or(usize::MAX) < frame.find("Provider2").unwrap_or(0));
}

#[test]
fn provider_picker_omits_extra_current_provider_metadata_outside_the_visible_slice() {
    let mut providers = ten();
    if let Some(last) = providers.last_mut() {
        last.is_active_route = true;
    }
    let harness = Harness::new(providers, Options::size(120, 13));
    assert!(!harness.frame().contains("Current:"));
}

#[test]
fn local_selection_errors_fit_the_existing_picker_rows_instead_of_wrapping_below_the_list() {
    let providers = vec![mock(ProviderId::Local, "Local")];
    let options = |message: Option<String>| Options {
        available_rows: Some(7),
        message,
        ..Options::size(42, 20)
    };
    let mut harness = Harness::new(providers.clone(), options(None));
    press(&mut harness, &["\r"]);
    let trimmed = |frame: String| frame.trim_end().split('\n').count();
    let baseline = trimmed(harness.frame());
    harness.message = Some(format!(
        "Connection unavailable. {}",
        "Endpoint details and retry instructions. ".repeat(20)
    ));
    let frame = harness.frame();
    assert!(frame.contains("Connection"));
    assert_eq!(trimmed(frame), baseline);
}

#[test]
fn m_opens_the_highlighted_providers_model_controls_independently_of_activation() {
    let mut harness = Harness::new(harness_registry(), Options::size(100, 22));
    press(&mut harness, &[DOWN, "m"]);
    assert_eq!(harness.take_events(), ["anthropic:select-model"]);
}

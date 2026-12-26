//! Replays `golden/ui/composer_model.json`, dumped by `parity/ui/composer_model.ts`: every
//! function of the composer's view model over a seeded corpus of labels, widths, heights, token
//! counts, model specs, run states, drafts and terminal sizes.

use serde::Deserialize;
use ubume_core::provider_runtime::context_metadata::ModelSpec;
use ubume_core::session::types::{ExternalCliStatus, UiState};
use ubume_testkit::{Report, load_golden};
use ubume_ui::chrome::composer::composer_model::{
    BottomComposerMeasureParams, ComposerGeometry, ComposerPersona, InterruptHint,
    MAX_VISIBLE_INPUT_ROWS, StatusLineParams, composer_geometry, fallback_model_spec,
    fit_footer_runtime_label, format_elapsed, get_command_suggestion_state, get_composer_persona,
    get_external_cli_label, get_placeholder, get_provider_ready_label, get_status_line,
    get_token_bar_display, get_visible_composer_status_line, measure_bottom_composer_rows,
};
use ubume_ui::layout::{Layout, LayoutMode};

/// A number as the script wrote it: JSON, or the JavaScript spelling of one JSON cannot hold.
#[derive(Deserialize, Debug, Clone, Copy)]
#[serde(untagged)]
enum Num {
    Plain(f64),
    Spelled(Special),
}

#[derive(Deserialize, Debug, Clone, Copy)]
enum Special {
    NaN,
    Infinity,
    #[serde(rename = "-Infinity")]
    NegativeInfinity,
    #[serde(rename = "-0")]
    NegativeZero,
}

impl Num {
    fn get(self) -> f64 {
        match self {
            Num::Plain(value) => value,
            Num::Spelled(Special::NaN) => f64::NAN,
            Num::Spelled(Special::Infinity) => f64::INFINITY,
            Num::Spelled(Special::NegativeInfinity) => f64::NEG_INFINITY,
            Num::Spelled(Special::NegativeZero) => -0.0,
        }
    }
}

/// Compares numbers as JavaScript prints them, so NaN equals NaN and -0 is told from 0.
fn same_number(got: Option<f64>, want: Option<Num>) -> bool {
    match (got, want) {
        (None, None) => true,
        (Some(got), Some(want)) => {
            let want = want.get();
            (got.is_nan() && want.is_nan())
                || (got == want && got.is_sign_negative() == want.is_sign_negative())
        }
        _ => false,
    }
}

#[derive(Deserialize)]
struct FitCase {
    label: String,
    width: Num,
    out: String,
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct GeometryJson {
    bordered: bool,
    show_auxiliary: bool,
    show_status: bool,
    footer: bool,
    max_input_rows: usize,
}

impl From<ComposerGeometry> for GeometryJson {
    fn from(geometry: ComposerGeometry) -> GeometryJson {
        GeometryJson {
            bordered: geometry.bordered,
            show_auxiliary: geometry.show_auxiliary,
            show_status: geometry.show_status,
            footer: geometry.footer,
            max_input_rows: geometry.max_input_rows,
        }
    }
}

#[derive(Deserialize)]
struct GeometryCase {
    rows: Num,
    aux: usize,
    status: usize,
    out: GeometryJson,
}

#[derive(Deserialize)]
struct ElapsedCase {
    seconds: Num,
    out: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenBarJson {
    used_text: String,
    limit_text: String,
    percentage: Option<Num>,
    is_estimated_limit: bool,
    has_known_limit: bool,
}

#[derive(Deserialize)]
struct TokenBarCase {
    used: Num,
    spec: ModelSpec,
    out: TokenBarJson,
}

#[derive(Deserialize)]
struct PersonaCase {
    state: UiState,
    out: String,
}

#[derive(Deserialize)]
struct PlaceholderCase {
    persona: String,
    out: String,
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct CommandStateJson {
    show_suggestions: bool,
    reserve_suggestion_row: bool,
    suggestions: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommandCase {
    value: String,
    allow_commands: bool,
    out: CommandStateJson,
}

#[derive(Deserialize)]
struct LabelCase {
    id: String,
    external: Option<String>,
    ready: Option<String>,
}

#[derive(Deserialize)]
struct StatusCase {
    state: usize,
    provider: Option<String>,
    seconds: Option<Num>,
    cli: Option<String>,
    out: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VisibleCase {
    ui_state: UiState,
    value: String,
    allow_commands: bool,
    active_provider_id: Option<String>,
    run_elapsed_seconds: Option<Num>,
    external_cli_status: Option<String>,
    interrupt_hint: Option<String>,
    out: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MeasureCase {
    cols: usize,
    rows: usize,
    mode: String,
    width: Option<usize>,
    ui_state: UiState,
    value: String,
    cursor: usize,
    queue_count: Option<usize>,
    permission_pending: Option<bool>,
    interrupt_hint: Option<String>,
    out: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    max_visible_input_rows: usize,
    fallback_model_spec: ModelSpec,
    states: Vec<UiState>,
    fit: Vec<FitCase>,
    geometry: Vec<GeometryCase>,
    elapsed: Vec<ElapsedCase>,
    token_bar: Vec<TokenBarCase>,
    personas: Vec<PersonaCase>,
    placeholders: Vec<PlaceholderCase>,
    commands: Vec<CommandCase>,
    labels: Vec<LabelCase>,
    status_lines: Vec<StatusCase>,
    visible: Vec<VisibleCase>,
    measures: Vec<MeasureCase>,
}

fn cli_status(id: Option<&str>) -> Option<ExternalCliStatus> {
    id.map(|id| ExternalCliStatus::from_id(id).unwrap_or_else(|| panic!("cli status {id}")))
}

fn hint(id: Option<&str>) -> Option<InterruptHint> {
    id.map(|id| InterruptHint::from_id(id).unwrap_or_else(|| panic!("interrupt hint {id}")))
}

fn layout_mode(id: &str) -> LayoutMode {
    match id {
        "compact" => LayoutMode::Compact,
        "regular" => LayoutMode::Regular,
        "expanded" => LayoutMode::Expanded,
        other => panic!("layout mode {other}"),
    }
}

#[test]
fn composer_model_matches_reference() {
    let golden: Golden = load_golden("ui", "composer_model.json");
    let mut report = Report::default();

    report.check(
        || "MAX_VISIBLE_INPUT_ROWS".into(),
        MAX_VISIBLE_INPUT_ROWS,
        golden.max_visible_input_rows,
    );
    report.check(
        || "FALLBACK_MODEL_SPEC".into(),
        fallback_model_spec(),
        golden.fallback_model_spec,
    );

    for case in &golden.fit {
        report.check(
            || format!("fitFooterRuntimeLabel({:?}, {:?})", case.label, case.width),
            fit_footer_runtime_label(&case.label, case.width.get()),
            case.out.clone(),
        );
    }
    for case in golden.geometry {
        let got = GeometryJson::from(composer_geometry(case.rows.get(), case.aux, case.status));
        report.check(
            || {
                format!(
                    "composerGeometry({:?}, {}, {})",
                    case.rows, case.aux, case.status
                )
            },
            got,
            case.out,
        );
    }
    for case in &golden.elapsed {
        report.check(
            || format!("formatElapsed({:?})", case.seconds),
            format_elapsed(case.seconds.get()),
            case.out.clone(),
        );
    }
    for case in &golden.token_bar {
        let got = get_token_bar_display(case.used.get(), &case.spec);
        let what = || format!("getTokenBarDisplay({:?}, {:?})", case.used, case.spec);
        report.check(what, got.used_text, case.out.used_text.clone());
        report.check(what, got.limit_text, case.out.limit_text.clone());
        report.check(what, same_number(got.percentage, case.out.percentage), true);
        report.check(what, got.is_estimated_limit, case.out.is_estimated_limit);
        report.check(what, got.has_known_limit, case.out.has_known_limit);
    }
    for case in &golden.personas {
        report.check(
            || format!("getComposerPersona({:?})", case.state),
            get_composer_persona(&case.state).id().to_string(),
            case.out.clone(),
        );
    }
    for case in &golden.placeholders {
        let persona = ComposerPersona::from_id(&case.persona).expect("persona");
        report.check(
            || format!("getPlaceholder({})", case.persona),
            get_placeholder(persona).to_string(),
            case.out.clone(),
        );
    }
    for case in golden.commands {
        let state = get_command_suggestion_state(&case.value, case.allow_commands);
        let got = CommandStateJson {
            show_suggestions: state.show_suggestions,
            reserve_suggestion_row: state.reserve_suggestion_row,
            suggestions: state
                .suggestions
                .iter()
                .map(|command| command.cmd.to_string())
                .collect(),
        };
        report.check(
            || {
                format!(
                    "getCommandSuggestionState({:?}, {})",
                    case.value, case.allow_commands
                )
            },
            got,
            case.out,
        );
    }
    for case in &golden.labels {
        report.check(
            || format!("getExternalCliLabel({:?})", case.id),
            get_external_cli_label(&case.id).map(str::to_string),
            case.external.clone(),
        );
        report.check(
            || format!("getProviderReadyLabel({:?})", case.id),
            get_provider_ready_label(&case.id).map(str::to_string),
            case.ready.clone(),
        );
    }
    for case in &golden.status_lines {
        let state = &golden.states[case.state];
        report.check(
            || {
                format!(
                    "getStatusLine({state:?}, {:?}, {:?}, {:?})",
                    case.provider, case.seconds, case.cli
                )
            },
            get_status_line(
                state,
                case.provider.as_deref(),
                case.seconds.map(Num::get),
                cli_status(case.cli.as_deref()),
            ),
            case.out.clone(),
        );
    }
    for case in &golden.visible {
        let got = get_visible_composer_status_line(&StatusLineParams {
            ui_state: &case.ui_state,
            interrupt_hint: hint(case.interrupt_hint.as_deref()),
            value: &case.value,
            allow_commands: case.allow_commands,
            active_provider_id: case.active_provider_id.as_deref(),
            run_elapsed_seconds: case.run_elapsed_seconds.map(Num::get),
            external_cli_status: cli_status(case.external_cli_status.as_deref()),
        });
        report.check(
            || {
                format!(
                    "getVisibleComposerStatusLine({:?}, {:?}, allow {}, {:?}, {:?}, {:?}, {:?})",
                    case.ui_state,
                    case.value,
                    case.allow_commands,
                    case.active_provider_id,
                    case.run_elapsed_seconds,
                    case.external_cli_status,
                    case.interrupt_hint
                )
            },
            got,
            case.out.clone(),
        );
    }
    for case in &golden.measures {
        let layout = Layout {
            cols: case.cols,
            rows: case.rows,
            mode: layout_mode(&case.mode),
        };
        let got = measure_bottom_composer_rows(&BottomComposerMeasureParams {
            permission_pending: case.permission_pending.unwrap_or(false),
            layout,
            width: case.width.unwrap_or(case.cols),
            ui_state: &case.ui_state,
            interrupt_hint: hint(case.interrupt_hint.as_deref()),
            value: &case.value,
            cursor: case.cursor,
            queue_count: case.queue_count.unwrap_or(0),
        });
        report.check(
            || {
                format!(
                    "measureBottomComposerRows({}x{} {}, width {:?}, {:?}, {:?} @ {}, queue {:?}, pending {:?}, hint {:?})",
                    case.cols,
                    case.rows,
                    case.mode,
                    case.width,
                    case.ui_state,
                    case.value,
                    case.cursor,
                    case.queue_count,
                    case.permission_pending,
                    case.interrupt_hint
                )
            },
            got,
            case.out,
        );
    }
    report.finish("composer_model");
}

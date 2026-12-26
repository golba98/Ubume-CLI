//! Replays `golden/ui/composer_memo.json`, dumped by `parity/ui/composer_memo.ts`: for each
//! prop change, the frame a fresh composer draws (which is what this port draws whenever
//! anything changed) and the frame the reference's memoized composer was left showing. The
//! reference's comparator ignores some props, so its frame can keep an old value on screen;
//! `STALE_IN_REFERENCE` lists exactly those cases and the test pins it.

mod panel_support;

use panel_support::{check_frame, theme};
use serde::Deserialize;
use serde_json::Value;
use ubume_core::provider_runtime::context_metadata::ModelSpec;
use ubume_core::session::types::{ExternalCliStatus, UiState};
use ubume_testkit::{Report, load_golden};
use ubume_ui::chrome::bottom_composer::view;
use ubume_ui::chrome::composer::composer_model::{BottomComposerProps, InterruptHint};
use ubume_ui::chrome::composer::use_composer_input::ComposerState;
use ubume_ui::chrome::status_indicators::StatusAnimationFlags;
use ubume_ui::layout::{content_width, create_layout_snapshot};

/// The prop changes the reference's `areBottomComposerPropsEqual` does not notice, so the
/// memoized composer keeps drawing the old value: the message of an error that replaces an
/// error, and whether the context window is an estimate (the `~` of the context meter).
/// Both are drawn from the new value here.
const STALE_IN_REFERENCE: &[&str] = &["uiState message (error)", "modelSpec isEstimated"];

#[derive(Deserialize)]
struct Case {
    name: String,
    cols: usize,
    rows: usize,
    after: Value,
    memo: String,
    fresh: String,
}

#[derive(Deserialize)]
struct Golden {
    stale: Vec<String>,
    cases: Vec<Case>,
}

fn props(case: &Case) -> BottomComposerProps {
    let layout =
        create_layout_snapshot(Some(case.cols as u16), Some(case.rows as u16), None).layout();
    let after = case.after.as_object().expect("props object");
    let ui_state: UiState = serde_json::from_value(after["uiState"].clone()).expect("ui state");
    let mut props = BottomComposerProps::new(layout, ui_state);
    props.width = content_width(Some(case.cols as u16));
    props.status_flags = StatusAnimationFlags {
        static_status: true,
        no_color: false,
    };
    for (name, value) in after {
        match name.as_str() {
            "uiState" => {}
            "value" => props.value = value.as_str().expect("text").to_string(),
            "cursor" => props.cursor = value.as_u64().expect("count") as usize,
            "themeName" => props.theme_name = value.as_str().expect("text").to_string(),
            "mode" => props.mode = value.as_str().expect("text").to_string(),
            "model" => props.model = value.as_str().expect("text").to_string(),
            "footerModelDisplay" => {
                props.footer_model_display = Some(value.as_str().expect("text").to_string());
            }
            "reasoningLevel" => {
                props.reasoning_level = value.as_str().expect("text").to_string();
            }
            "showContext" => props.show_context = value.as_bool().expect("flag"),
            "contextDisplay" => {
                props.context_display = Some(value.as_str().expect("text").to_string());
            }
            "planMode" => props.plan_mode = value.as_bool().expect("flag"),
            "showBusyLoader" => props.show_busy_loader = value.as_bool().expect("flag"),
            "interruptHint" => {
                props.interrupt_hint =
                    Some(InterruptHint::from_id(value.as_str().expect("text")).expect("hint"));
            }
            "tokensUsed" => props.tokens_used = value.as_f64().expect("number"),
            "modelSpec" => {
                props.model_spec =
                    serde_json::from_value::<ModelSpec>(value.clone()).expect("spec");
            }
            "width" => props.width = value.as_u64().expect("count") as usize,
            "queueCount" => props.queue_count = value.as_u64().expect("count") as usize,
            "queuePaused" => props.queue_paused = value.as_bool().expect("flag"),
            "history" => {
                props.history = serde_json::from_value(value.clone()).expect("history");
            }
            "activeProviderId" => {
                props.active_provider_id = value.as_str().expect("text").to_string();
            }
            "externalCliStatus" => {
                props.external_cli_status = Some(
                    ExternalCliStatus::from_id(value.as_str().expect("text")).expect("status"),
                );
            }
            "permissionPending" => props.permission_pending = value.as_bool().expect("flag"),
            "inputEnabled" => props.input_enabled = value.as_bool().expect("flag"),
            "workspaceRoot" => {
                props.workspace_root = Some(value.as_str().expect("text").to_string());
            }
            other => panic!("unknown prop {other}"),
        }
    }
    props.focused = props.input_enabled;
    props
}

#[test]
fn composer_draws_the_new_props_where_the_reference_memo_keeps_old_ones() {
    let golden: Golden = load_golden("ui", "composer_memo.json");
    let mut report = Report::default();
    for case in &golden.cases {
        let props = props(case);
        let mut state = ComposerState::new(&props);
        state.commit(&props, 0.0);
        let element = view(&props, &state, theme("dark"), 0.0);
        check_frame(
            &mut report,
            || format!("{} fresh frame", case.name),
            &element,
            case.cols,
            &case.fresh,
        );
        report.check(
            || format!("{} stale in the reference", case.name),
            case.memo != case.fresh,
            STALE_IN_REFERENCE.contains(&case.name.as_str()),
        );
    }
    report.check(
        || "the reference's stale list".to_string(),
        golden.stale,
        STALE_IN_REFERENCE
            .iter()
            .map(|name| name.to_string())
            .collect::<Vec<_>>(),
    );
    report.finish("composer_memo");
}

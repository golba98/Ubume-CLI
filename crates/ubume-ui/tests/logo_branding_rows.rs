//! Replays the compact startup branding goldens dumped from the reference by
//! `parity/ui/logo_branding_rows.ts`.

use serde_json::Value;
use ubume_core::config::settings::{StartupHeaderMiddleLine, StartupLogoStyle};
use ubume_json::Tri;
use ubume_testkit::{Report, load_golden};
use ubume_ui::layout::LayoutMode;
use ubume_ui::render::responsive_header::ResponsiveHeader;
use ubume_ui::render::startup_animation::{STARTUP_LOGO_FRAMES, final_startup_logo_frame};
use ubume_ui::render::startup_logo_layout::StartupLogoSize;
use ubume_ui::rows::Row;
use ubume_ui::timeline::measure::startup_branding_rows::{
    IntroDetails, IntroRenderTimelineItem, STARTUP_METADATA_OFFSET, build_compact_startup_rows,
    build_minimal_startup_rows, build_simple_startup_rows,
};

fn tri_text(intro: &Value, key: &str) -> Tri<String> {
    match intro.get(key) {
        None => Tri::Absent,
        Some(Value::Null) => Tri::Null,
        Some(value) => Tri::Value(value.as_str().unwrap_or("").to_string()),
    }
}

fn item(value: &Value) -> IntroRenderTimelineItem {
    let intro = &value["intro"];
    let text = |key: &str| intro[key].as_str().unwrap_or("").to_string();
    IntroRenderTimelineItem {
        key: value["key"].as_str().unwrap_or("").to_string(),
        padded: value["padded"].as_bool().unwrap_or(false),
        intro: IntroDetails {
            version: text("version"),
            layout_mode: match intro["layoutMode"].as_str() {
                Some("compact") => LayoutMode::Compact,
                Some("regular") => LayoutMode::Regular,
                _ => LayoutMode::Expanded,
            },
            startup_header_mode: None,
            auth_label: text("authLabel"),
            workspace_label: text("workspaceLabel"),
            provider_label: tri_text(intro, "providerLabel"),
            model_label: tri_text(intro, "modelLabel"),
            middle_line: intro["middleLine"]
                .as_str()
                .and_then(StartupHeaderMiddleLine::from_id),
            startup_model_label: tri_text(intro, "startupModelLabel"),
            usage_label: tri_text(intro, "usageLabel"),
            workspace_path: tri_text(intro, "workspacePath"),
            logo_style: intro["logoStyle"]
                .as_str()
                .and_then(StartupLogoStyle::from_id),
            logo_size: match intro.get("logoSize") {
                None => Tri::Absent,
                Some(Value::Null) => Tri::Null,
                Some(size) => Tri::Value(
                    serde_json::from_value::<StartupLogoSize>(size.clone()).expect("size"),
                ),
            },
            header_layout: intro.get("headerLayout").map(|layout| {
                serde_json::from_value::<ResponsiveHeader>(layout.clone()).expect("layout")
            }),
        },
    }
}

fn rows(value: &Value) -> Option<Vec<Row>> {
    serde_json::from_value(value.clone()).expect("rows")
}

#[test]
fn compact_startup_rows_match_the_reference() {
    let golden: Value = load_golden("ui", "logo_branding_rows.json");
    let mut report = Report::default();
    report.check(
        || "offset".into(),
        STARTUP_METADATA_OFFSET as u64,
        golden["offset"].as_u64().unwrap_or(0),
    );
    for case in golden["cases"].as_array().expect("cases") {
        let item = item(&case["item"]);
        let width = case["width"].as_u64().unwrap_or(0) as usize;
        let frame = case["frame"]
            .as_u64()
            .map_or(final_startup_logo_frame(), |index| {
                &STARTUP_LOGO_FRAMES[index as usize]
            });
        report.check(
            || format!("{} at {width}: {}", item.key, case["item"]),
            build_compact_startup_rows(&item, width, frame),
            rows(&case["rows"]),
        );
    }
    for case in golden["wrappers"].as_array().expect("wrappers") {
        let item = item(&case["item"]);
        let width = case["width"].as_u64().unwrap_or(0) as usize;
        report.check(
            || format!("{} minimal", item.key),
            Some(build_minimal_startup_rows(&item, width)),
            rows(&case["minimal"]),
        );
        report.check(
            || format!("{} simple", item.key),
            Some(build_simple_startup_rows(&item, width)),
            rows(&case["simple"]),
        );
    }
    report.finish("compact startup rows");
}

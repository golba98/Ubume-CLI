//! Replays the graphical header rows dumped from the reference's `StartupGraphicRow` through
//! Ink's `renderToString` by `parity/ui/logo_graphic_row.ts`.

use serde_json::Value;
use ubume_layout::render_to_string;
use ubume_testkit::{Report, load_golden};
use ubume_ui::render::startup_graphic_row::{image_color, startup_graphic_row};
use ubume_ui::render::startup_logo_layout::StartupLogoSize;
use ubume_ui::rows::Row;
use ubume_ui::theme::Theme;

#[test]
fn graphic_rows_render_as_ink_renders_them() {
    let golden: Value = load_golden("ui", "logo_graphic_row.json");
    let mut report = Report::default();
    for case in golden["cases"].as_array().expect("cases") {
        let row: Row = serde_json::from_value(case["row"].clone()).expect("row");
        let size: StartupLogoSize = serde_json::from_value(case["size"].clone()).expect("size");
        let theme = Theme::built_in(case["theme"].as_str().unwrap_or("")).expect("theme");
        let image_id = case["imageId"].as_u64().unwrap_or(0) as u32;
        let index = case["index"].as_u64().unwrap_or(0) as u32;
        let padding = case["padding"].as_u64().unwrap_or(0) as usize;
        let columns = case["columns"].as_u64().unwrap_or(0) as usize;
        let element =
            startup_graphic_row(&row, image_id, index, padding, size, theme).expect("graphic row");
        report.check(
            || format!("{} id {image_id} at {columns} columns", row.key),
            render_to_string(&element, columns),
            case["output"].as_str().unwrap_or("").to_string(),
        );
    }
    report.finish("logo_graphic_row");
}

#[test]
fn the_image_color_names_the_image_id() {
    assert_eq!(image_color(1), "#000001");
    assert_eq!(image_color(0xabcdef), "#abcdef");
    assert_eq!(image_color(0xffffff), "#ffffff");
}

#[test]
fn rows_outside_the_placeholder_table_are_refused() {
    let row = Row {
        key: "intro-compact-0".into(),
        spans: Vec::new(),
        frame: None,
    };
    let theme = Theme::dark();
    let size = StartupLogoSize {
        columns: 12,
        rows: 3,
        gap: 2,
    };
    assert!(startup_graphic_row(&row, 7, 0, 1, size, theme).is_ok());
    assert!(startup_graphic_row(&row, 7, 10_000, 1, size, theme).is_err());
}

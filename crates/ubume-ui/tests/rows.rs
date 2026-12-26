//! Replays the span and row goldens dumped from the reference by `parity/ui/rows.ts`.

use serde::Deserialize;
use ubume_json::Object;
use ubume_term::ColorDepth;
use ubume_term::color::encode_line;
use ubume_testkit::{Report, load_golden};
use ubume_ui::paint::measured_line;
use ubume_ui::rows::{
    BuiltItem, Row, RowFrame, Snapshot, Span, append_span, build_indented_rows,
    build_prefixed_content_rows, create_blank_row, create_row, fit_spans_to_width,
    pad_spans_to_width, rows_to_snapshot, spans_width, wrap_item_rows, wrap_rows,
    wrap_styled_spans,
};
use ubume_ui::theme::Theme;

#[derive(Deserialize)]
struct WrapCase {
    spans: Vec<Span>,
    width: usize,
    rows: Vec<Vec<Span>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PadCase {
    spans: Vec<Span>,
    width: usize,
    spans_width: usize,
    padded: Vec<Span>,
    fitted: Vec<Span>,
}

#[derive(Deserialize)]
struct AppendCase {
    spans: Vec<Span>,
    merged: Vec<Span>,
}

#[derive(Deserialize)]
struct CreatedCase {
    key: String,
    spans: Vec<Span>,
    width: usize,
    frame: Option<RowFrame>,
    row: Row,
    blank: Row,
}

#[derive(Deserialize)]
struct PrefixedCase {
    key: String,
    marker: Vec<Span>,
    continuation: Vec<Span>,
    content: Vec<Span>,
    width: usize,
    indent: usize,
    prefixed: Vec<Row>,
    indented: Vec<Row>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OuterCase {
    source: Vec<Row>,
    total_width: usize,
    padded: bool,
    key_prefix: String,
    margin: bool,
    wrapped: Vec<Row>,
    item_rows: Vec<Row>,
    snapshot: Snapshot,
}

#[derive(Deserialize)]
struct PaintCase {
    theme: String,
    custom: Option<Object>,
    row: Row,
    ansi: Vec<String>,
}

#[derive(Deserialize)]
struct Golden {
    wrap: Vec<WrapCase>,
    pad: Vec<PadCase>,
    append: Vec<AppendCase>,
    created: Vec<CreatedCase>,
    prefixed: Vec<PrefixedCase>,
    outer: Vec<OuterCase>,
    paint: Vec<PaintCase>,
}

#[test]
fn spans_and_rows_match_the_reference() {
    let golden: Golden = load_golden("ui", "rows.json");
    let mut report = Report::default();

    for case in &golden.wrap {
        report.check(
            || format!("wrap at {} of {:?}", case.width, case.spans),
            &wrap_styled_spans(&case.spans, case.width),
            &case.rows,
        );
    }
    for case in &golden.pad {
        let what = |name: &str| format!("{name} to {} of {:?}", case.width, case.spans);
        report.check(|| what("width"), spans_width(&case.spans), case.spans_width);
        report.check(
            || what("pad"),
            &pad_spans_to_width(&case.spans, case.width),
            &case.padded,
        );
        report.check(
            || what("fit"),
            &fit_spans_to_width(&case.spans, case.width),
            &case.fitted,
        );
    }
    for case in &golden.append {
        let mut merged = Vec::new();
        for span in &case.spans {
            append_span(&mut merged, span.clone());
        }
        report.check(|| format!("append {:?}", case.spans), &merged, &case.merged);
    }
    for case in &golden.created {
        report.check(
            || format!("row {} at {}", case.key, case.width),
            &create_row(
                case.key.clone(),
                &case.spans,
                case.width,
                case.frame.clone(),
            ),
            &case.row,
        );
        report.check(
            || format!("blank row at {}", case.width),
            &create_blank_row(case.blank.key.clone(), case.width),
            &case.blank,
        );
    }
    for case in &golden.prefixed {
        report.check(
            || {
                format!(
                    "prefixed {} at {}: marker {:?}, content {:?}",
                    case.key, case.width, case.marker, case.content
                )
            },
            &build_prefixed_content_rows(
                &case.key,
                &case.marker,
                &case.continuation,
                &case.content,
                case.width,
            ),
            &case.prefixed,
        );
        let wrapped =
            wrap_styled_spans(&case.content, case.width.saturating_sub(case.indent).max(1));
        report.check(
            || format!("indented {} at {} by {}", case.key, case.width, case.indent),
            &build_indented_rows(&case.key, &wrapped, case.width, case.indent),
            &case.indented,
        );
    }
    for case in &golden.outer {
        let what = |name: &str| {
            format!(
                "{name} {} at {}, padded {}",
                case.key_prefix, case.total_width, case.padded
            )
        };
        let wrapped = wrap_rows(
            &case.source,
            case.total_width,
            case.padded,
            &case.key_prefix,
            case.margin,
        );
        report.check(|| what("wrap rows"), &wrapped, &case.wrapped);
        let item_rows = wrap_item_rows(
            &case.source,
            case.total_width,
            case.padded,
            &case.key_prefix,
        );
        report.check(|| what("wrap item rows"), &item_rows, &case.item_rows);
        let snapshot = rows_to_snapshot(vec![
            BuiltItem {
                key: case.key_prefix.clone(),
                row_count: wrapped.len(),
                rows: wrapped,
            },
            BuiltItem {
                key: format!("{}-b", case.key_prefix),
                row_count: item_rows.len(),
                rows: item_rows,
            },
        ]);
        report.check(|| what("snapshot"), &snapshot, &case.snapshot);
    }

    report.finish("spans and rows");
}

#[test]
fn finished_rows_are_painted_as_the_reference_serializes_them() {
    let golden: Golden = load_golden("ui", "rows.json");
    let mut report = Report::default();
    let depths = [
        ColorDepth::TrueColor,
        ColorDepth::Ansi256,
        ColorDepth::Ansi16,
        ColorDepth::None,
    ];
    for case in &golden.paint {
        let theme = Theme::resolve(&case.theme, case.custom.as_ref());
        let line = measured_line(&case.row, &theme);
        for (depth, want) in depths.into_iter().zip(&case.ansi) {
            let mut written = String::new();
            encode_line(&line, depth, &mut written);
            report.check(
                || format!("{} at {depth:?}: {:?}", case.theme, case.row),
                &written,
                want,
            );
            // Reducing the line first and writing colors as given is the same thing.
            let mut reduced = String::new();
            encode_line(&line.at_depth(depth), ColorDepth::TrueColor, &mut reduced);
            report.check(
                || format!("{} reduced to {depth:?}: {:?}", case.theme, case.row),
                &reduced,
                want,
            );
        }
    }
    report.finish("row painting");
}

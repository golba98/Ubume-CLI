//! Replays element trees rendered by Ink: the layout of every node, the screen Ink's output
//! draws (cell by cell), the exact escape string, and the struck-through text of each row.
//! Trees with a `<Static>` also check the static rows apart from the live rows.

use serde::Deserialize;
use serde_json::Value;
use ubume_layout::{
    AlignContent, AlignItems, AlignSelf, BorderStyle, BoxChars, BoxNode, Dimension, Display,
    Element, FlexDirection, FlexWrap, JustifyContent, LayoutBox, Overflow, StaticNode, TextNode,
    TextWrap, layout, live_layout, render, render_frame, render_to_string,
};
use ubume_term::color::sgr_color;
use ubume_term::{ColorDepth, Line};
use ubume_testkit::{Grid, Report, load_golden};

#[derive(Deserialize)]
struct Golden {
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    columns: usize,
    tree: Value,
    layout: Vec<[Option<f64>; 4]>,
    /// `None` when Yoga's sizes are too large to draw (layout is checked alone).
    output: Option<String>,
    struck: Option<Vec<String>>,
    /// The static output, for trees with a `<Static>`.
    #[serde(rename = "static")]
    static_output: Option<String>,
    /// The height of the `<Static>` node when its output was kept.
    #[serde(rename = "staticRows")]
    static_rows: Option<f64>,
    /// The height of the root once the `<Static>` items are gone, for trees with one.
    #[serde(rename = "liveRows")]
    live_rows: Option<f64>,
    /// `renderToString`'s string, for trees with a `<Static>`.
    rendered: Option<String>,
    /// The layout once the `<Static>` items are gone, for trees with one.
    #[serde(rename = "liveLayout")]
    live_layout: Option<Vec<[Option<f64>; 4]>>,
}

fn string(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn number(value: &Value) -> f64 {
    value.as_f64().unwrap_or(f64::NAN)
}

fn dimension(value: &Value) -> Dimension {
    match value {
        Value::String(text) => Dimension::parse(text),
        other => Dimension::points(number(other)),
    }
}

fn border_style(value: &Value) -> BorderStyle {
    match value.as_str() {
        Some("single") => BorderStyle::Single,
        Some("double") => BorderStyle::Double,
        Some("round") => BorderStyle::Round,
        Some("bold") => BorderStyle::Bold,
        Some("singleDouble") => BorderStyle::SingleDouble,
        Some("doubleSingle") => BorderStyle::DoubleSingle,
        Some("classic") => BorderStyle::Classic,
        Some("arrow") => BorderStyle::Arrow,
        Some(other) => panic!("unknown border style {other}"),
        None => {
            let char = |key: &str| string(&value[key]);
            BorderStyle::Custom(BoxChars {
                top_left: char("topLeft"),
                top: char("top"),
                top_right: char("topRight"),
                right: char("right"),
                bottom_right: char("bottomRight"),
                bottom: char("bottom"),
                bottom_left: char("bottomLeft"),
                left: char("left"),
            })
        }
    }
}

fn build_box(props: &serde_json::Map<String, Value>, children: &[Value]) -> BoxNode {
    let mut node = BoxNode::new();
    for (key, value) in props {
        let n = || number(value);
        let s = || string(value);
        let b = || value.as_bool().unwrap_or(false);
        node = match key.as_str() {
            "flexDirection" => node.flex_direction(match value.as_str() {
                Some("row") => FlexDirection::Row,
                Some("row-reverse") => FlexDirection::RowReverse,
                Some("column") => FlexDirection::Column,
                _ => FlexDirection::ColumnReverse,
            }),
            "flexWrap" => node.flex_wrap(match value.as_str() {
                Some("nowrap") => FlexWrap::NoWrap,
                Some("wrap") => FlexWrap::Wrap,
                _ => FlexWrap::WrapReverse,
            }),
            "flexGrow" => node.flex_grow(n()),
            "flexShrink" => node.flex_shrink(n()),
            "flexBasis" => node.flex_basis(dimension(value)),
            "width" => node.width(dimension(value)),
            "height" => node.height(dimension(value)),
            "minWidth" => node.min_width(dimension(value)),
            "minHeight" => node.min_height(dimension(value)),
            "maxWidth" => node.max_width(dimension(value)),
            "maxHeight" => node.max_height(dimension(value)),
            "padding" => node.padding(n()),
            "paddingX" => node.padding_x(n()),
            "paddingY" => node.padding_y(n()),
            "paddingTop" => node.padding_top(n()),
            "paddingBottom" => node.padding_bottom(n()),
            "paddingLeft" => node.padding_left(n()),
            "paddingRight" => node.padding_right(n()),
            "margin" => node.margin(n()),
            "marginX" => node.margin_x(n()),
            "marginY" => node.margin_y(n()),
            "marginTop" => node.margin_top(n()),
            "marginBottom" => node.margin_bottom(n()),
            "marginLeft" => node.margin_left(n()),
            "marginRight" => node.margin_right(n()),
            "gap" => node.gap(n()),
            "columnGap" => node.column_gap(n()),
            "rowGap" => node.row_gap(n()),
            "justifyContent" => node.justify_content(match value.as_str() {
                Some("flex-start") => JustifyContent::FlexStart,
                Some("center") => JustifyContent::Center,
                Some("flex-end") => JustifyContent::FlexEnd,
                Some("space-between") => JustifyContent::SpaceBetween,
                Some("space-around") => JustifyContent::SpaceAround,
                _ => JustifyContent::SpaceEvenly,
            }),
            "alignItems" => node.align_items(match value.as_str() {
                Some("stretch") => AlignItems::Stretch,
                Some("flex-start") => AlignItems::FlexStart,
                Some("center") => AlignItems::Center,
                Some("flex-end") => AlignItems::FlexEnd,
                _ => AlignItems::Baseline,
            }),
            "alignSelf" => node.align_self(match value.as_str() {
                Some("auto") => AlignSelf::Auto,
                Some("flex-start") => AlignSelf::FlexStart,
                Some("center") => AlignSelf::Center,
                Some("flex-end") => AlignSelf::FlexEnd,
                Some("stretch") => AlignSelf::Stretch,
                _ => AlignSelf::Baseline,
            }),
            "alignContent" => node.align_content(match value.as_str() {
                Some("flex-start") => AlignContent::FlexStart,
                Some("center") => AlignContent::Center,
                Some("flex-end") => AlignContent::FlexEnd,
                Some("space-between") => AlignContent::SpaceBetween,
                Some("space-around") => AlignContent::SpaceAround,
                Some("space-evenly") => AlignContent::SpaceEvenly,
                _ => AlignContent::Stretch,
            }),
            "display" => node.display(if s() == "flex" {
                Display::Flex
            } else {
                Display::None
            }),
            "overflow" | "overflowX" | "overflowY" => {
                let overflow = if s() == "hidden" {
                    Overflow::Hidden
                } else {
                    Overflow::Visible
                };
                match key.as_str() {
                    "overflow" => node.overflow(overflow),
                    "overflowX" => node.overflow_x(overflow),
                    _ => node.overflow_y(overflow),
                }
            }
            "borderStyle" => node.border_style(border_style(value)),
            "borderTop" => node.border_top(b()),
            "borderBottom" => node.border_bottom(b()),
            "borderLeft" => node.border_left(b()),
            "borderRight" => node.border_right(b()),
            "borderColor" => node.border_color(s()),
            "borderTopColor" => node.border_top_color(s()),
            "borderBottomColor" => node.border_bottom_color(s()),
            "borderLeftColor" => node.border_left_color(s()),
            "borderRightColor" => node.border_right_color(s()),
            "borderBackgroundColor" => node.border_background_color(s()),
            "borderTopBackgroundColor" => node.border_top_background_color(s()),
            "borderBottomBackgroundColor" => node.border_bottom_background_color(s()),
            "borderLeftBackgroundColor" => node.border_left_background_color(s()),
            "borderRightBackgroundColor" => node.border_right_background_color(s()),
            "borderDimColor" => node.border_dim_color(b()),
            "borderTopDimColor" => node.border_top_dim_color(b()),
            "borderBottomDimColor" => node.border_bottom_dim_color(b()),
            "borderLeftDimColor" => node.border_left_dim_color(b()),
            "borderRightDimColor" => node.border_right_dim_color(b()),
            "backgroundColor" => node.background_color(s()),
            other => panic!("unknown box prop {other}"),
        };
    }
    node.children(children.iter().map(build))
}

fn build_text(props: &serde_json::Map<String, Value>, children: &[Value]) -> TextNode {
    let mut node = TextNode::empty();
    for (key, value) in props {
        let s = || string(value);
        let b = || value.as_bool().unwrap_or(false);
        node = match key.as_str() {
            "color" => node.color(s()),
            "backgroundColor" => node.background_color(s()),
            "dimColor" => node.dim_color(b()),
            "bold" => node.bold(b()),
            "italic" => node.italic(b()),
            "underline" => node.underline(b()),
            "strikethrough" => node.strikethrough(b()),
            "inverse" => node.inverse(b()),
            "wrap" => node.wrap(match value.as_str() {
                Some("wrap") => TextWrap::Wrap,
                Some("hard") => TextWrap::Hard,
                Some("truncate") => TextWrap::Truncate,
                Some("truncate-end") => TextWrap::TruncateEnd,
                Some("truncate-middle") => TextWrap::TruncateMiddle,
                _ => TextWrap::TruncateStart,
            }),
            other => panic!("unknown text prop {other}"),
        };
    }
    for child in children {
        node = match child {
            Value::String(text) => node.text(text.clone()),
            nested => match build(nested) {
                Element::Text(text) => node.span(text),
                Element::Box(_) | Element::Static(_) => panic!("a box inside a text"),
            },
        };
    }
    node
}

fn build(value: &Value) -> Element {
    let empty = serde_json::Map::new();
    let props = value["p"].as_object().unwrap_or(&empty);
    let children = value["c"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    match value["t"].as_str() {
        Some("box") => build_box(props, children).into(),
        Some("static") => StaticNode::new()
            .children(children.iter().map(build))
            .into(),
        _ => build_text(props, children).into(),
    }
}

fn flatten(node: &LayoutBox, out: &mut Vec<[Option<f64>; 4]>) {
    // JSON has no NaN: the reference writes an undefined size as null.
    let value = |v: f32| (!v.is_nan()).then_some(f64::from(v));
    out.push([
        value(node.left),
        value(node.top),
        value(node.width),
        value(node.height),
    ]);
    for child in &node.children {
        flatten(child, out);
    }
}

/// Which intensity code a run with both bold and dim writes last.
#[derive(Clone, Copy)]
enum Intensity {
    DimLast,
    BoldLast,
}

/// The lines as SGR-styled text. The emulator behind `Grid` keeps one intensity per cell, so
/// a cell both bold and dim shows whichever code came last; the caller tries both orders.
fn encode(lines: &[Line], intensity: Intensity) -> String {
    let mut out = String::new();
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        for run in &line.runs {
            let style = run.style;
            let mut codes: Vec<String> = Vec::new();
            codes.extend(
                style
                    .fg
                    .and_then(|c| sgr_color(c, false, ColorDepth::TrueColor)),
            );
            codes.extend(
                style
                    .bg
                    .and_then(|c| sgr_color(c, true, ColorDepth::TrueColor)),
            );
            let (first, second) = match intensity {
                Intensity::DimLast => ((style.bold, "1"), (style.dim, "2")),
                Intensity::BoldLast => ((style.dim, "2"), (style.bold, "1")),
            };
            for (on, code) in [
                first,
                second,
                (style.italic, "3"),
                (style.underline, "4"),
                (style.inverse, "7"),
            ] {
                if on {
                    codes.push(code.to_string());
                }
            }
            if codes.is_empty() {
                out.push_str(&run.text);
            } else {
                out.push_str(&format!("\u{1B}[{}m{}\u{1B}[0m", codes.join(";"), run.text));
            }
        }
    }
    out
}

/// The cells of the rendered lines that look different from Ink's screen. A cell matches
/// when it looks the same with either intensity order.
fn cell_differences(got: &[Line], want: &str) -> Vec<String> {
    let want_rows: Vec<&str> = want.split('\n').collect();
    let widest = want_rows
        .iter()
        .map(|row| ubume_text::string_width(row))
        .chain(got.iter().map(Line::width))
        .max()
        .unwrap_or(0);
    let columns = u16::try_from(widest + 2).unwrap_or(u16::MAX);
    let rows = u16::try_from(want_rows.len().max(got.len()) + 1).unwrap_or(u16::MAX);
    let want = Grid::from_ansi(want, columns, rows);
    let dim_last = Grid::from_ansi(&encode(got, Intensity::DimLast), columns, rows);
    let bold_last = Grid::from_ansi(&encode(got, Intensity::BoldLast), columns, rows);
    let mut found = Vec::new();
    for (row, want_row) in want.rows.iter().enumerate() {
        for (column, expected) in want_row.iter().enumerate() {
            let first = &dim_last.rows[row][column];
            let second = &bold_last.rows[row][column];
            if !first.looks_like(expected) && !second.looks_like(expected) && found.len() < 6 {
                found.push(format!(
                    "row {row}, column {column}: got {first:?} want {expected:?}"
                ));
            }
        }
    }
    found
}

fn struck_text(lines: &[Line]) -> Vec<String> {
    if lines.is_empty() {
        return vec![String::new()];
    }
    lines
        .iter()
        .map(|line| {
            line.runs
                .iter()
                .filter(|run| run.style.strikethrough)
                .map(|run| run.text.as_str())
                .collect()
        })
        .collect()
}

fn replay(file: &str) {
    let golden: Golden = load_golden("layout", file);
    let mut report = Report::default();
    for case in &golden.cases {
        let element = build(&case.tree);
        let what =
            |aspect: &str| format!("{file}: {} ({} columns): {aspect}", case.name, case.columns);

        let mut boxes = Vec::new();
        flatten(&layout(&element, case.columns), &mut boxes);
        report.check(|| what("layout"), boxes, case.layout.clone());
        if let Some(want) = &case.live_layout {
            let mut boxes = Vec::new();
            flatten(&live_layout(&element, case.columns), &mut boxes);
            report.check(|| what("live layout"), boxes, want.clone());
        }

        let (Some(output), Some(struck)) = (&case.output, &case.struck) else {
            continue;
        };
        let lines = render(&element, case.columns);
        // One row per cell of the root's height: Ink's string cannot tell one empty row
        // from none, so the count comes from the layout.
        // Ink's output buffer has a row for each `y < height`, so a fractional height (left
        // by a cached second layout) counts its last part as a row.
        let height = case.live_rows.or(case.layout[0][3]).unwrap_or(0.0).ceil() as usize;
        let want = case.rendered.as_ref().unwrap_or(output);
        let static_rows = match &case.static_output {
            Some(text) if !text.is_empty() => case.static_rows.unwrap_or(0.0).ceil() as usize,
            _ => 0,
        };
        // `renderToString` drops a live output that prints as an empty string.
        let live_rows = if static_rows > 0 && output.is_empty() {
            0
        } else {
            height
        };
        report.check(|| what("row count"), lines.len(), static_rows + live_rows);
        report.check(|| what("cells"), cell_differences(&lines, want), Vec::new());
        report.check(|| what("struck text"), struck_text(&lines), struck.clone());
        report.check(
            || what("escape string"),
            render_to_string(&element, case.columns),
            want.clone(),
        );
        if let Some(static_output) = &case.static_output {
            let frame = render_frame(&element, case.columns);
            report.check(
                || what("static row count"),
                frame.static_lines.len(),
                static_rows,
            );
            report.check(|| what("live row count"), frame.lines.len(), height);
            report.check(
                || what("static cells"),
                cell_differences(&frame.static_lines, static_output),
                Vec::new(),
            );
            report.check(
                || what("live cells"),
                cell_differences(&frame.lines, output),
                Vec::new(),
            );
        }
    }
    report.finish(file);
}

#[test]
fn quirks_match_ink() {
    replay("quirks.json");
}

#[test]
fn random_trees_0_match_ink() {
    replay("trees-0.json");
}

#[test]
fn random_trees_1_match_ink() {
    replay("trees-1.json");
}

#[test]
fn random_trees_2_match_ink() {
    replay("trees-2.json");
}

#[test]
fn random_trees_3_match_ink() {
    replay("trees-3.json");
}

#[test]
fn random_trees_4_match_ink() {
    replay("trees-4.json");
}

#[test]
fn static_quirks_match_ink() {
    replay("static-quirks.json");
}

#[test]
fn random_static_trees_0_match_ink() {
    replay("static-0.json");
}

#[test]
fn random_static_trees_1_match_ink() {
    replay("static-1.json");
}

#[test]
fn random_static_trees_2_match_ink() {
    replay("static-2.json");
}

#[test]
fn random_static_trees_3_match_ink() {
    replay("static-3.json");
}

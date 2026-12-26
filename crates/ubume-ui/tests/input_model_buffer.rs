//! Replays the composer editing-model goldens dumped from the reference by
//! `parity/ui/input_model_buffer.ts`, one helper of `inputBuffer.ts` at a time.

use serde::Deserialize;
use ubume_testkit::{Report, load_golden};
use ubume_text::{BreakType, WrappedRow};
use ubume_ui::input::input_buffer::{
    COMPOSER_ROW_CHROME, Draft, InputUndo, InputViewportParams, clamp_scroll_to_cursor,
    create_input_row_window, create_input_viewport, delete_input_backward, delete_input_forward,
    get_composer_row_layout, insert_input_text, is_word_character, js_to_lower_case, line_boundary,
    locate_cursor, move_cursor_left, move_cursor_right, normalize_cursor_offset,
    normalize_input_text, search_history, strip_mouse_escapes, vertical_cursor, word_boundary,
    wrap_input_rows,
};

#[derive(Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Row {
    text: String,
    start: usize,
    end: usize,
    break_type: String,
}

fn row(row: &WrappedRow) -> Row {
    Row {
        text: row.text.clone(),
        start: row.start,
        end: row.end,
        break_type: match row.break_type {
            BreakType::Soft => "soft",
            BreakType::Hard => "hard",
            BreakType::End => "end",
        }
        .to_string(),
    }
}

fn rows(list: &[WrappedRow]) -> Vec<Row> {
    list.iter().map(row).collect()
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Edit {
    value: String,
    cursor_offset: usize,
}

#[derive(Deserialize)]
struct NormalizeCase {
    text: String,
    normalized: String,
    stripped: String,
}

#[derive(Deserialize)]
struct CursorCase {
    text: String,
    offsets: Vec<usize>,
    normalized: Vec<usize>,
    left: Vec<usize>,
    right: Vec<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EditCase {
    value: String,
    cursor_offset: usize,
    text: String,
    inserted: Edit,
    backward: Edit,
    forward: Edit,
}

#[derive(Deserialize)]
struct Located {
    offset: usize,
    row: usize,
    column: usize,
}

#[derive(Deserialize)]
struct WrapCase {
    text: String,
    width: usize,
    rows: Vec<Row>,
    located: Vec<Located>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClampCase {
    scroll_row: usize,
    cursor_row: usize,
    visible: usize,
    total: Option<usize>,
    result: usize,
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Viewport {
    rows: Vec<Row>,
    visible_rows: Vec<Row>,
    cursor_row: usize,
    cursor_column: usize,
    scroll_row: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ViewportCase {
    text: String,
    cursor_offset: usize,
    width: usize,
    max_visible_rows: usize,
    scroll_row: Option<usize>,
    result: Viewport,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LayoutCase {
    width: usize,
    body_width: usize,
    prompt_width: usize,
    editor_width: usize,
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Window {
    before: String,
    current: String,
    after: String,
    cursor_column: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WindowCase {
    text: String,
    width: usize,
    cursor_column: Option<f64>,
    result: Window,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BoundaryCase {
    value: String,
    offsets: Vec<usize>,
    line_start: Vec<usize>,
    line_end: Vec<usize>,
    word_left: Vec<usize>,
    word_right: Vec<usize>,
    big_word_left: Vec<usize>,
    big_word_right: Vec<usize>,
}

#[derive(Deserialize, Debug, PartialEq)]
struct Vertical {
    cursor: usize,
    column: usize,
    boundary: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct VerticalCase {
    value: String,
    cursor: usize,
    width: usize,
    direction: isize,
    desired_column: Option<usize>,
    result: Vertical,
}

#[derive(Deserialize, Debug, PartialEq, Clone)]
struct GoldenDraft {
    value: String,
    cursor: usize,
}

impl GoldenDraft {
    fn draft(&self) -> Draft {
        Draft {
            value: self.value.clone(),
            cursor: self.cursor,
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
enum UndoStep {
    Record {
        before: GoldenDraft,
        after: GoldenDraft,
        now: f64,
    },
    Undo {
        result: Option<GoldenDraft>,
    },
}

#[derive(Deserialize)]
struct HistoryCase {
    history: Vec<String>,
    query: String,
    offset: usize,
    #[serde(rename = "match")]
    found: Option<String>,
}

#[derive(Deserialize)]
struct LowercaseContext {
    text: String,
    lower: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Chrome {
    border_left: usize,
    border_right: usize,
    padding_left: usize,
    padding_right: usize,
    prompt: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    word_ranges: Vec<(u32, u32)>,
    lowercase: Vec<(u32, String)>,
    lowercase_context: Vec<LowercaseContext>,
    normalize: Vec<NormalizeCase>,
    cursor: Vec<CursorCase>,
    edits: Vec<EditCase>,
    wrap: Vec<WrapCase>,
    clamp: Vec<ClampCase>,
    viewport: Vec<ViewportCase>,
    layout: Vec<LayoutCase>,
    row_window: Vec<WindowCase>,
    boundaries: Vec<BoundaryCase>,
    vertical: Vec<VerticalCase>,
    undo_scripts: Vec<Vec<UndoStep>>,
    history: Vec<HistoryCase>,
    chrome: Chrome,
}

fn in_ranges(ranges: &[(u32, u32)], code: u32) -> bool {
    ranges
        .binary_search_by(|&(start, end)| {
            if end < code {
                std::cmp::Ordering::Less
            } else if start > code {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

#[test]
fn unicode_facts_match_the_reference_runtime() {
    let golden: Golden = load_golden("ui", "input_model_buffer.json");
    let mut report = Report::default();
    let lowercase: std::collections::HashMap<u32, &str> = golden
        .lowercase
        .iter()
        .map(|(code, lower)| (*code, lower.as_str()))
        .collect();
    for code in 0..=0x10FFFF_u32 {
        let Some(scalar) = char::from_u32(code) else {
            continue;
        };
        report.check(
            || format!("word character U+{code:04X}"),
            is_word_character(scalar),
            in_ranges(&golden.word_ranges, code),
        );
        let single = scalar.to_string();
        let want = lowercase.get(&code).copied().unwrap_or(&single);
        report.check(
            || format!("lowercase U+{code:04X}"),
            js_to_lower_case(&single),
            want.to_string(),
        );
    }
    for case in &golden.lowercase_context {
        report.check(
            || format!("lowercase {:?}", case.text),
            js_to_lower_case(&case.text),
            case.lower.clone(),
        );
    }
    report.finish("unicode facts");
}

#[test]
fn input_buffer_helpers_match_the_reference() {
    let golden: Golden = load_golden("ui", "input_model_buffer.json");
    let mut report = Report::default();

    for case in &golden.normalize {
        report.check(
            || format!("normalize {:?}", case.text),
            normalize_input_text(&case.text),
            case.normalized.clone(),
        );
        report.check(
            || format!("strip mouse {:?}", case.text),
            strip_mouse_escapes(&case.text),
            case.stripped.clone(),
        );
    }

    for case in &golden.cursor {
        for (index, &offset) in case.offsets.iter().enumerate() {
            let what = |name: &str| format!("{name} {:?} at {offset}", case.text);
            report.check(
                || what("normalize cursor"),
                normalize_cursor_offset(&case.text, offset),
                case.normalized[index],
            );
            report.check(
                || what("left"),
                move_cursor_left(&case.text, offset),
                case.left[index],
            );
            report.check(
                || what("right"),
                move_cursor_right(&case.text, offset),
                case.right[index],
            );
        }
    }

    for case in &golden.edits {
        let what = |name: &str| {
            format!(
                "{name} {:?} at {} with {:?}",
                case.value, case.cursor_offset, case.text
            )
        };
        let inserted = insert_input_text(&case.value, case.cursor_offset, &case.text);
        report.check(
            || what("insert"),
            Edit {
                value: inserted.value,
                cursor_offset: inserted.cursor_offset,
            },
            Edit {
                value: case.inserted.value.clone(),
                cursor_offset: case.inserted.cursor_offset,
            },
        );
        let backward = delete_input_backward(&case.value, case.cursor_offset);
        report.check(
            || what("backspace"),
            (backward.value, backward.cursor_offset),
            (case.backward.value.clone(), case.backward.cursor_offset),
        );
        let forward = delete_input_forward(&case.value, case.cursor_offset);
        report.check(
            || what("delete"),
            (forward.value, forward.cursor_offset),
            (case.forward.value.clone(), case.forward.cursor_offset),
        );
    }

    for case in &golden.wrap {
        let wrapped = wrap_input_rows(&case.text, case.width);
        report.check(
            || format!("wrap {:?} at {}", case.text, case.width),
            rows(&wrapped),
            case.rows.iter().map(clone_row).collect(),
        );
        for located in &case.located {
            let got = locate_cursor(&wrapped, located.offset);
            report.check(
                || {
                    format!(
                        "locate {} in {:?} at {}",
                        located.offset, case.text, case.width
                    )
                },
                (got.row, got.column),
                (located.row, located.column),
            );
        }
    }

    for case in &golden.clamp {
        report.check(
            || {
                format!(
                    "clamp scroll {} cursor {} visible {} total {:?}",
                    case.scroll_row, case.cursor_row, case.visible, case.total
                )
            },
            clamp_scroll_to_cursor(case.scroll_row, case.cursor_row, case.visible, case.total),
            case.result,
        );
    }

    for case in &golden.viewport {
        let got = create_input_viewport(InputViewportParams {
            text: &case.text,
            cursor_offset: case.cursor_offset,
            width: case.width,
            max_visible_rows: case.max_visible_rows,
            scroll_row: case.scroll_row,
        });
        report.check(
            || {
                format!(
                    "viewport {:?} at {} width {} rows {} scroll {:?}",
                    case.text,
                    case.cursor_offset,
                    case.width,
                    case.max_visible_rows,
                    case.scroll_row
                )
            },
            Viewport {
                rows: rows(&got.rows),
                visible_rows: rows(&got.visible_rows),
                cursor_row: got.cursor_row,
                cursor_column: got.cursor_column,
                scroll_row: got.scroll_row,
            },
            Viewport {
                rows: case.result.rows.iter().map(clone_row).collect(),
                visible_rows: case.result.visible_rows.iter().map(clone_row).collect(),
                ..case.result
            },
        );
    }

    for case in &golden.layout {
        let got = get_composer_row_layout(case.width);
        report.check(
            || format!("layout at {}", case.width),
            (got.body_width, got.prompt_width, got.editor_width),
            (case.body_width, case.prompt_width, case.editor_width),
        );
    }
    report.check(
        || "composer row chrome".to_string(),
        (
            COMPOSER_ROW_CHROME.border_left,
            COMPOSER_ROW_CHROME.border_right,
            COMPOSER_ROW_CHROME.padding_left,
            COMPOSER_ROW_CHROME.padding_right,
            COMPOSER_ROW_CHROME.prompt.to_string(),
        ),
        (
            golden.chrome.border_left,
            golden.chrome.border_right,
            golden.chrome.padding_left,
            golden.chrome.padding_right,
            golden.chrome.prompt.clone(),
        ),
    );

    for case in &golden.row_window {
        let got = create_input_row_window(&case.text, case.width, case.cursor_column);
        report.check(
            || {
                format!(
                    "row window {:?} width {} cursor {:?}",
                    case.text, case.width, case.cursor_column
                )
            },
            Window {
                before: got.before,
                current: got.current,
                after: got.after,
                cursor_column: got.cursor_column,
            },
            Window {
                before: case.result.before.clone(),
                current: case.result.current.clone(),
                after: case.result.after.clone(),
                cursor_column: case.result.cursor_column,
            },
        );
    }

    for case in &golden.boundaries {
        for (index, &offset) in case.offsets.iter().enumerate() {
            let what = |name: &str| format!("{name} {:?} at {offset}", case.value);
            report.check(
                || what("line start"),
                line_boundary(&case.value, offset, false),
                case.line_start[index],
            );
            report.check(
                || what("line end"),
                line_boundary(&case.value, offset, true),
                case.line_end[index],
            );
            report.check(
                || what("word left"),
                word_boundary(&case.value, offset, -1, false),
                case.word_left[index],
            );
            report.check(
                || what("word right"),
                word_boundary(&case.value, offset, 1, false),
                case.word_right[index],
            );
            report.check(
                || what("big word left"),
                word_boundary(&case.value, offset, -1, true),
                case.big_word_left[index],
            );
            report.check(
                || what("big word right"),
                word_boundary(&case.value, offset, 1, true),
                case.big_word_right[index],
            );
        }
    }

    for case in &golden.vertical {
        let got = vertical_cursor(
            &case.value,
            case.cursor,
            case.width,
            case.direction,
            case.desired_column,
        );
        report.check(
            || {
                format!(
                    "vertical {:?} at {} width {} direction {} column {:?}",
                    case.value, case.cursor, case.width, case.direction, case.desired_column
                )
            },
            (got.cursor, got.column, got.boundary),
            (case.result.cursor, case.result.column, case.result.boundary),
        );
    }

    for (script, steps) in golden.undo_scripts.iter().enumerate() {
        let mut undo = InputUndo::new();
        for (index, step) in steps.iter().enumerate() {
            match step {
                UndoStep::Record { before, after, now } => {
                    undo.record(&before.draft(), &after.draft(), *now);
                }
                UndoStep::Undo { result } => {
                    report.check(
                        || format!("undo script {script} step {index}"),
                        undo.undo(),
                        result.as_ref().map(GoldenDraft::draft),
                    );
                }
            }
        }
    }

    for case in &golden.history {
        report.check(
            || {
                format!(
                    "history {:?} for {:?} at {}",
                    case.history, case.query, case.offset
                )
            },
            search_history(&case.history, &case.query, case.offset).map(str::to_string),
            case.found.clone(),
        );
    }

    report.finish("input buffer");
}

fn clone_row(row: &Row) -> Row {
    Row {
        text: row.text.clone(),
        start: row.start,
        end: row.end,
        break_type: row.break_type.clone(),
    }
}

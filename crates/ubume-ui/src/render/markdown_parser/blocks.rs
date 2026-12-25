//! The line-oriented block parser.

use std::sync::LazyLock;

use regex::Regex;
use ubume_text::js;

use super::inline::split_table_cells;
use super::{
    Block, InlineKind, InlinePart, ListItem, MAX_DEPTH, MarkdownParser, Segment, TableAlignment,
};
use crate::render::terminal_answer_format::{JS_SPACE_CLASS, pattern};

/// JavaScript's `.`: anything but a line terminator.
const DOT: &str = r"[^\n\r\x{2028}\x{2029}]";

static FENCE: LazyLock<Regex> =
    LazyLock::new(|| pattern(&format!("^ {{0,3}}(`{{3,}}|~{{3,}})({DOT}*)$")));
static HEADING: LazyLock<Regex> =
    LazyLock::new(|| pattern(&format!("^ {{0,3}}(#{{1,6}})[ \\t]+({DOT}+)$")));
static LIST: LazyLock<Regex> =
    LazyLock::new(|| pattern(&format!("^([ \\t]*)([-+*]|[0-9]+[.)])[ \\t]+({DOT}*)$")));
static QUOTE: LazyLock<Regex> = LazyLock::new(|| pattern(&format!("^ {{0,3}}>[ \\t]?({DOT}*)$")));
static RULE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^ {0,3}(?:(?:\*[ \t]*){3,}|(?:-[ \t]*){3,}|(?:_[ \t]*){3,})$"));
static HEADING_CLOSE: LazyLock<Regex> = LazyLock::new(|| pattern(r"[ \t]+#+[ \t]*$"));
static TASK: LazyLock<Regex> = LazyLock::new(|| pattern(&format!(r"^\[([ xX])\][ \t]+({DOT}*)$")));
static DELIMITER_CELL: LazyLock<Regex> = LazyLock::new(|| pattern(r"^:?-{3,}:?$"));
static SETEXT: LazyLock<Regex> = LazyLock::new(|| pattern(r"^ {0,3}(?:={3,}|-{3,})[ \t]*$"));
static DIFF_START: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        "^(?:diff --git[{s}]|@@[{s}]+-[0-9])",
        s = JS_SPACE_CLASS
    ))
});
static OLD_FILE: LazyLock<Regex> = LazyLock::new(|| pattern(&format!("^--- [^{JS_SPACE_CLASS}]")));
static NEW_FILE: LazyLock<Regex> =
    LazyLock::new(|| pattern(&format!(r"^\+\+\+ [^{JS_SPACE_CLASS}]")));
static PATH_ENDING: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?:[A-Za-z]:[\\/]|\\\\)[^\n]*\\$"));
static HARD_SPACES: LazyLock<Regex> = LazyLock::new(|| pattern(r" {2,}$"));
static HARD_BREAK: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?: {2,}|\\)$"));

/// A header row followed by a matching `---|:--:|--:` delimiter row.
struct TableHeader {
    cells: Vec<String>,
    alignment: Vec<TableAlignment>,
}

fn table_header(lines: &[&str], index: usize) -> Option<TableHeader> {
    let cells = split_table_cells(lines.get(index).copied().unwrap_or(""))?;
    let delimiter = split_table_cells(lines.get(index + 1).copied().unwrap_or(""))?;
    if cells.is_empty()
        || delimiter.len() != cells.len()
        || !delimiter.iter().all(|cell| DELIMITER_CELL.is_match(cell))
    {
        return None;
    }
    let alignment = delimiter
        .iter()
        .map(|cell| {
            if cell.ends_with(':') {
                if cell.starts_with(':') {
                    TableAlignment::Center
                } else {
                    TableAlignment::Right
                }
            } else {
                TableAlignment::Left
            }
        })
        .collect();
    Some(TableHeader { cells, alignment })
}

/// Whether `line` closes a fence opened with `count` × `marker`.
fn closes_fence(line: &str, marker: u8, count: usize) -> bool {
    let bytes = line.as_bytes();
    let spaces = bytes.iter().take_while(|&&byte| byte == b' ').count();
    if spaces > 3 {
        return false;
    }
    let run = bytes[spaces..]
        .iter()
        .take_while(|&&byte| byte == marker)
        .count();
    run >= count
        && bytes[spaces + run..]
            .iter()
            .all(|&byte| byte == b' ' || byte == b'\t')
}

/// Width of leading spaces and tabs, tabs counting two.
fn indent_width(prefix: &str) -> usize {
    prefix
        .bytes()
        .take_while(|&byte| byte == b' ' || byte == b'\t')
        .map(|byte| if byte == b'\t' { 2 } else { 1 })
        .sum()
}

fn is_blank(line: &str) -> bool {
    js::trim(line).is_empty()
}

/// Line-oriented block parser. `base` is the offset in UTF-16 units of `source` in the full
/// document, so source ranges stay absolute when re-parsing a tail; `depth` bounds block quote
/// nesting.
pub(super) fn parse_blocks(
    parser: &mut MarkdownParser,
    source: &str,
    streaming: bool,
    base: usize,
    depth: usize,
) -> Vec<Segment> {
    let lines: Vec<&str> = source.split('\n').collect();
    let mut offsets = Vec::with_capacity(lines.len());
    let mut byte_offsets = Vec::with_capacity(lines.len());
    let mut offset = base;
    let mut byte_offset = 0;
    for line in &lines {
        offsets.push(offset);
        byte_offsets.push(byte_offset);
        offset += js::utf16_len(line) + 1;
        byte_offset += line.len() + 1;
    }
    let source_end = base + js::utf16_len(source);
    let mut out: Vec<Segment> = Vec::new();
    let mut index = 0;
    let push = |out: &mut Vec<Segment>, block: Block, start: usize, index: usize| {
        let (end, byte_end) = if index < lines.len() {
            (offsets[index], byte_offsets[index])
        } else {
            (source_end, source.len())
        };
        out.push(Segment {
            block,
            source_start: offsets[start],
            source_end: end,
            raw: source[byte_offsets[start]..byte_end].to_string(),
        });
    };
    let is_start = |i: usize| {
        let line = lines[i];
        FENCE.is_match(line)
            || HEADING.is_match(line)
            || LIST.is_match(line)
            || QUOTE.is_match(line)
            || RULE.is_match(line)
            || table_header(&lines, i).is_some()
    };
    while index < lines.len() {
        let line = lines[index];
        if is_blank(line) {
            index += 1;
            continue;
        }
        let start = index;
        // Unfenced unified diff: everything up to the next empty line is a `diff` code block,
        // so it gets diff tones and no markdown interpretation.
        if DIFF_START.is_match(line)
            || (OLD_FILE.is_match(line)
                && NEW_FILE.is_match(lines.get(index + 1).copied().unwrap_or("")))
        {
            let mut diff_lines = Vec::new();
            while index < lines.len() && !lines[index].is_empty() {
                diff_lines.push(lines[index].to_string());
                index += 1;
            }
            let block = Block::Code {
                lang: "diff".to_string(),
                lines: diff_lines,
                closed: true,
            };
            push(&mut out, block, start, index);
            continue;
        }
        if let Some(fence) = FENCE.captures(line) {
            let marker = fence.get(1).map_or("", |found| found.as_str());
            let marker_byte = marker.as_bytes().first().copied().unwrap_or(b'`');
            let mut code_lines = Vec::new();
            index += 1;
            while index < lines.len() && !closes_fence(lines[index], marker_byte, marker.len()) {
                code_lines.push(lines[index].to_string());
                index += 1;
            }
            let closed = index < lines.len();
            if closed {
                index += 1;
            } else if source.ends_with('\n') {
                // The split's trailing empty string is not a source line.
                code_lines.pop();
            }
            let lang = js::trim(fence.get(2).map_or("", |found| found.as_str())).to_string();
            let block = Block::Code {
                lang,
                lines: code_lines,
                closed,
            };
            push(&mut out, block, start, index);
            continue;
        }
        if let Some(heading) = HEADING.captures(line) {
            index += 1;
            let level = heading.get(1).map_or(1, |found| found.len()) as u8;
            let text = heading.get(2).map_or("", |found| found.as_str());
            let parts = parser.parse_inline(&HEADING_CLOSE.replace(text, ""));
            push(&mut out, Block::Header { level, parts }, start, index);
            continue;
        }
        if RULE.is_match(line) {
            index += 1;
            push(&mut out, Block::Rule, start, index);
            continue;
        }
        if let Some(table) = table_header(&lines, index) {
            index += 2;
            let mut cells: Vec<Vec<String>> = Vec::new();
            while index < lines.len() && !is_blank(lines[index]) {
                let Some(row) = split_table_cells(lines[index]) else {
                    break;
                };
                cells.push(row);
                index += 1;
            }
            let count = cells
                .iter()
                .map(Vec::len)
                .fold(table.cells.len(), usize::max);
            let headers = (0..count)
                .map(|col| match table.cells.get(col) {
                    Some(cell) => parser.parse_inline(cell),
                    None => parser.parse_inline(&format!("Column {}", col + 1)),
                })
                .collect();
            let alignments = (0..count)
                .map(|col| {
                    table
                        .alignment
                        .get(col)
                        .copied()
                        .unwrap_or(TableAlignment::Left)
                })
                .collect();
            let rows = cells
                .iter()
                .map(|row| {
                    (0..count)
                        .map(|col| parser.parse_inline(row.get(col).map_or("", String::as_str)))
                        .collect()
                })
                .collect();
            let block = Block::Table {
                headers,
                alignments,
                rows,
                streaming: streaming && lines[index..].iter().all(|line| is_blank(line)),
            };
            push(&mut out, block, start, index);
            continue;
        }
        if depth < MAX_DEPTH && QUOTE.is_match(line) {
            let mut quoted: Vec<&str> = Vec::new();
            while index < lines.len() {
                let Some(found) = QUOTE.captures(lines[index]) else {
                    break;
                };
                quoted.push(found.get(1).map_or("", |inner| inner.as_str()));
                index += 1;
            }
            let segments = parse_blocks(parser, &quoted.join("\n"), streaming, 0, depth + 1);
            push(&mut out, Block::Quote { segments }, start, index);
            continue;
        }
        if let Some(list) = LIST.captures(line) {
            let base_indent = indent_width(list.get(1).map_or("", |found| found.as_str()));
            let list_ordered = list
                .get(2)
                .is_some_and(|found| found.as_str().starts_with(|c: char| c.is_ascii_digit()));
            let mut items: Vec<ListItem> = Vec::new();
            let mut blank = false;
            while index < lines.len() {
                if let Some(found) = LIST.captures(lines[index]) {
                    let indent = indent_width(found.get(1).map_or("", |inner| inner.as_str()));
                    if indent < base_indent {
                        break;
                    }
                    let marker = found.get(2).map_or("", |inner| inner.as_str());
                    let content = found.get(3).map_or("", |inner| inner.as_str());
                    let task = TASK.captures(content);
                    let ordered = marker.starts_with(|c: char| c.is_ascii_digit());
                    let num = if ordered {
                        leading_integer(marker)
                    } else {
                        (items.len() + 1) as f64
                    };
                    let (checked, text) = match &task {
                        Some(task) => (
                            Some(task.get(1).map_or(" ", |inner| inner.as_str()) != " "),
                            task.get(2).map_or("", |inner| inner.as_str()),
                        ),
                        None => (None, content),
                    };
                    let parts = parser.parse_inline(text);
                    items.push(ListItem {
                        num,
                        marker: marker.to_string(),
                        ordered,
                        indent: indent - base_indent,
                        checked,
                        blank_before: blank,
                        parts,
                    });
                    blank = false;
                    index += 1;
                    continue;
                }
                if is_blank(lines[index]) {
                    if LIST.is_match(lines.get(index + 1).copied().unwrap_or("")) {
                        blank = true;
                        index += 1;
                        continue;
                    }
                    break;
                }
                let indentation = indent_width(lines[index]);
                let item_indent = items.last().map_or(0, |item| item.indent);
                if indentation <= base_indent + item_indent || is_start(index) {
                    break;
                }
                let continuation = parser.parse_inline(js::trim(lines[index]));
                if let Some(item) = items.last_mut() {
                    item.parts.push(InlinePart {
                        kind: InlineKind::Text,
                        text: " ".to_string(),
                        bold: false,
                        italic: false,
                        strikethrough: false,
                        underline: false,
                        target: None,
                    });
                    item.parts.extend(continuation);
                }
                index += 1;
            }
            let block = Block::List {
                ordered: list_ordered,
                items,
            };
            push(&mut out, block, start, index);
            continue;
        }
        if SETEXT.is_match(lines.get(index + 1).copied().unwrap_or("")) {
            index += 2;
            let level = if js::trim(lines[start + 1]).starts_with('=') {
                1
            } else {
                2
            };
            let parts = parser.parse_inline(line);
            push(&mut out, Block::Header { level, parts }, start, index);
            continue;
        }
        // Paragraph: consecutive non-blank lines until another block starts. A trailing
        // backslash is a hard break unless the line ends in a Windows path.
        let mut para = Vec::new();
        let mut hard_breaks = Vec::new();
        while index < lines.len() && !is_blank(lines[index]) && (index == start || !is_start(index))
        {
            let current = lines[index];
            let path_ending = PATH_ENDING.is_match(current);
            let hard = HARD_SPACES.is_match(current) || (!path_ending && current.ends_with('\\'));
            let parts = if hard {
                parser.parse_inline(&HARD_BREAK.replace(current, ""))
            } else {
                parser.parse_inline(current)
            };
            para.push(parts);
            hard_breaks.push(hard);
            index += 1;
        }
        let block = Block::Para {
            lines: para,
            hard_breaks,
        };
        push(&mut out, block, start, index);
    }
    out
}

/// `Number.parseInt(marker, 10)` for a marker that starts with a digit: the leading digits as
/// a correctly rounded double, infinite when too large.
fn leading_integer(marker: &str) -> f64 {
    let digits: &str = marker
        .find(|c: char| !c.is_ascii_digit())
        .map_or(marker, |end| &marker[..end]);
    digits.parse::<f64>().unwrap_or(f64::NAN)
}

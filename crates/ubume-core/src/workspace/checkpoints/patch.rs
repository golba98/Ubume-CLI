//! Unified diffs between two texts, as the `diff` package (jsdiff 9) writes them with
//! `createTwoFilesPatch(name, name, old, new, "before", "after", { context: 3, timeout })`.
//!
//! The line diff is jsdiff's Myers implementation, including its choice among equally short
//! edit scripts, so hunks match line for line. jsdiff is given a time limit and a callback, in
//! which mode it waits for a timer between edit lengths; the limit therefore depends mostly on
//! how many edit lengths are tried. [`TIMER_TICK_MS`] charges each one the pause the
//! reference's runtime takes, so the same diffs run out of time.

use std::time::Instant;

/// The pause the reference's runtime takes for a zero-delay timer, measured at about 1.2 ms.
pub const TIMER_TICK_MS: f64 = 1.25;

/// One run of equal, added or removed lines.
#[derive(Debug, Clone)]
struct Change {
    added: bool,
    removed: bool,
    value: String,
}

/// A link of the edit script under construction; `previous` indexes the arena.
#[derive(Debug, Clone, Copy)]
struct Component {
    count: usize,
    added: bool,
    removed: bool,
    previous: Option<usize>,
}

#[derive(Debug, Clone, Copy)]
struct Path {
    old_pos: i64,
    last: Option<usize>,
}

/// Splits text into lines that keep their line break, as jsdiff's line tokenizer does: the
/// text is cut at `\n` and `\r\n`, and a trailing empty piece is dropped.
fn tokenize(value: &str) -> Vec<&str> {
    let mut pieces: Vec<&str> = Vec::new();
    let bytes = value.as_bytes();
    let mut start = 0;
    let mut index = 0;
    while index < bytes.len() {
        let separator = if bytes[index] == b'\n' {
            1
        } else if bytes[index] == b'\r' && bytes.get(index + 1) == Some(&b'\n') {
            2
        } else {
            0
        };
        if separator > 0 {
            pieces.push(&value[start..index]);
            pieces.push(&value[index..index + separator]);
            index += separator;
            start = index;
        } else {
            index += 1;
        }
    }
    pieces.push(&value[start..]);
    if pieces.last().is_some_and(|last| last.is_empty()) {
        pieces.pop();
    }
    let mut lines: Vec<&str> = Vec::new();
    let mut line_start: Option<usize> = None;
    let mut offset = 0;
    for (position, piece) in pieces.iter().enumerate() {
        let piece_start = offset;
        offset += piece.len();
        if position % 2 == 1 {
            if let (Some(start), Some(last)) = (line_start, lines.last_mut()) {
                *last = &value[start..offset];
            }
        } else {
            line_start = Some(piece_start);
            lines.push(piece);
        }
    }
    lines.into_iter().filter(|line| !line.is_empty()).collect()
}

/// Whether the diff is out of time before edit length `steps` is tried.
fn out_of_time(started: Instant, now: Instant, steps: usize, timeout_ms: f64) -> bool {
    let computing = now.saturating_duration_since(started).as_secs_f64() * 1000.0;
    computing + steps as f64 * TIMER_TICK_MS > timeout_ms
}

/// jsdiff's `diffLines(old, new)`, or `None` when the time limit runs out first. `now` reads
/// the monotonic clock.
fn diff_lines(
    old: &str,
    new: &str,
    timeout_ms: f64,
    now: &dyn Fn() -> Instant,
) -> Option<Vec<Change>> {
    let old_tokens = tokenize(old);
    let new_tokens = tokenize(new);
    let old_len = old_tokens.len() as i64;
    let new_len = new_tokens.len() as i64;
    let started = now();
    let mut arena: Vec<Component> = Vec::new();

    let extract_common = |path: &mut Path, diagonal: i64, arena: &mut Vec<Component>| -> i64 {
        let mut old_pos = path.old_pos;
        let mut new_pos = old_pos - diagonal;
        let mut common = 0;
        while new_pos + 1 < new_len
            && old_pos + 1 < old_len
            && old_tokens[(old_pos + 1) as usize] == new_tokens[(new_pos + 1) as usize]
        {
            new_pos += 1;
            old_pos += 1;
            common += 1;
        }
        if common > 0 {
            arena.push(Component {
                count: common,
                added: false,
                removed: false,
                previous: path.last,
            });
            path.last = Some(arena.len() - 1);
        }
        path.old_pos = old_pos;
        new_pos
    };

    let build = |last: Option<usize>, arena: &[Component]| -> Vec<Change> {
        let mut components = Vec::new();
        let mut cursor = last;
        while let Some(index) = cursor {
            components.push(arena[index]);
            cursor = arena[index].previous;
        }
        components.reverse();
        let (mut new_pos, mut old_pos) = (0usize, 0usize);
        components
            .into_iter()
            .map(|component| {
                let value = if component.removed {
                    let value = old_tokens[old_pos..old_pos + component.count].concat();
                    old_pos += component.count;
                    value
                } else {
                    let value = new_tokens[new_pos..new_pos + component.count].concat();
                    new_pos += component.count;
                    if !component.added {
                        old_pos += component.count;
                    }
                    value
                };
                Change {
                    added: component.added,
                    removed: component.removed,
                    value,
                }
            })
            .collect()
    };

    let max_edit_length = new_len + old_len;
    // Diagonals run from -max_edit_length to max_edit_length.
    let offset = max_edit_length + 1;
    let mut best: Vec<Option<Path>> = vec![None; (2 * offset + 1) as usize];
    let slot = |diagonal: i64| (diagonal + offset) as usize;
    let mut first = Path {
        old_pos: -1,
        last: None,
    };
    let new_pos = extract_common(&mut first, 0, &mut arena);
    if first.old_pos + 1 >= old_len && new_pos + 1 >= new_len {
        return Some(build(first.last, &arena));
    }
    best[slot(0)] = Some(first);

    let mut min_diagonal = i64::MIN;
    let mut max_diagonal = i64::MAX;
    let mut edit_length: i64 = 1;
    let mut steps = 0usize;
    loop {
        steps += 1;
        if edit_length > max_edit_length || out_of_time(started, now(), steps, timeout_ms) {
            return None;
        }
        let mut diagonal = min_diagonal.max(-edit_length);
        while diagonal <= max_diagonal.min(edit_length) {
            let remove_path = best[slot(diagonal - 1)];
            let add_path = best[slot(diagonal + 1)];
            if remove_path.is_some() {
                best[slot(diagonal - 1)] = None;
            }
            let can_add = add_path.is_some_and(|path| {
                let add_new_pos = path.old_pos - diagonal;
                0 <= add_new_pos && add_new_pos < new_len
            });
            let can_remove = remove_path.is_some_and(|path| path.old_pos + 1 < old_len);
            if !can_add && !can_remove {
                best[slot(diagonal)] = None;
                diagonal += 2;
                continue;
            }
            let take_add = match (remove_path, add_path) {
                (Some(remove), Some(add)) => {
                    !can_remove || (can_add && remove.old_pos < add.old_pos)
                }
                _ => !can_remove,
            };
            let (source, added, removed, old_increment) = if take_add {
                (add_path, true, false, 0)
            } else {
                (remove_path, false, true, 1)
            };
            let Some(source) = source else {
                diagonal += 2;
                continue;
            };
            let last = source
                .last
                .map(|index| arena[index])
                .filter(|last| last.added == added && last.removed == removed);
            let last_index = match last {
                Some(last) => {
                    arena.push(Component {
                        count: last.count + 1,
                        added,
                        removed,
                        previous: last.previous,
                    });
                    arena.len() - 1
                }
                None => {
                    arena.push(Component {
                        count: 1,
                        added,
                        removed,
                        previous: source.last,
                    });
                    arena.len() - 1
                }
            };
            let mut base = Path {
                old_pos: source.old_pos + old_increment,
                last: Some(last_index),
            };
            let new_pos = extract_common(&mut base, diagonal, &mut arena);
            if base.old_pos + 1 >= old_len && new_pos + 1 >= new_len {
                return Some(build(base.last, &arena));
            }
            best[slot(diagonal)] = Some(base);
            if base.old_pos + 1 >= old_len {
                max_diagonal = max_diagonal.min(diagonal - 1);
            }
            if new_pos + 1 >= new_len {
                min_diagonal = min_diagonal.max(diagonal + 1);
            }
            diagonal += 2;
        }
        edit_length += 1;
    }
}

/// jsdiff's `splitLines`: lines with their `\n`, the last one without when the text does not
/// end in one.
fn split_lines(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = text.split('\n').map(|line| format!("{line}\n")).collect();
    if text.ends_with('\n') {
        lines.pop();
    } else if let Some(last) = lines.last_mut() {
        last.pop();
    }
    lines
}

struct Hunk {
    old_start: usize,
    old_lines: usize,
    new_start: usize,
    new_lines: usize,
    lines: Vec<String>,
}

/// jsdiff's `structuredPatch` hunks for a finished line diff.
fn hunks(mut diff: Vec<Change>, context: usize) -> Vec<Hunk> {
    diff.push(Change {
        added: false,
        removed: false,
        value: String::new(),
    });
    let lines_of: Vec<Vec<String>> = diff
        .iter()
        .enumerate()
        .map(|(index, change)| {
            if index + 1 == diff.len() {
                Vec::new()
            } else {
                split_lines(&change.value)
            }
        })
        .collect();
    let context_lines =
        |lines: &[String]| -> Vec<String> { lines.iter().map(|line| format!(" {line}")).collect() };
    let mut hunks = Vec::new();
    let (mut old_range_start, mut new_range_start) = (0usize, 0usize);
    let mut range: Vec<String> = Vec::new();
    let (mut old_line, mut new_line) = (1usize, 1usize);
    for (index, change) in diff.iter().enumerate() {
        let lines = &lines_of[index];
        if change.added || change.removed {
            if old_range_start == 0 {
                old_range_start = old_line;
                new_range_start = new_line;
                if index > 0 {
                    let previous = &lines_of[index - 1];
                    range = if context > 0 {
                        context_lines(&previous[previous.len().saturating_sub(context)..])
                    } else {
                        Vec::new()
                    };
                    old_range_start -= range.len();
                    new_range_start -= range.len();
                }
            }
            for line in lines {
                range.push(format!("{}{line}", if change.added { '+' } else { '-' }));
            }
            if change.added {
                new_line += lines.len();
            } else {
                old_line += lines.len();
            }
        } else {
            if old_range_start != 0 {
                if lines.len() <= context * 2 && index + 2 < diff.len() {
                    range.extend(context_lines(lines));
                } else {
                    let context_size = lines.len().min(context);
                    range.extend(context_lines(&lines[..context_size]));
                    hunks.push(Hunk {
                        old_start: old_range_start,
                        old_lines: old_line - old_range_start + context_size,
                        new_start: new_range_start,
                        new_lines: new_line - new_range_start + context_size,
                        lines: std::mem::take(&mut range),
                    });
                    old_range_start = 0;
                    new_range_start = 0;
                }
            }
            old_line += lines.len();
            new_line += lines.len();
        }
    }
    for hunk in &mut hunks {
        let mut index = 0;
        while index < hunk.lines.len() {
            if hunk.lines[index].ends_with('\n') {
                hunk.lines[index].pop();
            } else {
                hunk.lines
                    .insert(index + 1, "\\ No newline at end of file".to_string());
                index += 1;
            }
            index += 1;
        }
    }
    hunks
}

/// Whether a file name needs C-style quoting in a `---` or `+++` line.
fn needs_quoting(name: &str) -> bool {
    name.chars()
        .any(|scalar| !('\x20'..='\x7e').contains(&scalar) || scalar == '"' || scalar == '\\')
}

/// A file name quoted as Git and GNU diff quote one, when it needs it.
fn quote_file_name(name: &str) -> String {
    if !needs_quoting(name) {
        return name.to_string();
    }
    let mut out = String::from("\"");
    for byte in name.bytes() {
        match byte {
            0x07 => out.push_str("\\a"),
            0x08 => out.push_str("\\b"),
            0x09 => out.push_str("\\t"),
            0x0a => out.push_str("\\n"),
            0x0b => out.push_str("\\v"),
            0x0c => out.push_str("\\f"),
            0x0d => out.push_str("\\r"),
            0x22 => out.push_str("\\\""),
            0x5c => out.push_str("\\\\"),
            0x20..=0x7e => out.push(char::from(byte)),
            _ => out.push_str(&format!("\\{byte:03o}")),
        }
    }
    out.push('"');
    out
}

/// `createTwoFilesPatch(name, name, old, new, old_header, new_header, { context, timeout })`
/// with jsdiff's default headers; `None` when the diff ran out of time. `now` reads the
/// monotonic clock that measures the time spent.
pub fn create_two_files_patch(
    name: &str,
    old: &str,
    new: &str,
    headers: (&str, &str),
    context: usize,
    timeout_ms: f64,
    now: &dyn Fn() -> Instant,
) -> Option<String> {
    let diff = diff_lines(old, new, timeout_ms, now)?;
    let hunks = hunks(diff, context);
    let mut out: Vec<String> = vec![
        format!("Index: {name}"),
        "===================================================================".to_string(),
    ];
    let header = |header: &str| {
        if header.is_empty() {
            String::new()
        } else {
            format!("\t{header}")
        }
    };
    let quoted = quote_file_name(name);
    out.push(format!("--- {quoted}{}", header(headers.0)));
    out.push(format!("+++ {quoted}{}", header(headers.1)));
    for hunk in hunks {
        let old_start = if hunk.old_lines == 0 {
            hunk.old_start - 1
        } else {
            hunk.old_start
        };
        let new_start = if hunk.new_lines == 0 {
            hunk.new_start - 1
        } else {
            hunk.new_start
        };
        out.push(format!(
            "@@ -{old_start},{} +{new_start},{} @@",
            hunk.old_lines, hunk.new_lines
        ));
        out.extend(hunk.lines);
    }
    Some(format!("{}\n", out.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patch(old: &str, new: &str) -> Option<String> {
        create_two_files_patch("f", old, new, ("before", "after"), 3, 1000.0, &Instant::now)
    }

    #[test]
    fn lines_keep_their_breaks_and_empty_pieces_go() {
        assert_eq!(tokenize("a\r\nb\nc"), ["a\r\n", "b\n", "c"]);
        assert_eq!(tokenize("a\n\nb\n"), ["a\n", "\n", "b\n"]);
        assert_eq!(tokenize(""), Vec::<&str>::new());
        assert_eq!(tokenize("\r\r\n"), ["\r\r\n"]);
    }

    #[test]
    fn a_small_change_has_one_hunk() {
        assert_eq!(
            patch("a\nb\nc\n", "a\nB\nc\n").unwrap(),
            "Index: f\n===================================================================\n\
             --- f\tbefore\n+++ f\tafter\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n"
        );
        assert_eq!(
            patch("", "x").unwrap(),
            "Index: f\n===================================================================\n\
             --- f\tbefore\n+++ f\tafter\n@@ -0,0 +1,1 @@\n+x\n\\ No newline at end of file\n"
        );
    }

    #[test]
    fn too_many_edit_lengths_run_out_of_time() {
        let many: String = (0..2000).map(|index| format!("{index}\n")).collect();
        assert_eq!(patch("", &many), None);
        let few: String = (0..400).map(|index| format!("{index}\n")).collect();
        assert!(patch("", &few).is_some());
    }

    #[test]
    fn names_that_need_it_are_quoted() {
        assert_eq!(quote_file_name("a b.txt"), "a b.txt");
        assert_eq!(
            quote_file_name("tab\there\"é"),
            "\"tab\\there\\\"\\303\\251\""
        );
    }
}

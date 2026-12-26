//! Turning transcript rows into styled lines for the renderer.

use ubume_term::{Line, Run, Style};

use crate::rows::{Row, Span};
use crate::theme::Theme;

fn measured_style(span: &Span, theme: &Theme) -> Style {
    let on = |flag: Option<bool>| flag == Some(true);
    Style {
        fg: span
            .tone
            .and_then(|tone| theme.measured(tone.theme_token())),
        bg: span
            .background_tone
            .and_then(|tone| theme.measured(tone.theme_token())),
        bold: on(span.bold),
        italic: on(span.italic),
        underline: on(span.underline),
        strikethrough: on(span.strikethrough),
        ..Style::PLAIN
    }
}

/// A finished row as the reference's row serializer draws it: one run per span, colored
/// from the theme by the row rules (only `#rrggbb` values count).
pub fn measured_line(row: &Row, theme: &Theme) -> Line {
    Line {
        runs: row
            .spans
            .iter()
            .map(|span| Run {
                text: span.text.clone(),
                style: measured_style(span, theme),
            })
            .collect(),
    }
}

/// [`measured_line`] for a list of rows.
pub fn measured_lines(rows: &[Row], theme: &Theme) -> Vec<Line> {
    rows.iter().map(|row| measured_line(row, theme)).collect()
}

/// How many columns `c` takes on its own, whatever stands beside it: `None` for a character
/// whose width depends on its neighbors or the terminal (marks, joiners, emoji, controls).
fn fixed_width(c: char) -> Option<usize> {
    match c {
        ' '..='~'
        | '\u{a1}'..='\u{a8}'
        | '\u{aa}'..='\u{ac}'
        | '\u{af}'..='\u{2ff}'
        | '\u{400}'..='\u{481}'
        | '\u{2010}'..='\u{2027}'
        | '\u{2500}'..='\u{25a9}' => Some(1),
        '\u{3041}'..='\u{3096}'
        | '\u{30a1}'..='\u{30fa}'
        | '\u{4e00}'..='\u{9fff}'
        | '\u{ac00}'..='\u{d7a3}' => Some(2),
        _ => None,
    }
}

/// `row` as the layout engine draws it in a full-width box of `columns`, one truncating text
/// of styled spans. `None` when the engine has to decide: the row is wider than the box,
/// has no text (and so no height), or holds a character whose width is not its own. Finished history goes through here, because
/// laying out thousands of rows that are already exactly one line each takes seconds.
pub fn drawn_line(row: &Row, theme: &Theme, columns: usize) -> Option<Line> {
    let mut width = 0;
    for c in row.spans.iter().flat_map(|span| span.text.chars()) {
        width += fixed_width(c)?;
    }
    if width == 0 || width > columns {
        return None;
    }
    let mut line = Line::new();
    for span in &row.spans {
        let style = Style {
            fg: span.tone.and_then(|tone| theme.ink(tone.theme_token())),
            bg: span
                .background_tone
                .and_then(|tone| theme.ink(tone.theme_token())),
            ..measured_style(span, theme)
        };
        line.push(&span.text, style);
    }
    // The end of a line is cut up to its last character or styled space.
    while let Some(last) = line.runs.last_mut()
        && last.style == Style::PLAIN
    {
        last.text.truncate(last.text.trim_end_matches(' ').len());
        if !last.text.is_empty() {
            break;
        }
        line.runs.pop();
    }
    Some(line)
}

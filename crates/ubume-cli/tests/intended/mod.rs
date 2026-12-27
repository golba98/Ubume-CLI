//! Takes the differences this application has on purpose out of two screens, so that
//! everything else on them is still compared cell by cell. Each test file uses some of these.

#![allow(dead_code)]

use ubume_testkit::{Cell, Grid};

fn text(row: &[Cell]) -> String {
    row.iter().map(|cell| cell.text.as_str()).collect()
}

/// Takes the footer's row out of both screens where the reference's says `theirs` and this
/// application's, in the same place, says `ours`. Any other footer stays and is compared.
pub fn footer_apart(want: &mut Vec<Vec<Cell>>, got: &mut Vec<Vec<Cell>>, theirs: &str, ours: &str) {
    let at = (0..want.len().min(got.len()))
        .rev()
        .find(|&at| text(&want[at]).contains(theirs) && text(&got[at]).contains(ours));
    if let Some(at) = at {
        want.remove(at);
        got.remove(at);
    }
}

/// Takes out of the model and reasoning pickers what this application words and marks its own
/// way: the levels are each provider's, with a `Default` among them, and the model in use is
/// ticked even when discovery failed. The other rows of the pickers, and the rest of the
/// screen, stay. Blank rows go too, because a picker one row taller moves what is above it.
pub fn without_level_rows(want: &mut Grid, got: &mut Grid) {
    let picker = |grid: &Grid| {
        grid.rows.iter().any(|row| {
            let row = text(row);
            row.contains("Select model ·") || row.contains("Select reasoning level")
        })
    };
    if !picker(want) || !picker(got) {
        return;
    }
    let ticked = want.rows.iter().any(|row| text(row).contains('✓'));
    for grid in [want, got] {
        grid.rows.retain(|row| {
            let row = text(row);
            let inner = row.trim_start_matches('│').trim();
            !(inner.is_empty()
                || inner.starts_with("Reasoning:")
                || inner.starts_with("Intelligence ")
                || inner.starts_with("Claude Code has not listed")
                || inner.starts_with("Codex has not listed")
                || inner.starts_with("Select reasoning level")
                || inner.starts_with("Default ("))
        });
        if !ticked {
            for cell in grid.rows.iter_mut().flatten() {
                if cell.text == "✓" {
                    cell.text = " ".to_string();
                }
            }
        }
    }
}

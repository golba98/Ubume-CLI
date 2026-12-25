//! Tail-windowing for the live half of the transcript.
//!
//! The running turn is measured in full, but only its last rows may be drawn live: when the
//! live part of the screen is ever taller than the terminal, the terminal's scrollback is
//! lost. This module trims the measured rows to fit, using the card frame metadata of
//! [`Row`] (set by the card builders and kept by row wrapping) so a card is never left
//! without its top border. Pure; no caching.

use super::timeline_measure::build_frame_elision_row;
use crate::rows::{FrameRole, Row};

/// Rows kept free below the live window to absorb composer-measurement drift.
///
/// A frame whose live output is taller than the terminal erases the scrollback and drops
/// the user to the bottom while they are reading it, so the window stays strictly inside the
/// viewport even when the composer is one row taller than measured.
pub const LIVE_WINDOW_SAFETY_ROWS: usize = 1;

/// Rows a re-capped card costs: its own top border plus the elision notice.
const FRAME_RECAP_ROWS: usize = 2;

/// Walks back from `start` to the top row of the card `start` sits inside. `None` when the
/// slice does not cut a card open: the row carries no frame, or already is a card's top row.
fn find_open_frame_top(rows: &[Row], start: usize) -> Option<usize> {
    let frame = rows.get(start)?.frame.as_ref()?;
    if frame.role == FrameRole::Top {
        return None;
    }
    for index in (0..start).rev() {
        let candidate = rows[index].frame.as_ref()?;
        if candidate.id != frame.id {
            return None;
        }
        if candidate.role == FrameRole::Top {
            return Some(index);
        }
    }
    None
}

/// Keeps only the last `max_rows` live rows (floored, and never negative).
///
/// The window may only ever shrink: growing past `max_rows` is what wipes the scrollback.
/// So when the cut lands inside a bordered card, the card is re-capped rather than
/// extended: two rows of tail are traded for the card's own top border plus a
/// `⋯ N rows hidden` notice, which keeps the box complete instead of leaving a headless
/// frame that starts mid-sentence. A budget too small to pay for the re-cap falls back to a
/// plain slice.
pub fn window_live_rows(rows: &[Row], max_rows: f64) -> Vec<Row> {
    // `Math.max(0, Math.floor(maxRows))`: NaN comes out as NaN and fails every comparison.
    let floored = max_rows.floor();
    let limit = if floored > 0.0 { floored } else { 0.0 };
    if rows.len() as f64 <= limit {
        return rows.to_vec();
    }
    if limit == 0.0 {
        return Vec::new();
    }
    let limit = limit as usize;

    let plain_start = rows.len() - limit;
    if limit <= FRAME_RECAP_ROWS + 1 || find_open_frame_top(rows, plain_start).is_none() {
        return rows[plain_start..].to_vec();
    }

    let recap_start = rows.len() - (limit - FRAME_RECAP_ROWS);
    let Some(top_index) = find_open_frame_top(rows, recap_start) else {
        return rows[plain_start..].to_vec();
    };

    let hidden_rows = recap_start - top_index - 1;
    let top_row = &rows[top_index];
    let mut windowed = Vec::with_capacity(limit);
    windowed.push(top_row.clone());
    windowed.push(build_frame_elision_row(top_row, hidden_rows));
    windowed.extend_from_slice(&rows[recap_start..]);
    windowed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rows::{RowFrame, Span, Tone};

    fn rows(count: usize) -> Vec<Row> {
        (0..count)
            .map(|index| Row {
                key: format!("row-{index}"),
                spans: vec![Span::plain(format!("line {index}"))],
                frame: None,
            })
            .collect()
    }

    const CARD_WIDTH: usize = 32;

    fn card(id: &str, content_rows: usize) -> Vec<Row> {
        let fill = |body: &str, right: &str| {
            let used = body.chars().count() + right.chars().count();
            format!(
                "{body}{}{right}",
                "\u{2500}".repeat(CARD_WIDTH.saturating_sub(used))
            )
        };
        let boxed = |body: &str| {
            let padded = format!("{body:<width$}\u{2502}", width = CARD_WIDTH - 2);
            padded.chars().take(CARD_WIDTH).collect::<String>()
        };
        let framed = |key: String, text: String, role: FrameRole| Row {
            key,
            spans: vec![Span::toned(text, Tone::Accent)],
            frame: Some(RowFrame {
                id: id.to_string(),
                role,
            }),
        };
        let mut built = vec![framed(
            format!("{id}-top"),
            fill(&format!("\u{256d}\u{2500}\u{2500} {id} "), "\u{256e}"),
            FrameRole::Top,
        )];
        for index in 0..content_rows {
            built.push(framed(
                format!("{id}-content-{index}"),
                boxed(&format!("\u{2502} body {index}")),
                FrameRole::Content,
            ));
        }
        built.push(framed(
            format!("{id}-bottom"),
            fill("\u{2570}", "\u{256f}"),
            FrameRole::Bottom,
        ));
        built
    }

    fn keys(rows: &[Row]) -> Vec<&str> {
        rows.iter().map(|row| row.key.as_str()).collect()
    }

    fn text(row: &Row) -> String {
        row.spans.iter().map(|span| span.text.as_str()).collect()
    }

    #[test]
    fn returns_the_same_rows_when_the_live_rows_fit_the_window() {
        let input = rows(5);
        assert_eq!(window_live_rows(&input, 5.0), input);
        assert_eq!(window_live_rows(&input, 8.0), input);
    }

    #[test]
    fn keeps_only_the_last_max_rows_when_the_live_turn_is_taller_than_the_window() {
        let input = rows(10);
        let windowed = window_live_rows(&input, 4.0);
        assert_eq!(keys(&windowed), ["row-6", "row-7", "row-8", "row-9"]);
    }

    #[test]
    fn treats_a_non_positive_or_fractional_window_as_a_floored_non_negative_row_budget() {
        let input = rows(3);
        assert!(window_live_rows(&input, 0.0).is_empty());
        assert!(window_live_rows(&input, -2.0).is_empty());
        assert_eq!(keys(&window_live_rows(&input, 2.9)), ["row-1", "row-2"]);
    }

    #[test]
    fn exposes_a_one_row_safety_margin_for_composer_measurement_drift() {
        assert_eq!(LIVE_WINDOW_SAFETY_ROWS, 1);
    }

    #[test]
    fn re_caps_a_card_the_window_cuts_open_instead_of_emitting_a_headless_box() {
        let mut input = rows(3);
        input.extend(card("plan", 20));
        let windowed = window_live_rows(&input, 8.0);

        assert_eq!(windowed.len(), 8);
        assert_eq!(windowed[0].key, "plan-top");
        assert_eq!(
            windowed[0].frame.as_ref().map(|frame| frame.role),
            Some(FrameRole::Top)
        );
        let elision = text(&windowed[1]);
        assert!(elision.contains("\u{22ef} 15 rows hidden"), "{elision}");
        assert_eq!(elision.chars().count(), CARD_WIDTH);
        assert_eq!(
            keys(&windowed[2..]),
            [
                "plan-content-15",
                "plan-content-16",
                "plan-content-17",
                "plan-content-18",
                "plan-content-19",
                "plan-bottom",
            ]
        );
    }

    #[test]
    fn reports_the_number_of_card_rows_dropped_by_the_re_cap() {
        let windowed = window_live_rows(&card("plan", 20), 8.0);
        assert!(text(&windowed[1]).contains("\u{22ef} 15 rows hidden"));
    }

    #[test]
    fn leaves_a_clean_cut_between_cards_alone() {
        let mut input = card("first", 2);
        input.extend(card("second", 2));
        let windowed = window_live_rows(&input, 4.0);
        assert_eq!(
            keys(&windowed),
            [
                "second-top",
                "second-content-0",
                "second-content-1",
                "second-bottom"
            ]
        );
    }

    #[test]
    fn falls_back_to_a_plain_slice_when_the_budget_cannot_pay_for_a_re_cap() {
        let windowed = window_live_rows(&card("plan", 20), 3.0);
        assert_eq!(
            keys(&windowed),
            ["plan-content-18", "plan-content-19", "plan-bottom"]
        );
    }

    #[test]
    fn leaves_unframed_live_rows_on_the_plain_slice_path() {
        let windowed = window_live_rows(&rows(10), 4.0);
        assert_eq!(keys(&windowed), ["row-6", "row-7", "row-8", "row-9"]);
    }

    #[test]
    fn aligns_the_re_cap_row_with_a_card_that_carries_outer_padding() {
        let padded: Vec<Row> = card("plan", 12)
            .into_iter()
            .map(|mut row| {
                let mut spans = vec![Span::plain(" ")];
                spans.extend(row.spans);
                spans.push(Span::plain(" "));
                row.spans = spans;
                row
            })
            .collect();
        let windowed = window_live_rows(&padded, 6.0);
        let corner = |row: &Row, glyph: char| text(row).chars().position(|c| c == glyph);
        assert_eq!(
            corner(&windowed[1], '\u{2502}'),
            corner(&windowed[0], '\u{256d}')
        );
        assert_eq!(
            text(&windowed[1]).chars().count(),
            text(&windowed[0]).chars().count()
        );
    }
}

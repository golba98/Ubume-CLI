//! The scroll window of the list pickers (selection, resume, provider and model pickers):
//! which rows of a long list are visible for a row budget.
//!
//! Callers keep the returned `start` as their scroll offset and pass it back on the next draw,
//! so the window only moves when the selection leaves it and resizes feel like scrolling one
//! list instead of jumping between pages. Every input is sanitized (non-finite values become
//! 0, fractions are floored), so a transient bad measurement cannot produce a negative window.

/// What the window is computed from. The fields are numbers as the reference receives them,
/// so a fractional or non-finite measurement is handled the same way;
/// [`PickerViewportOptions::new`] builds one from counts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PickerViewportOptions {
    /// The number of list items.
    pub item_count: f64,
    /// The wanted selection; clamped into range and echoed back.
    pub selected_index: f64,
    /// Rows the picker may use in total, including its chrome.
    pub available_rows: f64,
    /// Rows taken by the title, footer and the like; the list gets the rest (at least one
    /// row when it is not empty).
    pub chrome_rows: f64,
    /// The previous `start`, so the window only moves when the selection leaves it. `None`
    /// is 0.
    pub scroll_offset: Option<f64>,
}

impl PickerViewportOptions {
    /// Options from counts and indexes.
    pub fn new(
        item_count: usize,
        selected_index: usize,
        available_rows: usize,
        chrome_rows: usize,
        scroll_offset: usize,
    ) -> PickerViewportOptions {
        PickerViewportOptions {
            item_count: item_count as f64,
            selected_index: selected_index as f64,
            available_rows: available_rows as f64,
            chrome_rows: chrome_rows as f64,
            scroll_offset: Some(scroll_offset as f64),
        }
    }
}

/// The visible window `[start, end)` and the counts for "N more" indicators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PickerViewport {
    /// The first visible item; keep it as the next scroll offset.
    pub start: usize,
    /// One past the last visible item.
    pub end: usize,
    /// How many items fit; 0 for an empty list.
    pub capacity: usize,
    /// The selection, clamped into the list (0 when it is empty).
    pub selected_index: usize,
    /// Whether the list is longer than the window.
    pub has_overflow: bool,
    /// Items above the window.
    pub hidden_above: usize,
    /// Items below the window.
    pub hidden_below: usize,
}

/// `value` floored, or 0 when it is not finite.
fn safe_integer(value: f64) -> f64 {
    if value.is_finite() {
        value.floor()
    } else {
        0.0
    }
}

/// A non-negative whole number as an index.
fn index(value: f64) -> usize {
    value as usize
}

/// Builds a continuous list window from the rows left to the picker body. The previous offset
/// is kept when possible, then moved only far enough to keep the selection visible.
pub fn calculate_responsive_picker_viewport(options: PickerViewportOptions) -> PickerViewport {
    let count = safe_integer(options.item_count).max(0.0);
    let rows = safe_integer(options.available_rows).max(0.0);
    let chrome = safe_integer(options.chrome_rows).max(0.0);
    let capacity = if count == 0.0 {
        0.0
    } else {
        (rows - chrome).max(1.0)
    };
    let selected = if count == 0.0 {
        0.0
    } else {
        (count - 1.0)
            .min(safe_integer(options.selected_index))
            .max(0.0)
    };
    let max_start = (count - capacity).max(0.0);
    let mut start = max_start
        .min(safe_integer(options.scroll_offset.unwrap_or(0.0)))
        .max(0.0);
    if selected < start {
        start = selected;
    } else if selected >= start + capacity {
        start = selected - capacity + 1.0;
    }
    start = max_start.min(start).max(0.0);
    let end = count.min(start + capacity);
    PickerViewport {
        start: index(start),
        end: index(end),
        capacity: index(capacity),
        selected_index: index(selected),
        has_overflow: count > capacity,
        hidden_above: index(start),
        hidden_below: index(count - end),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn viewport(
        item_count: f64,
        selected_index: f64,
        available_rows: f64,
        chrome_rows: f64,
        scroll_offset: Option<f64>,
    ) -> PickerViewport {
        calculate_responsive_picker_viewport(PickerViewportOptions {
            item_count,
            selected_index,
            available_rows,
            chrome_rows,
            scroll_offset,
        })
    }

    // The colocated reference tests, `responsivePickerViewport.test.ts`.

    #[test]
    fn shows_every_item_when_the_list_fits_the_calculated_body_rows() {
        let viewport = viewport(5.0, 0.0, 8.0, 1.0, None);
        assert_eq!((viewport.start, viewport.end), (0, 5));
        assert!(!viewport.has_overflow);
        assert!(viewport.capacity > 3);
    }

    #[test]
    fn uses_additional_rows_on_larger_terminals() {
        let normal = viewport(24.0, 0.0, 8.0, 1.0, None);
        let large = viewport(24.0, 0.0, 24.0, 1.0, None);
        assert!(large.capacity > normal.capacity);
    }

    #[test]
    fn scrolls_continuously_just_enough_to_keep_selection_visible() {
        let viewport = viewport(24.0, 8.0, 8.0, 1.0, Some(0.0));
        assert_eq!((viewport.start, viewport.end), (2, 9));
        assert_eq!(viewport.selected_index, 8);
    }

    #[test]
    fn clamps_offset_and_selection_after_a_runtime_resize_or_data_change() {
        let viewport = viewport(5.0, 99.0, 2.0, 8.0, Some(99.0));
        assert_eq!((viewport.start, viewport.end), (4, 5));
        assert_eq!(viewport.selected_index, 4);
        assert_eq!(viewport.capacity, 1);
    }

    #[test]
    fn retains_a_valid_visible_selection_through_160x40_100x22_and_80x20_budgets() {
        let large = viewport(24.0, 18.0, 24.0, 3.0, None);
        let normal = viewport(24.0, 18.0, 8.0, 1.0, Some(large.start as f64));
        let compact = viewport(24.0, 18.0, 6.0, 1.0, Some(normal.start as f64));
        for viewport in [large, normal, compact] {
            assert!(
                viewport.selected_index >= viewport.start && viewport.selected_index < viewport.end
            );
        }
        assert!(large.capacity > normal.capacity && normal.capacity > compact.capacity);
    }

    #[test]
    fn handles_empty_and_invalid_dimensions_without_negative_values() {
        let viewport = viewport(0.0, 4.0, f64::NAN, 20.0, Some(-10.0));
        assert_eq!((viewport.start, viewport.end, viewport.capacity), (0, 0, 0));
    }

    #[test]
    fn counts_build_the_same_options() {
        assert_eq!(
            PickerViewportOptions::new(3, 1, 8, 2, 0),
            PickerViewportOptions {
                item_count: 3.0,
                selected_index: 1.0,
                available_rows: 8.0,
                chrome_rows: 2.0,
                scroll_offset: Some(0.0),
            }
        );
    }
}

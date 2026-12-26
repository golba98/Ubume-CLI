//! Reverse incremental history search (Ctrl+R) for the composer, as a pure transition.
//!
//! While a search is open, every key goes to this transition instead of normal editing. The
//! composer stores the [`HistorySearchState`], previews the matching history entry in the
//! draft, and restores the original draft if the search is cancelled.

use crate::input::input_buffer::search_history;

use super::composer_keymap::Key;

/// An open search: the query typed so far and how many newer matches to skip.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HistorySearchState {
    /// The query typed so far.
    pub query: String,
    /// How many matches to skip.
    pub offset: usize,
}

/// What one key does to an open search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistorySearchStep {
    /// Esc: close the search and put back the draft from before it opened.
    Cancel,
    /// Enter: close the search and keep the previewed entry as the draft.
    Accept,
    /// The query or offset changed; `found` is the entry to preview, if any.
    Update {
        /// The new search state.
        state: HistorySearchState,
        /// The matching history entry.
        found: Option<String>,
    },
    /// A key with no meaning inside the search (another Ctrl chord, for example).
    Ignore,
}

/// Applies one key to an open history search.
///
/// Ctrl+R steps to the next older match for the same query. Backspace removes one code point
/// (so an emoji is not split) and restarts from the newest match. Any other plain input
/// extends the query and also restarts from the newest match.
pub fn step_history_search<S: AsRef<str>>(
    state: &HistorySearchState,
    input: &str,
    key: &Key,
    history: &[S],
) -> HistorySearchStep {
    if key.escape {
        return HistorySearchStep::Cancel;
    }
    if key.return_key {
        return HistorySearchStep::Accept;
    }

    let mut query = state.query.clone();
    let mut offset = 0;
    if key.ctrl && input == "r" {
        offset = state.offset + 1;
    } else if key.backspace {
        query.pop();
    } else if !key.ctrl && !key.meta && !input.is_empty() {
        query.push_str(input);
    } else {
        return HistorySearchStep::Ignore;
    }

    let found = search_history(history, &query, offset).map(str::to_string);
    HistorySearchStep::Update {
        state: HistorySearchState { query, offset },
        found,
    }
}

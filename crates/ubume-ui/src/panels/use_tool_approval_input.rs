//! Keyboard handling for the mounted tool approval prompt. Showing the prompt grants it the
//! keyboard outright: focus changes elsewhere never disable its keys or let them through to
//! the composer. Ctrl+C and settling the request stay with the application.

use ubume_core::providers::types::{ToolApprovalAction, ToolApprovalSelection};
use ubume_term::input::Key;

/// The scrollable details area, as last drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApprovalDetailsScroll {
    /// The first details row shown.
    pub offset: usize,
    /// The largest useful offset.
    pub max_offset: usize,
    /// How many details rows are shown.
    pub rows: usize,
}

/// What the prompt showed when the key arrived.
#[derive(Debug, Clone, Copy)]
pub struct ToolApprovalInputParams<'a> {
    /// The identity answers to this request carry.
    pub request_id: &'a str,
    /// The choices on offer, in order.
    pub options: &'a [ToolApprovalAction],
    /// The index of the highlighted choice.
    pub selected: usize,
    /// The details area.
    pub details: ApprovalDetailsScroll,
}

/// What a key asks the prompt to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolApprovalInputEvent {
    /// Highlight the choice at this index.
    Navigate(usize),
    /// Scroll the details area to this offset.
    Scroll(usize),
    /// Answer the request. A `None` action takes the provider's safe path of denying.
    Select(ToolApprovalSelection),
}

/// Remembers which request has been answered, so a burst of keys answers it at most once.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolApprovalInput {
    submitted: Option<String>,
}

impl ToolApprovalInput {
    /// Whether the request with this identity has been answered from this prompt.
    pub fn has_answered(&self, request_id: &str) -> bool {
        self.submitted.as_deref() == Some(request_id)
    }

    fn send(
        &mut self,
        request_id: &str,
        action_id: Option<String>,
    ) -> Option<ToolApprovalInputEvent> {
        if self.has_answered(request_id) {
            return None;
        }
        self.submitted = Some(request_id.to_string());
        Some(ToolApprovalInputEvent::Select(ToolApprovalSelection {
            request_id: request_id.to_string(),
            action_id,
        }))
    }

    /// Handles one key: Esc denies, Page Up/Down and Home/End scroll the details, Up/`k` and
    /// Down/Tab/`j` move the highlight, Return answers with the highlighted choice and a
    /// digit from 1 to 9 answers with that choice. Keys with Ctrl or Meta, and every key
    /// once the request is answered, do nothing.
    pub fn handle(
        &mut self,
        input: &str,
        key: &Key,
        params: &ToolApprovalInputParams<'_>,
    ) -> Option<ToolApprovalInputEvent> {
        if self.has_answered(params.request_id) || key.ctrl || key.meta {
            return None;
        }
        if key.escape {
            return self.send(params.request_id, None);
        }
        let details = params.details;
        if key.page_up || key.page_down || key.home || key.end {
            let next = if key.home {
                0
            } else if key.end {
                details.max_offset as i64
            } else {
                let page = details.rows.saturating_sub(1).max(1) as i64;
                details.offset as i64 + if key.page_up { -page } else { page }
            };
            let clamped = next.min(details.max_offset as i64).max(0) as usize;
            return Some(ToolApprovalInputEvent::Scroll(clamped));
        }
        let up = key.up_arrow || input == "k";
        if up || key.down_arrow || key.tab || input == "j" {
            let last = params.options.len() as i64 - 1;
            let step = if up { -1 } else { 1 };
            let next = (params.selected as i64 + step).min(last).max(0) as usize;
            return Some(ToolApprovalInputEvent::Navigate(next));
        }
        // Ink can deliver repeated Return bytes together. One burst answers at most once.
        if key.return_key || (!input.is_empty() && input.chars().all(|c| c == '\r' || c == '\n')) {
            let id = params
                .options
                .get(params.selected)
                .map(|action| action.id.clone());
            return self.send(params.request_id, id);
        }
        let mut chars = input.chars();
        if let (Some(digit @ '1'..='9'), None) = (chars.next(), chars.next())
            && let Some(picked) = params.options.get(digit as usize - '1' as usize)
        {
            let id = picked.id.clone();
            return self.send(params.request_id, Some(id));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ubume_core::providers::types::ToolApprovalDecision;
    use ubume_term::input::parse_input;

    fn options() -> Vec<ToolApprovalAction> {
        ["a", "b", "c"]
            .into_iter()
            .map(|id| ToolApprovalAction {
                id: id.into(),
                label: id.into(),
                decision: ToolApprovalDecision::AllowOnce,
            })
            .collect()
    }

    fn press(
        input: &mut ToolApprovalInput,
        chunk: &str,
        options: &[ToolApprovalAction],
        selected: usize,
    ) -> Option<ToolApprovalInputEvent> {
        let parsed = parse_input(chunk);
        let params = ToolApprovalInputParams {
            request_id: "r",
            options,
            selected,
            details: ApprovalDetailsScroll {
                offset: 2,
                max_offset: 5,
                rows: 3,
            },
        };
        input.handle(&parsed.input, &parsed.key, &params)
    }

    #[test]
    fn navigation_and_scrolling_clamp() {
        let options = options();
        let mut input = ToolApprovalInput::default();
        assert_eq!(
            press(&mut input, "k", &options, 0),
            Some(ToolApprovalInputEvent::Navigate(0))
        );
        assert_eq!(
            press(&mut input, "\t", &options, 2),
            Some(ToolApprovalInputEvent::Navigate(2))
        );
        assert_eq!(
            press(&mut input, "\u{1b}[6~", &options, 0),
            Some(ToolApprovalInputEvent::Scroll(4))
        );
        assert_eq!(
            press(&mut input, "\u{1b}[5~", &options, 0),
            Some(ToolApprovalInputEvent::Scroll(0))
        );
        assert_eq!(
            press(&mut input, "\u{1b}[F", &options, 0),
            Some(ToolApprovalInputEvent::Scroll(5))
        );
        assert_eq!(
            press(&mut input, "j", &[], 0),
            Some(ToolApprovalInputEvent::Navigate(0))
        );
    }

    #[test]
    fn a_request_is_answered_at_most_once() {
        let options = options();
        let mut input = ToolApprovalInput::default();
        assert_eq!(press(&mut input, "4", &options, 0), None);
        assert_eq!(
            press(&mut input, "\r\r", &options, 1),
            Some(ToolApprovalInputEvent::Select(ToolApprovalSelection {
                request_id: "r".into(),
                action_id: Some("b".into()),
            }))
        );
        assert!(input.has_answered("r"));
        assert_eq!(press(&mut input, "\u{1b}", &options, 0), None);
    }

    #[test]
    fn escape_and_an_empty_menu_deny() {
        let mut input = ToolApprovalInput::default();
        assert_eq!(
            press(&mut input, "\r", &[], 0),
            Some(ToolApprovalInputEvent::Select(ToolApprovalSelection {
                request_id: "r".into(),
                action_id: None,
            }))
        );
    }
}

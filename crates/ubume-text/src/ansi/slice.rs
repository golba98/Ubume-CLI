//! A port of slice-ansi 9.0.0.

use super::token::{Fragment, Hyperlink, Token, tokenize};

/// Active styles keyed by closing code, in insertion order (a JavaScript `Map`).
type Styles = Vec<(String, String)>;

fn remove_style(styles: &mut Styles, end_code: &str) {
    styles.retain(|(key, _)| key != end_code);
}

fn apply_fragments(styles: &mut Styles, fragments: &[Fragment]) {
    for fragment in fragments {
        match fragment {
            Fragment::Reset => styles.clear(),
            Fragment::End { end_code } => remove_style(styles, end_code),
            Fragment::Start { code, end_code } => {
                remove_style(styles, end_code);
                styles.push((end_code.clone(), code.clone()));
            }
        }
    }
}

/// Past the end, an SGR code is kept only when it closes something and opens nothing.
fn should_include_sgr_after_end(fragments: &[Fragment], styles: &Styles) -> bool {
    let mut has_start = false;
    let mut closes = false;
    for fragment in fragments {
        match fragment {
            Fragment::Start { .. } => has_start = true,
            Fragment::Reset => closes |= !styles.is_empty(),
            Fragment::End { end_code } => closes |= styles.iter().any(|(key, _)| key == end_code),
        }
    }
    closes && !has_start
}

#[derive(Default)]
struct State {
    styles: Styles,
    hyperlink: Option<Hyperlink>,
    hyperlink_has_visible_text: bool,
    hyperlink_output_index: Option<usize>,
    pending_sgr_output_index: Option<usize>,
    pending_sgr_styles: Option<Styles>,
    position: usize,
    out: String,
    include: bool,
}

impl State {
    /// Drops a hyperlink that was opened in the output but never got visible text.
    fn discard_pending_hyperlink(&mut self) {
        if let (Some(link), false, Some(index)) = (
            &self.hyperlink,
            self.hyperlink_has_visible_text,
            self.hyperlink_output_index,
        ) {
            let length = link.code.len();
            self.out.replace_range(index..index + length, "");
            if let Some(pending) = self.pending_sgr_output_index
                && pending > index
            {
                self.pending_sgr_output_index = Some(pending - length);
            }
        }
        self.hyperlink = None;
        self.hyperlink_has_visible_text = false;
        self.hyperlink_output_index = None;
    }

    fn apply_sgr(&mut self, code: &str, fragments: &[Fragment], past_end: bool) {
        if past_end && !should_include_sgr_after_end(fragments, &self.styles) {
            return;
        }
        let has_start = fragments
            .iter()
            .any(|fragment| matches!(fragment, Fragment::Start { .. }));
        if self.include && has_start && self.pending_sgr_output_index.is_none() {
            self.pending_sgr_output_index = Some(self.out.len());
            self.pending_sgr_styles = Some(self.styles.clone());
        }
        apply_fragments(&mut self.styles, fragments);
        if self.include {
            self.out.push_str(code);
        }
    }

    fn apply_hyperlink(&mut self, link: &Hyperlink, past_end: bool) {
        if past_end && (link.open || self.hyperlink.is_none()) {
            return;
        }
        if link.open {
            self.hyperlink = Some(link.clone());
            self.hyperlink_has_visible_text = false;
            self.hyperlink_output_index = self.include.then_some(self.out.len());
        } else {
            if self.include && self.hyperlink.is_some() && !self.hyperlink_has_visible_text {
                self.discard_pending_hyperlink();
                return;
            }
            self.hyperlink = None;
            self.hyperlink_has_visible_text = false;
            self.hyperlink_output_index = None;
        }
        if self.include {
            self.out.push_str(&link.code);
        }
    }

    fn apply_character(&mut self, value: &str, width: usize, continuation: bool, start: usize) {
        if !self.include && self.position >= start && !continuation {
            self.include = true;
            self.out = self.styles.iter().map(|(_, code)| code.as_str()).collect();
            if let Some(link) = &self.hyperlink {
                self.hyperlink_output_index = Some(self.out.len());
                self.out.push_str(&link.code);
            }
        }
        if self.include {
            self.out.push_str(value);
            self.pending_sgr_output_index = None;
            self.pending_sgr_styles = None;
            if self.hyperlink.is_some() {
                self.hyperlink_has_visible_text = true;
            }
        }
        self.position += width;
    }
}

/// `sliceAnsi(text, start, end)`: the visible columns `start..end`, with the styles and
/// hyperlink active at the cut reopened at the start and closed at the end.
pub fn slice(text: &str, start: usize, end: Option<usize>) -> String {
    let tokens = tokenize(text, end);

    // Whether the next character token after each position continues a grapheme.
    let mut continuation_ahead = vec![false; tokens.len()];
    let mut next_is_continuation = false;
    for (index, token) in tokens.iter().enumerate().rev() {
        continuation_ahead[index] = next_is_continuation;
        if let Token::Character { continuation, .. } = token {
            next_is_continuation = *continuation;
        }
    }

    let mut state = State::default();
    for (index, token) in tokens.iter().enumerate() {
        let character = match token {
            Token::Character {
                width,
                continuation,
                ..
            } => Some((*width, *continuation)),
            _ => None,
        };
        let mut past_end = end.is_some_and(|end| {
            state.position >= end
                || character.is_some_and(|(width, continuation)| {
                    !continuation && state.position + width > end
                })
        });
        if past_end && character.is_none() && continuation_ahead[index] {
            past_end = false;
        }

        if past_end && character.is_some_and(|(_, continuation)| !continuation) {
            if state.hyperlink.is_some() && !state.hyperlink_has_visible_text {
                state.discard_pending_hyperlink();
            }
            if let Some(pending) = state.pending_sgr_output_index.take() {
                state.out.truncate(pending);
                state.styles = state.pending_sgr_styles.take().unwrap_or_default();
            }
            break;
        }

        match token {
            Token::Sgr { code, fragments } => state.apply_sgr(code, fragments, past_end),
            Token::Hyperlink(link) => state.apply_hyperlink(link, past_end),
            Token::Control { code } => {
                if !past_end && state.include {
                    state.out.push_str(code);
                }
            }
            Token::Character {
                value,
                width,
                continuation,
            } => {
                state.apply_character(value, *width, *continuation, start);
            }
        }
    }

    if !state.include {
        return String::new();
    }
    if let Some(link) = &state.hyperlink {
        state.out.push_str(link.close_prefix);
        state.out.push_str(link.terminator);
    }
    // Disable the styles still active at the end.
    for (end_code, _) in state.styles.iter().rev() {
        state.out.push_str(end_code);
    }
    state.out
}

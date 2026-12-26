//! Ink's `sanitizeAnsi`: keeps SGR sequences and OSC strings in text, drops every other
//! escape or control sequence and C1 control, and drops the rest of the text from the first
//! malformed sequence on.

const BEL: char = '\u{07}';
const ESC: char = '\u{1B}';
const ST: char = '\u{9C}';
const CSI: char = '\u{9B}';

fn is_csi_parameter(c: char) -> bool {
    ('\u{30}'..='\u{3F}').contains(&c)
}

fn is_csi_intermediate(c: char) -> bool {
    ('\u{20}'..='\u{2F}').contains(&c)
}

fn is_csi_final(c: char) -> bool {
    ('\u{40}'..='\u{7E}').contains(&c)
}

fn is_escape_final(c: char) -> bool {
    ('\u{30}'..='\u{7E}').contains(&c)
}

fn is_c1(c: char) -> bool {
    ('\u{80}'..='\u{9F}').contains(&c)
}

/// What a token is, for deciding whether it survives.
enum Kind {
    Text,
    Keep,
    Drop,
}

struct Csi {
    end: usize,
    parameters_are_sgr: bool,
    no_intermediates: bool,
    final_m: bool,
}

fn read_csi(chars: &[char], from: usize) -> Option<Csi> {
    let mut index = from;
    while index < chars.len() && is_csi_parameter(chars[index]) {
        index += 1;
    }
    let parameters_are_sgr = chars[from..index]
        .iter()
        .all(|c| c.is_ascii_digit() || *c == ':' || *c == ';');
    let intermediate_start = index;
    while index < chars.len() && is_csi_intermediate(chars[index]) {
        index += 1;
    }
    let no_intermediates = index == intermediate_start;
    let final_character = *chars.get(index)?;
    if !is_csi_final(final_character) {
        return None;
    }
    Some(Csi {
        end: index + 1,
        parameters_are_sgr,
        no_intermediates,
        final_m: final_character == 'm',
    })
}

fn control_string_terminator(chars: &[char], from: usize, allow_bel: bool) -> Option<usize> {
    let mut index = from;
    while index < chars.len() {
        let c = chars[index];
        if allow_bel && c == BEL {
            return Some(index + 1);
        }
        if c == ST {
            return Some(index + 1);
        }
        if c == ESC {
            match chars.get(index + 1) {
                Some(&ESC) => {
                    index += 2;
                    continue;
                }
                Some(&'\\') => return Some(index + 2),
                _ => {}
            }
        }
        index += 1;
    }
    None
}

/// Control strings opened by `ESC x`: whether it is an OSC (kept) and whether BEL ends it.
fn escape_control_string(c: char) -> Option<(bool, bool)> {
    match c {
        ']' => Some((true, true)),
        'P' | '^' | '_' | 'X' => Some((false, false)),
        _ => None,
    }
}

fn c1_control_string(c: char) -> Option<(bool, bool)> {
    match c {
        '\u{9D}' => Some((true, true)),
        '\u{90}' | '\u{9E}' | '\u{9F}' | '\u{98}' => Some((false, false)),
        _ => None,
    }
}

/// `sanitizeAnsi(text)`.
pub(crate) fn sanitize_ansi(text: &str) -> String {
    if !text.contains(ESC) && !text.chars().any(is_c1) {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut text_start = 0;
    let mut index = 0;
    let push = |out: &mut String, from: usize, to: usize, kind: Kind| {
        if matches!(kind, Kind::Text | Kind::Keep) {
            out.extend(&chars[from..to]);
        }
    };
    while index < chars.len() {
        let c = chars[index];
        if c == ESC {
            let Some(&following) = chars.get(index + 1) else {
                push(&mut out, text_start, index, Kind::Text);
                return out;
            };
            if following == '[' {
                let Some(csi) = read_csi(&chars, index + 2) else {
                    push(&mut out, text_start, index, Kind::Text);
                    return out;
                };
                push(&mut out, text_start, index, Kind::Text);
                let keep = csi.final_m && csi.no_intermediates && csi.parameters_are_sgr;
                push(
                    &mut out,
                    index,
                    csi.end,
                    if keep { Kind::Keep } else { Kind::Drop },
                );
                index = csi.end;
                text_start = index;
                continue;
            }
            if let Some((is_osc, allow_bel)) = escape_control_string(following) {
                let Some(end) = control_string_terminator(&chars, index + 2, allow_bel) else {
                    push(&mut out, text_start, index, Kind::Text);
                    return out;
                };
                push(&mut out, text_start, index, Kind::Text);
                push(
                    &mut out,
                    index,
                    end,
                    if is_osc { Kind::Keep } else { Kind::Drop },
                );
                index = end;
                text_start = index;
                continue;
            }
            // `ESC` intermediates* final.
            let mut cursor = index + 1;
            while cursor < chars.len() && is_csi_intermediate(chars[cursor]) {
                cursor += 1;
            }
            let has_final = chars.get(cursor).is_some_and(|c| is_escape_final(*c));
            if !has_final {
                if is_csi_intermediate(following) {
                    push(&mut out, text_start, index, Kind::Text);
                    return out;
                }
                push(&mut out, text_start, index, Kind::Text);
                index += 1;
                text_start = index;
                continue;
            }
            push(&mut out, text_start, index, Kind::Text);
            index = cursor + 1;
            text_start = index;
            continue;
        }
        if c == CSI {
            let Some(csi) = read_csi(&chars, index + 1) else {
                push(&mut out, text_start, index, Kind::Text);
                return out;
            };
            push(&mut out, text_start, index, Kind::Text);
            let keep = csi.final_m && csi.no_intermediates && csi.parameters_are_sgr;
            push(
                &mut out,
                index,
                csi.end,
                if keep { Kind::Keep } else { Kind::Drop },
            );
            index = csi.end;
            text_start = index;
            continue;
        }
        if let Some((is_osc, allow_bel)) = c1_control_string(c) {
            let Some(end) = control_string_terminator(&chars, index + 1, allow_bel) else {
                push(&mut out, text_start, index, Kind::Text);
                return out;
            };
            push(&mut out, text_start, index, Kind::Text);
            push(
                &mut out,
                index,
                end,
                if is_osc { Kind::Keep } else { Kind::Drop },
            );
            index = end;
            text_start = index;
            continue;
        }
        if c == ST || is_c1(c) {
            push(&mut out, text_start, index, Kind::Text);
            index += 1;
            text_start = index;
            continue;
        }
        index += 1;
    }
    push(&mut out, text_start, chars.len(), Kind::Text);
    out
}

#[cfg(test)]
mod tests {
    use super::sanitize_ansi;

    #[test]
    fn keeps_sgr_and_osc_and_drops_the_rest() {
        assert_eq!(sanitize_ansi("plain"), "plain");
        assert_eq!(
            sanitize_ansi("a\u{1B}[31mb\u{1B}[0m"),
            "a\u{1B}[31mb\u{1B}[0m"
        );
        assert_eq!(sanitize_ansi("a\u{1B}[2Kb"), "ab");
        assert_eq!(sanitize_ansi("a\u{1B}[?25lb"), "ab");
        assert_eq!(sanitize_ansi("a\u{85}b"), "ab");
        assert_eq!(sanitize_ansi("a\u{1B}]8;;x\u{07}b"), "a\u{1B}]8;;x\u{07}b");
        assert_eq!(sanitize_ansi("a\u{1B}Pq\u{1B}\\b"), "ab");
    }

    #[test]
    fn malformed_sequences_drop_the_rest() {
        assert_eq!(sanitize_ansi("ab\u{1B}"), "ab");
        assert_eq!(sanitize_ansi("ab\u{1B}[12"), "ab");
        assert_eq!(sanitize_ansi("ab\u{1B}]title"), "ab");
        assert_eq!(sanitize_ansi("ab\u{1B} "), "ab");
        assert_eq!(sanitize_ansi("a\u{1B}\u{01}b"), "a\u{01}b");
        assert_eq!(sanitize_ansi("a\u{1B}7b"), "ab");
    }
}

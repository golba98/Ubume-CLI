//! Terminal column width. A port of string-width 8.2.0 and of `getTextWidth` in the
//! reference's `src/core/shared/text.ts`, driven by tables generated from the reference runtime.

use unicode_segmentation::UnicodeSegmentation;

use crate::ansi;
use crate::js;
use crate::tables::{
    EMOJI_PRESENTATION, EXTENDED_PICTOGRAPHIC, RGI_FLAGS, RGI_MODIFIER_BASE, RGI_SINGLE, RGI_TAGS,
    RGI_WITH_VS16, WIDE, ZERO_WIDTH,
};

const ZWJ: char = '\u{200D}';
const VS16: char = '\u{FE0F}';
const KEYCAP: char = '\u{20E3}';
const REGIONAL_A: u32 = 0x1F1E6;
const BLACK_FLAG: char = '\u{1F3F4}';
const CANCEL_TAG: char = '\u{E007F}';

fn in_ranges(table: &[(u32, u32)], scalar: char) -> bool {
    let cp = scalar as u32;
    table
        .binary_search_by(|&(start, end)| {
            if cp < start {
                std::cmp::Ordering::Greater
            } else if cp > end {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// Default-ignorable, control, format and mark scalars: never visible on their own.
pub(crate) fn is_zero_width_scalar(scalar: char) -> bool {
    in_ranges(ZERO_WIDTH, scalar)
}

/// East Asian Wide or Fullwidth (`isFullwidthCodePoint` in is-fullwidth-code-point 5.1.0).
pub(crate) fn is_wide_scalar(scalar: char) -> bool {
    in_ranges(WIDE, scalar)
}

/// Scalars with the `Emoji_Presentation` property.
pub(crate) fn is_emoji_presentation(scalar: char) -> bool {
    in_ranges(EMOJI_PRESENTATION, scalar)
}

fn east_asian_width(scalar: char) -> usize {
    if is_wide_scalar(scalar) { 2 } else { 1 }
}

fn is_keycap_base(scalar: char) -> bool {
    scalar.is_ascii_digit() || scalar == '#' || scalar == '*'
}

fn is_modifier(scalar: char) -> bool {
    ('\u{1F3FB}'..='\u{1F3FF}').contains(&scalar)
}

/// Whether the whole cluster is one RGI emoji that contains no zero-width joiner.
/// Joiner sequences are covered by [`is_double_width_non_rgi`], whose rule accepts every RGI one.
fn is_rgi_emoji(segment: &str) -> bool {
    let mut scalars = segment.chars();
    let Some(first) = scalars.next() else {
        return false;
    };
    let Some(second) = scalars.next() else {
        return in_ranges(RGI_SINGLE, first);
    };
    let Some(third) = scalars.next() else {
        if second == VS16 {
            return in_ranges(RGI_WITH_VS16, first);
        }
        if is_modifier(second) {
            return in_ranges(RGI_MODIFIER_BASE, first);
        }
        let (a, b) = (
            (first as u32).wrapping_sub(REGIONAL_A),
            (second as u32).wrapping_sub(REGIONAL_A),
        );
        return a < 26 && b < 26 && RGI_FLAGS[a as usize] & (1 << b) != 0;
    };
    if scalars.clone().next().is_none() {
        return is_keycap_base(first) && second == VS16 && third == KEYCAP;
    }
    if first != BLACK_FLAG || !segment.ends_with(CANCEL_TAG) {
        return false;
    }
    let mut letters = String::new();
    for tag in segment.chars().skip(1) {
        if tag == CANCEL_TAG {
            break;
        }
        let Some(ascii) = (tag as u32).checked_sub(0xE0000).and_then(char::from_u32) else {
            return false;
        };
        letters.push(ascii);
    }
    segment.chars().count() == letters.chars().count() + 2 && RGI_TAGS.contains(&letters.as_str())
}

/// Minimally-qualified and unqualified emoji clusters that terminals still draw two columns wide.
fn is_double_width_non_rgi(segment: &str) -> bool {
    if js::utf16_len(segment) > 50 {
        return false;
    }
    let mut scalars = segment.chars();
    if let (Some(base), Some(KEYCAP), None) = (scalars.next(), scalars.next(), scalars.next())
        && is_keycap_base(base)
    {
        return true;
    }
    segment.contains(ZWJ)
        && segment
            .chars()
            .filter(|scalar| in_ranges(EXTENDED_PICTOGRAPHIC, *scalar))
            .take(2)
            .count()
            >= 2
}

/// Width of text that contains no ANSI sequences.
fn plain_width(text: &str) -> usize {
    if text.bytes().all(|byte| (0x20..=0x7E).contains(&byte)) {
        return text.len();
    }
    let mut width = 0;
    for segment in text.graphemes(true) {
        if segment.chars().all(is_zero_width_scalar) {
            continue;
        }
        if is_rgi_emoji(segment) || is_double_width_non_rgi(segment) {
            width += 2;
            continue;
        }
        if let Some(base) = segment
            .chars()
            .find(|scalar| !is_zero_width_scalar(*scalar))
        {
            width += east_asian_width(base);
        }
        // Trailing halfwidth and fullwidth forms (dakuten, handakuten, prolonged sound mark).
        for scalar in segment.chars().skip(1) {
            if ('\u{FF00}'..='\u{FFEF}').contains(&scalar) {
                width += east_asian_width(scalar);
            }
        }
    }
    width
}

/// `stringWidth(text)`: columns occupied, ignoring ANSI escape sequences.
pub fn string_width(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    if text.contains('\u{1B}') || text.contains('\u{9B}') {
        return plain_width(&ansi::strip(text));
    }
    plain_width(text)
}

fn is_common_single_width(scalar: char) -> bool {
    matches!(scalar, '\u{20}'..='\u{7E}' | '\u{2500}'..='\u{259F}' | '\u{27E6}'..='\u{27EF}')
}

/// `getTextWidth(text)`: the width every layout decision uses. Box drawing, block elements and
/// mathematical brackets are always one column.
pub fn width(text: &str) -> usize {
    let mut count = 0;
    for scalar in text.chars() {
        if !is_common_single_width(scalar) {
            return string_width(text);
        }
        count += 1;
    }
    count
}

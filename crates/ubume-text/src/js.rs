//! JavaScript semantics that leak into Ubume's output and files. Use these wherever the
//! reference relies on `Number::toString`, `toFixed`, `Math.round`, `String.length`,
//! `String.slice`, `trim` or `\s`.

/// `text.length`: UTF-16 code units.
pub fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// Byte index of the scalar that starts at or after UTF-16 offset `units`.
///
/// When `units` falls inside a surrogate pair the pair is excluded, which drops the lone
/// surrogate a JavaScript slice would keep. Rust strings cannot hold one.
pub fn byte_index_at_utf16(text: &str, units: usize) -> usize {
    let mut seen = 0;
    for (index, scalar) in text.char_indices() {
        let next = seen + scalar.len_utf16();
        if next > units {
            return index;
        }
        seen = next;
    }
    text.len()
}

/// `text.slice(start, end)` with JavaScript's index rules: offsets are UTF-16 units and a
/// negative offset counts back from the end. A surrogate pair cut by either boundary is
/// dropped whole.
pub fn slice(text: &str, start: i64, end: i64) -> &str {
    let length = utf16_len(text) as i64;
    let resolve = |index: i64| {
        if index < 0 {
            (length + index).max(0)
        } else {
            index.min(length)
        }
    };
    let (start, end) = (resolve(start) as usize, resolve(end) as usize);
    if start >= end {
        return "";
    }
    let mut seen = 0;
    let mut from = None;
    let mut to = text.len();
    for (index, scalar) in text.char_indices() {
        if from.is_none() && seen >= start {
            from = Some(index);
        }
        let next = seen + scalar.len_utf16();
        if next > end {
            to = index;
            break;
        }
        seen = next;
    }
    match from {
        Some(from) if from <= to => &text[from..to],
        _ => "",
    }
}

/// ECMAScript `WhiteSpace` and `LineTerminator`: what `\s` and `trim` treat as whitespace.
pub fn is_whitespace(scalar: char) -> bool {
    matches!(
        scalar,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// `text.trim()`.
pub fn trim(text: &str) -> &str {
    text.trim_matches(is_whitespace)
}

/// `text.trimEnd()`.
pub fn trim_end(text: &str) -> &str {
    text.trim_end_matches(is_whitespace)
}

/// `text.trimStart()`.
pub fn trim_start(text: &str) -> &str {
    text.trim_start_matches(is_whitespace)
}

/// `String(value)` for a number.
pub fn number_to_string(value: f64) -> String {
    ryu_js::Buffer::new().format(value).to_string()
}

/// `Math.round(value)`: nearest integer, ties toward positive infinity. Keeps the sign of zero.
pub fn round(value: f64) -> f64 {
    if !value.is_finite() {
        return value;
    }
    let floor = value.floor();
    let rounded = if value - floor >= 0.5 {
        floor + 1.0
    } else {
        floor
    };
    if rounded == 0.0 {
        rounded.copysign(value)
    } else {
        rounded
    }
}

/// `value.toFixed(digits)`. Exact ties round away from zero, unlike Rust's `{:.N}`.
pub fn to_fixed(value: f64, digits: usize) -> String {
    if value.is_nan() {
        return "NaN".to_string();
    }
    if value.abs() >= 1e21 {
        return number_to_string(value);
    }
    let negative = value < 0.0;
    // A double's decimal expansion is finite: at most 1074 fractional digits. Printing all of
    // them means the digits below are exact, never themselves rounded.
    let exact = format!("{:.1100}", value.abs());
    let (whole, fraction) = exact.split_once('.').unwrap_or((exact.as_str(), ""));
    let mut kept: Vec<u8> = whole.bytes().chain(fraction.bytes().take(digits)).collect();
    let round_up = fraction
        .as_bytes()
        .get(digits)
        .is_some_and(|digit| *digit >= b'5');
    if round_up {
        let mut index = kept.len();
        loop {
            if index == 0 {
                kept.insert(0, b'1');
                break;
            }
            index -= 1;
            if kept[index] == b'9' {
                kept[index] = b'0';
            } else {
                kept[index] += 1;
                break;
            }
        }
    }
    let whole_len = kept.len() - digits;
    let mut out = String::with_capacity(kept.len() + 2);
    if negative {
        out.push('-');
    }
    out.push_str(std::str::from_utf8(&kept[..whole_len]).expect("ASCII digits"));
    if digits > 0 {
        out.push('.');
        out.push_str(std::str::from_utf8(&kept[whole_len..]).expect("ASCII digits"));
    }
    out
}

/// The shortest decimal digits that round-trip `value` (which must be finite and non-negative),
/// as `(digits, point)` where the value is `0.d1d2d3… × 10^point`.
fn shortest_decimal(value: f64) -> (Vec<u8>, i32) {
    let text = number_to_string(value);
    let (mantissa, exponent) = match text.split_once('e') {
        Some((mantissa, exponent)) => (
            mantissa,
            exponent.parse::<i32>().expect("exponent is an integer"),
        ),
        None => (text.as_str(), 0),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let mut digits: Vec<u8> = whole
        .bytes()
        .chain(fraction.bytes())
        .map(|digit| digit - b'0')
        .collect();
    let mut point = whole.len() as i32 + exponent;
    let leading = digits.iter().take_while(|digit| **digit == 0).count();
    digits.drain(..leading);
    point -= leading as i32;
    while digits.last() == Some(&0) {
        digits.pop();
    }
    if digits.is_empty() {
        point = 0;
    }
    (digits, point)
}

/// `value.toLocaleString("en-US")`: grouped thousands and at most three fraction digits.
/// Rounding is half away from zero on the shortest round-trip decimal, as `Intl.NumberFormat` does.
pub fn to_locale_string_en_us(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_string();
    }
    let mut out = String::new();
    if value.is_sign_negative() {
        out.push('-');
    }
    if value.is_infinite() {
        out.push('∞');
        return out;
    }
    let (mut digits, mut point) = shortest_decimal(value.abs());
    // Keep `point + 3` digits: everything before the decimal point plus three after it.
    let keep = point + 3;
    if keep < 0 {
        digits.clear();
    } else if (keep as usize) < digits.len() {
        let round_up = digits[keep as usize] >= 5;
        digits.truncate(keep as usize);
        if round_up {
            let mut index = digits.len();
            loop {
                if index == 0 {
                    digits.insert(0, 1);
                    point += 1;
                    break;
                }
                index -= 1;
                if digits[index] == 9 {
                    digits[index] = 0;
                } else {
                    digits[index] += 1;
                    break;
                }
            }
        }
    }
    let whole_len = point.max(0) as usize;
    let mut whole: Vec<u8> = digits.iter().copied().take(whole_len).collect();
    whole.resize(whole_len, 0);
    if whole.is_empty() {
        whole.push(0);
    }
    let mut fraction: Vec<u8> = Vec::new();
    if point < 0 {
        fraction.resize((-point) as usize, 0);
    }
    fraction.extend(digits.iter().copied().skip(whole_len));
    fraction.truncate(3);
    while fraction.last() == Some(&0) {
        fraction.pop();
    }
    for (index, digit) in whole.iter().enumerate() {
        if index > 0 && (whole.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push((b'0' + digit) as char);
    }
    if !fraction.is_empty() {
        out.push('.');
        out.extend(fraction.iter().map(|digit| (b'0' + digit) as char));
    }
    out
}

thread_local! {
    /// The collator behind [`locale_compare`]. The reference runtime's default locale is
    /// always `en-US`, whatever the environment says, so one collation serves every call.
    static COLLATOR: icu::collator::CollatorBorrowed<'static> = icu::collator::Collator::try_new(
        icu::locale::locale!("en-US").into(),
        icu::collator::options::CollatorOptions::default(),
    )
    .expect("en-US collation data is compiled in");
}

/// `left.localeCompare(right)`: `Equal` where JavaScript returns 0, so comparators chained
/// with `||` in the reference fall through to their next key in the same cases.
pub fn locale_compare(left: &str, right: &str) -> std::cmp::Ordering {
    COLLATOR.with(|collator| collator.compare(left, right))
}

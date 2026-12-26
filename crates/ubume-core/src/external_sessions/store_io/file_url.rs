//! `file:` URLs to paths, as the reference's runtime converts them, and `encodeURI`.
//!
//! The URL is read with the WHATWG rules for the `file` scheme (tabs and line breaks
//! removed, `\` read as `/`, `.` and `..` segments resolved, the Windows drive-letter quirks,
//! `localhost` read as no host). On POSIX a host is refused and the path is percent-decoded,
//! an undecodable result giving the empty path. On Windows a host gives a UNC path and the
//! path must start with a drive letter.

use crate::env::Platform;

fn is_windows_drive_letter(text: &str) -> bool {
    let mut characters = text.chars();
    matches!(
        (characters.next(), characters.next(), characters.next()),
        (Some(letter), Some(':' | '|'), None) if letter.is_ascii_alphabetic()
    )
}

fn is_normalized_windows_drive_letter(text: &str) -> bool {
    is_windows_drive_letter(text) && text.ends_with(':')
}

fn is_single_dot(segment: &str) -> bool {
    segment == "." || segment.eq_ignore_ascii_case("%2e")
}

fn is_double_dot(segment: &str) -> bool {
    matches!(
        segment.to_ascii_lowercase().as_str(),
        ".." | ".%2e" | "%2e." | "%2e%2e"
    )
}

/// A `file:` URL split into its host (as written) and its path segments (as written, not yet
/// percent-decoded).
struct FileUrl {
    host: String,
    segments: Vec<String>,
}

fn is_separator(character: char) -> bool {
    character == '/' || character == '\\'
}

fn parse_file_url(input: &str) -> Option<FileUrl> {
    let trimmed = input.trim_matches(|character: char| character <= ' ');
    let cleaned: String = trimmed
        .chars()
        .filter(|character| !matches!(character, '\t' | '\n' | '\r'))
        .collect();
    let colon = cleaned.find(':')?;
    let scheme = &cleaned[..colon];
    if !scheme.eq_ignore_ascii_case("file") {
        return None;
    }
    let characters: Vec<char> = cleaned[colon + 1..].chars().collect();
    let mut index = 0;
    let mut host = String::new();
    let mut buffer = String::new();

    // The file state and the file slash state.
    if characters.first().copied().is_some_and(is_separator) {
        index += 1;
        if characters.get(index).copied().is_some_and(is_separator) {
            index += 1;
            // The file host state.
            while let Some(&character) = characters.get(index) {
                if is_separator(character) || character == '?' || character == '#' {
                    break;
                }
                buffer.push(character);
                index += 1;
            }
            if is_windows_drive_letter(&buffer) {
                // The drive letter starts the path; the buffer carries into the path state.
            } else {
                host = std::mem::take(&mut buffer);
                // The path start state takes one separator.
                if characters.get(index).copied().is_some_and(is_separator) {
                    index += 1;
                }
            }
        }
    }

    // The path state.
    let mut segments: Vec<String> = Vec::new();
    loop {
        let character = characters.get(index).copied();
        let ends_segment = match character {
            None => true,
            Some(character) => is_separator(character) || character == '?' || character == '#',
        };
        if !ends_segment {
            if let Some(character) = character {
                buffer.push(character);
            }
            index += 1;
            continue;
        }
        let at_separator = character.is_some_and(is_separator);
        if is_double_dot(&buffer) {
            let keep_drive =
                segments.len() == 1 && is_normalized_windows_drive_letter(&segments[0]);
            if !keep_drive {
                segments.pop();
            }
            if !at_separator {
                segments.push(String::new());
            }
        } else if is_single_dot(&buffer) {
            if !at_separator {
                segments.push(String::new());
            }
        } else {
            if segments.is_empty() && is_windows_drive_letter(&buffer) {
                buffer.replace_range(1..2, ":");
            }
            segments.push(buffer.clone());
        }
        buffer.clear();
        if !at_separator {
            break;
        }
        index += 1;
    }
    Some(FileUrl { host, segments })
}

fn hex_value(byte: u8) -> Option<u8> {
    char::from(byte).to_digit(16).map(|digit| digit as u8)
}

/// Percent-decodes `text` into bytes. With `strict`, a `%` not followed by two hex digits is
/// an error (as in `decodeURIComponent`); otherwise it is kept as written.
fn percent_decode(text: &str, strict: bool) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let pair = bytes
                .get(index + 1)
                .copied()
                .and_then(hex_value)
                .zip(bytes.get(index + 2).copied().and_then(hex_value));
            match pair {
                Some((high, low)) => {
                    out.push(high * 16 + low);
                    index += 3;
                    continue;
                }
                None if strict => return None,
                None => {}
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    Some(out)
}

/// Whether the path holds `%2F` (and, for Windows, `%5C`) in either case.
fn has_encoded_separator(pathname: &str, windows: bool) -> bool {
    let bytes = pathname.as_bytes();
    bytes.iter().enumerate().any(|(index, byte)| {
        if *byte != b'%' {
            return false;
        }
        let third = bytes.get(index + 2).map_or(0, |byte| byte | 0x20);
        match bytes.get(index + 1) {
            Some(b'2') => third == b'f',
            Some(b'5') => windows && third == b'c',
            _ => false,
        }
    })
}

/// Reads an IPv4 number part: decimal, `0x` hex or leading-zero octal.
fn ipv4_number(part: &str) -> Option<u64> {
    if part.is_empty() {
        return None;
    }
    let (digits, radix) =
        if let Some(hex) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
            (hex, 16)
        } else if part.len() > 1 && part.starts_with('0') {
            (&part[1..], 8)
        } else {
            (part, 10)
        };
    if digits.is_empty() {
        return Some(0);
    }
    if !digits.chars().all(|digit| digit.is_digit(radix)) {
        return None;
    }
    u64::from_str_radix(digits, radix).ok().or(Some(u64::MAX))
}

/// `Some(Some(address))` for a host that is an IPv4 address, `Some(None)` for one that ends
/// in a number but is not a valid address, `None` for a domain.
fn ipv4_host(host: &str) -> Option<Option<String>> {
    let mut parts: Vec<&str> = host.split('.').collect();
    if parts.last() == Some(&"") && parts.len() > 1 {
        parts.pop();
    }
    let last = parts.last()?;
    let numeric = !last.is_empty() && last.bytes().all(|byte| byte.is_ascii_digit());
    let hex = (last.starts_with("0x") || last.starts_with("0X"))
        && last[2..].bytes().all(|byte| byte.is_ascii_hexdigit());
    if !numeric && !hex {
        return None;
    }
    if parts.len() > 4 {
        return Some(None);
    }
    let Some(numbers) = parts
        .iter()
        .map(|part| ipv4_number(part))
        .collect::<Option<Vec<u64>>>()
    else {
        return Some(None);
    };
    let (last, rest) = numbers.split_last()?;
    if rest.iter().any(|number| *number > 255) || *last >= 256u64.pow(5 - numbers.len() as u32) {
        return Some(None);
    }
    let mut address = *last;
    for (index, number) in rest.iter().enumerate() {
        address += number * 256u64.pow(3 - index as u32);
    }
    Some(Some(format!(
        "{}.{}.{}.{}",
        address >> 24,
        (address >> 16) & 255,
        (address >> 8) & 255,
        address & 255
    )))
}

fn serialize_ipv6(segments: [u16; 8]) -> String {
    // The first longest run of two or more zero pieces is compressed.
    let mut best: Option<(usize, usize)> = None;
    let mut index = 0;
    while index < 8 {
        if segments[index] == 0 {
            let start = index;
            while index < 8 && segments[index] == 0 {
                index += 1;
            }
            let length = index - start;
            if length > 1 && best.is_none_or(|(_, best_length)| length > best_length) {
                best = Some((start, length));
            }
        } else {
            index += 1;
        }
    }
    let mut out = String::from("[");
    let mut index = 0;
    while index < 8 {
        if let Some((start, length)) = best
            && index == start
        {
            out.push_str(if start == 0 { "::" } else { ":" });
            index += length;
            continue;
        }
        out.push_str(&format!("{:x}", segments[index]));
        if index < 7 {
            out.push(':');
        }
        index += 1;
    }
    out.push(']');
    out
}

/// The serialized host of a Windows UNC path; `None` when the host cannot be read.
fn windows_host(raw: &str) -> Option<String> {
    if let Some(inner) = raw.strip_prefix('[') {
        let inner = inner.strip_suffix(']')?;
        let address: std::net::Ipv6Addr = inner.parse().ok()?;
        return Some(serialize_ipv6(address.segments()));
    }
    let decoded = String::from_utf8(percent_decode(raw, false)?).ok()?;
    if !decoded.is_ascii() {
        // International domain names need IDNA mapping, which is not reproduced.
        return None;
    }
    let host = decoded.to_ascii_lowercase();
    let forbidden = |character: char| {
        character <= '\u{20}'
            || matches!(
                character,
                '#' | '/'
                    | ':'
                    | '<'
                    | '>'
                    | '?'
                    | '@'
                    | '['
                    | '\\'
                    | ']'
                    | '^'
                    | '|'
                    | '%'
                    | '\u{7f}'
            )
    };
    if host.is_empty() || host.chars().any(forbidden) {
        return None;
    }
    if let Some(address) = ipv4_host(&host) {
        return address;
    }
    if host == "localhost" {
        return Some(String::new());
    }
    let labels: Option<Vec<String>> = host
        .split('.')
        .map(|label| match label.strip_prefix("xn--") {
            Some(encoded) => punycode_decode(encoded),
            None => Some(label.to_string()),
        })
        .collect();
    labels.map(|labels| labels.join("."))
}

/// RFC 3492 decoding of one label (without its `xn--` prefix).
fn punycode_decode(input: &str) -> Option<String> {
    const BASE: u32 = 36;
    const T_MIN: u32 = 1;
    const T_MAX: u32 = 26;
    const SKEW: u32 = 38;
    const DAMP: u32 = 700;
    let adapt = |mut delta: u32, points: u32, first: bool| {
        delta /= if first { DAMP } else { 2 };
        delta += delta / points;
        let mut k = 0;
        while delta > ((BASE - T_MIN) * T_MAX) / 2 {
            delta /= BASE - T_MIN;
            k += BASE;
        }
        k + (BASE - T_MIN + 1) * delta / (delta + SKEW)
    };
    let (basic, encoded) = match input.rfind('-') {
        Some(position) => (&input[..position], &input[position + 1..]),
        None => ("", input),
    };
    if !basic.is_ascii() {
        return None;
    }
    let mut output: Vec<char> = basic.chars().collect();
    let (mut n, mut i, mut bias) = (128u32, 0u32, 72u32);
    let mut digits = encoded.bytes().peekable();
    while digits.peek().is_some() {
        let old_i = i;
        let mut weight = 1u32;
        let mut k = BASE;
        loop {
            let byte = digits.next()?;
            let digit = match byte {
                b'a'..=b'z' => u32::from(byte - b'a'),
                b'A'..=b'Z' => u32::from(byte - b'A'),
                b'0'..=b'9' => u32::from(byte - b'0') + 26,
                _ => return None,
            };
            i = i.checked_add(digit.checked_mul(weight)?)?;
            let threshold = if k <= bias {
                T_MIN
            } else if k >= bias + T_MAX {
                T_MAX
            } else {
                k - bias
            };
            if digit < threshold {
                break;
            }
            weight = weight.checked_mul(BASE - threshold)?;
            k += BASE;
        }
        let length = output.len() as u32 + 1;
        bias = adapt(i - old_i, length, old_i == 0);
        n = n.checked_add(i / length)?;
        i %= length;
        output.insert(i as usize, char::from_u32(n)?);
        i += 1;
    }
    Some(output.into_iter().collect())
}

/// The path a `file:` URL names on `platform`; `None` when the runtime would refuse it.
pub fn file_url_to_path(url: &str, platform: Platform) -> Option<String> {
    let parsed = parse_file_url(url)?;
    let pathname = format!("/{}", parsed.segments.join("/"));
    if platform.is_windows() {
        let host = if parsed.host.is_empty() {
            String::new()
        } else {
            windows_host(&parsed.host)?
        };
        if has_encoded_separator(&pathname, true) {
            return None;
        }
        let path = String::from_utf8(percent_decode(&pathname.replace('/', "\\"), true)?).ok()?;
        if !host.is_empty() {
            return Some(format!("\\\\{host}{path}"));
        }
        let mut characters = path.chars();
        let letter = characters.nth(1)?;
        if !letter.is_ascii_alphabetic() || characters.next() != Some(':') {
            return None;
        }
        Some(path[1..].to_string())
    } else {
        if !parsed.host.is_empty() {
            let host = String::from_utf8(percent_decode(&parsed.host, false)?).ok()?;
            if !host.eq_ignore_ascii_case("localhost") {
                return None;
            }
        }
        if has_encoded_separator(&pathname, false) {
            return None;
        }
        Some(String::from_utf8(percent_decode(&pathname, false)?).unwrap_or_default())
    }
}

/// `encodeURI(text)`: UTF-8 percent-encoding of everything but letters, digits and
/// `;,/?:@&=+$-_.!~*'()#`.
pub fn encode_uri(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b";,/?:@&=+$-_.!~*'()#".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_paths() {
        let posix = |url| file_url_to_path(url, Platform::Linux);
        assert_eq!(posix("file:///a%20b/c").as_deref(), Some("/a b/c"));
        assert_eq!(posix("file://localhost/x").as_deref(), Some("/x"));
        assert_eq!(posix("file://host/x"), None);
        assert_eq!(posix("file:///%ff").as_deref(), Some(""));
        assert_eq!(posix("file:///a%2fb"), None);
    }

    #[test]
    fn windows_paths() {
        let windows = |url| file_url_to_path(url, Platform::Win32);
        assert_eq!(windows("file:///C:/x").as_deref(), Some("C:\\x"));
        assert_eq!(windows("file://host/x").as_deref(), Some("\\\\host\\x"));
        assert_eq!(windows("file://xn--nxa/x").as_deref(), Some("\\\\β\\x"));
        assert_eq!(windows("file:///a"), None);
    }

    #[test]
    fn uri_encoding() {
        assert_eq!(encode_uri("/a b/é?#"), "/a%20b/%C3%A9?#");
    }
}

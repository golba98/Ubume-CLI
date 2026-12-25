//! Shortens local file references in model output for terminal display.
//!
//! Absolute paths, `file://` URLs and markdown links pointing at local files are rewritten to a
//! compact, project-relative-looking form (`src/foo.ts:12`), with GitHub-style `#L12-L20`
//! anchors converted to `:12-20`. Remote `http(s)` links are left untouched. Pure string
//! transforms with no filesystem access, so the "project root" is a heuristic based on
//! well-known top-level folder names, not the real workspace root.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::{Captures, Regex};
use ubume_text::js;

/// The characters JavaScript's `\s` matches, as the inside of a regex character class.
pub(crate) const JS_SPACE_CLASS: &str = r"\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";

/// Compiles one of this module's fixed patterns.
pub(crate) fn pattern(source: &str) -> Regex {
    match Regex::new(source) {
        Ok(regex) => regex,
        // The patterns are constants covered by tests; an invalid one is a programming error.
        Err(error) => panic!("invalid built-in pattern {source:?}: {error}"),
    }
}

const SOURCE_EXTENSIONS: &str = "(?:tsx?|jsx?|md|json|ya?ml|toml|css|html|py|txt|mjs|cjs)";
const LINE_ANCHOR: &str = "(?:#L[0-9]+(?:-L?[0-9]+)?)?";

static MARKDOWN_LINK: LazyLock<Regex> = LazyLock::new(|| pattern(r"!?\[([^\]\n]+)\]\(([^)\n]+)\)"));
static FILE_URL: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        r#"(?-u:\b)(?i-u:file)://(?:/)?[^{JS_SPACE_CLASS}`"'<>)]*"#
    ))
});
static WINDOWS_ABSOLUTE_PATH: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        r#"(?-u:\b)[A-Za-z]:[\\/][^\n`"'<>)]*?\.{SOURCE_EXTENSIONS}{LINE_ANCHOR}"#
    ))
});
static UNIX_ABSOLUTE_PATH: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        r#"(?:^|[{JS_SPACE_CLASS}(])((?:/Users|/home|/workspace|/workspaces|/mnt/[a-z])/[^\n`"'<>)]*?\.{SOURCE_EXTENSIONS}{LINE_ANCHOR})"#
    ))
});
static HTTP_URL: LazyLock<Regex> = LazyLock::new(|| pattern(r"^(?i-u:https?)://"));
static FILE_PREFIX: LazyLock<Regex> = LazyLock::new(|| pattern(r"^(?i-u:file):(?://)?"));
static SLASHED_DRIVE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^/([A-Za-z]:[\\/])"));
static QUERY_OR_FRAGMENT: LazyLock<Regex> = LazyLock::new(|| pattern(r"[?#][^#]*$"));
static LINE_ANCHOR_SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"#[Ll]([0-9]+)(?:-[Ll]?([0-9]+))?$"));
static CODE_LABEL: LazyLock<Regex> = LazyLock::new(|| pattern(r"^`([^`]+)`$"));
static BOLD_LABEL: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\*\*([^*]+)\*\*$"));
static LOCAL_TARGET: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"^(?:(?i-u:file):|[A-Za-z]:[\\/]|/(?i-u:Users|home|workspace|workspaces|mnt/[a-z])/)")
});
static FILE_NAME_LABEL: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^[A-Za-z0-9_.-]+\.[A-Za-z0-9]+(?::[0-9]+(?:-[0-9]+)?)?$"));
static LINE_SUFFIX: LazyLock<Regex> = LazyLock::new(|| pattern(r"(:[0-9]+(?:-[0-9]+)?)$"));

/// Top-level folder names where a compacted path starts.
const PATH_ROOT_SEGMENTS: &[&str] = &[
    ".github",
    "app",
    "bin",
    "components",
    "docs",
    "lib",
    "pages",
    "preview",
    "scripts",
    "src",
    "test",
    "tests",
];

/// `decodeURIComponent(value)`, or `None` where JavaScript throws a `URIError`: a `%` not
/// followed by two hex digits, or escapes that do not form one valid UTF-8 encoding.
fn decode_uri_component(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let hex = |at: usize| -> Option<u8> {
        if bytes.get(at) != Some(&b'%') {
            return None;
        }
        let high = (*bytes.get(at + 1)? as char).to_digit(16)?;
        let low = (*bytes.get(at + 2)? as char).to_digit(16)?;
        Some((high * 16 + low) as u8)
    };
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            out.push(bytes[index]);
            index += 1;
            continue;
        }
        let first = hex(index)?;
        index += 3;
        if first < 0x80 {
            out.push(first);
            continue;
        }
        let length = first.leading_ones() as usize;
        if length == 1 || length > 4 {
            return None;
        }
        let mut sequence = vec![first];
        for _ in 1..length {
            let next = hex(index)?;
            if next & 0xC0 != 0x80 {
                return None;
            }
            sequence.push(next);
            index += 3;
        }
        std::str::from_utf8(&sequence).ok()?;
        out.extend_from_slice(&sequence);
    }
    String::from_utf8(out).ok()
}

/// Strips one leading `<` and one trailing `>`.
pub(crate) fn strip_angle_brackets(value: &str) -> &str {
    let value = value.strip_prefix('<').unwrap_or(value);
    value.strip_suffix('>').unwrap_or(value)
}

fn strip_link_label_markdown(label: &str) -> String {
    let label = js::trim(label);
    let label = CODE_LABEL.replace(label, "$1");
    BOLD_LABEL.replace(&label, "$1").into_owned()
}

/// Splits a trailing `#L12` / `#L12-L20` anchor into a `:12` / `:12-20` suffix.
fn split_line_anchor(value: &str) -> (String, String) {
    let Some(anchor) = LINE_ANCHOR_SUFFIX.captures(value) else {
        return (value.to_string(), String::new());
    };
    let whole = anchor.get(0).map_or(0, |found| found.start());
    let start = anchor.get(1).map_or("", |found| found.as_str());
    let suffix = match anchor.get(2) {
        Some(end) => format!(":{start}-{}", end.as_str()),
        None => format!(":{start}"),
    };
    (value[..whole].to_string(), suffix)
}

fn normalize_local_path_pathname(raw_path: &str) -> (String, String) {
    let value = strip_angle_brackets(js::trim(raw_path));
    let value = FILE_PREFIX.replace(value, "");
    let value = SLASHED_DRIVE.replace(&value, "$1");
    let value = decode_uri_component(&value).unwrap_or_else(|| value.into_owned());
    let value = value.replace('\\', "/");
    let value = QUERY_OR_FRAGMENT.replace(&value, |found: &Captures| {
        let suffix = &found[0];
        if suffix.starts_with("#L") {
            suffix.to_string()
        } else {
            String::new()
        }
    });
    split_line_anchor(&value)
}

fn looks_like_local_target(target: &str) -> bool {
    LOCAL_TARGET.is_match(js::trim(target))
}

fn looks_like_path_label(label: &str) -> bool {
    label.contains(['\\', '/']) || FILE_NAME_LABEL.is_match(label)
}

/// Compacts one local path: strips `file:` prefixes and URL escapes, normalizes separators to
/// `/`, then keeps everything from the first well-known root segment (`src`, `docs`, `test`,
/// …), otherwise just the file name. A trailing `#L…` anchor becomes a `:line[-end]` suffix.
/// `http(s)` URLs are returned unchanged.
pub fn format_local_path_for_terminal(raw_path: &str) -> String {
    if HTTP_URL.is_match(js::trim(raw_path)) {
        return raw_path.to_string();
    }
    let (path, line_suffix) = normalize_local_path_pathname(raw_path);
    let segments: Vec<&str> = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    let Some(file_name) = segments.last() else {
        return path + &line_suffix;
    };
    if let Some(root) = segments
        .iter()
        .position(|segment| PATH_ROOT_SEGMENTS.contains(segment))
    {
        return segments[root..].join("/") + &line_suffix;
    }
    // Well-known root files (README, package.json, …) and every other file both keep just the
    // file name.
    format!("{file_name}{line_suffix}")
}

fn format_local_markdown_link(label: &str, target: &str) -> String {
    let clean_label = strip_link_label_markdown(label);
    let compact_target = format_local_path_for_terminal(target);
    let line_suffix = LINE_SUFFIX
        .captures(&compact_target)
        .and_then(|found| found.get(1))
        .map_or("", |found| found.as_str());
    if looks_like_path_label(&clean_label) {
        let compact_label = format_local_path_for_terminal(&clean_label);
        return if !line_suffix.is_empty() && !compact_label.ends_with(line_suffix) {
            format!("{compact_label}{line_suffix}")
        } else {
            compact_label
        };
    }
    if clean_label.is_empty() {
        compact_target
    } else {
        format!("{clean_label} ({compact_target})")
    }
}

/// Rewrites every local file reference in `text`, in this order: markdown links with local
/// targets, `file://` URLs, Windows absolute paths, and Unix absolute paths under common
/// home/workspace roots. The bare Windows and Unix patterns only match paths ending in a
/// recognized source-file extension.
pub fn format_terminal_answer_inline(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let formatted = MARKDOWN_LINK.replace_all(text, |found: &Captures| {
        if !looks_like_local_target(&found[2]) {
            return found[0].to_string();
        }
        format_local_markdown_link(&found[1], &found[2])
    });
    let formatted = replace_matches(&FILE_URL, formatted);
    let formatted = replace_matches(&WINDOWS_ABSOLUTE_PATH, formatted);
    UNIX_ABSOLUTE_PATH
        .replace_all(&formatted, |found: &Captures| {
            let whole = &found[0];
            let path = &found[1];
            let prefix = &whole[..whole.len() - path.len()];
            format!("{prefix}{}", format_local_path_for_terminal(path))
        })
        .into_owned()
}

fn replace_matches<'a>(regex: &Regex, text: Cow<'a, str>) -> Cow<'a, str> {
    match regex.replace_all(&text, |found: &Captures| {
        format_local_path_for_terminal(&found[0])
    }) {
        Cow::Borrowed(_) => text,
        Cow::Owned(owned) => Cow::Owned(owned),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_answer_formatting_collapses_local_markdown_links_and_windows_paths() {
        let formatted = format_terminal_answer_inline(
            &[
                "- [`src/App.tsx`](C:/Users/Example/Projects/Project/src/App.tsx#L22)",
                "- [README.md](file:///C:/Users/Example/Projects/Project/README.md)",
                "- C:\\Users\\Example\\Projects\\Project\\docs\\proof.md#L26",
                "- [OpenAI](https://platform.openai.com/docs)",
            ]
            .join("\n"),
        );
        assert!(formatted.contains("src/App.tsx:22"));
        assert!(formatted.contains("README.md"));
        assert!(formatted.contains("docs/proof.md:26"));
        assert!(formatted.contains("[OpenAI](https://platform.openai.com/docs)"));
        for forbidden in ["C:/Users", "C:\\Users", "file://", "](C:"] {
            assert!(!formatted.contains(forbidden), "{formatted}");
        }
    }

    #[test]
    fn uri_decoding_matches_javascript() {
        assert_eq!(decode_uri_component("a%20b").as_deref(), Some("a b"));
        assert_eq!(decode_uri_component("%E6%BC%A2").as_deref(), Some("漢"));
        assert_eq!(decode_uri_component("%25").as_deref(), Some("%"));
        assert_eq!(decode_uri_component("%"), None);
        assert_eq!(decode_uri_component("%zz"), None);
        assert_eq!(decode_uri_component("%C0%80"), None);
        assert_eq!(decode_uri_component("%ED%A0%80"), None);
        assert_eq!(decode_uri_component("%E6%BC"), None);
        assert_eq!(decode_uri_component("%80"), None);
        assert_eq!(decode_uri_component("%F8%80%80%80"), None);
    }
}

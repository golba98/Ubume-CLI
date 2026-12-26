//! Node.js `path` semantics for both path flavors, as pure string functions.
//!
//! [`posix`] and [`win32`] give the results of `path.posix` and `path.win32` in the Bun
//! runtime the reference app runs on. Both flavors work on every platform, and nothing here
//! reads the file system, the environment or the process's current directory: `resolve` and
//! `relative` take the current directory as an argument. [`Flavor`] picks a flavor at run
//! time.
//!
//! Bun implements the rules of Node.js 21 on UTF-8 bytes, which shows in a few places:
//!
//! - `win32::normalize` and `win32::join` do not put `.\` in front of a relative path that
//!   contains a colon, and reserved device names such as `CON:` get no special treatment.
//! - `\\.\name` and `\\?\name` are UNC roots like any `\\server\share`.
//! - `win32::relative` ignores case for ASCII letters only.
//! - Where a rule depends on a length, the length is counted in bytes. `basename` and
//!   `win32::relative` say where that matters.

use ubume_text::js::utf16_len;

/// Which path rules to apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Flavor {
    /// Paths separated by `/`, as on Linux and macOS.
    Posix,
    /// Windows paths: drive letters, UNC shares, and both `\` and `/` as separators.
    Win32,
}

impl Flavor {
    /// The separator written between path components.
    pub const fn sep(self) -> &'static str {
        match self {
            Self::Posix => posix::SEP,
            Self::Win32 => win32::SEP,
        }
    }

    /// The separator between the entries of a path list such as `PATH`.
    pub const fn delimiter(self) -> &'static str {
        match self {
            Self::Posix => posix::DELIMITER,
            Self::Win32 => win32::DELIMITER,
        }
    }

    /// Joins `parts` and normalizes the result. See [`posix::join`] and [`win32::join`].
    pub fn join(self, parts: &[&str]) -> String {
        match self {
            Self::Posix => posix::join(parts),
            Self::Win32 => win32::join(parts),
        }
    }

    /// Resolves `.` and `..` segments. See [`posix::normalize`] and [`win32::normalize`].
    pub fn normalize(self, path: &str) -> String {
        match self {
            Self::Posix => posix::normalize(path),
            Self::Win32 => win32::normalize(path),
        }
    }

    /// Resolves `parts` against `cwd`. See [`posix::resolve`] and [`win32::resolve`].
    pub fn resolve(self, cwd: &str, parts: &[&str]) -> String {
        match self {
            Self::Posix => posix::resolve(cwd, parts),
            Self::Win32 => win32::resolve(cwd, parts),
        }
    }

    /// The path from `from` to `to`. See [`posix::relative`] and [`win32::relative`].
    pub fn relative(self, cwd: &str, from: &str, to: &str) -> String {
        match self {
            Self::Posix => posix::relative(cwd, from, to),
            Self::Win32 => win32::relative(cwd, from, to),
        }
    }

    /// The directory part of `path`. See [`posix::dirname`] and [`win32::dirname`].
    pub fn dirname(self, path: &str) -> &str {
        match self {
            Self::Posix => posix::dirname(path),
            Self::Win32 => win32::dirname(path),
        }
    }

    /// The last component of `path`. See [`posix::basename`] and [`win32::basename`].
    pub fn basename<'a>(self, path: &'a str, suffix: Option<&str>) -> &'a str {
        match self {
            Self::Posix => posix::basename(path, suffix),
            Self::Win32 => win32::basename(path, suffix),
        }
    }

    /// The extension of `path`. See [`posix::extname`] and [`win32::extname`].
    pub fn extname(self, path: &str) -> &str {
        match self {
            Self::Posix => posix::extname(path),
            Self::Win32 => win32::extname(path),
        }
    }

    /// Whether `path` is absolute. See [`posix::is_absolute`] and [`win32::is_absolute`].
    pub fn is_absolute(self, path: &str) -> bool {
        match self {
            Self::Posix => posix::is_absolute(path),
            Self::Win32 => win32::is_absolute(path),
        }
    }

    /// Splits `path` into its parts. See [`posix::parse`] and [`win32::parse`].
    pub fn parse(self, path: &str) -> Parsed<'_> {
        match self {
            Self::Posix => posix::parse(path),
            Self::Win32 => win32::parse(path),
        }
    }

    /// Builds a path from its parts. See [`posix::format`] and [`win32::format`].
    pub fn format(self, parsed: &Parsed<'_>) -> String {
        match self {
            Self::Posix => posix::format(parsed),
            Self::Win32 => win32::format(parsed),
        }
    }
}

/// The parts of a path: what `parse` returns and `format` reads. An absent part is empty.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Parsed<'a> {
    /// The root, such as `/`, `C:\` or `\\server\share\`.
    pub root: &'a str,
    /// Everything before the last component. The separator before that component is
    /// left out unless it belongs to the root.
    pub dir: &'a str,
    /// The last component, extension included.
    pub base: &'a str,
    /// The extension of `base`, from its last dot on.
    pub ext: &'a str,
    /// `base` without `ext`.
    pub name: &'a str,
}

/// Whether `path` starts like a Windows path, whatever the host platform: a drive letter,
/// a colon and a separator (`C:\` or `C:/`), or two backslashes.
pub fn is_windows_style_path(path: &str) -> bool {
    matches!(path.as_bytes(), [letter, b':', b'\\' | b'/', ..] if letter.is_ascii_alphabetic())
        || path.starts_with(r"\\")
}

/// `text[start..end]`, or the empty string when that range is not a valid slice.
fn slice(text: &str, start: usize, end: usize) -> &str {
    text.get(start..end).unwrap_or_default()
}

/// Resolves `.` and `..` segments, drops empty segments and joins the rest with
/// `separator`. A `..` with nothing left to remove is kept when `allow_above_root` is set
/// and dropped otherwise.
fn normalize_segments(
    path: &str,
    allow_above_root: bool,
    separator: &str,
    is_separator: fn(u8) -> bool,
) -> String {
    let mut kept: Vec<&str> = Vec::new();
    for segment in path.split(|scalar: char| u8::try_from(scalar).is_ok_and(is_separator)) {
        match segment {
            "" | "." => {}
            ".." => {
                if kept.last().is_some_and(|last| *last != "..") {
                    kept.pop();
                } else if allow_above_root {
                    kept.push("..");
                }
            }
            name => kept.push(name),
        }
    }
    kept.join(separator)
}

/// One `..` for each component of `own`, with `separator` in between. `own` is the part
/// of a path past the prefix it shares with another path; `None` yields nothing.
fn ascent(own: Option<&[u8]>, separator: u8) -> String {
    let Some(own) = own else {
        return String::new();
    };
    let mut out = String::from("..");
    for _ in own.iter().filter(|byte| **byte == separator) {
        out.push(char::from(separator));
        out.push_str("..");
    }
    out
}

/// What a component holds in front of its last dot.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BeforeDot {
    Nothing,
    Dots,
    Name,
}

/// Where the last component of a path lies and where its extension starts.
struct Component {
    /// Offset of the component's first byte.
    start: usize,
    /// Offset just past the component. `None` when the path has no component.
    end: Option<usize>,
    /// Offset of the dot that starts the extension. `None` when there is no extension.
    dot: Option<usize>,
}

/// Finds the last component of `bytes`, skipping trailing separators and looking no
/// further left than `floor`. When no separator precedes the component, its start is
/// reported as `default_start`.
///
/// The extension starts at the component's last dot. A component has none when that dot
/// is its first byte, or when the component is `..`.
fn last_component(
    bytes: &[u8],
    floor: usize,
    default_start: usize,
    is_separator: fn(u8) -> bool,
) -> Component {
    let mut start = default_start;
    let mut end = None;
    let mut dot = None;
    let mut before_dot = BeforeDot::Nothing;
    for index in (floor..bytes.len()).rev() {
        let byte = bytes[index];
        if is_separator(byte) {
            if end.is_some() {
                start = index + 1;
                break;
            }
            continue;
        }
        if end.is_none() {
            end = Some(index + 1);
        }
        if byte == b'.' {
            if dot.is_none() {
                dot = Some(index);
            } else if before_dot == BeforeDot::Nothing {
                before_dot = BeforeDot::Dots;
            }
        } else if dot.is_some() {
            before_dot = BeforeDot::Name;
        }
    }
    let has_extension = match (dot, end) {
        (Some(dot), Some(end)) => match before_dot {
            BeforeDot::Nothing => false,
            BeforeDot::Dots => !(dot + 1 == end && dot == start + 1),
            BeforeDot::Name => true,
        },
        _ => false,
    };
    Component {
        start,
        end,
        dot: dot.filter(|_| has_extension),
    }
}

/// Offset of the separator in front of the last component, looking no further left than
/// `floor`.
fn directory_end(bytes: &[u8], floor: usize, is_separator: fn(u8) -> bool) -> Option<usize> {
    let mut in_component = false;
    for index in (floor..bytes.len()).rev() {
        if !is_separator(bytes[index]) {
            in_component = true;
        } else if in_component {
            return Some(index);
        }
    }
    None
}

/// The last component of `path` from `floor` on, without trailing separators and, when
/// `suffix` applies, without that suffix.
///
/// A suffix applies when it is not empty and not longer than the path, both in bytes and
/// in UTF-16 units.
fn base_name<'a>(
    path: &'a str,
    suffix: Option<&str>,
    floor: usize,
    is_separator: fn(u8) -> bool,
) -> &'a str {
    let applicable = suffix.filter(|suffix| {
        !suffix.is_empty() && suffix.len() <= path.len() && utf16_len(suffix) <= utf16_len(path)
    });
    if let Some(suffix) = applicable {
        return base_name_without(path, suffix, floor, is_separator);
    }
    let bytes = path.as_bytes();
    let mut start = floor;
    let mut end = None;
    for index in (floor..bytes.len()).rev() {
        if is_separator(bytes[index]) {
            if end.is_some() {
                start = index + 1;
                break;
            }
        } else if end.is_none() {
            end = Some(index + 1);
        }
    }
    end.map_or("", |end| slice(path, start, end))
}

/// The last component of `path` with `suffix` cut from its end.
///
/// The suffix is kept when it is the whole component. When the component is only the end
/// of a longer suffix, or the path has no component at all, everything from the
/// component's start to the end of the path is returned, trailing separators included.
fn base_name_without<'a>(
    path: &'a str,
    suffix: &str,
    floor: usize,
    is_separator: fn(u8) -> bool,
) -> &'a str {
    if suffix == path {
        return "";
    }
    let bytes = path.as_bytes();
    let suffix_bytes = suffix.as_bytes();
    let mut start = floor;
    let mut end = None;
    let mut name_end = None;
    // Index of the next suffix byte to match, walking backward. `None` once decided.
    let mut pending = suffix_bytes.len().checked_sub(1);
    for index in (floor..bytes.len()).rev() {
        let byte = bytes[index];
        if is_separator(byte) {
            if name_end.is_some() {
                start = index + 1;
                break;
            }
            continue;
        }
        if name_end.is_none() {
            name_end = Some(index + 1);
        }
        if let Some(suffix_index) = pending {
            if suffix_bytes.get(suffix_index) == Some(&byte) {
                pending = suffix_index.checked_sub(1);
                if pending.is_none() {
                    end = Some(index);
                }
            } else {
                pending = None;
                end = name_end;
            }
        }
    }
    match end {
        Some(end) if end == start => slice(path, start, name_end.unwrap_or(bytes.len())),
        Some(end) => slice(path, start, end),
        None => slice(path, start, bytes.len()),
    }
}

/// Builds a path from `parsed`, writing `separator` between the directory and the base.
///
/// `dir` wins over `root`, and `base` wins over `name` and `ext`. A dot is added in front
/// of an `ext` that lacks one. No separator is written when the directory is the root.
fn format_with(separator: &str, parsed: &Parsed<'_>) -> String {
    let dir = if parsed.dir.is_empty() {
        parsed.root
    } else {
        parsed.dir
    };
    let base = if parsed.base.is_empty() {
        let dot = if parsed.ext.is_empty() || parsed.ext.starts_with('.') {
            ""
        } else {
            "."
        };
        format!("{}{dot}{}", parsed.name, parsed.ext)
    } else {
        parsed.base.to_owned()
    };
    if dir.is_empty() {
        base
    } else if dir == parsed.root {
        format!("{dir}{base}")
    } else {
        format!("{dir}{separator}{base}")
    }
}

/// `/`-separated paths, as `path.posix` treats them.
pub mod posix {
    use super::{
        Parsed, ascent, base_name, directory_end, format_with, last_component, normalize_segments,
        slice,
    };

    /// The separator between path components.
    pub const SEP: &str = "/";

    /// The separator between the entries of a path list such as `PATH`.
    pub const DELIMITER: &str = ":";

    fn is_separator(byte: u8) -> bool {
        byte == b'/'
    }

    /// Joins the non-empty `parts` with `/` and normalizes the result. Returns `.` when
    /// there is nothing to join.
    pub fn join(parts: &[&str]) -> String {
        let joined = parts
            .iter()
            .copied()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(SEP);
        normalize(&joined)
    }

    /// Resolves `.` and `..` segments and collapses repeated separators. A trailing
    /// separator is kept. Returns `.` for an empty path.
    pub fn normalize(path: &str) -> String {
        if path.is_empty() {
            return ".".to_owned();
        }
        let absolute = is_absolute(path);
        let trailing_separator = path.ends_with('/');
        let mut normalized = normalize_segments(path, !absolute, SEP, is_separator);
        if normalized.is_empty() {
            let rest = match (absolute, trailing_separator) {
                (true, _) => "/",
                (false, true) => "./",
                (false, false) => ".",
            };
            return rest.to_owned();
        }
        if trailing_separator {
            normalized.push('/');
        }
        if absolute {
            normalized.insert(0, '/');
        }
        normalized
    }

    /// Resolves `parts` from right to left into an absolute, normalized path. The result
    /// has no trailing separator unless it is `/`.
    ///
    /// `cwd` stands for the current directory and should be absolute. It is used as the
    /// leftmost path when no part is absolute.
    pub fn resolve(cwd: &str, parts: &[&str]) -> String {
        let mut used: Vec<&str> = Vec::new();
        let mut absolute = false;
        for path in parts.iter().rev().copied().chain([cwd]) {
            if path.is_empty() {
                continue;
            }
            used.push(path);
            absolute = is_absolute(path);
            if absolute {
                break;
            }
        }
        used.reverse();
        let normalized = normalize_segments(&used.join(SEP), !absolute, SEP, is_separator);
        if absolute {
            format!("/{normalized}")
        } else if normalized.is_empty() {
            ".".to_owned()
        } else {
            normalized
        }
    }

    /// The relative path that leads from `from` to `to`, after resolving both against
    /// `cwd`. Empty when both name the same place.
    pub fn relative(cwd: &str, from: &str, to: &str) -> String {
        if from == to {
            return String::new();
        }
        let from = resolve(cwd, &[from]);
        let to = resolve(cwd, &[to]);
        if from == to {
            return String::new();
        }

        // Both paths start with the root, which is skipped.
        let (from_bytes, to_bytes) = (from.as_bytes(), to.as_bytes());
        let from_len = from_bytes.len().saturating_sub(1);
        let to_len = to_bytes.len().saturating_sub(1);
        let shorter = from_len.min(to_len);

        // Offset, past the root, of the last separator inside the common prefix.
        let mut common_separator = None;
        let mut matched = 0;
        while matched < shorter && from_bytes[1 + matched] == to_bytes[1 + matched] {
            if from_bytes[1 + matched] == b'/' {
                common_separator = Some(matched);
            }
            matched += 1;
        }
        if matched == shorter {
            if to_len > shorter {
                if to_bytes[1 + shorter] == b'/' {
                    // `from` is a parent directory of `to`.
                    return slice(&to, shorter + 2, to.len()).to_owned();
                }
                if shorter == 0 {
                    // `from` is the root.
                    return slice(&to, 1, to.len()).to_owned();
                }
            } else if from_len > shorter {
                if from_bytes[1 + shorter] == b'/' {
                    // `to` is a parent directory of `from`.
                    common_separator = Some(shorter);
                } else if shorter == 0 {
                    // `to` is the root.
                    common_separator = Some(0);
                }
            }
        }

        // One `..` for every component of `from` past the common prefix, then the rest of
        // `to` from the separator that ends the common prefix.
        let first_own = common_separator.map_or(1, |separator| separator + 2);
        let mut out = ascent(from_bytes.get(first_own..), b'/');
        let rest_start = common_separator.map_or(0, |separator| separator + 1);
        out.push_str(slice(&to, rest_start, to.len()));
        out
    }

    /// The directory part of `path`: everything before its last component, without the
    /// separator in between. Returns `.` when there is no directory part.
    pub fn dirname(path: &str) -> &str {
        if path.is_empty() {
            return ".";
        }
        let has_root = is_absolute(path);
        match directory_end(path.as_bytes(), 1, is_separator) {
            Some(1) if has_root => "//",
            Some(end) => slice(path, 0, end),
            None if has_root => "/",
            None => ".",
        }
    }

    /// The last component of `path`, without trailing separators.
    ///
    /// When `suffix` is given and the component ends with it, the suffix is cut off,
    /// unless it is the whole component. A suffix longer than `path`, in bytes or in
    /// UTF-16 units, is ignored. Two quirks of the reference apply to a suffix that is
    /// not ignored: when the component is only the end of the suffix, the separators
    /// after it are returned too, and a path made only of separators is returned whole.
    pub fn basename<'a>(path: &'a str, suffix: Option<&str>) -> &'a str {
        base_name(path, suffix, 0, is_separator)
    }

    /// The extension of the last component of `path`: the text from its last dot on.
    /// Empty when the component has no dot, starts with its only dot, or is `..`.
    pub fn extname(path: &str) -> &str {
        let component = last_component(path.as_bytes(), 0, 0, is_separator);
        match (component.dot, component.end) {
            (Some(dot), Some(end)) => slice(path, dot, end),
            _ => "",
        }
    }

    /// Whether `path` starts with `/`.
    pub fn is_absolute(path: &str) -> bool {
        path.starts_with('/')
    }

    /// Splits `path` into root, directory, base name, extension and name. Trailing
    /// separators are ignored.
    pub fn parse(path: &str) -> Parsed<'_> {
        let mut parsed = Parsed::default();
        if path.is_empty() {
            return parsed;
        }
        let absolute = is_absolute(path);
        if absolute {
            parsed.root = "/";
        }
        // The root is not searched, so a component right after it reports start 0.
        let component = last_component(path.as_bytes(), usize::from(absolute), 0, is_separator);
        if let Some(end) = component.end {
            let start = if component.start == 0 && absolute {
                1
            } else {
                component.start
            };
            parsed.base = slice(path, start, end);
            parsed.name = parsed.base;
            if let Some(dot) = component.dot {
                parsed.name = slice(path, start, dot);
                parsed.ext = slice(path, dot, end);
            }
        }
        if component.start > 0 {
            parsed.dir = slice(path, 0, component.start - 1);
        } else if absolute {
            parsed.dir = "/";
        }
        parsed
    }

    /// Builds a path from `parsed`: the directory (or else the root), then the base (or
    /// else the name and extension), with `/` in between unless the directory is the root.
    pub fn format(parsed: &Parsed<'_>) -> String {
        format_with(SEP, parsed)
    }
}

/// Windows paths, as `path.win32` treats them. Both `\` and `/` separate components;
/// results are written with `\`.
pub mod win32 {
    use super::{
        Parsed, ascent, base_name, directory_end, format_with, last_component, normalize_segments,
        slice,
    };

    /// The separator written between path components.
    pub const SEP: &str = "\\";

    /// The separator between the entries of a path list such as `PATH`.
    pub const DELIMITER: &str = ";";

    fn is_separator(byte: u8) -> bool {
        byte == b'/' || byte == b'\\'
    }

    /// How a path begins.
    enum Root<'a> {
        /// With a name: the path is relative to the current directory.
        Relative,
        /// With separators that do not introduce a share: the path is relative to the
        /// root of the current drive.
        Separator,
        /// With `\\server\share`. `end` is the offset just past the share name.
        Unc {
            server: &'a str,
            share: &'a str,
            end: usize,
        },
        /// With a drive letter and a colon. `absolute` tells whether a separator follows.
        Drive { absolute: bool },
    }

    impl<'a> Root<'a> {
        fn of(path: &'a str) -> Self {
            match path.as_bytes() {
                [first, ..] if is_separator(*first) => Self::unc(path).unwrap_or(Self::Separator),
                [letter, b':', rest @ ..] if letter.is_ascii_alphabetic() => Self::Drive {
                    absolute: rest.first().is_some_and(|byte| is_separator(*byte)),
                },
                _ => Self::Relative,
            }
        }

        /// Matches two separators, a server name, more separators and a share name.
        fn unc(path: &'a str) -> Option<Self> {
            let bytes = path.as_bytes();
            if !bytes.get(1).is_some_and(|byte| is_separator(*byte)) {
                return None;
            }
            let skip = |from: usize, separators: bool| {
                let run = bytes.iter().skip(from);
                from + run
                    .take_while(|byte| is_separator(**byte) == separators)
                    .count()
            };
            let server_end = skip(2, false);
            if server_end == 2 || server_end == bytes.len() {
                return None;
            }
            let share_start = skip(server_end, true);
            if share_start == bytes.len() {
                return None;
            }
            let share_end = skip(share_start, false);
            Some(Self::Unc {
                server: slice(path, 2, server_end),
                share: slice(path, share_start, share_end),
                end: share_end,
            })
        }

        /// Length of the root that `dirname` and `parse` report: a share or a drive
        /// together with one separator after it, when there is one.
        fn len(&self, path: &str) -> Option<usize> {
            match *self {
                Self::Relative => None,
                Self::Separator => Some(1),
                Self::Unc { end, .. } => Some((end + 1).min(path.len())),
                Self::Drive { absolute } => Some(2 + usize::from(absolute)),
            }
        }
    }

    /// A path split for resolution.
    struct Prefix {
        /// `C:` or `\\server\share`, written with backslashes. Empty when the path names
        /// neither.
        device: String,
        /// Whether the path starts at a root.
        absolute: bool,
        /// Offset where the rest of the path starts.
        end: usize,
    }

    impl Prefix {
        fn of(path: &str) -> Self {
            match Root::of(path) {
                Root::Relative => Self {
                    device: String::new(),
                    absolute: false,
                    end: 0,
                },
                Root::Separator => Self {
                    device: String::new(),
                    absolute: true,
                    end: 1,
                },
                Root::Unc { server, share, end } => Self {
                    device: format!(r"\\{server}\{share}"),
                    absolute: true,
                    end,
                },
                Root::Drive { absolute } => Self {
                    device: slice(path, 0, 2).to_owned(),
                    absolute,
                    end: 2 + usize::from(absolute),
                },
            }
        }
    }

    /// Offset where the search for the last component starts: past a drive letter and its
    /// colon, so that the colon is never part of a name.
    fn name_floor(path: &str) -> usize {
        match path.as_bytes() {
            [letter, b':', ..] if letter.is_ascii_alphabetic() => 2,
            _ => 0,
        }
    }

    /// Joins the non-empty `parts` with `\` and normalizes the result. Returns `.` when
    /// there is nothing to join.
    ///
    /// The result is a UNC path only when the first non-empty part starts with exactly
    /// two separators. Any other run of leading separators is reduced to one.
    pub fn join(parts: &[&str]) -> String {
        let parts: Vec<&str> = parts
            .iter()
            .copied()
            .filter(|part| !part.is_empty())
            .collect();
        let Some(first) = parts.first() else {
            return ".".to_owned();
        };
        let mut joined = parts.join(SEP);
        let names_share = matches!(
            first.as_bytes(),
            [a, b, c, ..] if is_separator(*a) && is_separator(*b) && !is_separator(*c)
        );
        if !names_share {
            let leading = joined
                .bytes()
                .take_while(|byte| is_separator(*byte))
                .count();
            if leading >= 2 {
                joined.replace_range(..leading, SEP);
            }
        }
        normalize(&joined)
    }

    /// Resolves `.` and `..` segments, collapses repeated separators and writes every
    /// separator as `\`. A trailing separator is kept, and a UNC root always ends with
    /// one. Returns `.` for an empty path.
    pub fn normalize(path: &str) -> String {
        if path.is_empty() {
            return ".".to_owned();
        }
        let prefix = Prefix::of(path);
        let rest = slice(path, prefix.end, path.len());
        let mut tail = normalize_segments(rest, !prefix.absolute, SEP, is_separator);
        if tail.is_empty() && !prefix.absolute {
            tail.push('.');
        }
        let trailing_separator = path
            .as_bytes()
            .last()
            .is_some_and(|byte| is_separator(*byte));
        if !tail.is_empty() && trailing_separator {
            tail.push('\\');
        }
        let root = if prefix.absolute { SEP } else { "" };
        format!("{}{root}{tail}", prefix.device)
    }

    /// Resolves `parts` from right to left into an absolute, normalized path. The result
    /// has no trailing separator unless it is a root, such as `C:\` or `\\server\share\`.
    ///
    /// `cwd` stands for the current directory and should be absolute. It is used as the
    /// leftmost path, unless the parts name a drive that `cwd` is not on.
    ///
    /// Node.js also keeps a current directory per drive, in environment variables named
    /// like `=D:`. Those are not modeled. A drive-relative path such as `D:notes` on a
    /// drive that `cwd` is not on resolves against the root of that drive, which is what
    /// Node.js does when the variable is absent and the current directory is on another
    /// drive. The drive's root is used in the same way when `cwd` is a UNC path.
    pub fn resolve(cwd: &str, parts: &[&str]) -> String {
        let mut device = String::new();
        let mut tails: Vec<&str> = Vec::new();
        let mut absolute = false;
        for path in parts.iter().rev().copied().chain([cwd]) {
            if path.is_empty() {
                continue;
            }
            let prefix = Prefix::of(path);
            if !prefix.device.is_empty() {
                if device.is_empty() {
                    device = prefix.device;
                } else if !prefix.device.eq_ignore_ascii_case(&device) {
                    // Another drive or share: this path says nothing about ours.
                    continue;
                }
            }
            if !absolute {
                tails.push(slice(path, prefix.end, path.len()));
                absolute = prefix.absolute;
            }
            if absolute && !device.is_empty() {
                break;
            }
        }
        // Only a drive-relative path leaves a device without a root.
        absolute |= !device.is_empty();
        tails.reverse();
        let tail = normalize_segments(&tails.join(SEP), !absolute, SEP, is_separator);
        if absolute {
            format!("{device}\\{tail}")
        } else if tail.is_empty() {
            ".".to_owned()
        } else {
            tail
        }
    }

    /// The relative path that leads from `from` to `to`, after resolving both against
    /// `cwd`. Empty when both name the same place.
    ///
    /// Paths are compared ignoring the case of ASCII letters. When the two share no
    /// leading component, as with different drives, the resolved `to` is returned.
    ///
    /// One quirk of the reference is kept: a common prefix exactly two bytes long is
    /// taken for a drive, so for paths without one, `\ab` to `\abc` gives `c`.
    pub fn relative(cwd: &str, from: &str, to: &str) -> String {
        if from == to {
            return String::new();
        }
        let from = resolve(cwd, &[from]);
        let to = resolve(cwd, &[to]);
        if from.eq_ignore_ascii_case(&to) {
            return String::new();
        }

        // Leading backslashes are skipped, and so are the trailing ones of a UNC root.
        let (from_bytes, to_bytes) = (from.as_bytes(), to.as_bytes());
        let (from_start, from_end) = trimmed(from_bytes);
        let (to_start, to_end) = trimmed(to_bytes);
        let from_len = from_end - from_start;
        let to_len = to_end - to_start;
        let shorter = from_len.min(to_len);

        // Offset, past the start, of the last separator inside the common prefix.
        let mut common_separator = None;
        let mut matched = 0;
        while matched < shorter
            && from_bytes[from_start + matched].eq_ignore_ascii_case(&to_bytes[to_start + matched])
        {
            if from_bytes[from_start + matched] == b'\\' {
                common_separator = Some(matched);
            }
            matched += 1;
        }
        if matched != shorter {
            if common_separator.is_none() {
                return to;
            }
        } else {
            if to_len > shorter {
                if to_bytes[to_start + shorter] == b'\\' {
                    // `from` is a parent directory of `to`.
                    return slice(&to, to_start + shorter + 1, to.len()).to_owned();
                }
                if shorter == 2 {
                    // `from` is a drive root.
                    return slice(&to, to_start + shorter, to.len()).to_owned();
                }
            }
            if from_len > shorter {
                if from_bytes[from_start + shorter] == b'\\' {
                    // `to` is a parent directory of `from`.
                    common_separator = Some(shorter);
                } else if shorter == 2 {
                    // `to` is a drive root.
                    common_separator = Some(3);
                }
            }
        }
        let common = common_separator.unwrap_or(0);

        // One `..` for every component of `from` past the common prefix, then the rest of
        // `to` from the separator that ends the common prefix.
        let mut out = ascent(from_bytes.get(from_start + common + 1..from_end), b'\\');
        let mut rest_start = to_start + common;
        if out.is_empty() && to_bytes.get(rest_start) == Some(&b'\\') {
            rest_start += 1;
        }
        out.push_str(slice(&to, rest_start, to_end));
        out
    }

    /// The range of `bytes` without leading backslashes and without trailing ones, always
    /// keeping one byte after the leading backslashes.
    fn trimmed(bytes: &[u8]) -> (usize, usize) {
        let start = bytes.iter().take_while(|byte| **byte == b'\\').count();
        let mut end = bytes.len();
        while end > start + 1 && bytes[end - 1] == b'\\' {
            end -= 1;
        }
        (start, end)
    }

    /// The directory part of `path`: everything before its last component, without the
    /// separator in between. The root is never cut: a bare root is returned unchanged.
    /// Returns `.` when there is neither a directory part nor a root.
    pub fn dirname(path: &str) -> &str {
        if path.is_empty() {
            return ".";
        }
        let root_len = Root::of(path).len(path);
        match directory_end(path.as_bytes(), root_len.unwrap_or(0), is_separator) {
            Some(end) => slice(path, 0, end),
            None => root_len.map_or(".", |end| slice(path, 0, end)),
        }
    }

    /// The last component of `path`, without trailing separators and without a leading
    /// drive letter and colon.
    ///
    /// When `suffix` is given and the component ends with it, the suffix is cut off,
    /// unless it is the whole component. A suffix longer than `path`, in bytes or in
    /// UTF-16 units, is ignored. Two quirks of the reference apply to a suffix that is
    /// not ignored: when the component is only the end of the suffix, the separators
    /// after it are returned too, and a path made only of separators is returned whole.
    pub fn basename<'a>(path: &'a str, suffix: Option<&str>) -> &'a str {
        base_name(path, suffix, name_floor(path), is_separator)
    }

    /// The extension of the last component of `path`: the text from its last dot on.
    /// Empty when the component has no dot, starts with its only dot, or is `..`.
    pub fn extname(path: &str) -> &str {
        let floor = name_floor(path);
        let component = last_component(path.as_bytes(), floor, floor, is_separator);
        match (component.dot, component.end) {
            (Some(dot), Some(end)) => slice(path, dot, end),
            _ => "",
        }
    }

    /// Whether `path` starts with a separator or with a drive letter, a colon and a
    /// separator. `C:name` is relative to the current directory of drive `C:`.
    pub fn is_absolute(path: &str) -> bool {
        match Root::of(path) {
            Root::Relative => false,
            Root::Separator | Root::Unc { .. } => true,
            Root::Drive { absolute } => absolute,
        }
    }

    /// Splits `path` into root, directory, base name, extension and name. Trailing
    /// separators are ignored. The root is a drive with its separator, a UNC share with
    /// one separator after it, or a single leading separator.
    pub fn parse(path: &str) -> Parsed<'_> {
        let mut parsed = Parsed::default();
        let root_len = Root::of(path).len(path).unwrap_or(0);
        parsed.root = slice(path, 0, root_len);
        let component = last_component(path.as_bytes(), root_len, root_len, is_separator);
        if let Some(end) = component.end {
            parsed.base = slice(path, component.start, end);
            parsed.name = parsed.base;
            if let Some(dot) = component.dot {
                parsed.name = slice(path, component.start, dot);
                parsed.ext = slice(path, dot, end);
            }
        }
        parsed.dir = if component.start > root_len {
            slice(path, 0, component.start - 1)
        } else {
            parsed.root
        };
        parsed
    }

    /// Builds a path from `parsed`: the directory (or else the root), then the base (or
    /// else the name and extension), with `\` in between unless the directory is the root.
    pub fn format(parsed: &Parsed<'_>) -> String {
        format_with(SEP, parsed)
    }
}

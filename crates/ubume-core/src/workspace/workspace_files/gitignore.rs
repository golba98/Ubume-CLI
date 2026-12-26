//! `.gitignore` rules as the reference's `ignore` package (version 7) reads them, for listing
//! files in a folder that is not a Git repository.
//!
//! Each rule is turned into the same JavaScript regular expression source the package builds,
//! by the same chain of rewrites, and that source is then translated into a Rust expression.
//! JavaScript works on UTF-16 code units and matches without regard to case with its own
//! canonical form, so both rules and paths are held as strings with one `char` per code unit
//! (a surrogate half becomes a private-use character) and paths are put in canonical case
//! before matching. That keeps every quirk of the package, including the ones that make a rule
//! fail to compile.

use std::collections::HashMap;
use std::sync::{LazyLock, OnceLock};

use regex::Regex;

/// The first private-use character standing for a surrogate half.
const SURROGATE_BASE: u32 = 0xF0000;

fn unit_char(unit: u16) -> char {
    let value = u32::from(unit);
    let mapped = if (0xD800..=0xDFFF).contains(&value) {
        SURROGATE_BASE + value - 0xD800
    } else {
        value
    };
    char::from_u32(mapped).unwrap_or('\u{FFFD}')
}

fn char_unit(character: char) -> u16 {
    let value = character as u32;
    if (SURROGATE_BASE..SURROGATE_BASE + 0x800).contains(&value) {
        (value - SURROGATE_BASE + 0xD800) as u16
    } else {
        u16::try_from(value).unwrap_or(0xFFFD)
    }
}

/// `text` with one `char` per UTF-16 code unit.
fn units(text: &str) -> String {
    text.encode_utf16().map(unit_char).collect()
}

/// JavaScript's canonical form of a code unit for matching without regard to case: its upper
/// case when that is a single unit, unless that would turn a non-ASCII unit into ASCII.
fn canonicalize(unit: u16) -> u16 {
    static TABLE: OnceLock<Vec<u16>> = OnceLock::new();
    TABLE.get_or_init(|| {
        (0..=0xFFFFu32)
            .map(|value| {
                let unit = value as u16;
                let Some(character) = char::from_u32(value) else {
                    return unit;
                };
                let mut upper = character.to_uppercase();
                let (Some(first), None) = (upper.next(), upper.next()) else {
                    return unit;
                };
                let Ok(upper_unit) = u16::try_from(first as u32) else {
                    return unit;
                };
                if unit >= 128 && upper_unit < 128 {
                    unit
                } else {
                    upper_unit
                }
            })
            .collect()
    })[usize::from(unit)]
}

/// The result of testing one path: whether a rule ignores it, and whether a negated rule
/// brought it back.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TestResult {
    /// A rule ignores the path.
    pub ignored: bool,
    /// A negated rule brought the path back.
    pub unignored: bool,
}

struct Rule {
    negative: bool,
    basename_only: bool,
    /// The rule's expression in JavaScript syntax.
    source: String,
    /// The compiled rule, or the message JavaScript gives when its expression is invalid,
    /// worked out the first time a path reaches the rule.
    regex: OnceLock<Result<Regex, String>>,
}

/// A set of `.gitignore` rules, matched without regard to case.
pub struct Ignore {
    rules: Vec<Rule>,
    basename_count: usize,
}

static BLANK_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\x{FEFF}? *$").expect("a valid pattern"));
static INVALID_TRAILING_BACKSLASH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:[^\\]|^)\\$").expect("a valid pattern"));

impl Ignore {
    /// Rules read from the text of a `.gitignore` file.
    pub fn new(content: &str) -> Ignore {
        let mut ignore = Ignore {
            rules: Vec::new(),
            basename_count: 0,
        };
        let lines: Vec<&str> = content.split('\n').collect();
        let last = lines.len() - 1;
        for (index, line) in lines.into_iter().enumerate() {
            // A line break is `\n` or `\r\n`; a `\r` not followed by `\n` stays.
            let line = if index < last {
                line.strip_suffix('\r').unwrap_or(line)
            } else {
                line
            };
            if !line.is_empty() {
                ignore.add_pattern(line);
            }
        }
        ignore
    }

    fn add_pattern(&mut self, pattern: &str) {
        if BLANK_LINE.is_match(pattern)
            || INVALID_TRAILING_BACKSLASH.is_match(pattern)
            || pattern.starts_with('#')
        {
            return;
        }
        let (negative, body) = match pattern.strip_prefix('!') {
            Some(rest) => (true, rest),
            None => (false, pattern),
        };
        let body = if let Some(rest) = body.strip_prefix("\\!") {
            format!("!{rest}")
        } else {
            body.to_string()
        };
        let body = if let Some(rest) = body.strip_prefix("\\#") {
            format!("#{rest}")
        } else {
            body
        };
        let body_units: Vec<char> = units(&body).chars().collect();
        let basename_only = matches_basename(&body_units);
        if basename_only {
            self.basename_count += 1;
        }
        self.rules.push(Rule {
            negative,
            basename_only,
            source: make_regex(&body_units),
            regex: OnceLock::new(),
        });
    }

    /// Whether `path` is ignored, checking each parent folder first: a file inside an
    /// ignored folder stays ignored. `path` is relative and uses `/`; a folder ends with `/`.
    pub fn test(&self, path: &str) -> Result<TestResult, String> {
        if path.is_empty() {
            return Err("path must not be empty".to_string());
        }
        if is_not_relative(path) {
            return Err(format!(
                "path should be a `path.relative()`d string, but got \"{path}\""
            ));
        }
        let mut cache = HashMap::new();
        self.test_cached(path, &mut cache)
    }

    fn test_cached(
        &self,
        path: &str,
        cache: &mut HashMap<String, TestResult>,
    ) -> Result<TestResult, String> {
        if let Some(result) = cache.get(path) {
            return Ok(*result);
        }
        let parent = parent_of(path);
        if !parent.is_empty() {
            let parent_result = self.test_cached(&parent, cache)?;
            if parent_result.ignored {
                cache.insert(path.to_string(), parent_result);
                return Ok(parent_result);
            }
        }
        let result = self.test_rules(path)?;
        cache.insert(path.to_string(), result);
        Ok(result)
    }

    fn test_rules(&self, path: &str) -> Result<TestResult, String> {
        let mut result = TestResult::default();
        let shortcut = self.basename_count * 2 >= self.rules.len();
        let canonical = |text: &str| -> String {
            text.encode_utf16()
                .map(|unit| unit_char(canonicalize(unit)))
                .collect()
        };
        let whole = canonical(path);
        let basename = if shortcut {
            canonical(basename_of(path))
        } else {
            whole.clone()
        };
        for rule in &self.rules {
            let negative = rule.negative;
            // A path is always tested for being brought back, so the package's other reason to
            // skip a negated rule never applies here.
            let skip = result.unignored == negative && result.ignored != result.unignored;
            if skip {
                continue;
            }
            let subject = if shortcut && rule.basename_only {
                &basename
            } else {
                &whole
            };
            let regex = rule
                .regex
                .get_or_init(|| translate(&rule.source))
                .as_ref()
                .map_err(Clone::clone)?;
            if regex.is_match(subject) {
                result.ignored = !negative;
                result.unignored = negative;
            }
        }
        Ok(result)
    }
}

/// A path that starts with `/`, `./` or `../`, or is `.` or `..`.
fn is_not_relative(path: &str) -> bool {
    path.starts_with('/')
        || path == "."
        || path == ".."
        || path.starts_with("./")
        || path.starts_with("../")
}

/// The last segment of a path, keeping a trailing slash.
fn basename_of(path: &str) -> &str {
    let search = path.strip_suffix('/').unwrap_or(path);
    match search.rfind('/') {
        Some(index) => &path[index + 1..],
        None => path,
    }
}

/// The parent folder of a path with its trailing slash, or empty when there is none.
fn parent_of(path: &str) -> String {
    if path.starts_with('/') || path.contains("//") {
        let mut slices: Vec<&str> = path.split('/').filter(|slice| !slice.is_empty()).collect();
        slices.pop();
        return if slices.is_empty() {
            String::new()
        } else {
            format!("{}/", slices.join("/"))
        };
    }
    let search = path.strip_suffix('/').unwrap_or(path);
    match search.rfind('/') {
        Some(index) => path[..=index].to_string(),
        None => String::new(),
    }
}

/// A rule without a slash, or with only a trailing one, can only describe the last segment.
fn matches_basename(body: &[char]) -> bool {
    match body.iter().position(|character| *character == '/') {
        None => true,
        Some(index) => index == body.len() - 1,
    }
}

const PLACEHOLDER: char = '\0';
const TRAILING_WILDCARD: char = '\u{E000}';
const NEVER_MATCH: &str = "[]";

fn is_regex_literal_special(character: char) -> bool {
    matches!(
        character,
        '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '^' | '$' | '|' | '\\' | '/'
    )
}

fn escape_member(character: char) -> String {
    if matches!(character, '\\' | ']' | '^' | '-' | '[') {
        format!("\\{character}")
    } else {
        character.to_string()
    }
}

fn posix_class(name: &str) -> Option<&'static str> {
    Some(match name {
        "alnum" => "0-9A-Za-z",
        "alpha" => "A-Za-z",
        "blank" => " \\t",
        "cntrl" => "\\x00-\\x1f\\x7f",
        "digit" => "0-9",
        "graph" => "!-.0-~",
        "lower" => "a-z",
        "print" => " -.0-~",
        "punct" => "!-.:-@\\[-`{-~",
        "space" => " \\t\\n\\r",
        "upper" => "A-Z",
        "xdigit" => "0-9A-Fa-f",
        _ => return None,
    })
}

/// A bracket expression's regular expression. A plain class that could match `/` is guarded
/// so it never does.
fn class_source(negated: bool, body: &str) -> String {
    if negated {
        return format!("[^\\/{body}]");
    }
    let source = format!("[{body}]");
    let source_chars: Vec<char> = source.chars().collect();
    let matches_slash = Parser::new(&source_chars)
        .parse_class()
        .is_ok_and(|(set, negated)| set.contains(u16::from(b'/')) != negated);
    if matches_slash {
        format!("(?!\\/){source}")
    } else {
        source
    }
}

/// Scans the bracket expression starting at `pattern[start] == '['`, as git's `wildmatch.c`
/// does. `None` when it never ends, which makes the whole rule match nothing.
fn scan_bracket(pattern: &[char], start: usize) -> Option<(usize, String)> {
    let length = pattern.len();
    let mut index = start + 1;
    let mut negated = false;
    if matches!(pattern.get(index), Some('!' | '^')) {
        negated = true;
        index += 1;
    }
    let mut body = String::new();
    let mut prev: Option<char> = None;
    loop {
        let character = *pattern.get(index)?;
        if character == '\\' {
            let escaped = *pattern.get(index + 1)?;
            body.push_str(&escape_member(escaped));
            prev = Some(escaped);
            index += 1;
        } else if character == '-'
            && prev.is_some()
            && index + 1 < length
            && pattern[index + 1] != ']'
        {
            index += 1;
            let mut to = pattern.get(index).copied();
            if to == Some('\\') {
                index += 1;
                to = pattern.get(index).copied();
            }
            if let (Some(from), Some(to)) = (prev, to)
                && char_unit(from) <= char_unit(to)
            {
                body.push('-');
                body.push_str(&escape_member(to));
            }
            prev = None;
        } else if character == '[' && pattern.get(index + 1) == Some(&':') {
            let name_start = index + 2;
            let mut end = name_start;
            while end < length && pattern[end] != ']' {
                end += 1;
            }
            if end == length {
                return None;
            }
            if end > name_start && pattern[end - 1] == ':' {
                let name: String = pattern[name_start..end - 1].iter().collect();
                body.push_str(posix_class(&name)?);
                prev = None;
                index = end;
            } else {
                body.push_str(&escape_member('['));
                prev = Some('[');
                index = name_start - 2;
            }
        } else {
            body.push_str(&escape_member(character));
            prev = Some(character);
        }
        index += 1;
        if pattern.get(index) == Some(&']') {
            return Some((index, class_source(negated, &body)));
        }
    }
}

/// Sets every bracket expression and escaped character aside behind a placeholder, so the
/// rewrites below never see their insides. `None` among the sources is JavaScript's
/// `undefined`, which a pattern ending in an odd run of backslashes produces.
fn extract_brackets(pattern: &[char]) -> (String, Vec<Option<String>>) {
    let mut sources: Vec<Option<String>> = Vec::new();
    let mut hold = |source: Option<String>, out: &mut String| {
        sources.push(source);
        out.push(PLACEHOLDER);
        out.push_str(&(sources.len() - 1).to_string());
        out.push(PLACEHOLDER);
    };
    let length = pattern.len();
    let mut out = String::new();
    let mut index = 0;
    while index < length {
        let character = pattern[index];
        if character == '\\' {
            let escaped = pattern.get(index + 1).copied();
            match escaped {
                Some('*' | '[' | ' ' | '\\') => {
                    out.push('\\');
                    out.extend(escaped);
                }
                Some(escaped) if is_regex_literal_special(escaped) => {
                    hold(Some(format!("\\{escaped}")), &mut out);
                }
                Some(escaped) => hold(Some(escaped.to_string()), &mut out),
                None => hold(None, &mut out),
            }
            index += 2;
        } else if character == PLACEHOLDER {
            hold(Some(format!("[{PLACEHOLDER}]")), &mut out);
            index += 1;
        } else if character == '[' {
            match scan_bracket(pattern, index) {
                None => {
                    hold(Some(NEVER_MATCH.to_string()), &mut out);
                    index = length;
                }
                Some((end, source)) => {
                    hold(Some(source), &mut out);
                    index = end + 1;
                }
            }
        } else {
            out.push(character);
            index += 1;
        }
    }
    (out, sources)
}

fn regex(source: &str) -> Regex {
    Regex::new(source).expect("a valid pattern")
}

static TRAILING_LINE_BREAKS: LazyLock<Regex> = LazyLock::new(|| regex(r"[\r\n]+$"));
static TRAILING_SPACES: LazyLock<Regex> = LazyLock::new(|| regex(r"((?:\\\\)*?)(\\? +)$"));
static ESCAPED_SPACES: LazyLock<Regex> = LazyLock::new(|| regex(r"(\\+?) "));
static METACHARACTERS: LazyLock<Regex> = LazyLock::new(|| regex(r"[\\$.|*+(){^]"));
static LEADING_GLOBSTARS: LazyLock<Regex> = LazyLock::new(|| regex(r"^\^*(?:\\\*\\\*\\/)+"));
static TRAILING_STAR: LazyLock<Regex> = LazyLock::new(|| regex(r"(^|[^\\])((?:\\\\)*)\\\*$"));
static ESCAPED_METACHARACTER: LazyLock<Regex> = LazyLock::new(|| regex(r"\\\\\\([$.|*+(){^])"));
static ESCAPED_BRACKET: LazyLock<Regex> = LazyLock::new(|| regex(r"\\\[([^\]/]*?)(\\*)($|\])"));
static PLACEHOLDER_REFERENCE: LazyLock<Regex> = LazyLock::new(|| regex(r"\x00([0-9]+)\x00"));
static TRAILING_WILDCARD_MARK: LazyLock<Regex> = LazyLock::new(|| regex(r"(^|\\/)?\x{E000}$"));

/// `/\/\*\*(?=\/|$)/g`: each `/**` that ends the rule or is followed by `/`, rewritten for zero
/// or more folders.
fn replace_globstars(source: &str) -> String {
    let chars: Vec<char> = source.chars().collect();
    let needle: Vec<char> = r"\/\*\*".chars().collect();
    let length = chars.len();
    let mut out = String::new();
    let mut index = 0;
    while index < length {
        let found = chars[index..].starts_with(&needle)
            && (index + 6 == length || chars[index + 6..].starts_with(&['\\', '/']));
        if !found {
            out.push(chars[index]);
            index += 1;
            continue;
        }
        let rest: String = chars[index + 6..].iter().collect();
        out.push_str(if index + 6 < length {
            if rest == "\\/" {
                r"(?:\/[^\/]+)+"
            } else {
                r"(?:\/[^\/]+)*"
            }
        } else {
            r"\/.+"
        });
        index += 6;
    }
    out
}

fn is_line_terminator(character: char) -> bool {
    matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// `/(^|[^\\]+)(\\\*)+(?=.+)/g`: a run of escaped stars with something after it becomes one
/// segment wildcard.
fn replace_inner_stars(source: &str) -> String {
    let chars: Vec<char> = source.chars().collect();
    let length = chars.len();
    // The end of the longest run of `\*` from `at` that is followed by a character other than
    // a line break, giving back stars until one is.
    let stars_end = |at: usize| -> Option<usize> {
        let mut count = 0;
        while at + 2 * count + 1 < length
            && chars[at + 2 * count] == '\\'
            && chars[at + 2 * count + 1] == '*'
        {
            count += 1;
        }
        (1..=count)
            .rev()
            .map(|taken| at + 2 * taken)
            .find(|&end| end < length && !is_line_terminator(chars[end]))
    };
    let mut out = String::new();
    let mut copied = 0;
    let mut position = 0;
    while position < length {
        let mut found = None;
        if position == 0
            && let Some(end) = stars_end(0)
        {
            found = Some((0, end));
        }
        if found.is_none() && chars[position] != '\\' {
            let run_end = (position..length)
                .find(|&index| chars[index] == '\\')
                .unwrap_or(length);
            if let Some(end) = stars_end(run_end) {
                found = Some((run_end, end));
            }
        }
        match found {
            Some((prefix_end, end)) => {
                out.extend(&chars[copied..prefix_end]);
                out.push_str(r"[^\/]*");
                position = end;
                copied = end;
            }
            None => position += 1,
        }
    }
    out.extend(&chars[copied..]);
    out
}

/// The JavaScript source of a rule's expression, built as the package builds it.
fn make_regex(pattern: &[char]) -> String {
    let (mut source, sources) = extract_brackets(pattern);
    let has = |text: &str, character: char| text.contains(character);

    if source.starts_with('\u{FEFF}') {
        source = source['\u{FEFF}'.len_utf8()..].to_string();
    }
    source = TRAILING_LINE_BREAKS.replace(&source, "").into_owned();
    source = TRAILING_SPACES
        .replace(&source, |captures: &regex::Captures| {
            let kept = &captures[1];
            if captures[2].starts_with('\\') {
                format!("{kept} ")
            } else {
                kept.to_string()
            }
        })
        .into_owned();
    source = ESCAPED_SPACES
        .replace_all(&source, |captures: &regex::Captures| {
            let slashes = captures[1].chars().count();
            format!("{} ", "\\".repeat(slashes - slashes % 2))
        })
        .into_owned();
    source = METACHARACTERS
        .replace_all(&source, |captures: &regex::Captures| {
            format!("\\{}", &captures[0])
        })
        .into_owned();
    if has(&source, '?') {
        source = source.replace('?', "[^/]");
    }
    if source.starts_with('/') {
        source = format!("^{}", &source[1..]);
    }
    if has(&source, '/') {
        source = source.replace('/', "\\/");
    }
    if has(&source, '*') {
        source = LEADING_GLOBSTARS
            .replace(&source, r"^(?:.*\/)?")
            .into_owned();
    }
    if !source.is_empty() && !source.starts_with('^') {
        let inner_slash = pattern
            .iter()
            .enumerate()
            .any(|(index, character)| *character == '/' && index + 1 < pattern.len());
        source = format!("{}{source}", if inner_slash { "^" } else { "(?:^|\\/)" });
    }
    if has(&source, '*') {
        source = replace_globstars(&source);
        source = replace_inner_stars(&source);
        source = TRAILING_STAR
            .replace(&source, |captures: &regex::Captures| {
                let doubled = &captures[2];
                if (doubled.chars().count() / 2).is_multiple_of(2) {
                    format!("{}{doubled}{TRAILING_WILDCARD}", &captures[1])
                } else {
                    captures[0].to_string()
                }
            })
            .into_owned();
    }
    if source.contains("\\\\") {
        source = ESCAPED_METACHARACTER
            .replace_all(&source, "\\$1")
            .into_owned();
        source = source.replace("\\\\", "\\");
    }
    if has(&source, '[') {
        source = ESCAPED_BRACKET
            .replace_all(&source, |captures: &regex::Captures| {
                let slashes = captures[2].chars().count();
                format!(
                    "\\[{}{}{}",
                    &captures[1],
                    "\\".repeat(slashes - slashes % 2),
                    &captures[3]
                )
            })
            .into_owned();
    }
    match source.chars().next_back() {
        None | Some(TRAILING_WILDCARD) => {}
        Some('/') => source.push('$'),
        Some(_) => source.push_str(r"(?=$|\/$)"),
    }
    if !sources.is_empty() {
        source = PLACEHOLDER_REFERENCE
            .replace_all(&source, |captures: &regex::Captures| {
                captures[1]
                    .parse::<usize>()
                    .ok()
                    .and_then(|index| sources.get(index))
                    .map_or_else(
                        || "undefined".to_string(),
                        |held| held.clone().unwrap_or_else(|| "undefined".to_string()),
                    )
            })
            .into_owned();
    }
    TRAILING_WILDCARD_MARK
        .replace(&source, |captures: &regex::Captures| {
            match captures.get(1).map(|prefix| prefix.as_str()) {
                Some(prefix) if !prefix.is_empty() => format!(r"{prefix}[^/]+(?=$|\/$)"),
                _ => r"[^/]*(?=$|\/$)".to_string(),
            }
        })
        .into_owned()
}

/// A set of UTF-16 code units, one bit each.
#[derive(Clone)]
struct UnitSet(Box<[u64; 1024]>);

/// The units whose canonical form is another unit, and a set of them.
static CHANGED_BY_CASE: LazyLock<(Vec<u16>, UnitSet)> = LazyLock::new(|| {
    let units: Vec<u16> = (0..=0xFFFFu16)
        .filter(|unit| canonicalize(*unit) != *unit)
        .collect();
    let mut set = UnitSet::empty();
    for unit in &units {
        set.add(*unit);
    }
    (units, set)
});

static SPACE_SET: LazyLock<UnitSet> = LazyLock::new(|| {
    let mut set = UnitSet::empty();
    for unit in 0..=0xFFFFu16 {
        if char::from_u32(u32::from(unit)).is_some_and(ubume_text::js::is_whitespace) {
            set.add(unit);
        }
    }
    set
});

impl UnitSet {
    fn empty() -> UnitSet {
        UnitSet(Box::new([0; 1024]))
    }

    fn single(unit: u16) -> UnitSet {
        let mut set = UnitSet::empty();
        set.add(unit);
        set
    }

    fn add(&mut self, unit: u16) {
        self.0[usize::from(unit >> 6)] |= 1 << (unit & 63);
    }

    fn add_range(&mut self, from: u16, to: u16) {
        for unit in from..=to {
            self.add(unit);
        }
    }

    fn add_set(&mut self, other: &UnitSet) {
        for (word, other) in self.0.iter_mut().zip(other.0.iter()) {
            *word |= *other;
        }
    }

    fn contains(&self, unit: u16) -> bool {
        self.0[usize::from(unit >> 6)] & (1 << (unit & 63)) != 0
    }

    fn inverted(&self) -> UnitSet {
        let mut out = self.clone();
        for word in out.0.iter_mut() {
            *word = !*word;
        }
        out
    }

    fn without(&self, other: &UnitSet) -> UnitSet {
        let mut out = self.clone();
        for (word, other) in out.0.iter_mut().zip(other.0.iter()) {
            *word &= !*other;
        }
        out
    }

    /// The canonical forms of the members.
    fn canonical(&self) -> UnitSet {
        let (changed, changed_set) = &*CHANGED_BY_CASE;
        let mut out = self.without(changed_set);
        for unit in changed {
            if self.contains(*unit) {
                out.add(canonicalize(*unit));
            }
        }
        out
    }

    /// The members `[^…]` accepts when `negated`, else the members.
    fn accepted(&self, negated: bool) -> UnitSet {
        if negated {
            self.inverted()
        } else {
            self.clone()
        }
    }

    /// A Rust class over unit characters.
    fn emit(&self, negated: bool) -> String {
        let mut ranges = String::new();
        let mut index = 0usize;
        while index < 0x10000 {
            let word = self.0[index >> 6];
            if index & 63 == 0 && word == 0 {
                index += 64;
                continue;
            }
            if !self.contains(index as u16) {
                index += 1;
                continue;
            }
            let start = index;
            // A range never crosses the edges of the surrogate block, which moves when mapped.
            let block_end = if index < 0xD800 {
                0xD7FF
            } else if index <= 0xDFFF {
                0xDFFF
            } else {
                0xFFFF
            };
            while index < block_end {
                if (index + 1) & 63 == 0
                    && index + 64 <= block_end
                    && self.0[(index + 1) >> 6] == !0
                {
                    index += 64;
                } else if self.contains((index + 1) as u16) {
                    index += 1;
                } else {
                    break;
                }
            }
            let from = unit_char(start as u16) as u32;
            let to = unit_char(index as u16) as u32;
            ranges.push_str(&format!("\\x{{{from:X}}}-\\x{{{to:X}}}"));
            index += 1;
        }
        match (ranges.is_empty(), negated) {
            (true, false) => r"[^\x{0}-\x{10FFFF}]".to_string(),
            (true, true) => r"[\x{0}-\x{10FFFF}]".to_string(),
            (false, false) => format!("[{ranges}]"),
            (false, true) => format!("[^{ranges}]"),
        }
    }
}

fn digit_set() -> UnitSet {
    let mut set = UnitSet::empty();
    set.add_range(u16::from(b'0'), u16::from(b'9'));
    set
}

fn word_set() -> UnitSet {
    let mut set = digit_set();
    set.add_range(u16::from(b'A'), u16::from(b'Z'));
    set.add_range(u16::from(b'a'), u16::from(b'z'));
    set.add(u16::from(b'_'));
    set
}

fn space_set() -> UnitSet {
    SPACE_SET.clone()
}

/// What `.` matches: anything but a line terminator.
fn dot_set() -> UnitSet {
    let mut terminators = UnitSet::empty();
    for unit in [0x0A, 0x0D, 0x2028, 0x2029] {
        terminators.add(unit);
    }
    terminators.inverted()
}

/// One piece of a JavaScript regular expression.
enum Node {
    /// A character class; `negated` is the `[^…]` form, which JavaScript applies after
    /// comparing canonical forms.
    Set {
        set: UnitSet,
        negated: bool,
    },
    Start,
    End,
    WordBoundary(bool),
    Group(Box<Node>),
    Lookahead {
        positive: bool,
        body: Box<Node>,
    },
    Concat(Vec<Node>),
    Alternation(Vec<Node>),
    Repeat {
        body: Box<Node>,
        min: u32,
        max: Option<u32>,
        greedy: bool,
    },
}

/// What an escape stands for.
enum Escaped {
    Unit(u16),
    Set(UnitSet),
    Boundary(bool),
}

const INVALID: &str = "Invalid regular expression: ";

/// A parser for the JavaScript regular expressions the rules produce (no `u` flag), reporting
/// the first syntax error as JavaScriptCore words it.
struct Parser<'a> {
    chars: &'a [char],
    index: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn new(chars: &'a [char]) -> Parser<'a> {
        Parser {
            chars,
            index: 0,
            depth: 0,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.index).copied()
    }

    fn error(reason: &str) -> String {
        format!("{INVALID}{reason}")
    }

    fn parse(mut self) -> Result<Node, String> {
        let node = self.parse_alternation()?;
        if self.index < self.chars.len() {
            return Err(Self::error("unmatched parentheses"));
        }
        Ok(node)
    }

    fn parse_alternation(&mut self) -> Result<Node, String> {
        let mut branches = vec![self.parse_concat()?];
        while self.peek() == Some('|') {
            self.index += 1;
            branches.push(self.parse_concat()?);
        }
        Ok(if branches.len() == 1 {
            branches.pop().unwrap_or(Node::Concat(Vec::new()))
        } else {
            Node::Alternation(branches)
        })
    }

    fn parse_concat(&mut self) -> Result<Node, String> {
        let mut terms = Vec::new();
        loop {
            match self.peek() {
                None | Some('|') => break,
                Some(')') => {
                    if self.depth == 0 {
                        return Err(Self::error("unmatched parentheses"));
                    }
                    break;
                }
                _ => terms.push(self.parse_term()?),
            }
        }
        Ok(Node::Concat(terms))
    }

    /// A `{n}`, `{n,}` or `{n,m}` quantifier at the cursor: its bounds and length.
    fn braced_quantifier(&self) -> Option<(u32, Option<u32>, usize)> {
        let rest = &self.chars[self.index..];
        if rest.first() != Some(&'{') {
            return None;
        }
        let close = rest.iter().position(|character| *character == '}')?;
        let inside: String = rest[1..close].iter().collect();
        let (low, high) = match inside.split_once(',') {
            Some((low, high)) => (low, Some(high)),
            None => (inside.as_str(), None),
        };
        let digits =
            |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
        if !digits(low) || high.is_some_and(|high| !high.is_empty() && !digits(high)) {
            return None;
        }
        let number = |text: &str| text.parse::<u32>().unwrap_or(u32::MAX);
        let max = match high {
            None => Some(number(low)),
            Some("") => None,
            Some(high) => Some(number(high)),
        };
        Some((number(low), max, close + 1))
    }

    fn parse_term(&mut self) -> Result<Node, String> {
        let Some(character) = self.peek() else {
            return Ok(Node::Concat(Vec::new()));
        };
        let atom = match character {
            '^' => {
                self.index += 1;
                return self.reject_quantifier(Node::Start);
            }
            '$' => {
                self.index += 1;
                return self.reject_quantifier(Node::End);
            }
            '*' | '+' | '?' => return Err(Self::error("nothing to repeat")),
            '{' if self.braced_quantifier().is_some() => {
                return Err(Self::error("nothing to repeat"));
            }
            '(' => self.parse_group()?,
            '[' => {
                let (set, negated) = self.parse_class()?;
                Node::Set { set, negated }
            }
            '.' => {
                self.index += 1;
                Node::Set {
                    set: dot_set(),
                    negated: false,
                }
            }
            '\\' => match self.parse_escape(false)? {
                Escaped::Unit(unit) => Node::Set {
                    set: UnitSet::single(unit),
                    negated: false,
                },
                Escaped::Set(set) => Node::Set {
                    set,
                    negated: false,
                },
                Escaped::Boundary(positive) => {
                    return self.reject_quantifier(Node::WordBoundary(positive));
                }
            },
            other => {
                self.index += 1;
                Node::Set {
                    set: UnitSet::single(char_unit(other)),
                    negated: false,
                }
            }
        };
        self.parse_quantifier(atom)
    }

    fn reject_quantifier(&mut self, node: Node) -> Result<Node, String> {
        if matches!(self.peek(), Some('*' | '+' | '?')) || self.braced_quantifier().is_some() {
            Err(Self::error("nothing to repeat"))
        } else {
            Ok(node)
        }
    }

    fn parse_quantifier(&mut self, atom: Node) -> Result<Node, String> {
        let (min, max) = match self.peek() {
            Some('*') => {
                self.index += 1;
                (0, None)
            }
            Some('+') => {
                self.index += 1;
                (1, None)
            }
            Some('?') => {
                self.index += 1;
                (0, Some(1))
            }
            Some('{') => match self.braced_quantifier() {
                Some((min, max, length)) => {
                    if max.is_some_and(|max| max < min) {
                        return Err(Self::error("numbers out of order in {} quantifier"));
                    }
                    self.index += length;
                    (min, max)
                }
                None => return Ok(atom),
            },
            _ => return Ok(atom),
        };
        let greedy = if self.peek() == Some('?') {
            self.index += 1;
            false
        } else {
            true
        };
        Ok(Node::Repeat {
            body: Box::new(atom),
            min,
            max,
            greedy,
        })
    }

    fn parse_group(&mut self) -> Result<Node, String> {
        self.index += 1;
        let mut lookahead = None;
        if self.peek() == Some('?') {
            match self.chars.get(self.index + 1) {
                Some(':') => self.index += 2,
                Some('=') => {
                    lookahead = Some(true);
                    self.index += 2;
                }
                Some('!') => {
                    lookahead = Some(false);
                    self.index += 2;
                }
                _ => return Err(Self::error("unrecognized character after (?")),
            }
        }
        self.depth += 1;
        let body = self.parse_alternation()?;
        self.depth -= 1;
        if self.peek() != Some(')') {
            return Err(Self::error("missing )"));
        }
        self.index += 1;
        Ok(match lookahead {
            Some(positive) => Node::Lookahead {
                positive,
                body: Box::new(body),
            },
            None => Node::Group(Box::new(body)),
        })
    }

    /// A class at the cursor: its members, and whether it is the `[^…]` form.
    fn parse_class(&mut self) -> Result<(UnitSet, bool), String> {
        self.index += 1;
        let negated = self.peek() == Some('^');
        if negated {
            self.index += 1;
        }
        let mut set = UnitSet::empty();
        loop {
            match self.peek() {
                None => return Err(Self::error("missing terminating ] for character class")),
                Some(']') => {
                    self.index += 1;
                    break;
                }
                Some(_) => {}
            }
            let from = self.parse_class_atom()?;
            let is_range = self.peek() == Some('-')
                && self
                    .chars
                    .get(self.index + 1)
                    .is_some_and(|next| *next != ']');
            match from {
                Escaped::Unit(low) if is_range => {
                    self.index += 1;
                    match self.parse_class_atom()? {
                        Escaped::Unit(high) => {
                            if high < low {
                                return Err(Self::error("range out of order in character class"));
                            }
                            set.add_range(low, high);
                        }
                        Escaped::Set(other) => {
                            set.add_range(low, low);
                            set.add_range(u16::from(b'-'), u16::from(b'-'));
                            set.add_set(&other);
                        }
                        Escaped::Boundary(_) => {}
                    }
                }
                Escaped::Unit(unit) => set.add_range(unit, unit),
                Escaped::Set(other) if is_range => {
                    // A class escape cannot bound a range, so both ends and the `-` are
                    // members.
                    self.index += 1;
                    set.add_set(&other);
                    set.add_range(u16::from(b'-'), u16::from(b'-'));
                    match self.parse_class_atom()? {
                        Escaped::Unit(unit) => set.add_range(unit, unit),
                        Escaped::Set(next) => set.add_set(&next),
                        Escaped::Boundary(_) => {}
                    }
                }
                Escaped::Set(other) => set.add_set(&other),
                Escaped::Boundary(_) => {}
            }
        }
        Ok((set, negated))
    }

    fn parse_class_atom(&mut self) -> Result<Escaped, String> {
        match self.peek() {
            None => Err(Self::error("missing terminating ] for character class")),
            Some('\\') => self.parse_escape(true),
            Some(character) => {
                self.index += 1;
                Ok(Escaped::Unit(char_unit(character)))
            }
        }
    }

    fn hex(&mut self, count: usize) -> Option<u16> {
        let digits: String = self
            .chars
            .get(self.index..self.index + count)?
            .iter()
            .collect();
        if !digits.chars().all(|digit| digit.is_ascii_hexdigit()) {
            return None;
        }
        let value = u16::from_str_radix(&digits, 16).ok()?;
        self.index += count;
        Some(value)
    }

    /// An escape at the cursor, its backslash included.
    fn parse_escape(&mut self, in_class: bool) -> Result<Escaped, String> {
        self.index += 1;
        let Some(character) = self.peek() else {
            return Err(Self::error("\\ at end of pattern"));
        };
        self.index += 1;
        Ok(match character {
            'd' => Escaped::Set(digit_set()),
            'D' => Escaped::Set(digit_set().inverted()),
            'w' => Escaped::Set(word_set()),
            'W' => Escaped::Set(word_set().inverted()),
            's' => Escaped::Set(space_set()),
            'S' => Escaped::Set(space_set().inverted()),
            'b' if in_class => Escaped::Unit(0x08),
            'b' => Escaped::Boundary(true),
            'B' if !in_class => Escaped::Boundary(false),
            't' => Escaped::Unit(0x09),
            'n' => Escaped::Unit(0x0A),
            'v' => Escaped::Unit(0x0B),
            'f' => Escaped::Unit(0x0C),
            'r' => Escaped::Unit(0x0D),
            'c' => match self.peek() {
                Some(letter)
                    if letter.is_ascii_alphabetic()
                        || (in_class && (letter.is_ascii_digit() || letter == '_')) =>
                {
                    self.index += 1;
                    Escaped::Unit(letter as u16 % 32)
                }
                _ => {
                    // Not a control escape: the backslash stands for itself.
                    self.index -= 1;
                    Escaped::Unit(u16::from(b'\\'))
                }
            },
            'x' => Escaped::Unit(self.hex(2).unwrap_or(u16::from(b'x'))),
            'u' => Escaped::Unit(self.hex(4).unwrap_or(u16::from(b'u'))),
            '0'..='7' => {
                // The rules never hold capturing groups to refer back to, so a digit escape is
                // an octal escape.
                let mut value = u16::from(character as u8 - b'0');
                for _ in 0..2 {
                    match self.peek() {
                        Some(digit @ '0'..='7')
                            if value * 8 + u16::from(digit as u8 - b'0') <= 0o377 =>
                        {
                            value = value * 8 + u16::from(digit as u8 - b'0');
                            self.index += 1;
                        }
                        _ => break,
                    }
                }
                Escaped::Unit(value)
            }
            other => Escaped::Unit(char_unit(other)),
        })
    }
}

/// The Rust form of a node, matched against canonical unit characters. `tail` says whether
/// the node ends a top-level branch, the one place a positive lookahead may stand: there it
/// can consume what it looks at without changing whether the whole expression matches.
fn emit(node: &Node, tail: bool) -> Result<String, String> {
    Ok(match node {
        Node::Set { set, negated } => set.canonical().emit(*negated),
        Node::Start => "^".to_string(),
        Node::End => "$".to_string(),
        Node::WordBoundary(true) => r"(?-u:\b)".to_string(),
        Node::WordBoundary(false) => r"(?-u:\B)".to_string(),
        Node::Group(body) => format!("(?:{})", emit(body, false)?),
        Node::Lookahead {
            positive: true,
            body,
        } if tail => format!("(?:{})", emit(body, false)?),
        Node::Lookahead { .. } => return Err("unsupported lookahead in an ignore rule".into()),
        Node::Concat(terms) => {
            let mut out = String::new();
            let mut index = 0;
            while index < terms.len() {
                let last = index + 1 == terms.len();
                // A negative lookahead of one character in front of a class narrows the class.
                if let (
                    Node::Lookahead {
                        positive: false,
                        body,
                    },
                    Some(Node::Set { set, negated }),
                ) = (&terms[index], terms.get(index + 1))
                    && let Some((excluded, excluded_negated)) = single_set(body)
                {
                    let narrowed = set
                        .canonical()
                        .accepted(*negated)
                        .without(&excluded.canonical().accepted(excluded_negated));
                    out.push_str(&narrowed.emit(false));
                    index += 2;
                    continue;
                }
                out.push_str(&emit(&terms[index], tail && last)?);
                index += 1;
            }
            out
        }
        Node::Alternation(branches) => branches
            .iter()
            .map(|branch| emit(branch, tail))
            .collect::<Result<Vec<_>, _>>()?
            .join("|"),
        Node::Repeat {
            body,
            min,
            max,
            greedy,
        } => {
            let bounds = match (min, max) {
                (0, None) => "*".to_string(),
                (1, None) => "+".to_string(),
                (0, Some(1)) => "?".to_string(),
                (min, None) => format!("{{{min},}}"),
                (min, Some(max)) if min == max => format!("{{{min}}}"),
                (min, Some(max)) => format!("{{{min},{max}}}"),
            };
            format!(
                "(?:{}){bounds}{}",
                emit(body, false)?,
                if *greedy { "" } else { "?" }
            )
        }
    })
}

/// The class a node consists of, when it is exactly one class.
fn single_set(node: &Node) -> Option<(&UnitSet, bool)> {
    match node {
        Node::Set { set, negated } => Some((set, *negated)),
        Node::Concat(terms) if terms.len() == 1 => single_set(&terms[0]),
        Node::Group(body) => single_set(body),
        _ => None,
    }
}

/// Compiles the JavaScript source of a rule into a Rust expression over canonical unit
/// characters, or gives the error JavaScript reports for it.
fn translate(source: &str) -> Result<Regex, String> {
    let chars: Vec<char> = source.chars().collect();
    let node = Parser::new(&chars).parse()?;
    let rust = emit(&node, true)?;
    Regex::new(&rust).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ignored(content: &str, path: &str) -> bool {
        Ignore::new(content).test(path).unwrap().ignored
    }

    #[test]
    fn rules_are_built_as_the_package_builds_them() {
        let source = |pattern: &str| make_regex(&units(pattern).chars().collect::<Vec<_>>());
        assert_eq!(source("*.log"), r"(?:^|\/)[^\/]*\.log(?=$|\/$)");
        assert_eq!(source("hidden/"), r"(?:^|\/)hidden\/$");
        assert_eq!(source("/*"), r"^[^/]*(?=$|\/$)");
        assert_eq!(source("a/**/b"), r"^a(?:\/[^\/]+)*\/b(?=$|\/$)");
        assert_eq!(source("**/foo"), r"^(?:.*\/)?foo(?=$|\/$)");
        assert_eq!(source("[a-z]x"), r"(?:^|\/)[a-z]x(?=$|\/$)");
        assert_eq!(source("[/]"), r"^(?!\/)[/](?=$|\/$)");
    }

    #[test]
    fn nested_negation_follows_git() {
        assert!(ignored("*.log\n", "a/x.log"));
        assert!(!ignored("*.log\n!keep.log\n", "keep.log"));
        assert!(ignored(
            "hidden/\n!hidden/inside.log\n",
            "hidden/inside.log"
        ));
        assert!(ignored("*.LOG", "x.log"));
    }
}

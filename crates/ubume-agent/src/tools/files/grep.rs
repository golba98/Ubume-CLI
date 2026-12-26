//! `grep`: the lines that match a regular expression. Reference: `dsh-tool-fs-search`
//! `grep.ts`, with `rg --json`.
//!
//! The reference's ripgrep searches files side by side and lists them as they finish; here they
//! are listed by path.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use grep_matcher::Matcher;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkMatch};
use ubume_core::{CancelToken, Host};
use ubume_json::{Object, Value, json};
use ubume_text::js;

use super::search::{self, Root};
use super::{schema, text};
use crate::message::ToolSchema;
use crate::tool::{SPILL_HINT, Tool, ToolCall, ToolError, ToolOutput};

const MAX_MATCHES: usize = 250;
const MAX_LINE_BYTES: usize = 2000;
const MAX_META_BYTES: usize = 65_536;
/// The longest line that can be searched. The process ends itself when it uses 1 GiB.
const MAX_SEARCHED_LINE_BYTES: usize = 256 * 1024 * 1024;

pub(super) struct Grep(ToolSchema);

impl Grep {
    pub(super) fn new() -> Grep {
        Grep(schema(
            "grep",
            "Search file contents with a ripgrep regular expression. Returns matching lines with \
             line numbers, grouped by file. Returns the first 250 matches inline; a capped result \
             reports where the complete match list was saved. Use read on a matched file for \
             surrounding context.",
            json!({
                "type": "object",
                "properties": {
                    "pattern": {
                        "type": "string",
                        "description": "Regular expression to search for (ripgrep syntax)."
                    },
                    "path": {
                        "type": "string",
                        "description": "File or directory to search. Defaults to the session \
                            workspace; a relative path resolves against it."
                    },
                    "include": {
                        "type": "string",
                        "description": "One glob filter for which files to search (e.g. \
                            \"*.ts\", \"*.{js,jsx}\"). Not a list; negation is not supported."
                    }
                },
                "required": ["pattern"]
            }),
        ))
    }
}

/// `include` must be one glob that selects files.
fn check_include(include: &str) -> Result<(), ToolError> {
    if js::trim(include).is_empty() {
        return Err(ToolError::new(
            "include must be a non-empty glob when given",
        ));
    }
    if include.starts_with('!') {
        return Err(ToolError::new(
            "include must be a positive glob filter; negated patterns (\"!…\") are not supported",
        ));
    }
    let mut braces = 0_usize;
    for scalar in include.chars() {
        match scalar {
            '{' => braces += 1,
            '}' => braces = braces.saturating_sub(1),
            ',' if braces == 0 => {
                return Err(ToolError::new(
                    "include must be one glob, not a comma-separated list (use {a,b} \
                     alternation instead)",
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

/// The matcher ripgrep builds with its defaults.
fn matcher(pattern: &str) -> Result<RegexMatcher, ToolError> {
    RegexMatcherBuilder::new()
        .multi_line(true)
        .unicode(true)
        .octal(false)
        .line_terminator(Some(b'\n'))
        .ban_byte(Some(b'\0'))
        .build(pattern)
        .map_err(|failure| {
            let mut message = format!("rg: {failure}");
            // What ripgrep adds to the errors of the library.
            match failure.kind() {
                grep_regex::ErrorKind::NotAllowed(_) => message.push_str(
                    "\n\nConsider enabling multiline mode with the --multiline flag (or -U for \
                     short).\nWhen multiline mode is enabled, new line characters can be matched.",
                ),
                grep_regex::ErrorKind::Banned(_) => message.push_str(
                    "\n\nConsider enabling text mode with the --text flag (or -a for short). \
                     Otherwise,\nbinary detection is enabled and matching a NUL byte is \
                     impossible.",
                ),
                _ if message.contains("look-around") || message.contains("backreferences") => {
                    message.push_str(
                        "\n\nConsider enabling PCRE2 with the --pcre2 flag, which can handle \
                         backreferences\nand look-around.",
                    );
                }
                _ => {}
            }
            search::failed("grep", &message)
        })
}

/// The global ignore file of git, named as git's configuration names it. The `ignore` crate
/// would read the environment of this process; the session's is the one that counts.
fn global_ignore(host: &Host) -> Option<PathBuf> {
    let set = |name: &str| host.env.get(name).filter(|value| !value.is_empty());
    let config_home =
        set("XDG_CONFIG_HOME").map_or_else(|| Path::new(&host.home).join(".config"), PathBuf::from);
    let excludes =
        regex::bytes::Regex::new(r#"(?im-u)^\s*excludesfile\s*=\s*"?\s*(\S+?)\s*"?\s*$"#).ok()?;
    let named = |file: PathBuf| {
        let contents = std::fs::read(file).ok()?;
        let value = std::str::from_utf8(excludes.captures(&contents)?.get(1)?.as_bytes()).ok()?;
        match value.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with(std::path::is_separator) => {
                Some(PathBuf::from(format!("{}{rest}", host.home)))
            }
            _ => Some(PathBuf::from(value)),
        }
    };
    set("GIT_CONFIG_GLOBAL")
        .and_then(|file| named(file.into()))
        .or_else(|| named(Path::new(&host.home).join(".gitconfig")))
        .or_else(|| named(config_home.join("git/config")))
        .or_else(|| named(set("GIT_CONFIG_SYSTEM").unwrap_or("/etc/gitconfig").into()))
        .or_else(|| Some(config_home.join("git/ignore")))
        .filter(|file| file.is_file())
}

/// One matching line.
struct Found {
    path: String,
    number: u64,
    line: String,
}

/// The searcher ripgrep builds with its defaults, but for a limit on what it holds in memory. A
/// file that was `named` is searched whole; one that was come across is given up at the first
/// NUL byte.
fn searcher(named: bool, longest_line: usize) -> Searcher {
    let binary = if named {
        BinaryDetection::convert(b'\0')
    } else {
        BinaryDetection::quit(b'\0')
    };
    SearcherBuilder::new()
        .line_number(true)
        .binary_detection(binary)
        .heap_limit(Some(longest_line))
        .build()
}

/// A file that ends early when the call is cancelled.
struct Cancellable<'a> {
    file: File,
    cancel: &'a CancelToken,
}

impl Read for Cancellable<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.cancel.is_cancelled() {
            return Ok(0);
        }
        self.file.read(buffer)
    }
}

/// Collects the matches of one file.
struct Collect<'a, 'b> {
    path: &'a str,
    matcher: &'a RegexMatcher,
    call: &'a ToolCall<'b>,
    found: &'a mut Vec<Found>,
    /// The size of the records ripgrep would have printed.
    raw: &'a mut usize,
    matched: bool,
}

impl Sink for Collect<'_, '_> {
    type Error = io::Error;

    fn matched(&mut self, _: &Searcher, found: &SinkMatch<'_>) -> Result<bool, io::Error> {
        let bytes = found.bytes();
        // A record names the file and the line, and every match within the line.
        let mut submatches = 0;
        self.matcher
            .find_iter(bytes, |at| {
                submatches += 45 + at.len();
                submatches < search::RAW_OUTPUT_MAX_BYTES
            })
            .map_err(io::Error::other)?;
        if !self.matched {
            // The records that open and close a file.
            *self.raw += 300 + 3 * self.path.len();
            self.matched = true;
        }
        *self.raw += 130 + self.path.len() + bytes.len() + submatches;
        if *self.raw > search::RAW_OUTPUT_MAX_BYTES || self.call.cancel.is_cancelled() {
            return Ok(false);
        }
        let line = match std::str::from_utf8(bytes) {
            Ok(line) => line
                .strip_suffix('\n')
                .map_or(line, |line| line.strip_suffix('\r').unwrap_or(line))
                .to_string(),
            Err(_) => "(line is not valid UTF-8)".to_string(),
        };
        self.found.push(Found {
            path: self.path.to_string(),
            number: found.line_number().unwrap_or_default(),
            line,
        });
        Ok(true)
    }
}

fn find(
    pattern: &str,
    path: Option<&str>,
    include: Option<&str>,
    call: &ToolCall<'_>,
) -> Result<Vec<Found>, ToolError> {
    search::start("grep", call, &[Some(pattern), path, include])?;
    let session = call.session;
    let root = Root::new(&session.host, &session.cwd, path);
    let matcher = matcher(pattern)?;
    let overrides = root.overrides("grep", include.as_slice())?;
    let mut walker = root.walker(overrides);
    walker
        .add_custom_ignore_filename(".rgignore")
        .git_global(false);
    // Git's own rules count in a work tree only.
    let in_work_tree = root
        .walk
        .ancestors()
        .any(|folder| folder.join(".git").exists() || folder.join(".jj").is_dir());
    if let Some(file) = global_ignore(&session.host).filter(|_| in_work_tree) {
        walker.add_ignore(file);
    }

    let mut found = Vec::new();
    let mut stderr = String::new();
    let mut raw = 0;
    for entry in walker.build() {
        if call.cancel.is_cancelled() {
            return Err(search::aborted("grep"));
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(failure) => {
                stderr.push_str(&root.complaint(&failure, false));
                continue;
            }
        };
        // Reading a pipe or a device could wait for ever.
        if !search::is_haystack(&entry) || !entry.path().is_file() {
            continue;
        }
        let printed = root.printed(entry.path());
        let mut searcher = searcher(entry.depth() == 0, MAX_SEARCHED_LINE_BYTES);
        let shown = root.shown(printed.clone());
        let collect = Collect {
            path: &shown,
            matcher: &matcher,
            call,
            found: &mut found,
            raw: &mut raw,
            matched: false,
        };
        let searched = File::open(entry.path()).and_then(|file| {
            let cancel = call.cancel;
            searcher.search_reader(&matcher, Cancellable { file, cancel }, collect)
        });
        if let Err(failure) = searched {
            stderr.push_str(&format!("rg: {printed}: {failure}\n"));
        }
        if raw > search::RAW_OUTPUT_MAX_BYTES {
            return Err(search::overflow("grep"));
        }
    }
    if call.cancel.is_cancelled() {
        return Err(search::aborted("grep"));
    }
    if !stderr.is_empty() {
        return Err(search::failed("grep", &stderr));
    }
    found.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then(left.number.cmp(&right.number))
    });
    Ok(found)
}

/// The start of a line that is too long to show.
fn preview(line: &str) -> String {
    if line.len() <= MAX_LINE_BYTES {
        return line.to_string();
    }
    let mut end = MAX_LINE_BYTES;
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    format!("{} (line truncated)", &line[..end])
}

/// The matches of each file, in the order the files were met.
fn by_file(found: &[Found]) -> impl Iterator<Item = &[Found]> {
    found.chunk_by(|left, right| left.path == right.path)
}

fn listed(found: &[Found]) -> String {
    let files: Vec<String> = by_file(found)
        .map(|file| {
            let lines: Vec<String> = file
                .iter()
                .map(|found| format!("Line {}: {}", found.number, found.line))
                .collect();
            format!("{}\n{}", file[0].path, lines.join("\n"))
        })
        .collect();
    files.join("\n\n")
}

fn noun(count: usize) -> &'static str {
    if count == 1 { "match" } else { "matches" }
}

/// What the interface gets: the matches shown, as many files of them as fit.
fn meta(shown: &[Found], total: usize) -> Value {
    let mut files: Vec<Value> = by_file(shown)
        .map(|file| {
            let matches: Vec<Value> = file
                .iter()
                .map(|found| json!({ "lineNumber": found.number, "line": found.line }))
                .collect();
            json!({ "path": file[0].path, "matches": matches })
        })
        .collect();
    let mut truncated = shown.len() < total;
    loop {
        let meta = json!({
            "shape": "matches",
            "files": files,
            "truncated": truncated,
            "total": total,
        });
        if files.len() <= 1 || search::serialized_size(&meta) <= MAX_META_BYTES {
            return meta;
        }
        files.pop();
        truncated = true;
    }
}

impl Tool for Grep {
    fn schema(&self) -> &ToolSchema {
        &self.0
    }

    fn timeout(&self) -> Option<Duration> {
        Some(Duration::from_secs(30))
    }

    fn execute(&self, arguments: &Object, call: &ToolCall<'_>) -> Result<ToolOutput, ToolError> {
        let pattern = text(arguments, "pattern").unwrap_or_default();
        let path = text(arguments, "path");
        let include = text(arguments, "include");
        if pattern.is_empty() {
            return Err(ToolError::new("pattern must be a non-empty string"));
        }
        if path.is_some_and(|path| js::trim(path).is_empty()) {
            return Err(ToolError::new("path must be a non-empty string when given"));
        }
        if let Some(include) = include {
            check_include(include)?;
        }
        let mut found = find(pattern, path, include, call)?;
        let total = found.len();
        for found in &mut found {
            found.line = preview(&found.line);
        }
        let shown = &found[..total.min(MAX_MATCHES)];
        let body = if total == 0 {
            "No matches found".to_string()
        } else if total <= MAX_MATCHES {
            format!("Found {total} {}\n\n{}", noun(total), listed(shown))
        } else {
            let session = call.session;
            let whole = format!("Found {total} {}\n\n{}", noun(total), listed(&found));
            let recovery = match session.spill.save(&session.id, "grep-results.txt", &whole) {
                Ok(place) => format!("Full grep result stored at: {place}. {SPILL_HINT}"),
                Err(_) => "The complete result could not be saved; narrow pattern, path, or \
                           include to see more."
                    .to_string(),
            };
            format!(
                "Found {MAX_MATCHES} of {total} matches\n\n{}\n\n({recovery})",
                listed(shown)
            )
        };
        let mut output = ToolOutput::text(body);
        output.meta = Some(meta(shown, total));
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use grep_searcher::sinks::UTF8;

    use super::*;

    #[test]
    fn a_line_longer_than_the_limit_is_an_error_and_not_a_missed_match() {
        let text = format!("{}needle\n", "a".repeat(200_000));
        let search = |longest_line| {
            let mut found = 0;
            let sink = UTF8(|_, _| {
                found += 1;
                Ok(true)
            });
            searcher(false, longest_line)
                .search_reader(matcher("needle").unwrap(), text.as_bytes(), sink)
                .map(|()| found)
                .map_err(|error| error.to_string())
        };
        assert_eq!(search(400_000), Ok(1));
        assert_eq!(
            search(100_000),
            Err("configured allocation limit (100000) exceeded".into())
        );
    }
}

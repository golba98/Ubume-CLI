//! Keeps a session inside its workspace: cleans diagnostic paths, finds path-like references in
//! prompts and shell commands, tells which of them lie outside the workspace and its allowed
//! roots (strictly for shell commands, by context for prompt text), and recognizes destructive
//! shell commands.
//!
//! Path text is handled by Node's `path` rules ([`crate::path`]). Windows and POSIX spellings are
//! recognized on every platform; the working directory of `host` is used only where the
//! reference reads the process's current directory.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde::Serialize;
use ubume_text::js;

use crate::host::Host;
use crate::path::Flavor;
use crate::workspace::workspace_root::{
    normalize_workspace_root, root_of, strip_trailing_separators,
};

/// The characters JavaScript's `\s` matches, as the inside of a character class.
const JS_SPACE: &str =
    r"\t\n\x0B\x0C\r \xA0\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";

/// Compiles a pattern written with `@S` standing for the inside of JavaScript's `\s` class.
fn pattern(source: &str) -> Regex {
    Regex::new(&source.replace("@S", JS_SPACE)).expect("a valid pattern")
}

/// How a path is spelled: with a drive or share, or from `/` or `~/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathStyle {
    Windows,
    Posix,
}

impl PathStyle {
    fn flavor(self) -> Flavor {
        match self {
            PathStyle::Windows => Flavor::Win32,
            PathStyle::Posix => Flavor::Posix,
        }
    }
}

static DRIVE_PREFIX: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[A-Za-z]:[\\/]"));
static DIAGNOSTIC_SUFFIX: LazyLock<Regex> = LazyLock::new(|| pattern(r":([0-9]+)(?::([0-9]+))?$"));
static UNC_PREFIX: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\\\\[^\\/]+[\\/][^\\/]+"));

/// Removes a diagnostic `:line` or `:line:column` suffix, keeping a Windows drive prefix.
pub fn normalize_diagnostic_path(file_path: &str) -> String {
    let (drive, rest) = if DRIVE_PREFIX.is_match(file_path) {
        file_path.split_at(2)
    } else {
        ("", file_path)
    };
    format!("{drive}{}", DIAGNOSTIC_SUFFIX.replace(rest, ""))
}

/// One path reference that lies outside the workspace: as written, and resolved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacePathViolation {
    /// The reference as written.
    pub raw_path: String,
    /// The absolute path it resolves to.
    pub normalized_path: String,
}

/// What [`find_outside_workspace_paths`] found: references outside the workspace, and
/// dependency or cache paths that were recognized and left alone.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutsideWorkspacePaths {
    /// References outside the workspace and the allowed roots.
    pub violations: Vec<WorkspacePathViolation>,
    /// Dependency and cache paths that were left alone.
    pub skipped_external_paths: Vec<String>,
}

/// What may not appear in an unquoted path: whitespace, quotes, `<`, `>` and `|`.
const NOT_PATH_CHARS: &str = r#"@S"'`<>|"#;

static QUOTED_ABSOLUTE_PATH: LazyLock<Regex> = LazyLock::new(|| {
    let prefix = r"(?:[A-Za-z]:[\\/]|\\\\[^\\/\r\n]+[\\/][^\\/\r\n]+[\\/]|/|~/)";
    let body = format!(r#"{prefix}[^"'`\r\n]+?"#);
    pattern(&format!(r#""({body})"|'({body})'|`({body})`"#))
});
static QUOTED_RELATIVE_PATH: LazyLock<Regex> = LazyLock::new(|| {
    let body = r#"\.\.?[\\/][^"'`\r\n]+?"#;
    pattern(&format!(r#""({body})"|'({body})'|`({body})`"#))
});
static WINDOWS_DRIVE_PATH: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        r"(?:^|[@S(\[{{\],;=])([A-Za-z]:[\\/][^{NOT_PATH_CHARS}]+)"
    ))
});
static WINDOWS_UNC_PATH: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        r"(?:^|[@S(\[{{\],;=])(\\\\[^\\/{NOT_PATH_CHARS}]+[\\/][^\\/{NOT_PATH_CHARS}]+(?:[\\/][^{NOT_PATH_CHARS}]+)*)"
    ))
});
static POSIX_ABSOLUTE_PATH: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        r"(?:^|[@S(\[{{\],;=])((?:/|~/)(?:[^/{NOT_PATH_CHARS}]+/)+[^{NOT_PATH_CHARS}]+)"
    ))
});
static RELATIVE_PATH: LazyLock<Regex> = LazyLock::new(|| {
    pattern(&format!(
        r"(?:^|[@S(\[{{\],;=])(\.\.?[\\/](?:[^{NOT_PATH_CHARS}]+(?:[\\/][^{NOT_PATH_CHARS}]+)*))"
    ))
});
static RUST_RELATIVE_DIAGNOSTIC_PATH: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?:^|[@S(\[{\],;=])((?:[A-Za-z0-9_.-]+[\\/])+[A-Za-z0-9_.-]+\.rs(?::[0-9]+(?::[0-9]+)?)?)",
    )
});
static RUST_RELATIVE_DIAGNOSTIC_SHAPE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"^(?:[A-Za-z0-9_.-]+[\\/])+[A-Za-z0-9_.-]+\.rs(?::[0-9]+(?::[0-9]+)?)?$")
});
static TRAILING_PUNCTUATION: LazyLock<Regex> = LazyLock::new(|| pattern(r"[),.;:\]}]+$"));
static EXPLICIT_RELATIVE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\.\.?[\\/]"));
static DIRECTORY_NAVIGATION: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?:^|[;&\n]|&&|\|\|)[@S]*(?i-u:cd|pushd|set-location)(?-u:\b)"));
static CARGO_REGISTRY_INDEX_DIRECTORY: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^index\.crates\.io-[A-Za-z0-9-]+$"));

fn detect_path_style(path_value: &str) -> Option<PathStyle> {
    if DRIVE_PREFIX.is_match(path_value) || UNC_PREFIX.is_match(path_value) {
        Some(PathStyle::Windows)
    } else if path_value.starts_with('/') || path_value.starts_with("~/") {
        Some(PathStyle::Posix)
    } else {
        None
    }
}

fn is_quote(character: char) -> bool {
    matches!(character, '"' | '\'' | '`')
}

/// Removes one quote character from each end, as `/^["'`]|["'`]$/g` does.
fn strip_wrapping_quotes(text: &str) -> &str {
    let rest = text.strip_prefix(is_quote).unwrap_or(text);
    rest.strip_suffix(is_quote).unwrap_or(rest)
}

fn strip_trailing_punctuation(text: &str) -> &str {
    match TRAILING_PUNCTUATION.find(text) {
        Some(found) => &text[..found.start()],
        None => text,
    }
}

fn is_explicit_relative_path(path_value: &str) -> bool {
    EXPLICIT_RELATIVE.is_match(path_value)
}

fn has_rust_relative_diagnostic_shape(path_value: &str) -> bool {
    RUST_RELATIVE_DIAGNOSTIC_SHAPE.is_match(path_value)
}

fn normalized_path_segments(path_value: &str) -> Vec<String> {
    let slashed = normalize_diagnostic_path(path_value).replace('\\', "/");
    crate::path::posix::normalize(&slashed)
        .split('/')
        .filter(|segment| !segment.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Whether a path is in a known dependency or cache location (the Cargo registry or git
/// checkouts, `target`, `node_modules`, package-manager stores, `.cache`) that must not be
/// imported into the workspace.
pub fn is_skipped_external_dependency_path(path_value: &str) -> bool {
    let segments = normalized_path_segments(path_value);
    for (index, segment) in segments.iter().enumerate() {
        let next = segments.get(index + 1).map(String::as_str);
        let after_next = segments.get(index + 2).map(String::as_str);
        if segment == ".cargo" && next == Some("registry") {
            return true;
        }
        if segment == ".cargo" && next == Some("git") && after_next == Some("checkouts") {
            return true;
        }
        if matches!(
            segment.as_str(),
            "target" | "node_modules" | ".pnpm-store" | ".npm" | ".cache"
        ) {
            return true;
        }
    }
    false
}

fn normalize_absolute_path(path_value: &str, style: PathStyle, host: &Host) -> String {
    let flavor = style.flavor();
    let resolved = flavor.normalize(&flavor.resolve(&host.cwd, &[path_value]));
    let root_units = js::utf16_len(root_of(flavor, &resolved));
    strip_trailing_separators(&resolved, root_units).to_string()
}

fn normalize_comparison_path(path_value: &str, style: PathStyle, host: &Host) -> String {
    let normalized = normalize_absolute_path(path_value, style, host);
    match style {
        PathStyle::Windows => normalized.to_lowercase(),
        PathStyle::Posix => normalized,
    }
}

fn normalize_allowed_roots(
    workspace_root: &str,
    allowed_roots: &[String],
    host: &Host,
) -> Vec<String> {
    let normalized_workspace = normalize_workspace_root(workspace_root, host);
    let mut seen = HashSet::new();
    let mut normalized_roots = Vec::new();
    for root in std::iter::once(normalized_workspace.as_str())
        .chain(allowed_roots.iter().map(String::as_str))
    {
        let Some(style) = detect_path_style(root) else {
            continue;
        };
        let normalized_root = normalize_absolute_path(root, style, host);
        let comparison_key = normalize_comparison_path(&normalized_root, style, host);
        if seen.insert(comparison_key) {
            normalized_roots.push(normalized_root);
        }
    }
    normalized_roots
}

/// Resolves path text from a prompt or diagnostic against the workspace. Surrounding quotes
/// are dropped; a drive, share, `/` or `~/` path keeps its own rules, and anything else is
/// resolved under the workspace with its separators changed to the workspace's.
pub fn resolve_workspace_path(path_value: &str, workspace_root: &str, host: &Host) -> String {
    let trimmed = strip_wrapping_quotes(js::trim(path_value));
    let workspace_style = detect_path_style(workspace_root).unwrap_or(PathStyle::Windows);
    if let Some(explicit_style) = detect_path_style(trimmed) {
        return normalize_absolute_path(trimmed, explicit_style, host);
    }
    let flavor = workspace_style.flavor();
    let separator_normalized = match workspace_style {
        PathStyle::Windows => trimmed.replace('/', "\\"),
        PathStyle::Posix => trimmed.replace('\\', "/"),
    };
    normalize_absolute_path(
        &flavor.resolve(&host.cwd, &[workspace_root, &separator_normalized]),
        workspace_style,
        host,
    )
}

/// Whether a path lies inside the workspace, by its spelling alone. Symbolic links are not
/// followed; file access that must not escape through one uses the workspace file checks.
pub fn is_path_inside_workspace(path_value: &str, workspace_root: &str, host: &Host) -> bool {
    let normalized_workspace = normalize_workspace_root(workspace_root, host);
    is_path_inside_allowed_roots(path_value, &normalized_workspace, &[], host)
}

/// Whether a path lies inside the workspace or one of the extra writable roots, by its
/// spelling alone. Windows paths are compared without regard to case.
pub fn is_path_inside_allowed_roots(
    path_value: &str,
    workspace_root: &str,
    allowed_roots: &[String],
    host: &Host,
) -> bool {
    let normalized_workspace = normalize_workspace_root(workspace_root, host);
    let normalized_roots = normalize_allowed_roots(&normalized_workspace, allowed_roots, host);
    let resolved_target = resolve_workspace_path(path_value, &normalized_workspace, host);
    let Some(target_style) = detect_path_style(&resolved_target) else {
        return false;
    };
    for root in &normalized_roots {
        let Some(root_style) = detect_path_style(root) else {
            continue;
        };
        if root_style != target_style {
            continue;
        }
        let flavor = root_style.flavor();
        let root_for_comparison = normalize_comparison_path(root, root_style, host);
        let target_for_comparison = normalize_comparison_path(&resolved_target, root_style, host);
        let relative_path =
            flavor.relative(&host.cwd, &root_for_comparison, &target_for_comparison);
        if relative_path.is_empty()
            || (!relative_path.starts_with("..") && !flavor.is_absolute(&relative_path))
        {
            return true;
        }
    }
    false
}

/// One path-like occurrence and where its cleaned text sits, in bytes.
struct PathReferenceMatch {
    path: String,
    start: usize,
    end: usize,
}

fn path_reference_key(path_value: &str) -> String {
    if detect_path_style(path_value) == Some(PathStyle::Posix) {
        path_value.to_string()
    } else {
        path_value.to_lowercase()
    }
}

/// The path text a match captured: the first group that took part.
fn captured_path<'t>(captures: &Captures<'t>) -> &'t str {
    captures
        .iter()
        .skip(1)
        .flatten()
        .next()
        .map_or("", |group| group.as_str())
}

fn collect_path_reference_matches(text: &str) -> Vec<PathReferenceMatch> {
    let patterns: [&Regex; 7] = [
        &QUOTED_ABSOLUTE_PATH,
        &QUOTED_RELATIVE_PATH,
        &WINDOWS_DRIVE_PATH,
        &WINDOWS_UNC_PATH,
        &POSIX_ABSOLUTE_PATH,
        &RELATIVE_PATH,
        &RUST_RELATIVE_DIAGNOSTIC_PATH,
    ];
    let mut matches = Vec::new();
    for regex in patterns {
        for captures in regex.captures_iter(text) {
            let Some(whole) = captures.get(0) else {
                continue;
            };
            let candidate = captured_path(&captures);
            let cleaned = strip_trailing_punctuation(strip_wrapping_quotes(js::trim(candidate)));
            if cleaned.is_empty()
                || !(detect_path_style(cleaned).is_some()
                    || is_explicit_relative_path(cleaned)
                    || has_rust_relative_diagnostic_shape(cleaned))
            {
                continue;
            }
            // The offsets cover the cleaned path only, so trailing punctuation such as `;`
            // stays a clause boundary for the context checks.
            let start = whole.start()
                + whole.as_str().find(candidate).unwrap_or(0)
                + candidate.find(cleaned).unwrap_or(0);
            matches.push(PathReferenceMatch {
                path: cleaned.to_string(),
                start,
                end: start + cleaned.len(),
            });
        }
    }
    matches
}

/// Every distinct path-like reference in `text`, in the order found. A heuristic for the
/// workspace guard, not a shell parser.
pub fn extract_explicit_path_references(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for reference in collect_path_reference_matches(text) {
        if seen.insert(path_reference_key(&reference.path)) {
            found.push(reference.path);
        }
    }
    found
}

/// Where guarded text came from. Every path-like token in a shell command is a possible
/// target. Prompt prose also mentions paths in explanations, examples and API documentation,
/// so each absolute occurrence there is classified before it counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PathReferenceContext {
    /// A shell command: every path counts.
    #[default]
    Shell,
    /// Prompt text: incidental mentions are passed over.
    Prompt,
}

// A clause with one of these base-form filesystem actions or shell commands targets the path it
// mentions. Past-tense forms are absent on purpose: they describe history, not requested work.
static FILESYSTEM_OPERATION: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?-u:\b)(?i-u:(?:re)?(?:create|write|edit|modify|update|change|fix|patch|replace|add|append|delete|remove|rm|rmdir|move|mv|copy|cp|rename|read|open|cat|type|load|save|store|put|output|overwrite|touch|mkdir|chmod|chown|ln|symlink|link|extract|unzip|untar|import|use|run|execute|exec|source|install|cd|navigate|list|ls|access|inspect|view|show|see|check|look|scan|search|grep|find|print|display|dump|download|upload|generate|scaffold|clean|purge|wipe|truncate|format|mount|sync|send|attach|commit|push|deploy))(?-u:\b)",
    )
});
// Wording that marks a clause as describing past or example state rather than requesting work.
static EXPLANATORY_MARKER: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?-u:\b)(?i-u:was|were|previously|originally|formerly|historical|historically|legacy|old|older|outdated|deprecated|used to|for example|for instance|such as)(?-u:\b)",
    )
});
// Wording that marks a path-shaped token as an HTTP route rather than a filesystem location.
static HTTP_CONTEXT: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"(?-u:\b)(?i-u:endpoints?|routes?|api|urls?|https?|webhooks?)(?-u:\b)")
});
static HTTP_METHOD_BEFORE_PATH: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?-u:\b)(?:GET|POST|PUT|PATCH|HEAD|OPTIONS)[@S]+$"));
// Route template segments such as `{ig-user-id}` or `:id`. A single identifier only, so shell
// brace expansion (`/etc/{passwd,shadow}`) is never taken for a template.
static ROUTE_PLACEHOLDER_SEGMENT: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^(?:\{[A-Za-z_][A-Za-z0-9_-]*\}|:[A-Za-z_][A-Za-z0-9_-]*)$"));
static ROUTE_QUERY: LazyLock<Regex> = LazyLock::new(|| pattern(r"\?[A-Za-z_][A-Za-z0-9_.-]*="));
static TRAILING_QUOTES: LazyLock<Regex> = LazyLock::new(|| pattern(r#"[`"']+$"#));

fn is_route_template(path_value: &str) -> bool {
    let route_path = path_value.split('?').next().unwrap_or("");
    ROUTE_QUERY.is_match(path_value)
        || route_path
            .split('/')
            .any(|segment| ROUTE_PLACEHOLDER_SEGMENT.is_match(segment))
}

/// Whether the character starting at byte `index` ends a clause.
fn is_clause_boundary(text: &str, index: usize) -> bool {
    let mut rest = text[index..].chars();
    match rest.next() {
        Some('\n' | ';' | '!' | '?') => true,
        Some('.') => rest.next().is_some_and(js::is_whitespace),
        _ => false,
    }
}

/// The clause around an occurrence, without the path text itself.
fn surrounding_clause(text: &str, start: usize, end: usize) -> (&str, &str) {
    let mut clause_start = start;
    while let Some(previous) = text[..clause_start].chars().next_back() {
        let previous_start = clause_start - previous.len_utf8();
        if is_clause_boundary(text, previous_start) {
            break;
        }
        clause_start = previous_start;
    }
    let mut clause_end = end;
    while let Some(next) = text[clause_end..].chars().next() {
        if is_clause_boundary(text, clause_end) {
            break;
        }
        clause_end += next.len_utf8();
    }
    (&text[clause_start..start], &text[end..clause_end])
}

/// Whether a prompt occurrence is an incidental mention rather than an operation target.
/// Only positive evidence makes a mention incidental; explicit relative paths never are.
fn is_incidental_prompt_reference(
    text: &str,
    reference: &PathReferenceMatch,
    workspace_style: PathStyle,
) -> bool {
    let Some(style) = detect_path_style(&reference.path) else {
        return false;
    };
    // A POSIX host cannot address drive-letter or share paths: writing one creates a literal
    // file in the working directory. The reverse does not hold: `/etc/x` resolves on Windows.
    if style == PathStyle::Windows && workspace_style == PathStyle::Posix {
        return true;
    }
    if style == PathStyle::Posix && is_route_template(&reference.path) {
        return true;
    }
    let (before, after) = surrounding_clause(text, reference.start, reference.end);
    let clause = format!("{before} {after}");
    if FILESYSTEM_OPERATION.is_match(&clause) {
        return false;
    }
    EXPLANATORY_MARKER.is_match(&clause)
        || HTTP_CONTEXT.is_match(&clause)
        || HTTP_METHOD_BEFORE_PATH.is_match(&TRAILING_QUOTES.replace(before, ""))
}

/// The short form of a dependency or cache path for a notice: the part after the Cargo
/// registry index or git checkouts folder, else the file name.
pub fn format_skipped_dependency_path(path_value: &str) -> String {
    let slashed = path_value.replace('\\', "/");
    let parts: Vec<&str> = slashed.split('/').collect();
    let position = |name: &str| parts.iter().position(|part| *part == name);
    if let Some(registry) = position("registry")
        && parts.get(registry + 1) == Some(&"src")
        && CARGO_REGISTRY_INDEX_DIRECTORY.is_match(parts.get(registry + 2).copied().unwrap_or(""))
    {
        return parts[registry + 3..].join("/");
    }
    if let Some(git) = position("git")
        && parts.get(git + 1) == Some(&"checkouts")
    {
        return parts[git + 2..].join("/");
    }
    parts
        .last()
        .map_or_else(|| path_value.to_string(), |part| (*part).to_string())
}

/// The explicit path references in `text` that lie outside the workspace and the allowed
/// roots, each counted once, plus the dependency and cache paths that were left alone. In a
/// prompt a path is passed over only when every one of its occurrences is incidental.
pub fn find_outside_workspace_paths(
    text: &str,
    workspace_root: &str,
    allowed_roots: &[String],
    context: PathReferenceContext,
    host: &Host,
) -> OutsideWorkspacePaths {
    let mut result = OutsideWorkspacePaths::default();
    let workspace_style = detect_path_style(workspace_root).unwrap_or(PathStyle::Windows);
    // A shell command is checked strictly: dependency and cache folders are not passed over.
    let allow_skip_dependency_paths = context != PathReferenceContext::Shell;

    let mut references: Vec<(String, bool)> = Vec::new();
    let mut positions: HashMap<String, usize> = HashMap::new();
    for reference in collect_path_reference_matches(text) {
        let incidental = context == PathReferenceContext::Prompt
            && is_incidental_prompt_reference(text, &reference, workspace_style);
        let key = path_reference_key(&reference.path);
        match positions.get(&key) {
            Some(&position) => references[position].1 &= incidental,
            None => {
                positions.insert(key, references.len());
                references.push((reference.path, incidental));
            }
        }
    }

    let mut seen = HashSet::new();
    for (raw_path, incidental) in references {
        if incidental {
            continue;
        }
        let clean_path = normalize_diagnostic_path(&raw_path);
        if allow_skip_dependency_paths && is_skipped_external_dependency_path(&clean_path) {
            result.skipped_external_paths.push(clean_path);
            continue;
        }
        if is_path_inside_allowed_roots(&clean_path, workspace_root, allowed_roots, host) {
            continue;
        }
        let clean_style = detect_path_style(&clean_path);
        let explicit_style = clean_style.unwrap_or(workspace_style);
        let normalized_path = if clean_style.is_some() {
            normalize_absolute_path(&clean_path, explicit_style, host)
        } else {
            resolve_workspace_path(&clean_path, workspace_root, host)
        };
        if allow_skip_dependency_paths && is_skipped_external_dependency_path(&normalized_path) {
            result.skipped_external_paths.push(normalized_path);
            continue;
        }
        let comparison_key = match explicit_style {
            PathStyle::Windows => normalized_path.to_lowercase(),
            PathStyle::Posix => normalized_path.clone(),
        };
        if seen.insert(comparison_key) {
            result.violations.push(WorkspacePathViolation {
                raw_path,
                normalized_path,
            });
        }
    }
    result
}

/// Whether a shell command changes directory (`cd`, `pushd`, `Set-Location`), which the
/// workspace guard does not allow.
pub fn contains_directory_navigation_command(command: &str) -> bool {
    DIRECTORY_NAVIGATION.is_match(command)
}

fn format_outside_path_block_message(
    heading: &str,
    workspace_root: &str,
    violations: &[WorkspacePathViolation],
    allowed_roots: &[String],
    host: &Host,
) -> String {
    let normalized_workspace = normalize_workspace_root(workspace_root, host);
    let comparison_key = |root: &str| {
        normalize_comparison_path(
            root,
            detect_path_style(root).unwrap_or(PathStyle::Windows),
            host,
        )
    };
    let workspace_key = comparison_key(&normalized_workspace);
    let extra_roots: Vec<String> =
        normalize_allowed_roots(&normalized_workspace, allowed_roots, host)
            .into_iter()
            .filter(|root| comparison_key(root) != workspace_key)
            .collect();
    let paths = violations
        .iter()
        .map(|item| format!("  - {}", item.normalized_path))
        .collect::<Vec<_>>()
        .join("\n");
    let extra_roots_block = (!extra_roots.is_empty()).then(|| {
        std::iter::once("Allowed writable roots:".to_string())
            .chain(extra_roots.iter().map(|root| format!("  - {root}")))
            .collect::<Vec<_>>()
            .join("\n")
    });
    [
        Some(heading.to_string()),
        Some(format!("Locked workspace: {normalized_workspace}")),
        extra_roots_block,
        Some("Outside path references:".to_string()),
        Some(paths),
        Some(
            "Use relative paths inside this workspace, or relaunch the CLI from the folder you want to edit."
                .to_string(),
        ),
    ]
    .into_iter()
    .flatten()
    .filter(|line| !line.is_empty())
    .collect::<Vec<_>>()
    .join("\n")
}

/// The message that blocks a prompt naming paths outside the workspace, or `None` when it
/// may run. Mentions classified as incidental (unreachable foreign-platform paths, HTTP route
/// templates, explanatory clauses without a filesystem action) do not block; tool-call and
/// sandbox checks still apply during the run.
pub fn get_prompt_workspace_guard_message(
    prompt: &str,
    workspace_root: &str,
    allowed_roots: &[String],
    host: &Host,
) -> Option<String> {
    let found = find_outside_workspace_paths(
        prompt,
        workspace_root,
        allowed_roots,
        PathReferenceContext::Prompt,
        host,
    );
    if found.violations.is_empty() {
        return None;
    }
    Some(format_outside_path_block_message(
        "Run blocked: this session can only work inside the locked workspace.",
        workspace_root,
        &found.violations,
        allowed_roots,
        host,
    ))
}

/// The message that blocks a shell command which changes directory or names paths outside
/// the workspace, or `None` when it may run. The command is never executed.
pub fn get_shell_workspace_guard_message(
    command: &str,
    workspace_root: &str,
    allowed_roots: &[String],
    host: &Host,
) -> Option<String> {
    if contains_directory_navigation_command(command) {
        return Some(
            [
                "Shell command blocked: this session is locked to the launch folder.".to_string(),
                format!(
                    "Locked workspace: {}",
                    normalize_workspace_root(workspace_root, host)
                ),
                "Directory-changing commands like cd, Set-Location, and pushd are disabled here."
                    .to_string(),
            ]
            .join("\n"),
        );
    }
    let found = find_outside_workspace_paths(
        command,
        workspace_root,
        allowed_roots,
        PathReferenceContext::Shell,
        host,
    );
    if found.violations.is_empty() {
        return None;
    }
    Some(format_outside_path_block_message(
        "Shell command blocked: it references paths outside the locked workspace.",
        workspace_root,
        &found.violations,
        allowed_roots,
        host,
    ))
}

static DANGEROUS_SHELL_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"(?-u:\b)(?i-u:rm)[@S]+(?:[^\n;|&]*[@S])?(?i-u:-[a-z]*r[a-z]*|--recursive)(?-u:\b)",
        r"(?-u:\b)(?i-u:sudo)(?-u:\b)",
        r"(?-u:\b)(?i-u:doas)(?-u:\b)",
        r"(?-u:\b)(?i-u:dd)[@S]+[^\n\r\x{2028}\x{2029}]*(?-u:\b)(?i-u:of)=",
        r"(?-u:\b)(?i-u:mkfs(?:\.[a-z0-9]+)?)(?-u:\b)",
        r"(?-u:\b)(?i-u:shutdown)(?-u:\b)",
        r"(?-u:\b)(?i-u:reboot)(?-u:\b)",
        r"(?-u:\b)(?i-u:poweroff)(?-u:\b)",
        r"(?-u:\b)(?i-u:chmod)[@S]+(?i-u:-r)[@S]+777(?-u:\b)",
        r":\(\)[@S]*\{[@S]*:\|:[@S]*&[@S]*\}[@S]*;",
        r">[@S]*/(?i-u:dev)/(?i-u:sd|hd|nvme|disk)",
    ]
    .into_iter()
    .map(pattern)
    .collect()
});

/// Whether a shell command matches a destructive pattern (recursive `rm`, `sudo`, `dd of=`,
/// `mkfs`, shutdown, a fork bomb, writes to a disk device, …). The caller decides whether to
/// refuse it or ask.
pub fn is_dangerous_shell_command(command: &str) -> bool {
    DANGEROUS_SHELL_PATTERNS
        .iter()
        .any(|regex| regex.is_match(command))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapping_quotes_come_off_one_per_end() {
        assert_eq!(strip_wrapping_quotes("\"a\""), "a");
        assert_eq!(strip_wrapping_quotes("\""), "");
        assert_eq!(strip_wrapping_quotes("\"\""), "");
        assert_eq!(strip_wrapping_quotes("'a`"), "a");
        assert_eq!(strip_wrapping_quotes("a"), "a");
        assert_eq!(strip_wrapping_quotes(""), "");
    }

    #[test]
    fn clauses_end_at_sentence_and_command_boundaries() {
        assert_eq!(surrounding_clause("a. b/c; d", 3, 6), (" ", ""));
        assert_eq!(surrounding_clause("x.y /p z", 4, 6), ("x.y ", " z"));
    }
}

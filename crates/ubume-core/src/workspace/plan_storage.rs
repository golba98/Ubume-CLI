//! Reviewed plans: normalizing their markdown for review, and saving and reading plan files
//! in the app's plan folder.

use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::LazyLock;

use regex::{Captures, Regex};
use sha2::{Digest, Sha256};
use ubume_text::js;
use ubume_text::sanitize::{SanitizeOptions, sanitize_terminal_output_with};

use crate::clock::Clock;
use crate::config::atomic_file::create_private_dir_all;
use crate::host::Host;
use crate::providers::codex_transcript::is_noise_line;
use crate::workspace::app_data::resolve_ubume_data_dir;
use crate::workspace::checkpoints::sys;

/// The characters JavaScript's `\s` matches.
const JS_SPACE: &str = r"\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";

fn pattern(source: &str) -> Regex {
    Regex::new(&source.replace("SPACE", JS_SPACE)).expect("a valid plan pattern")
}

static SECTION_LINE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"^[SPACE]*(?:#{1,3}[SPACE]+)?(?:\*\*)?([A-Za-z][A-Za-z0-9 /&-]{0,48})(?:\*\*)?:?[SPACE]*$",
    )
});
static BULLET: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[-*][SPACE]+"));
static NUMBERED: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[0-9]+\.[SPACE]+"));
static ABSOLUTE_WINDOWS_PATH: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"[A-Za-z]:[\\/][^SPACE`),;\]]+"));
static LEADING_SLASHES: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(^|[SPACE(`])/+([A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.-]+)+)"));
static SOURCE_FOLDER: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?:^|/)(src|test|tests|docs|scripts|bin)/"));
static TRAILING_SLASHES: LazyLock<Regex> = LazyLock::new(|| pattern(r"/+$"));
static TRAILING_BACKSLASHES: LazyLock<Regex> = LazyLock::new(|| pattern(r"\\+$"));
static BLANK_RUNS: LazyLock<Regex> = LazyLock::new(|| pattern(r"\n{4,}"));

fn normalize_path_separators(value: &str) -> String {
    value.replace('\\', "/")
}

fn replace_all_literal(value: &str, search: &str, replacement: &str) -> String {
    if search.is_empty() {
        return value.to_string();
    }
    value.replace(search, replacement)
}

/// Removes absolute paths from plan text: the workspace root goes, leaving relative paths,
/// and other Windows paths are cut to their project-looking tail.
fn hide_plan_review_filesystem_details(plan_text: &str, workspace_root: Option<&str>) -> String {
    let mut output = plan_text.to_string();
    let normalized_root = match workspace_root {
        Some(root) if !js::trim(root).is_empty() => TRAILING_SLASHES
            .replace(&normalize_path_separators(js::trim(root)), "")
            .into_owned(),
        _ => String::new(),
    };
    if let (false, Some(root)) = (normalized_root.is_empty(), workspace_root) {
        output = replace_all_literal(&output, &TRAILING_BACKSLASHES.replace(root, ""), "");
        output = replace_all_literal(&normalize_path_separators(&output), &normalized_root, "");
        output = LEADING_SLASHES.replace_all(&output, "$1$2").into_owned();
    }
    ABSOLUTE_WINDOWS_PATH
        .replace_all(&output, |captures: &Captures<'_>| {
            let matched = &captures[0];
            let normalized = normalize_path_separators(matched);
            if let Some(found) = SOURCE_FOLDER.find(&normalized) {
                let start = found.start();
                let start = if normalized[start..].starts_with('/') {
                    start + 1
                } else {
                    start
                };
                return normalized[start..].to_string();
            }
            let parts: Vec<&str> = normalized
                .split('/')
                .filter(|part| !part.is_empty())
                .collect();
            let tail = parts[parts.len().saturating_sub(2)..].join("/");
            if tail.is_empty() {
                matched.to_string()
            } else {
                tail
            }
        })
        .into_owned()
}

/// Plan markdown made ready for review: absolute paths hidden, terminal escapes and noise
/// lines removed, and bold or bare labels turned into `##` headings.
pub fn normalize_plan_review_markdown(plan_text: &str, workspace_root: Option<&str>) -> String {
    let hidden = hide_plan_review_filesystem_details(plan_text, workspace_root);
    let sanitized = sanitize_terminal_output_with(
        &hidden,
        SanitizeOptions {
            preserve_tabs: false,
            tab_size: 2,
        },
    );
    let normalized = ubume_text::normalize_line_breaks(&sanitized);
    let collapsed = BLANK_RUNS.replace_all(&normalized, "\n\n\n");
    let kept: Vec<&str> = collapsed
        .split('\n')
        .filter(|line| !is_noise_line(line))
        .collect();
    let joined = kept.join("\n");
    joined
        .split('\n')
        .map(|line| {
            let trimmed = js::trim(line);
            if let Some(section) = SECTION_LINE.captures(trimmed)
                && !BULLET.is_match(trimmed)
                && !NUMBERED.is_match(trimmed)
            {
                let label = section.get(1).map_or("", |group| group.as_str());
                return format!("## {}", js::trim(label));
            }
            line.to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The folder plan files are saved in: `UBUME_PLAN_DIR` when set, else `plans` in the app's
/// data folder for the host's platform.
pub fn resolve_plan_dir(host: &Host) -> String {
    match host.env.get("UBUME_PLAN_DIR") {
        Some(dir) if !dir.is_empty() => dir.to_string(),
        _ => host.join(&[&resolve_ubume_data_dir(host), "plans"]),
    }
}

/// The first eight hex digits of the SHA-256 of the workspace path, so plans of projects
/// with the same name do not collide.
fn workspace_hash(workspace_root: &str) -> String {
    Sha256::digest(workspace_root.as_bytes())
        .iter()
        .take(4)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The name a plan saved at `now_ms` for a workspace gets, with a random part so two plans of
/// one moment never share a name: `plan-2026-12-08T10-00-00-000Z-1a2b3c4d-5e6f7a8b.md`.
pub fn plan_file_name(now_ms: f64, workspace_root: &str, suffix: &str) -> String {
    let stamp = crate::time::to_iso_string(now_ms)
        .unwrap_or_default()
        .replace([':', '.'], "-");
    format!(
        "plan-{stamp}-{}-{suffix}.md",
        workspace_hash(workspace_root)
    )
}

/// How many names are tried for one plan before giving up.
const SAVE_ATTEMPTS: usize = 5;

/// Four random bytes as eight hex digits.
fn random_suffix() -> String {
    let mut bytes = [0u8; 4];
    if getrandom::fill(&mut bytes).is_err() {
        bytes.copy_from_slice(&uuid::Uuid::new_v4().as_bytes()[..4]);
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Saves a plan in the plan folder (private to the user) as a new file only the user can read,
/// and returns the file's path, or `None` when it could not be written.
pub fn save_plan(
    host: &Host,
    clock: &dyn Clock,
    content: &str,
    workspace_root: &str,
) -> Option<String> {
    save_plan_with(host, clock, content, workspace_root, &mut random_suffix)
}

/// [`save_plan`] with the source of the random part of the name, so a test can fix it. A name
/// that is taken is tried again with a new suffix, up to five times.
pub fn save_plan_with(
    host: &Host,
    clock: &dyn Clock,
    content: &str,
    workspace_root: &str,
    next_suffix: &mut dyn FnMut() -> String,
) -> Option<String> {
    let dir = resolve_plan_dir(host);
    if dir.contains('\0') {
        return None;
    }
    create_private_dir_all(Path::new(&dir)).ok()?;
    for _ in 0..SAVE_ATTEMPTS {
        let name = plan_file_name(clock.now_ms(), workspace_root, &next_suffix());
        let path = host.join(&[&dir, &name]);
        match sys::create_file(Path::new(&path), 0o600, true) {
            Ok(mut file) => {
                file.write_all(content.as_bytes()).ok()?;
                return Some(path);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

/// The text of a plan file, or `None` when it is missing or unreadable.
pub fn read_plan(file_path: &str) -> Option<String> {
    if file_path.contains('\0') || !Path::new(file_path).exists() {
        return None;
    }
    fs::read(file_path)
        .ok()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_become_headings_and_lists_stay() {
        assert_eq!(
            normalize_plan_review_markdown("**Summary**\n- item:\n1. step:\nGoals:", None),
            "## Summary\n- item:\n1. step:\n## Goals"
        );
    }

    #[test]
    fn workspace_and_windows_paths_are_hidden() {
        assert_eq!(
            normalize_plan_review_markdown("Edit /work/app/src/a.ts now", Some("/work/app/")),
            "Edit src/a.ts now"
        );
        assert_eq!(
            normalize_plan_review_markdown("See C:\\Users\\me\\proj\\src\\main.rs.", None),
            "See src/main.rs."
        );
        assert_eq!(
            normalize_plan_review_markdown("See D:\\data\\notes\\x.txt", None),
            "See notes/x.txt"
        );
    }

    #[test]
    fn plan_names_carry_the_time_and_a_workspace_hash() {
        let name = plan_file_name(1_765_188_000_123.0, "/some/workspace", "0a1b2c3d");
        assert!(name.starts_with("plan-2025-12-08T10-00-00-123Z-"), "{name}");
        assert!(name.ends_with("-0a1b2c3d.md"), "{name}");
        assert_eq!(
            name.len(),
            "plan-2025-12-08T10-00-00-123Z-".len() + 8 + 1 + 8 + 3
        );
    }
}

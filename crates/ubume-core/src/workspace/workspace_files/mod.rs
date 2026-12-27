//! Project files a prompt can attach: the listing used for completion (from Git, or from the
//! folder and its `.gitignore` files), fuzzy matching, contained path resolution that refuses
//! links and sensitive or generated paths, reading text files, and expanding attachment
//! tokens in a prompt.

pub mod gitignore;

use std::collections::HashSet;
use std::fs;
use std::io;
use std::process::{Command, Stdio};
use std::sync::LazyLock;

use regex::Regex;
use sha2::{Digest, Sha256};

use crate::env::Platform;
use crate::path::{Flavor, posix, win32};
use crate::process::start;
use crate::session::workbench::FileAttachment;
use crate::workspace::workspace_root::strip_verbatim_prefix;
use gitignore::Ignore;

/// The largest text file that can be attached, and an eighth of the largest expanded prompt.
pub const FILE_TEXT_LIMIT: usize = 1024 * 1024;

/// The most Git output read when listing files; more falls back to walking the folder.
const GIT_OUTPUT_LIMIT: usize = 16 * 1024 * 1024;

/// Folder names that are never listed or attached.
const EXCLUDED: [&str; 10] = [
    ".git",
    ".ubume",
    ".codexa",
    "node_modules",
    "dist",
    "build",
    "coverage",
    ".cache",
    ".next",
    ".turbo",
];

/// The code and wording the reference runtime uses for a file-system error.
fn error_code(error: &io::Error) -> Option<(&'static str, &'static str)> {
    use io::ErrorKind;
    if !Platform::current().is_windows() && error.raw_os_error() == Some(1) {
        return Some(("EPERM", "operation not permitted"));
    }
    Some(match error.kind() {
        ErrorKind::NotFound => ("ENOENT", "no such file or directory"),
        ErrorKind::PermissionDenied => ("EACCES", "permission denied"),
        ErrorKind::AlreadyExists => ("EEXIST", "file already exists"),
        ErrorKind::NotADirectory => ("ENOTDIR", "not a directory"),
        ErrorKind::IsADirectory => ("EISDIR", "illegal operation on a directory"),
        ErrorKind::DirectoryNotEmpty => ("ENOTEMPTY", "directory not empty"),
        ErrorKind::StorageFull => ("ENOSPC", "no space left on device"),
        ErrorKind::ReadOnlyFilesystem => ("EROFS", "read-only file system"),
        ErrorKind::CrossesDevices => ("EXDEV", "cross-device link not permitted"),
        ErrorKind::InvalidFilename => ("ENAMETOOLONG", "name too long"),
        ErrorKind::ResourceBusy => ("EBUSY", "resource busy or locked"),
        ErrorKind::InvalidInput => ("EINVAL", "invalid argument"),
        _ => return None,
    })
}

/// A file-system error worded as the reference runtime words it:
/// `ENOENT: no such file or directory, lstat '/path'`, with `-> 'dest'` for a copy. A `read`
/// names no path.
pub(crate) fn node_fs_error(
    error: &io::Error,
    syscall: &str,
    path: &str,
    dest: Option<&str>,
) -> String {
    let Some((code, description)) = error_code(error) else {
        return error.to_string();
    };
    if syscall == "read" {
        return format!("{code}: {description}, {syscall}");
    }
    match dest {
        Some(dest) => format!("{code}: {description}, {syscall} '{path}' -> '{dest}'"),
        None => format!("{code}: {description}, {syscall} '{path}'"),
    }
}

/// The error of reading a whole file: opening it fails with its path; a folder fails on the
/// read itself.
pub(crate) fn node_read_file_error(error: &io::Error, path: &str) -> String {
    let syscall = if error.kind() == io::ErrorKind::IsADirectory {
        "read"
    } else {
        "open"
    };
    node_fs_error(error, syscall, path, None)
}

static ENV_FILE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(^|/)\.env(?:\.|$)").expect("a valid pattern"));

/// `/^[A-Za-z]:/`: a drive letter, with or without a separator after it.
fn has_drive_letter(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Whether a project path may be listed or attached: relative, written with `/`, without `.`
/// or `..` segments, not absolute or drive-relative on either platform, outside excluded
/// folders and not an `.env` file (folder names and `.env` match in any letter case).
fn safe_project_path(path: &str) -> bool {
    !path.is_empty()
        && !path.contains('\0')
        && !path.contains('\\')
        && !path.starts_with('/')
        && !has_drive_letter(path)
        && !posix::is_absolute(path)
        && !win32::is_absolute(path)
        && path.split('/').all(|part| {
            part != ".." && part != "." && !EXCLUDED.contains(&part.to_lowercase().as_str())
        })
        && !ENV_FILE.is_match(path)
}

/// `realpath` of the workspace root.
fn real_root(root: &str) -> Result<String, String> {
    fs::canonicalize(root)
        .map(|real| strip_verbatim_prefix(&real.to_string_lossy()))
        .map_err(|error| node_fs_error(&error, "realpath", root, None))
}

/// Checks a project path against a resolved root: inside it, and no existing component a
/// symbolic link. Returns the absolute path.
fn contain(base: &str, path: &str, flavor: Flavor) -> Result<String, String> {
    let absolute = flavor.resolve(base, &[base, path]);
    let relative = flavor.relative(base, base, &absolute);
    if relative.is_empty()
        || relative.starts_with(&format!("..{}", flavor.sep()))
        || relative == ".."
        || flavor.is_absolute(&relative)
    {
        return Err("Path is outside the workspace.".to_string());
    }
    let mut current = base.to_string();
    for part in relative.split(flavor.sep()) {
        current = flavor.join(&[&current, part]);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(format!("Symlink paths are unsupported: {path}"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(node_fs_error(&error, "lstat", &current, None)),
        }
    }
    Ok(absolute)
}

/// Resolves a relative project path inside the workspace, refusing traversal, excluded and
/// sensitive paths and existing symbolic-link components. The target need not exist and is
/// not created.
pub fn contained_file(root: &str, path: &str, flavor: Flavor) -> Result<String, String> {
    if !safe_project_path(path) {
        return Err(format!("Unsupported project path: {path}"));
    }
    let base = real_root(root)?;
    contain(&base, path, flavor)
}

/// [`contained_file`] for many paths of one operation: the root is resolved once, but every
/// folder is checked again on each call, so a folder replaced by a link is still caught.
pub struct ContainedFileResolver {
    root: String,
    flavor: Flavor,
    base: Option<Result<String, String>>,
}

impl ContainedFileResolver {
    /// A resolver for the workspace at `root`.
    pub fn new(root: &str, flavor: Flavor) -> ContainedFileResolver {
        ContainedFileResolver {
            root: root.to_string(),
            flavor,
            base: None,
        }
    }

    /// Resolves one project path, as [`contained_file`] does.
    pub fn resolve(&mut self, path: &str) -> Result<String, String> {
        if !safe_project_path(path) {
            return Err(format!("Unsupported project path: {path}"));
        }
        let base = self
            .base
            .get_or_insert_with(|| real_root(&self.root))
            .clone()?;
        contain(&base, path, self.flavor)
    }
}

/// Sorts as JavaScript's default `sort` does: by UTF-16 code units.
fn sort_utf16(paths: &mut [String]) {
    paths.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
}

/// The project files Git reports (tracked and untracked, not ignored), or `None` when Git
/// cannot say.
fn git_files(root: &str, git: &str) -> Option<Vec<String>> {
    let mut command = Command::new(git);
    command
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
            ".",
        ])
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = start::spawn(&mut command).ok()?.wait_with_output().ok()?;
    if !output.status.success() || output.stdout.len() > GIT_OUTPUT_LIMIT {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut files: Vec<String> = text
        .split('\0')
        .filter(|path| safe_project_path(path))
        .map(str::to_string)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    sort_utf16(&mut files);
    Some(files)
}

/// Lists the project files that can be attached, sorted: from Git when the folder is in a
/// repository, else by walking it and applying every `.gitignore` on the way. Sensitive and
/// generated paths are left out.
pub fn list_workspace_files(root: &str, flavor: Flavor) -> Result<Vec<String>, String> {
    list_workspace_files_with(root, Some("git"), flavor)
}

/// [`list_workspace_files`] with the Git executable to ask, or `None` to walk the folder.
pub fn list_workspace_files_with(
    root: &str,
    git: Option<&str>,
    flavor: Flavor,
) -> Result<Vec<String>, String> {
    if let Some(files) = git.and_then(|git| git_files(root, git)) {
        return Ok(files);
    }
    let mut files = Vec::new();
    walk(root, "", &[], flavor, &mut files)?;
    sort_utf16(&mut files);
    Ok(files)
}

/// The `.gitignore` rules in force in a folder, each with the folder it was found in.
type RuleStack<'a> = [(String, std::rc::Rc<Ignore>)];

fn walk(
    root: &str,
    dir: &str,
    rules: &RuleStack<'_>,
    flavor: Flavor,
    files: &mut Vec<String>,
) -> Result<(), String> {
    let content = fs::read(flavor.join(&[root, dir, ".gitignore"]))
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();
    let mut current: Vec<(String, std::rc::Rc<Ignore>)> = rules.to_vec();
    if !content.is_empty() {
        current.push((dir.to_string(), std::rc::Rc::new(Ignore::new(&content))));
    }
    let folder = flavor.join(&[root, dir]);
    let entries =
        fs::read_dir(&folder).map_err(|error| node_fs_error(&error, "scandir", &folder, None))?;
    for entry in entries {
        let entry = entry.map_err(|error| node_fs_error(&error, "scandir", &folder, None))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = if dir.is_empty() {
            name
        } else {
            format!("{dir}/{name}")
        };
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !safe_project_path(&path) || kind.is_symlink() {
            continue;
        }
        let mut ignored = false;
        for (base, matcher) in &current {
            let relative = flavor.relative(
                root,
                &flavor.join(&[root, base]),
                &flavor.join(&[root, &path]),
            );
            let tested = format!(
                "{}{}",
                relative.split(flavor.sep()).collect::<Vec<_>>().join("/"),
                if kind.is_dir() { "/" } else { "" }
            );
            let result = matcher.test(&tested)?;
            if result.ignored {
                ignored = true;
            } else if result.unignored {
                ignored = false;
            }
        }
        if ignored {
            continue;
        }
        if kind.is_dir() {
            walk(root, &path, &current, flavor, files)?;
        } else if kind.is_file() {
            files.push(path);
        }
    }
    Ok(())
}

/// The position of `needle` in `haystack` at or after `from`, in UTF-16 units.
fn index_of(haystack: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    if needle.is_empty() {
        return Some(from.min(haystack.len()));
    }
    (from..=haystack.len().saturating_sub(needle.len()))
        .find(|&start| haystack[start..].starts_with(needle))
}

/// Up to 30 project paths containing the characters of `query` in order, best first: the
/// fewer characters skipped, and the shorter the path, the better.
pub fn fuzzy_files(paths: &[String], query: &str) -> Vec<String> {
    let needle = query.to_lowercase();
    let mut scored: Vec<(f64, &String)> = paths
        .iter()
        .filter_map(|path| {
            let lower: Vec<u16> = path.to_lowercase().encode_utf16().collect();
            let mut cursor = 0usize;
            let mut score = 0usize;
            for character in needle.chars() {
                let mut buffer = [0u16; 2];
                let unit = character.encode_utf16(&mut buffer);
                let index = index_of(&lower, unit, cursor)?;
                score += index - cursor;
                cursor = index + 1;
            }
            let length = path.encode_utf16().count();
            Some((score as f64 + length as f64 / 1000.0, path))
        })
        .collect();
    scored.sort_by(|left, right| {
        left.0
            .partial_cmp(&right.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| ubume_text::js::locale_compare(left.1, right.1))
    });
    scored
        .into_iter()
        .take(30)
        .map(|(_, path)| path.clone())
        .collect()
}

/// Reads a regular project file of at most 1 MiB as UTF-8 text, with the SHA-256 of its
/// bytes. Links, binary files, larger files and invalid UTF-8 are refused.
pub fn read_file_attachment(
    root: &str,
    path: &str,
    flavor: Flavor,
) -> Result<FileAttachment, String> {
    let absolute = contained_file(root, path, flavor)?;
    let metadata = fs::symlink_metadata(&absolute)
        .map_err(|error| node_fs_error(&error, "lstat", &absolute, None))?;
    if !metadata.is_file() || metadata.len() > FILE_TEXT_LIMIT as u64 {
        return Err(format!(
            "{path}: attach a regular text file no larger than 1 MiB."
        ));
    }
    let bytes = fs::read(&absolute).map_err(|error| node_read_file_error(&error, &absolute))?;
    if bytes.len() > FILE_TEXT_LIMIT {
        return Err(format!(
            "{path}: file grew beyond the text attachment limit."
        ));
    }
    if bytes.contains(&0) {
        return Err(format!("{path}: binary files cannot be attached as text."));
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| "The encoded data was not valid for encoding utf-8".to_string())?;
    let content = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let hash: String = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(FileAttachment {
        path: path.to_string(),
        content: Some(content.to_string()),
        hash: Some(hash),
    })
}

const PROMPT_LIMIT_MESSAGE: &str = "Attached text exceeds the 8 MiB prompt limit.";

/// Replaces each registered attachment token in `value` with the file's text, wrapped in a
/// `<file path="…">` block. The prompt is scanned once, so inserted text is never expanded
/// again, and the whole result may not exceed 8 MiB. An attachment without text is read from
/// the workspace.
pub fn expand_file_attachments(
    value: &str,
    registry: &[(String, FileAttachment)],
    root: &str,
    flavor: Flavor,
) -> Result<String, String> {
    let limit = 8 * FILE_TEXT_LIMIT as i64;
    let mut replacements: Vec<(String, String)> = Vec::new();
    let mut expanded_bytes = value.len() as i64;
    if expanded_bytes > limit {
        return Err(PROMPT_LIMIT_MESSAGE.to_string());
    }
    for (token, attachment) in registry {
        if token.is_empty() || !value.contains(token.as_str()) {
            continue;
        }
        let loaded = match &attachment.content {
            Some(_) => attachment.clone(),
            None => read_file_attachment(root, &attachment.path, flavor)?,
        };
        let replacement = format!(
            "\n<file path={}>\n{}\n</file>\n",
            ubume_json::stringify(&ubume_json::Value::String(loaded.path.clone())),
            loaded.content.as_deref().unwrap_or("undefined")
        );
        let occurrences = value.matches(token.as_str()).count() as i64;
        expanded_bytes += occurrences * (replacement.len() as i64 - token.len() as i64);
        if expanded_bytes > limit {
            return Err(PROMPT_LIMIT_MESSAGE.to_string());
        }
        match replacements
            .iter_mut()
            .find(|(existing, _)| existing == token)
        {
            Some(slot) => slot.1 = replacement,
            None => replacements.push((token.clone(), replacement)),
        }
    }
    // Longest first; equal lengths keep their order.
    let mut tokens: Vec<&(String, String)> = replacements.iter().collect();
    tokens.sort_by_key(|(token, _)| std::cmp::Reverse(token.encode_utf16().count()));
    let mut out = String::new();
    let mut total = 0i64;
    let mut append = |text: &str, out: &mut String| -> Result<(), String> {
        total += text.len() as i64;
        if total > limit {
            return Err(PROMPT_LIMIT_MESSAGE.to_string());
        }
        out.push_str(text);
        Ok(())
    };
    let mut cursor = 0;
    while cursor < value.len() {
        let mut next = value.len();
        let mut found: Option<&(String, String)> = None;
        for entry in &tokens {
            if let Some(offset) = value[cursor..].find(entry.0.as_str())
                && cursor + offset < next
            {
                next = cursor + offset;
                found = Some(entry);
            }
        }
        append(&value[cursor..next], &mut out)?;
        let Some((token, replacement)) = found else {
            break;
        };
        append(replacement, &mut out)?;
        cursor = next + token.len();
    }
    Ok(out)
}

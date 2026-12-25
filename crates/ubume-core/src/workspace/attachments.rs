//! Attachments from outside the workspace: recognizes images, copies external files and
//! pasted clipboard images into the app's attachment folder under collision-free names, and
//! rewrites the prompt to point at the copies.

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use crate::config::atomic_file::create_private_dir_all;
use crate::path::Flavor;
use crate::workspace::checkpoints::sys;
use crate::workspace::workspace_files::node_fs_error;
use crate::workspace::workspace_guard::{
    is_skipped_external_dependency_path, normalize_diagnostic_path,
};

/// How many names are tried for one copy before giving up, in case others take them first.
const ALLOCATION_ATTEMPTS: usize = 16;

const IMAGE_EXTENSIONS: [&str; 9] = [
    ".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp", ".tiff", ".tif", ".svg",
];

/// Whether `file_path` has an image extension, in any case. The contents are not looked at.
pub fn is_image_file(file_path: &str, flavor: Flavor) -> bool {
    let extension = flavor.extname(file_path).to_lowercase();
    IMAGE_EXTENSIONS.contains(&extension.as_str())
}

/// The first free name for a copy of `src_path` in `attachments_dir`: the same file name, then
/// `name-1.ext`, `name-2.ext`, … Nothing is created or reserved; the caller writes the file.
pub fn resolve_attachment_dest_path(
    src_path: &str,
    attachments_dir: &str,
    flavor: Flavor,
) -> String {
    let extension = flavor.extname(src_path);
    let base = flavor.basename(src_path, Some(extension));
    let mut dest = flavor.join(&[attachments_dir, &format!("{base}{extension}")]);
    let mut counter = 1u64;
    while Path::new(&dest).exists() {
        dest = flavor.join(&[attachments_dir, &format!("{base}-{counter}{extension}")]);
        counter += 1;
    }
    dest
}

/// Copies an external file into the attachment folder and returns the copy's path. A
/// diagnostic `:line:column` suffix is ignored. Dependency and cache paths, missing paths and
/// anything that is not a regular file give `Ok(None)`; failing to create the folder or copy
/// the file is an error.
pub fn import_external_file(
    src_path: &str,
    attachments_dir: &str,
    flavor: Flavor,
) -> Result<Option<String>, String> {
    let normalized = normalize_diagnostic_path(src_path);
    if is_skipped_external_dependency_path(&normalized) {
        return Ok(None);
    }
    match fs::metadata(&normalized) {
        Ok(metadata) if metadata.is_file() => {}
        _ => return Ok(None),
    }
    create_private_dir_all(Path::new(attachments_dir))
        .map_err(|error| node_fs_error(&error, "mkdir", attachments_dir, None))?;
    for _ in 0..ALLOCATION_ATTEMPTS {
        let dest_path = resolve_attachment_dest_path(&normalized, attachments_dir, flavor);
        match copy_exclusive(&normalized, &dest_path) {
            Ok(()) => return Ok(Some(dest_path)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(node_fs_error(
                    &error,
                    "copyfile",
                    &normalized,
                    Some(&dest_path),
                ));
            }
        }
    }
    Err(format!(
        "Could not allocate unique attachment filename in {attachments_dir}"
    ))
}

/// Copies `src` to a new file `dest` that only the user can read; an existing `dest`, a link
/// included, is `AlreadyExists` and is never written through.
fn copy_exclusive(src: &str, dest: &str) -> io::Result<()> {
    let mut source = fs::File::open(src)?;
    let mut file = sys::create_file(Path::new(dest), 0o600, true)?;
    io::copy(&mut source, &mut file)?;
    Ok(())
}

/// Saves pasted clipboard PNG bytes as a new file only the user can read in the attachment
/// folder and returns its path.
pub fn save_clipboard_image(
    data: &[u8],
    attachments_dir: &str,
    flavor: Flavor,
) -> Result<String, String> {
    create_private_dir_all(Path::new(attachments_dir))
        .map_err(|error| node_fs_error(&error, "mkdir", attachments_dir, None))?;
    for _ in 0..ALLOCATION_ATTEMPTS {
        let dest_path =
            resolve_attachment_dest_path("clipboard-image.png", attachments_dir, flavor);
        match sys::create_file(Path::new(&dest_path), 0o600, true) {
            Ok(mut file) => {
                file.write_all(data)
                    .map_err(|error| node_fs_error(&error, "write", &dest_path, None))?;
                return Ok(dest_path);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(node_fs_error(&error, "open", &dest_path, None)),
        }
    }
    Err(format!(
        "Could not allocate unique clipboard image filename in {attachments_dir}"
    ))
}

/// One path in a prompt and what replaces it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedPath {
    /// The path as the prompt mentions it.
    pub raw_path: String,
    /// The path of the copy.
    pub replacement_path: String,
}

/// Replaces every mention of each imported path with its copy. Quoted mentions go first so
/// their quotes are consumed; a replacement holding whitespace is quoted.
pub fn rewrite_prompt_with_imported_paths(prompt: &str, replacements: &[ImportedPath]) -> String {
    let mut result = prompt.to_string();
    for ImportedPath {
        raw_path,
        replacement_path,
    } in replacements
    {
        let quoted = if replacement_path.chars().any(ubume_text::js::is_whitespace) {
            format!("\"{replacement_path}\"")
        } else {
            replacement_path.clone()
        };
        result = split_join(&result, &format!("\"{raw_path}\""), &quoted);
        result = split_join(&result, &format!("'{raw_path}'"), &quoted);
        result = split_join(&result, raw_path, &quoted);
    }
    result
}

/// `text.split(separator).join(replacement)`. An empty separator puts the replacement between
/// every UTF-16 unit; the two halves of a character outside the Basic Multilingual Plane
/// cannot stand alone in a Rust string, so each becomes U+FFFD, as it would once encoded.
fn split_join(text: &str, separator: &str, replacement: &str) -> String {
    if !separator.is_empty() {
        return text.replace(separator, replacement);
    }
    let mut joined = String::new();
    for (index, character) in text.chars().enumerate() {
        if index > 0 {
            joined.push_str(replacement);
        }
        if character.len_utf16() == 2 {
            joined.push('\u{FFFD}');
            joined.push_str(replacement);
            joined.push('\u{FFFD}');
        } else {
            joined.push(character);
        }
    }
    joined
}

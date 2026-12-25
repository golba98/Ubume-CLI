//! Importing data left by the app under its previous name, without ever changing the source.
//!
//! The import copies only what the destination lacks and never replaces a current file. A
//! receipt per source remembers what was imported, so a file the user deleted afterwards is not
//! brought back, and a source that finished is not walked again. Failed entries stay retryable.
//! A whole conversation folder is staged and published in one rename, so two generations of a
//! conversation are never mixed. Nothing read from the source is logged.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use sha2::{Digest, Sha256};
use ubume_json::Value;

use crate::config::atomic_file::{write_text_file_atomic, write_text_file_if_absent};
use crate::env::Platform;
use crate::path::Flavor;
use crate::process::command_runner::sys::create_private_dir;
use crate::workspace::ownership::process_exists;

const STATE_DIRECTORY: &str = ".identity-migration";

/// A failed step. The reason is never shown: a failure only marks the import incomplete.
#[derive(Debug)]
struct Failure;

impl From<io::Error> for Failure {
    fn from(_: io::Error) -> Failure {
        Failure
    }
}

type Step<T = ()> = Result<T, Failure>;

/// Whether anything is at `path`, links included. Errors other than absence fail.
fn exists(path: &str) -> Step<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(Failure),
    }
}

/// Creates `path` and its missing ancestors, each private to the user, and fails unless every
/// one of them is a real folder rather than a link or file.
fn ensure_directory(path: &str, flavor: Flavor) -> Step {
    let parent = flavor.dirname(path);
    if parent != path {
        ensure_directory(parent, flavor)?;
    }
    if !exists(path)? {
        match create_private_dir(Path::new(path)) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(Failure),
            _ => {}
        }
    }
    if fs::symlink_metadata(path)?.is_dir() {
        Ok(())
    } else {
        Err(Failure)
    }
}

/// Whether `text` is one JSON value, as `JSON.parse` accepts it: no depth limit, and any
/// number, however large.
fn is_json(text: &str) -> bool {
    ubume_json::validate(text).is_ok()
}

/// Fails unless `path` is a regular file whose `.json` or `.jsonl` content parses.
fn validate_file(path: &str) -> Step {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(Failure);
    }
    let read = || -> Step<String> { Ok(String::from_utf8_lossy(&fs::read(path)?).into_owned()) };
    if path.ends_with(".json") && !is_json(&read()?) {
        return Err(Failure);
    }
    if path.ends_with(".jsonl") {
        let text = read()?;
        for line in text.split('\n') {
            if !ubume_text::js::trim(line).is_empty() && !is_json(line) {
                return Err(Failure);
            }
        }
    }
    Ok(())
}

/// Names that belong to a running process or to the import itself, never to the user's data.
fn transient(name: &str) -> bool {
    name == STATE_DIRECTORY
        || [".lock", ".tmp", ".sock", ".pid"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
}

/// Copies `from` to a new file `to` that only the user can read.
fn copy_private(from: &str, to: &str) -> Step {
    let mut source = File::open(from)?;
    write_text_file_atomic(Path::new(to), "")?;
    let mut target = OpenOptions::new().write(true).truncate(true).open(to)?;
    io::copy(&mut source, &mut target)?;
    Ok(())
}

/// The entries of a folder: each name, and whether it is a link, a folder or something else.
fn entries(dir: &str) -> Step<Vec<(String, fs::FileType)>> {
    fs::read_dir(dir)?
        .map(|entry| {
            let entry = entry?;
            Ok((
                entry.file_name().to_string_lossy().into_owned(),
                entry.file_type()?,
            ))
        })
        .collect()
}

/// Copies a whole conversation folder into the staging folder `destination`.
fn stage_record(source: &str, destination: &str, flavor: Flavor) -> Step {
    for (name, kind) in entries(source)? {
        if transient(&name) {
            continue;
        }
        let from = flavor.join(&[source, &name]);
        let to = flavor.join(&[destination, &name]);
        if kind.is_symlink() {
            return Err(Failure);
        }
        if kind.is_dir() {
            create_private_dir(Path::new(&to))?;
            stage_record(&from, &to, flavor)?;
        } else {
            validate_file(&from)?;
            copy_private(&from, &to)?;
        }
    }
    Ok(())
}

/// Creates a new private folder named `prefix` and six random letters or digits.
fn make_temp_dir(prefix: &str) -> Step<String> {
    const CHARACTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    for _ in 0..100 {
        let random = uuid::Uuid::new_v4();
        let suffix: String = random.as_bytes()[..6]
            .iter()
            .map(|byte| char::from(CHARACTERS[usize::from(*byte) % CHARACTERS.len()]))
            .collect();
        let candidate = format!("{prefix}{suffix}");
        match create_private_dir(Path::new(&candidate)) {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(Failure),
        }
    }
    Err(Failure)
}

/// JavaScript's `Number(text)`.
fn js_number(text: &str) -> f64 {
    static DECIMAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[+-]?(?:[0-9]+\.?[0-9]*|\.[0-9]+)(?:[eE][+-]?[0-9]+)?$")
            .expect("a valid pattern")
    });
    let text = ubume_text::js::trim(text);
    if text.is_empty() {
        return 0.0;
    }
    match text {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    for (prefix, radix) in [
        ("0x", 16),
        ("0X", 16),
        ("0o", 8),
        ("0O", 8),
        ("0b", 2),
        ("0B", 2),
    ] {
        if let Some(digits) = text.strip_prefix(prefix) {
            if digits.is_empty() || !digits.chars().all(|digit| digit.is_digit(radix)) {
                return f64::NAN;
            }
            return digits.chars().fold(0.0, |value, digit| {
                value * f64::from(radix) + f64::from(digit.to_digit(radix).unwrap_or(0))
            });
        }
    }
    if DECIMAL.is_match(text) {
        text.parse().unwrap_or(f64::NAN)
    } else {
        f64::NAN
    }
}

/// Whether one path lies inside or at the other.
fn overlaps(parent: &str, child: &str, flavor: Flavor, cwd: &str) -> bool {
    let path = flavor.relative(cwd, parent, child);
    !flavor.is_absolute(&path) && path != ".." && !path.starts_with(&format!("..{}", flavor.sep()))
}

/// Copies what is missing from the previous app-data folder `source` into `destination`,
/// leaving both the originals and existing data alone. Returns whether the import completed,
/// so it need not be tried again in this process; links, malformed JSON, a destination that
/// is not a folder and a live importer elsewhere all leave it incomplete and retryable.
pub fn import_legacy_data(source: &str, destination: &str) -> bool {
    let flavor = if Platform::current().is_windows() {
        Flavor::Win32
    } else {
        Flavor::Posix
    };
    let cwd = std::env::current_dir()
        .map(|cwd| cwd.to_string_lossy().into_owned())
        .unwrap_or_default();
    import_legacy_data_with(source, destination, flavor, &cwd)
}

/// [`import_legacy_data`] with the path rules and working directory to resolve against.
pub fn import_legacy_data_with(source: &str, destination: &str, flavor: Flavor, cwd: &str) -> bool {
    let from = flavor.resolve(cwd, &[source]);
    let to = flavor.resolve(cwd, &[destination]);
    if from == to || fs::metadata(&from).is_err() {
        return true;
    }
    if overlaps(&from, &to, flavor, cwd) || overlaps(&to, &from, flavor, cwd) {
        return false;
    }
    let mut import = Import {
        from: &from,
        to: &to,
        flavor,
        cwd,
        completed: Vec::new(),
        receipt: String::new(),
        lock: None,
        successful: true,
    };
    let completed = import.run().unwrap_or(false);
    if let Some(lock) = import.lock {
        // A lock left behind is reclaimed once this process has exited.
        let _ = fs::remove_file(lock);
    }
    completed
}

/// One run of the import.
struct Import<'a> {
    from: &'a str,
    to: &'a str,
    flavor: Flavor,
    cwd: &'a str,
    /// Source-relative paths already imported, in the order they were.
    completed: Vec<String>,
    receipt: String,
    /// The importer lock this run holds.
    lock: Option<String>,
    successful: bool,
}

impl Import<'_> {
    fn run(&mut self) -> Step<bool> {
        let flavor = self.flavor;
        if !fs::symlink_metadata(self.from)?.is_dir() {
            return Ok(false);
        }
        ensure_directory(self.to, flavor)?;
        let state = flavor.join(&[self.to, STATE_DIRECTORY]);
        ensure_directory(&state, flavor)?;
        let key: String = Sha256::digest(self.from.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        self.receipt = flavor.join(&[&state, &format!("{key}.json")]);
        let lock_path = flavor.join(&[&state, &format!("{key}.lock")]);
        if exists(&lock_path)? {
            if !fs::symlink_metadata(&lock_path)?.is_file() {
                return Ok(false);
            }
            let pid = js_number(&String::from_utf8_lossy(&fs::read(&lock_path)?));
            let safe_integer = pid.fract() == 0.0 && pid.abs() <= 9_007_199_254_740_991.0;
            if !safe_integer || pid <= 0.0 {
                return Ok(false);
            }
            // Only an importer that has provably exited gives its lock up.
            if process_exists(pid) != Some(false) {
                return Ok(false);
            }
            fs::remove_file(&lock_path)?;
        }
        if !write_text_file_if_absent(Path::new(&lock_path), &std::process::id().to_string())? {
            return Ok(false);
        }
        self.lock = Some(lock_path);
        let saved = if exists(&self.receipt)? {
            ubume_json::parse_slice(&fs::read(&self.receipt)?).map_err(|_| Failure)?
        } else {
            Value::Object(ubume_json::Map::new())
        };
        if saved.is_null() {
            return Err(Failure);
        }
        if let Some(Value::Array(items)) = saved.get("completed") {
            for item in items.iter().filter_map(Value::as_str) {
                if !self.completed.iter().any(|done| done == item) {
                    self.completed.push(item.to_string());
                }
            }
        }
        if saved.get("done") == Some(&Value::Bool(true)) {
            return Ok(true);
        }
        let from = self.from.to_string();
        self.walk(&from)?;
        if self.successful {
            self.write_receipt(true)?;
        }
        Ok(self.successful)
    }

    fn write_receipt(&self, done: bool) -> Step {
        let receipt = ubume_json::json!({ "completed": self.completed, "done": done });
        write_text_file_atomic(Path::new(&self.receipt), &ubume_json::stringify(&receipt))?;
        Ok(())
    }

    fn remember(&mut self, relative: &str) -> Step {
        if !self.completed.iter().any(|done| done == relative) {
            self.completed.push(relative.to_string());
        }
        self.write_receipt(false)
    }

    fn walk(&mut self, dir: &str) -> Step {
        static RECORD: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^chat_[A-Za-z0-9-]+$").expect("a valid pattern"));
        let flavor = self.flavor;
        for (name, kind) in entries(dir)? {
            if transient(&name) {
                continue;
            }
            let path = flavor.join(&[dir, &name]);
            let relative = flavor.relative(self.cwd, self.from, &path);
            if self.completed.contains(&relative) {
                continue;
            }
            let target = flavor.join(&[self.to, &relative]);
            let outcome = if kind.is_symlink() {
                Err(Failure)
            } else if kind.is_dir() && !RECORD.is_match(&name) {
                ensure_directory(&target, flavor).and_then(|()| self.walk(&path))
            } else {
                self.import_entry(&path, &target, &relative, kind.is_dir())
            };
            if outcome.is_err() {
                self.successful = false;
            }
        }
        Ok(())
    }

    /// Imports one file or one whole conversation folder through a staging folder beside the
    /// target, so the target appears complete or not at all.
    fn import_entry(&mut self, path: &str, target: &str, relative: &str, record: bool) -> Step {
        let flavor = self.flavor;
        let parent = flavor.dirname(target).to_string();
        ensure_directory(&parent, flavor)?;
        if exists(target)? {
            return self.remember(relative);
        }
        let staged = make_temp_dir(&flavor.join(&[&parent, ".ubume-import-"]))?;
        let published = (|| -> Step {
            if record {
                stage_record(path, &staged, flavor)?;
                // A record populated meanwhile makes this fail; it is never merged.
                if !exists(target)? {
                    fs::rename(&staged, target)?;
                }
            } else {
                validate_file(path)?;
                let file = flavor.join(&[&staged, "content"]);
                copy_private(path, &file)?;
                // A link publishes the file in one step and never replaces a current one.
                match fs::hard_link(&file, target) {
                    Err(error) if error.kind() != io::ErrorKind::AlreadyExists => {
                        return Err(Failure);
                    }
                    _ => {}
                }
            }
            Ok(())
        })()
        .and_then(|()| self.remember(relative));
        let cleaned = match fs::remove_dir_all(&staged) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(Failure),
            _ => Ok(()),
        };
        published.and(cleaned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_is_checked_as_json_parse_checks_it() {
        for valid in [
            "{}",
            "[]",
            " 1 ",
            "-0.5e+10",
            "1e400",
            "\"\\u00e9\\n\"",
            "null",
            "true",
            "[1,[2,{\"a\":[]}],{}]",
            "{\"a\":1,\"b\":{\"c\":null}}",
            "\r\n\t[ ]",
        ] {
            assert!(is_json(valid), "{valid:?}");
        }
        for invalid in [
            "",
            "{broken",
            "[1,]",
            "{\"a\":1,}",
            "01",
            "1.",
            ".5",
            "+1",
            "\u{FEFF}{}",
            "'a'",
            "\"tab\there\"",
            "[1] 2",
            "{\"a\"}",
            "nul",
            "\"\\x\"",
            "{1:2}",
            "[",
            "]",
        ] {
            assert!(!is_json(invalid), "{invalid:?}");
        }
        let deep = format!("{}{}", "[".repeat(10_000), "]".repeat(10_000));
        assert!(is_json(&deep));
    }

    #[test]
    fn lock_contents_are_read_as_javascript_numbers() {
        assert_eq!(js_number(" 42\n"), 42.0);
        assert_eq!(js_number(""), 0.0);
        assert_eq!(js_number("0x10"), 16.0);
        assert_eq!(js_number("1e3"), 1000.0);
        assert!(js_number("12abc").is_nan());
        assert!(js_number("inf").is_nan());
        assert_eq!(js_number("-Infinity"), f64::NEG_INFINITY);
    }
}

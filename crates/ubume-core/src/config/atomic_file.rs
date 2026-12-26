//! Whole-file writes that readers never see half done.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use ubume_json::Value;

/// Creates `directory` and its missing parents, private to the user where that applies.
pub fn create_private_dir_all(directory: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(directory)
}

/// The temporary name used beside `path`: a random UUID, so another process cannot guess it.
fn temporary_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".{}.tmp", uuid::Uuid::new_v4()));
    PathBuf::from(name)
}

/// Writes a new file readable by the user only, failing if it exists.
fn create_new(path: &Path, content: &str) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(content.as_bytes())
}

fn parent(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

/// Replaces `path` with `content` in one step: the text goes to a temporary file beside it,
/// which is then renamed over it. Missing directories are created.
pub fn write_text_file_atomic(path: &Path, content: &str) -> io::Result<()> {
    create_private_dir_all(parent(path))?;
    let temporary = temporary_path(path);
    create_new(&temporary, content)?;
    fs::rename(&temporary, path).inspect_err(|_| {
        let _ = fs::remove_file(&temporary);
    })
}

/// Writes `path` only if nothing is there. Returns whether the file was written.
pub fn write_text_file_if_absent(path: &Path, content: &str) -> io::Result<bool> {
    create_private_dir_all(parent(path))?;
    let temporary = temporary_path(path);
    create_new(&temporary, content)?;
    let linked = fs::hard_link(&temporary, path);
    let _ = fs::remove_file(&temporary);
    match linked {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error),
    }
}

/// Writes `value` as JSON indented by two spaces, with no trailing newline, in one step.
pub fn write_json_file_atomic(path: &Path, value: &Value) -> io::Result<()> {
    write_text_file_atomic(path, &ubume_json::stringify_pretty(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_write_replaces_the_file_and_leaves_no_temporary_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("nested/deeper/settings.json");
        write_text_file_atomic(&path, "one").unwrap();
        write_text_file_atomic(&path, "two").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "two");
        let names: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["settings.json"]);
    }

    #[test]
    fn temporary_names_are_random_uuids_beside_the_file() {
        let path = Path::new("/x/settings.json");
        let first = temporary_path(path);
        let second = temporary_path(path);
        assert_ne!(first, second);
        let name = first.to_string_lossy().into_owned();
        let middle = name
            .strip_prefix("/x/settings.json.")
            .and_then(|rest| rest.strip_suffix(".tmp"))
            .expect("the name is the file's, a UUID and .tmp");
        assert!(uuid::Uuid::parse_str(middle).is_ok(), "{middle}");
    }

    #[cfg(unix)]
    #[test]
    fn new_files_and_directories_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("private/file.txt");
        write_text_file_atomic(&path, "x").unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }

    #[test]
    fn writing_if_absent_never_replaces() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("migrated.json");
        assert!(write_text_file_if_absent(&path, "first").unwrap());
        assert!(!write_text_file_if_absent(&path, "second").unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), "first");
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[test]
    fn json_is_written_as_javascript_writes_it() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("data.json");
        write_json_file_atomic(&path, &ubume_json::json!({"b": 1.0, "a": [true, null]})).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "{\n  \"b\": 1,\n  \"a\": [\n    true,\n    null\n  ]\n}"
        );
    }
}

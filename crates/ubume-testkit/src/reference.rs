//! Finds the TypeScript reference for the tests that run it beside the port, and decides what
//! happens when a test cannot run.
//!
//! Without the reference those tests return at once and count as passed, so an ordinary run can
//! be green without them. `UBUME_TEST_STRICT=1` turns every such skip into a failure, and also
//! requires the reference to be the commit recorded in `parity/REFERENCE`, without changes.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// The commit the port is measured against.
const COMMIT: &str = include_str!("../../../parity/REFERENCE");

/// The reasoning level the reference falls back to when nobody chose one. Ubume has none.
pub const BUILT_IN_REASONING: &str = "high";

/// `level` as the reference would have it: its built-in one where Ubume has none. A replay of
/// something that shows the level puts it through this and compares all the rest as it is.
pub fn reference_reasoning(level: &str) -> String {
    if level.is_empty() {
        BUILT_IN_REASONING.to_string()
    } else {
        level.to_string()
    }
}

/// Whether a test that cannot run has to fail.
pub fn strict() -> bool {
    std::env::var_os("UBUME_TEST_STRICT").is_some_and(|value| value == "1")
}

/// Says that the rest of a test does not run here. Fails the test in a strict run.
#[track_caller]
pub fn skip(reason: &str) {
    assert!(!strict(), "a strict run may not skip: {reason}");
    eprintln!("skipped: {reason}");
}

/// The frozen TypeScript reference that `UBUME_TS_ORACLE` names. Tests that compare against the
/// running reference return without it, which a strict run does not allow. A variable that names
/// something else always fails.
#[track_caller]
pub fn oracle_dir() -> Option<PathBuf> {
    static FOUND: OnceLock<Result<Option<PathBuf>, String>> = OnceLock::new();
    let found = FOUND.get_or_init(|| find(std::env::var_os("UBUME_TS_ORACLE"), strict()));
    match found {
        Ok(Some(path)) => Some(path.clone()),
        Ok(None) => {
            skip("UBUME_TS_ORACLE does not name the TypeScript reference");
            None
        }
        Err(problem) => panic!("{problem}"),
    }
}

/// The Chromium that `UBUME_TEST_CHROMIUM` names, for tests that drive a real browser. They
/// return without it, which a strict run does not allow.
#[track_caller]
pub fn chromium() -> Option<PathBuf> {
    let named = std::env::var_os("UBUME_TEST_CHROMIUM").map(PathBuf::from);
    match named {
        Some(path) if path.is_file() => Some(path),
        Some(path) => panic!("UBUME_TEST_CHROMIUM is not a program: {}", path.display()),
        None => {
            skip("UBUME_TEST_CHROMIUM does not name a Chromium");
            None
        }
    }
}

fn find(named: Option<OsString>, strict: bool) -> Result<Option<PathBuf>, String> {
    let Some(path) = named.map(PathBuf::from) else {
        return Ok(None);
    };
    if !path.join("bin/ubume.js").is_file() {
        return Err(format!(
            "UBUME_TS_ORACLE does not hold the reference: {}",
            path.display()
        ));
    }
    if strict {
        let head = git(&path, &["rev-parse", "HEAD"])?;
        if head != COMMIT.trim() {
            return Err(format!(
                "the reference is at {head}, but parity/REFERENCE names {}",
                COMMIT.trim()
            ));
        }
        let changed = git(&path, &["status", "--porcelain", "--untracked-files=no"])?;
        if !changed.is_empty() {
            return Err(format!("the reference has changes:\n{changed}"));
        }
    }
    Ok(Some(path))
}

fn git(folder: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(folder)
        .args(args)
        .output()
        .map_err(|error| format!("git does not start: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git cannot read the reference: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn folder_with_launcher() -> tempfile::TempDir {
        let folder = tempfile::tempdir().expect("a folder is created");
        fs::create_dir(folder.path().join("bin")).expect("bin is created");
        fs::write(folder.path().join("bin/ubume.js"), "").expect("the launcher is written");
        folder
    }

    #[test]
    fn the_recorded_commit_is_a_full_hash() {
        let commit = COMMIT.trim();
        assert_eq!(commit.len(), 40);
        assert!(commit.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn no_variable_means_no_reference() {
        assert_eq!(find(None, false), Ok(None));
    }

    #[test]
    fn a_folder_without_the_reference_is_an_error_in_every_run() {
        let folder = tempfile::tempdir().expect("a folder is created");
        for strict in [false, true] {
            let problem = find(Some(folder.path().into()), strict).unwrap_err();
            assert!(problem.starts_with("UBUME_TS_ORACLE does not hold the reference"));
        }
    }

    #[test]
    fn a_strict_run_refuses_another_commit_and_an_ordinary_run_does_not() {
        let folder = folder_with_launcher();
        let run = |args: &[&str]| git(folder.path(), args).expect("git works");
        run(&["init", "-q"]);
        run(&["add", "."]);
        run(&[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "another reference",
        ]);
        assert_eq!(
            find(Some(folder.path().into()), false),
            Ok(Some(folder.path().to_path_buf()))
        );
        let problem = find(Some(folder.path().into()), true).unwrap_err();
        assert!(problem.contains("but parity/REFERENCE names"), "{problem}");
    }

    #[test]
    fn a_strict_run_refuses_a_reference_that_is_not_a_repository() {
        let folder = folder_with_launcher();
        assert!(find(Some(folder.path().into()), true).is_err());
    }
}

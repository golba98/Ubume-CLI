//! Replays `parity/core/config_layers_trust_store.ts` and ports the cases of
//! `src/config/trustStore.test.ts`. Every test works in its own temporary Codex home.

use std::fs;
use std::path::Path;

use serde::Deserialize;
use ubume_core::config::trust_store::{is_project_trusted, set_project_trust};
use ubume_core::{Env, Host, Platform};
use ubume_testkit::{Report, load_golden};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
enum FileState {
    Dir { dir: bool },
    Text { text: String },
    Hex { hex: String },
}

fn hex_bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
        .collect()
}

fn write_state(path: &Path, state: &Option<FileState>) {
    match state {
        None => {}
        Some(FileState::Dir { .. }) => fs::create_dir_all(path).unwrap(),
        Some(FileState::Text { text }) => fs::write(path, text).unwrap(),
        Some(FileState::Hex { hex }) => fs::write(path, hex_bytes(hex)).unwrap(),
    }
}

fn read_state(path: &Path) -> Option<FileState> {
    let metadata = fs::metadata(path).ok()?;
    if metadata.is_dir() {
        return Some(FileState::Dir { dir: true });
    }
    let bytes = fs::read(path).unwrap();
    Some(match String::from_utf8(bytes) {
        Ok(text) => FileState::Text { text },
        Err(error) => FileState::Hex {
            hex: error
                .into_bytes()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
        },
    })
}

#[derive(Deserialize)]
struct Initial {
    ubume: Option<FileState>,
    legacy: Option<FileState>,
}

#[derive(Deserialize)]
struct Step {
    op: String,
    root: String,
    result: Option<bool>,
    trusted: Option<bool>,
    ubume: Option<FileState>,
    legacy: Option<FileState>,
}

#[derive(Deserialize)]
struct Case {
    initial: Initial,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
struct Golden {
    cwd: String,
    cases: Vec<Case>,
}

fn host_with_codex_home(codex_home: &Path, cwd: &str) -> Host {
    let home = codex_home.join("home");
    let env = Env::from_pairs(
        Platform::Darwin,
        [
            ("CODEX_HOME", codex_home.to_str().unwrap()),
            ("HOME", home.to_str().unwrap()),
        ],
    );
    Host::new(Platform::Darwin, env, home.to_str().unwrap(), cwd)
}

#[test]
fn the_trust_files_are_read_and_written_as_the_reference_does() {
    let golden: Golden = load_golden("core", "config_layers_trust_store.json");
    // One root is `/tmp`, which is stored under its real name. The golden comes from macOS,
    // where that is `/private/tmp`.
    let temp = fs::canonicalize("/tmp").unwrap();
    let here = |state: &Option<FileState>| match state {
        Some(FileState::Text { text }) => Some(FileState::Text {
            text: text.replace("/private/tmp", temp.to_str().unwrap()),
        }),
        other => other.clone(),
    };
    let mut report = Report::default();
    for (index, case) in golden.cases.iter().enumerate() {
        let temporary = tempfile::tempdir().unwrap();
        let codex_home = temporary.path().join("codex");
        fs::create_dir_all(&codex_home).unwrap();
        let host = host_with_codex_home(&codex_home, &golden.cwd);
        let ubume_file = codex_home.join("ubume-trust.json");
        let legacy_file = codex_home.join("codexa-trust.json");
        write_state(&ubume_file, &case.initial.ubume);
        write_state(&legacy_file, &case.initial.legacy);
        for (number, step) in case.steps.iter().enumerate() {
            let what = |field: &str| format!("{field} after step {number} of case {index}");
            if step.op == "check" {
                report.check(
                    || what(&format!("trust of {:?}", step.root)),
                    Some(is_project_trusted(&host, &step.root)),
                    step.result,
                );
            } else {
                set_project_trust(&host, &step.root, step.trusted.unwrap());
            }
            report.check(
                || what("ubume-trust.json"),
                read_state(&ubume_file),
                here(&step.ubume),
            );
            report.check(
                || what("codexa-trust.json"),
                read_state(&legacy_file),
                here(&step.legacy),
            );
        }
        let leftovers: Vec<String> = fs::read_dir(&codex_home)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        report.check(
            || format!("temporary files of case {index}"),
            leftovers,
            Vec::new(),
        );
    }
    report.finish("trust store");
}

// ─── The reference's own cases ───────────────────────────────────────────────

fn temporary_host() -> (tempfile::TempDir, Host) {
    let temporary = tempfile::tempdir().unwrap();
    let host = host_with_codex_home(temporary.path(), "/parity/cwd");
    (temporary, host)
}

#[test]
fn persists_trusted_project_roots() {
    let (_temporary, host) = temporary_host();
    let project_root = "C:/Workspace/Repo";
    assert!(!is_project_trusted(&host, project_root));
    set_project_trust(&host, project_root, true);
    assert!(is_project_trusted(&host, project_root));
    set_project_trust(&host, project_root, false);
    assert!(!is_project_trusted(&host, project_root));
}

#[test]
fn migrates_the_legacy_trust_file_without_removing_it() {
    let (temporary, host) = temporary_host();
    let legacy = temporary.path().join("codexa-trust.json");
    fs::write(&legacy, r#"{"trustedProjectRoots":["/migrated/project"]}"#).unwrap();
    assert!(is_project_trusted(&host, "/migrated/project"));
    assert!(temporary.path().join("ubume-trust.json").exists());
    assert!(legacy.exists());
}

#[test]
fn recovers_from_corrupt_json() {
    let (temporary, host) = temporary_host();
    fs::write(
        temporary.path().join("ubume-trust.json"),
        "NOT_VALID_JSON{{{",
    )
    .unwrap();
    assert!(!is_project_trusted(&host, "/any/project"));
    set_project_trust(&host, "/any/project", true);
    assert!(is_project_trusted(&host, "/any/project"));
}

fn stored_roots(directory: &Path) -> Vec<ubume_json::Value> {
    let text = fs::read_to_string(directory.join("ubume-trust.json")).unwrap();
    ubume_json::parse(&text).unwrap()["trustedProjectRoots"]
        .as_array()
        .unwrap()
        .clone()
}

#[test]
fn deduplicates_and_normalizes_project_roots() {
    let (temporary, host) = temporary_host();
    set_project_trust(&host, "/path/to/project/", true);
    set_project_trust(&host, "/path/to/project", true);
    assert_eq!(stored_roots(temporary.path()).len(), 1);
}

#[test]
fn empty_and_whitespace_paths_are_never_trusted() {
    let (temporary, host) = temporary_host();
    let cwd = host.cwd.clone();
    set_project_trust(&host, &cwd, true);
    assert!(is_project_trusted(&host, &cwd));
    assert!(!is_project_trusted(&host, ""));
    assert!(!is_project_trusted(&host, "   "));
    set_project_trust(&host, "", true);
    set_project_trust(&host, "  ", true);
    assert_eq!(stored_roots(temporary.path()).len(), 1);
}

#[cfg(unix)]
#[test]
fn canonicalizes_symlinks_so_trust_checks_and_revocation_match_real_paths() {
    let temporary = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(temporary.path()).unwrap();
    let home = root.join("home");
    let real_project = root.join("real-project");
    let alias_project = root.join("alias-project");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&real_project).unwrap();
    std::os::unix::fs::symlink(&real_project, &alias_project).unwrap();
    let host = host_with_codex_home(&home, "/parity/cwd");
    let real = real_project.to_str().unwrap();
    let alias = alias_project.to_str().unwrap();

    set_project_trust(&host, real, true);
    assert!(is_project_trusted(&host, alias));

    set_project_trust(&host, alias, false);
    assert!(!is_project_trusted(&host, real));
    assert!(!is_project_trusted(&host, alias));
}

#[cfg(unix)]
#[test]
fn a_root_saved_as_an_alias_or_in_mixed_case_by_an_older_version_still_matches() {
    let temporary = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(temporary.path()).unwrap();
    let home = root.join("home");
    let real_project = root.join("Real-Project");
    let alias_project = root.join("alias-project");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&real_project).unwrap();
    std::os::unix::fs::symlink(&real_project, &alias_project).unwrap();
    let host = host_with_codex_home(&home, "/parity/cwd");
    let stored = serde_json_text(&[alias_project.to_str().unwrap(), "/Old/Mixed/Case"]);
    fs::write(home.join("ubume-trust.json"), stored).unwrap();

    assert!(is_project_trusted(&host, real_project.to_str().unwrap()));
    assert!(is_project_trusted(&host, "/old/mixed/case"));
    assert!(is_project_trusted(&host, "/OLD/MIXED/CASE/"));
    // Revoking writes the file back in the canonical spelling.
    set_project_trust(&host, "/old/mixed/case", false);
    let kept = stored_roots(&home);
    assert_eq!(kept.len(), 1);
    assert_eq!(
        kept[0].as_str().unwrap(),
        real_project.to_str().unwrap().to_lowercase()
    );
}

#[cfg(unix)]
fn serde_json_text(roots: &[&str]) -> String {
    ubume_json::stringify(&ubume_json::json!({ "trustedProjectRoots": roots }))
}

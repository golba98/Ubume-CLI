//! Replays the workspace file helpers against the reference
//! (`parity/core/workspace_base_files.ts`): walking seeded trees with nested `.gitignore` files,
//! fuzzy completion, reading attachments, contained path resolution and token expansion.
#![cfg_attr(windows, allow(dead_code, unused_imports, unused_variables))]

use base64::Engine;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use ubume_core::workspace::workspace_files::fuzzy_files;
use ubume_testkit::{Report, load_golden};

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum Entry {
    Dir { path: String },
    File { path: String, base64: String },
    Big { path: String, byte: u8, size: usize },
    Link { path: String, target: String },
}

#[derive(Deserialize)]
struct Tree {
    entries: Vec<Entry>,
    files: Option<Vec<String>>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct FuzzyCase {
    paths: Vec<String>,
    query: String,
    result: Vec<String>,
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Described {
    path: String,
    content: Option<String>,
    content_hash: String,
    hash: Option<String>,
}

#[derive(Deserialize)]
struct Read {
    path: String,
    attachment: Option<Described>,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Contained {
    path: Option<String>,
    file: Option<String>,
    file_error: Option<String>,
    resolved: Option<String>,
    resolved_error: Option<String>,
    missing_root: Option<String>,
}

#[derive(Deserialize, Clone)]
struct Repeated {
    text: String,
    repeat: usize,
}

#[derive(Deserialize)]
struct Spec {
    token: String,
    path: String,
    content: Option<Repeated>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExpandCase {
    value: Repeated,
    registry: Vec<Spec>,
    result: Option<String>,
    result_hash: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct Golden {
    trees: Vec<Tree>,
    fuzzy: Vec<FuzzyCase>,
    project: Vec<Entry>,
    reads: Vec<Read>,
    contained: Vec<Contained>,
    expand: Vec<ExpandCase>,
}

fn sha256(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[test]
fn fuzzy_completion_matches_the_reference() {
    let golden: Golden = load_golden("core", "workspace_base_files.json");
    let mut report = Report::default();
    for (index, case) in golden.fuzzy.iter().enumerate() {
        report.check(
            || format!("fuzzy case {index}: {:?} in {:?}", case.query, case.paths),
            fuzzy_files(&case.paths, &case.query),
            case.result.clone(),
        );
    }
    report.finish("fuzzy file completion");
}

#[cfg(unix)]
mod on_disk {
    use super::*;
    use std::fs;
    use std::path::Path;
    use ubume_core::path::Flavor;
    use ubume_core::session::workbench::FileAttachment;
    use ubume_core::workspace::workspace_files::{
        ContainedFileResolver, contained_file, expand_file_attachments, list_workspace_files_with,
        read_file_attachment,
    };

    fn build(root: &Path, entries: &[Entry]) {
        if root.exists() {
            fs::remove_dir_all(root).unwrap();
        }
        fs::create_dir_all(root).unwrap();
        for entry in entries {
            match entry {
                Entry::Dir { path } => fs::create_dir_all(root.join(path)).unwrap(),
                Entry::File { path, base64 } => fs::write(
                    root.join(path),
                    base64::engine::general_purpose::STANDARD
                        .decode(base64)
                        .unwrap(),
                )
                .unwrap(),
                Entry::Big { path, byte, size } => {
                    fs::write(root.join(path), vec![*byte; *size]).unwrap();
                }
                Entry::Link { path, target } => {
                    std::os::unix::fs::symlink(target, root.join(path)).unwrap();
                }
            }
        }
    }

    fn temp_root() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let real = fs::canonicalize(dir.path())
            .unwrap()
            .to_string_lossy()
            .into_owned();
        (dir, real)
    }

    fn hide(text: &str, root: &str) -> String {
        text.replace(root, "<root>")
    }

    #[test]
    fn walking_trees_matches_the_reference() {
        let golden: Golden = load_golden("core", "workspace_base_files.json");
        let (_dir, base) = temp_root();
        let root = format!("{base}/tree");
        let mut report = Report::default();
        for (index, tree) in golden.trees.iter().enumerate() {
            build(Path::new(&root), &tree.entries);
            let got = match list_workspace_files_with(&root, None, Flavor::Posix) {
                Ok(files) => (Some(files), None),
                Err(error) => (None, Some(hide(&error, &root))),
            };
            report.check(
                || format!("tree {index}"),
                got,
                (tree.files.clone(), tree.error.clone()),
            );
        }
        report.finish("workspace file walk");
    }

    fn describe(attachment: &FileAttachment) -> Described {
        let content = attachment.content.clone().unwrap_or_default();
        Described {
            path: attachment.path.clone(),
            content: (content.encode_utf16().count() <= 4096).then(|| content.clone()),
            content_hash: sha256(&content),
            hash: attachment.hash.clone(),
        }
    }

    #[test]
    fn reading_and_expanding_attachments_matches_the_reference() {
        let golden: Golden = load_golden("core", "workspace_base_files.json");
        let (_dir, base) = temp_root();
        let root = format!("{base}/project/files");
        build(Path::new(&root), &golden.project);
        // The golden comes from a disk that ignores case, where `A.ENV` is the file `a.env`.
        let ignores_case = Path::new(&root).join("A.ENV").exists();
        let mut report = Report::default();
        for read in &golden.reads {
            let got = match read_file_attachment(&root, &read.path, Flavor::Posix) {
                Ok(attachment) => (Some(describe(&attachment)), None),
                Err(error) => (None, Some(hide(&error, &root))),
            };
            report.check(
                || format!("reading {:?}", read.path),
                got,
                if read.path == "A.ENV" && !ignores_case {
                    let missing = "ENOENT: no such file or directory, lstat '<root>/A.ENV'";
                    (None, Some(missing.to_string()))
                } else {
                    (
                        read.attachment.as_ref().map(|described| Described {
                            path: described.path.clone(),
                            content: described.content.clone(),
                            content_hash: described.content_hash.clone(),
                            hash: described.hash.clone(),
                        }),
                        read.error.clone(),
                    )
                },
            );
        }

        let mut resolver = ContainedFileResolver::new(&root, Flavor::Posix);
        for entry in &golden.contained {
            if let Some(want) = &entry.missing_root {
                let missing = format!("{base}/project/missing-root");
                let got = contained_file(&missing, "text.txt", Flavor::Posix)
                    .map_err(|error| hide(&error, &base));
                report.check(|| "missing root".to_string(), got, Err(want.clone()));
                continue;
            }
            let Some(path) = &entry.path else { continue };
            let file = contained_file(&root, path, Flavor::Posix);
            report.check(
                || format!("containing {path:?}"),
                (
                    file.as_ref().ok().map(|file| hide(file, &root)),
                    file.as_ref().err().map(|error| hide(error, &root)),
                ),
                (entry.file.clone(), entry.file_error.clone()),
            );
            let resolved = resolver.resolve(path);
            report.check(
                || format!("resolving {path:?}"),
                (
                    resolved.as_ref().ok().map(|file| hide(file, &root)),
                    resolved.as_ref().err().map(|error| hide(error, &root)),
                ),
                (entry.resolved.clone(), entry.resolved_error.clone()),
            );
        }

        for (index, case) in golden.expand.iter().enumerate() {
            let value = case.value.text.repeat(case.value.repeat);
            let mut registry: Vec<(String, FileAttachment)> = Vec::new();
            for spec in &case.registry {
                let attachment = FileAttachment {
                    path: spec.path.clone(),
                    content: spec
                        .content
                        .as_ref()
                        .map(|content| content.text.repeat(content.repeat)),
                    hash: None,
                };
                // A later entry for the same token replaces the earlier one in place.
                match registry.iter_mut().find(|(token, _)| *token == spec.token) {
                    Some(slot) => slot.1 = attachment,
                    None => registry.push((spec.token.clone(), attachment)),
                }
            }
            let got = match expand_file_attachments(&value, &registry, &root, Flavor::Posix) {
                Ok(result) => (
                    (result.encode_utf16().count() <= 4096).then(|| result.clone()),
                    Some(sha256(&result)),
                    None,
                ),
                Err(error) => (None, None, Some(hide(&error, &root))),
            };
            report.check(
                || format!("expanding case {index}"),
                got,
                (
                    case.result.clone(),
                    case.result_hash.clone(),
                    case.error.clone(),
                ),
            );
        }
        report.finish("attachments");
    }
}

#[test]
fn expanded_utf8_bytes_count_every_attachment_occurrence_and_original_text() {
    use ubume_core::path::Flavor;
    use ubume_core::session::workbench::FileAttachment;
    use ubume_core::workspace::workspace_files::{FILE_TEXT_LIMIT, expand_file_attachments};
    let attachment = |path: &str, content: String| FileAttachment {
        path: path.to_string(),
        content: Some(content),
        hash: None,
    };
    let registry = vec![(
        "[file]".to_string(),
        attachment("sample.txt", "x".repeat(FILE_TEXT_LIMIT)),
    )];
    let error =
        expand_file_attachments(&"[file]".repeat(8), &registry, ".", Flavor::Posix).unwrap_err();
    assert!(error.contains("8 MiB"));
    let error = expand_file_attachments(&"字".repeat(3 * FILE_TEXT_LIMIT), &[], ".", Flavor::Posix)
        .unwrap_err();
    assert!(error.contains("8 MiB"));
    let literal = vec![
        ("first".to_string(), attachment("one", "second".to_string())),
        (
            "second".to_string(),
            attachment("two", "unexpected".to_string()),
        ),
    ];
    let expanded = expand_file_attachments("first", &literal, ".", Flavor::Posix).unwrap();
    assert!(!expanded.contains("unexpected"));
}

#[cfg(unix)]
mod reference_tests {
    use std::fs;
    use ubume_core::path::Flavor;
    use ubume_core::workspace::workspace_files::{
        ContainedFileResolver, list_workspace_files_with,
    };

    fn real_temp_dir() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let real = fs::canonicalize(dir.path()).unwrap();
        (dir, real)
    }

    #[test]
    fn non_git_nested_negation_follows_git_ignore_precedence() {
        let (_dir, root) = real_temp_dir();
        fs::create_dir(root.join("src")).unwrap();
        fs::create_dir(root.join("hidden")).unwrap();
        fs::write(root.join(".gitignore"), "*.log\nhidden/\n").unwrap();
        fs::write(root.join("src/.gitignore"), "!keep.log\n").unwrap();
        fs::write(root.join("src/keep.log"), "keep").unwrap();
        fs::write(root.join("src/omit.log"), "omit").unwrap();
        fs::write(root.join("hidden/.gitignore"), "!inside.log\n").unwrap();
        fs::write(root.join("hidden/inside.log"), "hidden").unwrap();
        let root_text = root.to_string_lossy().into_owned();
        let without_git = list_workspace_files_with(&root_text, None, Flavor::Posix).unwrap();
        assert!(without_git.contains(&"src/keep.log".to_string()));
        assert!(!without_git.contains(&"src/omit.log".to_string()));
        assert!(!without_git.contains(&"hidden/inside.log".to_string()));

        // A stand-in for Git that lists what `git ls-files` would, with duplicates and paths
        // that are never offered.
        let tools = tempfile::tempdir().unwrap();
        let git = tools.path().join("git");
        let listing = "src/keep.log\\0.gitignore\\0src/.gitignore\\0\
                       src/keep.log\\0.env\\0node_modules/x\\0";
        fs::write(&git, format!("#!/bin/sh\nprintf '{listing}'\n")).unwrap();
        ubume_testkit::make_executable(&git);
        let git_text = git.to_string_lossy().into_owned();
        let with_git =
            list_workspace_files_with(&root_text, Some(&git_text), Flavor::Posix).unwrap();
        assert_eq!(with_git, without_git);

        // A Git that fails, as outside a repository, leaves the walk to answer.
        let failing = tools.path().join("failing-git");
        fs::write(&failing, "#!/bin/sh\nexit 128\n").unwrap();
        ubume_testkit::make_executable(&failing);
        let failing_text = failing.to_string_lossy().into_owned();
        assert_eq!(
            list_workspace_files_with(&root_text, Some(&failing_text), Flavor::Posix).unwrap(),
            without_git
        );
    }

    #[test]
    fn checkpoint_path_resolution_rechecks_a_directory_replaced_by_a_symlink() {
        let (_dir, root) = real_temp_dir();
        let workspace = root.join("workspace");
        let directory = workspace.join("nested");
        let outside = root.join("outside");
        fs::create_dir_all(&directory).unwrap();
        fs::create_dir(&outside).unwrap();
        let mut resolver = ContainedFileResolver::new(&workspace.to_string_lossy(), Flavor::Posix);
        assert_eq!(
            resolver.resolve("nested/one.txt").unwrap(),
            directory.join("one.txt").to_string_lossy()
        );
        fs::remove_dir_all(&directory).unwrap();
        std::os::unix::fs::symlink(&outside, &directory).unwrap();
        let error = resolver.resolve("nested/two.txt").unwrap_err();
        assert!(error.contains("Symlink paths are unsupported"));
        for path in ["C:foo.txt", ".ENV.local", ".GIT/config", ""] {
            let error = resolver.resolve(path).unwrap_err();
            assert!(
                error.contains("Unsupported project path"),
                "{path}: {error}"
            );
        }
    }
}

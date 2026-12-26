//! The reference's tests for attachments, the launch context, project instructions and
//! session scratch folders, run in temporary folders with a hand-built host.

use std::fs;
use std::path::Path;

use ubume_core::path::Flavor;
use ubume_core::workspace::attachments::{
    ImportedPath, import_external_file, is_image_file, resolve_attachment_dest_path,
    rewrite_prompt_with_imported_paths,
};
use ubume_core::workspace::launch_context::{
    LaunchKind, RelaunchGuard, ResolveLaunchContextOptions, build_workspace_status_message,
    create_workspace_relaunch_plan, guard_workspace_relaunch, resolve_launch_context,
};
use ubume_core::workspace::project_instructions::{
    ProjectInstructionsLoadResult, load_project_instructions,
};
use ubume_core::workspace::scratch_dir::{
    describe_session_scratch_dir, ensure_session_scratch_dir, mentions_scratch_dir,
    prune_stale_scratch_dirs, remove_unused_session_scratch_dir, resolve_scratch_root,
};
use ubume_core::workspace::workspace_root::normalize_workspace_root;
use ubume_core::{Env, Host, Platform};

const POSIX: Flavor = Flavor::Posix;

/// A temporary folder by its real path, so it matches the paths the code resolves.
fn temp_dir() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let real = fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    (dir, real)
}

fn join(parts: &[&str]) -> String {
    POSIX.join(parts)
}

fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

fn linux_host(cwd: &str) -> Host {
    Host::new(
        Platform::Linux,
        Env::new(Platform::Linux),
        "/home/test",
        cwd,
    )
}

// ─── Attachments ──────────────────────────────────────────────────────────────

#[test]
fn is_image_file_recognizes_image_extensions_in_any_case() {
    assert!(is_image_file("screenshot.png", POSIX));
    assert!(is_image_file("photo.jpg", POSIX));
    assert!(is_image_file("image.jpeg", POSIX));
    assert!(is_image_file("PHOTO.JPG", POSIX));
    assert!(is_image_file("img.webp", POSIX));
    assert!(!is_image_file("document.txt", POSIX));
    assert!(!is_image_file("component.ts", POSIX));
    assert!(!is_image_file("noext", POSIX));
}

#[test]
fn resolve_attachment_dest_path_returns_base_filename_when_no_collision() {
    let (_dir, dir) = temp_dir();
    let dest = resolve_attachment_dest_path("/some/path/file.png", &dir, POSIX);
    assert_eq!(POSIX.basename(&dest, None), "file.png");
    assert_eq!(POSIX.dirname(&dest), dir);
}

#[test]
fn resolve_attachment_dest_path_appends_1_on_collision() {
    let (_dir, dir) = temp_dir();
    fs::write(join(&[&dir, "file.png"]), "existing").unwrap();
    let dest = resolve_attachment_dest_path("/some/path/file.png", &dir, POSIX);
    assert_eq!(POSIX.basename(&dest, None), "file-1.png");
}

#[test]
fn resolve_attachment_dest_path_appends_2_on_double_collision() {
    let (_dir, dir) = temp_dir();
    fs::write(join(&[&dir, "file.png"]), "existing").unwrap();
    fs::write(join(&[&dir, "file-1.png"]), "existing-1").unwrap();
    let dest = resolve_attachment_dest_path("/some/path/file.png", &dir, POSIX);
    assert_eq!(POSIX.basename(&dest, None), "file-2.png");
}

#[test]
fn import_external_file_creates_attachments_dir_if_missing_and_copies_file() {
    let (_dir, base) = temp_dir();
    let src_dir = join(&[&base, "src"]);
    let dest_dir = join(&[&base, "attachments"]);
    fs::create_dir_all(&src_dir).unwrap();
    let src_path = join(&[&src_dir, "test.png"]);
    fs::write(&src_path, "image-content").unwrap();
    let dest_path = import_external_file(&src_path, &dest_dir, POSIX)
        .unwrap()
        .unwrap();
    assert_eq!(POSIX.basename(&dest_path, None), "test.png");
    assert_eq!(fs::read_to_string(&dest_path).unwrap(), "image-content");
}

#[test]
fn import_external_file_skips_cargo_registry_files_without_copying() {
    let (_dir, base) = temp_dir();
    let src_dir = join(&[
        &base,
        ".cargo",
        "registry",
        "src",
        "index.crates.io-123",
        "iced_widget",
        "src",
    ]);
    let dest_dir = join(&[&base, "attachments"]);
    fs::create_dir_all(&src_dir).unwrap();
    let src_path = join(&[&src_dir, "container.rs"]);
    fs::write(&src_path, "dependency source").unwrap();
    let dest = import_external_file(&format!("{src_path}:109:12"), &dest_dir, POSIX).unwrap();
    assert_eq!(dest, None);
    assert!(!exists(&dest_dir));
}

#[test]
fn import_external_file_skips_non_existent_diagnostic_paths_without_throwing() {
    let (_dir, base) = temp_dir();
    let dest_dir = join(&[&base, "attachments"]);
    let missing = format!("{}:10:5", join(&[&base, "missing.rs"]));
    assert_eq!(
        import_external_file(&missing, &dest_dir, POSIX).unwrap(),
        None
    );
}

#[cfg(unix)]
#[test]
fn attachments_are_created_private_and_exclusively() {
    use std::os::unix::fs::PermissionsExt;
    use ubume_core::workspace::attachments::save_clipboard_image;
    let (_dir, base) = temp_dir();
    let src = join(&[&base, "src.png"]);
    fs::write(&src, "image").unwrap();
    fs::set_permissions(&src, fs::Permissions::from_mode(0o644)).unwrap();
    let dest_dir = join(&[&base, "attachments"]);
    let mode = |path: &str| fs::metadata(path).unwrap().permissions().mode() & 0o777;

    let copy = import_external_file(&src, &dest_dir, POSIX)
        .unwrap()
        .unwrap();
    assert_eq!(mode(&dest_dir), 0o700);
    assert_eq!(mode(&copy), 0o600);
    assert_eq!(fs::read_to_string(&copy).unwrap(), "image");

    let first = save_clipboard_image(b"one", &dest_dir, POSIX).unwrap();
    let second = save_clipboard_image(b"two", &dest_dir, POSIX).unwrap();
    assert_eq!(POSIX.basename(&first, None), "clipboard-image.png");
    assert_eq!(POSIX.basename(&second, None), "clipboard-image-1.png");
    assert_eq!(mode(&first), 0o600);
    assert_eq!(fs::read(&first).unwrap(), b"one");
    assert_eq!(fs::read(&second).unwrap(), b"two");
}

#[cfg(unix)]
#[test]
fn a_dangling_link_in_the_way_is_never_written_through_and_allocation_gives_up() {
    use ubume_core::workspace::attachments::save_clipboard_image;
    let (_dir, base) = temp_dir();
    let (_outside_dir, outside) = temp_dir();
    let dest_dir = join(&[&base, "attachments"]);
    fs::create_dir_all(&dest_dir).unwrap();
    let target = join(&[&outside, "victim.txt"]);
    // `exists` follows the link and says the name is free; creating it must still refuse.
    std::os::unix::fs::symlink(&target, join(&[&dest_dir, "clipboard-image.png"])).unwrap();
    assert_eq!(
        save_clipboard_image(b"data", &dest_dir, POSIX),
        Err(format!(
            "Could not allocate unique clipboard image filename in {dest_dir}"
        ))
    );
    let src = join(&[&base, "clipboard-image.png"]);
    fs::write(&src, "image").unwrap();
    assert_eq!(
        import_external_file(&src, &dest_dir, POSIX),
        Err(format!(
            "Could not allocate unique attachment filename in {dest_dir}"
        ))
    );
    assert!(!exists(&target));
}

fn imported(raw_path: &str, replacement_path: &str) -> ImportedPath {
    ImportedPath {
        raw_path: raw_path.to_string(),
        replacement_path: replacement_path.to_string(),
    }
}

#[test]
fn rewrite_prompt_with_imported_paths_rewrites_quoted_path_with_spaces() {
    let prompt = r#""C:\Users\Example\OneDrive\Screenshots\Screenshot 2026.png" what is this?"#;
    let result = rewrite_prompt_with_imported_paths(
        prompt,
        &[imported(
            r"C:\Users\Example\OneDrive\Screenshots\Screenshot 2026.png",
            "/home/test/.local/share/ubume/attachments/Screenshot 2026.png",
        )],
    );
    assert_eq!(
        result,
        r#""/home/test/.local/share/ubume/attachments/Screenshot 2026.png" what is this?"#
    );
}

#[test]
fn rewrite_prompt_with_imported_paths_rewrites_unquoted_path_without_spaces() {
    let result = rewrite_prompt_with_imported_paths(
        r"Look at C:\Users\Example\file.png please",
        &[imported(
            r"C:\Users\Example\file.png",
            "/home/test/.local/share/ubume/attachments/file.png",
        )],
    );
    assert_eq!(
        result,
        "Look at /home/test/.local/share/ubume/attachments/file.png please"
    );
}

#[test]
fn rewrite_prompt_with_imported_paths_leaves_non_matched_text_unchanged() {
    let result = rewrite_prompt_with_imported_paths(
        "hello world, no paths here",
        &[imported(
            r"C:\some\other\path.png",
            "/home/test/.local/share/ubume/attachments/path.png",
        )],
    );
    assert_eq!(result, "hello world, no paths here");
}

#[test]
fn rewrite_prompt_with_imported_paths_does_not_double_quote_an_already_quoted_path() {
    let result = rewrite_prompt_with_imported_paths(
        r#""C:\Users\file with spaces.png" describe"#,
        &[imported(
            r"C:\Users\file with spaces.png",
            "/home/test/.local/share/ubume/attachments/file with spaces.png",
        )],
    );
    assert_eq!(
        result,
        r#""/home/test/.local/share/ubume/attachments/file with spaces.png" describe"#
    );
}

#[test]
fn rewrite_prompt_with_imported_paths_handles_multiple_replacements() {
    let result = rewrite_prompt_with_imported_paths(
        r#""C:\path\a.png" and "C:\path\b.png" compare them"#,
        &[
            imported(
                r"C:\path\a.png",
                "/home/test/.local/share/ubume/attachments/a.png",
            ),
            imported(
                r"C:\path\b.png",
                "/home/test/.local/share/ubume/attachments/b.png",
            ),
        ],
    );
    assert_eq!(
        result,
        "/home/test/.local/share/ubume/attachments/a.png and \
         /home/test/.local/share/ubume/attachments/b.png compare them"
    );
}

#[test]
fn rewrite_prompt_with_an_empty_raw_path_puts_the_replacement_between_units() {
    assert_eq!(
        rewrite_prompt_with_imported_paths("ab", &[imported("", "-")]),
        "a-b"
    );
}

// ─── Launch context ───────────────────────────────────────────────────────────

fn installed_env() -> Env {
    Env::from_pairs(
        Platform::Linux,
        [
            ("UBUME_LAUNCH_KIND", "installed-bin"),
            ("UBUME_PACKAGE_ROOT", "C:/repo"),
            ("UBUME_LAUNCHER_SCRIPT", "C:/repo/bin/ubume.js"),
            (
                "UBUME_RELAUNCH_EXECUTABLE",
                "C:/Program Files/nodejs/node.exe",
            ),
            (
                "UBUME_RELAUNCH_ARGS",
                r#"["C:/repo/bin/ubume.js","--profile","review"]"#,
            ),
        ],
    )
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

#[test]
fn uses_installed_launcher_metadata_when_available() {
    let host = linux_host("/home/test");
    let context = resolve_launch_context(
        &ResolveLaunchContextOptions {
            workspace_root: Some("C:/target".to_string()),
            package_root: "C:/repo".to_string(),
            exec_path: "C:/Program Files/nodejs/node.exe".to_string(),
            env: Some(installed_env()),
            ..Default::default()
        },
        &host,
    );
    assert_eq!(context.launch_kind, LaunchKind::InstalledBin);
    assert_eq!(context.package_root, r"C:\repo");
    assert_eq!(
        context.launcher_script_path.as_deref(),
        Some("C:/repo/bin/ubume.js")
    );
    assert_eq!(
        context.relaunch_executable,
        "C:/Program Files/nodejs/node.exe"
    );
    assert_eq!(
        context.relaunch_args,
        strings(&["C:/repo/bin/ubume.js", "--profile", "review"])
    );
}

#[test]
fn falls_back_to_bun_repo_launch_metadata_when_no_installed_launcher_env_exists() {
    let host = linux_host("/home/test");
    let context = resolve_launch_context(
        &ResolveLaunchContextOptions {
            workspace_root: Some("C:/repo".to_string()),
            package_root: "C:/repo".to_string(),
            exec_path: "C:/tools/bun.exe".to_string(),
            has_bun_runtime: true,
            forward_args: strings(&["--profile", "review", "--config", r#"model="gpt-5.4""#]),
            env: Some(Env::new(Platform::Linux)),
        },
        &host,
    );
    assert_eq!(context.launch_kind, LaunchKind::DevRun);
    assert_eq!(context.relaunch_executable, "C:/tools/bun.exe");
    assert_eq!(
        context.relaunch_args,
        vec![
            "run".to_string(),
            "--silent".to_string(),
            join(&[r"C:\repo", "src", "index.tsx"]),
            "--".to_string(),
            "--profile".to_string(),
            "review".to_string(),
            "--config".to_string(),
            r#"model="gpt-5.4""#.to_string(),
        ]
    );
}

#[test]
fn creates_an_installed_bin_relaunch_plan_with_normalized_target_cwd_and_env() {
    let (_dir, root) = temp_dir();
    let host = linux_host(&root);
    let next_workspace = join(&[&root, "next"]);
    fs::create_dir(&next_workspace).unwrap();
    let context = resolve_launch_context(
        &ResolveLaunchContextOptions {
            workspace_root: Some(root.clone()),
            package_root: "C:/repo".to_string(),
            exec_path: "C:/Program Files/nodejs/node.exe".to_string(),
            env: Some(installed_env()),
            ..Default::default()
        },
        &host,
    );
    let plan =
        create_workspace_relaunch_plan(r".\next", &context, &Env::new(Platform::Linux), &host)
            .unwrap();
    assert_eq!(plan.executable, "C:/Program Files/nodejs/node.exe");
    assert_eq!(
        plan.args,
        strings(&["C:/repo/bin/ubume.js", "--profile", "review"])
    );
    let normalized = normalize_workspace_root(&next_workspace, &host);
    assert_eq!(plan.cwd, normalized);
    assert_eq!(
        plan.env.get("CODEX_WORKSPACE_ROOT"),
        Some(normalized.as_str())
    );
    assert_eq!(plan.env.get("UBUME_LAUNCH_KIND"), Some("installed-bin"));
}

fn dev_context(root: &str, host: &Host) -> ubume_core::workspace::launch_context::LaunchContext {
    resolve_launch_context(
        &ResolveLaunchContextOptions {
            workspace_root: Some(root.to_string()),
            package_root: root.to_string(),
            exec_path: "C:/tools/bun.exe".to_string(),
            has_bun_runtime: true,
            env: Some(Env::new(Platform::Linux)),
            ..Default::default()
        },
        host,
    )
}

#[test]
fn rejects_relaunch_targets_that_do_not_exist() {
    let (_dir, root) = temp_dir();
    let host = linux_host(&root);
    let context = dev_context(&root, &host);
    let message =
        create_workspace_relaunch_plan(r".\missing", &context, &Env::new(Platform::Linux), &host)
            .unwrap_err();
    assert!(message.to_lowercase().contains("does not exist"));
}

#[test]
fn rejects_relaunch_targets_that_are_files_instead_of_directories() {
    let (_dir, root) = temp_dir();
    let host = linux_host(&root);
    fs::write(join(&[&root, "notes.txt"]), "hello").unwrap();
    let context = dev_context(&root, &host);
    let message =
        create_workspace_relaunch_plan(r".\notes.txt", &context, &Env::new(Platform::Linux), &host)
            .unwrap_err();
    assert!(message.to_lowercase().contains("not a directory"));
}

#[test]
fn blocks_workspace_relaunch_while_busy() {
    assert_eq!(
        guard_workspace_relaunch(false),
        RelaunchGuard {
            allowed: true,
            message: None
        }
    );
    let busy = guard_workspace_relaunch(true);
    assert!(!busy.allowed);
    assert!(
        busy.message
            .unwrap_or_default()
            .to_lowercase()
            .contains("finish the current run")
    );
}

#[test]
fn describes_dev_launch_mode_with_install_guidance() {
    let host = linux_host("/home/test");
    let message = build_workspace_status_message(&dev_context("C:/repo", &host));
    assert!(message.contains("Launch mode: dev/repo launch"));
    assert!(message.contains("npm run install:dev-bin"));
    assert!(message.contains("ubume-dev"));
    assert!(!message.contains("npm link"));
    assert!(message.contains("/workspace relaunch <path>"));
}

// ─── Project instructions ─────────────────────────────────────────────────────

#[test]
fn loads_agents_md_from_the_workspace_root_first() {
    let (_dir, root) = temp_dir();
    fs::create_dir_all(join(&[&root, ".codex"])).unwrap();
    fs::write(join(&[&root, "AGENTS.md"]), "root instructions\n").unwrap();
    fs::write(
        join(&[&root, ".codex", "AGENTS.md"]),
        "nested instructions\n",
    )
    .unwrap();
    let ProjectInstructionsLoadResult::Loaded { instructions } =
        load_project_instructions(&root, POSIX)
    else {
        panic!("instructions should load");
    };
    assert_eq!(instructions.content, "root instructions");
    assert_eq!(instructions.path, join(&[&root, "AGENTS.md"]));
}

#[test]
fn falls_back_to_codex_agents_md() {
    let (_dir, root) = temp_dir();
    fs::create_dir_all(join(&[&root, ".codex"])).unwrap();
    fs::write(
        join(&[&root, ".codex", "AGENTS.md"]),
        "project instructions\n",
    )
    .unwrap();
    let ProjectInstructionsLoadResult::Loaded { instructions } =
        load_project_instructions(&root, POSIX)
    else {
        panic!("instructions should load");
    };
    assert_eq!(instructions.content, "project instructions");
    assert_eq!(instructions.path, join(&[&root, ".codex", "AGENTS.md"]));
}

#[test]
fn treats_missing_instruction_files_as_non_fatal() {
    let (_dir, root) = temp_dir();
    assert_eq!(
        load_project_instructions(&root, POSIX),
        ProjectInstructionsLoadResult::Missing
    );
}

#[test]
fn a_blank_root_file_falls_through_and_an_unreadable_one_is_reported() {
    let (_dir, root) = temp_dir();
    fs::write(join(&[&root, "AGENTS.md"]), " \n\t").unwrap();
    assert_eq!(
        load_project_instructions(&root, POSIX),
        ProjectInstructionsLoadResult::Missing
    );
    fs::remove_file(join(&[&root, "AGENTS.md"])).unwrap();
    fs::create_dir(join(&[&root, "AGENTS.md"])).unwrap();
    assert_eq!(
        load_project_instructions(&root, POSIX),
        ProjectInstructionsLoadResult::Error {
            path: join(&[&root, "AGENTS.md"]),
            message: "Project instruction path must be a regular file.".to_string(),
        }
    );
}

#[cfg(unix)]
#[test]
fn rejects_symlinked_or_oversized_agents_md_instruction_files() {
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("secret.md"), "leak\n").unwrap();
    let (_dir, root) = temp_dir();
    std::os::unix::fs::symlink(
        outside.path().join("secret.md"),
        join(&[&root, "AGENTS.md"]),
    )
    .unwrap();
    assert_eq!(
        load_project_instructions(&root, POSIX),
        ProjectInstructionsLoadResult::Error {
            path: join(&[&root, "AGENTS.md"]),
            message: "Project instruction path cannot be a symlink.".to_string(),
        }
    );

    let (_dir, root) = temp_dir();
    fs::write(join(&[&root, "AGENTS.md"]), "a".repeat(300 * 1024)).unwrap();
    assert_eq!(
        load_project_instructions(&root, POSIX),
        ProjectInstructionsLoadResult::Error {
            path: join(&[&root, "AGENTS.md"]),
            message: "Project instruction file exceeds maximum size (262144 bytes).".to_string(),
        }
    );
    // Exactly at the cap is read.
    fs::write(join(&[&root, "AGENTS.md"]), "a".repeat(256 * 1024)).unwrap();
    assert!(matches!(
        load_project_instructions(&root, POSIX),
        ProjectInstructionsLoadResult::Loaded { .. }
    ));
}

#[cfg(unix)]
#[test]
fn a_symlinked_codex_folder_a_file_in_its_place_and_a_missing_root_are_errors() {
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("AGENTS.md"), "leak\n").unwrap();
    let (_dir, root) = temp_dir();
    std::os::unix::fs::symlink(outside.path(), join(&[&root, ".codex"])).unwrap();
    assert_eq!(
        load_project_instructions(&root, POSIX),
        ProjectInstructionsLoadResult::Error {
            path: join(&[&root, ".codex", "AGENTS.md"]),
            message: "Project instruction path cannot be a symlink.".to_string(),
        }
    );

    let (_dir, root) = temp_dir();
    fs::write(join(&[&root, ".codex"]), "not a folder").unwrap();
    assert_eq!(
        load_project_instructions(&root, POSIX),
        ProjectInstructionsLoadResult::Error {
            path: join(&[&root, ".codex", "AGENTS.md"]),
            message: "Project instruction parent path is not a directory.".to_string(),
        }
    );

    let missing = join(&[&root, "nowhere"]);
    assert_eq!(
        load_project_instructions(&missing, POSIX),
        ProjectInstructionsLoadResult::Error {
            path: missing.clone(),
            message: format!("ENOENT: no such file or directory, lstat '{missing}'"),
        }
    );
}

// ─── Scratch folders ──────────────────────────────────────────────────────────

#[test]
fn creates_a_self_gitignored_session_scratch_folder_inside_the_workspace() {
    let (_dir, root) = temp_dir();
    let scratch = ensure_session_scratch_dir(&root, "session-1", POSIX).unwrap();
    assert_eq!(
        scratch.absolute_path,
        join(&[&root, ".ubume", "scratch", "session-1"])
    );
    assert_eq!(scratch.relative_path, ".ubume/scratch/session-1");
    assert!(exists(&scratch.absolute_path));
    assert_eq!(
        fs::read_to_string(join(&[&resolve_scratch_root(&root, POSIX), ".gitignore"])).unwrap(),
        "*\n"
    );
    assert_eq!(
        ensure_session_scratch_dir(&root, "session-1", POSIX).unwrap(),
        scratch
    );
}

#[cfg(unix)]
#[test]
fn scratch_folders_and_their_gitignore_are_created_private() {
    use std::os::unix::fs::PermissionsExt;
    let (_dir, root) = temp_dir();
    let scratch = ensure_session_scratch_dir(&root, "session-1", POSIX).unwrap();
    let mode = |path: &str| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&join(&[&root, ".ubume"])), 0o700);
    assert_eq!(mode(&resolve_scratch_root(&root, POSIX)), 0o700);
    assert_eq!(mode(&scratch.absolute_path), 0o700);
    assert_eq!(
        mode(&join(&[&resolve_scratch_root(&root, POSIX), ".gitignore"])),
        0o600
    );
}

#[cfg(unix)]
#[test]
fn rejects_symlinks_in_ubume_gitignore_or_scratch_subfolders_and_skips_symlinked_dirs_during_pruning()
 {
    use std::os::unix::fs::symlink;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    let (_dir, root) = temp_dir();
    let (_outside_dir, outside) = temp_dir();
    fs::write(join(&[&outside, "keep.txt"]), "safe\n").unwrap();
    let scratch_root = resolve_scratch_root(&root, POSIX);
    fs::create_dir_all(&scratch_root).unwrap();
    symlink(&outside, join(&[&scratch_root, "linked"])).unwrap();
    let old = SystemTime::now() - Duration::from_secs(30 * 24 * 60 * 60);
    set_modified(&outside, old);

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
        * 1000.0;
    prune_stale_scratch_dirs(&root, None, None, now_ms, POSIX);
    assert!(exists(&join(&[&outside, "keep.txt"])));
    assert!(ensure_session_scratch_dir(&root, "linked", POSIX).is_err());
    // Cleanup never follows or removes the link either.
    remove_unused_session_scratch_dir(&root, "linked", POSIX);
    assert!(exists(&join(&[&outside, "keep.txt"])));
    assert!(fs::symlink_metadata(join(&[&scratch_root, "linked"])).is_ok());

    let (_sym_dir, sym_root) = temp_dir();
    fs::create_dir_all(join(&[&sym_root, ".ubume"])).unwrap();
    symlink(&outside, join(&[&sym_root, ".ubume", "scratch"])).unwrap();
    assert!(ensure_session_scratch_dir(&sym_root, "s1", POSIX).is_err());
    prune_stale_scratch_dirs(&sym_root, None, None, now_ms, POSIX);
    assert!(exists(&join(&[&outside, "keep.txt"])));
    remove_unused_session_scratch_dir(&sym_root, "s1", POSIX);
    assert!(exists(&join(&[&outside, "keep.txt"])));

    // A `.ubume` that is a link is refused before anything is created below it.
    let (_ubume_dir, ubume_root) = temp_dir();
    symlink(&outside, join(&[&ubume_root, ".ubume"])).unwrap();
    assert!(ensure_session_scratch_dir(&ubume_root, "s1", POSIX).is_err());
    assert!(!exists(&join(&[&outside, "scratch"])));

    // So is a `.gitignore` that is a link.
    let (_git_dir, git_root) = temp_dir();
    let git_scratch_root = resolve_scratch_root(&git_root, POSIX);
    fs::create_dir_all(&git_scratch_root).unwrap();
    symlink(
        join(&[&outside, "keep.txt"]),
        join(&[&git_scratch_root, ".gitignore"]),
    )
    .unwrap();
    assert!(ensure_session_scratch_dir(&git_root, "s1", POSIX).is_err());
    assert_eq!(
        fs::read_to_string(join(&[&outside, "keep.txt"])).unwrap(),
        "safe\n"
    );
}

#[test]
fn describes_a_session_scratch_folder_without_creating_anything() {
    let (_dir, root) = temp_dir();
    let scratch = describe_session_scratch_dir(&root, "session-1", POSIX).unwrap();
    assert_eq!(
        scratch.absolute_path,
        join(&[&root, ".ubume", "scratch", "session-1"])
    );
    assert_eq!(scratch.relative_path, ".ubume/scratch/session-1");
    assert!(!exists(&join(&[&root, ".ubume"])));
}

#[test]
fn rejects_session_ids_that_could_escape_the_scratch_root() {
    let (_dir, root) = temp_dir();
    assert_eq!(
        ensure_session_scratch_dir(&root, "../escape", POSIX),
        Err("Unsafe scratch session id: ../escape".to_string())
    );
    assert!(describe_session_scratch_dir(&root, "../escape", POSIX).is_err());
    assert!(!exists(&join(&[&root, ".ubume"])));
}

#[test]
fn detects_tool_paths_and_commands_that_target_the_scratch_folder() {
    assert!(mentions_scratch_dir(".ubume/scratch/session-1/_probe.html"));
    assert!(mentions_scratch_dir(
        "node .ubume/scratch/session-1/_cdp.js"
    ));
    assert!(mentions_scratch_dir(
        r"node .ubume\scratch\session-1\_cdp.js"
    ));
    assert!(!mentions_scratch_dir("index.html"));
    assert!(!mentions_scratch_dir("git status"));
}

#[test]
fn removes_an_unused_session_folder_and_the_ubume_tree_it_left_behind() {
    let (_dir, root) = temp_dir();
    ensure_session_scratch_dir(&root, "session-1", POSIX).unwrap();
    remove_unused_session_scratch_dir(&root, "session-1", POSIX);
    assert!(!exists(&join(&[&root, ".ubume"])));
}

#[test]
fn keeps_a_session_folder_that_holds_files() {
    let (_dir, root) = temp_dir();
    let scratch = ensure_session_scratch_dir(&root, "session-1", POSIX).unwrap();
    fs::write(
        join(&[&scratch.absolute_path, "_probe.html"]),
        "<html></html>\n",
    )
    .unwrap();
    remove_unused_session_scratch_dir(&root, "session-1", POSIX);
    assert!(exists(&join(&[&scratch.absolute_path, "_probe.html"])));
    assert!(exists(&join(&[
        &resolve_scratch_root(&root, POSIX),
        ".gitignore"
    ])));
}

#[test]
fn keeps_the_scratch_root_while_another_session_still_uses_it() {
    let (_dir, root) = temp_dir();
    ensure_session_scratch_dir(&root, "session-1", POSIX).unwrap();
    ensure_session_scratch_dir(&root, "session-2", POSIX).unwrap();
    remove_unused_session_scratch_dir(&root, "session-1", POSIX);
    let scratch_root = resolve_scratch_root(&root, POSIX);
    assert!(!exists(&join(&[&scratch_root, "session-1"])));
    assert!(exists(&join(&[&scratch_root, "session-2"])));
    assert!(exists(&join(&[&scratch_root, ".gitignore"])));
}

#[test]
fn leaves_a_ubume_folder_that_holds_other_files() {
    let (_dir, root) = temp_dir();
    ensure_session_scratch_dir(&root, "session-1", POSIX).unwrap();
    fs::write(join(&[&root, ".ubume", "notes.md"]), "keep\n").unwrap();
    remove_unused_session_scratch_dir(&root, "session-1", POSIX);
    assert!(!exists(&resolve_scratch_root(&root, POSIX)));
    assert!(exists(&join(&[&root, ".ubume", "notes.md"])));
}

#[test]
fn removing_scratch_from_a_workspace_that_never_had_one_is_a_no_op() {
    let (_dir, root) = temp_dir();
    remove_unused_session_scratch_dir(&root, "session-1", POSIX);
    assert!(!exists(&join(&[&root, ".ubume"])));
}

/// Sets a folder's modification time; opening a folder as a file works on Unix only.
#[cfg(unix)]
fn set_modified(path: &str, time: std::time::SystemTime) {
    fs::File::open(path).unwrap().set_modified(time).unwrap();
}

#[cfg(unix)]
#[test]
fn prunes_stale_session_folders_but_keeps_the_active_and_fresh_ones() {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    let (_dir, root) = temp_dir();
    let scratch_root = resolve_scratch_root(&root, POSIX);
    ensure_session_scratch_dir(&root, "active", POSIX).unwrap();
    for name in ["active", "stale", "fresh"] {
        fs::create_dir_all(join(&[&scratch_root, name])).unwrap();
    }
    let now = SystemTime::now();
    let old = now - Duration::from_secs(30 * 24 * 60 * 60);
    set_modified(&join(&[&scratch_root, "stale"]), old);
    set_modified(&join(&[&scratch_root, "active"]), old);
    let legacy = join(&[&root, ".codexa", "scratch", "stale"]);
    fs::create_dir_all(&legacy).unwrap();
    fs::write(join(&[&legacy, "user-note.txt"]), "retained legacy content").unwrap();
    set_modified(&legacy, old);

    let now_ms = now.duration_since(UNIX_EPOCH).unwrap().as_secs_f64() * 1000.0;
    prune_stale_scratch_dirs(&root, Some("active"), None, now_ms, POSIX);

    assert!(!exists(&join(&[&scratch_root, "stale"])));
    assert!(exists(&join(&[&scratch_root, "active"])));
    assert!(exists(&join(&[&scratch_root, "fresh"])));
    assert!(exists(&join(&[&scratch_root, ".gitignore"])));
    assert_eq!(
        fs::read_to_string(join(&[&legacy, "user-note.txt"])).unwrap(),
        "retained legacy content"
    );
}

#[test]
fn pruning_a_workspace_without_a_scratch_folder_is_a_no_op() {
    let (_dir, root) = temp_dir();
    prune_stale_scratch_dirs(&root, None, None, 0.0, POSIX);
    assert!(!exists(&resolve_scratch_root(&root, POSIX)));
}

#[test]
fn a_scratch_folder_in_a_missing_workspace_fails_with_the_references_message() {
    let folder = tempfile::tempdir().unwrap();
    let missing = folder.path().join("gone").to_string_lossy().into_owned();
    // `realpathSync` names `lstat` in its message on the reference's runtime.
    assert_eq!(
        ensure_session_scratch_dir(&missing, "session", Flavor::Posix).unwrap_err(),
        format!("ENOENT: no such file or directory, lstat '{missing}'")
    );
    assert!(!folder.path().join("gone").exists());
}
